//! The native `Computer`: every backend capability, as Promise-returning tasks plus synchronous
//! twins for the calls that finish in microseconds.
//!
//! Structured results (trees, observations, lists) are returned as JSON text with camelCase
//! keys; `lib/index.cjs` parses them and layers the public, typed API on top.

use std::str::FromStr;
use std::sync::Arc;

use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{
    Action, Backend, CaptureOptions, CaptureTarget, DisplayId, Element, ElementId, Error, KeyChord,
    Modifiers, MouseButton, Point, TreeOptions, TreeTarget, WindowId,
};
use cu_observe::{ObserveOptions, RenderOptions};
use cu_query::{ElementPath, QueryError, Selector};
use napi::bindgen_prelude::AsyncTask;
use napi_derive::napi;
use serde::Serialize;
use serde_json::json;

use crate::error::{invalid, query_to_napi, to_napi, Result};
use crate::frame::{NativeFrame, NativeRect};
use crate::json::{camel_keys, snake_keys};
use crate::num::{finite, id_i32, id_u32, limit_u32, opt_limit};
use crate::task::Job;

/// What to capture. At most one of `display`, `window` and `region` may be set; none means the
/// main display.
#[napi(object)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeCaptureOptions {
    pub display: Option<f64>,
    pub window: Option<f64>,
    pub region: Option<NativeRect>,
    /// Downscale so neither dimension exceeds this many pixels.
    pub max_dimension: Option<f64>,
    pub show_cursor: Option<bool>,
    /// Accept a cached frame no older than this many milliseconds.
    pub max_age_ms: Option<f64>,
}

impl NativeCaptureOptions {
    fn resolve(self) -> Result<CaptureOptions> {
        let target = match (self.display, self.window, self.region) {
            (None, None, None) => CaptureTarget::MainDisplay,
            (Some(id), None, None) => CaptureTarget::Display(DisplayId(id_u32("display", id)?)),
            (None, Some(id), None) => CaptureTarget::Window(WindowId(id_u32("window", id)?)),
            (None, None, Some(rect)) => {
                for (name, value) in
                    [("x", rect.x), ("y", rect.y), ("width", rect.width), ("height", rect.height)]
                {
                    finite(&format!("region.{name}"), value)?;
                }
                CaptureTarget::Region(rect.into())
            }
            _ => return Err(invalid("set at most one of display, window and region")),
        };
        Ok(CaptureOptions {
            target,
            max_dimension: opt_limit("maxDimension", self.max_dimension)?,
            show_cursor: self.show_cursor.unwrap_or(false),
            max_age_ms: opt_limit("maxAgeMs", self.max_age_ms)?.unwrap_or(0),
        })
    }
}

/// Which accessibility tree to read and how much of it. `pid` and `window` are exclusive; none
/// means the frontmost application.
#[napi(object)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeTreeOptions {
    pub pid: Option<f64>,
    pub window: Option<f64>,
    pub max_depth: Option<f64>,
    pub max_nodes: Option<f64>,
    /// Skip elements outside their window or the screen (default true).
    pub visible_only: Option<bool>,
    /// Return a partial tree after this long (0 = no limit).
    pub timeout_ms: Option<f64>,
}

impl NativeTreeOptions {
    fn resolve(self) -> Result<TreeOptions> {
        let defaults = TreeOptions::default();
        let target = match (self.pid, self.window) {
            (None, None) => defaults.target,
            (Some(pid), None) => TreeTarget::App(id_i32("pid", pid)?),
            (None, Some(id)) => TreeTarget::Window(WindowId(id_u32("window", id)?)),
            _ => return Err(invalid("set at most one of pid and window")),
        };
        Ok(TreeOptions {
            target,
            max_depth: opt_limit("maxDepth", self.max_depth)?,
            max_nodes: opt_limit("maxNodes", self.max_nodes)?,
            visible_only: self.visible_only.unwrap_or(defaults.visible_only),
            timeout_ms: opt_limit("timeoutMs", self.timeout_ms)?.unwrap_or(defaults.timeout_ms),
        })
    }
}

/// Settings for `observe`. String fields take the toolkit's snake_case names.
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct NativeObserveOptions {
    /// `outline` (default), `compact`, `markdown`, `json` or `html`.
    pub format: Option<String>,
    /// `minimal`, `balanced` (default) or `full`.
    pub profile: Option<String>,
    /// `off`, `auto` (default) or `always`.
    pub ocr: Option<String>,
    /// Capture a screenshot even when OCR does not run.
    pub screenshot: Option<bool>,
    /// `none` (default), `point` or `frame`.
    pub coords: Option<String>,
    pub max_elements: Option<f64>,
    pub token_budget: Option<f64>,
    /// Keep the pruned accessibility tree on the result.
    pub include_tree: Option<bool>,
    pub tree: Option<NativeTreeOptions>,
}

fn named<T: serde::de::DeserializeOwned>(what: &str, name: &str) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(name.to_string()))
        .map_err(|_| invalid(format!("unknown {what} {name:?}")))
}

