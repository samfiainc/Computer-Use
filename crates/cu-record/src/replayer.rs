//! [`Replayer`]: re-execute a recorded trajectory's actions against a live [`Backend`].

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cu_core::{Backend, CaptureOptions, Element, ElementId, Error, Frame, Point, Rect, Tree, TreeOptions};

use crate::event::{Call, ErrorInfo, EventKind, FrameReason, FrameRef, Outcome, Ret, TreeRef};
use crate::hash::ContentHash;
use crate::trajectory::Trajectory;

/// What to do when verification fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnMismatch {
    /// Do not execute the step; stop the run.
    #[default]
    Stop,
    /// Record the failure and execute anyway.
    Warn,
}

/// Pre-step verification settings.
#[derive(Debug, Clone)]
pub struct Verify {
    /// Maximum mean absolute RGB difference between the live and recorded screen, as a
    /// fraction of full scale (0.0 identical, 1.0 inverted). `None` skips the frame check.
    pub frame_tolerance: Option<f64>,
    /// Minimum similarity (0..=1, Jaccard over element role+label multisets) between the live
    /// and recorded tree. `None` skips the tree check.
    pub min_tree_similarity: Option<f64>,
    /// Keep re-checking for this long before giving up (UIs take time to settle).
    pub timeout: Duration,
    pub poll: Duration,
    pub on_mismatch: OnMismatch,
}

impl Default for Verify {
    fn default() -> Self {
        Verify {
            frame_tolerance: Some(0.02),
            min_tree_similarity: Some(0.8),
            timeout: Duration::from_secs(2),
            poll: Duration::from_millis(100),
            on_mismatch: OnMismatch::Stop,
        }
    }
}

/// [`Replayer`] configuration. The default replays in real time with re-resolution on and no verification.
#[derive(Debug, Clone)]
pub struct ReplayerOptions {
    /// Playback speed relative to the recording: 1.0 real time, 2.0 twice as fast. 0.0 (or any
    /// non-positive or infinite value) runs steps back to back.
    pub speed: f64,
    /// Upper bound on any single inter-step wait.
    pub max_gap: Duration,
    pub verify: Option<Verify>,
    /// Re-resolve stale element ids against the live tree.
    pub re_resolve: bool,
    /// Move recorded coordinates with the element that was under them.
    pub retarget_points: bool,
    /// Skip actions that failed in the recording.
    pub skip_failed: bool,
    /// Stop at the first step that fails.
    pub stop_on_error: bool,
}

impl Default for ReplayerOptions {
    fn default() -> Self {
        ReplayerOptions {
            speed: 1.0,
            max_gap: Duration::from_secs(5),
            verify: None,
            re_resolve: true,
            retarget_points: false,
            skip_failed: true,
            stop_on_error: true,
        }
    }
}

/// What identifies a UI element across runs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ElementDescriptor {
    pub role: String,
    pub subrole: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub identifier: Option<String>,
    pub value: Option<String>,
    pub frame: Option<Rect>,
    /// Roles from the root down to the parent.
    pub ancestors: Vec<String>,
}

impl ElementDescriptor {
    /// Describe `e`, given its ancestors' roles from the root down.
    pub fn from_element(e: &Element, ancestors: Vec<String>) -> Self {
        ElementDescriptor {
            role: e.role.clone(),
            subrole: e.subrole.clone(),
            title: e.title.clone(),
            description: e.description.clone(),
            identifier: e.identifier.clone(),
            value: e.value.clone(),
            frame: e.frame,
            ancestors,
        }
    }

    /// Whether the element carries anything that identifies it beyond its role and position.
    fn is_distinctive(&self) -> bool {
        [&self.title, &self.description, &self.identifier]
            .iter()
            .any(|s| s.as_deref().is_some_and(|s| !s.is_empty()))
    }

