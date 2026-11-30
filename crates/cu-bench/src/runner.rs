//! The measurement loop: warm-up, sub-microsecond batching, interleaved rounds and time budgets.
//!
//! Cases are run in rounds. Each round visits every unfinished case in a freshly shuffled
//! (but seeded, so reproducible) order and takes a slice of its samples, so slow drift —
//! thermals, other processes, frequency scaling — spreads across all cases instead of
//! penalising whichever happened to run last (spec §8.1, "interleaved").

use std::time::{Duration, Instant};

use crate::schema::{CaseMeta, Key, Legs, Mode, Sample};
use crate::stats::{warmup_discard, Rng};

/// What one invocation of a case's operation reports back to the runner.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    pub ok: bool,
    pub stale: bool,
    pub bytes: Option<u64>,
    pub tokens: Option<u64>,
    pub error: Option<String>,
    /// Timing measured by the operation itself (child processes reporting their own first
    /// call, live scenarios with latency legs). When set, the runner's own stopwatch is ignored.
    pub legs: Option<Legs>,
}

impl Outcome {
    /// Success, nothing else to report.
    pub fn ok() -> Self {
        Self { ok: true, ..Self::default() }
    }

    /// Success with a payload size.
    pub fn bytes(n: usize) -> Self {
        Self { ok: true, bytes: Some(n as u64), ..Self::default() }
    }

    /// Failure with a message.
    pub fn err(e: impl std::fmt::Display) -> Self {
        Self { ok: false, error: Some(e.to_string()), ..Self::default() }
    }

    /// Success or failure from a `Result`.
    pub fn from_result<T, E: std::fmt::Display>(r: Result<T, E>) -> Self {
        match r {
            Ok(_) => Self::ok(),
            Err(e) => Self::err(e),
        }
    }
}

/// The operation under test. Called once per sample (or `iters` times for batched cases).
pub type Op = Box<dyn FnMut() -> Outcome>;

/// One measured case: identity, description, sample target and the operation.
pub struct Case {
    pub key: Key,
    pub meta: CaseMeta,
    /// Target number of counted samples (excluding warm-up).
    pub n: usize,
    /// Allow batching several calls per sample when one call is shorter than
    /// [`RunOptions::min_sample_ns`]. Only for side-effect-free, constant-cost operations.
    pub batchable: bool,
    /// Pause before each sample (used to space cold process starts).
    pub gap: Duration,
    pub op: Op,
}

impl Case {
    /// A warm, batchable case.
    pub fn warm(key: Key, meta: CaseMeta, n: usize, op: impl FnMut() -> Outcome + 'static) -> Self {
        Self { key, meta, n, batchable: true, gap: Duration::ZERO, op: Box::new(op) }
    }

    /// A case that must be timed one call per sample (side effects, IPC, process spawns).
    pub fn single(key: Key, meta: CaseMeta, n: usize, op: impl FnMut() -> Outcome + 'static) -> Self {
        Self { key, meta, n, batchable: false, gap: Duration::ZERO, op: Box::new(op) }
    }

    /// Space samples by `gap` (cold starts).
    pub fn with_gap(mut self, gap: Duration) -> Self {
        self.gap = gap;
        self
    }
}

impl std::fmt::Debug for Case {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Case").field("key", &self.key).field("n", &self.n).finish_non_exhaustive()
    }
}

/// Knobs for [`run`].
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Seed for the interleaving order.
    pub seed: u64,
    /// Number of interleaved rounds each case's samples are spread over.
    pub rounds: usize,
    /// Maximum wall time spent on one case (warm-up included); fewer samples are kept if it
    /// runs out.
    pub max_case_time: Duration,
    /// Batched cases group calls until a sample takes at least this long.
    pub min_sample_ns: u64,
    /// Multiply every case's `n` by this (`--quick` uses a small factor).
    pub scale: f64,
    /// Print progress to stderr.
    pub progress: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            seed: 0x0C0B_E7C4,
            rounds: 20,
            max_case_time: Duration::from_secs(20),
            min_sample_ns: 2_000,
            scale: 1.0,
            progress: true,
        }
    }
}

