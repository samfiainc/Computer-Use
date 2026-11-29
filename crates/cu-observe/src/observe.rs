//! The top-level [`Observation`] and the [`observe`] pipeline that builds one from a
//! [`Backend`].
//!
//! `observe` never fails: a missing permission or a failing backend call becomes a note on a
//! partial observation (no tree without Accessibility, no OCR without Screen Recording), so an
//! agent always gets *something* plus an explanation. Each stage is timed.

use std::time::Instant;

use cu_core::{
    AppInfo, Backend, CaptureOptions, Element, Error, Frame, Rect, TextRegion, Tree, TreeOptions, WindowId,
    WindowInfo,
};
use serde::{Deserialize, Serialize};

use crate::afford::Affordances;
use crate::crops::{crop_suggestions, CropOptions, CropSuggestion};
use crate::diff::{diff_marks, stabilize, Delta, MatchOptions};
use crate::fuse::{fuse, FuseOptions, FuseStats};
use crate::marks::{self, extract, Mark, MarkOptions, OverlayBox, Target};
use crate::prune::{prune_owned, prune_report, Profile, PruneOptions, PruneStats};
use crate::render::{render, RenderOptions, Rendered};
use crate::role::short_role;

/// The frontmost application.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSummary {
    pub pid: i32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
}

/// An on-screen window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowSummary {
    pub id: WindowId,
    pub app: String,
    pub title: String,
    pub bounds: Rect,
    /// Belongs to the frontmost application.
    pub frontmost: bool,
}

/// The element with keyboard focus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FocusSummary {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// The mark for the focused element, when it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<u32>,
}

/// Metadata of the screenshot taken during observation (pixels are not kept).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenshotMeta {
    pub width: u32,
    pub height: u32,
    /// Pixels per point.
    pub scale: f64,
    /// Region of the global point space covered.
    pub bounds: Rect,
    pub sequence: u64,
}

impl From<&Frame> for ScreenshotMeta {
    fn from(f: &Frame) -> Self {
        Self { width: f.width, height: f.height, scale: f.scale_x(), bounds: f.bounds, sequence: f.sequence }
    }
}

/// Wall time per stage, in microseconds (0 = skipped).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Timings {
    pub apps_us: u64,
    pub windows_us: u64,
    pub tree_us: u64,
    pub focus_us: u64,
    pub capture_us: u64,
    pub ocr_us: u64,
    pub prune_us: u64,
    pub marks_us: u64,
    pub fuse_us: u64,
    pub total_us: u64,
}

/// Size accounting.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct ObservationStats {
    pub raw_nodes: usize,
    pub pruned_nodes: usize,
    pub marks: usize,
    pub tree_truncated: bool,
    pub prune: PruneStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fuse: Option<FuseStats>,
    /// Unlabelled action-only hit areas dropped after fusion.
    pub dropped_unlabelled: usize,
}

/// An LLM-ready snapshot of the screen.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Observation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<AppSummary>,
    /// On-screen normal-layer windows, front to back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<WindowSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<FocusSummary>,
    /// The pruned accessibility tree of the frontmost app (marks' `node` fields index into it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<Element>,
    pub marks: Vec<Mark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<ScreenshotMeta>,
    pub timings: Timings,
    pub stats: ObservationStats,
    /// Why parts are missing (permissions, errors) and other caveats.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Visible regions drawn by elements that expose nothing to accessibility (canvases,
    /// unlabelled images, empty web areas); see [`crate::prune::Pruned::opaque`]. Candidates
    /// for [`Observation::crop_suggestions`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opaque: Vec<Rect>,
}

/// When to run OCR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrMode {
    Off,
    /// Only when the accessibility tree is missing or poor (few marks, or many unlabelled).
    #[default]
    Auto,
    Always,
}

