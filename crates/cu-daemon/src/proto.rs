//! Protocol messages. The same Rust types back both encodings: serde gives the JSON shape
//! documented in `PROTOCOL.md`, and [`crate::codec`] gives the compact binary one.

use std::time::Duration;

use cu_core::{
    Action, AppInfo, CaptureOptions, DisplayInfo, Element, ElementId, Error, Key, KeyChord, Modifiers,
    MouseButton, Permission, Pid, PixelFormat, Point, Rect, TextRegion, Tree, TreeOptions, WindowId,
    WindowInfo,
};
use serde::{Deserialize, Serialize};

/// Highest protocol revision this build speaks.
pub const PROTOCOL_VERSION: u32 = 1;
/// Lowest protocol revision this build still accepts.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

/// Capability names exchanged in the handshake. A capability is active on a connection only
/// when the client asked for it and the server granted it.
pub mod capability {
    /// Frames may be delivered through the POSIX shared-memory ring (Unix socket only).
    pub const SHM: &str = "shm";
    /// `subscribe` / `unsubscribe` and server-pushed events.
    pub const EVENTS: &str = "events";
    /// `batch`.
    pub const BATCH: &str = "batch";
    /// `cancel` messages are honoured for queued and long-running requests.
    pub const CANCEL: &str = "cancel";
    /// The daemon has a text recognizer; `recognize` works.
    pub const OCR: &str = "ocr";
    /// `set_kill_switch` and kill-switch events.
    pub const KILL_SWITCH: &str = "kill_switch";

    /// `release_all`: release every key and button the daemon's input driver holds. Allowed
    /// while the kill switch is engaged.
    pub const RELEASE_ALL: &str = "release_all";
    /// `element_pid`: which process owns an accessibility element.
    pub const ELEMENT_PID: &str = "element_pid";
    /// `hide` / `unhide` an application.
    pub const APP_VISIBILITY: &str = "app_visibility";
    /// `act_and_observe`: actions, a server-side wait and a capture in one round trip.
    pub const ACT_AND_OBSERVE: &str = "act_and_observe";
    /// `screen_permission`: whether the daemon's backend may capture the screen.
    pub const SCREEN_PERMISSION: &str = "screen_permission";
    /// `stats` also reports `events_dropped`.
    pub const EVENT_DROPS: &str = "event_drops";
    /// `permissions`: every privacy permission the daemon can check, in one call.
    pub const PERMISSIONS: &str = "permissions";

    /// Everything a client built from this crate knows how to use. A server that predates a
    /// capability simply does not grant it, and the client then avoids the methods behind it.
    pub const ALL: &[&str] = &[
        SHM,
        EVENTS,
        BATCH,
        CANCEL,
        OCR,
        KILL_SWITCH,
        RELEASE_ALL,
        ELEMENT_PID,
        APP_VISIBILITY,
        ACT_AND_OBSERVE,
        SCREEN_PERMISSION,
        EVENT_DROPS,
        PERMISSIONS,
    ];
}

/// How the `detail` of the daemon's kill-switch refusal begins (code `blocked`, optionally
/// followed by `": <reason>"`).
pub const KILL_SWITCH_DETAIL: &str = "kill switch engaged";

/// Error codes the protocol adds on top of [`cu_core::Error::code`].
pub mod code {
    /// The request was cancelled by a `cancel` message before or while it ran.
    pub const CANCELLED: &str = "cancelled";
    /// Framing or handshake violation; the connection is closed after this.
    pub const PROTOCOL: &str = "protocol_error";
    /// A well-framed request that could not be decoded (unknown method, bad params).
    pub const INVALID_REQUEST: &str = "invalid_request";
    /// Wrong or missing token, or a peer running as another user.
    pub const UNAUTHORIZED: &str = "unauthorized";
    /// No protocol revision in common.
    pub const UNSUPPORTED_VERSION: &str = "unsupported_version";
    /// A `frame_id` is no longer in the daemon's frame cache.
    pub const FRAME_EXPIRED: &str = "frame_expired";
    /// The daemon is shutting down.
    pub const SHUTTING_DOWN: &str = "shutting_down";
    /// The connection limit was reached.
    pub const BUSY: &str = "too_many_connections";
    /// A message or pixel payload exceeded the negotiated limits.
    pub const TOO_LARGE: &str = "too_large";
}

