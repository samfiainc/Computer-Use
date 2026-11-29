//! The native `Computer`: every backend capability, as Promise-returning tasks plus synchronous
//! twins for the calls that finish in microseconds.
//!
//! Structured results (trees, observations, lists) are returned as JSON text with camelCase
//! keys; `lib/index.cjs` parses them and layers the public, typed API on top.

use std::str::FromStr;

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
use crate::task::Job;

/// What to capture. At most one of `display`, `window` and `region` may be set; none means the
/// main display.
#[napi(object)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeCaptureOptions {
    pub display: Option<u32>,
    pub window: Option<u32>,
    pub region: Option<NativeRect>,
    /// Downscale so neither dimension exceeds this many pixels.
    pub max_dimension: Option<u32>,
    pub show_cursor: Option<bool>,
    /// Accept a cached frame no older than this many milliseconds.
    pub max_age_ms: Option<u32>,
}

impl NativeCaptureOptions {
    fn resolve(self) -> Result<CaptureOptions> {
        let target = match (self.display, self.window, self.region) {
            (None, None, None) => CaptureTarget::MainDisplay,
            (Some(id), None, None) => CaptureTarget::Display(DisplayId(id)),
            (None, Some(id), None) => CaptureTarget::Window(WindowId(id)),
            (None, None, Some(rect)) => CaptureTarget::Region(rect.into()),
            _ => return Err(invalid("set at most one of display, window and region")),
        };
        Ok(CaptureOptions {
            target,
            max_dimension: self.max_dimension,
            show_cursor: self.show_cursor.unwrap_or(false),
            max_age_ms: self.max_age_ms.unwrap_or(0),
        })
    }
}

/// Which accessibility tree to read and how much of it. `pid` and `window` are exclusive; none
/// means the frontmost application.
#[napi(object)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeTreeOptions {
    pub pid: Option<i32>,
    pub window: Option<u32>,
    pub max_depth: Option<u32>,
    pub max_nodes: Option<u32>,
    /// Skip elements outside their window or the screen (default true).
    pub visible_only: Option<bool>,
    /// Return a partial tree after this long (0 = no limit).
    pub timeout_ms: Option<u32>,
}

