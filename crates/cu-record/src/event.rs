//! The trajectory event model.
//!
//! A trajectory is a [`Header`] followed by a stream of [`Event`]s. Every backend call becomes one
//! [`EventKind::Call`] carrying the request ([`Call`]), its outcome ([`Outcome`]), and its duration;
//! frames and trees are referenced by content hash ([`FrameRef`], [`TreeRef`]) and stored once.
//! Agents add [`EventKind::Note`], [`EventKind::Reasoning`], and step boundaries.
//!
//! On the wire each event is one JSON object: `{"seq":3,"t_us":1520,"kind":"call",...}`.

use cu_core::{
    Action, AppInfo, Backend, CaptureOptions, DisplayInfo, Element, ElementId, Error, Key, KeyChord,
    Modifiers, MouseButton, Permission, Pid, PixelFormat, Point, Rect, TextRegion, TreeOptions, WindowId,
    WindowInfo,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::hash::ContentHash;

/// Format identifier stored in every header.
pub const FORMAT_NAME: &str = "cu-trajectory";
/// Major format version. Readers reject files with a larger major version.
pub const FORMAT_VERSION: u32 = 1;
/// Minor format version. Newer minors only add event kinds or optional fields; readers keep
/// unknown event kinds as [`EventKind::Unknown`] and ignore unknown fields.
///
/// * 1.0 — first release.
/// * 1.1 — `release_all`, `element_pid`, `hide`, `unhide` calls; the `maybe_pid` result;
///   `cancelled` errors keep their message; delta-encoded frame blobs (codec `delta`); redacted
///   text markers and the `redaction` header metadata.
pub const FORMAT_MINOR: u32 = 1;

fn is_false(b: &bool) -> bool {
    !*b
}

/// Trajectory-level metadata; the first record of every trajectory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Header {
    /// Always [`FORMAT_NAME`].
    pub format: String,
    pub version: u32,
    #[serde(default)]
    pub minor: u32,
    /// Wall-clock start of the recording, Unix milliseconds. Event times are offsets from here.
    pub created_unix_ms: u64,
    /// Name of the codec new frames were encoded with (blobs also carry their own codec name).
    pub encoder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Free-form metadata (task, agent, model, host...).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub meta: Map<String, Value>,
}

impl Header {
    /// A header for a recording starting now.
    pub fn new(encoder: &str) -> Self {
        let created_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Header {
            format: FORMAT_NAME.into(),
            version: FORMAT_VERSION,
            minor: FORMAT_MINOR,
            created_unix_ms,
            encoder: encoder.into(),
            title: None,
            meta: Map::new(),
        }
    }
}

/// One timestamped record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Position in the log, strictly increasing within one trajectory.
    pub seq: u64,
    /// Microseconds since the recording started (monotonic clock). For calls, the start time.
    pub t_us: u64,
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    /// Serialize as one JSON line (no trailing newline). Unknown events are written back verbatim.
    pub fn to_json(&self) -> serde_json::Result<String> {
        match &self.kind {
            EventKind::Unknown { raw, .. } => {
                let mut m = raw.clone();
                m.insert("seq".into(), self.seq.into());
                m.insert("t_us".into(), self.t_us.into());
                serde_json::to_string(&m)
            }
            _ => serde_json::to_string(self),
        }
    }

    /// Parse one JSON line. Lines whose `kind` this build does not know (from a newer minor
    /// version) become [`EventKind::Unknown`]; malformed lines are errors.
    pub fn from_json(line: &str) -> serde_json::Result<Event> {
        match serde_json::from_str::<Event>(line) {
            Ok(e) => Ok(e),
            Err(err) => {
                let Value::Object(mut m) = serde_json::from_str::<Value>(line)? else { return Err(err) };
                let kind = match m.get("kind") {
                    Some(Value::String(k)) if !EventKind::KNOWN.contains(&k.as_str()) => k.clone(),
                    // A call whose `op` this build does not know (newer minor version).
                    Some(Value::String(k)) if k == "call" && unknown_call_op(&m) => k.clone(),
                    _ => return Err(err),
                };
                let (Some(seq), Some(t_us)) =
                    (m.remove("seq").and_then(|v| v.as_u64()), m.remove("t_us").and_then(|v| v.as_u64()))
                else {
                    return Err(err);
                };
                Ok(Event { seq, t_us, kind: EventKind::Unknown { kind, raw: m } })
            }
        }
    }

    /// The time this event ended: its start plus, for calls, the call's duration (saturating).
    pub fn end_us(&self) -> u64 {
        self.t_us.saturating_add(self.as_call().map_or(0, |c| c.dur_us))
    }

    /// The call record, if this is a call event.
    pub fn as_call(&self) -> Option<&CallRecord> {
        match &self.kind {
            EventKind::Call(c) => Some(c),
            _ => None,
        }
    }
}