fn one() -> u8 {
    1
}

fn one_u32() -> u32 {
    1
}

fn yes() -> bool {
    true
}

/// First message on every connection.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    /// Lowest protocol revision the client accepts.
    #[serde(default = "one_u32")]
    pub protocol_min: u32,
    /// Highest protocol revision the client speaks.
    #[serde(default = "one_u32")]
    pub protocol_max: u32,
    /// Free-form client name, shown in logs and stats.
    #[serde(default)]
    pub client: String,
    /// Capabilities the client wants; see [`capability`].
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Shared secret, required on TCP connections and ignored on the Unix socket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl std::fmt::Debug for Hello {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hello")
            .field("protocol_min", &self.protocol_min)
            .field("protocol_max", &self.protocol_max)
            .field("client", &self.client)
            .field("capabilities", &self.capabilities)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl Hello {
    /// A hello for this build's protocol range asking for every capability.
    pub fn new(client: impl Into<String>) -> Self {
        Hello {
            protocol_min: MIN_PROTOCOL_VERSION,
            protocol_max: PROTOCOL_VERSION,
            client: client.into(),
            capabilities: capability::ALL.iter().map(|s| s.to_string()).collect(),
            token: None,
        }
    }
}

/// The server's answer to [`Hello`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelloOk {
    /// The revision both sides will speak.
    pub protocol: u32,
    /// Server name and version, e.g. `cu-daemon/0.1.0`.
    pub server: String,
    /// Capabilities granted on this connection.
    pub capabilities: Vec<String>,
    /// Connection id, unique for the life of the daemon.
    pub session: u64,
    /// The daemon's process id.
    pub pid: u32,
    /// Largest message payload the server accepts, in bytes.
    pub max_payload_len: u32,
    /// Largest out-of-band blob the server accepts or sends, in bytes.
    pub max_blob_len: u32,
}

/// How pixel data should travel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    /// Shared memory when negotiated and the frame fits a slot, otherwise inline.
    #[default]
    Auto,
    /// Raw bytes in the message blob.
    Inline,
    /// Shared memory or an `unsupported` error.
    Shm,
    /// Metadata only.
    None,
}

/// Event streams a client can subscribe to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    /// A [`Event::Frame`] whenever the capture backend produces a new frame.
    Frames,
    /// [`Event::FocusChanged`] when the frontmost application changes (and once on subscribe).
    Focus,
    /// [`Event::AppLaunched`] / [`Event::AppTerminated`].
    Apps,
    /// [`Event::KillSwitch`] when the kill switch is engaged or released.
    KillSwitch,
}

/// Parameters of `subscribe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subscribe {
    pub topics: Vec<Topic>,
    /// Poll interval for `frames`, `focus` and `apps`; 0 means the server default.
    #[serde(default)]
    pub interval_ms: u32,
    /// What to capture for `frames`.
    #[serde(default)]
    pub capture: CaptureOptions,
    /// How frame events carry pixels. `auto` means shared memory when granted, otherwise
    /// metadata only (ask for `inline` explicitly to get pixels pushed over the socket).
    #[serde(default)]
    pub transport: Transport,
}

impl Subscribe {
    pub fn new(topics: impl Into<Vec<Topic>>) -> Self {
        Subscribe {
            topics: topics.into(),
            interval_ms: 0,
            capture: CaptureOptions::default(),
            transport: Transport::Auto,
        }
    }
}

/// Where the pixels for `recognize` come from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrSource {
    /// Capture server-side and recognize; no pixels cross the socket.
    Capture(CaptureOptions),
    /// A frame the daemon served recently, by its `frame_id`.
    FrameId(u64),
    /// Client-supplied pixels in the message blob; `data` must be [`FrameData::Inline`].
    Inline(FrameInfo),
}

/// What `act_and_observe` waits for after its actions. Checked by the daemon every `poll_ms`
/// until it holds or the deadline passes; deliberately simple (richer settling logic lives in
/// a crate of its own).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Condition {
    /// Just wait this long.
    Delay { ms: u32 },
    /// The captured pixels differ from what they were before the actions ran.
    FrameChanged {
        #[serde(default)]
        capture: CaptureOptions,
    },
    /// The captured pixels have not changed for `quiet_ms` (measured after the actions).
    FrameStable {
        quiet_ms: u32,
        #[serde(default)]
        capture: CaptureOptions,
    },
    /// The frontmost application is a different one than before the actions ran.
    FocusChanged,
}

