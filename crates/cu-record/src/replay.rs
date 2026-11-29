//! [`ReplayBackend`]: serve a recorded trajectory back as a [`Backend`], fully offline.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use cu_core::{
    Accessibility, Action, AppControl, AppInfo, Backend, CaptureOptions, DisplayInfo, Element, ElementId,
    Error, Frame, InputDriver, Key, KeyChord, Modifiers, MouseButton, Pid, Point, ScreenCapture,
    TextRecognizer, TextRegion, Tree, TreeOptions, WindowId, WindowInfo,
};

use crate::event::{Call, CallRecord, ContextSnapshot, EventKind, FrameRef, Outcome, Ret};
use crate::hash::ContentHash;
use crate::matching::{calls_match_lenient, query_args_match};
use crate::trajectory::Trajectory;
use crate::writer::frame_ref;

/// How strictly incoming actions must match the recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchMode {
    #[default]
    Strict,
    Lenient,
}

/// [`ReplayBackend`] configuration.
#[derive(Debug, Clone)]
pub struct ReplayOptions {
    pub mode: MatchMode,
    /// Lenient mode: how far (in points) coordinates may differ and still match.
    pub point_tolerance: f64,
    /// Lenient mode: how many recorded actions may be skipped to find a match.
    pub lookahead: usize,
}

impl Default for ReplayOptions {
    fn default() -> Self {
        ReplayOptions { mode: MatchMode::Strict, point_tolerance: 4.0, lookahead: 3 }
    }
}

impl ReplayOptions {
    /// Strict matching (the default).
    pub fn strict() -> Self {
        Self::default()
    }

    /// Lenient matching with the default tolerance (4pt) and lookahead (3).
    pub fn lenient() -> Self {
        ReplayOptions { mode: MatchMode::Lenient, ..Self::default() }
    }
}

/// The kind of a [`Divergence`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DivergenceKind {
    /// The action did not match the next recorded action.
    Mismatch,
    /// Recorded actions were skipped to find a match (lenient lookahead).
    Skipped,
    /// An action arrived after the recording's last action.
    Extra,
    /// A query had no recorded answer.
    Unanswered,
}

/// One deviation from the recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Divergence {
    pub kind: DivergenceKind,
    /// The recorded call that was expected (or skipped), if any.
    pub expected: Option<Call>,
    /// The incoming call (for `Skipped`, the call that matched later).
    pub got: Call,
}

impl std::fmt::Display for Divergence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let got = serde_json::to_string(&self.got).unwrap_or_default();
        match &self.expected {
            Some(e) => write!(
                f,
                "{:?}: expected {}, got {got}",
                self.kind,
                serde_json::to_string(e).unwrap_or_default()
            ),
            None => write!(f, "{:?}: got {got}", self.kind),
        }
    }
}

/// Progress of a replay.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReplayReport {
    /// Recorded actions matched so far.
    pub matched: usize,
    pub total_actions: usize,
    pub queries_served: usize,
    pub divergences: Vec<Divergence>,
}

impl ReplayReport {
    /// All recorded actions were replayed with no divergences.
    pub fn is_exact(&self) -> bool {
        self.divergences.is_empty() && self.matched == self.total_actions
    }

    /// Recorded actions not yet matched.
    pub fn remaining(&self) -> usize {
        self.total_actions.saturating_sub(self.matched)
    }
}

struct State {
    /// Index into `calls` of the first unconsumed call.
    pos: usize,
    last_served: HashMap<&'static str, usize>,
    report: ReplayReport,
    cursor: Option<Point>,
}

struct Inner {
    traj: Arc<Trajectory>,
    /// (event index, call)
    calls: Vec<(usize, CallRecord)>,
    opts: ReplayOptions,
    redaction: Option<crate::redact::RecordedRedaction>,
    state: Mutex<State>,
    frames: Mutex<HashMap<ContentHash, Frame>>,
}

/// Inspect or rewind a running replay.
#[derive(Clone)]
pub struct ReplayHandle {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ReplayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplayHandle").field("report", &self.report()).finish()
    }
}

impl ReplayHandle {
    /// A snapshot of progress and divergences so far.
    pub fn report(&self) -> ReplayReport {
        self.inner.lock().report.clone()
    }