/// Options for [`observe`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObserveOptions {
    /// Pruning rules. A missing viewport is filled with the union of the displays.
    pub prune: PruneOptions,
    pub marks: MarkOptions,
    pub fuse: FuseOptions,
    pub tree: TreeOptions,
    pub ocr: OcrMode,
    /// Capture a screenshot even when OCR doesn't run (for set-of-marks overlays).
    pub screenshot: bool,
    pub capture: CaptureOptions,
    /// Keep at most this many windows in the summary.
    pub max_windows: usize,
    /// Keep the pruned tree on the observation (needed for the outline / HTML renderers).
    pub keep_tree: bool,
    /// `Auto` OCR runs when there are fewer marks than this...
    pub ocr_min_marks: usize,
    /// ...or when more than this fraction of marks (menu bar excluded) has no label.
    pub ocr_max_unlabelled: f64,
}

impl Default for ObserveOptions {
    fn default() -> Self {
        Self::profile(Profile::Balanced)
    }
}

impl ObserveOptions {
    pub fn profile(profile: Profile) -> Self {
        Self {
            prune: PruneOptions::profile(profile),
            marks: MarkOptions::default(),
            fuse: FuseOptions::default(),
            tree: TreeOptions::default(),
            ocr: OcrMode::Auto,
            screenshot: false,
            capture: CaptureOptions::default(),
            max_windows: 8,
            keep_tree: true,
            ocr_min_marks: 5,
            ocr_max_unlabelled: 0.25,
        }
    }
}

fn micros(since: Instant) -> u64 {
    since.elapsed().as_micros().min(u128::from(u64::MAX)) as u64
}

fn note_error(notes: &mut Vec<String>, what: &str, e: &Error) {
    notes.push(match e {
        Error::PermissionDenied(p) => format!("{what}: {p} permission not granted"),
        other => format!("{what}: {other}"),
    });
}

/// Raw inputs to an observation, for callers that already have them (or for tests).
#[derive(Debug, Clone, Default)]
pub struct Parts {
    pub app: Option<AppInfo>,
    pub windows: Vec<WindowInfo>,
    pub tree: Option<Tree>,
    pub focused: Option<Element>,
    pub ocr: Option<Vec<TextRegion>>,
    /// Usually the union of the displays.
    pub viewport: Option<Rect>,
    pub screenshot: Option<ScreenshotMeta>,
}

/// Observe the screen through `backend`. Never fails; see [`Observation::notes`].
///
/// Each call numbers marks from scratch. To keep an element's number for as long as it is on
/// screen, and to get deltas between turns, observe through an [`Observer`](crate::Observer).
pub fn observe(backend: &Backend, options: &ObserveOptions) -> Observation {
    observe_with_frame(backend, options).0
}

/// [`observe`], also returning the captured frame (if one was taken) for overlays.
pub fn observe_with_frame(backend: &Backend, options: &ObserveOptions) -> (Observation, Option<Frame>) {
    let start = Instant::now();
    let mut timings = Timings::default();
    let mut notes = Vec::new();
    let parts = gather(backend, options, &mut timings, &mut notes);
    complete(backend, parts, options, timings, notes, start)
}

/// Ask the backend for everything that does not need pixels: frontmost app, windows, displays,
/// the accessibility tree and the focused element.
pub(crate) fn gather(
    backend: &Backend,
    options: &ObserveOptions,
    timings: &mut Timings,
    notes: &mut Vec<String>,
) -> Parts {
    let mut parts = Parts::default();

    let t = Instant::now();
    match backend.apps.frontmost_app() {
        Ok(a) => parts.app = Some(a),
        Err(e) => note_error(notes, "frontmost app", &e),
    }
    timings.apps_us = micros(t);

    let t = Instant::now();
    match backend.apps.windows() {
        Ok(w) => parts.windows = w,
        Err(e) => note_error(notes, "windows", &e),
    }
    match backend.screen.displays() {
        Ok(ds) => parts.viewport = ds.iter().map(|d| d.bounds).reduce(|a, b| a.union(&b)),
        Err(e) => note_error(notes, "displays", &e),
    }
    timings.windows_us = micros(t);

    if backend.accessibility.is_trusted() {
        let t = Instant::now();
        match backend.accessibility.tree(&options.tree) {
            Ok(tree) => parts.tree = Some(tree),
            Err(e) => note_error(notes, "accessibility tree", &e),
        }
        timings.tree_us = micros(t);
        let t = Instant::now();
        match backend.accessibility.focused_element() {
            Ok(e) => parts.focused = Some(e),
            Err(Error::NotFound(_)) => {}
            Err(e) => note_error(notes, "focused element", &e),
        }
        timings.focus_us = micros(t);
    } else {
        notes.push(
            "accessibility tree: Accessibility permission not granted; elements come from OCR only".into(),
        );
    }
    parts
}

