//! `Computer`: the main entry point.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{
    Action, Backend, CaptureOptions, CaptureTarget, DisplayId, ElementId, Error, Key, KeyChord, Modifiers,
    MouseButton, Pid, Point, TreeOptions, TreeTarget, WindowId,
};
use cu_observe::{ObserveOptions, OcrMode, Profile};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};

use crate::convert::{
    button_from, chord_from, duration_from, finite_point, from_py, key_from, modifiers_from, plan_hotkey,
    point_from, points_from, rect_from, to_py, type_name, Hotkey,
};
use crate::element::{Element, Tree};
use crate::errors::{invalid, to_py_err, OrRaise};
use crate::gil::{detach, interruptible_sleep};
use crate::mock::Mock;
use crate::observe::Observation;
use crate::screenshot::Screenshot;
use crate::tools::ToolExecutor;

/// A computer to observe and control: the real Mac (`Computer.system()`), an in-memory mock
/// (`Computer.mock()`), or a cu-daemon (`Computer.connect()`).
///
/// Coordinates are global logical points (not pixels), origin at the top-left of the main
/// display, y growing downward. Every call releases the GIL while the toolkit works, so other
/// Python threads keep running. Errors are raised as `computer_use.errors` exceptions.
#[pyclass(frozen, weakref, module = "computer_use._native")]
pub struct Computer {
    backend: Backend,
    kind: &'static str,
    mock: Option<MockComputer>,
    last_observation: Mutex<Option<Arc<cu_observe::Observation>>>,
}

/// Reject actions carrying NaN or infinite coordinates (see `convert::finite_point`).
fn check_action(action: &Action) -> PyResult<()> {
    let at = |p: &Option<Point>| p.map_or(Ok(()), |p| finite_point(p).map(drop));
    match action {
        Action::MouseMove { to } => finite_point(*to).map(drop),
        Action::Click { at: p, .. } | Action::MouseDown { at: p, .. } | Action::MouseUp { at: p, .. } => {
            at(p)
        }
        Action::Drag { path, .. } => path.iter().try_for_each(|p| finite_point(*p).map(drop)),
        Action::Scroll { at: p, dx, dy } => at(p).and_then(|()| finite_point(Point::new(*dx, *dy)).map(drop)),
        _ => Ok(()),
    }
}

fn raise(e: Error) -> PyErr {
    Python::attach(|py| to_py_err(py, e))
}