    /// Similarity score; 0 means "certainly not this element".
    pub fn score(&self, e: &Element, ancestors: &[String]) -> f64 {
        if e.role != self.role {
            return 0.0;
        }
        let mut s = 1.0;
        let text = |a: &Option<String>, b: &Option<String>, w: f64| match (a.as_deref(), b.as_deref()) {
            (Some(a), Some(b)) if !a.is_empty() && a == b => w,
            (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => -w / 2.0,
            _ => 0.0,
        };
        match (self.identifier.as_deref(), e.identifier.as_deref()) {
            (Some(a), Some(b)) if a == b => s += 10.0,
            (Some(_), Some(_)) => return 0.0,
            _ => {}
        }
        s += text(&self.title, &e.title, 4.0);
        s += text(&self.description, &e.description, 3.0);
        // A label carried in a different field still conflicts: a field recorded with the title
        // "Name" is not the field now described as "Email" (cu-query's `Locator` compares
        // labels the same way). Same penalty as a differing title.
        fn label<'a>(t: &'a Option<String>, d: &'a Option<String>) -> Option<&'a str> {
            t.as_deref().filter(|s| !s.is_empty()).or(d.as_deref().filter(|s| !s.is_empty()))
        }
        let both = |a: &Option<String>, b: &Option<String>| {
            a.as_deref().is_some_and(|s| !s.is_empty()) && b.as_deref().is_some_and(|s| !s.is_empty())
        };
        let compared = both(&self.title, &e.title) || both(&self.description, &e.description);
        if let (Some(a), Some(b), false) =
            (label(&self.title, &self.description), label(&e.title, &e.description), compared)
        {
            if a != b {
                s -= 2.0;
            }
        }
        s += text(&self.subrole, &e.subrole, 0.5);
        if self.value.is_some() && self.value == e.value {
            s += 0.5;
        }
        if let (Some(a), Some(b)) = (self.frame, e.frame) {
            s += 2.0 * (-a.center().distance(b.center()) / 200.0).exp();
        }
        if !self.ancestors.is_empty() && self.ancestors == ancestors {
            s += 1.0;
        }
        s.max(0.0)
    }

    /// The best-matching element in `root`'s subtree with a usable id, if it scores high enough.
    pub fn find_in<'a>(&self, root: &'a Element) -> Option<&'a Element> {
        let min = if self.is_distinctive() { 3.0 } else { 3.5 };
        let mut best: Option<(f64, &Element)> = None;
        let mut path: Vec<String> = Vec::new();
        for (e, depth) in root.iter() {
            path.truncate(depth);
            let s = self.score(e, &path);
            if s >= min && best.is_none_or(|(b, _)| s > b) {
                best = Some((s, e));
            }
            path.push(e.role.clone());
        }
        best.map(|(_, e)| e)
    }
}

/// One recorded action, with what was known just before it.
#[derive(Debug, Clone)]
pub struct ReplayStep {
    pub index: usize,
    pub call_id: u64,
    pub t_us: u64,
    pub call: Call,
    pub recorded_ok: bool,
    /// The screen as recorded right before the action, if stored.
    pub expect_frame: Option<FrameRef>,
    /// Capture options to reproduce `expect_frame`.
    pub capture_options: CaptureOptions,
    /// The latest stored tree recorded since the previous action.
    pub expect_tree: Option<TreeRef>,
    /// The targeted element, for accessibility actions.
    pub target: Option<ElementDescriptor>,
    /// The element under the primary point in the latest recorded tree, for pointer actions.
    pub point_target: Option<ElementDescriptor>,
}

/// How a step ended.
#[derive(Debug, Clone, PartialEq)]
pub enum StepStatus {
    Ok,
    /// The action returned an error.
    Failed(ErrorInfo),
    /// Not executed (e.g. it failed in the recording and `skip_failed` is set).
    Skipped(String),
    /// Verification failed with [`OnMismatch::Stop`]; not executed.
    VerifyFailed,
}

/// Result of pre-step verification.
#[derive(Debug, Clone, PartialEq)]
pub struct VerifyResult {
    pub frame_diff: Option<f64>,
    pub tree_similarity: Option<f64>,
    pub passed: bool,
    pub attempts: u32,
}

/// What happened to one step.
#[derive(Debug, Clone, PartialEq)]
pub struct StepOutcome {
    pub index: usize,
    /// The call actually executed, after re-resolution and retargeting.
    pub executed: Option<Call>,
    pub status: StepStatus,
    pub verify: Option<VerifyResult>,
    /// `(stale, replacement)` when an element id was re-resolved.
    pub re_resolved: Option<(ElementId, ElementId)>,
    /// `(recorded, live)` primary point when coordinates were retargeted.
    pub retargeted: Option<(Point, Point)>,
    pub waited: Duration,
    pub elapsed: Duration,
}