/// Prune, extract, and (when wanted) capture and fuse OCR, turning gathered `parts` into an
/// observation.
pub(crate) fn complete(
    backend: &Backend,
    mut parts: Parts,
    options: &ObserveOptions,
    mut timings: Timings,
    mut notes: Vec<String>,
    start: Instant,
) -> (Observation, Option<Frame>) {
    let focused = parts.focused.take();
    // The backend's tree is ours to consume: pruning moves what it keeps instead of copying.
    let tree = parts.tree.take();
    let mut pending = Pending::new(&parts, tree, options);
    let want_ocr = match options.ocr {
        OcrMode::Off => false,
        OcrMode::Always => true,
        OcrMode::Auto => pending.is_poor(options),
    };
    let mut frame = None;
    if want_ocr || options.screenshot {
        let t = Instant::now();
        match backend.screen.capture(&options.capture) {
            Ok(f) => {
                pending.obs.screenshot = Some(ScreenshotMeta::from(&f));
                frame = Some(f);
            }
            Err(e) => note_error(&mut notes, "screenshot", &e),
        }
        timings.capture_us = micros(t);
    }
    if want_ocr {
        if let (Some(f), Some(ocr)) = (&frame, &backend.ocr) {
            let t = Instant::now();
            match ocr.recognize(f) {
                Ok(regions) => pending.fuse(&regions, options),
                Err(e) => note_error(&mut notes, "ocr", &e),
            }
            timings.ocr_us = micros(t).saturating_sub(pending.obs.timings.fuse_us);
        } else if backend.ocr.is_none() {
            notes.push("ocr: no text recognizer configured".into());
        }
    }

    let mut obs = pending.finish(focused.as_ref(), options);
    obs.notes.splice(0..0, notes);
    let derived = obs.timings;
    obs.timings = Timings {
        prune_us: derived.prune_us,
        marks_us: derived.marks_us,
        fuse_us: derived.fuse_us,
        ..timings
    };
    obs.timings.total_us = micros(start);
    (obs, frame)
}

/// An observation under construction: tree pruned and marks extracted, OCR not yet fused.
struct Pending {
    obs: Observation,
    pruned: Option<Element>,
    viewport: Option<Rect>,
}

impl Pending {
    /// `owned` is the tree to consume; when `None`, `parts.tree` is pruned by reference.
    fn new(parts: &Parts, owned: Option<Tree>, options: &ObserveOptions) -> Self {
        let mut obs = Observation {
            app: parts.app.as_ref().map(|a| AppSummary {
                pid: a.pid,
                name: a.name.clone(),
                bundle_id: a.bundle_id.clone(),
            }),
            screenshot: parts.screenshot.clone(),
            ..Default::default()
        };
        let meta = owned.as_ref().or(parts.tree.as_ref()).map(|t| (t.pid, t.truncated));
        let front_pid = parts.app.as_ref().map(|a| a.pid).or(meta.map(|m| m.0));
        obs.windows = parts
            .windows
            .iter()
            .filter(|w| w.on_screen && w.layer == 0)
            .take(options.max_windows)
            .map(|w| WindowSummary {
                id: w.id,
                app: w.app_name.clone(),
                title: w.title.clone(),
                bounds: w.bounds,
                frontmost: Some(w.pid) == front_pid,
            })
            .collect();
        if obs.app.is_none() {
            if let Some(t) = owned.as_ref().or(parts.tree.as_ref()) {
                obs.app = Some(AppSummary { pid: t.pid, name: t.app_name.clone(), bundle_id: None });
            }
        }
        let viewport = options.prune.viewport.or(parts.viewport);
        let mut pruned = None;
        let prune_opts = PruneOptions { viewport, ..options.prune.clone() };
        let t = Instant::now();
        let report = match (owned, &parts.tree) {
            (Some(tree), _) => Some(prune_owned(tree.root, &prune_opts)),
            (None, Some(tree)) => Some(prune_report(&tree.root, &prune_opts)),
            (None, None) => None,
        };
        if let (Some(crate::prune::Pruned { root, stats, opaque }), Some((_, truncated))) = (report, meta) {
            obs.opaque = opaque;
            obs.timings.prune_us = micros(t);
            obs.stats.raw_nodes = stats.input_nodes;
            obs.stats.pruned_nodes = stats.output_nodes;
            obs.stats.prune = stats;
            obs.stats.tree_truncated = truncated;
            if truncated {
                obs.notes.push("accessibility tree was truncated by a depth, node or time limit".into());
            }
            let t = Instant::now();
            // Unlabelled hit areas are kept until OCR has had a chance to label them.
            let mark_opts = MarkOptions { viewport, include_unlabelled_weak: true, ..options.marks.clone() };
            obs.marks = extract(&root, &mark_opts);
            obs.timings.marks_us = micros(t);
            pruned = Some(root);
        }
        Pending { obs, pruned, viewport }
    }