/// True when a `call` event's `op` or result tag is not one this build knows.
fn unknown_call_op(m: &Map<String, Value>) -> bool {
    let op = m.get("call").and_then(|c| c.get("op")).and_then(Value::as_str);
    let unknown_op = op.is_some_and(|op| !Call::KNOWN_OPS.contains(&op));
    let unknown_ret = m
        .get("result")
        .and_then(|r| r.get("ok"))
        .and_then(|ok| match ok {
            Value::String(tag) => Some(tag.as_str()),
            Value::Object(o) => o.keys().next().map(String::as_str),
            _ => None,
        })
        .is_some_and(|tag| !Ret::KNOWN.contains(&tag));
    unknown_op || unknown_ret
}

/// What happened.
// Calls are by far the most common event, so boxing them would not save memory.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventKind {
    /// A backend call: request, outcome, duration.
    Call(CallRecord),
    /// A frame observed outside a capture call, e.g. before or after an action.
    Frame(FrameObservation),
    /// App / window context at this moment.
    Context(ContextSnapshot),
    /// A free-form note from the agent or operator.
    Note {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
    },
    /// The agent's reasoning for what it is about to do.
    Reasoning { text: String },
    /// Start of a logical step (e.g. one model turn).
    StepBegin {
        step: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// End of a logical step.
    StepEnd {
        step: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        success: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// An error outside a backend call (agent, tool, recorder).
    Error { source: String, error: ErrorInfo },
    /// Frames the recorder dropped under backpressure since the previous `Dropped` event.
    Dropped { frames: u64 },
    /// Clean end of recording. Its absence means the recording was cut short.
    End(EndSummary),
    /// An event kind from a newer format minor version, kept verbatim.
    #[serde(skip)]
    Unknown { kind: String, raw: Map<String, Value> },
}

impl EventKind {
    const KNOWN: &'static [&'static str] = &[
        "call",
        "frame",
        "context",
        "note",
        "reasoning",
        "step_begin",
        "step_end",
        "error",
        "dropped",
        "end",
    ];

    /// The wire tag.
    pub fn name(&self) -> &str {
        match self {
            EventKind::Call(_) => "call",
            EventKind::Frame(_) => "frame",
            EventKind::Context(_) => "context",
            EventKind::Note { .. } => "note",
            EventKind::Reasoning { .. } => "reasoning",
            EventKind::StepBegin { .. } => "step_begin",
            EventKind::StepEnd { .. } => "step_end",
            EventKind::Error { .. } => "error",
            EventKind::Dropped { .. } => "dropped",
            EventKind::End(_) => "end",
            EventKind::Unknown { kind, .. } => kind,
        }
    }
}

/// Totals written in the final [`EventKind::End`] event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndSummary {
    pub calls: u64,
    /// Frames referenced (including duplicates and unstored ones).
    pub frames: u64,
    /// Unique frame blobs stored.
    pub unique_frames: u64,
    pub dropped_frames: u64,
}

/// A recorded backend call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallRecord {
    /// Unique per trajectory; frame observations refer to it.
    pub id: u64,
    pub call: Call,
    pub dur_us: u64,
    pub result: Outcome,
}

/// Why a frame observation was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameReason {
    /// Captured just before the action `call`.
    Before,
    /// Captured just after the action `call`.
    After,
    /// Added explicitly through the recorder.
    Manual,
}

/// A frame captured by the recorder itself (before/after an action, or added manually).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameObservation {
    pub frame: FrameRef,
    pub reason: FrameReason,
    /// The call this frame brackets, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<u64>,
}

/// App / window / cursor / display state at one moment. Fields are `None` when the query failed.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ContextSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontmost: Option<AppInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<Vec<WindowInfo>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Point>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub displays: Option<Vec<DisplayInfo>>,
}

/// A frame by reference. Per-capture metadata lives here; pixels live in the blob `hash` names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameRef {
    /// Content hash, or `None` when the frame was dropped before it could be hashed.
    pub hash: Option<ContentHash>,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub bounds: Rect,
    #[serde(default)]
    pub sequence: u64,
    /// Capture wall-clock time, Unix microseconds.
    #[serde(default)]
    pub captured_unix_us: u64,
    /// Whether the pixels were stored. `false` when sampling limits skipped them.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stored: bool,
}