    /// Every recorded action has been matched.
    pub fn is_complete(&self) -> bool {
        let s = self.inner.lock();
        !self.inner.calls[s.pos..].iter().any(|(_, c)| c.call.is_action())
    }

    /// The next recorded action that the replay expects.
    pub fn next_expected(&self) -> Option<Call> {
        let s = self.inner.lock();
        self.inner.calls[s.pos..].iter().find(|(_, c)| c.call.is_action()).map(|(_, c)| c.call.clone())
    }

    /// Rewind to the start and clear the report.
    pub fn reset(&self) {
        let mut s = self.inner.lock();
        let total = s.report.total_actions;
        *s = State {
            pos: 0,
            last_served: HashMap::new(),
            report: ReplayReport { total_actions: total, ..Default::default() },
            cursor: None,
        };
    }
}

/// Serves a recorded trajectory back as a [`Backend`], fully offline.
///
/// The recording is treated as a timeline split into segments by action calls. Observation
/// calls (capture, tree, windows...) are answered from the current segment, in order, falling
/// back to the most recent earlier answer for the same op ("the screen hasn't changed since").
/// Action calls must match the next recorded action; a match advances the timeline and returns
/// the recorded result (including recorded errors).
///
/// * [`MatchMode::Strict`]: actions must be identical; a mismatch returns an error and does not
///   advance. Queries with no recorded answer fail with `NotFound`.
/// * [`MatchMode::Lenient`]: actions match by canonical equivalence within a point tolerance,
///   up to `lookahead` recorded actions may be skipped, mismatches are reported but succeed, and
///   unanswered queries are synthesized from recorded trees, context snapshots, and frames.
///
/// Every deviation is logged as a [`Divergence`] in the [`ReplayReport`].
pub struct ReplayBackend {
    inner: Arc<Inner>,
}

impl ReplayBackend {
    /// Build a replay backend and its control handle.
    pub fn serve(traj: Arc<Trajectory>, opts: ReplayOptions) -> (Backend, ReplayHandle) {
        let calls: Vec<(usize, CallRecord)> =
            traj.events.iter().enumerate().filter_map(|(i, e)| e.as_call().map(|c| (i, c.clone()))).collect();
        let total_actions = calls.iter().filter(|(_, c)| c.call.is_action()).count();
        let inner = Arc::new(Inner {
            redaction: crate::redact::RecordedRedaction::from_header(&traj.header),
            traj,
            calls,
            opts,
            state: Mutex::new(State {
                pos: 0,
                last_served: HashMap::new(),
                report: ReplayReport { total_actions, ..Default::default() },
                cursor: None,
            }),
            frames: Mutex::new(HashMap::new()),
        });
        let me = Arc::new(ReplayBackend { inner: inner.clone() });
        let backend = Backend {
            screen: me.clone(),
            input: me.clone(),
            accessibility: me.clone(),
            apps: me.clone(),
            ocr: Some(me),
        };
        (backend, ReplayHandle { inner })
    }
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lenient(&self) -> bool {
        self.opts.mode == MatchMode::Lenient
    }

    /// Whether the recording contains any call with this op.
    fn has_op(&self, op: &str) -> bool {
        self.calls.iter().any(|(_, c)| c.call.op() == op)
    }

    /// Whether the next recorded action equals `call`.
    fn next_action_is(&self, call: &Call) -> bool {
        let pos = self.lock().pos;
        self.calls[pos..].iter().find(|(_, c)| c.call.is_action()).is_some_and(|(_, c)| &c.call == call)
    }

    /// Index of the next action call at or after `pos` (or `calls.len()`).
    fn segment_end(&self, pos: usize) -> usize {
        self.calls[pos..].iter().position(|(_, c)| c.call.is_action()).map_or(self.calls.len(), |i| pos + i)
    }

    /// Event index bounding "now": the next action's event, or the end.
    fn now_event(&self, pos: usize) -> usize {
        let end = self.segment_end(pos);
        self.calls.get(end).map_or(self.traj.events.len(), |(e, _)| *e)
    }

