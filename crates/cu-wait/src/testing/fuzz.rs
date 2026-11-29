//! A small, deterministic mutation fuzzer shared by the platform-independent crates' hostile
//! input tests (image decoders, selector parser, policy files, trajectories, wire frames,
//! action scripts).
//!
//! It is deliberately dependency-free and reproducible: every case is derived from a seed, so
//! a failure report names the seed and case number that reproduce it. Each case is checked
//! for the three ways a parser fed outside bytes can take the process down:
//!
//! * a **panic** — the workspace's release profile is `panic = "abort"`, so any panic in a
//!   decoder is a process kill;
//! * a **hang** — every case must finish within [`FuzzConfig::max_case_time`];
//! * an **unbounded allocation** — with [`PeakAlloc`] installed as the test binary's global
//!   allocator, the largest single allocation a case makes on the calling thread must stay
//!   under [`FuzzConfig::max_alloc`].
//!
//! ```
//! use cu_wait::testing::fuzz::{fuzz, FuzzConfig};
//!
//! let corpus = vec![br#"{"a":[1,2,3]}"#.to_vec()];
//! fuzz(&FuzzConfig::new("json").iterations(200), &corpus, |bytes| {
//!     let _ = std::str::from_utf8(bytes).map(|s| s.parse::<i64>());
//! });
//! ```

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

/// SplitMix64: tiny, fast and good enough to drive mutations reproducibly.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    /// A generator seeded with `seed`.
    pub fn new(seed: u64) -> Self {
        Rng(seed)
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (0 when `n` is 0).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }

    /// True with probability `1 / n`.
    pub fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

/// Byte values and tokens that tend to sit on parser boundaries.
const INTERESTING_BYTES: &[u8] =
    &[0, 1, 0x7f, 0x80, 0xfe, 0xff, b'"', b'\\', b'[', b']', b'{', b'}', b'(', b')', b'\n'];

const INTERESTING_TOKENS: &[&[u8]] = &[
    b"\xff\xff\xff\xff",
    b"\xff\xff\xff\xff\xff\xff\xff\xff\x7f",
    b"\x80\x80\x80\x80\x80\x80\x80\x80\x80\x80\x01",
    b"\x00\x00\x00\x00",
    b"-1",
    b"18446744073709551615",
    b"4294967295",
    b"9223372036854775808",
    b"1e309",
    b"NaN",
    b"-0",
    b"null",
    b"\"\"",
    b"\\u0000",
    b"\\ud800",
    b"\xed\xa0\x80",
    b"\xf4\x90\x80\x80",
    b"[[[[[[[[[[[[[[[[",
    b"{\"\":{\"\":{\"\":",
    b"((((((((((((((((",
    b":has(:has(:has(",
];

/// Produces mutated variants of corpus entries. Binary and text-aware operations are mixed so
/// the same mutator serves wire frames, image files, JSON and selector text.
#[derive(Debug, Clone)]
pub struct Mutator {
    rng: Rng,
    max_len: usize,
}

impl Mutator {
    /// A mutator seeded with `seed`, producing inputs of at most 1 MiB.
    pub fn new(seed: u64) -> Self {
        Mutator { rng: Rng::new(seed), max_len: 1 << 20 }
    }

    /// Cap the length of produced inputs.
    pub fn max_len(mut self, max_len: usize) -> Self {
        self.max_len = max_len.max(1);
        self
    }

    /// The underlying generator, for callers that want to make their own random choices.
    pub fn rng(&mut self) -> &mut Rng {
        &mut self.rng
    }

    /// A mutated copy of one corpus entry: one to eight stacked mutations, sometimes spliced
    /// with another entry. An empty corpus yields random bytes.
    pub fn next(&mut self, corpus: &[Vec<u8>]) -> Vec<u8> {
        if corpus.is_empty() {
            let len = self.rng.below(64);
            return (0..len).map(|_| self.rng.next_u64() as u8).collect();
        }
        let mut data = corpus[self.rng.below(corpus.len())].clone();
        let rounds = 1 + self.rng.below(8);
        for _ in 0..rounds {
            self.mutate_once(&mut data, corpus);
        }
        data.truncate(self.max_len);
        data
    }