/// Parameters of `act_and_observe`: the common agent step — act, wait for the UI to react,
/// look — in one round trip instead of three or more.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActAndObserve {
    /// Run as a `batch` (uninterleaved with other clients' input). May be empty.
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default = "yes")]
    pub stop_on_error: bool,
    /// What to wait for after the actions; `None` means do not wait. Skipped when the actions
    /// were aborted or failed with `stop_on_error`.
    #[serde(default)]
    pub until: Option<Condition>,
    /// Give up waiting after this long (0 means 5 seconds). Running out is not an error: the
    /// result says whether the condition was met.
    #[serde(default)]
    pub timeout_ms: u32,
    /// How often the condition is checked (0 means every 10 ms).
    #[serde(default)]
    pub poll_ms: u32,
    /// Capture after waiting; `None` means no capture.
    #[serde(default)]
    pub capture: Option<CaptureOptions>,
    /// How the capture's pixels travel, as for `capture`.
    #[serde(default)]
    pub transport: Transport,
}

impl ActAndObserve {
    /// Run `actions`, then capture the main display, without waiting in between.
    pub fn new(actions: impl Into<Vec<Action>>) -> Self {
        ActAndObserve {
            actions: actions.into(),
            stop_on_error: true,
            until: None,
            timeout_ms: 0,
            poll_ms: 0,
            capture: Some(CaptureOptions::default()),
            transport: Transport::Auto,
        }
    }

    /// Wait for `condition` (up to `timeout_ms`) before capturing.
    pub fn until(mut self, condition: Condition, timeout_ms: u32) -> Self {
        self.until = Some(condition);
        self.timeout_ms = timeout_ms;
        self
    }
}

/// How the wait of an `act_and_observe` went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitOutcome {
    /// The condition held before the deadline.
    pub met: bool,
    /// Time spent waiting, microseconds.
    pub waited_us: u64,
    /// How many times the condition was evaluated.
    pub checks: u32,
}

/// Result of `permissions`: what the daemon's process may do, checked without prompting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Permissions {
    /// Screen Recording (`ScreenCapture::has_permission`); `None` when the backend cannot tell.
    #[serde(default)]
    pub screen_recording: Option<bool>,
    /// Accessibility (`Accessibility::is_trusted`), which input and element actions need too.
    #[serde(default)]
    pub accessibility: bool,
}

/// Result of `act_and_observe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    /// One entry per action, exactly as `batch` reports them.
    pub batch: BatchReport,
    /// Present when a condition was given and waited for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<WaitOutcome>,
    /// Present when a capture was asked for and taken. Pixels travel as for `capture`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<FrameInfo>,
}

/// A request body: the method and its parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Call {
    Ping,
    Version,
    Stats,
    Subscribe(Subscribe),
    Unsubscribe {
        subscription: u64,
    },
    SetKillSwitch {
        engaged: bool,
        #[serde(default)]
        reason: Option<String>,
    },
    Shutdown,

    Displays,
    Capture {
        #[serde(default)]
        options: CaptureOptions,
        #[serde(default)]
        transport: Transport,
    },

    CursorPosition,
    MouseMove {
        to: Point,
    },
    MouseDown {
        at: Point,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        click_count: u8,
        #[serde(default)]
        modifiers: Modifiers,
    },
    MouseUp {
        at: Point,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        click_count: u8,
        #[serde(default)]
        modifiers: Modifiers,
    },
    MouseDragTo {
        to: Point,
        #[serde(default)]
        button: MouseButton,
    },
    Scroll {
        #[serde(default)]
        at: Option<Point>,
        #[serde(default)]
        dx: f64,
        #[serde(default)]
        dy: f64,
    },
    KeyDown {
        key: Key,
        #[serde(default)]
        modifiers: Modifiers,
    },
    KeyUp {
        key: Key,
        #[serde(default)]
        modifiers: Modifiers,
    },
    TypeText {
        text: String,
    },
    Click {
        at: Point,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        count: u8,
        #[serde(default)]
        modifiers: Modifiers,
    },
    KeyChord {
        chord: KeyChord,
    },
    Drag {
        path: Vec<Point>,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        duration_ms: u32,
    },
    Perform {
        action: Action,
    },
    Batch {
        actions: Vec<Action>,
        #[serde(default = "yes")]
        stop_on_error: bool,
    },

    IsTrusted,
    Tree {
        #[serde(default)]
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

    Recognize {
        source: OcrSource,
    },

    // Added after the first release; each is behind a capability (see `capability`).
    /// Release every held key and button. Capability `release_all`.
    ReleaseAll,
    /// The pid owning an element, if the backend can tell. Capability `element_pid`.
    ElementPid {
        id: ElementId,
    },
    /// Capability `app_visibility`.
    Hide {
        pid: Pid,
    },
    /// Capability `app_visibility`.
    Unhide {
        pid: Pid,
    },
    /// Capability `act_and_observe`.
    ActAndObserve(ActAndObserve),
    /// `ScreenCapture::has_permission` of the daemon's backend, checked without prompting.
    /// Capability `screen_permission`.
    ScreenPermission,
    /// The privacy permissions of the daemon's process, checked without prompting.
    /// Capability `permissions`.
    Permissions,
}