    fn query(&self, got: &Call) -> cu_core::Result<Outcome> {
        let tol = self.opts.point_tolerance;
        let mut s = self.lock();
        let op = got.op();
        let seg_end = self.segment_end(s.pos);
        let start = s.last_served.get(op).map_or(s.pos, |&l| (l + 1).max(s.pos));
        let is = |i: usize, args: bool| {
            let c = &self.calls[i].1.call;
            c.op() == op && (!args || query_args_match(c, got, tol))
        };
        let found = (start..seg_end)
            .find(|&i| is(i, true))
            .or_else(|| (0..seg_end).rev().find(|&i| is(i, true)))
            .or_else(|| {
                self.lenient()
                    .then(|| {
                        (start..seg_end)
                            .find(|&i| is(i, false))
                            .or_else(|| (0..seg_end).rev().find(|&i| is(i, false)))
                            .or_else(|| (seg_end..self.calls.len()).find(|&i| is(i, true)))
                    })
                    .flatten()
            });
        match found {
            Some(i) => {
                s.last_served.insert(op, i);
                s.report.queries_served += 1;
                Ok(self.calls[i].1.result.clone())
            }
            None => {
                s.report.divergences.push(Divergence {
                    kind: DivergenceKind::Unanswered,
                    expected: None,
                    got: got.clone(),
                });
                Err(Error::NotFound(format!("replay: no recorded answer for {op}")))
            }
        }
    }

    fn action(&self, got: Call) -> cu_core::Result<Ret> {
        let tol = self.opts.point_tolerance;
        let mut s = self.lock();
        if let Some(p) = got.primary_point() {
            let last = match got.to_action() {
                Some(Action::Drag { path, .. }) => path.last().copied().unwrap_or(p),
                _ => p,
            };
            s.cursor = Some(last);
        }
        let upcoming: Vec<usize> =
            (s.pos..self.calls.len()).filter(|&i| self.calls[i].1.call.is_action()).collect();
        let Some(&next) = upcoming.first() else {
            s.report.divergences.push(Divergence {
                kind: DivergenceKind::Extra,
                expected: None,
                got: got.clone(),
            });
            return if self.lenient() {
                Ok(Ret::Unit)
            } else {
                Err(Error::Other(format!(
                    "replay divergence: unexpected {} after the recording ended",
                    got.op()
                )))
            };
        };
        let window = if self.lenient() { self.opts.lookahead + 1 } else { 1 };
        let hit = upcoming.iter().take(window).position(|&i| {
            let rec = &self.calls[i].1.call;
            // Where the recording holds a redaction marker, compare against the marker the
            // incoming text would have been recorded as.
            let mut got = got.clone();
            crate::redact::align_with_recorded(rec, &mut got, self.redaction);
            if self.lenient() {
                calls_match_lenient(rec, &got, tol)
            } else {
                rec == &got
            }
        });
        match hit {
            Some(k) => {
                for &skipped in &upcoming[..k] {
                    s.report.divergences.push(Divergence {
                        kind: DivergenceKind::Skipped,
                        expected: Some(self.calls[skipped].1.call.clone()),
                        got: got.clone(),
                    });
                }
                let i = upcoming[k];
                s.pos = i + 1;
                s.report.matched += 1;
                match &self.calls[i].1.result {
                    Outcome::Ok(r) => Ok(r.clone()),
                    Outcome::Err(e) => Err(e.to_error()),
                }
            }
            None => {
                let expected = self.calls[next].1.call.clone();
                s.report.divergences.push(Divergence {
                    kind: DivergenceKind::Mismatch,
                    expected: Some(expected.clone()),
                    got: got.clone(),
                });
                if self.lenient() {
                    Ok(Ret::Unit)
                } else {
                    Err(Error::Other(format!(
                        "replay divergence: expected {}, got {}",
                        serde_json::to_string(&expected).unwrap_or_default(),
                        serde_json::to_string(&got).unwrap_or_default()
                    )))
                }
            }
        }
    }