    fn mutate_once(&mut self, data: &mut Vec<u8>, corpus: &[Vec<u8>]) {
        let r = &mut self.rng;
        let len = data.len();
        match r.below(13) {
            // Flip one bit.
            0 if len > 0 => {
                let i = r.below(len);
                data[i] ^= 1 << r.below(8);
            }
            // Overwrite a byte with a random or boundary value.
            1 if len > 0 => {
                let i = r.below(len);
                data[i] = if r.one_in(2) {
                    r.next_u64() as u8
                } else {
                    INTERESTING_BYTES[r.below(INTERESTING_BYTES.len())]
                };
            }
            // Truncate.
            2 if len > 0 => data.truncate(r.below(len)),
            // Delete a range.
            3 if len > 1 => {
                let at = r.below(len);
                let n = 1 + r.below((len - at).min(64));
                data.drain(at..at + n);
            }
            // Insert random bytes.
            4 => {
                let at = r.below(len + 1);
                let n = 1 + r.below(16);
                let bytes: Vec<u8> = (0..n).map(|_| r.next_u64() as u8).collect();
                data.splice(at..at, bytes);
            }
            // Insert a boundary token.
            5 => {
                let at = r.below(len + 1);
                let token = INTERESTING_TOKENS[r.below(INTERESTING_TOKENS.len())];
                data.splice(at..at, token.iter().copied());
            }
            // Duplicate a chunk in place (repeated structures, inflated counts).
            6 if len > 0 => {
                let at = r.below(len);
                let n = 1 + r.below((len - at).min(256));
                let chunk = data[at..at + n].to_vec();
                let most = if r.one_in(8) { 64 } else { 4 };
                let times = 1 + r.below(most);
                for _ in 0..times {
                    data.splice(at..at, chunk.iter().copied());
                }
            }
            // Splice the tail of another entry onto a prefix of this one.
            7 => {
                let other = &corpus[r.below(corpus.len())];
                let cut = r.below(len + 1);
                let from = r.below(other.len() + 1);
                data.truncate(cut);
                data.extend_from_slice(&other[from..]);
            }
            // Overwrite four or eight bytes with an extreme little- or big-endian integer.
            8 if len >= 4 => {
                let width = if len >= 8 && r.one_in(2) { 8 } else { 4 };
                let at = r.below(len - width + 1);
                let value: u64 = [0, 1, u64::MAX, u64::from(u32::MAX), 1 << 31, 1 << 63][r.below(6)];
                let bytes = if r.one_in(2) { value.to_le_bytes() } else { value.to_be_bytes() };
                data[at..at + width].copy_from_slice(&bytes[..width]);
            }
            // Text: replace an ASCII digit run with an extreme number.
            9 => {
                if let Some(at) = (0..len).map(|_| r.below(len)).find(|&i| data[i].is_ascii_digit()) {
                    let end = (at..len).find(|&i| !data[i].is_ascii_digit()).unwrap_or(len);
                    let replacement: &[u8] = [
                        &b"0"[..],
                        b"4294967296",
                        b"18446744073709551616",
                        b"99999999999999999999999",
                        b"1e400",
                    ][r.below(5)];
                    data.splice(at..end, replacement.iter().copied());
                }
            }
            // Text: swap two bytes (reorders delimiters).
            10 if len > 1 => {
                let (a, b) = (r.below(len), r.below(len));
                data.swap(a, b);
            }
            // Deep nesting: wrap a region in many openers.
            11 => {
                let at = r.below(len + 1);
                let opener = [b'[', b'{', b'(', b'"'][r.below(4)];
                let most = if r.one_in(4) { 4096 } else { 64 };
                let n = 1 + r.below(most);
                data.splice(at..at, std::iter::repeat(opener).take(n));
            }
            // Random bytes appended.
            _ => {
                let n = 1 + r.below(8);
                for _ in 0..n {
                    data.push(r.next_u64() as u8);
                }
            }
        }
    }
}

