//! Differences between two trajectories of the same script.
//!
//! [`Trajectory::diff`] compares a baseline run `a` with a new run `b`:
//!
//! * **structure** — the action sequences are aligned (longest common subsequence under
//!   lenient matching, so one inserted or dropped action does not misalign the rest) and
//!   actions present in only one run are reported;
//! * **results** — an aligned action that succeeded in one run and failed in the other, or
//!   failed differently;
//! * **timing** — aligned actions that got slower (call duration, or the gap before the call),
//!   by more than both a ratio and an absolute floor so noise on microsecond calls is ignored;
//! * **observations** — where the screen or accessibility tree seen before an aligned action
//!   differs between the runs, quantified with [`frame_difference`] and [`tree_similarity`].
//!
//! ```
//! use cu_core::{mock::MockComputer, Action, Point};
//! use cu_record::{DiffOptions, RecordOptions, RecordingBackend, Sink};
//!
//! let run = |x: f64| {
//!     let mock = MockComputer::new();
//!     let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, RecordOptions::default()).unwrap();
//!     b.perform(&Action::click(Point::new(x, 10.0))).unwrap();
//!     rec.finish().unwrap().trajectory.unwrap()
//! };
//! let (baseline, same, moved) = (run(10.0), run(11.0), run(500.0));
//! assert!(baseline.diff(&same, &DiffOptions::default()).is_equivalent());
//! assert!(!baseline.diff(&moved, &DiffOptions::default()).is_equivalent());
//! ```

use std::fmt;
use std::time::Duration;

use crate::event::{Call, EventKind, FrameRef, Outcome, Ret, TreeRef};
use crate::matching::calls_match_lenient;
use crate::replayer::{frame_difference, tree_similarity};
use crate::report::describe_call;
use crate::stats::fmt_dur;
use crate::trajectory::Trajectory;

/// Thresholds for [`Trajectory::diff`].
#[derive(Debug, Clone, PartialEq)]
pub struct DiffOptions {
    /// How far (points) coordinates may differ between runs and still be the same action.
    pub point_tolerance: f64,
    /// A timing counts as changed when it differs by more than this factor...
    pub slow_ratio: f64,
    /// ...and by more than this much.
    pub slow_floor: Duration,
    /// Compare the frames and trees observed before each aligned action.
    pub compare_observations: bool,
    /// Frames differing by more than this ([`frame_difference`], 0..1) are divergent.
    pub frame_tolerance: f64,
    /// Trees less similar than this ([`tree_similarity`], 0..1) are divergent.
    pub min_tree_similarity: f64,
}

impl Default for DiffOptions {
    fn default() -> Self {
        DiffOptions {
            point_tolerance: 4.0,
            slow_ratio: 1.5,
            slow_floor: Duration::from_millis(20),
            compare_observations: true,
            frame_tolerance: 0.01,
            min_tree_similarity: 0.98,
        }
    }
}

/// An action present in only one of the runs.
#[derive(Debug, Clone, PartialEq)]
pub enum StructuralDiff {
    /// In the baseline at action index `index`, not in the new run.
    Missing { index: usize, call: Call },
    /// In the new run at action index `index`, not in the baseline.
    Extra { index: usize, call: Call },
}

/// An aligned action whose outcome changed. Outcomes are `"ok"` or `"<code>: <message>"`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultDiff {
    pub index_a: usize,
    pub index_b: usize,
    pub call: Call,
    pub a: String,
    pub b: String,
}

/// Which timing changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingKind {
    /// The call's own duration.
    Duration,
    /// The time between the previous action's end and this one's start.
    Gap,
    /// The whole run.
    Total,
}

/// A timing that changed beyond the thresholds.
#[derive(Debug, Clone, PartialEq)]
pub struct TimingDiff {
    pub kind: TimingKind,
    /// Action indices in each run (`None` for [`TimingKind::Total`]).
    pub index: Option<(usize, usize)>,
    pub call: Option<Call>,
    pub a: Duration,
    pub b: Duration,
}

impl TimingDiff {
    /// Whether the new run is the slower one.
    pub fn is_regression(&self) -> bool {
        self.b > self.a
    }
}

/// What differed in an observation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ObservationKind {
    /// The screens differ by this much (0..1).
    Frame { difference: f64 },
    /// The trees are this similar (0..1).
    Tree { similarity: f64 },
    /// One run observed a frame or tree here and the other did not (`true`: only the baseline).
    Unpaired { frame: bool, only_in_a: bool },
}