impl NativeObserveOptions {
    fn resolve(&self) -> Result<(ObserveOptions, RenderOptions, bool)> {
        let mut observe = match &self.profile {
            Some(profile) => ObserveOptions::profile(named("profile", profile)?),
            None => ObserveOptions::default(),
        };
        if let Some(ocr) = &self.ocr {
            observe.ocr = named("ocr mode", ocr)?;
        }
        if let Some(tree) = self.tree {
            observe.tree = tree.resolve()?;
        }
        observe.screenshot = self.screenshot.unwrap_or(false);
        let mut render = match &self.format {
            Some(format) => RenderOptions::new(named("format", format)?),
            None => RenderOptions::default(),
        };
        if let Some(coords) = &self.coords {
            render.coords = named("coords", coords)?;
        }
        render.max_elements = opt_limit("maxElements", self.max_elements)?.map(|n| n as usize);
        render.token_budget = opt_limit("tokenBudget", self.token_budget)?.map(|n| n as usize);
        Ok((observe, render, self.include_tree.unwrap_or(false)))
    }
}

/// The result of `observe`: JSON for the data, plus the frame if one was captured.
#[napi]
pub struct NativeObservation {
    json: String,
    frame: Option<cu_core::Frame>,
    marks: Arc<cu_observe::Observation>,
}

/// The marks of one observation, kept native so a screenshot can be annotated with them.
#[napi]
pub struct NativeMarks {
    pub(crate) observation: Arc<cu_observe::Observation>,
}

#[napi]
impl NativeObservation {
    /// `{"observation": ..., "rendered": ..., "actions": [...]}` with one click action (or null)
    /// per mark.
    #[napi(catch_unwind, getter)]
    pub fn json(&self) -> &str {
        &self.json
    }

    /// The screenshot taken while observing, if any.
    #[napi(catch_unwind)]
    pub fn frame(&self) -> Option<NativeFrame> {
        self.frame.clone().map(NativeFrame::from)
    }

    /// A handle on the observation's marks, for `NativeFrame.annotateObservation`.
    #[napi(catch_unwind)]
    pub fn marks(&self) -> NativeMarks {
        NativeMarks { observation: Arc::clone(&self.marks) }
    }
}

/// Render `observation` and package it the way the JavaScript `Observation` class reads it.
pub(crate) fn pack_observation(
    mut observation: cu_observe::Observation,
    render: &RenderOptions,
    frame: Option<cu_core::Frame>,
    include_tree: bool,
) -> cu_core::Result<NativeObservation> {
    let rendered = observation.render(render);
    let actions: Vec<Option<Action>> = observation.marks.iter().map(|m| m.click_action()).collect();
    if !include_tree {
        observation.tree = None;
    }
    let json = format!(
        r#"{{"observation":{},"rendered":{},"actions":{}}}"#,
        to_json(&observation)?,
        to_json(&rendered)?,
        to_json(&actions)?
    );
    Ok(NativeObservation { json: camel_keys(&json), frame, marks: Arc::new(observation) })
}

fn observe(
    backend: &Backend,
    options: &(ObserveOptions, RenderOptions, bool),
) -> cu_core::Result<NativeObservation> {
    let (observe, render, include_tree) = options;
    let (observation, frame) = cu_observe::observe_with_frame(backend, observe);
    pack_observation(observation, render, frame, *include_tree)
}

/// Which macOS privacy permissions the backend holds. `screenRecording` is null when it cannot
/// be determined without capturing (a daemon-connected computer).
#[napi(object)]
pub struct NativePermissions {
    pub accessibility: bool,
    pub screen_recording: Option<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    #[cfg(feature = "system")]
    System,
    Mock,
    Daemon,
}

pub(crate) fn to_json<T: Serialize + ?Sized>(value: &T) -> cu_core::Result<String> {
    serde_json::to_string(value).map_err(|e| Error::other(format!("serialization failed: {e}")))
}

pub(crate) fn camel<T: Serialize + ?Sized>(value: &T) -> cu_core::Result<String> {
    to_json(value).map(|json| camel_keys(&json))
}

/// A copy of one element without its subtree.
fn leaf(e: &Element) -> Element {
    Element {
        id: e.id.clone(),
        role: e.role.clone(),
        subrole: e.subrole.clone(),
        title: e.title.clone(),
        value: e.value.clone(),
        description: e.description.clone(),
        identifier: e.identifier.clone(),
        frame: e.frame,
        enabled: e.enabled,
        focused: e.focused,
        selected: e.selected,
        actions: e.actions.clone(),
        ..Element::default()
    }
}

#[derive(Serialize)]
struct Hit {
    path: ElementPath,
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<f32>,
    element: Element,
}

fn button(code: Option<f64>) -> Result<MouseButton> {
    Ok(match code.map(|c| id_u32("button", c)).transpose()?.unwrap_or(0) {
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        n if n <= 255 => MouseButton::Other(n as u8),
        n => return Err(invalid(format!("button must be at most 255, got {n}"))),
    })
}