/// Samples of one finished case.
#[derive(Debug, Clone)]
pub struct CaseResult {
    pub key: Key,
    pub meta: CaseMeta,
    pub samples: Vec<Sample>,
}

struct State {
    case: Case,
    target: usize,
    samples: Vec<Sample>,
    counted: usize,
    iters: u32,
    spent: Duration,
    done: bool,
}

impl State {
    fn sample(&mut self, warmup: bool) {
        if !self.case.gap.is_zero() {
            std::thread::sleep(self.case.gap);
        }
        let iters = self.iters.max(1);
        let start = Instant::now();
        let mut out = Outcome::default();
        for _ in 0..iters {
            out = (self.case.op)();
        }
        let elapsed = start.elapsed();
        self.spent += elapsed + self.case.gap;
        let legs = out.legs.unwrap_or(Legs {
            e2e: (elapsed.as_nanos() / u128::from(iters)).min(u128::from(u64::MAX)) as u64,
            ..Legs::default()
        });
        let mut s = Sample::ok(&self.case.key, self.samples.len() as u64, legs.e2e);
        s.t_ns = legs;
        s.iters = iters;
        s.ok = out.ok;
        s.stale = out.stale;
        s.bytes = out.bytes;
        s.tokens = out.tokens;
        s.error = out.error;
        s.warmup = warmup;
        self.samples.push(s);
        if !warmup {
            self.counted += 1;
        }
    }

    fn over_budget(&self, opts: &RunOptions) -> bool {
        self.spent >= opts.max_case_time
    }
}

/// Calls per sample for an operation whose single-call warm-up median is `median_ns`: enough
/// for a sample to last `min_sample_ns`, capped at 10,000. A median of 0 means the call is
/// below the clock's resolution (one mach tick is 41.7 ns on Apple silicon), so it gets the
/// full batch rather than none.
pub fn batch_iters(median_ns: u64, min_sample_ns: u64) -> u32 {
    if median_ns >= min_sample_ns {
        1
    } else if median_ns == 0 {
        10_000
    } else {
        min_sample_ns.div_ceil(median_ns.max(1)).min(10_000) as u32
    }
}