impl NativeTreeOptions {
    fn resolve(self) -> Result<TreeOptions> {
        let defaults = TreeOptions::default();
        let target = match (self.pid, self.window) {
            (None, None) => defaults.target,
            (Some(pid), None) => TreeTarget::App(pid),
            (None, Some(id)) => TreeTarget::Window(WindowId(id)),
            _ => return Err(invalid("set at most one of pid and window")),
        };
        Ok(TreeOptions {
            target,
            max_depth: self.max_depth,
            max_nodes: self.max_nodes,
            visible_only: self.visible_only.unwrap_or(defaults.visible_only),
            timeout_ms: self.timeout_ms.unwrap_or(defaults.timeout_ms),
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
    pub max_elements: Option<u32>,
    pub token_budget: Option<u32>,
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
        render.max_elements = self.max_elements.map(|n| n as usize);
        render.token_budget = self.token_budget.map(|n| n as usize);
        Ok((observe, render, self.include_tree.unwrap_or(false)))
    }
}

/// The result of `observe`: JSON for the data, plus the frame if one was captured.
#[napi]
pub struct NativeObservation {
    json: String,
    frame: Option<cu_core::Frame>,
}

#[napi]
impl NativeObservation {
    /// `{"observation": ..., "rendered": ..., "actions": [...]}` with one click action (or null)
    /// per mark.
    #[napi(getter)]
    pub fn json(&self) -> &str {
        &self.json
    }

    /// The screenshot taken while observing, if any.
    #[napi]
    pub fn frame(&self) -> Option<NativeFrame> {
        self.frame.clone().map(NativeFrame::from)
    }
}

fn observe(
    backend: &Backend,
    options: &(ObserveOptions, RenderOptions, bool),
) -> cu_core::Result<NativeObservation> {
    let (observe, render, include_tree) = options;
    let (mut observation, frame) = cu_observe::observe_with_frame(backend, observe);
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
    Ok(NativeObservation { json: camel_keys(&json), frame })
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

fn to_json<T: Serialize + ?Sized>(value: &T) -> cu_core::Result<String> {
    serde_json::to_string(value).map_err(|e| Error::other(format!("serialization failed: {e}")))
}

fn camel<T: Serialize + ?Sized>(value: &T) -> cu_core::Result<String> {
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

fn button(code: Option<u32>) -> MouseButton {
    match code.unwrap_or(0) {
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        n => MouseButton::Other(n.min(255) as u8),
    }
}

/// Parse `"cmd+shift"` using the same aliases as key chords.
fn modifiers(names: Option<&str>) -> cu_core::Result<Modifiers> {
    match names.map(str::trim).filter(|s| !s.is_empty()) {
        // A chord needs a key; borrow the chord parser by appending a throwaway one.
        Some(names) => Ok(KeyChord::from_str(&format!("{names}+a"))?.modifiers),
        None => Ok(Modifiers::NONE),
    }
}

fn point(x: Option<f64>, y: Option<f64>) -> Option<Point> {
    Some(Point::new(x?, y?))
}

fn click_action(
    x: Option<f64>,
    y: Option<f64>,
    button_code: Option<u32>,
    count: Option<u32>,
    modifier_names: Option<&str>,
) -> cu_core::Result<Action> {
    Ok(Action::Click {
        at: point(x, y),
        button: button(button_code),
        count: count.unwrap_or(1).clamp(1, 255) as u8,
        modifiers: modifiers(modifier_names)?,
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
    backend: Backend,
    kind: Kind,
    mock: Option<MockComputer>,
}

type Task<T> = AsyncTask<Job<T>>;

impl NativeComputer {
    fn job<T>(&self, work: impl FnOnce(&Backend) -> cu_core::Result<T> + Send + 'static) -> Task<T>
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
    /// The real machine. Fails with `unsupported` off macOS; never prompts for permissions.
    #[napi(factory)]
    pub fn system() -> napi::Result<Self> {
        #[cfg(feature = "system")]
        {
            let backend = computer_use::system_backend().map_err(to_napi)?;
            Ok(Self { backend, kind: Kind::System, mock: None })
        }
        #[cfg(not(feature = "system"))]
        Err(to_napi(Error::Unsupported("built without the `system` feature".into())))
    }

    /// An in-memory fake: one 1280x800 @2x display, one app, one window. Records input.
    #[napi(factory)]
    pub fn mock() -> Self {
        let mock = MockComputer::new();
        Self { backend: mock.backend(), kind: Kind::Mock, mock: Some(mock) }
    }

    /// Connect to a running daemon over its Unix socket (default path when omitted).
    #[napi(factory)]
    pub fn connect(socket_path: Option<String>) -> napi::Result<Self> {
        #[cfg(unix)]
        {
            let client = match socket_path {
                Some(path) => cu_daemon::Client::connect(path),
                None => cu_daemon::Client::connect_default(),
            };
            Ok(Self { backend: client.map_err(to_napi)?.into_backend(), kind: Kind::Daemon, mock: None })
        }
        #[cfg(not(unix))]
        {
            let _ = socket_path;
            Err(to_napi(Error::Unsupported("the daemon client needs Unix sockets".into())))
        }
    }

    /// Connect to a daemon's token-protected TCP listener, e.g. `127.0.0.1:7878`.
    #[napi(factory)]
    pub fn connect_tcp(address: String, token: String) -> napi::Result<Self> {
        #[cfg(unix)]
        {
            let addr = address.parse().map_err(|_| invalid(format!("invalid socket address {address:?}")))?;
            let client = cu_daemon::Client::connect_tcp(addr, token).map_err(to_napi)?;
            Ok(Self { backend: client.into_backend(), kind: Kind::Daemon, mock: None })
        }
        #[cfg(not(unix))]
        {
            let _ = (address, token);
            Err(to_napi(Error::Unsupported("the daemon client is Unix-only".into())))
        }
    }

    /// `system`, `mock` or `daemon`.
    #[napi(getter)]
    pub fn kind(&self) -> &'static str {
        match self.kind {
            #[cfg(feature = "system")]
            Kind::System => "system",
            Kind::Mock => "mock",
            Kind::Daemon => "daemon",
        }
    }

    /// Whether a text recognizer is available.
    #[napi(getter)]
    pub fn has_ocr(&self) -> bool {
        self.backend.ocr.is_some()
    }

    // --- Screen -----------------------------------------------------------------------------

    #[napi(ts_return_type = "Promise<NativeFrame>")]
    pub fn capture(&self, options: Option<NativeCaptureOptions>) -> napi::Result<Task<NativeFrame>> {
        let options = options.unwrap_or_default().resolve()?;
        Ok(self.job(move |b| b.screen.capture(&options).map(NativeFrame::from)))
    }

    #[napi]
    pub fn capture_sync(&self, options: Option<NativeCaptureOptions>) -> napi::Result<NativeFrame> {
        let options = options.unwrap_or_default().resolve()?;
        self.backend.screen.capture(&options).map(NativeFrame::from).map_err(to_napi)
    }

    /// JSON array of displays.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn displays(&self) -> Task<String> {
        self.job(|b| camel(&b.screen.displays()?))
    }

    #[napi]
    pub fn displays_sync(&self) -> napi::Result<String> {
        self.backend.screen.displays().and_then(|d| camel(&d)).map_err(to_napi)
    }

    // --- Pointer and keyboard ---------------------------------------------------------------

    /// Click at (`x`, `y`), or at the cursor when either is omitted. `button` is 0 left,
    /// 1 right, 2 middle, n for extra buttons; `modifiers` is e.g. `cmd+shift`.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn click(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        button: Option<u32>,
        count: Option<u32>,
        modifiers: Option<String>,
    ) -> napi::Result<Task<()>> {
        let action = click_action(x, y, button, count, modifiers.as_deref()).map_err(to_napi)?;
        Ok(self.job(move |b| b.perform(&action)))
    }

    #[napi]
    pub fn click_sync(
        &self,
        x: Option<f64>,
        y: Option<f64>,
        button: Option<u32>,
        count: Option<u32>,
        modifiers: Option<String>,
    ) -> napi::Result<()> {
        let action = click_action(x, y, button, count, modifiers.as_deref()).map_err(to_napi)?;
        self.backend.perform(&action).map_err(to_napi)
    }

    #[napi(js_name = "move", ts_return_type = "Promise<void>")]
    pub fn move_to(&self, x: f64, y: f64) -> Task<()> {
        self.job(move |b| b.input.mouse_move(Point::new(x, y)))
    }

    #[napi]
    pub fn move_sync(&self, x: f64, y: f64) -> napi::Result<()> {
        self.backend.input.mouse_move(Point::new(x, y)).map_err(to_napi)
    }

    /// Scroll by a delta in points at (`x`, `y`) or under the cursor. Positive `dy` reveals
    /// content further down.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn scroll(&self, dx: f64, dy: f64, x: Option<f64>, y: Option<f64>) -> Task<()> {
        self.job(move |b| b.input.scroll(point(x, y), dx, dy))
    }

    #[napi]
    pub fn scroll_sync(&self, dx: f64, dy: f64, x: Option<f64>, y: Option<f64>) -> napi::Result<()> {
        self.backend.input.scroll(point(x, y), dx, dy).map_err(to_napi)
    }

    /// Type text as Unicode, independent of the keyboard layout.
    #[napi(js_name = "type", ts_return_type = "Promise<void>")]
    pub fn type_text(&self, text: String) -> Task<()> {
        self.job(move |b| b.input.type_text(&text))
    }

    #[napi]
    pub fn type_sync(&self, text: String) -> napi::Result<()> {
        self.backend.input.type_text(&text).map_err(to_napi)
    }

    /// Press and release a chord such as `cmd+shift+a` or `Return`.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn key(&self, chord: String) -> napi::Result<Task<()>> {
        let chord = KeyChord::from_str(&chord).map_err(to_napi)?;
        Ok(self.job(move |b| b.input.key_chord(chord)))
    }

    #[napi]
    pub fn key_sync(&self, chord: String) -> napi::Result<()> {
        let chord = KeyChord::from_str(&chord).map_err(to_napi)?;
        self.backend.input.key_chord(chord).map_err(to_napi)
    }

    /// The cursor location as `[x, y]`.
    #[napi(ts_return_type = "Promise<number[]>")]
    pub fn cursor_position(&self) -> Task<Vec<f64>> {
        self.job(|b| b.input.cursor_position().map(|p| vec![p.x, p.y]))
    }

    #[napi]
    pub fn cursor_position_sync(&self) -> napi::Result<Vec<f64>> {
        self.backend.input.cursor_position().map(|p| vec![p.x, p.y]).map_err(to_napi)
    }

    /// Run any action given as JSON (`{"type":"drag","path":[...],"durationMs":200}`); element
    /// actions are routed to accessibility.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn perform(&self, action: String) -> napi::Result<Task<()>> {
        let action = parse_action(&action).map_err(to_napi)?;
        Ok(self.job(move |b| b.perform(&action)))
    }

    #[napi]
    pub fn perform_sync(&self, action: String) -> napi::Result<()> {
        let action = parse_action(&action).map_err(to_napi)?;
        self.backend.perform(&action).map_err(to_napi)
    }

    /// Release every key and button the input driver is holding.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn release_all(&self) -> Task<()> {
        self.job(|b| b.input.release_all())
    }