/// Parse `"cmd+shift"` using the same aliases as key chords.
fn modifiers(names: Option<&str>) -> cu_core::Result<Modifiers> {
    match names.map(str::trim).filter(|s| !s.is_empty()) {
        // A chord needs a key; borrow the chord parser by appending a throwaway one.
        Some(names) => Ok(KeyChord::from_str(&format!("{names}+a"))?.modifiers),
        None => Ok(Modifiers::NONE),
    }
}

/// Both coordinates or neither. One without the other is an error rather than "at the cursor":
/// `click(5)` must not click wherever the pointer happens to be.
fn point(x: Option<f64>, y: Option<f64>) -> Result<Option<Point>> {
    match (x, y) {
        (Some(x), Some(y)) => Ok(Some(Point::new(finite("x", x)?, finite("y", y)?))),
        (None, None) => Ok(None),
        _ => Err(invalid("x and y must be given together")),
    }
}

fn required_point(x: f64, y: f64) -> Result<Point> {
    Ok(Point::new(finite("x", x)?, finite("y", y)?))
}

fn click_action(
    x: Option<f64>,
    y: Option<f64>,
    button_code: Option<f64>,
    count: Option<f64>,
    modifier_names: Option<&str>,
) -> Result<Action> {
    Ok(Action::Click {
        at: point(x, y)?,
        button: button(button_code)?,
        count: opt_limit("count", count)?.unwrap_or(1).clamp(1, 255) as u8,
        modifiers: modifiers(modifier_names).map_err(to_napi)?,
    })
}

fn parse_action(json: &str) -> cu_core::Result<Action> {
    serde_json::from_str(&snake_keys(json))
        .map_err(|e| Error::InvalidArgument(format!("invalid action: {e}")))
}

fn event_json(event: &InputEvent) -> serde_json::Value {
    match event {
        InputEvent::MouseMove(p) => json!({ "type": "mouse_move", "x": p.x, "y": p.y }),
        InputEvent::MouseDown { at, button, click_count, modifiers } => json!({
            "type": "mouse_down", "x": at.x, "y": at.y, "button": button,
            "clickCount": click_count, "modifiers": modifiers,
        }),
        InputEvent::MouseUp { at, button, click_count, modifiers } => json!({
            "type": "mouse_up", "x": at.x, "y": at.y, "button": button,
            "clickCount": click_count, "modifiers": modifiers,
        }),
        InputEvent::MouseDrag { to, button } => {
            json!({ "type": "mouse_drag", "x": to.x, "y": to.y, "button": button })
        }
        InputEvent::Scroll { at, dx, dy } => json!({
            "type": "scroll", "x": at.map(|p| p.x), "y": at.map(|p| p.y), "dx": dx, "dy": dy,
        }),
        InputEvent::KeyDown { key, modifiers } => {
            json!({ "type": "key_down", "key": key, "modifiers": modifiers })
        }
        InputEvent::KeyUp { key, modifiers } => {
            json!({ "type": "key_up", "key": key, "modifiers": modifiers })
        }
        InputEvent::TypeText(text) => json!({ "type": "type_text", "text": text }),
        InputEvent::ElementAction { id, action } => {
            json!({ "type": "element_action", "element": id, "action": action })
        }
        InputEvent::SetValue { id, value } => json!({ "type": "set_value", "element": id, "value": value }),
        InputEvent::Focus(id) => json!({ "type": "focus", "element": id }),
        InputEvent::Launch(app) => json!({ "type": "launch", "app": app }),
        InputEvent::Activate(pid) => json!({ "type": "activate", "pid": pid }),
        InputEvent::Quit(pid) => json!({ "type": "quit", "pid": pid }),
        InputEvent::FocusWindow(id) => json!({ "type": "focus_window", "window": id }),
        InputEvent::Open(target) => json!({ "type": "open", "target": target }),
        _ => json!({ "type": "unknown" }),
    }
}

#[cfg(all(feature = "system", target_os = "macos"))]
fn screen_recording_granted() -> Option<bool> {
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }
    // SAFETY: takes no arguments, only reads this process's TCC state and never prompts.
    Some(unsafe { CGPreflightScreenCaptureAccess() })
}

#[cfg(all(feature = "system", not(target_os = "macos")))]
fn screen_recording_granted() -> Option<bool> {
    None
}

/// A computer to observe and control: the real machine, an in-memory mock, or a daemon.
#[napi]
pub struct NativeComputer {
    pub(crate) backend: Backend,
    kind: Kind,
    mock: Option<MockComputer>,
    /// The daemon connection behind `backend`, kept for subscriptions.
    #[cfg(any(unix, windows))]
    pub(crate) client: Option<Arc<cu_daemon::Client>>,
}

pub(crate) type Task<T> = AsyncTask<Job<T>>;

impl NativeComputer {
    fn new(backend: Backend, kind: Kind, mock: Option<MockComputer>) -> Self {
        Self {
            backend,
            kind,
            mock,
            #[cfg(any(unix, windows))]
            client: None,
        }
    }

