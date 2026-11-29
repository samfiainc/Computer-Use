//! Test helpers: control the in-memory mock computer, and run a mock-backed daemon in-process.

use std::path::PathBuf;
use std::sync::Mutex;

use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{AppInfo, Modifiers, MouseButton, Point, TextRegion, Tree, WindowInfo};
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::convert::{from_py, to_py};
use crate::errors::{invalid, OrRaise};
use crate::gil::detach;
use crate::screenshot::{check_pixel_count, required_len};

/// Controls for the in-memory mock behind `Computer.mock()`: inspect the input it would have
/// sent to the OS and change what it reports. Nothing here touches the real machine.
#[pyclass(frozen, module = "computer_use._native")]
pub struct Mock {
    pub mock: MockComputer,
}

fn button_name(b: MouseButton) -> String {
    match b {
        MouseButton::Left => "left".into(),
        MouseButton::Right => "right".into(),
        MouseButton::Middle => "middle".into(),
        MouseButton::Other(n) => format!("button{n}"),
    }
}

fn modifier_names(m: Modifiers) -> Vec<&'static str> {
    [(m.cmd, "cmd"), (m.shift, "shift"), (m.alt, "alt"), (m.ctrl, "ctrl"), (m.function, "fn")]
        .into_iter()
        .filter_map(|(on, n)| on.then_some(n))
        .collect()
}

fn pt(p: Point) -> (f64, f64) {
    (p.x, p.y)
}

/// One recorded event as a dict with a `type` key.
fn event_dict<'py>(py: Python<'py>, e: &InputEvent) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    let ty = match e {
        InputEvent::MouseMove(p) => {
            d.set_item("to", pt(*p))?;
            "mouse_move"
        }
        InputEvent::MouseDown { at, button, click_count, modifiers }
        | InputEvent::MouseUp { at, button, click_count, modifiers } => {
            d.set_item("at", pt(*at))?;
            d.set_item("button", button_name(*button))?;
            d.set_item("click_count", *click_count)?;
            d.set_item("modifiers", modifier_names(*modifiers))?;
            if matches!(e, InputEvent::MouseDown { .. }) {
                "mouse_down"
            } else {
                "mouse_up"
            }
        }
        InputEvent::MouseDrag { to, button } => {
            d.set_item("to", pt(*to))?;
            d.set_item("button", button_name(*button))?;
            "mouse_drag"
        }
        InputEvent::Scroll { at, dx, dy } => {
            d.set_item("at", at.map(pt))?;
            d.set_item("dx", *dx)?;
            d.set_item("dy", *dy)?;
            "scroll"
        }
        InputEvent::KeyDown { key, modifiers } | InputEvent::KeyUp { key, modifiers } => {
            d.set_item("key", key.name())?;
            d.set_item("modifiers", modifier_names(*modifiers))?;
            if matches!(e, InputEvent::KeyDown { .. }) {
                "key_down"
            } else {
                "key_up"
            }
        }
        InputEvent::TypeText(t) => {
            d.set_item("text", t)?;
            "type_text"
        }
        InputEvent::ElementAction { id, action } => {
            d.set_item("element", id.as_str())?;
            d.set_item("action", action)?;
            "element_action"
        }
        InputEvent::SetValue { id, value } => {
            d.set_item("element", id.as_str())?;
            d.set_item("value", value)?;
            "set_value"
        }
        InputEvent::Focus(id) => {
            d.set_item("element", id.as_str())?;
            "focus"
        }
        InputEvent::Launch(app) => {
            d.set_item("app", app)?;
            "launch"
        }
        InputEvent::Activate(pid) => {
            d.set_item("pid", *pid)?;
            "activate"
        }
        InputEvent::Quit(pid) => {
            d.set_item("pid", *pid)?;
            "quit"
        }
        InputEvent::FocusWindow(id) => {
            d.set_item("window", id.0)?;
            "focus_window"
        }
        InputEvent::Open(target) => {
            d.set_item("target", target)?;
            "open"
        }
        _ => "unknown",
    };
    d.set_item("type", ty)?;
    Ok(d)
}