    fn decode(&self, r: &FrameRef) -> cu_core::Result<Frame> {
        let hash = r.hash.ok_or_else(|| Error::NotFound("replay: frame was not recorded".into()))?;
        if let Some(f) = self.frames.lock().unwrap_or_else(|e| e.into_inner()).get(&hash) {
            let mut f = f.clone();
            f.bounds = r.bounds;
            f.sequence = r.sequence;
            f.captured_at = std::time::UNIX_EPOCH + std::time::Duration::from_micros(r.captured_unix_us);
            return Ok(f);
        }
        let f = self.traj.frame(r)?;
        let mut cache = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= 16 {
            cache.clear();
        }
        cache.insert(hash, f.clone());
        Ok(f)
    }

    /// Lenient fallback: the latest stored frame recorded before "now".
    fn latest_frame(&self) -> Option<Frame> {
        let now = self.now_event(self.lock().pos);
        self.traj.events[..now].iter().rev().find_map(|e| {
            let fr = match &e.kind {
                EventKind::Frame(f) => &f.frame,
                EventKind::Call(c) => match &c.result {
                    Outcome::Ok(Ret::Frame(f)) => f,
                    _ => return None,
                },
                _ => return None,
            };
            self.decode(fr).ok()
        })
    }

    /// Lenient fallback: the latest stored tree recorded before "now".
    fn latest_tree(&self) -> Option<Tree> {
        let now = self.now_event(self.lock().pos);
        self.traj.events[..now].iter().rev().find_map(|e| match e.as_call().map(|c| &c.result) {
            Some(Outcome::Ok(Ret::Tree(t))) => self.traj.tree(t).ok(),
            _ => None,
        })
    }

    /// Lenient fallback: the latest context snapshot before "now".
    fn latest_context(&self) -> Option<ContextSnapshot> {
        let now = self.now_event(self.lock().pos);
        self.traj.events[..now].iter().rev().find_map(|e| match &e.kind {
            EventKind::Context(c) => Some(c.clone()),
            _ => None,
        })
    }

    /// Answer a query from the recording, or synthesize one in lenient mode.
    fn answer(&self, got: Call, fallback: impl FnOnce(&Self) -> Option<Ret>) -> cu_core::Result<Ret> {
        match self.query(&got) {
            Ok(Outcome::Ok(r)) => Ok(r),
            Ok(Outcome::Err(e)) => Err(e.to_error()),
            Err(e) => {
                if self.lenient() {
                    if let Some(r) = fallback(self) {
                        // The fallback answered after all; drop the Unanswered divergence.
                        let mut s = self.lock();
                        if matches!(s.report.divergences.last(), Some(d) if d.kind == DivergenceKind::Unanswered)
                        {
                            s.report.divergences.pop();
                        }
                        s.report.queries_served += 1;
                        return Ok(r);
                    }
                }
                Err(e)
            }
        }
    }
}

fn wrong(op: &str, r: Ret) -> Error {
    Error::Other(format!("replay: recorded {op} result has unexpected shape {r:?}"))
}

fn leaf(e: &Element) -> Element {
    Element { children: Vec::new(), ..e.clone() }
}

impl ReplayBackend {
    fn act(&self, call: Call) -> cu_core::Result<()> {
        self.inner.action(call).map(drop)
    }
}

impl ScreenCapture for ReplayBackend {
    fn displays(&self) -> cu_core::Result<Vec<DisplayInfo>> {
        match self.inner.answer(Call::Displays, |me| me.latest_context()?.displays.map(Ret::Displays))? {
            Ret::Displays(d) => Ok(d),
            r => Err(wrong("displays", r)),
        }
    }

    fn capture(&self, options: &CaptureOptions) -> cu_core::Result<Frame> {
        let r = self.inner.answer(Call::Capture { options: *options }, |me| {
            me.latest_frame().map(|f| Ret::Frame(frame_ref(&f, ContentHash::of_frame(&f).into(), true)))
        })?;
        match r {
            Ret::Frame(fr) => match self.inner.decode(&fr) {
                Ok(f) => Ok(f),
                Err(e) if self.inner.lenient() => self.inner.latest_frame().ok_or(e),
                Err(e) => Err(e),
            },
            r => Err(wrong("capture", r)),
        }
    }

    /// `Some(true)` when the recording holds captures to serve, `None` (cannot tell) otherwise.
    /// Permission probes are not recorded, so there is no recorded answer to match.
    fn has_permission(&self) -> Option<bool> {
        self.inner.has_op("capture").then_some(true)
    }
}