/// A tree by reference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TreeRef {
    /// Hash of the tree's canonical JSON, or `None` when tree recording was off.
    pub hash: Option<ContentHash>,
    pub pid: Pid,
    pub app_name: String,
    pub nodes: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub stored: bool,
}

/// A backend error, flattened to a stable code and message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorInfo {
    /// [`cu_core::Error::code`].
    pub code: String,
    pub message: String,
}

impl From<&Error> for ErrorInfo {
    fn from(e: &Error) -> Self {
        // Keep the payload rather than Display for variants whose Display adds boilerplate, so
        // `to_error` can rebuild an equivalent error.
        let message = match e {
            Error::NotFound(m)
            | Error::Unsupported(m)
            | Error::InvalidArgument(m)
            | Error::StaleElement(m)
            | Error::Blocked(m)
            | Error::Cancelled(m)
            | Error::Other(m) => m.clone(),
            Error::PermissionDenied(p) => {
                serde_json::to_value(p).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
            }
            Error::Platform { code, message } => format!("{code}: {message}"),
            Error::Timeout(_, m) => m.clone(),
            other => other.to_string(),
        };
        ErrorInfo { code: e.code().to_string(), message }
    }
}

impl ErrorInfo {
    /// Rebuild an equivalent [`cu_core::Error`] (same `code()` and payload where possible).
    pub fn to_error(&self) -> Error {
        let m = self.message.clone();
        match self.code.as_str() {
            "not_found" => Error::NotFound(m),
            "unsupported" => Error::Unsupported(m),
            "invalid_argument" => Error::InvalidArgument(m),
            "stale_element" => Error::StaleElement(m),
            "blocked" => Error::Blocked(m),
            "cancelled" => Error::Cancelled(m),
            "permission_denied" => serde_json::from_value::<Permission>(Value::String(m.clone()))
                .map(Error::PermissionDenied)
                .unwrap_or(Error::Other(m)),
            "timeout" => Error::Timeout(std::time::Duration::ZERO, m),
            "platform" => {
                let (code, msg) = m.split_once(": ").unwrap_or(("0", &m));
                Error::platform(code.parse::<i64>().unwrap_or(0), msg)
            }
            "io" => Error::Io(std::io::Error::other(m)),
            _ => Error::Other(m),
        }
    }
}

/// Result of a call.
// Successful results dominate; boxing them would add an allocation per call.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok(Ret),
    Err(ErrorInfo),
}

impl Outcome {
    /// Whether the call succeeded.
    pub fn is_ok(&self) -> bool {
        matches!(self, Outcome::Ok(_))
    }
}

/// A call's return value. Frames and trees are by reference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ret {
    Unit,
    Bool(bool),
    Point(Point),
    Pid(Pid),
    Displays(Vec<DisplayInfo>),
    Frame(FrameRef),
    Tree(TreeRef),
    Element(Element),
    Apps(Vec<AppInfo>),
    App(AppInfo),
    Windows(Vec<WindowInfo>),
    Text(Vec<TextRegion>),
    /// `Accessibility::element_pid` (format 1.1).
    MaybePid(Option<Pid>),
}

impl Ret {
    const KNOWN: &'static [&'static str] = &[
        "unit",
        "bool",
        "point",
        "pid",
        "displays",
        "frame",
        "tree",
        "element",
        "apps",
        "app",
        "windows",
        "text",
        "maybe_pid",
    ];
}