    /// No tree, too few marks, or too many unlabelled ones.
    fn is_poor(&self, o: &ObserveOptions) -> bool {
        if self.pruned.is_none() {
            return true;
        }
        // The menu bar is always well labelled; judge the app's own content.
        let content: Vec<&Mark> =
            self.obs.marks.iter().filter(|m| m.kind != crate::role::Kind::MenuBarItem).collect();
        let unlabelled = content.iter().filter(|m| m.label.is_none() && !m.kind.is_editable()).count();
        content.len() < o.ocr_min_marks || unlabelled as f64 > content.len() as f64 * o.ocr_max_unlabelled
    }

    fn fuse(&mut self, regions: &[TextRegion], options: &ObserveOptions) {
        let t = Instant::now();
        let empty = Element::new("AXApplication");
        let fuse_opts =
            FuseOptions { viewport: options.fuse.viewport.or(self.viewport), ..options.fuse.clone() };
        let stats = fuse(self.pruned.as_ref().unwrap_or(&empty), &mut self.obs.marks, regions, &fuse_opts);
        self.obs.stats.fuse = Some(stats);
        self.obs.timings.fuse_us = micros(t);
    }

    fn finish(self, focused: Option<&Element>, options: &ObserveOptions) -> Observation {
        let Pending { mut obs, pruned, .. } = self;
        if !options.marks.include_unlabelled_weak {
            obs.stats.dropped_unlabelled =
                marks::drop_unlabelled_weak(&mut obs.marks, options.marks.first_index);
        }
        obs.stats.marks = obs.marks.len();
        if let Some(f) = focused {
            let hit = obs.marks.iter().position(|m| {
                (f.id.is_some() && m.id == f.id)
                    || (f.id.is_none() && f.frame.is_some() && m.frame == f.frame)
            });
            if let Some(i) = hit {
                obs.marks[i].states.focused = true;
            }
            obs.focused = Some(FocusSummary {
                role: short_role(&f.role, f.subrole.as_deref()).into_owned(),
                // The mark may carry a label the element itself lacks (a text beside it).
                label: [&f.title, &f.description]
                    .into_iter()
                    .flatten()
                    .find(|s| !s.is_empty())
                    .cloned()
                    .or_else(|| hit.and_then(|i| obs.marks[i].label.clone())),
                value: f.value.clone().filter(|v| !v.is_empty()),
                mark: hit.map(|i| obs.marks[i].index),
            });
        } else if let Some(m) = obs.marks.iter().find(|m| m.states.focused) {
            obs.focused = Some(FocusSummary {
                role: m.role.to_string(),
                label: m.label.clone(),
                value: m.value.clone(),
                mark: Some(m.index),
            });
        }
        if options.keep_tree {
            obs.tree = pruned;
        }
        obs
    }
}

impl Observation {
    /// Build an observation from raw parts (no backend calls). OCR regions in `parts` are
    /// always fused. Timings cover only the processing stages.
    pub fn from_parts(mut parts: Parts, options: &ObserveOptions) -> Observation {
        let tree = parts.tree.take();
        let mut pending = Pending::new(&parts, tree, options);
        if let Some(regions) = &parts.ocr {
            pending.fuse(regions, options);
        }
        pending.finish(parts.focused.as_ref(), options)
    }