/// A divergent observation before an aligned action (or after the last one).
#[derive(Debug, Clone, PartialEq)]
pub struct ObservationDiff {
    /// Action indices in each run this observation precedes; `None` for the state after the
    /// last aligned action.
    pub before: Option<(usize, usize)>,
    pub kind: ObservationKind,
}

/// The result of [`Trajectory::diff`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TrajectoryDiff {
    pub actions_a: usize,
    pub actions_b: usize,
    /// Aligned action pairs.
    pub matched: usize,
    pub structural: Vec<StructuralDiff>,
    pub results: Vec<ResultDiff>,
    pub timing: Vec<TimingDiff>,
    pub observations: Vec<ObservationDiff>,
    pub total_a: Duration,
    pub total_b: Duration,
}

impl TrajectoryDiff {
    /// The runs did the same things, got the same results, and saw the same screens and trees.
    /// Timing is not part of equivalence; see [`regressions`](Self::regressions).
    pub fn is_equivalent(&self) -> bool {
        self.structural.is_empty() && self.results.is_empty() && self.observations.is_empty()
    }

    /// Timings where the new run is slower beyond the thresholds.
    pub fn regressions(&self) -> impl Iterator<Item = &TimingDiff> {
        self.timing.iter().filter(|t| t.is_regression())
    }

    /// Timings where the new run is faster beyond the thresholds.
    pub fn improvements(&self) -> impl Iterator<Item = &TimingDiff> {
        self.timing.iter().filter(|t| !t.is_regression())
    }
}

impl fmt::Display for TrajectoryDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{} vs {} actions, {} aligned; total {} vs {}",
            self.actions_a,
            self.actions_b,
            self.matched,
            fmt_dur(self.total_a),
            fmt_dur(self.total_b)
        )?;
        for s in &self.structural {
            match s {
                StructuralDiff::Missing { index, call } => {
                    writeln!(f, "- missing  a#{index}: {}", describe_call(call))?
                }
                StructuralDiff::Extra { index, call } => {
                    writeln!(f, "+ extra    b#{index}: {}", describe_call(call))?
                }
            }
        }
        for r in &self.results {
            writeln!(
                f,
                "! result   a#{} b#{}: {} — {} → {}",
                r.index_a,
                r.index_b,
                describe_call(&r.call),
                r.a,
                r.b
            )?;
        }
        for o in &self.observations {
            let at = match o.before {
                Some((a, b)) => format!("before a#{a} b#{b}"),
                None => "at the end".to_string(),
            };
            match o.kind {
                ObservationKind::Frame { difference } => {
                    writeln!(f, "~ screen   {at}: differs by {:.2}%", difference * 100.0)?
                }
                ObservationKind::Tree { similarity } => {
                    writeln!(f, "~ tree     {at}: {:.1}% similar", similarity * 100.0)?
                }
                ObservationKind::Unpaired { frame, only_in_a } => writeln!(
                    f,
                    "~ {}   {at}: only observed in {}",
                    if frame { "screen" } else { "tree  " },
                    if only_in_a { "a" } else { "b" }
                )?,
            }
        }
        for t in &self.timing {
            let what = match (t.kind, &t.call, t.index) {
                (TimingKind::Total, ..) => "total".to_string(),
                (kind, Some(call), Some((a, b))) => format!(
                    "a#{a} b#{b} {} ({})",
                    describe_call(call),
                    if kind == TimingKind::Gap { "gap before" } else { "duration" }
                ),
                _ => "timing".to_string(),
            };
            writeln!(
                f,
                "{} {what}: {} → {}",
                if t.is_regression() { "▲ slower  " } else { "▼ faster  " },
                fmt_dur(t.a),
                fmt_dur(t.b)
            )?;
        }
        if self.is_equivalent() && self.timing.is_empty() {
            writeln!(f, "no differences")?;
        }
        Ok(())
    }
}

/// One action with what was observed since the previous action.
struct Step<'a> {
    call: &'a Call,
    result: &'a Outcome,
    dur_us: u64,
    /// Time since the previous action ended (0 for the first).
    gap_us: u64,
    frame: Option<&'a FrameRef>,
    tree: Option<&'a TreeRef>,
}