/// Every method of the backend traits, with its arguments.
///
/// High-level input methods (`click`, `key_chord`, `drag`, `perform`) are recorded as themselves
/// rather than as the low-level events they expand to, so replays execute exactly what the
/// agent asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Call {
    // ScreenCapture
    Displays,
    Capture {
        options: CaptureOptions,
    },
    // InputDriver
    CursorPosition,
    MouseMove {
        to: Point,
    },
    MouseDown {
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    },
    MouseUp {
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    },
    MouseDragTo {
        to: Point,
        button: MouseButton,
    },
    Scroll {
        at: Option<Point>,
        dx: f64,
        dy: f64,
    },
    KeyDown {
        key: Key,
        modifiers: Modifiers,
    },
    KeyUp {
        key: Key,
        modifiers: Modifiers,
    },
    TypeText {
        text: String,
    },
    Click {
        at: Point,
        button: MouseButton,
        count: u8,
        modifiers: Modifiers,
    },
    KeyChord {
        chord: KeyChord,
    },
    Drag {
        path: Vec<Point>,
        button: MouseButton,
        duration_ms: u64,
    },
    /// `InputDriver::perform` (pointer / keyboard actions).
    Perform {
        action: Action,
    },
    /// `InputDriver::release_all` (format 1.1).
    ReleaseAll,
    // Accessibility
    IsTrusted,
    Tree {
        options: TreeOptions,
    },
    ElementAt {
        point: Point,
    },
    FocusedElement,
    Element {
        id: ElementId,
    },
    PerformAction {
        id: ElementId,
        action: String,
    },
    SetValue {
        id: ElementId,
        value: String,
    },
    Focus {
        id: ElementId,
    },
    /// `Accessibility::element_pid` (format 1.1).
    ElementPid {
        id: ElementId,
    },
    // AppControl
    RunningApps,
    FrontmostApp,
    Windows,
    Launch {
        app: String,
    },
    Activate {
        pid: Pid,
    },
    Quit {
        pid: Pid,
    },
    FocusWindow {
        id: WindowId,
    },
    Open {
        target: String,
    },
    /// `AppControl::hide` (format 1.1).
    Hide {
        pid: Pid,
    },
    /// `AppControl::unhide` (format 1.1).
    Unhide {
        pid: Pid,
    },
    // TextRecognizer
    Recognize {
        frame: FrameRef,
    },
}