    #[cfg(any(unix, windows))]
    fn daemon(client: cu_daemon::Client) -> Self {
        let client = Arc::new(client);
        Self { backend: client.backend(), kind: Kind::Daemon, mock: None, client: Some(client) }
    }

    pub(crate) fn job<T>(&self, work: impl FnOnce(&Backend) -> cu_core::Result<T> + Send + 'static) -> Task<T>
    where
        T: napi::bindgen_prelude::ToNapiValue + napi::bindgen_prelude::TypeName + Send + 'static,
    {
        let backend = self.backend.clone();
        Job::spawn(move || work(&backend).map_err(to_napi))
    }

    fn mock_ref(&self) -> Result<&MockComputer> {
        self.mock.as_ref().ok_or_else(|| to_napi(Error::Unsupported("not a mock computer".into())))
    }

    fn permissions_of(backend: &Backend, kind: Kind) -> NativePermissions {
        NativePermissions {
            accessibility: backend.accessibility.is_trusted(),
            screen_recording: match kind {
                #[cfg(feature = "system")]
                Kind::System => screen_recording_granted(),
                Kind::Mock => Some(true),
                Kind::Daemon => None,
            },
        }
    }
}

fn find(backend: &Backend, selector: &str, mode: u32, options: &TreeOptions) -> Result<String> {
    let selector = Selector::parse(selector).map_err(|e| query_to_napi(QueryError::Parse(e)))?;
    let tree = backend.accessibility.tree(options).map_err(to_napi)?;
    let matches = match mode {
        0 => selector.select_all(&tree),
        1 => selector.select_first(&tree).into_iter().collect(),
        _ => vec![selector.select_one(&tree).map_err(query_to_napi)?],
    };
    let hits: Vec<Hit> =
        matches.into_iter().map(|m| Hit { path: m.path, score: None, element: leaf(m.element) }).collect();
    camel(&hits).map_err(to_napi)
}

fn find_best(backend: &Backend, query: &str, limit: usize, options: &TreeOptions) -> cu_core::Result<String> {
    let tree = backend.accessibility.tree(options)?;
    let hits: Vec<Hit> = cu_query::find_best(&tree, query)
        .into_iter()
        .take(limit)
        .map(|c| Hit { path: c.path, score: Some(c.score), element: leaf(c.element) })
        .collect();
    camel(&hits)
}

fn recognize(
    backend: &Backend,
    frame: Option<cu_core::Frame>,
    capture: &CaptureOptions,
) -> cu_core::Result<String> {
    let frame = match frame {
        Some(frame) => frame,
        None => backend.screen.capture(capture)?,
    };
    camel(&backend.recognize_text(&frame)?)
}

#[napi]
impl NativeComputer {
    /// The real machine. Supports macOS, Windows, and Linux X11; never prompts for permissions.
    #[napi(catch_unwind, factory)]
    pub fn system() -> napi::Result<Self> {
        #[cfg(feature = "system")]
        {
            let backend = computer_use::system_backend().map_err(to_napi)?;
            Ok(Self::new(backend, Kind::System, None))
        }
        #[cfg(not(feature = "system"))]
        Err(to_napi(Error::Unsupported("built without the `system` feature".into())))
    }

    /// An in-memory fake: one 1280x800 @2x display, one app, one window. Records input.
    #[napi(catch_unwind, factory)]
    pub fn mock() -> Self {
        let mock = MockComputer::new();
        Self::new(mock.backend(), Kind::Mock, Some(mock))
    }

    /// Connect to a running daemon over its Unix socket (default path when omitted).
    #[napi(catch_unwind, factory)]
    pub fn connect(socket_path: Option<String>) -> napi::Result<Self> {
        #[cfg(any(unix, windows))]
        {
            let client = match socket_path {
                Some(path) => cu_daemon::Client::connect(path),
                None => cu_daemon::Client::connect_default(),
            };
            Ok(Self::daemon(client.map_err(to_napi)?))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = socket_path;
            Err(to_napi(Error::Unsupported(
                "the daemon client needs Unix-domain sockets (Unix, or Windows 10 1803+)".into(),
            )))
        }
    }

    /// Connect to a daemon's token-protected TCP listener, e.g. `127.0.0.1:7878`.
    #[napi(catch_unwind, factory)]
    pub fn connect_tcp(address: String, token: String) -> napi::Result<Self> {
        #[cfg(any(unix, windows))]
        {
            let addr = address.parse().map_err(|_| invalid(format!("invalid socket address {address:?}")))?;
            Ok(Self::daemon(cu_daemon::Client::connect_tcp(addr, token).map_err(to_napi)?))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (address, token);
            Err(to_napi(Error::Unsupported("the daemon client is Unix-only".into())))
        }
    }

    /// `system`, `mock` or `daemon`.
    #[napi(catch_unwind, getter)]
    pub fn kind(&self) -> &'static str {
        match self.kind {
            #[cfg(feature = "system")]
            Kind::System => "system",
            Kind::Mock => "mock",
            Kind::Daemon => "daemon",
        }
    }