/// How a [`fuzz`] run is bounded.
#[derive(Debug, Clone)]
pub struct FuzzConfig {
    /// Names the target in failure messages.
    pub name: String,
    /// Mutated cases to run (after the corpus itself). Overridden by `CU_FUZZ_ITERS`.
    pub iterations: usize,
    /// Seed for the whole run. Overridden by `CU_FUZZ_SEED`.
    pub seed: u64,
    /// The longest a single case may take.
    pub max_case_time: Duration,
    /// The largest single allocation a case may make on the calling thread. Only enforced
    /// when [`PeakAlloc`] is the global allocator.
    pub max_alloc: usize,
    /// Cap on generated input length.
    pub max_len: usize,
}

impl FuzzConfig {
    /// Defaults: 2,000 iterations, a fixed seed, 2 s per case, 256 MiB per allocation.
    pub fn new(name: impl Into<String>) -> Self {
        FuzzConfig {
            name: name.into(),
            iterations: 2_000,
            seed: 0x00C0_FFEE,
            max_case_time: Duration::from_secs(2),
            max_alloc: 256 << 20,
            max_len: 1 << 20,
        }
    }

    /// Set the number of mutated cases.
    pub fn iterations(mut self, n: usize) -> Self {
        self.iterations = n;
        self
    }

    /// Set the seed.
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }

    /// Set the per-case time limit.
    pub fn max_case_time(mut self, limit: Duration) -> Self {
        self.max_case_time = limit;
        self
    }

    /// Set the per-allocation limit.
    pub fn max_alloc(mut self, bytes: usize) -> Self {
        self.max_alloc = bytes;
        self
    }

    /// Set the input length cap.
    pub fn max_len(mut self, bytes: usize) -> Self {
        self.max_len = bytes;
        self
    }

    fn effective(&self) -> (usize, u64) {
        let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
        let iterations = env("CU_FUZZ_ITERS").map_or(self.iterations, |n| n as usize);
        (iterations, env("CU_FUZZ_SEED").unwrap_or(self.seed))
    }
}

/// Run `target` on every corpus entry, then on `config.iterations` mutated inputs, failing
/// the test (with the seed, case number and a hex prefix of the input) on the first panic,
/// over-long case or oversized allocation. Returns the number of cases run.
pub fn fuzz(config: &FuzzConfig, corpus: &[Vec<u8>], mut target: impl FnMut(&[u8])) -> usize {
    let (iterations, seed) = config.effective();
    let mut mutator = Mutator::new(seed).max_len(config.max_len);
    let mut run = |case: usize, input: &[u8]| {
        let started = Instant::now();
        let (outcome, stats) = PeakAlloc::measure(|| catch_unwind(AssertUnwindSafe(|| target(input))));
        let elapsed = started.elapsed();
        let fail = |why: String| -> ! {
            panic!(
                "fuzz target {:?} {why} on case {case} (seed {seed:#x}, {} bytes, starts {})",
                config.name,
                input.len(),
                hex_prefix(input, 48)
            )
        };
        if let Err(panic) = outcome {
            let msg = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            fail(format!("panicked ({msg})"));
        }
        if elapsed > config.max_case_time {
            fail(format!("took {elapsed:?} (limit {:?})", config.max_case_time));
        }
        if stats.largest > config.max_alloc {
            fail(format!("allocated {} bytes at once (limit {})", stats.largest, config.max_alloc));
        }
    };
    for (i, input) in corpus.iter().enumerate() {
        run(i, input);
    }
    for i in 0..iterations {
        let input = mutator.next(corpus);
        run(corpus.len() + i, &input);
    }
    corpus.len() + iterations
}

fn hex_prefix(bytes: &[u8], n: usize) -> String {
    let mut s: String = bytes.iter().take(n).map(|b| format!("{b:02x}")).collect();
    if bytes.len() > n {
        s.push('…');
    }
    s
}

/// Allocation statistics for one [`PeakAlloc::measure`] scope, on the calling thread only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllocStats {
    /// The largest single allocation (or reallocation target) requested.
    pub largest: usize,
    /// Total bytes requested, counting every allocation and growth.
    pub total: usize,
}

thread_local! {
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    static LARGEST: Cell<usize> = const { Cell::new(0) };
    static TOTAL: Cell<usize> = const { Cell::new(0) };
}