impl Call {
    const KNOWN_OPS: &'static [&'static str] = &[
        "displays",
        "capture",
        "cursor_position",
        "mouse_move",
        "mouse_down",
        "mouse_up",
        "mouse_drag_to",
        "scroll",
        "key_down",
        "key_up",
        "type_text",
        "click",
        "key_chord",
        "drag",
        "perform",
        "release_all",
        "is_trusted",
        "tree",
        "element_at",
        "focused_element",
        "element",
        "perform_action",
        "set_value",
        "focus",
        "element_pid",
        "running_apps",
        "frontmost_app",
        "windows",
        "launch",
        "activate",
        "quit",
        "focus_window",
        "open",
        "hide",
        "unhide",
        "recognize",
    ];

    /// The wire tag, e.g. `"mouse_move"`.
    pub fn op(&self) -> &'static str {
        match self {
            Call::Displays => "displays",
            Call::Capture { .. } => "capture",
            Call::CursorPosition => "cursor_position",
            Call::MouseMove { .. } => "mouse_move",
            Call::MouseDown { .. } => "mouse_down",
            Call::MouseUp { .. } => "mouse_up",
            Call::MouseDragTo { .. } => "mouse_drag_to",
            Call::Scroll { .. } => "scroll",
            Call::KeyDown { .. } => "key_down",
            Call::KeyUp { .. } => "key_up",
            Call::TypeText { .. } => "type_text",
            Call::Click { .. } => "click",
            Call::KeyChord { .. } => "key_chord",
            Call::Drag { .. } => "drag",
            Call::Perform { .. } => "perform",
            Call::ReleaseAll => "release_all",
            Call::ElementPid { .. } => "element_pid",
            Call::Hide { .. } => "hide",
            Call::Unhide { .. } => "unhide",
            Call::IsTrusted => "is_trusted",
            Call::Tree { .. } => "tree",
            Call::ElementAt { .. } => "element_at",
            Call::FocusedElement => "focused_element",
            Call::Element { .. } => "element",
            Call::PerformAction { .. } => "perform_action",
            Call::SetValue { .. } => "set_value",
            Call::Focus { .. } => "focus",
            Call::RunningApps => "running_apps",
            Call::FrontmostApp => "frontmost_app",
            Call::Windows => "windows",
            Call::Launch { .. } => "launch",
            Call::Activate { .. } => "activate",
            Call::Quit { .. } => "quit",
            Call::FocusWindow { .. } => "focus_window",
            Call::Open { .. } => "open",
            Call::Recognize { .. } => "recognize",
        }
    }

    /// True for calls that change the machine (input, accessibility actions, app control);
    /// false for observations.
    pub fn is_action(&self) -> bool {
        !matches!(
            self,
            Call::Displays
                | Call::Capture { .. }
                | Call::CursorPosition
                | Call::IsTrusted
                | Call::Tree { .. }
                | Call::ElementAt { .. }
                | Call::FocusedElement
                | Call::Element { .. }
                | Call::ElementPid { .. }
                | Call::RunningApps
                | Call::FrontmostApp
                | Call::Windows
                | Call::Recognize { .. }
        )
    }

    /// The element this call targets, for accessibility actions.
    pub fn element_id(&self) -> Option<&ElementId> {
        match self {
            Call::PerformAction { id, .. } | Call::SetValue { id, .. } | Call::Focus { id } => Some(id),
            Call::Perform { action: Action::Press { element, .. } }
            | Call::Perform { action: Action::SetValue { element, .. } }
            | Call::Perform { action: Action::Focus { element } } => Some(element),
            _ => None,
        }
    }

    /// Replace the targeted element id (see [`element_id`](Self::element_id)).
    pub fn set_element_id(&mut self, new: ElementId) {
        match self {
            Call::PerformAction { id, .. } | Call::SetValue { id, .. } | Call::Focus { id } => *id = new,
            Call::Perform { action: Action::Press { element, .. } }
            | Call::Perform { action: Action::SetValue { element, .. } }
            | Call::Perform { action: Action::Focus { element } } => *element = new,
            _ => {}
        }
    }

    /// The canonical [`Action`] equivalent of an action call, used for lenient matching and
    /// script export. `None` for observations and app-control calls (see [`AppOp`]).
    ///
    /// Low-level calls lose detail in translation: `mouse_down`/`mouse_up` drop the click count
    /// and modifiers, `key_down`/`key_up` drop modifiers, `mouse_drag_to` becomes a plain move,
    /// and `release_all` has no equivalent. Use [`to_op`](Self::to_op) for a lossless
    /// conversion; this method is kept for display and for callers that only need the gist.
    pub fn to_action(&self) -> Option<Action> {
        Some(match self.clone() {
            Call::MouseMove { to } => Action::MouseMove { to },
            Call::MouseDown { at, button, .. } => Action::MouseDown { at: Some(at), button },
            Call::MouseUp { at, button, .. } => Action::MouseUp { at: Some(at), button },
            Call::MouseDragTo { to, .. } => Action::MouseMove { to },
            Call::Scroll { at, dx, dy } => Action::Scroll { at, dx, dy },
            Call::KeyDown { key, .. } => Action::KeyDown { key },
            Call::KeyUp { key, .. } => Action::KeyUp { key },
            Call::TypeText { text } => Action::TypeText { text },
            Call::Click { at, button, count, modifiers } => {
                Action::Click { at: Some(at), button, count, modifiers }
            }
            Call::KeyChord { chord } => Action::Key { chord },
            Call::Drag { path, button, duration_ms } => {
                Action::Drag { path, button, duration_ms: duration_ms.min(u64::from(u32::MAX)) as u32 }
            }
            Call::Perform { action } => action,
            Call::PerformAction { id, action } => {
                Action::Press { element: id, action: (action != "AXPress").then_some(action) }
            }
            Call::SetValue { id, value } => Action::SetValue { element: id, value },
            Call::Focus { id } => Action::Focus { element: id },
            _ => return None,
        })
    }

    /// The app-control equivalent of an app-control call.
    pub fn to_app_op(&self) -> Option<AppOp> {
        Some(match self.clone() {
            Call::Launch { app } => AppOp::Launch { app },
            Call::Activate { pid } => AppOp::Activate { pid },
            Call::Quit { pid } => AppOp::Quit { pid },
            Call::FocusWindow { id } => AppOp::FocusWindow { id },
            Call::Open { target } => AppOp::Open { target },
            Call::Hide { pid } => AppOp::Hide { pid },
            Call::Unhide { pid } => AppOp::Unhide { pid },
            _ => return None,
        })
    }

    /// The low-level input equivalent of a low-level input call (see [`InputOp`]).
    pub fn to_input_op(&self) -> Option<InputOp> {
        Some(match *self {
            Call::MouseDown { at, button, click_count, modifiers } => {
                InputOp::MouseDown { at, button, click_count, modifiers }
            }
            Call::MouseUp { at, button, click_count, modifiers } => {
                InputOp::MouseUp { at, button, click_count, modifiers }
            }
            Call::MouseDragTo { to, button } => InputOp::MouseDragTo { to, button },
            Call::KeyDown { key, modifiers } => InputOp::KeyDown { key, modifiers },
            Call::KeyUp { key, modifiers } => InputOp::KeyUp { key, modifiers },
            Call::ReleaseAll => InputOp::ReleaseAll,
            _ => return None,
        })
    }

    /// The canonical, **lossless** form of an action call: executing
    /// [`Op::to_call`] of the result does exactly what executing `self` does. `None` for
    /// observations.
    ///
    /// High-level calls become [`Op::Action`] (`click(..)` and `perform(Click)` are the same
    /// thing); low-level input calls, whose click counts and modifiers [`Action`] cannot
    /// express, become [`Op::Input`]; app control becomes [`Op::App`].
    pub fn to_op(&self) -> Option<Op> {
        if let Some(input) = self.to_input_op() {
            return Some(Op::Input(input));
        }
        if let Some(app) = self.to_app_op() {
            return Some(Op::App(app));
        }
        self.to_action().map(Op::Action)
    }

    /// Apply `f` to every point argument (used to retarget recorded coordinates).
    pub fn map_points(&mut self, mut f: impl FnMut(Point) -> Point) {
        fn opt(p: &mut Option<Point>, f: &mut impl FnMut(Point) -> Point) {
            if let Some(p) = p {
                *p = f(*p);
            }
        }
        match self {
            Call::MouseMove { to } | Call::MouseDragTo { to, .. } => *to = f(*to),
            Call::MouseDown { at, .. } | Call::MouseUp { at, .. } | Call::Click { at, .. } => *at = f(*at),
            Call::Scroll { at, .. } => opt(at, &mut f),
            Call::Drag { path, .. } => path.iter_mut().for_each(|p| *p = f(*p)),
            Call::ElementAt { point } => *point = f(*point),
            Call::Perform { action } => match action {
                Action::MouseMove { to } => *to = f(*to),
                Action::Click { at, .. }
                | Action::MouseDown { at, .. }
                | Action::MouseUp { at, .. }
                | Action::Scroll { at, .. } => opt(at, &mut f),
                Action::Drag { path, .. } => path.iter_mut().for_each(|p| *p = f(*p)),
                _ => {}
            },
            _ => {}
        }
    }

    /// The primary point this call acts on, if any (first point of a drag).
    pub fn primary_point(&self) -> Option<Point> {
        let mut first = None;
        self.clone().map_points(|p| {
            first.get_or_insert(p);
            p
        });
        first
    }

    /// Execute an action call against a live backend. Observation calls are rejected with
    /// `InvalidArgument`; they have nothing to re-execute.
    pub fn execute(&self, b: &Backend) -> cu_core::Result<()> {
        let input = &b.input;
        match self {
            Call::MouseMove { to } => input.mouse_move(*to),
            Call::MouseDown { at, button, click_count, modifiers } => {
                input.mouse_down(*at, *button, *click_count, *modifiers)
            }
            Call::MouseUp { at, button, click_count, modifiers } => {
                input.mouse_up(*at, *button, *click_count, *modifiers)
            }
            Call::MouseDragTo { to, button } => input.mouse_drag_to(*to, *button),
            Call::Scroll { at, dx, dy } => input.scroll(*at, *dx, *dy),
            Call::KeyDown { key, modifiers } => input.key_down(*key, *modifiers),
            Call::KeyUp { key, modifiers } => input.key_up(*key, *modifiers),
            Call::TypeText { text } => input.type_text(text),
            Call::Click { at, button, count, modifiers } => input.click(*at, *button, *count, *modifiers),
            Call::KeyChord { chord } => input.key_chord(*chord),
            Call::Drag { path, button, duration_ms } => {
                input.drag(path, *button, std::time::Duration::from_millis(*duration_ms))
            }
            Call::Perform { action } => b.perform(action),
            Call::PerformAction { id, action } => b.accessibility.perform_action(id, action),
            Call::SetValue { id, value } => b.accessibility.set_value(id, value),
            Call::Focus { id } => b.accessibility.focus(id),
            Call::Launch { app } => b.apps.launch(app).map(drop),
            Call::Activate { pid } => b.apps.activate(*pid),
            Call::Quit { pid } => b.apps.quit(*pid),
            Call::FocusWindow { id } => b.apps.focus_window(*id),
            Call::Open { target } => b.apps.open(target),
            Call::Hide { pid } => b.apps.hide(*pid),
            Call::Unhide { pid } => b.apps.unhide(*pid),
            Call::ReleaseAll => input.release_all(),
            other => Err(Error::InvalidArgument(format!("{} is an observation, not an action", other.op()))),
        }
    }
}