    /// Whether a text recognizer is available.
    #[napi(catch_unwind, getter)]
    pub fn has_ocr(&self) -> bool {
        self.backend.ocr.is_some()
    }

    // --- Screen -----------------------------------------------------------------------------

    #[napi(catch_unwind, ts_return_type = "Promise<NativeFrame>")]
    pub fn capture(&self, options: Option<NativeCaptureOptions>) -> napi::Result<Task<NativeFrame>> {
        let options = options.unwrap_or_default().resolve()?;
        Ok(self.job(move |b| b.screen.capture(&options).map(NativeFrame::from)))
    }

    #[napi(catch_unwind)]
    pub fn capture_sync(&self, options: Option<NativeCaptureOptions>) -> napi::Result<NativeFrame> {
        let options = options.unwrap_or_default().resolve()?;
        self.backend.screen.capture(&options).map(NativeFrame::from).map_err(to_napi)
    }

    /// JSON array of displays.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn displays(&self) -> Task<String> {
        self.job(|b| camel(&b.screen.displays()?))
    }

    #[napi(catch_unwind)]
    pub fn displays_sync(&self) -> napi::Result<String> {
        self.backend.screen.displays().and_then(|d| camel(&d)).map_err(to_napi)
    }

    // --- Pointer and keyboard ---------------------------------------------------------------

    /// Click at (`x`, `y`), or at the cursor when either is omitted. `button` is 0 left,
    /// 1 right, 2 middle, n for extra buttons; `modifiers` is e.g. `cmd+shift`.
    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn click(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        button: Option<f64>,
        count: Option<f64>,
        modifiers: Option<String>,
    ) -> napi::Result<Task<()>> {
        let action = click_action(x, y, button, count, modifiers.as_deref())?;
        Ok(self.job(move |b| b.perform(&action)))
    }

    #[napi(catch_unwind)]
    pub fn click_sync(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        button: Option<f64>,
        count: Option<f64>,
        modifiers: Option<String>,
    ) -> napi::Result<()> {
        let action = click_action(x, y, button, count, modifiers.as_deref())?;
        self.backend.perform(&action).map_err(to_napi)
    }

    #[napi(catch_unwind, js_name = "move", ts_return_type = "Promise<void>")]
    pub fn move_to(&self, x: f64, y: f64) -> napi::Result<Task<()>> {
        let to = required_point(x, y)?;
        Ok(self.job(move |b| b.input.mouse_move(to)))
    }

    #[napi(catch_unwind)]
    pub fn move_sync(&self, x: f64, y: f64) -> napi::Result<()> {
        self.backend.input.mouse_move(required_point(x, y)?).map_err(to_napi)
    }

    /// Scroll by a delta in points at (`x`, `y`) or under the cursor. Positive `dy` reveals
    /// content further down.
    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn scroll(&self, dx: f64, dy: f64, x: Option<f64>, y: Option<f64>) -> napi::Result<Task<()>> {
        let (at, dx, dy) = (point(x, y)?, finite("dx", dx)?, finite("dy", dy)?);
        Ok(self.job(move |b| b.input.scroll(at, dx, dy)))
    }

    #[napi(catch_unwind)]
    pub fn scroll_sync(&self, dx: f64, dy: f64, x: Option<f64>, y: Option<f64>) -> napi::Result<()> {
        let (at, dx, dy) = (point(x, y)?, finite("dx", dx)?, finite("dy", dy)?);
        self.backend.input.scroll(at, dx, dy).map_err(to_napi)
    }

    /// Type text as Unicode, independent of the keyboard layout.
    #[napi(catch_unwind, js_name = "type", ts_return_type = "Promise<void>")]
    pub fn type_text(&self, text: String) -> Task<()> {
        self.job(move |b| b.input.type_text(&text))
    }

    #[napi(catch_unwind)]
    pub fn type_sync(&self, text: String) -> napi::Result<()> {
        self.backend.input.type_text(&text).map_err(to_napi)
    }

    /// Press and release a chord such as `cmd+shift+a` or `Return`.
    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn key(&self, chord: String) -> napi::Result<Task<()>> {
        let chord = KeyChord::from_str(&chord).map_err(to_napi)?;
        Ok(self.job(move |b| b.input.key_chord(chord)))
    }

    #[napi(catch_unwind)]
    pub fn key_sync(&self, chord: String) -> napi::Result<()> {
        let chord = KeyChord::from_str(&chord).map_err(to_napi)?;
        self.backend.input.key_chord(chord).map_err(to_napi)
    }

    /// Press (`down`) or release one key with explicit modifier flags (`shift`, `cmd+alt`):
    /// what `keyDown` / `keyUp` do when given modifiers.
    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn key_event(&self, key: String, modifiers: Option<String>, down: bool) -> napi::Result<Task<()>> {
        let key = cu_core::Key::from_str(&key).map_err(to_napi)?;
        let modifiers = self::modifiers(modifiers.as_deref()).map_err(to_napi)?;
        Ok(self.job(
            move |b| {
                if down {
                    b.input.key_down(key, modifiers)
                } else {
                    b.input.key_up(key, modifiers)
                }
            },
        ))
    }

    /// The cursor location as `[x, y]`.
    #[napi(catch_unwind, ts_return_type = "Promise<number[]>")]
    pub fn cursor_position(&self) -> Task<Vec<f64>> {
        self.job(|b| b.input.cursor_position().map(|p| vec![p.x, p.y]))
    }

    #[napi(catch_unwind)]
    pub fn cursor_position_sync(&self) -> napi::Result<Vec<f64>> {
        self.backend.input.cursor_position().map(|p| vec![p.x, p.y]).map_err(to_napi)
    }

    /// Run any action given as JSON (`{"type":"drag","path":[...],"durationMs":200}`); element
    /// actions are routed to accessibility.
    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn perform(&self, action: String) -> napi::Result<Task<()>> {
        let action = parse_action(&action).map_err(to_napi)?;
        Ok(self.job(move |b| b.perform(&action)))
    }

    #[napi(catch_unwind)]
    pub fn perform_sync(&self, action: String) -> napi::Result<()> {
        let action = parse_action(&action).map_err(to_napi)?;
        self.backend.perform(&action).map_err(to_napi)
    }

    /// Release every key and button the input driver is holding.
    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn release_all(&self) -> Task<()> {
        self.job(|b| b.input.release_all())
    }

    // --- Accessibility ----------------------------------------------------------------------

    /// JSON of the accessibility tree.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn tree(&self, options: Option<NativeTreeOptions>) -> napi::Result<Task<String>> {
        let options = options.unwrap_or_default().resolve()?;
        Ok(self.job(move |b| camel(&b.accessibility.tree(&options)?)))
    }

    /// JSON of the deepest element at a point (without children).
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn element_at(&self, x: f64, y: f64) -> napi::Result<Task<String>> {
        let at = required_point(x, y)?;
        Ok(self.job(move |b| camel(&b.accessibility.element_at(at)?)))
    }

    /// JSON of the element with keyboard focus (without children).
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn focused_element(&self) -> Task<String> {
        self.job(|b| camel(&b.accessibility.focused_element()?))
    }

    /// JSON of one element re-read by handle (without children).
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn element(&self, id: String) -> Task<String> {
        self.job(move |b| camel(&b.accessibility.element(&ElementId::new(id))?))
    }

    /// Run a selector against a fresh tree. `mode` 0 returns every match, 1 the first, 2 exactly
    /// one (`not_found` / `ambiguous` otherwise). JSON array of `{path, element}`.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn find(
        &self,
        selector: String,
        mode: f64,
        options: Option<NativeTreeOptions>,
    ) -> napi::Result<Task<String>> {
        let mode = id_u32("mode", mode)?;
        let options = options.unwrap_or_default().resolve()?;
        let backend = self.backend.clone();
        Ok(Job::spawn(move || find(&backend, &selector, mode, &options)))
    }

    /// Rank elements against a loose description such as `ok button`. JSON array of
    /// `{path, score, element}`, best first.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn find_best(
        &self,
        query: String,
        limit: Option<f64>,
        options: Option<NativeTreeOptions>,
    ) -> napi::Result<Task<String>> {
        let options = options.unwrap_or_default().resolve()?;
        let limit = opt_limit("limit", limit)?.map_or(usize::MAX, |n| n as usize);
        Ok(self.job(move |b| find_best(b, &query, limit, &options)))
    }

    /// Prune, mark and render what is on screen.
    #[napi(catch_unwind, ts_return_type = "Promise<NativeObservation>")]
    pub fn observe(&self, options: Option<NativeObserveOptions>) -> napi::Result<Task<NativeObservation>> {
        let options = options.unwrap_or_default().resolve()?;
        Ok(self.job(move |b| observe(b, &options)))
    }

    // --- Text recognition -------------------------------------------------------------------

    /// Recognize text in `frame`, or in a fresh capture when omitted. JSON array of regions.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn ocr(
        &self,
        frame: Option<&NativeFrame>,
        capture: Option<NativeCaptureOptions>,
    ) -> napi::Result<Task<String>> {
        let frame = frame.map(|f| f.frame.clone());
        let capture = capture.unwrap_or_default().resolve()?;
        Ok(self.job(move |b| recognize(b, frame, &capture)))
    }

    // --- Applications and windows -----------------------------------------------------------

    /// JSON array of running applications.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn apps(&self) -> Task<String> {
        self.job(|b| camel(&b.apps.running_apps()?))
    }

    #[napi(catch_unwind)]
    pub fn apps_sync(&self) -> napi::Result<String> {
        self.backend.apps.running_apps().and_then(|a| camel(&a)).map_err(to_napi)
    }

    /// JSON of the frontmost application.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn frontmost_app(&self) -> Task<String> {
        self.job(|b| camel(&b.apps.frontmost_app()?))
    }

    /// JSON array of windows, front to back.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn windows(&self) -> Task<String> {
        self.job(|b| camel(&b.apps.windows()?))
    }

    #[napi(catch_unwind)]
    pub fn windows_sync(&self) -> napi::Result<String> {
        self.backend.apps.windows().and_then(|w| camel(&w)).map_err(to_napi)
    }

    /// Launch (or activate) by bundle id, name or path; resolves to the pid.
    #[napi(catch_unwind, ts_return_type = "Promise<number>")]
    pub fn launch(&self, app: String) -> Task<i32> {
        self.job(move |b| b.apps.launch(&app))
    }

    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn activate(&self, pid: f64) -> napi::Result<Task<()>> {
        let pid = id_i32("pid", pid)?;
        Ok(self.job(move |b| b.apps.activate(pid)))
    }

    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn quit(&self, pid: f64) -> napi::Result<Task<()>> {
        let pid = id_i32("pid", pid)?;
        Ok(self.job(move |b| b.apps.quit(pid)))
    }

    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn hide(&self, pid: f64) -> napi::Result<Task<()>> {
        let pid = id_i32("pid", pid)?;
        Ok(self.job(move |b| b.apps.hide(pid)))
    }

    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn unhide(&self, pid: f64) -> napi::Result<Task<()>> {
        let pid = id_i32("pid", pid)?;
        Ok(self.job(move |b| b.apps.unhide(pid)))
    }

    /// Raise a window and make it key.
    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn focus_window(&self, id: f64) -> napi::Result<Task<()>> {
        let id = WindowId(id_u32("window", id)?);
        Ok(self.job(move |b| b.apps.focus_window(id)))
    }

    /// Open a URL or file path with its default handler.
    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn open(&self, target: String) -> Task<()> {
        self.job(move |b| b.apps.open(&target))
    }

    // --- Permissions ------------------------------------------------------------------------

    #[napi(catch_unwind, ts_return_type = "Promise<NativePermissions>")]
    pub fn permissions(&self) -> Task<NativePermissions> {
        let kind = self.kind;
        self.job(move |b| Ok(Self::permissions_of(b, kind)))
    }

    #[napi(catch_unwind)]
    pub fn permissions_sync(&self) -> NativePermissions {
        Self::permissions_of(&self.backend, self.kind)
    }

    // --- Daemon -----------------------------------------------------------------------------

    /// Serve this computer to other processes over a Unix socket (default path when omitted).
    #[napi(catch_unwind)]
    pub fn serve(&self, socket_path: Option<String>) -> napi::Result<NativeDaemon> {
        NativeDaemon::start(self.backend.clone(), socket_path)
    }

    // --- Mock -------------------------------------------------------------------------------

    /// JSON array of every input event the mock has recorded, oldest first.
    #[napi(catch_unwind)]
    pub fn mock_events(&self, take: Option<bool>) -> napi::Result<String> {
        let mock = self.mock_ref()?;
        let events = if take.unwrap_or(false) { mock.take_events() } else { mock.events() };
        Ok(serde_json::Value::Array(events.iter().map(event_json).collect()).to_string())
    }

    /// JSON array of the recorded input events in the toolkit's canonical serde form,
    /// `{"event": "mouse_down", "data": {...}}` (snake_case throughout), oldest first.
    #[napi(catch_unwind)]
    pub fn mock_canonical_events(&self, take: Option<bool>) -> napi::Result<String> {
        let mock = self.mock_ref()?;
        let events = if take.unwrap_or(false) { mock.take_events() } else { mock.events() };
        to_json(&events).map_err(to_napi)
    }

    /// Forget every recorded input event.
    #[napi(catch_unwind)]
    pub fn mock_clear_events(&self) -> napi::Result<()> {
        self.mock_ref()?.clear_events();
        Ok(())
    }

    /// How many times `releaseAll` has run on the mock.
    #[napi(catch_unwind)]
    pub fn mock_release_all_count(&self) -> napi::Result<f64> {
        Ok(self.mock_ref()?.release_all_count() as f64)
    }

    /// Test hook, not part of the API: replace the mock's screen with a fresh `width` x
    /// `height` BGRA test pattern (the same gradient as the default screen) whose rows carry
    /// `padding` extra bytes of 0xAA.
    #[napi(catch_unwind, js_name = "_mockSetFrame", skip_typescript)]
    pub fn mock_set_frame(&self, width: f64, height: f64, padding: Option<f64>) -> napi::Result<()> {
        let mock = self.mock_ref()?;
        let (width, height) = (limit_u32("width", width)?.min(8192), limit_u32("height", height)?.min(8192));
        let padding = opt_limit("padding", padding)?.unwrap_or(0).min(4096) as usize;
        let stride = width as usize * 4 + padding;
        let mut data = vec![0xAA_u8; stride * height as usize];
        for (y, row) in data.chunks_exact_mut(stride.max(1)).enumerate().take(height as usize) {
            for (x, px) in row.chunks_exact_mut(4).take(width as usize).enumerate() {
                px.copy_from_slice(&[(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255]);
            }
        }
        mock.set_frame(cu_core::Frame::new(
            width,
            height,
            stride,
            cu_core::PixelFormat::Bgra8,
            MockComputer::DISPLAY,
            data,
        ));
        Ok(())
    }

    /// Replace the mock's accessibility tree. `tree` is JSON in the shape `tree()` returns
    /// (camelCase or snake_case keys).
    #[napi(catch_unwind)]
    pub fn mock_set_tree(&self, tree: String) -> napi::Result<()> {
        let mock = self.mock_ref()?;
        let tree =
            serde_json::from_str(&snake_keys(&tree)).map_err(|e| invalid(format!("invalid tree: {e}")))?;
        mock.set_tree(tree);
        Ok(())
    }

    /// Replace the text the mock's recognizer finds. `regions` is a JSON array of
    /// `{text, bounds, confidence}`.
    #[napi(catch_unwind)]
    pub fn mock_set_text(&self, regions: String) -> napi::Result<()> {
        let mock = self.mock_ref()?;
        let regions = serde_json::from_str(&snake_keys(&regions))
            .map_err(|e| invalid(format!("invalid text regions: {e}")))?;
        mock.set_text(regions);
        Ok(())
    }

    /// Simulate granting or revoking the Accessibility permission on the mock.
    #[napi(catch_unwind)]
    pub fn mock_set_trusted(&self, trusted: bool) -> napi::Result<()> {
        self.mock_ref()?.set_trusted(trusted);
        Ok(())
    }
}