/// The actions of `t`, plus the observations after the last one.
fn steps(t: &Trajectory) -> (Vec<Step<'_>>, Option<&FrameRef>, Option<&TreeRef>) {
    let mut out = Vec::new();
    let (mut frame, mut tree) = (None, None);
    let mut prev_end: Option<u64> = None;
    for e in &t.events {
        match &e.kind {
            EventKind::Frame(f) if f.frame.stored => frame = Some(&f.frame),
            EventKind::Call(c) => {
                match &c.result {
                    Outcome::Ok(Ret::Frame(f)) if f.stored => frame = Some(f),
                    Outcome::Ok(Ret::Tree(r)) if r.stored => tree = Some(r),
                    _ => {}
                }
                if c.call.is_action() {
                    out.push(Step {
                        call: &c.call,
                        result: &c.result,
                        dur_us: c.dur_us,
                        gap_us: prev_end.map_or(0, |p| e.t_us.saturating_sub(p)),
                        frame: frame.take(),
                        tree: tree.take(),
                    });
                    prev_end = Some(e.end_us());
                }
            }
            _ => {}
        }
    }
    (out, frame, tree)
}

/// Longest common subsequence of two action lists under `same`; pairs of matched indices.
fn align(a: &[Step<'_>], b: &[Step<'_>], same: impl Fn(&Call, &Call) -> bool) -> Vec<(usize, usize)> {
    let (n, m) = (a.len(), b.len());
    // Common prefix and suffix first: identical runs then cost O(n), and the quadratic table
    // is only built for the part that actually differs.
    let mut head = 0;
    while head < n && head < m && same(a[head].call, b[head].call) {
        head += 1;
    }
    let mut tail = 0;
    while tail < n - head && tail < m - head && same(a[n - 1 - tail].call, b[m - 1 - tail].call) {
        tail += 1;
    }
    let (ra, rb) = (&a[head..n - tail], &b[head..m - tail]);
    let mut pairs: Vec<(usize, usize)> = (0..head).map(|i| (i, i)).collect();
    if !ra.is_empty() && !rb.is_empty() {
        if (ra.len() as u64) * (rb.len() as u64) <= 16_000_000 {
            let w = rb.len() + 1;
            let mut table = vec![0u32; (ra.len() + 1) * w];
            for i in (0..ra.len()).rev() {
                for j in (0..rb.len()).rev() {
                    table[i * w + j] = if same(ra[i].call, rb[j].call) {
                        table[(i + 1) * w + j + 1] + 1
                    } else {
                        table[(i + 1) * w + j].max(table[i * w + j + 1])
                    };
                }
            }
            let (mut i, mut j) = (0, 0);
            while i < ra.len() && j < rb.len() {
                if same(ra[i].call, rb[j].call) {
                    pairs.push((head + i, head + j));
                    i += 1;
                    j += 1;
                } else if table[(i + 1) * w + j] >= table[i * w + j + 1] {
                    i += 1;
                } else {
                    j += 1;
                }
            }
        } else {
            // Enormous, very different runs: a bounded greedy scan instead of a huge table.
            let (mut i, mut j) = (0, 0);
            while i < ra.len() && j < rb.len() {
                if same(ra[i].call, rb[j].call) {
                    pairs.push((head + i, head + j));
                    i += 1;
                    j += 1;
                } else if let Some(k) =
                    (1..=32).find(|k| j + k < rb.len() && same(ra[i].call, rb[j + k].call))
                {
                    j += k;
                } else {
                    i += 1;
                }
            }
        }
    }
    pairs.extend((0..tail).map(|k| (n - tail + k, m - tail + k)));
    pairs
}

fn outcome(o: &Outcome) -> String {
    match o {
        Outcome::Ok(_) => "ok".into(),
        Outcome::Err(e) => format!("{}: {}", e.code, e.message),
    }
}

fn outcome_code(o: &Outcome) -> &str {
    match o {
        Outcome::Ok(_) => "ok",
        Outcome::Err(e) => &e.code,
    }
}