/// The result of [`Replayer::run`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplayRun {
    pub outcomes: Vec<StepOutcome>,
    /// Every step ran (successfully, or failed without `stop_on_error`).
    pub completed: bool,
    pub cancelled: bool,
}

impl ReplayRun {
    /// Steps that failed or did not pass verification.
    pub fn failures(&self) -> impl Iterator<Item = &StepOutcome> {
        self.outcomes.iter().filter(|o| matches!(o.status, StepStatus::Failed(_) | StepStatus::VerifyFailed))
    }
}

#[derive(Debug, Default)]
struct Ctl {
    paused: bool,
    cancelled: bool,
    permits: u32,
}

/// Thread-safe pause / resume / single-step / cancel for a running [`Replayer::run`].
#[derive(Debug, Clone, Default)]
pub struct ReplayControl {
    inner: Arc<(Mutex<Ctl>, Condvar)>,
}

impl ReplayControl {
    fn ctl(&self) -> std::sync::MutexGuard<'_, Ctl> {
        self.inner.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Pause before the next step (the current one finishes).
    pub fn pause(&self) {
        self.ctl().paused = true;
        self.inner.1.notify_all();
    }

    /// Resume after [`pause`](Self::pause).
    pub fn resume(&self) {
        self.ctl().paused = false;
        self.inner.1.notify_all();
    }

    /// While paused, allow exactly one more step.
    pub fn step_once(&self) {
        self.ctl().permits += 1;
        self.inner.1.notify_all();
    }

    /// Stop the run before the next step; waits and verification polls wake immediately.
    pub fn cancel(&self) {
        self.ctl().cancelled = true;
        self.inner.1.notify_all();
    }

    /// Whether the replay is paused.
    pub fn is_paused(&self) -> bool {
        self.ctl().paused
    }