impl InputDriver for ReplayBackend {
    fn cursor_position(&self) -> cu_core::Result<Point> {
        let cursor = self.inner.lock().cursor;
        let r = self.inner.answer(Call::CursorPosition, |me| {
            cursor.or_else(|| me.latest_context().and_then(|c| c.cursor)).map(Ret::Point)
        });
        match r {
            // Prefer the position implied by the replayed actions over a stale recorded answer.
            Ok(Ret::Point(p)) => Ok(cursor.unwrap_or(p)),
            Ok(r) => Err(wrong("cursor_position", r)),
            Err(e) => cursor.ok_or(e),
        }
    }

    fn mouse_move(&self, to: Point) -> cu_core::Result<()> {
        self.act(Call::MouseMove { to })
    }

    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> cu_core::Result<()> {
        self.act(Call::MouseDown { at, button, click_count, modifiers })
    }

    fn mouse_up(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> cu_core::Result<()> {
        self.act(Call::MouseUp { at, button, click_count, modifiers })
    }

    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> cu_core::Result<()> {
        self.act(Call::MouseDragTo { to, button })
    }

    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> cu_core::Result<()> {
        self.act(Call::Scroll { at, dx, dy })
    }

    fn key_down(&self, key: Key, modifiers: Modifiers) -> cu_core::Result<()> {
        self.act(Call::KeyDown { key, modifiers })
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> cu_core::Result<()> {
        self.act(Call::KeyUp { key, modifiers })
    }

    fn type_text(&self, text: &str) -> cu_core::Result<()> {
        self.act(Call::TypeText { text: text.to_string() })
    }

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> cu_core::Result<()> {
        self.act(Call::Click { at, button, count, modifiers })
    }

    fn key_chord(&self, chord: KeyChord) -> cu_core::Result<()> {
        self.act(Call::KeyChord { chord })
    }

    fn drag(
        &self,
        path: &[Point],
        button: MouseButton,
        duration: std::time::Duration,
    ) -> cu_core::Result<()> {
        self.act(Call::Drag { path: path.to_vec(), button, duration_ms: duration.as_millis() as u64 })
    }

    /// Matched as a whole, without sleeping for `Wait` actions.
    fn perform(&self, action: &Action) -> cu_core::Result<()> {
        self.act(Call::Perform { action: action.clone() })
    }

    /// Matched against a recorded `release_all`. Recordings made before format 1.1 (or through
    /// a frontend that never called it) have none, and releasing nothing is always safe, so an
    /// unrecorded `release_all` succeeds without counting as a divergence.
    fn release_all(&self) -> cu_core::Result<()> {
        if self.inner.next_action_is(&Call::ReleaseAll) {
            self.act(Call::ReleaseAll)
        } else {
            Ok(())
        }
    }
}

impl Accessibility for ReplayBackend {
    fn is_trusted(&self) -> bool {
        match self.inner.answer(Call::IsTrusted, |_| Some(Ret::Bool(true))) {
            Ok(Ret::Bool(b)) => b,
            _ => true,
        }
    }

    fn tree(&self, options: &TreeOptions) -> cu_core::Result<Tree> {
        match self.inner.answer(Call::Tree { options: *options }, |me| {
            me.latest_tree().map(|t| Ret::Tree(crate::writer::tree_ref(&t, None, false)))
        })? {
            Ret::Tree(tr) => match self.inner.traj.tree(&tr) {
                Ok(t) => Ok(t),
                Err(e) if self.inner.lenient() => self.inner.latest_tree().ok_or_else(|| e.into()),
                Err(e) => Err(e.into()),
            },
            r => Err(wrong("tree", r)),
        }
    }

    fn element_at(&self, point: Point) -> cu_core::Result<Element> {
        let r = self.inner.answer(Call::ElementAt { point }, |me| {
            me.latest_tree().and_then(|t| t.root.hit_test(point).map(leaf)).map(Ret::Element)
        })?;
        match r {
            Ret::Element(e) => Ok(e),
            r => Err(wrong("element_at", r)),
        }
    }

    fn focused_element(&self) -> cu_core::Result<Element> {
        let r = self.inner.answer(Call::FocusedElement, |me| {
            me.latest_tree().and_then(|t| t.root.find(|e| e.focused).map(leaf)).map(Ret::Element)
        })?;
        match r {
            Ret::Element(e) => Ok(e),
            r => Err(wrong("focused_element", r)),
        }
    }

    fn element(&self, id: &ElementId) -> cu_core::Result<Element> {
        let r = self.inner.answer(Call::Element { id: id.clone() }, |me| {
            me.latest_tree().and_then(|t| t.root.find_by_id(id).map(leaf)).map(Ret::Element)
        })?;
        match r {
            Ret::Element(e) => Ok(e),
            r => Err(wrong("element", r)),
        }
    }

    fn perform_action(&self, id: &ElementId, action: &str) -> cu_core::Result<()> {
        self.act(Call::PerformAction { id: id.clone(), action: action.to_string() })
    }

    fn set_value(&self, id: &ElementId, value: &str) -> cu_core::Result<()> {
        self.act(Call::SetValue { id: id.clone(), value: value.to_string() })
    }

    fn focus(&self, id: &ElementId) -> cu_core::Result<()> {
        self.act(Call::Focus { id: id.clone() })
    }

    /// The recorded answer; `Ok(None)` (the trait's default) when the recording has none.
    fn element_pid(&self, id: &ElementId) -> cu_core::Result<Option<Pid>> {
        if !self.inner.has_op("element_pid") {
            return Ok(None);
        }
        match self.inner.answer(Call::ElementPid { id: id.clone() }, |_| Some(Ret::MaybePid(None)))? {
            Ret::MaybePid(p) => Ok(p),
            r => Err(wrong("element_pid", r)),
        }
    }
}

impl AppControl for ReplayBackend {
    fn running_apps(&self) -> cu_core::Result<Vec<AppInfo>> {
        let r = self
            .inner
            .answer(Call::RunningApps, |me| me.latest_context()?.frontmost.map(|a| Ret::Apps(vec![a])))?;
        match r {
            Ret::Apps(a) => Ok(a),
            r => Err(wrong("running_apps", r)),
        }
    }

    fn frontmost_app(&self) -> cu_core::Result<AppInfo> {
        match self.inner.answer(Call::FrontmostApp, |me| me.latest_context()?.frontmost.map(Ret::App))? {
            Ret::App(a) => Ok(a),
            r => Err(wrong("frontmost_app", r)),
        }
    }

    fn windows(&self) -> cu_core::Result<Vec<WindowInfo>> {
        match self.inner.answer(Call::Windows, |me| me.latest_context()?.windows.map(Ret::Windows))? {
            Ret::Windows(w) => Ok(w),
            r => Err(wrong("windows", r)),
        }
    }

    fn launch(&self, app: &str) -> cu_core::Result<Pid> {
        match self.inner.action(Call::Launch { app: app.to_string() })? {
            Ret::Pid(p) => Ok(p),
            // Lenient replays of unmatched launches have no recorded pid.
            _ => Err(Error::NotFound(format!("replay: no recorded pid for launching {app:?}"))),
        }
    }

    fn activate(&self, pid: Pid) -> cu_core::Result<()> {
        self.act(Call::Activate { pid })
    }

    fn quit(&self, pid: Pid) -> cu_core::Result<()> {
        self.act(Call::Quit { pid })
    }

    fn focus_window(&self, id: WindowId) -> cu_core::Result<()> {
        self.act(Call::FocusWindow { id })
    }

    fn open(&self, target: &str) -> cu_core::Result<()> {
        self.act(Call::Open { target: target.to_string() })
    }

    fn hide(&self, pid: Pid) -> cu_core::Result<()> {
        self.act(Call::Hide { pid })
    }

    fn unhide(&self, pid: Pid) -> cu_core::Result<()> {
        self.act(Call::Unhide { pid })
    }
}

impl TextRecognizer for ReplayBackend {
    fn recognize(&self, frame: &Frame) -> cu_core::Result<Vec<TextRegion>> {
        let call = Call::Recognize { frame: frame_ref(frame, Some(ContentHash::of_frame(frame)), false) };
        match self.inner.answer(call, |_| None)? {
            Ret::Text(t) => Ok(t),
            r => Err(wrong("recognize", r)),
        }
    }
}