/// App-control operations, which have no [`Action`] equivalent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AppOp {
    Launch {
        app: String,
    },
    Activate {
        pid: Pid,
    },
    Quit {
        pid: Pid,
    },
    FocusWindow {
        id: WindowId,
    },
    Open {
        target: String,
    },
    /// Format 1.1.
    Hide {
        pid: Pid,
    },
    /// Format 1.1.
    Unhide {
        pid: Pid,
    },
}

/// Low-level input operations that [`Action`] cannot express without losing the click count,
/// the modifier flags, or the held button.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum InputOp {
    MouseDown { at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers },
    MouseUp { at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers },
    MouseDragTo { to: Point, button: MouseButton },
    KeyDown { key: Key, modifiers: Modifiers },
    KeyUp { key: Key, modifiers: Modifiers },
    ReleaseAll,
}

impl InputOp {
    /// The equivalent [`Call`].
    pub fn to_call(&self) -> Call {
        match *self {
            InputOp::MouseDown { at, button, click_count, modifiers } => {
                Call::MouseDown { at, button, click_count, modifiers }
            }
            InputOp::MouseUp { at, button, click_count, modifiers } => {
                Call::MouseUp { at, button, click_count, modifiers }
            }
            InputOp::MouseDragTo { to, button } => Call::MouseDragTo { to, button },
            InputOp::KeyDown { key, modifiers } => Call::KeyDown { key, modifiers },
            InputOp::KeyUp { key, modifiers } => Call::KeyUp { key, modifiers },
            InputOp::ReleaseAll => Call::ReleaseAll,
        }
    }
}