impl Computer {
    fn with(backend: Backend, kind: &'static str, mock: Option<MockComputer>) -> Self {
        Self { backend, kind, mock, last_observation: Mutex::new(None) }
    }

    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    /// Hold the internal lock (test hook: a panic while it is held poisons it).
    pub fn lock_for_tests(&self) -> impl Drop + '_ {
        self.last_observation.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(feature = "system")]
    fn open_system(py: Python<'_>) -> PyResult<Self> {
        let backend = detach(py, computer_use::system_backend).or_raise()?;
        Ok(Self::with(backend, "system", None))
    }

    #[cfg(not(feature = "system"))]
    fn open_system(_py: Python<'_>) -> PyResult<Self> {
        Err(raise(Error::Unsupported(
            "this build has no system backend (the `system` feature is off)".into(),
        )))
    }

    fn open_mock() -> Self {
        let mock = MockComputer::new();
        Self::with(mock.backend(), "mock", Some(mock))
    }

    fn open_daemon(py: Python<'_>, socket: Option<std::path::PathBuf>) -> PyResult<Self> {
        let backend = detach(py, || match socket {
            Some(path) => cu_daemon::Client::connect(path).map(|c| c.into_backend()),
            None => cu_daemon::Client::connect_default().map(|c| c.into_backend()),
        })
        .or_raise()?;
        Ok(Self::with(backend, "daemon", None))
    }

    /// Resolve `x, y` arguments: `None` (current position), numbers, a point-like, or an
    /// `Element` (its centre).
    fn at(&self, x: Option<&Bound<'_, PyAny>>, y: Option<f64>) -> PyResult<Option<Point>> {
        let Some(x) = x.filter(|x| !x.is_none()) else {
            return Ok(None);
        };
        if let Some(y) = y {
            return finite_point(Point::new(x.extract()?, y)).map(Some);
        }
        if let Ok(el) = x.cast::<Element>() {
            let el = el.get();
            let frame = el.get().frame.ok_or_else(|| invalid(format!("{} has no frame", el.get().role)))?;
            return Ok(Some(frame.center()));
        }
        point_from(x).map(Some)
    }

    fn here(&self, py: Python<'_>, at: Option<Point>) -> PyResult<Point> {
        match at {
            Some(p) => Ok(p),
            None => {
                let input = &self.backend.input;
                detach(py, || input.cursor_position()).or_raise()
            }
        }
    }

    fn do_click(
        &self,
        py: Python<'_>,
        x: Option<&Bound<'_, PyAny>>,
        y: Option<f64>,
        button: MouseButton,
        clicks: u8,
        modifiers: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let at = self.at(x, y)?;
        let modifiers = modifiers_from(modifiers)?;
        let action = Action::Click { at, button, count: clicks.max(1), modifiers };
        let backend = &self.backend;
        detach(py, || backend.perform(&action)).or_raise()
    }

    fn resolve_pid(&self, py: Python<'_>, app: &Bound<'_, PyAny>) -> PyResult<Pid> {
        if let Ok(pid) = app.extract::<Pid>() {
            return Ok(pid);
        }
        let name = app
            .cast::<PyString>()
            .map_err(|_| invalid(format!("expected a pid or an app name, got {}", type_name(app))))?
            .to_str()?
            .to_owned();
        let apps = &self.backend.apps;
        detach(py, || {
            let list = apps.running_apps()?;
            list.iter()
                .find(|a| {
                    a.name.eq_ignore_ascii_case(&name)
                        || a.bundle_id.as_deref() == Some(name.as_str())
                        || a.path.as_deref() == Some(name.as_str())
                })
                .map(|a| a.pid)
                .ok_or_else(|| Error::NotFound(format!("no running application {name:?}")))
        })
        .or_raise()
    }

    fn element_id(el: &Bound<'_, PyAny>) -> PyResult<ElementId> {
        if let Ok(e) = el.cast::<Element>() {
            let e = e.get();
            return e
                .get()
                .id
                .clone()
                .ok_or_else(|| invalid(format!("{} has no accessibility handle", e.get().role)));
        }
        if let Ok(s) = el.cast::<PyString>() {
            return Ok(ElementId::new(s.to_str()?));
        }
        Err(invalid(format!("expected an Element or an element id, got {}", type_name(el))))
    }

    fn tree_options(
        &self,
        py: Python<'_>,
        app: Option<&Bound<'_, PyAny>>,
        window: Option<u32>,
        max_depth: Option<u32>,
        max_nodes: Option<u32>,
        visible_only: bool,
        timeout: Option<f64>,
    ) -> PyResult<TreeOptions> {
        let target = match (app.filter(|a| !a.is_none()), window) {
            (_, Some(w)) => TreeTarget::Window(WindowId(w)),
            (Some(app), None) => TreeTarget::App(self.resolve_pid(py, app)?),
            (None, None) => TreeTarget::FocusedApp,
        };
        Ok(TreeOptions {
            target,
            max_depth,
            max_nodes,
            visible_only,
            timeout_ms: timeout.map_or(0, |t| (t * 1000.0).clamp(0.0, u32::MAX as f64) as u32),
        })
    }

    fn snapshot(&self, py: Python<'_>, app: Option<&Bound<'_, PyAny>>) -> PyResult<Tree> {
        let options = self.tree_options(py, app, None, None, None, true, None)?;
        let ax = &self.backend.accessibility;
        let tree = detach(py, || ax.tree(&options)).or_raise()?;
        Ok(Tree::new(tree, self.backend.clone()))
    }

    fn capture(&self, py: Python<'_>, options: CaptureOptions) -> PyResult<cu_core::Frame> {
        let screen = &self.backend.screen;
        detach(py, || screen.capture(&options)).or_raise()
    }

    fn regions<'py>(
        &self,
        py: Python<'py>,
        regions: &[cu_core::TextRegion],
    ) -> PyResult<Vec<Bound<'py, PyAny>>> {
        regions
            .iter()
            .map(|r| {
                let d = to_py(py, r)?;
                let c = r.bounds.center();
                d.set_item("center", (c.x, c.y))?;
                Ok(d)
            })
            .collect()
    }

    fn recognize(
        &self,
        py: Python<'_>,
        region: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Vec<cu_core::TextRegion>> {
        let target = match region.filter(|r| !r.is_none()) {
            Some(r) => CaptureTarget::Region(rect_from(r)?),
            None => CaptureTarget::MainDisplay,
        };
        let backend = &self.backend;
        detach(py, || {
            let frame = backend.screen.capture(&CaptureOptions::target(target))?;
            backend.recognize_text(&frame)
        })
        .or_raise()
    }
}