    // --- Accessibility ----------------------------------------------------------------------

    /// JSON of the accessibility tree.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn tree(&self, options: Option<NativeTreeOptions>) -> napi::Result<Task<String>> {
        let options = options.unwrap_or_default().resolve()?;
        Ok(self.job(move |b| camel(&b.accessibility.tree(&options)?)))
    }

    /// JSON of the deepest element at a point (without children).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn element_at(&self, x: f64, y: f64) -> Task<String> {
        self.job(move |b| camel(&b.accessibility.element_at(Point::new(x, y))?))
    }

    /// JSON of the element with keyboard focus (without children).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn focused_element(&self) -> Task<String> {
        self.job(|b| camel(&b.accessibility.focused_element()?))
    }

    /// JSON of one element re-read by handle (without children).
    #[napi(ts_return_type = "Promise<string>")]
    pub fn element(&self, id: String) -> Task<String> {
        self.job(move |b| camel(&b.accessibility.element(&ElementId::new(id))?))
    }

    /// Run a selector against a fresh tree. `mode` 0 returns every match, 1 the first, 2 exactly
    /// one (`not_found` / `ambiguous` otherwise). JSON array of `{path, element}`.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn find(
        &self,
        selector: String,
        mode: u32,
        options: Option<NativeTreeOptions>,
    ) -> napi::Result<Task<String>> {
        let options = options.unwrap_or_default().resolve()?;
        let backend = self.backend.clone();
        Ok(Job::spawn(move || find(&backend, &selector, mode, &options)))
    }

    /// Rank elements against a loose description such as `ok button`. JSON array of
    /// `{path, score, element}`, best first.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn find_best(
        &self,
        query: String,
        limit: Option<u32>,
        options: Option<NativeTreeOptions>,
    ) -> napi::Result<Task<String>> {
        let options = options.unwrap_or_default().resolve()?;
        let limit = limit.map_or(usize::MAX, |n| n as usize);
        Ok(self.job(move |b| find_best(b, &query, limit, &options)))
    }

    /// Prune, mark and render what is on screen.
    #[napi(ts_return_type = "Promise<NativeObservation>")]
    pub fn observe(&self, options: Option<NativeObserveOptions>) -> napi::Result<Task<NativeObservation>> {
        let options = options.unwrap_or_default().resolve()?;
        Ok(self.job(move |b| observe(b, &options)))
    }

    // --- Text recognition -------------------------------------------------------------------

    /// Recognize text in `frame`, or in a fresh capture when omitted. JSON array of regions.
    #[napi(ts_return_type = "Promise<string>")]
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
    #[napi(ts_return_type = "Promise<string>")]
    pub fn apps(&self) -> Task<String> {
        self.job(|b| camel(&b.apps.running_apps()?))
    }

    #[napi]
    pub fn apps_sync(&self) -> napi::Result<String> {
        self.backend.apps.running_apps().and_then(|a| camel(&a)).map_err(to_napi)
    }

    /// JSON of the frontmost application.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn frontmost_app(&self) -> Task<String> {
        self.job(|b| camel(&b.apps.frontmost_app()?))
    }

    /// JSON array of windows, front to back.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn windows(&self) -> Task<String> {
        self.job(|b| camel(&b.apps.windows()?))
    }

    #[napi]
    pub fn windows_sync(&self) -> napi::Result<String> {
        self.backend.apps.windows().and_then(|w| camel(&w)).map_err(to_napi)
    }

    /// Launch (or activate) by bundle id, name or path; resolves to the pid.
    #[napi(ts_return_type = "Promise<number>")]
    pub fn launch(&self, app: String) -> Task<i32> {
        self.job(move |b| b.apps.launch(&app))
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn activate(&self, pid: i32) -> Task<()> {
        self.job(move |b| b.apps.activate(pid))
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn quit(&self, pid: i32) -> Task<()> {
        self.job(move |b| b.apps.quit(pid))
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn hide(&self, pid: i32) -> Task<()> {
        self.job(move |b| b.apps.hide(pid))
    }

    #[napi(ts_return_type = "Promise<void>")]
    pub fn unhide(&self, pid: i32) -> Task<()> {
        self.job(move |b| b.apps.unhide(pid))
    }

    /// Raise a window and make it key.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn focus_window(&self, id: u32) -> Task<()> {
        self.job(move |b| b.apps.focus_window(WindowId(id)))
    }

    /// Open a URL or file path with its default handler.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn open(&self, target: String) -> Task<()> {
        self.job(move |b| b.apps.open(&target))
    }

    // --- Permissions ------------------------------------------------------------------------

    #[napi(ts_return_type = "Promise<NativePermissions>")]
    pub fn permissions(&self) -> Task<NativePermissions> {
        let kind = self.kind;
        self.job(move |b| Ok(Self::permissions_of(b, kind)))
    }

    #[napi]
    pub fn permissions_sync(&self) -> NativePermissions {
        Self::permissions_of(&self.backend, self.kind)
    }

    // --- Daemon -----------------------------------------------------------------------------

    /// Serve this computer to other processes over a Unix socket (default path when omitted).
    #[napi]
    pub fn serve(&self, socket_path: Option<String>) -> napi::Result<NativeDaemon> {
        NativeDaemon::start(self.backend.clone(), socket_path)
    }

    // --- Mock -------------------------------------------------------------------------------

    /// JSON array of every input event the mock has recorded, oldest first.
    #[napi]
    pub fn mock_events(&self, take: Option<bool>) -> napi::Result<String> {
        let mock = self.mock_ref()?;
        let events = if take.unwrap_or(false) { mock.take_events() } else { mock.events() };
        Ok(serde_json::Value::Array(events.iter().map(event_json).collect()).to_string())
    }

    /// Simulate granting or revoking the Accessibility permission on the mock.
    #[napi]
    pub fn mock_set_trusted(&self, trusted: bool) -> napi::Result<()> {
        self.mock_ref()?.set_trusted(trusted);
        Ok(())
    }
}