/// An action call in canonical form; see [`Call::to_op`].
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Action(Action),
    Input(InputOp),
    App(AppOp),
}

impl Op {
    /// A call that does exactly what the original call did.
    pub fn to_call(&self) -> Call {
        match self {
            Op::Action(a) => Call::Perform { action: a.clone() },
            Op::Input(i) => i.to_call(),
            Op::App(a) => a.to_call(),
        }
    }
}

impl AppOp {
    /// The equivalent [`Call`], e.g. for execution.
    pub fn to_call(&self) -> Call {
        match self.clone() {
            AppOp::Launch { app } => Call::Launch { app },
            AppOp::Activate { pid } => Call::Activate { pid },
            AppOp::Quit { pid } => Call::Quit { pid },
            AppOp::FocusWindow { id } => Call::FocusWindow { id },
            AppOp::Open { target } => Call::Open { target },
            AppOp::Hide { pid } => Call::Hide { pid },
            AppOp::Unhide { pid } => Call::Unhide { pid },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: EventKind) -> Event {
        Event { seq: 7, t_us: 1234, kind }
    }

    #[test]
    fn event_json_round_trip() {
        let events = vec![
            ev(EventKind::Call(CallRecord {
                id: 1,
                call: Call::Click {
                    at: Point::new(1.5, 2.0),
                    button: MouseButton::Right,
                    count: 2,
                    modifiers: Modifiers::CMD,
                },
                dur_us: 42,
                result: Outcome::Ok(Ret::Unit),
            })),
            ev(EventKind::Call(CallRecord {
                id: 2,
                call: Call::Perform { action: Action::key("cmd+shift+a".parse::<KeyChord>().unwrap()) },
                dur_us: 1,
                result: Outcome::Err(ErrorInfo { code: "blocked".into(), message: "nope".into() }),
            })),
            ev(EventKind::Call(CallRecord {
                id: 3,
                call: Call::Capture { options: CaptureOptions::default() },
                dur_us: 900,
                result: Outcome::Ok(Ret::Frame(FrameRef {
                    hash: Some(ContentHash(0xabc)),
                    width: 4,
                    height: 2,
                    format: PixelFormat::Bgra8,
                    bounds: Rect::new(0.0, 0.0, 2.0, 1.0),
                    sequence: 5,
                    captured_unix_us: 77,
                    stored: true,
                })),
            })),
            ev(EventKind::Note { text: "hi".into(), tag: None }),
            ev(EventKind::StepBegin { step: 1, label: Some("open".into()) }),
            ev(EventKind::End(EndSummary { calls: 3, ..Default::default() })),
            ev(EventKind::Dropped { frames: 2 }),
        ];
        for e in events {
            let line = e.to_json().unwrap();
            assert!(line.contains("\"seq\":7"), "{line}");
            assert_eq!(Event::from_json(&line).unwrap(), e, "{line}");
        }
    }

    #[test]
    fn unknown_kinds_survive() {
        let line = r#"{"seq":3,"t_us":9,"kind":"telemetry","cpu":0.5}"#;
        let e = Event::from_json(line).unwrap();
        assert_eq!(e.kind.name(), "telemetry");
        let back: Value = serde_json::from_str(&e.to_json().unwrap()).unwrap();
        assert_eq!(back, serde_json::from_str::<Value>(line).unwrap());
        // A known kind with bad fields is an error, not Unknown.
        assert!(Event::from_json(r#"{"seq":3,"t_us":9,"kind":"note"}"#).is_err());
        assert!(Event::from_json("{not json").is_err());
    }

    #[test]
    fn error_info_round_trips_codes() {
        let errors = [
            Error::NotFound("x".into()),
            Error::StaleElement("e1".into()),
            Error::PermissionDenied(Permission::Accessibility),
            Error::platform(-25204, "AX failure"),
            Error::Blocked("policy".into()),
            Error::Cancelled("kill switch".into()),
        ];
        for e in errors {
            let info = ErrorInfo::from(&e);
            let back = info.to_error();
            assert_eq!(back.code(), e.code());
            assert_eq!(back.to_string(), e.to_string());
        }
    }

    #[test]
    fn canonical_actions() {
        let c = Call::PerformAction { id: ElementId::new("a"), action: "AXPress".into() };
        assert_eq!(c.to_action(), Some(Action::Press { element: ElementId::new("a"), action: None }));
        assert!(c.is_action());
        assert!(!Call::Tree { options: TreeOptions::default() }.is_action());
        let mut d = Call::Perform { action: Action::click(Point::new(1.0, 1.0)) };
        d.map_points(|p| p.offset(10.0, 0.0));
        assert_eq!(d.primary_point(), Some(Point::new(11.0, 1.0)));
    }

    #[test]
    fn to_op_is_lossless() {
        let p = Point::new(3.0, 4.0);
        let calls = [
            Call::MouseDown { at: p, button: MouseButton::Right, click_count: 2, modifiers: Modifiers::CMD },
            Call::MouseUp { at: p, button: MouseButton::Left, click_count: 3, modifiers: Modifiers::SHIFT },
            Call::MouseDragTo { to: p, button: MouseButton::Middle },
            Call::KeyDown { key: Key::Char('a'), modifiers: Modifiers::ALT },
            Call::KeyUp { key: Key::Tab, modifiers: Modifiers::CTRL },
            Call::ReleaseAll,
            Call::Hide { pid: 7 },
            Call::Unhide { pid: 7 },
            Call::Launch { app: "X".into() },
        ];
        for c in calls {
            // Low-level and app calls survive the round trip unchanged.
            assert_eq!(c.to_op().unwrap().to_call(), c);
            assert!(c.is_action());
            let json = serde_json::to_string(&c).unwrap();
            assert_eq!(serde_json::from_str::<Call>(&json).unwrap(), c);
        }
        // High-level calls normalise to `perform`, which executes identically.
        let click = Call::Click { at: p, button: MouseButton::Right, count: 2, modifiers: Modifiers::CMD };
        let Some(Op::Action(a)) = click.to_op() else { panic!() };
        assert_eq!(
            a,
            Action::Click { at: Some(p), button: MouseButton::Right, count: 2, modifiers: Modifiers::CMD }
        );
        assert!(Call::ElementPid { id: ElementId::new("a") }.to_op().is_none());
        assert!(!Call::ElementPid { id: ElementId::new("a") }.is_action());
    }

    #[test]
    fn unknown_call_ops_from_newer_minors_survive() {
        let line = r#"{"seq":1,"t_us":2,"kind":"call","id":0,"call":{"op":"teleport","to":3},"dur_us":1,"result":{"ok":"unit"}}"#;
        let e = Event::from_json(line).unwrap();
        assert!(matches!(e.kind, EventKind::Unknown { .. }));
        assert_eq!(e.kind.name(), "call");
        let back: Value = serde_json::from_str(&e.to_json().unwrap()).unwrap();
        assert_eq!(back, serde_json::from_str::<Value>(line).unwrap());
        let line = r#"{"seq":1,"t_us":2,"kind":"call","id":0,"call":{"op":"displays"},"dur_us":1,"result":{"ok":{"hologram":1}}}"#;
        assert!(matches!(Event::from_json(line).unwrap().kind, EventKind::Unknown { .. }));
        // Known op, malformed arguments: still an error.
        let line = r#"{"seq":1,"t_us":2,"kind":"call","id":0,"call":{"op":"mouse_move"},"dur_us":1,"result":{"ok":"unit"}}"#;
        assert!(Event::from_json(line).is_err());
    }
}