    /// [`Observation::from_parts`] without taking ownership, for callers that keep the raw
    /// tree (nothing in `parts` is cloned except what ends up in the observation).
    pub fn from_parts_ref(parts: &Parts, options: &ObserveOptions) -> Observation {
        let mut pending = Pending::new(parts, None, options);
        if let Some(regions) = &parts.ocr {
            pending.fuse(regions, options);
        }
        pending.finish(parts.focused.as_ref(), options)
    }

    /// The mark with this index.
    pub fn mark(&self, index: u32) -> Option<&Mark> {
        marks::get(&self.marks, index)
    }

    /// Resolve "click 12" to an element handle and click point.
    pub fn resolve(&self, index: u32) -> Option<Target> {
        marks::resolve(&self.marks, index)
    }

    /// The best action for clicking mark `index` (see [`Mark::click_action`]).
    pub fn click_action(&self, index: u32) -> Option<cu_core::Action> {
        self.mark(index)?.click_action()
    }

    /// Set-of-marks boxes (global points) for drawing indices on a screenshot.
    pub fn overlay(&self) -> Vec<OverlayBox> {
        marks::overlay(&self.marks)
    }

    /// The short header: app, windows, focus, notes.
    pub fn header(&self) -> String {
        let mut out = String::new();
        if let Some(a) = &self.app {
            out.push_str("app: ");
            out.push_str(&a.name);
            out.push('\n');
        }
        if !self.windows.is_empty() {
            let ws: Vec<String> = self
                .windows
                .iter()
                .map(|w| {
                    let title = if w.title.is_empty() { "untitled" } else { w.title.as_str() };
                    if w.frontmost {
                        format!("{title:?}")
                    } else {
                        format!("{title:?} ({})", w.app)
                    }
                })
                .collect();
            out.push_str("windows: ");
            out.push_str(&ws.join(", "));
            out.push('\n');
        }
        if let Some(f) = &self.focused {
            out.push_str("focus: ");
            if let Some(i) = f.mark {
                out.push_str(&format!("[{i}] "));
            }
            out.push_str(&f.role);
            if let Some(l) = &f.label {
                out.push_str(&format!(" {l:?}"));
            }
            out.push('\n');
        }
        for n in &self.notes {
            out.push_str("note: ");
            out.push_str(n);
            out.push('\n');
        }
        out
    }

    /// The "what can I do here" summary: modal state, default button, text inputs, current
    /// selection, menus and scroll positions.
    pub fn affordances(&self) -> Affordances {
        Affordances::of(self.tree.as_ref(), &self.marks)
    }

    /// Rectangles worth sending as images because the tree does not explain them (see
    /// [`crate::crops`]), judged within the frontmost window — or the screenshot / tree bounds
    /// when no window is known. Empty when there is nothing to judge by.
    pub fn crop_suggestions(&self, options: &CropOptions) -> Vec<CropSuggestion> {
        let window = self.windows.iter().find(|w| w.frontmost).map(|w| w.bounds);
        let area = window
            .or_else(|| {
                let root = self.tree.as_ref()?;
                root.iter().find(|(e, _)| crate::role::Kind::of(e) == crate::role::Kind::Window)?.0.frame
            })
            .or(self.screenshot.as_ref().map(|s| s.bounds));
        match area {
            Some(area) => crop_suggestions(self.tree.as_ref(), &self.marks, &self.opaque, area, options),
            None => Vec::new(),
        }
    }

    /// Render header + elements. The budget (if any) applies to the whole text.
    pub fn render(&self, options: &RenderOptions) -> Rendered {
        let mut header = self.header();
        if options.affordances {
            header.push_str(&self.affordances().render(&self.marks));
        }
        let header_tokens = options.estimator.estimate(&header);
        let body_opts = RenderOptions {
            token_budget: options.token_budget.map(|b| b.saturating_sub(header_tokens)),
            focus_window: options
                .focus_window
                .or_else(|| self.windows.iter().find(|w| w.frontmost).map(|w| w.bounds)),
            ..options.clone()
        };
        let mut r = render(self.tree.as_ref(), &self.marks, &body_opts);
        r.text.insert_str(0, &header);
        r.tokens = options.estimator.estimate(&r.text);
        r
    }