#[pymethods]
impl Computer {
    /// Open a computer. `backend` is `"system"` (this Mac; the default), `"mock"` (in-memory,
    /// for tests) or `"daemon"` (a running cu-daemon at `socket`, or the default socket).
    #[new]
    #[pyo3(signature = (backend="system", *, socket=None))]
    fn new(py: Python<'_>, backend: &str, socket: Option<std::path::PathBuf>) -> PyResult<Self> {
        match backend {
            "system" => Self::open_system(py),
            "mock" => Ok(Self::open_mock()),
            "daemon" => Self::open_daemon(py, socket),
            other => Err(invalid(format!("unknown backend {other:?} (system, mock, daemon)"))),
        }
    }

    /// This Mac. Construction is cheap and never prompts for permissions; missing permissions
    /// surface as `PermissionDeniedError` from the calls that need them. Raises
    /// `UnsupportedError` off macOS.
    #[staticmethod]
    fn system(py: Python<'_>) -> PyResult<Self> {
        Self::open_system(py)
    }

    /// An in-memory fake computer (1280x800 pt display at 2x, one app with an OK button and a
    /// text field). Records input instead of sending it; see `Computer.mock_controls`.
    #[staticmethod]
    fn mock() -> Self {
        Self::open_mock()
    }

    /// Connect to a cu-daemon over its Unix socket (default: `$CU_DAEMON_SOCKET` or the
    /// per-user default path). Screenshots arrive through shared memory.
    #[staticmethod]
    #[pyo3(signature = (socket=None))]
    fn connect(py: Python<'_>, socket: Option<std::path::PathBuf>) -> PyResult<Self> {
        Self::open_daemon(py, socket)
    }