impl Call {
    /// The snake_case method name used in JSON.
    pub fn method(&self) -> &'static str {
        match self {
            Call::Ping => "ping",
            Call::Version => "version",
            Call::Stats => "stats",
            Call::Subscribe(_) => "subscribe",
            Call::Unsubscribe { .. } => "unsubscribe",
            Call::SetKillSwitch { .. } => "set_kill_switch",
            Call::Shutdown => "shutdown",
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
            Call::Batch { .. } => "batch",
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
            Call::ReleaseAll => "release_all",
            Call::ElementPid { .. } => "element_pid",
            Call::Hide { .. } => "hide",
            Call::Unhide { .. } => "unhide",
            Call::ActAndObserve(_) => "act_and_observe",
            Call::ScreenPermission => "screen_permission",
            Call::Permissions => "permissions",
        }
    }

    /// The capability a server must have granted for this call, for calls added after the
    /// first protocol release. A client must not send such a call otherwise: an older daemon
    /// answers it with `invalid_request`.
    pub fn required_capability(&self) -> Option<&'static str> {
        match self {
            Call::ReleaseAll => Some(capability::RELEASE_ALL),
            Call::ElementPid { .. } => Some(capability::ELEMENT_PID),
            Call::Hide { .. } | Call::Unhide { .. } => Some(capability::APP_VISIBILITY),
            Call::ActAndObserve(_) => Some(capability::ACT_AND_OBSERVE),
            Call::ScreenPermission => Some(capability::SCREEN_PERMISSION),
            Call::Permissions => Some(capability::PERMISSIONS),
            _ => None,
        }
    }

    /// Every method name: the first release's in wire-code order, then later additions in the
    /// order they were added.
    pub const METHODS: &'static [&'static str] = &[
        "ping",
        "version",
        "stats",
        "subscribe",
        "unsubscribe",
        "set_kill_switch",
        "shutdown",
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
        "batch",
        "is_trusted",
        "tree",
        "element_at",
        "focused_element",
        "element",
        "perform_action",
        "set_value",
        "focus",
        "running_apps",
        "frontmost_app",
        "windows",
        "launch",
        "activate",
        "quit",
        "focus_window",
        "open",
        "recognize",
        "release_all",
        "element_pid",
        "hide",
        "unhide",
        "act_and_observe",
        "screen_permission",
        "permissions",
    ];

    /// True when the call changes the machine (synthetic input, accessibility writes, app
    /// control). Such calls are serialized against each other, refused while the kill switch
    /// is engaged, and never retried automatically by the client after an ambiguous failure.
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            Call::MouseMove { .. }
                | Call::MouseDown { .. }
                | Call::MouseUp { .. }
                | Call::MouseDragTo { .. }
                | Call::Scroll { .. }
                | Call::KeyDown { .. }
                | Call::KeyUp { .. }
                | Call::TypeText { .. }
                | Call::Click { .. }
                | Call::KeyChord { .. }
                | Call::Drag { .. }
                | Call::Perform { .. }
                | Call::Batch { .. }
                | Call::PerformAction { .. }
                | Call::SetValue { .. }
                | Call::Focus { .. }
                | Call::Launch { .. }
                | Call::Activate { .. }
                | Call::Quit { .. }
                | Call::FocusWindow { .. }
                | Call::Open { .. }
                | Call::ReleaseAll
                | Call::Hide { .. }
                | Call::Unhide { .. }
        ) || matches!(self, Call::ActAndObserve(step) if !step.actions.is_empty())
    }

    /// True when repeating the call after a lost connection cannot do harm.
    pub fn is_idempotent(&self) -> bool {
        !self.is_mutating()
            && !matches!(
                self,
                Call::Subscribe(_) | Call::Unsubscribe { .. } | Call::SetKillSwitch { .. } | Call::Shutdown
            )
    }
}