/// Run every case and return its samples (warm-up samples included, flagged).
///
/// Warm cases first take `max(5, 1%)` warm-up samples (spec §8.8); cold cases take none, since
/// every cold sample is already a first call. Failed samples are kept and reported, not retried.
pub fn run(cases: Vec<Case>, opts: &RunOptions) -> Vec<CaseResult> {
    let mut rng = Rng::new(opts.seed);
    let mut states: Vec<State> = cases
        .into_iter()
        .map(|case| {
            let target = ((case.n as f64 * opts.scale).round() as usize)
                .max(if case.key.mode == Mode::Cold { 3 } else { 10 });
            State {
                case,
                target,
                samples: Vec::new(),
                counted: 0,
                iters: 1,
                spent: Duration::ZERO,
                done: false,
            }
        })
        .collect();

    // Warm-up and batch calibration, in shuffled order.
    let mut order: Vec<usize> = (0..states.len()).collect();
    rng.shuffle(&mut order);
    for &i in &order {
        let st = &mut states[i];
        if st.case.key.mode == Mode::Cold {
            continue;
        }
        let k = warmup_discard(st.target + st.target / 100 + 5);
        for _ in 0..k {
            st.sample(true);
            if st.over_budget(opts) {
                break;
            }
        }
        if st.case.batchable {
            let mut warm: Vec<u64> = st.samples.iter().filter(|s| s.ok).map(|s| s.t_ns.e2e).collect();
            warm.sort_unstable();
            if let Some(&median) = warm.get(warm.len() / 2) {
                st.iters = batch_iters(median, opts.min_sample_ns);
            }
        }
    }

    let total = states.len();
    let mut finished = 0;
    for round in 0..opts.rounds.max(1) {
        rng.shuffle(&mut order);
        let last = round + 1 == opts.rounds.max(1);
        for &i in &order {
            let st = &mut states[i];
            if st.done {
                continue;
            }
            let goal = if last { st.target } else { (st.target * (round + 1)).div_ceil(opts.rounds.max(1)) };
            while st.counted < goal && !st.over_budget(opts) {
                st.sample(false);
            }
            if st.counted >= st.target || st.over_budget(opts) {
                st.done = true;
                finished += 1;
                if opts.progress {
                    eprintln!(
                        "[{finished:>3}/{total}] {} n={} {:.2}s",
                        st.case.key,
                        st.counted,
                        st.spent.as_secs_f64()
                    );
                }
            }
        }
    }

    states
        .into_iter()
        .map(|st| CaseResult { key: st.case.key, meta: st.case.meta, samples: st.samples })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::schema::Tier;

    fn key(name: &str, mode: Mode) -> Key {
        Key::new("T", name, "cu", Tier::T0, mode)
    }

    fn quiet() -> RunOptions {
        RunOptions { progress: false, rounds: 5, ..RunOptions::default() }
    }

    #[test]
    fn warmup_counts_and_interleaving() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mk = |name: &'static str| {
            let log = log.clone();
            Case::single(key(name, Mode::Warm), CaseMeta::default(), 50, move || {
                log.borrow_mut().push(name);
                Outcome::ok()
            })
        };
        let results = run(vec![mk("a"), mk("b")], &quiet());
        for r in &results {
            let warm = r.samples.iter().filter(|s| s.warmup).count();
            let counted = r.samples.iter().filter(|s| !s.warmup).count();
            assert_eq!(warm, 5, "{}", r.key);
            assert_eq!(counted, 50);
            // seq is dense and ordered.
            assert!(r.samples.iter().enumerate().all(|(i, s)| s.seq == i as u64));
        }
        // Interleaved: after warm-up, the log switches between cases several times.
        let log = log.borrow();
        let switches = log[10..].windows(2).filter(|w| w[0] != w[1]).count();
        assert!(switches >= 4, "only {switches} switches");
    }

    #[test]
    fn cold_cases_skip_warmup_and_failures_are_kept() {
        let mut n = 0;
        let case = Case::single(key("c", Mode::Cold), CaseMeta::default(), 6, move || {
            n += 1;
            if n % 2 == 0 {
                Outcome::err("boom")
            } else {
                Outcome { legs: Some(Legs { e2e: 1234, ..Legs::default() }), ..Outcome::ok() }
            }
        });
        let r = &run(vec![case], &quiet())[0];
        assert_eq!(r.samples.len(), 6);
        assert!(r.samples.iter().all(|s| !s.warmup));
        assert_eq!(r.samples.iter().filter(|s| !s.ok).count(), 3);
        assert!(r.samples.iter().filter(|s| s.ok).all(|s| s.t_ns.e2e == 1234));
        assert_eq!(r.samples[1].error.as_deref(), Some("boom"));
    }

    #[test]
    fn batch_sizes_cover_sub_resolution_calls() {
        assert_eq!(batch_iters(0, 2000), 10_000, "a 0 ns median is below clock resolution");
        assert_eq!(batch_iters(42, 2000), 48);
        assert_eq!(batch_iters(1999, 2000), 2);
        assert_eq!(batch_iters(2000, 2000), 1);
        assert_eq!(batch_iters(1_000_000, 2000), 1);
    }

    #[test]
    fn fast_ops_are_batched_and_budget_is_respected() {
        let case = Case::warm(key("fast", Mode::Warm), CaseMeta::default(), 20, Outcome::ok);
        let r = &run(vec![case], &quiet())[0];
        let counted: Vec<_> = r.samples.iter().filter(|s| !s.warmup).collect();
        assert!(counted.iter().all(|s| s.iters > 1), "a no-op should be batched");

        let slow = Case::single(key("slow", Mode::Warm), CaseMeta::default(), 1000, || {
            std::thread::sleep(Duration::from_millis(2));
            Outcome::ok()
        });
        let opts = RunOptions { max_case_time: Duration::from_millis(60), ..quiet() };
        let r = &run(vec![slow], &opts)[0];
        assert!(r.samples.len() < 60, "budget ignored: {}", r.samples.len());
    }
}