    /// `"system"`, `"mock"` or `"daemon"`.
    #[getter]
    fn kind(&self) -> &'static str {
        self.kind
    }

    /// Controls for a mock computer (recorded events, fake permissions, ...). Raises
    /// `UnsupportedError` for other backends.
    #[getter]
    fn mock_controls(&self) -> PyResult<Mock> {
        self.mock
            .clone()
            .map(|mock| Mock { mock })
            .ok_or_else(|| raise(Error::Unsupported(format!("{} computer is not a mock", self.kind))))
    }

    // ----- screen ---------------------------------------------------------------------------

    /// Connected displays as dicts `{id, bounds: {x, y, width, height}, scale, is_main, name}`.
    fn displays<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let screen = &self.backend.screen;
        let displays = detach(py, || screen.displays()).or_raise()?;
        to_py(py, &displays)
    }

    /// Size of the main display in points, `(width, height)`.
    fn size(&self, py: Python<'_>) -> PyResult<(f64, f64)> {
        let screen = &self.backend.screen;
        let displays = detach(py, || screen.displays()).or_raise()?;
        let main = displays
            .iter()
            .find(|d| d.is_main)
            .or(displays.first())
            .ok_or_else(|| raise(Error::NotFound("no display".into())))?;
        Ok((main.bounds.width, main.bounds.height))
    }

    /// Capture the screen. By default the main display at native resolution; or a `region`
    /// `(x, y, width, height)` in points, a `window` id, or a `display` id. `max_dimension`
    /// downscales so neither side exceeds that many pixels.
    #[pyo3(signature = (region=None, *, window=None, display=None, max_dimension=None, show_cursor=false))]
    fn screenshot(
        &self,
        py: Python<'_>,
        region: Option<&Bound<'_, PyAny>>,
        window: Option<u32>,
        display: Option<u32>,
        max_dimension: Option<u32>,
        show_cursor: bool,
    ) -> PyResult<Screenshot> {
        let target = match (region.filter(|r| !r.is_none()), window, display) {
            (Some(r), None, None) => CaptureTarget::Region(rect_from(r)?),
            (None, Some(w), None) => CaptureTarget::Window(WindowId(w)),
            (None, None, Some(d)) => CaptureTarget::Display(DisplayId(d)),
            (None, None, None) => CaptureTarget::MainDisplay,
            _ => return Err(invalid("pass at most one of region, window, display")),
        };
        let frame = self.capture(py, CaptureOptions { target, max_dimension, show_cursor, max_age_ms: 0 })?;
        Screenshot::new(frame).or_raise()
    }

    /// Current cursor position in points, `(x, y)`.
    fn position(&self, py: Python<'_>) -> PyResult<(f64, f64)> {
        let p = self.here(py, None)?;
        Ok((p.x, p.y))
    }

    // ----- pointer --------------------------------------------------------------------------

    /// Click at `(x, y)` (numbers, a point tuple / dict, or an `Element`), or at the cursor
    /// when omitted. `modifiers` like `"cmd+shift"` or `["cmd", "shift"]` are held.
    #[pyo3(signature = (x=None, y=None, *, button="left", clicks=1, modifiers=None))]
    fn click(
        &self,
        py: Python<'_>,
        x: Option<&Bound<'_, PyAny>>,
        y: Option<f64>,
        button: &str,
        clicks: u8,
        modifiers: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        self.do_click(py, x, y, button_from(button)?, clicks, modifiers)
    }

    /// Double-click (see `click`).
    #[pyo3(signature = (x=None, y=None, *, modifiers=None))]
    fn double_click(
        &self,
        py: Python<'_>,
        x: Option<&Bound<'_, PyAny>>,
        y: Option<f64>,
        modifiers: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        self.do_click(py, x, y, MouseButton::Left, 2, modifiers)
    }

    /// Triple-click (see `click`).
    #[pyo3(signature = (x=None, y=None, *, modifiers=None))]
    fn triple_click(
        &self,
        py: Python<'_>,
        x: Option<&Bound<'_, PyAny>>,
        y: Option<f64>,
        modifiers: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        self.do_click(py, x, y, MouseButton::Left, 3, modifiers)
    }

    /// Right-click (see `click`).
    #[pyo3(signature = (x=None, y=None, *, modifiers=None))]
    fn right_click(
        &self,
        py: Python<'_>,
        x: Option<&Bound<'_, PyAny>>,
        y: Option<f64>,
        modifiers: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        self.do_click(py, x, y, MouseButton::Right, 1, modifiers)
    }

    /// Middle-click (see `click`).
    #[pyo3(signature = (x=None, y=None, *, modifiers=None))]
    fn middle_click(
        &self,
        py: Python<'_>,
        x: Option<&Bound<'_, PyAny>>,
        y: Option<f64>,
        modifiers: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        self.do_click(py, x, y, MouseButton::Middle, 1, modifiers)
    }

    /// Move the cursor to `(x, y)` (or a point-like / `Element`).
    #[pyo3(signature = (x, y=None))]
    fn r#move(&self, py: Python<'_>, x: &Bound<'_, PyAny>, y: Option<f64>) -> PyResult<()> {
        let to = self.at(Some(x), y)?.ok_or_else(|| invalid("move needs a destination"))?;
        let input = &self.backend.input;
        detach(py, || input.mouse_move(to)).or_raise()
    }

    /// Press a mouse button (at a point, or where the cursor is).
    #[pyo3(signature = (x=None, y=None, *, button="left"))]
    fn mouse_down(
        &self,
        py: Python<'_>,
        x: Option<&Bound<'_, PyAny>>,
        y: Option<f64>,
        button: &str,
    ) -> PyResult<()> {
        let action = Action::MouseDown { at: self.at(x, y)?, button: button_from(button)? };
        let backend = &self.backend;
        detach(py, || backend.perform(&action)).or_raise()
    }

    /// Release a mouse button (at a point, or where the cursor is).
    #[pyo3(signature = (x=None, y=None, *, button="left"))]
    fn mouse_up(
        &self,
        py: Python<'_>,
        x: Option<&Bound<'_, PyAny>>,
        y: Option<f64>,
        button: &str,
    ) -> PyResult<()> {
        let action = Action::MouseUp { at: self.at(x, y)?, button: button_from(button)? };
        let backend = &self.backend;
        detach(py, || backend.perform(&action)).or_raise()
    }

    /// Press at `start`, move to `end`, release. `duration` is the total move time in seconds
    /// (0 = as fast as the target app tolerates). The button is always released.
    #[pyo3(signature = (start, end, *, button="left", duration=0.0))]
    fn drag(
        &self,
        py: Python<'_>,
        start: &Bound<'_, PyAny>,
        end: &Bound<'_, PyAny>,
        button: &str,
        duration: f64,
    ) -> PyResult<()> {
        let a = self.at(Some(start), None)?.ok_or_else(|| invalid("drag needs a start point"))?;
        let b = self.at(Some(end), None)?.ok_or_else(|| invalid("drag needs an end point"))?;
        self.drag_impl(py, vec![a, b], button, duration)
    }

    /// Drag through every point of `points` (press at the first, release at the last).
    #[pyo3(signature = (points, *, button="left", duration=0.0))]
    fn drag_path(
        &self,
        py: Python<'_>,
        points: &Bound<'_, PyAny>,
        button: &str,
        duration: f64,
    ) -> PyResult<()> {
        self.drag_impl(py, points_from(points)?, button, duration)
    }

    /// Scroll by a delta in points: positive `dy` reveals content further down, positive `dx`
    /// further right. `at` is where to scroll (default: under the cursor).
    #[pyo3(signature = (dy=0.0, dx=0.0, *, at=None))]
    fn scroll(&self, py: Python<'_>, dy: f64, dx: f64, at: Option<&Bound<'_, PyAny>>) -> PyResult<()> {
        let at = self.at(at, None)?;
        finite_point(Point::new(dx, dy))?;
        let input = &self.backend.input;
        detach(py, || input.scroll(at, dx, dy)).or_raise()
    }

    // ----- keyboard -------------------------------------------------------------------------

    /// Type text as Unicode, independent of the keyboard layout.
    #[pyo3(name = "type")]
    fn type_text(&self, py: Python<'_>, text: &str) -> PyResult<()> {
        let input = &self.backend.input;
        detach(py, || input.type_text(text)).or_raise()
    }

    /// Press and release a key or chord such as `"return"`, `"cmd+c"`, `"ctrl+shift+tab"`,
    /// `repeat` times.
    #[pyo3(signature = (chord, *, repeat=1))]
    fn key(&self, py: Python<'_>, chord: &str, repeat: u32) -> PyResult<()> {
        let chord: KeyChord = chord_from(chord)?;
        let input = &self.backend.input;
        // In batches, so a huge `repeat` can be interrupted with Ctrl-C.
        let mut left = repeat;
        while left > 0 {
            let batch = left.min(64);
            detach(py, || (0..batch).try_for_each(|_| input.key_chord(chord))).or_raise()?;
            left -= batch;
            py.check_signals()?;
        }
        Ok(())
    }

    /// Press keys together, e.g. `hotkey("cmd", "shift", "4")`: leading modifiers are held
    /// while the last key is pressed. Non-modifier combinations are pressed in order and
    /// released in reverse.
    #[pyo3(signature = (*keys))]
    fn hotkey(&self, py: Python<'_>, keys: Vec<String>) -> PyResult<()> {
        let plan = plan_hotkey(&keys)?;
        let input = &self.backend.input;
        detach(py, || match plan {
            Hotkey::Chord(chord) => input.key_chord(chord),
            Hotkey::Sequence(keys) => {
                let pressed = keys.iter().try_for_each(|k| input.key_down(*k, Modifiers::NONE));
                // Release every key, even after a failure, so nothing is left held.
                let mut released = Ok(());
                for k in keys.iter().rev() {
                    let up = input.key_up(*k, Modifiers::NONE);
                    released = released.and(up);
                }
                pressed.and(released)
            }
        })
        .or_raise()
    }

    /// Hold a key down (pair with `key_up`).
    fn key_down(&self, py: Python<'_>, key: &str) -> PyResult<()> {
        let key: Key = key_from(key)?;
        let input = &self.backend.input;
        detach(py, || input.key_down(key, Modifiers::NONE)).or_raise()
    }

    /// Release a held key.
    fn key_up(&self, py: Python<'_>, key: &str) -> PyResult<()> {
        let key: Key = key_from(key)?;
        let input = &self.backend.input;
        detach(py, || input.key_up(key, Modifiers::NONE)).or_raise()
    }

    /// Release every key and button this computer is holding.
    fn release_all(&self, py: Python<'_>) -> PyResult<()> {
        let input = &self.backend.input;
        detach(py, || input.release_all()).or_raise()
    }

    /// Execute one action dict (or a list of them) in the toolkit's action vocabulary, e.g.
    /// `{"type": "click", "at": {"x": 10, "y": 20}}` or `{"type": "key", "chord": "cmd+c"}`.
    /// `KeyboardInterrupt` is honoured between actions and during `{"type": "wait"}`; the
    /// remaining actions are then skipped (use `with computer:` to release held keys).
    fn perform(&self, py: Python<'_>, action: &Bound<'_, PyAny>) -> PyResult<()> {
        let actions: Vec<Action> =
            if action.cast::<PyList>().is_ok() { from_py(action)? } else { vec![from_py(action)?] };
        actions.iter().try_for_each(check_action)?;
        let backend = &self.backend;
        for action in &actions {
            // Between actions (and inside waits) pending signals are delivered, so Ctrl-C
            // interrupts a long script instead of waiting for all of it.
            py.check_signals()?;
            match action {
                Action::Wait { ms } => interruptible_sleep(py, Duration::from_millis(u64::from(*ms)))?,
                other => detach(py, || backend.perform(other)).or_raise()?,
            }
        }
        Ok(())
    }

    // ----- accessibility --------------------------------------------------------------------

    /// Snapshot the accessibility tree of the frontmost app, an `app` (pid or name) or a
    /// `window` id. `timeout` (seconds) returns a partial tree instead of waiting longer.
    #[pyo3(signature = (app=None, *, window=None, max_depth=None, max_nodes=None, visible_only=true, timeout=None))]
    #[allow(clippy::too_many_arguments)]
    fn tree(
        &self,
        py: Python<'_>,
        app: Option<&Bound<'_, PyAny>>,
        window: Option<u32>,
        max_depth: Option<u32>,
        max_nodes: Option<u32>,
        visible_only: bool,
        timeout: Option<f64>,
    ) -> PyResult<Tree> {
        let options = self.tree_options(py, app, window, max_depth, max_nodes, visible_only, timeout)?;
        let ax = &self.backend.accessibility;
        let tree = detach(py, || ax.tree(&options)).or_raise()?;
        Ok(Tree::new(tree, self.backend.clone()))
    }

    /// Elements matching a cu-query selector (e.g. `'button[title="OK"]:enabled'`) in the
    /// frontmost app (or `app`), in document order.
    #[pyo3(signature = (selector, *, app=None))]
    fn find(&self, py: Python<'_>, selector: &str, app: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<Element>> {
        self.snapshot(py, app)?.root_element().find_all_paths(py, selector)
    }

    /// The only element matching `selector`; raises `NotFoundError` / `InvalidArgumentError`
    /// (ambiguous, with candidates listed).
    #[pyo3(signature = (selector, *, app=None))]
    fn find_one(&self, py: Python<'_>, selector: &str, app: Option<&Bound<'_, PyAny>>) -> PyResult<Element> {
        self.snapshot(py, app)?.root_element().find_one_path(py, selector)
    }

    /// The first element matching `selector`, or `None`.
    #[pyo3(signature = (selector, *, app=None))]
    fn find_first(
        &self,
        py: Python<'_>,
        selector: &str,
        app: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Option<Element>> {
        self.snapshot(py, app)?.root_element().find_first_path(py, selector)
    }

    /// Rank elements against a loose description (`"save button"`), best first, as
    /// `(element, score)` pairs.
    #[pyo3(signature = (query, *, app=None, limit=10))]
    fn find_best(
        &self,
        py: Python<'_>,
        query: &str,
        app: Option<&Bound<'_, PyAny>>,
        limit: usize,
    ) -> PyResult<Vec<(Element, f32)>> {
        self.snapshot(py, app)?.root_element().find_best_paths(py, query, limit)
    }

    /// The deepest element at a point (children not populated).
    #[pyo3(signature = (x, y=None))]
    fn element_at(&self, py: Python<'_>, x: &Bound<'_, PyAny>, y: Option<f64>) -> PyResult<Element> {
        let p = self.at(Some(x), y)?.ok_or_else(|| invalid("element_at needs a point"))?;
        let ax = &self.backend.accessibility;
        let el = detach(py, || ax.element_at(p)).or_raise()?;
        Ok(Element::detached(el, self.backend.clone()))
    }

    /// The element with keyboard focus (children not populated).
    fn focused_element(&self, py: Python<'_>) -> PyResult<Element> {
        let ax = &self.backend.accessibility;
        let el = detach(py, || ax.focused_element()).or_raise()?;
        Ok(Element::detached(el, self.backend.clone()))
    }

    /// Perform an accessibility action (default `AXPress`) on an `Element` or element id.
    #[pyo3(signature = (element, action=None))]
    fn press(&self, py: Python<'_>, element: &Bound<'_, PyAny>, action: Option<&str>) -> PyResult<()> {
        let id = Self::element_id(element)?;
        let action = action.unwrap_or("AXPress");
        let ax = &self.backend.accessibility;
        detach(py, || ax.perform_action(&id, action)).or_raise()
    }

    /// Set an element's value through accessibility.
    fn set_value(&self, py: Python<'_>, element: &Bound<'_, PyAny>, value: &str) -> PyResult<()> {
        let id = Self::element_id(element)?;
        let ax = &self.backend.accessibility;
        detach(py, || ax.set_value(&id, value)).or_raise()
    }

    /// Give an element keyboard focus through accessibility.
    fn focus(&self, py: Python<'_>, element: &Bound<'_, PyAny>) -> PyResult<()> {
        let id = Self::element_id(element)?;
        let ax = &self.backend.accessibility;
        detach(py, || ax.focus(&id)).or_raise()
    }

    /// A compact, LLM-ready observation: numbered interactive elements ("marks") fused from
    /// the accessibility tree and, when the tree is poor, OCR. Missing permissions become
    /// `notes`, not errors. `profile`: minimal, balanced, full. `ocr`: off, auto, always.
    /// `screenshot=True` keeps the frame (`obs.screenshot`). `stabilize=True` keeps mark
    /// numbers of elements that were in the previous observation.
    #[pyo3(signature = (*, app=None, profile="balanced", ocr="auto", screenshot=false, stabilize=false))]
    fn observe(
        &self,
        py: Python<'_>,
        app: Option<&Bound<'_, PyAny>>,
        profile: &str,
        ocr: &str,
        screenshot: bool,
        stabilize: bool,
    ) -> PyResult<Observation> {
        let profile = match profile {
            "minimal" => Profile::Minimal,
            "balanced" => Profile::Balanced,
            "full" => Profile::Full,
            other => return Err(invalid(format!("unknown profile {other:?} (minimal, balanced, full)"))),
        };
        let mut options = ObserveOptions::profile(profile);
        options.ocr = match ocr {
            "off" => OcrMode::Off,
            "auto" => OcrMode::Auto,
            "always" => OcrMode::Always,
            other => return Err(invalid(format!("unknown ocr mode {other:?} (off, auto, always)"))),
        };
        options.screenshot = screenshot;
        if let Some(app) = app.filter(|a| !a.is_none()) {
            options.tree.target = TreeTarget::App(self.resolve_pid(py, app)?);
        }
        let previous = if stabilize {
            self.last_observation.lock().unwrap_or_else(|e| e.into_inner()).clone()
        } else {
            None
        };
        let backend = &self.backend;
        let (obs, frame) = detach(py, || {
            let (mut obs, frame) = cu_observe::observe_with_frame(backend, &options);
            if let Some(prev) = &previous {
                obs.stabilize_indices(prev);
            }
            (obs, frame)
        })?;
        let result = Observation::new(obs, self.backend.clone(), if screenshot { frame } else { None });
        *self.last_observation.lock().unwrap_or_else(|e| e.into_inner()) = Some(result.obs.clone());
        Ok(result)
    }

    /// Click mark `index` of the most recent `observe()` (an accessibility press when the
    /// element supports it, otherwise a click at its point).
    fn click_mark(&self, py: Python<'_>, index: u32) -> PyResult<()> {
        let obs = self
            .last_observation
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| raise(Error::InvalidArgument("call observe() before click_mark()".into())))?;
        let mark = obs.mark(index).ok_or_else(|| raise(Error::NotFound(format!("no mark [{index}]"))))?;
        let action = mark
            .click_action()
            .ok_or_else(|| invalid(format!("mark [{index}] ({}) cannot be clicked", mark.describe())))?;
        let backend = &self.backend;
        detach(py, || backend.perform(&action)).or_raise()
    }

    // ----- apps and windows -----------------------------------------------------------------

    /// Running applications as dicts `{pid, name, bundle_id, path, active, hidden}`.
    fn apps<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let apps = &self.backend.apps;
        let list = detach(py, || apps.running_apps()).or_raise()?;
        to_py(py, &list)
    }

    /// The frontmost application as a dict.
    fn frontmost_app<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let apps = &self.backend.apps;
        let app = detach(py, || apps.frontmost_app()).or_raise()?;
        to_py(py, &app)
    }

    /// Windows front to back as dicts `{id, pid, app_name, title, bounds, layer, on_screen}`,
    /// optionally only those of `app` (pid or name).
    #[pyo3(signature = (app=None))]
    fn windows<'py>(&self, py: Python<'py>, app: Option<&Bound<'py, PyAny>>) -> PyResult<Bound<'py, PyAny>> {
        let pid = match app.filter(|a| !a.is_none()) {
            Some(a) => Some(self.resolve_pid(py, a)?),
            None => None,
        };
        let apps = &self.backend.apps;
        let mut list = detach(py, || apps.windows()).or_raise()?;
        if let Some(pid) = pid {
            list.retain(|w| w.pid == pid);
        }
        to_py(py, &list)
    }

    /// Launch (or activate, if running) an app by name, bundle id or path; returns its pid.
    fn launch(&self, py: Python<'_>, app: &str) -> PyResult<Pid> {
        let apps = &self.backend.apps;
        detach(py, || apps.launch(app)).or_raise()
    }

    /// Bring an app (pid or name) to the front.
    fn activate(&self, py: Python<'_>, app: &Bound<'_, PyAny>) -> PyResult<()> {
        let pid = self.resolve_pid(py, app)?;
        let apps = &self.backend.apps;
        detach(py, || apps.activate(pid)).or_raise()
    }

    /// Ask an app (pid or name) to quit.
    fn quit(&self, py: Python<'_>, app: &Bound<'_, PyAny>) -> PyResult<()> {
        let pid = self.resolve_pid(py, app)?;
        let apps = &self.backend.apps;
        detach(py, || apps.quit(pid)).or_raise()
    }

    /// Hide an app (pid or name).
    fn hide(&self, py: Python<'_>, app: &Bound<'_, PyAny>) -> PyResult<()> {
        let pid = self.resolve_pid(py, app)?;
        let apps = &self.backend.apps;
        detach(py, || apps.hide(pid)).or_raise()
    }

    /// Unhide an app (pid or name).
    fn unhide(&self, py: Python<'_>, app: &Bound<'_, PyAny>) -> PyResult<()> {
        let pid = self.resolve_pid(py, app)?;
        let apps = &self.backend.apps;
        detach(py, || apps.unhide(pid)).or_raise()
    }

    /// Raise a window (by id) and make it key.
    fn focus_window(&self, py: Python<'_>, window: u32) -> PyResult<()> {
        let apps = &self.backend.apps;
        detach(py, || apps.focus_window(WindowId(window))).or_raise()
    }

    /// Open a URL or file path with its default handler.
    fn open(&self, py: Python<'_>, target: &str) -> PyResult<()> {
        let apps = &self.backend.apps;
        detach(py, || apps.open(target)).or_raise()
    }

    // ----- OCR ------------------------------------------------------------------------------

    /// Recognize text on the main display (or a `region` in points) as dicts
    /// `{text, bounds: {x, y, width, height}, confidence, center: (x, y)}`.
    #[pyo3(signature = (region=None))]
    fn ocr<'py>(
        &self,
        py: Python<'py>,
        region: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let found = self.recognize(py, region)?;
        self.regions(py, &found)
    }

    /// OCR regions containing `text` (case-insensitive unless `case_sensitive`; whole-region
    /// match when `exact`), most confident first. `computer.click(r["center"])` clicks one.
    #[pyo3(signature = (text, *, region=None, exact=false, case_sensitive=false))]
    fn find_text<'py>(
        &self,
        py: Python<'py>,
        text: &str,
        region: Option<&Bound<'py, PyAny>>,
        exact: bool,
        case_sensitive: bool,
    ) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let mut found = self.recognize(py, region)?;
        let norm = |s: &str| if case_sensitive { s.trim().to_owned() } else { s.trim().to_lowercase() };
        let needle = norm(text);
        found.retain(|r| {
            let hay = norm(&r.text);
            if exact {
                hay == needle
            } else {
                hay.contains(&needle)
            }
        });
        found.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
        self.regions(py, &found)
    }

    // ----- misc -----------------------------------------------------------------------------

    /// Which permissions this process has: `{"accessibility": bool, "screen_recording": None}`.
    /// Screen Recording cannot be checked through the backend traits without risking a
    /// prompt, so it is reported as `None` (unknown); a capture raises `PermissionDeniedError`
    /// when it is missing.
    fn permissions<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let ax = &self.backend.accessibility;
        let trusted = detach(py, || ax.is_trusted())?;
        let d = PyDict::new(py);
        d.set_item("accessibility", trusted)?;
        d.set_item("screen_recording", py.None())?;
        Ok(d)
    }

    /// A `ToolExecutor` that runs `provider` ("anthropic", "openai", "gemini") tool-call dicts
    /// against this computer. `settle`: True (wait for the screen to stop changing), False, or
    /// seconds to sleep after input before screenshots.
    #[pyo3(signature = (provider="anthropic", *, model=None, settle=None, show_cursor=true, screenshot_after_actions=true))]
    fn tool_executor(
        &self,
        provider: &str,
        model: Option<String>,
        settle: Option<&Bound<'_, PyAny>>,
        show_cursor: bool,
        screenshot_after_actions: bool,
    ) -> PyResult<ToolExecutor> {
        ToolExecutor::create(
            self.backend.clone(),
            provider,
            model,
            settle,
            show_cursor,
            screenshot_after_actions,
        )
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    /// Leaving a `with` block releases any held keys and buttons.
    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, pyo3::types::PyTuple>) -> PyResult<bool> {
        self.release_all(py)?;
        Ok(false)
    }

    fn __repr__(&self) -> String {
        format!("<Computer kind={}>", self.kind)
    }
}

impl Computer {
    fn drag_impl(&self, py: Python<'_>, path: Vec<Point>, button: &str, duration: f64) -> PyResult<()> {
        let duration = duration_from(duration, "duration")?;
        let button = button_from(button)?;
        let input = &self.backend.input;
        detach(py, || input.drag(&path, button, duration)).or_raise()
    }
}