/// A reference to pixels in the daemon's shared-memory ring. See `PROTOCOL.md` for the layout
/// and the sequence-lock a reader must honour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShmRef {
    /// POSIX shared-memory object name, for `shm_open`.
    pub name: String,
    /// Slot index within the ring.
    pub slot: u32,
    /// The slot's sequence number while it holds this frame. If the slot header shows any other
    /// value before or after reading, the frame has been overwritten.
    pub seq: u64,
    /// Byte offset of the pixel data from the start of the mapping.
    pub offset: u64,
    /// Number of pixel bytes.
    pub len: u64,
}

/// Where a frame's pixels are.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameData {
    /// Not included.
    #[default]
    None,
    /// In this message's blob, which is `len` bytes long.
    Inline { len: u64 },
    /// In shared memory.
    Shm(ShmRef),
}

/// A frame description: everything in [`cu_core::Frame`] except the pixels themselves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameInfo {
    /// Daemon-assigned id, usable as [`OcrSource::FrameId`] while the frame stays cached.
    #[serde(default)]
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes per row.
    pub stride: u32,
    pub format: PixelFormat,
    /// Region of the global point space the frame covers.
    pub bounds: Rect,
    /// Capture time, microseconds since the Unix epoch.
    #[serde(default)]
    pub captured_at_us: u64,
    /// The capture backend's own counter; equal values mean the same frame.
    #[serde(default)]
    pub sequence: u64,
    #[serde(default)]
    pub data: FrameData,
}

/// Outcome of one step of a `batch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Ok,
    Error,
    /// Not attempted because an earlier step failed or the batch was aborted.
    Skipped,
}

/// Per-step result of a `batch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepResult {
    pub status: StepStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<WireError>,
    /// Time spent executing the step, microseconds.
    #[serde(default)]
    pub elapsed_us: u64,
}

/// Result of a `batch`: one entry per submitted action, in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchReport {
    pub steps: Vec<StepResult>,
    /// Number of steps that ran successfully.
    pub completed: u32,
    /// Why the batch stopped early: `"error"`, `"cancelled"`, `"kill_switch"` or
    /// `"shutting_down"`. Absent when every step was attempted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aborted: Option<String>,
}

impl BatchReport {
    /// True when every step succeeded.
    pub fn is_ok(&self) -> bool {
        self.completed as usize == self.steps.len()
    }

    /// The first failed step, as `(index, error)`.
    pub fn first_error(&self) -> Option<(usize, &WireError)> {
        self.steps.iter().enumerate().find_map(|(i, s)| s.error.as_ref().map(|e| (i, e)))
    }
}

/// Result of `version`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionInfo {
    /// Server name, `cu-daemon`.
    pub server: String,
    /// Crate version.
    pub version: String,
    /// Protocol revision in use on this connection.
    pub protocol: u32,
    /// Capabilities granted on this connection.
    pub capabilities: Vec<String>,
    /// Every method the server implements.
    pub methods: Vec<String>,
    pub pid: u32,
}

/// Result of `stats`. Counters are totals since the daemon started.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Stats {
    pub uptime_ms: u64,
    /// Currently connected clients.
    pub connections: u32,
    pub connections_total: u64,
    pub requests: u64,
    /// Requests that returned an error.
    pub errors: u64,
    pub events_sent: u64,
    /// Total time spent inside request handlers, microseconds.
    pub busy_us: u64,
    /// Frames delivered through shared memory, including reuse hits.
    pub frames_shm: u64,
    /// Shared-memory deliveries that found the frame already in a slot (no copy).
    pub frames_shm_reused: u64,
    pub frames_inline: u64,
    pub subscriptions: u32,
    pub kill_switch: bool,
    /// Events dropped because a client fell behind (superseded frame events first), across all
    /// connections. Present only when capability `event_drops` was granted: in the binary
    /// encoding it is an extra trailing field an older client could not decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events_dropped: Option<u64>,
}