    /// Whether the replay was cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.ctl().cancelled
    }

    /// Block until the next step may run. Returns false when cancelled.
    fn gate(&self) -> bool {
        let mut c = self.ctl();
        loop {
            if c.cancelled {
                return false;
            }
            if !c.paused {
                return true;
            }
            if c.permits > 0 {
                c.permits -= 1;
                return true;
            }
            c = self.inner.1.wait(c).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Sleep up to `d`, waking early on cancel. Returns false when cancelled.
    fn sleep(&self, d: Duration) -> bool {
        let deadline = Instant::now() + d;
        let mut c = self.ctl();
        loop {
            if c.cancelled {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            c = self.inner.1.wait_timeout(c, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// Re-executes a recorded trajectory's actions against a live [`Backend`].
///
/// Each recorded action becomes a [`ReplayStep`]. Before executing a step the replayer can:
///
/// * wait to reproduce the recorded pacing (scaled by `speed`, capped by `max_gap`);
/// * **verify** that the live screen and/or accessibility tree match what was recorded just
///   before the action, within a tolerance, polling until a timeout;
/// * **re-resolve** element ids that went stale (element handles rarely survive across runs)
///   by finding the element in the live tree that best matches the recorded one's role,
///   identifier, title, description, position, and ancestry;
/// * optionally **retarget** coordinate actions by locating the element that was under the
///   recorded point and moving the point with it.
///
/// Stepping, pausing, resuming, and cancelling from another thread go through
/// [`ReplayControl`].
pub struct Replayer {
    traj: Arc<Trajectory>,
    steps: Vec<ReplayStep>,
    pos: usize,
    opts: ReplayerOptions,
    control: ReplayControl,
    last_t: Option<u64>,
}

impl std::fmt::Debug for Replayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replayer")
            .field("steps", &self.steps.len())
            .field("pos", &self.pos)
            .finish_non_exhaustive()
    }
}

impl Replayer {
    /// Prepare the steps of `traj`. Recorded trees are loaded once here to build element
    /// descriptors.
    pub fn new(traj: Arc<Trajectory>, opts: ReplayerOptions) -> Self {
        let steps = build_steps(&traj);
        Replayer { traj, steps, pos: 0, opts, control: ReplayControl::default(), last_t: None }
    }

    /// All steps, in order.
    pub fn steps(&self) -> &[ReplayStep] {
        &self.steps
    }

    /// Index of the next step to run.
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Whether every step has run.
    pub fn is_done(&self) -> bool {
        self.pos >= self.steps.len()
    }

    /// Jump to step `index` (clamped). The next wait is skipped.
    pub fn seek(&mut self, index: usize) {
        self.pos = index.min(self.steps.len());
        self.last_t = None;
    }

    /// A handle for pausing, single-stepping, and cancelling [`run`](Self::run) from another thread.
    pub fn control(&self) -> ReplayControl {
        self.control.clone()
    }

    /// Change options between steps.
    pub fn options_mut(&mut self) -> &mut ReplayerOptions {
        &mut self.opts
    }

    /// Run the next step now (no pacing delay, ignores pause). `None` when done.
    pub fn step(&mut self, backend: &Backend) -> Option<StepOutcome> {
        let step = self.steps.get(self.pos)?.clone();
        self.pos += 1;
        self.last_t = Some(step.t_us);
        Some(self.execute(&step, backend, Duration::ZERO))
    }

    /// Run the remaining steps with pacing, verification, and control.
    pub fn run(&mut self, backend: &Backend) -> ReplayRun {
        let mut run = ReplayRun::default();
        while let Some(step) = self.steps.get(self.pos).cloned() {
            if !self.control.gate() {
                let _ = backend.input.release_all();
                run.cancelled = true;
                return run;
            }
            let wait = self.pacing(step.t_us);
            if !wait.is_zero() && !self.control.sleep(wait) {
                let _ = backend.input.release_all();
                run.cancelled = true;
                return run;
            }
            self.pos += 1;
            self.last_t = Some(step.t_us);
            let outcome = self.execute(&step, backend, wait);
            // A cancelled action (kill switch, client cancel) ends the run whatever the options
            // say, and anything the driver still holds is released.
            let cancelled = matches!(&outcome.status, StepStatus::Failed(e) if e.code == "cancelled");
            let stop = match &outcome.status {
                StepStatus::VerifyFailed => true,
                StepStatus::Failed(_) => self.opts.stop_on_error || cancelled,
                _ => false,
            };
            run.outcomes.push(outcome);
            if cancelled {
                let _ = backend.input.release_all();
                run.cancelled = true;
            }
            if stop {
                return run;
            }
        }
        run.completed = true;
        run
    }

    fn pacing(&self, t_us: u64) -> Duration {
        let Some(prev) = self.last_t else { return Duration::ZERO };
        scaled_gap(t_us.saturating_sub(prev), self.opts.speed, self.opts.max_gap)
    }

    fn execute(&self, step: &ReplayStep, backend: &Backend, waited: Duration) -> StepOutcome {
        let started = Instant::now();
        let mut out = StepOutcome {
            index: step.index,
            executed: None,
            status: StepStatus::Ok,
            verify: None,
            re_resolved: None,
            retargeted: None,
            waited,
            elapsed: Duration::ZERO,
        };
        if self.opts.skip_failed && !step.recorded_ok {
            out.status = StepStatus::Skipped("failed in the recording".into());
            return out;
        }
        if crate::redact::call_is_redacted(&step.call) {
            // The real text is not in the recording; typing the marker would be wrong.
            out.status = StepStatus::Skipped("text was redacted when recorded".into());
            return out;
        }
        if let Some(v) = &self.opts.verify {
            let result = self.verify(step, backend, v);
            let passed = result.passed;
            out.verify = Some(result);
            if !passed && v.on_mismatch == OnMismatch::Stop {
                out.status = StepStatus::VerifyFailed;
                out.elapsed = started.elapsed();
                return out;
            }
        }
        let mut call = step.call.clone();
        let mut live_tree: Option<Tree> = None;
        let mut tree = |b: &Backend| -> Option<Tree> {
            if live_tree.is_none() {
                live_tree = b.accessibility.tree(&TreeOptions::default()).ok();
            }
            live_tree.clone()
        };
        if self.opts.re_resolve {
            if let (Some(id), Some(desc)) = (call.element_id().cloned(), &step.target) {
                let stale = matches!(
                    backend.accessibility.element(&id),
                    Err(Error::StaleElement(_) | Error::NotFound(_))
                );
                if stale {
                    if let Some(new_id) =
                        tree(backend).and_then(|t| desc.find_in(&t.root).and_then(|e| e.id.clone()))
                    {
                        call.set_element_id(new_id.clone());
                        out.re_resolved = Some((id, new_id));
                    }
                }
            }
        }
        if self.opts.retarget_points {
            if let (Some(p), Some(desc)) = (call.primary_point(), &step.point_target) {
                if let (Some(old), Some(new)) =
                    (desc.frame, tree(backend).and_then(|t| desc.find_in(&t.root).and_then(|e| e.frame)))
                {
                    if old != new && old.width > 0.0 && old.height > 0.0 {
                        let map = |q: Point| {
                            Point::new(
                                new.x + (q.x - old.x) * new.width / old.width,
                                new.y + (q.y - old.y) * new.height / old.height,
                            )
                        };
                        call.map_points(map);
                        out.retargeted = Some((p, map(p)));
                    }
                }
            }
        }
        if let Err(e) = call.execute(backend) {
            out.status = StepStatus::Failed(ErrorInfo::from(&e));
        }
        out.executed = Some(call);
        out.elapsed = started.elapsed();
        out
    }

    fn verify(&self, step: &ReplayStep, backend: &Backend, v: &Verify) -> VerifyResult {
        let expect_frame =
            v.frame_tolerance.and(step.expect_frame.as_ref()).and_then(|r| self.traj.frame(r).ok());
        let expect_tree =
            v.min_tree_similarity.and(step.expect_tree.as_ref()).and_then(|r| self.traj.tree(r).ok());
        let deadline = Instant::now() + v.timeout;
        let mut attempts = 0;
        loop {
            attempts += 1;
            let frame_diff = expect_frame.as_ref().map(|exp| {
                backend.screen.capture(&step.capture_options).map_or(1.0, |live| frame_difference(exp, &live))
            });
            let tree_similarity = expect_tree.as_ref().map(|exp| {
                backend
                    .accessibility
                    .tree(&TreeOptions::default())
                    .map_or(0.0, |live| tree_similarity(exp, &live))
            });
            let passed = frame_diff.is_none_or(|d| d <= v.frame_tolerance.unwrap_or(1.0))
                && tree_similarity.is_none_or(|s| s >= v.min_tree_similarity.unwrap_or(0.0));
            if passed || Instant::now() + v.poll > deadline || !self.control.sleep(v.poll) {
                return VerifyResult { frame_diff, tree_similarity, passed, attempts };
            }
        }
    }
}

/// Mean absolute RGB difference between two frames, 0.0 (identical) to 1.0, sampled on a
/// 128x128 grid of normalized positions so frames of different resolution compare sensibly.
/// Frames whose aspect ratios differ by more than 2% count as completely different.
pub fn frame_difference(a: &Frame, b: &Frame) -> f64 {
    if a.width == 0 || a.height == 0 || b.width == 0 || b.height == 0 {
        return if (a.width, a.height) == (b.width, b.height) { 0.0 } else { 1.0 };
    }
    let ra = f64::from(a.width) / f64::from(a.height);
    let rb = f64::from(b.width) / f64::from(b.height);
    if (ra / rb - 1.0).abs() > 0.02 {
        return 1.0;
    }
    const N: u32 = 128;
    let (nx, ny) = (N.min(a.width).min(b.width), N.min(a.height).min(b.height));
    let mut total = 0u64;
    for j in 0..ny {
        for i in 0..nx {
            let (fx, fy) = ((f64::from(i) + 0.5) / f64::from(nx), (f64::from(j) + 0.5) / f64::from(ny));
            let pa = a.rgba((fx * f64::from(a.width)) as u32, (fy * f64::from(a.height)) as u32);
            let pb = b.rgba((fx * f64::from(b.width)) as u32, (fy * f64::from(b.height)) as u32);
            total += (0..3).map(|k| u64::from(pa[k].abs_diff(pb[k]))).sum::<u64>();
        }
    }
    total as f64 / (f64::from(nx) * f64::from(ny) * 3.0 * 255.0)
}

/// Jaccard similarity of two trees' (role, label) multisets: 1.0 for identical structure and
/// labels, falling as elements appear, disappear, or change label.
pub fn tree_similarity(a: &Tree, b: &Tree) -> f64 {
    fn bag(t: &Tree) -> HashMap<(String, String), u32> {
        let mut m = HashMap::new();
        for (e, _) in t.root.iter() {
            *m.entry((e.role.clone(), e.label().unwrap_or("").to_string())).or_insert(0) += 1;
        }
        m
    }
    let (x, y) = (bag(a), bag(b));
    let mut inter = 0u32;
    let mut union = 0u32;
    for (k, &n) in &x {
        let m = y.get(k).copied().unwrap_or(0);
        inter += n.min(m);
        union += n.max(m);
    }
    union += y.iter().filter(|(k, _)| !x.contains_key(*k)).map(|(_, &n)| n).sum::<u32>();
    if union == 0 {
        1.0
    } else {
        f64::from(inter) / f64::from(union)
    }
}

/// Find an element by id in a tree, with its ancestors' roles.
fn find_with_path(root: &Element, id: &ElementId) -> Option<(Element, Vec<String>)> {
    let mut path: Vec<String> = Vec::new();
    for (e, depth) in root.iter() {
        path.truncate(depth);
        if e.id.as_ref() == Some(id) {
            return Some((e.clone(), path));
        }
        path.push(e.role.clone());
    }
    None
}

fn hit_with_path(root: &Element, p: Point) -> Option<(Element, Vec<String>)> {
    let hit = root.hit_test(p)?;
    let id_path = |target: &Element| {
        let mut path: Vec<String> = Vec::new();
        for (e, depth) in root.iter() {
            path.truncate(depth);
            if std::ptr::eq(e, target) {
                return Some(path);
            }
            path.push(e.role.clone());
        }
        None
    };
    id_path(hit).map(|path| (Element { children: Vec::new(), ..hit.clone() }, path))
}

fn build_steps(traj: &Trajectory) -> Vec<ReplayStep> {
    let mut steps = Vec::new();
    let mut trees: HashMap<ContentHash, Option<Tree>> = HashMap::new();
    let mut load = |r: &TreeRef| -> Option<Tree> {
        let h = r.hash?;
        trees.entry(h).or_insert_with(|| traj.tree(r).ok()).clone()
    };
    // Running state: latest stored frame/tree since the previous action, latest tree overall,
    // and elements seen through element()/element_at() results.
    let mut seg_frame: Option<(FrameRef, CaptureOptions)> = None;
    let mut seg_tree: Option<TreeRef> = None;
    let mut last_tree: Option<TreeRef> = None;
    let mut seen: HashMap<ElementId, Element> = HashMap::new();
    let mut before: HashMap<u64, FrameRef> = HashMap::new();
    for e in &traj.events {
        if let EventKind::Frame(f) = &e.kind {
            if let (FrameReason::Before, Some(id)) = (f.reason, f.call) {
                before.insert(id, f.frame.clone());
            }
        }
    }
    for e in &traj.events {
        let Some(c) = e.as_call() else { continue };
        match (&c.call, &c.result) {
            (Call::Capture { options }, Outcome::Ok(Ret::Frame(f))) if f.stored => {
                seg_frame = Some((f.clone(), *options));
            }
            (_, Outcome::Ok(Ret::Tree(t))) if t.stored => {
                seg_tree = Some(t.clone());
                last_tree = Some(t.clone());
            }
            (_, Outcome::Ok(Ret::Element(el))) => {
                if let Some(id) = &el.id {
                    seen.insert(id.clone(), el.clone());
                }
            }
            _ => {}
        }
        if !c.call.is_action() {
            continue;
        }
        let latest = last_tree.as_ref().and_then(&mut load);
        let target = c.call.element_id().and_then(|id| {
            latest
                .as_ref()
                .and_then(|t| find_with_path(&t.root, id))
                .map(|(el, path)| ElementDescriptor::from_element(&el, path))
                .or_else(|| seen.get(id).map(|el| ElementDescriptor::from_element(el, Vec::new())))
        });
        let point_target = c
            .call
            .primary_point()
            .and_then(|p| latest.as_ref().and_then(|t| hit_with_path(&t.root, p)))
            .map(|(el, path)| ElementDescriptor::from_element(&el, path));
        let (expect_frame, capture_options) = match before.get(&c.id) {
            Some(f) if f.stored => (Some(f.clone()), CaptureOptions::default()),
            _ => match &seg_frame {
                Some((f, o)) => (Some(f.clone()), *o),
                None => (None, CaptureOptions::default()),
            },
        };
        steps.push(ReplayStep {
            index: steps.len(),
            call_id: c.id,
            t_us: e.t_us,
            call: c.call.clone(),
            recorded_ok: c.result.is_ok(),
            expect_frame,
            capture_options,
            expect_tree: seg_tree.clone(),
            target,
            point_target,
        });
        seg_frame = None;
        seg_tree = None;
    }
    steps
}

/// A recorded gap of `gap_us` played at `speed`, capped at `max`. Non-positive, NaN or infinite
/// speeds mean no wait; a speed so small that the wait overflows a `Duration` waits `max`.
fn scaled_gap(gap_us: u64, speed: f64, max: Duration) -> Duration {
    if !(speed > 0.0 && speed.is_finite()) {
        return Duration::ZERO;
    }
    // `Duration::div_f64` panics when the quotient overflows (e.g. speed 1e-300).
    Duration::try_from_secs_f64(gap_us as f64 / 1e6 / speed).map_or(max, |gap| gap.min(max))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::{mock::MockComputer, PixelFormat};

    #[test]
    fn pacing_never_panics_on_extreme_speeds() {
        let max = Duration::from_secs(5);
        assert_eq!(scaled_gap(1_000_000, 2.0, max), Duration::from_millis(500));
        assert_eq!(scaled_gap(10_000_000, 1.0, max), max);
        assert_eq!(scaled_gap(1, 1e-300, max), max);
        assert_eq!(scaled_gap(u64::MAX, f64::MIN_POSITIVE, max), max);
        for speed in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(scaled_gap(1_000_000, speed, max), Duration::ZERO, "{speed}");
        }
        assert_eq!(scaled_gap(0, 1e-300, max), Duration::ZERO);
    }

    #[test]
    fn frame_difference_scales() {
        let a = MockComputer::test_pattern(64, 40, Rect::default());
        assert_eq!(frame_difference(&a, &a), 0.0);
        let black = Frame::new(64, 40, 256, PixelFormat::Bgra8, Rect::default(), vec![0u8; 64 * 40 * 4]);
        let white = Frame::new(32, 20, 128, PixelFormat::Rgba8, Rect::default(), vec![255u8; 32 * 20 * 4]);
        assert!((frame_difference(&black, &white) - 1.0).abs() < 1e-9);
        let tall = Frame::new(10, 40, 40, PixelFormat::Bgra8, Rect::default(), vec![0u8; 1600]);
        assert_eq!(frame_difference(&black, &tall), 1.0);
    }

    #[test]
    fn descriptor_matching() {
        let tree = MockComputer::new().backend().accessibility.tree(&TreeOptions::default()).unwrap();
        let (ok, path) = find_with_path(&tree.root, &ElementId::new("mock:ok")).unwrap();
        let d = ElementDescriptor::from_element(&ok, path);
        assert_eq!(d.ancestors, ["AXApplication", "AXWindow"]);
        // Same element under a new id and slightly moved: still found.
        let mut moved = tree.root.clone();
        fn ok_mut(t: &mut Element) -> &mut Element {
            &mut t.children[0].children[1]
        }
        ok_mut(&mut moved).id = Some(ElementId::new("new:ok"));
        ok_mut(&mut moved).frame = Some(Rect::new(320.0, 410.0, 80.0, 30.0));
        assert_eq!(d.find_in(&moved).unwrap().id, Some(ElementId::new("new:ok")));
        // Retitled and far away: no confident match.
        ok_mut(&mut moved).title = Some("Cancel".into());
        ok_mut(&mut moved).frame = Some(Rect::new(1000.0, 10.0, 80.0, 30.0));
        assert!(d.find_in(&moved).is_none());
        assert!((tree_similarity(&tree, &tree) - 1.0).abs() < 1e-9);
        let other = Tree { root: moved, ..tree.clone() };
        let s = tree_similarity(&tree, &other);
        assert!(s > 0.5 && s < 1.0, "{s}");
    }
}