/// A daemon hosted by this process.
#[napi]
pub struct NativeDaemon {
    #[cfg(any(unix, windows))]
    server: std::sync::Mutex<Option<cu_daemon::RunningServer>>,
    socket_path: String,
}

impl NativeDaemon {
    #[cfg(any(unix, windows))]
    fn start(backend: Backend, socket_path: Option<String>) -> napi::Result<Self> {
        let config = match socket_path {
            Some(path) => cu_daemon::ServerConfig::at(path),
            None => cu_daemon::ServerConfig::default(),
        };
        let server = cu_daemon::Server::bind(backend, config).map_err(to_napi)?;
        let socket_path = server.socket_path().to_string_lossy().into_owned();
        Ok(Self { server: std::sync::Mutex::new(Some(server.spawn())), socket_path })
    }

    #[cfg(not(any(unix, windows)))]
    fn start(_backend: Backend, _socket_path: Option<String>) -> napi::Result<Self> {
        Err(to_napi(Error::Unsupported(
            "the daemon needs Unix-domain sockets (Unix, or Windows 10 1803+)".into(),
        )))
    }
}

#[napi]
impl NativeDaemon {
    /// The socket clients connect to.
    #[napi(catch_unwind, getter)]
    pub fn socket_path(&self) -> &str {
        &self.socket_path
    }