/// A successful response body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "result", rename_all = "snake_case")]
pub enum Reply {
    /// The call succeeded and has nothing to return.
    Unit,
    Pong {
        /// Server wall-clock time, microseconds since the Unix epoch.
        time_us: u64,
    },
    Version(VersionInfo),
    Stats(Stats),
    Subscribed {
        subscription: u64,
    },
    Displays(Vec<DisplayInfo>),
    Frame(FrameInfo),
    Point(Point),
    Bool(bool),
    Tree(Tree),
    Element(Element),
    Apps(Vec<AppInfo>),
    App(AppInfo),
    Windows(Vec<WindowInfo>),
    Pid(Pid),
    Text(Vec<TextRegion>),
    Batch(BatchReport),
    /// `element_pid`: the owning process, or `None` when the backend cannot tell cheaply.
    MaybePid(Option<Pid>),
    /// `act_and_observe`.
    Observation(Observation),
    /// `screen_permission`: `None` when the backend cannot tell.
    MaybeBool(Option<bool>),
    /// `permissions`.
    Permissions(Permissions),
}

impl Reply {
    /// The snake_case `kind` tag used in JSON.
    pub fn kind(&self) -> &'static str {
        match self {
            Reply::Unit => "unit",
            Reply::Pong { .. } => "pong",
            Reply::Version(_) => "version",
            Reply::Stats(_) => "stats",
            Reply::Subscribed { .. } => "subscribed",
            Reply::Displays(_) => "displays",
            Reply::Frame(_) => "frame",
            Reply::Point(_) => "point",
            Reply::Bool(_) => "bool",
            Reply::Tree(_) => "tree",
            Reply::Element(_) => "element",
            Reply::Apps(_) => "apps",
            Reply::App(_) => "app",
            Reply::Windows(_) => "windows",
            Reply::Pid(_) => "pid",
            Reply::Text(_) => "text",
            Reply::Batch(_) => "batch",
            Reply::MaybePid(_) => "maybe_pid",
            Reply::Observation(_) => "observation",
            Reply::MaybeBool(_) => "maybe_bool",
            Reply::Permissions(_) => "permissions",
        }
    }
}

/// A server-pushed notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum Event {
    /// A new frame is available.
    Frame(FrameInfo),
    FocusChanged {
        app: AppInfo,
    },
    AppLaunched {
        app: AppInfo,
    },
    AppTerminated {
        app: AppInfo,
    },
    KillSwitch {
        engaged: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The daemon is going away. Sent to every client with `subscription` 0.
    Shutdown {
        reason: String,
    },
}

/// A structured error: [`cu_core::Error`] flattened so any language can act on it, and so the
/// Rust client can rebuild the original variant.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WireError {
    /// [`cu_core::Error::code`], or one of [`code`].
    pub code: String,
    /// Human-readable description.
    pub message: String,
    /// The variant's own text without the generic prefix (`"window 7"` for `not_found`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Which permission is missing, for `permission_denied`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<Permission>,
    /// How long was waited, for `timeout`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// The OS status code, for `platform`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_code: Option<i64>,
}