    /// What changed since `prev`.
    pub fn diff(&self, prev: &Observation) -> Delta {
        self.diff_with(prev, &MatchOptions::default())
    }

    /// [`Observation::diff`] with explicit matching tolerances.
    pub fn diff_with(&self, prev: &Observation, matching: &MatchOptions) -> Delta {
        let mut d = diff_marks(&prev.marks, &self.marks, prev.tree.as_ref(), self.tree.as_ref(), matching);
        let name = |o: &Observation| o.app.as_ref().map(|a| a.name.clone());
        if name(prev) != name(self) {
            d.context.push(format!(
                "app: {} → {}",
                name(prev).unwrap_or_else(|| "none".into()),
                name(self).unwrap_or_else(|| "none".into())
            ));
        }
        let front = |o: &Observation| o.windows.iter().find(|w| w.frontmost).map(|w| (w.id, w.title.clone()));
        if let (Some(a), Some(b)) = (front(prev), front(self)) {
            if a != b {
                d.context.push(format!("window: {:?} → {:?}", a.1, b.1));
            }
        }
        // Focus on a non-mark element (e.g. a text area the tree doesn't mark) still counts.
        if d.focus.is_none() {
            let f = |o: &Observation| o.focused.as_ref().map(|f| (f.role.clone(), f.label.clone()));
            if f(prev) != f(self) {
                let desc = |o: &Observation| {
                    o.focused.as_ref().map(|f| match &f.label {
                        Some(l) => format!("{} {l:?}", f.role),
                        None => f.role.clone(),
                    })
                };
                d.focus = Some((desc(prev), desc(self)));
            }
        }
        d
    }