/// A global allocator that forwards to the system allocator and, inside
/// [`PeakAlloc::measure`], records the calling thread's allocation sizes. Install it in a test
/// binary with `#[global_allocator] static A: PeakAlloc = PeakAlloc;`. Tracking is per thread,
/// so parallel tests do not disturb each other; work a target hands to other threads is not
/// counted.
pub struct PeakAlloc;

impl PeakAlloc {
    /// Run `f`, returning its result and what it allocated on this thread. Returns zeroes when
    /// `PeakAlloc` is not the global allocator.
    pub fn measure<T>(f: impl FnOnce() -> T) -> (T, AllocStats) {
        let was = TRACKING.with(|t| t.replace(true));
        let saved = (LARGEST.with(|l| l.replace(0)), TOTAL.with(|t| t.replace(0)));
        let out = f();
        let stats = AllocStats { largest: LARGEST.with(Cell::get), total: TOTAL.with(Cell::get) };
        TRACKING.with(|t| t.set(was));
        LARGEST.with(|l| l.set(saved.0.max(stats.largest)));
        TOTAL.with(|t| t.set(saved.1.saturating_add(stats.total)));
        (out, stats)
    }

    #[inline]
    fn note(size: usize) {
        // `try_with`: the thread-locals may already be gone while a thread is exiting.
        if TRACKING.try_with(Cell::get).unwrap_or(false) {
            let _ = LARGEST.try_with(|l| l.set(l.get().max(size)));
            let _ = TOTAL.try_with(|t| t.set(t.get().saturating_add(size)));
        }
    }
}

// SAFETY: every call is forwarded unchanged to the system allocator; the only extra work is
// updating `const`-initialised thread-locals, which never allocate.
unsafe impl GlobalAlloc for PeakAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        Self::note(layout.size());
        System.alloc(layout)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        Self::note(layout.size());
        System.alloc_zeroed(layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        Self::note(new_size);
        System.realloc(ptr, layout, new_size)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}

/// Text nested `depth` times: `open` repeated, then `inner`, then `close` repeated.
pub fn nested(open: &str, inner: &str, close: &str, depth: usize) -> String {
    let mut s = String::with_capacity((open.len() + close.len()) * depth + inner.len());
    for _ in 0..depth {
        s.push_str(open);
    }
    s.push_str(inner);
    for _ in 0..depth {
        s.push_str(close);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutations_are_deterministic_per_seed() {
        let corpus = vec![b"hello world".to_vec(), vec![0, 1, 2, 3, 4, 5, 6, 7, 8]];
        let a: Vec<_> = {
            let mut m = Mutator::new(7);
            (0..50).map(|_| m.next(&corpus)).collect()
        };
        let b: Vec<_> = {
            let mut m = Mutator::new(7);
            (0..50).map(|_| m.next(&corpus)).collect()
        };
        assert_eq!(a, b);
        assert!(a.iter().any(|x| !corpus.contains(x)), "mutations change something");
    }

    #[test]
    fn length_cap_holds() {
        let corpus = vec![vec![7u8; 1000]];
        let mut m = Mutator::new(1).max_len(1200);
        assert!((0..500).all(|_| m.next(&corpus).len() <= 1200));
    }

    #[test]
    fn panics_are_reported_with_the_case() {
        let result = catch_unwind(|| {
            fuzz(&FuzzConfig::new("t").iterations(10), &[b"x".to_vec()], |b| {
                assert!(b != b"x", "boom");
            })
        });
        let msg = result.unwrap_err().downcast::<String>().unwrap();
        assert!(msg.contains("panicked (boom)") && msg.contains("case 0"), "{msg}");
    }

    #[test]
    fn slow_cases_are_reported() {
        let result = catch_unwind(|| {
            let config = FuzzConfig::new("slow").iterations(0).max_case_time(Duration::from_millis(1));
            fuzz(&config, &[vec![]], |_| std::thread::sleep(Duration::from_millis(20)))
        });
        assert!(result.unwrap_err().downcast::<String>().unwrap().contains("took"));
    }

    #[test]
    fn nesting_helper() {
        assert_eq!(nested("[", "1", "]", 3), "[[[1]]]");
    }
}