impl WireError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        WireError { code: code.to_string(), message: message.into(), ..Default::default() }
    }

    /// The daemon's own kill-switch refusal ([`WireError::kill_switch`]): code `blocked` (the
    /// wire contract), a detail starting with [`KILL_SWITCH_DETAIL`], and that same text as the
    /// message. A backend's `Error::Blocked` always carries the `blocked by policy: ` prefix in
    /// its message, so it is never mistaken for one.
    pub fn is_kill_switch(&self) -> bool {
        self.code == "blocked"
            && self.detail.as_deref().is_some_and(|d| d.starts_with(KILL_SWITCH_DETAIL) && d == self.message)
    }

    /// The error the daemon answers with while its kill switch is engaged.
    pub fn kill_switch(reason: Option<&str>) -> WireError {
        let text = match reason {
            Some(r) => format!("{KILL_SWITCH_DETAIL}: {r}"),
            None => KILL_SWITCH_DETAIL.to_string(),
        };
        WireError { detail: Some(text.clone()), ..WireError::new("blocked", text) }
    }

    /// Rebuild the [`cu_core::Error`] this was made from. `cancelled` (whether raised by the
    /// backend or by a `cancel` message) becomes [`Error::Cancelled`], and so does the daemon's
    /// kill-switch refusal ([`is_kill_switch`](Self::is_kill_switch)): `cu_core` defines a kill
    /// switch as cancellation, which is what cu-safety's guard returns too, so a frontend stops
    /// its loop the same way whichever kill switch tripped. Other protocol-level codes become
    /// [`Error::Other`] with the code as a prefix.
    pub fn into_error(self) -> Error {
        if self.is_kill_switch() {
            return Error::Cancelled(self.detail.unwrap_or(self.message));
        }
        let WireError { code, message, detail, permission, timeout_ms, platform_code } = self;
        let text = |detail: Option<String>, message: String| detail.unwrap_or(message);
        match (code.as_str(), permission) {
            ("permission_denied", Some(p)) => Error::PermissionDenied(p),
            ("not_found", _) => Error::NotFound(text(detail, message)),
            ("timeout", _) => {
                Error::Timeout(Duration::from_millis(timeout_ms.unwrap_or(0)), text(detail, message))
            }
            ("unsupported", _) => Error::Unsupported(text(detail, message)),
            ("invalid_argument", _) => Error::InvalidArgument(text(detail, message)),
            ("stale_element", _) => Error::StaleElement(text(detail, message)),
            ("blocked", _) => Error::Blocked(text(detail, message)),
            ("cancelled", _) => Error::Cancelled(text(detail, message)),
            ("platform", _) => {
                Error::Platform { code: platform_code.unwrap_or(0), message: text(detail, message) }
            }
            ("io", _) => Error::Io(std::io::Error::other(text(detail, message))),
            ("other", _) => Error::Other(text(detail, message)),
            _ => Error::Other(format!("{code}: {message}")),
        }
    }
}

impl From<&Error> for WireError {
    fn from(e: &Error) -> Self {
        let mut w = WireError::new(e.code(), e.to_string());
        match e {
            Error::PermissionDenied(p) => w.permission = Some(*p),
            Error::NotFound(s)
            | Error::Unsupported(s)
            | Error::InvalidArgument(s)
            | Error::StaleElement(s)
            | Error::Blocked(s)
            | Error::Cancelled(s)
            | Error::Other(s) => w.detail = Some(s.clone()),
            Error::Timeout(d, s) => {
                w.timeout_ms = Some(d.as_millis().min(u128::from(u64::MAX)) as u64);
                w.detail = Some(s.clone());
            }
            Error::Platform { code, message } => {
                w.platform_code = Some(*code);
                w.detail = Some(message.clone());
            }
            Error::Io(io) => w.detail = Some(io.to_string()),
            _ => {}
        }
        w
    }
}

impl From<Error> for WireError {
    fn from(e: Error) -> Self {
        WireError::from(&e)
    }
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// Anything a client may send.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Hello(Hello),
    Request {
        /// Chosen by the client; echoed in the response. Must be unique among in-flight requests.
        id: u64,
        #[serde(flatten)]
        call: Call,
    },
    /// Ask the server to abandon request `id`. There is no direct reply: the request itself
    /// answers with a `cancelled` error, a partial batch report, or its normal result if it
    /// had already finished.
    Cancel {
        id: u64,
    },
}

/// Anything a server may send.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    HelloOk(HelloOk),
    Response {
        id: u64,
        #[serde(flatten)]
        reply: Reply,
    },
    /// Request `id` failed.
    Error {
        id: u64,
        error: WireError,
    },
    Event {
        /// The subscription this belongs to (0 for broadcast events such as `shutdown`).
        subscription: u64,
        /// Per-subscription counter starting at 1; a gap means events were dropped.
        seq: u64,
        #[serde(flatten)]
        event: Event,
    },
    /// Connection-level failure; the server closes the connection after sending it.
    Fatal {
        error: WireError,
    },
}