    /// Keep indices of elements that were already in `prev` (see [`stabilize`]).
    pub fn stabilize_indices(&mut self, prev: &Observation) -> usize {
        let kept = stabilize(&prev.marks, &mut self.marks, &MatchOptions::default());
        if let Some(f) = &mut self.focused {
            f.mark = self.marks.iter().find(|m| m.states.focused).map(|m| m.index);
        }
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures;
    use crate::marks::Source;
    use crate::render::Format;
    use cu_core::mock::MockComputer;
    use cu_core::{Action, ElementId};

    #[test]
    fn observes_the_mock_computer() {
        let mock = MockComputer::new();
        let obs = observe(&mock.backend(), &ObserveOptions::default());
        assert_eq!(obs.app.as_ref().unwrap().name, "MockApp");
        assert_eq!(obs.windows.len(), 1);
        assert!(obs.windows[0].frontmost);
        // Two marks: below the Auto threshold, so OCR ran and found "OK" already covered.
        assert_eq!(obs.marks.len(), 2);
        assert_eq!(obs.stats.fuse.unwrap().covered, 1);
        assert!(obs.screenshot.is_some());
        assert!(obs.notes.is_empty(), "{:?}", obs.notes);
        assert_eq!(
            obs.click_action(2),
            Some(Action::Press { element: ElementId::new("mock:ok"), action: None })
        );
        let r = obs.render(&RenderOptions::new(Format::Outline));
        assert_eq!(r.text, "app: MockApp\nwindows: \"Mock Window\"\nwindow \"Mock Window\"\n  [1] textfield \"Name\"\n  [2] button \"OK\"\n");
        assert!(obs.timings.total_us >= obs.timings.tree_us);
    }

    #[test]
    fn missing_accessibility_permission_degrades_to_ocr() {
        let s = fixtures::electron();
        let mock = s.mock();
        mock.set_trusted(false);
        let obs = observe(&mock.backend(), &ObserveOptions::default());
        assert!(obs.tree.is_none());
        assert!(obs.notes.iter().any(|n| n.contains("Accessibility permission")), "{:?}", obs.notes);
        assert!(!obs.marks.is_empty());
        assert!(obs.marks.iter().all(|m| m.source == Source::Ocr));
        assert_eq!(obs.app.as_ref().unwrap().name, "Chatter");
    }

    #[test]
    fn ocr_off_and_auto_skip_on_good_trees() {
        let s = fixtures::finder();
        let mock = s.mock();
        let obs = observe(&mock.backend(), &ObserveOptions::default());
        assert!(obs.stats.fuse.is_none(), "Finder's tree is good; Auto OCR shouldn't run");
        assert_eq!(obs.timings.ocr_us, 0);
        assert!(obs.screenshot.is_none());
        let obs = observe(&mock.backend(), &ObserveOptions { ocr: OcrMode::Always, ..Default::default() });
        assert!(obs.stats.fuse.is_some());
    }

    #[test]
    fn electron_auto_ocr_labels_and_adds() {
        let s = fixtures::electron();
        let obs = observe(&s.mock().backend(), &ObserveOptions::default());
        let fuse = obs.stats.fuse.expect("poor tree triggers OCR");
        assert_eq!((fuse.labelled, fuse.added), (1, 4));
        assert!(obs.stats.dropped_unlabelled > 0);
        assert!(obs.marks.iter().all(|m| !(m.weak && m.label.is_none())));
        let indices: Vec<u32> = obs.marks.iter().map(|m| m.index).collect();
        assert_eq!(indices, (1..=obs.marks.len() as u32).collect::<Vec<_>>());
        let focus = obs.focused.as_ref().unwrap();
        assert_eq!(focus.role, "textarea");
        assert!(focus.mark.is_some());
    }

    #[test]
    fn diff_between_observations() {
        let s = fixtures::settings();
        let mock = s.mock();
        let a = observe(&mock.backend(), &ObserveOptions::default());
        // Flip the switch and type into the search field.
        let mut tree = s.tree.clone();
        fn edit(e: &mut Element) {
            if e.subrole.as_deref() == Some("AXSwitch") {
                e.value = Some("0".into());
            }
            if e.subrole.as_deref() == Some("AXSearchField") {
                e.value = Some("dark".into());
            }
            e.children.iter_mut().for_each(edit);
        }
        edit(&mut tree.root);
        mock.set_tree(tree);
        let b = observe(&mock.backend(), &ObserveOptions::default());
        let d = b.diff(&a);
        assert_eq!(
            d.render(&Default::default()),
            "~ [12] searchfield \"Search\": value \"\" → \"dark\"\n~ [46] switch \"Allow wallpaper tinting in windows\": checked → unchecked\n"
        );
        assert!(b.diff(&b).is_empty());
    }

    #[test]
    fn app_switch_shows_in_context() {
        let a = observe(&fixtures::finder().mock().backend(), &ObserveOptions::default());
        let b = observe(&fixtures::safari().mock().backend(), &ObserveOptions::default());
        let d = b.diff(&a);
        assert_eq!(
            d.context,
            ["app: Finder → Safari", "window: \"Documents\" → \"Rust Programming Language\""]
        );
    }

    #[test]
    fn stabilized_indices_survive_insertions() {
        let s = fixtures::settings();
        let mock = s.mock();
        let a = observe(&mock.backend(), &ObserveOptions::default());
        let help_button = |o: &Observation| {
            o.marks.iter().find(|m| m.role == "button" && m.label.as_deref() == Some("Help")).unwrap().index
        };
        let help = help_button(&a);
        // A banner button appears at the top of the content.
        let mut tree = s.tree.clone();
        let mut banner = Element::new("AXButton");
        banner.title = Some("Update available".into());
        banner.frame = Some(Rect::new(450.0, 105.0, 200.0, 20.0));
        tree.root.children[1].children.insert(0, banner);
        mock.set_tree(tree);
        let mut b = observe(&mock.backend(), &ObserveOptions::default());
        assert_ne!(help_button(&b), help);
        b.stabilize_indices(&a);
        assert_eq!(help_button(&b), help);
        let new = b.marks.iter().find(|m| m.label.as_deref() == Some("Update available")).unwrap();
        assert!(new.index > a.marks.len() as u32);
    }

    #[test]
    fn from_parts_without_anything_is_empty_but_valid() {
        let obs = Observation::from_parts(Parts::default(), &ObserveOptions::default());
        assert!(obs.marks.is_empty());
        assert_eq!(obs.render(&RenderOptions::default()).text, "");
        let json = serde_json::to_string(&obs).unwrap();
        let back: Observation = serde_json::from_str(&json).unwrap();
        assert_eq!(back, obs);
    }
}