#[pymethods]
impl Mock {
    /// Every event recorded so far (oldest first) as dicts with a `type` key, e.g.
    /// `{"type": "mouse_down", "at": (10.0, 20.0), "button": "left", ...}`.
    fn events<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyDict>>> {
        self.mock.events().iter().map(|e| event_dict(py, e)).collect()
    }

    /// Return and forget the recorded events.
    fn take_events<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyDict>>> {
        self.mock.take_events().iter().map(|e| event_dict(py, e)).collect()
    }

    /// Forget the recorded events.
    fn clear(&self) {
        self.mock.clear_events();
    }

    /// Forget the recorded events (the toolkit's name for `clear()`; `release_all_count()` is
    /// not reset).
    fn clear_events(&self) {
        self.mock.clear_events();
    }

    /// How many times `release_all()` reached the mock, including the one `with computer:`
    /// makes on exit. Counted apart from the events so that cleanup calls do not disturb
    /// exact event-sequence assertions.
    fn release_all_count(&self) -> u64 {
        self.mock.release_all_count()
    }

    /// The recorded events (oldest first) in the toolkit's canonical JSON shape, the one the
    /// C and Node bindings also produce: `{"event": "mouse_down", "data": {"at": {"x": 10.0,
    /// "y": 20.0}, "button": "left", "click_count": 1, "modifiers": {...}}}`. `take=True` also
    /// forgets them. (`events()` / `take_events()` keep their older, flatter shape.)
    #[pyo3(signature = (take=false))]
    fn canonical_events<'py>(&self, py: Python<'py>, take: bool) -> PyResult<Bound<'py, PyAny>> {
        let events = if take { self.mock.take_events() } else { self.mock.events() };
        // Same content as `cu_bridge::canonical_events`, serialized directly so that each
        // event keeps its published key order ("event" before "data"; a `serde_json::Value`
        // would sort the keys).
        to_py(py, &events)
    }

    /// Simulate the Accessibility permission being granted or revoked.
    fn set_trusted(&self, trusted: bool) {
        self.mock.set_trusted(trusted);
    }

    /// Replace the accessibility tree (a dict in the `Tree.to_dict()` shape).
    fn set_tree(&self, tree: &Bound<'_, PyAny>) -> PyResult<()> {
        self.mock.set_tree(from_py::<Tree>(tree)?);
        Ok(())
    }

    /// Replace the OCR results: dicts `{text, bounds: {x, y, width, height}, confidence}`.
    fn set_text(&self, regions: &Bound<'_, PyAny>) -> PyResult<()> {
        self.mock.set_text(from_py::<Vec<TextRegion>>(regions)?);
        Ok(())
    }

    /// Replace the window list (dicts in the `Computer.windows()` shape).
    fn set_windows(&self, windows: &Bound<'_, PyAny>) -> PyResult<()> {
        self.mock.set_windows(from_py::<Vec<WindowInfo>>(windows)?);
        Ok(())
    }

    /// Replace the running-app list (dicts in the `Computer.apps()` shape).
    fn set_apps(&self, apps: &Bound<'_, PyAny>) -> PyResult<()> {
        self.mock.set_apps(from_py::<Vec<AppInfo>>(apps)?);
        Ok(())
    }

    /// Replace the screen contents with a deterministic gradient of `width` x `height` pixels
    /// covering the mock display.
    /// At most 2^28 pixels (1 GiB).
    fn set_screen_size(&self, py: Python<'_>, width: u32, height: u32) -> PyResult<()> {
        check_pixel_count(width, height).or_raise()?;
        let frame = detach(py, || MockComputer::test_pattern(width, height, MockComputer::DISPLAY))?;
        self.mock.set_frame(frame);
        Ok(())
    }

    /// Replace the screen contents with raw pixels: `height` rows of `stride` bytes (default
    /// `width * 4`) in `format` order (`"bgra"` or `"rgba"`), covering the mock display.
    #[pyo3(signature = (data, width, height, *, stride=None, format="bgra"))]
    fn set_screen_pixels(
        &self,
        data: Vec<u8>,
        width: u32,
        height: u32,
        stride: Option<usize>,
        format: &str,
    ) -> PyResult<()> {
        let stride = stride.unwrap_or((width as usize).saturating_mul(4));
        let format = match format {
            "bgra" => cu_core::PixelFormat::Bgra8,
            "rgba" => cu_core::PixelFormat::Rgba8,
            other => return Err(invalid(format!("unknown pixel format {other:?} (bgra, rgba)"))),
        };
        // Checked arithmetic: a huge stride must not wrap around and pass as "fits".
        if !required_len(width, height, stride).is_some_and(|needed| needed <= data.len()) {
            return Err(invalid(format!(
                "{} bytes with stride {stride} cannot hold {width}x{height} pixels",
                data.len()
            )));
        }
        self.mock.set_frame(cu_core::Frame::new(width, height, stride, format, MockComputer::DISPLAY, data));
        Ok(())
    }

    fn __repr__(&self) -> String {
        format!("<Mock events={}>", self.mock.events().len())
    }
}