/// A daemon hosted by this process.
#[napi]
pub struct NativeDaemon {
    #[cfg(unix)]
    server: std::sync::Mutex<Option<cu_daemon::RunningServer>>,
    socket_path: String,
}

impl NativeDaemon {
    #[cfg(unix)]
    fn start(backend: Backend, socket_path: Option<String>) -> napi::Result<Self> {
        let config = match socket_path {
            Some(path) => cu_daemon::ServerConfig::at(path),
            None => cu_daemon::ServerConfig::default(),
        };
        let server = cu_daemon::Server::bind(backend, config).map_err(to_napi)?;
        let socket_path = server.socket_path().to_string_lossy().into_owned();
        Ok(Self { server: std::sync::Mutex::new(Some(server.spawn())), socket_path })
    }

    #[cfg(not(unix))]
    fn start(_backend: Backend, _socket_path: Option<String>) -> napi::Result<Self> {
        Err(to_napi(Error::Unsupported("the daemon needs Unix sockets".into())))
    }
}

#[napi]
impl NativeDaemon {
    /// The socket clients connect to.
    #[napi(getter)]
    pub fn socket_path(&self) -> &str {
        &self.socket_path
    }

    /// Shut down gracefully; resolves once the daemon has stopped. Safe to call twice.
    #[napi(ts_return_type = "Promise<void>")]
    pub fn stop(&self) -> Task<()> {
        #[cfg(unix)]
        {
            let server = self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
            Job::spawn(move || server.map_or(Ok(()), |s| s.stop()).map_err(to_napi))
        }
        #[cfg(not(unix))]
        Job::spawn(|| Ok(()))
    }
}

/// Where a daemon listens when no socket path is given.
#[napi]
pub fn default_socket_path() -> napi::Result<String> {
    #[cfg(unix)]
    {
        Ok(cu_daemon::default_socket_path().to_string_lossy().into_owned())
    }
    #[cfg(not(unix))]
    {
        Err(to_napi(Error::Unsupported("the daemon needs Unix sockets".into())))
    }
}