    /// Engage or release the daemon's kill switch: while engaged every request that would
    /// change the machine fails with `blocked`, and `kill_switch` subscribers are told.
    /// Does nothing once the daemon has stopped.
    #[napi(catch_unwind)]
    pub fn set_kill_switch(&self, engaged: bool, reason: Option<String>) {
        #[cfg(any(unix, windows))]
        if let Some(server) = self.server.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            server.handle().set_kill_switch(engaged, reason.as_deref());
        }
        #[cfg(not(any(unix, windows)))]
        let _ = (engaged, reason);
    }

    /// Tell subscribers of `topic` (`frames`, `focus` or `apps`) to look now instead of at
    /// their next poll. Does nothing once the daemon has stopped.
    #[napi(catch_unwind)]
    pub fn notify(&self, topic: String) -> napi::Result<()> {
        #[cfg(any(unix, windows))]
        {
            let change = match topic.as_str() {
                "frames" => cu_daemon::Change::Frame,
                "focus" => cu_daemon::Change::Focus,
                "apps" => cu_daemon::Change::Apps,
                other => return Err(invalid(format!("unknown topic {other:?} (frames, focus, apps)"))),
            };
            if let Some(server) = self.server.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                server.handle().notify(change);
            }
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = topic;
            Ok(())
        }
    }

    /// Shut down gracefully; resolves once the daemon has stopped. Safe to call twice.
    #[napi(catch_unwind, ts_return_type = "Promise<void>")]
    pub fn stop(&self) -> Task<()> {
        #[cfg(any(unix, windows))]
        {
            let server = self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
            Job::spawn(move || server.map_or(Ok(()), |s| s.stop()).map_err(to_napi))
        }
        #[cfg(not(any(unix, windows)))]
        Job::spawn(|| Ok(()))
    }
}

/// Where a daemon listens when no socket path is given.
#[napi(catch_unwind)]
pub fn default_socket_path() -> napi::Result<String> {
    #[cfg(any(unix, windows))]
    {
        Ok(cu_daemon::default_socket_path().to_string_lossy().into_owned())
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(to_napi(Error::Unsupported(
            "the daemon needs Unix-domain sockets (Unix, or Windows 10 1803+)".into(),
        )))
    }
}