/// A cu-daemon server backed by a fresh mock computer, running on a background thread in this
/// process. For tests of `Computer.connect()`; nothing touches the real machine.
#[pyclass(frozen, module = "computer_use._native")]
pub struct MockDaemon {
    server: Mutex<Option<cu_daemon::RunningServer>>,
    socket: PathBuf,
    mock: MockComputer,
}

#[pymethods]
impl MockDaemon {
    /// Start listening on the Unix socket `socket` (a temp path is chosen when omitted).
    #[new]
    #[pyo3(signature = (socket=None))]
    fn new(py: Python<'_>, socket: Option<PathBuf>) -> PyResult<Self> {
        let socket = socket.unwrap_or_else(|| {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            std::env::temp_dir().join(format!("cu-py-{}-{n}.sock", std::process::id()))
        });
        let mock = MockComputer::new();
        let backend = mock.backend();
        let path = socket.clone();
        let server = detach(py, || {
            cu_daemon::Server::bind(backend, cu_daemon::ServerConfig::at(&path)).map(|s| s.spawn())
        })
        .or_raise()?;
        Ok(Self { server: Mutex::new(Some(server)), socket, mock })
    }

    /// The socket path to pass to `Computer.connect()`.
    #[getter]
    fn socket(&self) -> PathBuf {
        self.socket.clone()
    }

    /// Controls for the daemon's mock computer.
    #[getter]
    fn mock(&self) -> Mock {
        Mock { mock: self.mock.clone() }
    }

    /// Tell the daemon that something changed (`"frames"`, `"focus"` or `"apps"`), so its
    /// subscribers hear about it now instead of at their next poll. Change what the mock
    /// reports first (e.g. `daemon.mock.set_apps(...)`), then notify.
    fn notify(&self, change: &str) -> PyResult<()> {
        let change = match change {
            "frames" | "frame" => cu_daemon::Change::Frame,
            "focus" => cu_daemon::Change::Focus,
            "apps" => cu_daemon::Change::Apps,
            other => return Err(invalid(format!("unknown change {other:?} (frames, focus, apps)"))),
        };
        if let Some(server) = self.server.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            server.handle().notify(change);
        }
        Ok(())
    }

    /// Engage or release the daemon's kill switch: while engaged, requests that would change
    /// the machine fail with `CancelledError` and `kill_switch` subscribers are notified.
    #[pyo3(signature = (engaged, reason=None))]
    fn set_kill_switch(&self, engaged: bool, reason: Option<&str>) {
        if let Some(server) = self.server.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            server.handle().set_kill_switch(engaged, reason);
        }
    }

    /// Stop the server (idempotent).
    fn stop(&self, py: Python<'_>) -> PyResult<()> {
        let server = self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
        match server {
            Some(s) => detach(py, || s.stop()).or_raise(),
            None => Ok(()),
        }
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python<'_>, _args: &Bound<'_, pyo3::types::PyTuple>) -> PyResult<bool> {
        self.stop(py)?;
        Ok(false)
    }
}

impl Drop for MockDaemon {
    fn drop(&mut self) {
        if let Some(s) = self.server.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = s.stop();
        }
    }
}