impl Trajectory {
    /// Compare this (baseline) run with `other` (the new run). See the [module docs](self).
    pub fn diff(&self, other: &Trajectory, opts: &DiffOptions) -> TrajectoryDiff {
        let (sa, end_frame_a, end_tree_a) = steps(self);
        let (sb, end_frame_b, end_tree_b) = steps(other);
        let pairs = align(&sa, &sb, |x, y| calls_match_lenient(x, y, opts.point_tolerance));
        let mut d = TrajectoryDiff {
            actions_a: sa.len(),
            actions_b: sb.len(),
            matched: pairs.len(),
            total_a: self.duration(),
            total_b: other.duration(),
            ..TrajectoryDiff::default()
        };
        // Unmatched actions, in order of appearance.
        let (mut ia, mut ib) = (0, 0);
        for &(pa, pb) in pairs.iter().chain(std::iter::once(&(sa.len(), sb.len()))) {
            d.structural.extend(
                (ia..pa).map(|index| StructuralDiff::Missing { index, call: sa[index].call.clone() }),
            );
            d.structural
                .extend((ib..pb).map(|index| StructuralDiff::Extra { index, call: sb[index].call.clone() }));
            (ia, ib) = (pa + 1, pb + 1);
        }
        let changed = |a: Duration, b: Duration| {
            let (lo, hi) = (a.min(b), a.max(b));
            hi.saturating_sub(lo) > opts.slow_floor && hi.as_secs_f64() > lo.as_secs_f64() * opts.slow_ratio
        };
        let observe = |d: &mut TrajectoryDiff,
                       before: Option<(usize, usize)>,
                       frames: (Option<&FrameRef>, Option<&FrameRef>),
                       trees: (Option<&TreeRef>, Option<&TreeRef>)| {
            match frames {
                (Some(fa), Some(fb)) if fa.hash != fb.hash => {
                    if let (Ok(x), Ok(y)) = (self.frame(fa), other.frame(fb)) {
                        let difference = frame_difference(&x, &y);
                        if difference > opts.frame_tolerance {
                            d.observations.push(ObservationDiff {
                                before,
                                kind: ObservationKind::Frame { difference },
                            });
                        }
                    }
                }
                (Some(_), None) | (None, Some(_)) => d.observations.push(ObservationDiff {
                    before,
                    kind: ObservationKind::Unpaired { frame: true, only_in_a: frames.0.is_some() },
                }),
                _ => {}
            }
            match trees {
                (Some(ta), Some(tb)) if ta.hash != tb.hash => {
                    if let (Ok(x), Ok(y)) = (self.tree(ta), other.tree(tb)) {
                        let similarity = tree_similarity(&x, &y);
                        if similarity < opts.min_tree_similarity {
                            d.observations
                                .push(ObservationDiff { before, kind: ObservationKind::Tree { similarity } });
                        }
                    }
                }
                (Some(_), None) | (None, Some(_)) => d.observations.push(ObservationDiff {
                    before,
                    kind: ObservationKind::Unpaired { frame: false, only_in_a: trees.0.is_some() },
                }),
                _ => {}
            }
        };
        for &(i, j) in &pairs {
            let (x, y) = (&sa[i], &sb[j]);
            if outcome_code(x.result) != outcome_code(y.result) {
                d.results.push(ResultDiff {
                    index_a: i,
                    index_b: j,
                    call: x.call.clone(),
                    a: outcome(x.result),
                    b: outcome(y.result),
                });
            }
            for (kind, a, b) in
                [(TimingKind::Duration, x.dur_us, y.dur_us), (TimingKind::Gap, x.gap_us, y.gap_us)]
            {
                let (a, b) = (Duration::from_micros(a), Duration::from_micros(b));
                if changed(a, b) {
                    d.timing.push(TimingDiff { kind, index: Some((i, j)), call: Some(x.call.clone()), a, b });
                }
            }
            if opts.compare_observations {
                observe(&mut d, Some((i, j)), (x.frame, y.frame), (x.tree, y.tree));
            }
        }
        if opts.compare_observations && d.structural.is_empty() {
            observe(&mut d, None, (end_frame_a, end_frame_b), (end_tree_a, end_tree_b));
        }
        if changed(d.total_a, d.total_b) {
            d.timing.push(TimingDiff {
                kind: TimingKind::Total,
                index: None,
                call: None,
                a: d.total_a,
                b: d.total_b,
            });
        }
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{CallRecord, ErrorInfo, Header};
    use crate::{Sink, TrajectoryWriter};
    use cu_core::{mock::MockComputer, Action, Element, Frame, Point, Rect, Tree};

    #[derive(Clone)]
    struct Act {
        x: f64,
        dur_us: u64,
        gap_us: u64,
        fail: Option<&'static str>,
        screen: u8,
        title: &'static str,
    }

    fn act(x: f64) -> Act {
        Act { x, dur_us: 1_000, gap_us: 100_000, fail: None, screen: 0, title: "OK" }
    }

    fn screen(v: u8) -> Frame {
        let mut data = MockComputer::test_pattern(64, 40, Rect::default()).data.to_vec();
        if v > 0 {
            data[..64 * 20 * 4].fill(v);
        }
        Frame::new(64, 40, 256, cu_core::PixelFormat::Bgra8, MockComputer::DISPLAY, data)
    }

    /// Each action is preceded by a screenshot and a tree.
    fn build(acts: &[Act]) -> Trajectory {
        let mut w = TrajectoryWriter::create(&Sink::Memory, Header::new("qoi")).unwrap();
        let mut t = 0u64;
        for (id, a) in acts.iter().enumerate() {
            t = t.saturating_add(a.gap_us);
            let frame = w.add_frame(&screen(a.screen), true).unwrap();
            let call = |call, result| EventKind::Call(CallRecord { id: id as u64, call, dur_us: 0, result });
            w.push(t, call(Call::Capture { options: Default::default() }, Outcome::Ok(Ret::Frame(frame))))
                .unwrap();
            let mut root = Element::new("AXWindow");
            let mut b = Element::new("AXButton");
            b.title = Some(a.title.into());
            root.children = vec![b, Element::new("AXGroup"), Element::new("AXStaticText")];
            let tree = Tree { pid: 1, app_name: "App".into(), root, truncated: false };
            let tree = w.add_tree(&tree, true).unwrap();
            w.push(t, call(Call::Tree { options: Default::default() }, Outcome::Ok(Ret::Tree(tree))))
                .unwrap();
            let result = match a.fail {
                None => Outcome::Ok(Ret::Unit),
                Some(code) => Outcome::Err(ErrorInfo { code: code.into(), message: "x".into() }),
            };
            let click = Call::Perform { action: Action::click(Point::new(a.x, 5.0)) };
            w.push(t, EventKind::Call(CallRecord { id: id as u64, call: click, dur_us: a.dur_us, result }))
                .unwrap();
            t = t.saturating_add(a.dur_us);
        }
        w.finish(t).unwrap().unwrap()
    }

    fn base() -> Vec<Act> {
        (0..6).map(|i| act(f64::from(i) * 100.0)).collect()
    }

    #[test]
    fn identical_and_jittered_runs_are_equivalent() {
        let a = build(&base());
        let d = a.diff(&a, &DiffOptions::default());
        assert!(d.is_equivalent() && d.timing.is_empty(), "{d}");
        assert_eq!((d.actions_a, d.actions_b, d.matched), (6, 6, 6));
        assert!(d.to_string().contains("no differences"));
        // A couple of points and a few hundred microseconds of noise change nothing.
        let mut noisy = base();
        for (i, n) in noisy.iter_mut().enumerate() {
            n.x += 2.0;
            n.dur_us += 300 * i as u64;
            n.gap_us += 9_000;
        }
        let d = a.diff(&build(&noisy), &DiffOptions::default());
        assert!(d.is_equivalent() && d.timing.is_empty(), "{d}");
    }

    #[test]
    fn inserted_and_dropped_actions_do_not_misalign_the_rest() {
        let a = build(&base());
        let mut acts = base();
        acts.insert(2, act(950.0));
        acts.remove(5); // the original fourth action (x = 400)
        let d = a.diff(&build(&acts), &DiffOptions { compare_observations: false, ..Default::default() });
        assert_eq!(d.matched, 5);
        assert_eq!(d.structural.len(), 2, "{d}");
        assert!(matches!(&d.structural[0], StructuralDiff::Extra { index: 2, .. }));
        assert!(matches!(&d.structural[1], StructuralDiff::Missing { index: 4, .. }));
        assert!(!d.is_equivalent());
        let text = d.to_string();
        assert!(
            text.contains("+ extra    b#2: click at (950, 5)") && text.contains("- missing  a#4"),
            "{text}"
        );
        // Completely different runs and empty runs.
        let other: Vec<Act> = (0..3).map(|i| act(5000.0 + f64::from(i) * 50.0)).collect();
        let d = a.diff(&build(&other), &DiffOptions::default());
        assert_eq!((d.matched, d.structural.len()), (0, 9));
        let empty = build(&[]);
        assert!(empty.diff(&empty, &DiffOptions::default()).is_equivalent());
        assert_eq!(a.diff(&empty, &DiffOptions::default()).structural.len(), 6);
    }

    #[test]
    fn result_changes_are_reported() {
        let a = build(&base());
        let mut acts = base();
        acts[3].fail = Some("stale_element");
        let d = a.diff(&build(&acts), &DiffOptions::default());
        assert_eq!(d.results.len(), 1);
        assert_eq!(
            (d.results[0].index_a, d.results[0].a.as_str(), d.results[0].b.as_str()),
            (3, "ok", "stale_element: x")
        );
        assert!(!d.is_equivalent());
        // Failing the same way in both runs is not a difference; failing differently is.
        let d = build(&acts).diff(&build(&acts), &DiffOptions::default());
        assert!(d.results.is_empty());
        let mut other = acts.clone();
        other[3].fail = Some("timeout");
        assert_eq!(build(&acts).diff(&build(&other), &DiffOptions::default()).results.len(), 1);
    }

    #[test]
    fn timing_regressions_need_both_ratio_and_floor() {
        let a = build(&base());
        let mut acts = base();
        acts[1].dur_us = 80_000; // 1ms → 80ms: regression
        acts[2].dur_us = 3_000; // 1ms → 3ms: 3x, but under the 20ms floor
        acts[4].gap_us = 400_000; // 100ms → 400ms gap
        acts[5].gap_us = 125_000; // +25ms, but only 1.25x
        let d = a.diff(&build(&acts), &DiffOptions::default());
        assert!(d.is_equivalent(), "timing is not equivalence: {d}");
        let regs: Vec<_> = d.regressions().map(|t| (t.kind, t.index)).collect();
        // (The run as a whole is two thirds slower, which is flagged too.)
        assert_eq!(
            regs,
            [
                (TimingKind::Duration, Some((1, 1))),
                (TimingKind::Gap, Some((4, 4))),
                (TimingKind::Total, None)
            ]
        );
        assert_eq!(d.improvements().count(), 0);
        // The other way round they are improvements.
        let d = build(&acts).diff(&a, &DiffOptions::default());
        assert_eq!((d.regressions().count(), d.improvements().count()), (0, 3));
        // A slower run overall is flagged as a whole.
        let mut slow = base();
        slow.iter_mut().for_each(|s| s.gap_us = 180_000);
        let d = a.diff(&build(&slow), &DiffOptions::default());
        assert!(d.regressions().any(|t| t.kind == TimingKind::Total), "{d}");
        assert!(d.to_string().contains("▲ slower"));
    }

    #[test]
    fn divergent_observations_are_quantified() {
        let a = build(&base());
        let mut acts = base();
        acts[2].screen = 255; // half the screen repainted before action 2
        acts[4].title = "Cancel"; // one of four elements relabelled before action 4
        let d = a.diff(&build(&acts), &DiffOptions::default());
        assert_eq!(d.observations.len(), 2, "{d}");
        assert_eq!(d.observations[0].before, Some((2, 2)));
        assert!(matches!(d.observations[0].kind, ObservationKind::Frame { difference } if difference > 0.1));
        assert_eq!(d.observations[1].before, Some((4, 4)));
        assert!(matches!(d.observations[1].kind, ObservationKind::Tree { similarity } if similarity < 0.9));
        assert!(!d.is_equivalent());
        // Thresholds are adjustable, and observation comparison can be switched off.
        let lax = DiffOptions { frame_tolerance: 0.9, min_tree_similarity: 0.1, ..Default::default() };
        assert!(a.diff(&build(&acts), &lax).is_equivalent());
        let off = DiffOptions { compare_observations: false, ..Default::default() };
        assert!(a.diff(&build(&acts), &off).is_equivalent());
    }

    #[test]
    fn hostile_numbers_do_not_overflow() {
        let mut acts = base();
        acts[0].dur_us = u64::MAX;
        acts[1].gap_us = u64::MAX / 2;
        acts[2].dur_us = u64::MAX;
        let t = build(&acts);
        let d = build(&base()).diff(&t, &DiffOptions::default());
        assert!(d.regressions().count() >= 2);
        let _ = d.to_string();
    }
}
