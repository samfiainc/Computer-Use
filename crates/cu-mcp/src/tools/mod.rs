//! Tool definitions (names, descriptions, JSON Schemas, annotations) and shared result types.

mod computer;
mod exec;
mod target;
mod wait;

use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::config::{Config, CoordinateSpace, ToolProfile};
use crate::protocol::Version;

pub(crate) use exec::call;

/// Behaviour hints clients use to decide what needs confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Annotations {
    pub read_only: bool,
    pub destructive: bool,
    pub idempotent: bool,
    pub open_world: bool,
}

const READ: Annotations =
    Annotations { read_only: true, destructive: false, idempotent: true, open_world: false };
const ACT: Annotations =
    Annotations { read_only: false, destructive: true, idempotent: false, open_world: false };
const SAFE_ACT: Annotations =
    Annotations { read_only: false, destructive: false, idempotent: true, open_world: false };

/// A tool as advertised in `tools/list`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDef {
    pub name: &'static str,
    pub title: &'static str,
    pub description: String,
    pub input_schema: Value,
    pub output_schema: Option<Value>,
    pub annotations: Annotations,
}

impl ToolDef {
    /// The `Tool` object for `tools/list`, shaped for the client's protocol version.
    pub fn to_value(&self, version: Version) -> Value {
        let mut m = Map::new();
        m.insert("name".into(), self.name.into());
        if version.has_structured_output() {
            m.insert("title".into(), self.title.into());
        }
        m.insert("description".into(), self.description.clone().into());
        m.insert("inputSchema".into(), self.input_schema.clone());
        if version.has_structured_output() {
            if let Some(s) = &self.output_schema {
                m.insert("outputSchema".into(), s.clone());
            }
        }
        if version.has_annotations() {
            let a = self.annotations;
            let mut ann = json!({ "readOnlyHint": a.read_only, "openWorldHint": a.open_world });
            if !version.has_structured_output() {
                // 2025-03-26 has no top-level `title`; later revisions prefer it over this one.
                ann["title"] = self.title.into();
            }
            if !a.read_only {
                ann["destructiveHint"] = a.destructive.into();
                ann["idempotentHint"] = a.idempotent.into();
            }
            m.insert("annotations".into(), ann);
        }
        Value::Object(m)
    }
}

/// Why a tool call failed. Everything except [`ToolError::Cancelled`] becomes a result with
/// `isError: true`, so the model can read it and correct itself.
#[derive(Debug)]
pub enum ToolError {
    /// Bad arguments or state the model can fix.
    Invalid(String),
    /// The backend failed.
    Backend(cu_core::Error),
    /// The request was cancelled; no response is sent.
    Cancelled,
}

impl ToolError {
    pub fn message(&self) -> String {
        match self {
            ToolError::Invalid(m) => m.clone(),
            ToolError::Backend(cu_core::Error::PermissionDenied(p)) => format!(
                "permission denied: {p}. Ask the user to grant it to the app running this server in \
                 System Settings > Privacy & Security > {p}, then retry."
            ),
            ToolError::Backend(e) => format!("{} ({})", e, e.code()),
            ToolError::Cancelled => "cancelled".into(),
        }
    }
}

impl From<cu_core::Error> for ToolError {
    fn from(e: cu_core::Error) -> Self {
        match e {
            cu_core::Error::InvalidArgument(m) => ToolError::Invalid(m),
            other => ToolError::Backend(other),
        }
    }
}

/// A tool result before it is shaped for the wire.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolOutput {
    pub content: Vec<Value>,
    pub structured: Option<Value>,
    pub is_error: bool,
}

impl ToolOutput {
    pub fn text(s: impl Into<String>) -> Self {
        Self { content: vec![text_block(s)], ..Self::default() }
    }

    pub fn error(s: impl Into<String>) -> Self {
        Self { content: vec![text_block(s)], structured: None, is_error: true }
    }

    /// Structured result, mirrored as compact JSON text for clients without structured output.
    pub fn json(v: Value) -> Self {
        Self { content: vec![text_block(v.to_string())], structured: Some(v), is_error: false }
    }

    /// The `CallToolResult` body (without `resultType` / `_meta`).
    pub fn into_value(self, version: Version) -> Value {
        let mut m = Map::new();
        m.insert("content".into(), Value::Array(self.content));
        if version.has_structured_output() {
            if let Some(s) = self.structured {
                m.insert("structuredContent".into(), s);
            }
        }
        m.insert("isError".into(), self.is_error.into());
        Value::Object(m)
    }
}

pub fn text_block(s: impl Into<String>) -> Value {
    json!({ "type": "text", "text": s.into() })
}

/// The `ImageContent` block for an encoded screenshot.
pub(crate) fn image_block(shot: &crate::engine::Shot) -> Value {
    json!({
        "type": "image",
        "data": crate::base64::encode(&shot.image.data),
        "mimeType": shot.image.format.mime_type(),
    })
}

/// An element reference: an index from a tree listing (`3`, `"3"`, `"[3]"`), a backend element
/// id string, or (with the `query` feature) a selector matching exactly one element.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum ElementRef {
    Index(u64),
    Id(String),
}

/// Longest accepted element reference / selector string.
pub const MAX_SELECTOR_CHARS: usize = 2000;

fn element_schema() -> Value {
    let description = if cfg!(feature = "query") {
        "Element index from get_ui_tree/find_elements (e.g. 12), or a selector matching one element."
    } else {
        "Element index from get_ui_tree/find_elements (e.g. 12)."
    };
    json!({ "type": ["integer", "string"], "description": description })
}

/// The `observe` argument of acting tools. Only the first tool that carries it explains it;
/// the server instructions cover the rest.
fn observe_schema(explain: bool) -> Value {
    let mut s = json!({ "type": "string", "enum": ["none", "tree", "diff", "screenshot"] });
    if explain {
        s["description"] =
            "Also return the UI after it settles: tree, diff (changes since the last tree) or screenshot. Saves a round trip.".into();
    }
    s
}

/// The `target` argument: an element named by text and/or role, found when the call runs. Only
/// the first tool that carries it explains it.
fn target_schema(explain: bool) -> Value {
    let mut s = json!({ "type": ["object", "string"] });
    if explain {
        s["description"] = "Instead of x/y: {text, role} of an element, looked up when the step runs (waits for it \
                            to appear), e.g. {\"text\":\"Save\",\"role\":\"button\"}. Works for UI an earlier \
                            step opens."
            .into();
    }
    s
}

/// The `settle` argument, advertised on `batch` and accepted by every acting tool.
fn settle_schema() -> Value {
    json!({
        "type": ["boolean", "object"],
        "description": "false: steps do not wait for the screen to settle. {react_ms, quiet_ms, max_ms}: other timings."
    })
}

/// Coordinate parameters shared by pointer tools.
fn point_props(space: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("x".into(), json!({ "type": "number", "description": format!("In {space}.") }));
    m.insert("y".into(), json!({ "type": "number" }));
    m.insert(
        "element".into(),
        json!({ "type": ["integer", "string"], "description": "Instead of x/y: element index." }),
    );
    m.insert(
        "screenshot_id".into(),
        json!({ "type": "integer", "description": "x/y refer to this earlier screenshot." }),
    );
    m
}

fn object(props: Map<String, Value>, required: &[&str]) -> Value {
    let mut s = json!({ "type": "object", "properties": props, "additionalProperties": false });
    if !required.is_empty() {
        s["required"] = json!(required);
    }
    s
}

fn props(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

fn rect_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "description": description,
        "properties": {
            "x": { "type": "number" }, "y": { "type": "number" },
            "width": { "type": "number" }, "height": { "type": "number" }
        },
        "required": ["x", "y", "width", "height"]
    })
}

const MODIFIERS: [&str; 5] = ["cmd", "shift", "alt", "ctrl", "fn"];

/// Tools a `batch` step may run.
pub const BATCHABLE: &[&str] = &[
    "click",
    "move_mouse",
    "drag",
    "scroll",
    "type_text",
    "press_key",
    "press_element",
    "set_value",
    "focus_element",
    "launch_app",
    "activate_app",
    "focus_window",
    "open_url",
    "wait",
    "wait_for",
    "get_ui_tree",
    "find_elements",
    "find_text",
    "list_apps",
    "list_windows",
];

/// Tools that accept `observe` and can return the settled UI in the same response.
pub const OBSERVING: &[&str] = &[
    "click",
    "move_mouse",
    "drag",
    "scroll",
    "type_text",
    "press_key",
    "press_element",
    "set_value",
    "focus_element",
    "launch_app",
    "activate_app",
    "focus_window",
    "open_url",
    "wait",
    "wait_for",
];

/// The tools of [`ToolProfile::Minimal`]: enough for a full perceive-act loop.
pub const MINIMAL: &[&str] =
    &["screenshot", "get_ui_tree", "click", "type_text", "press_key", "scroll", "launch_app", "batch"];

/// Rarely needed arguments that [`ToolProfile::Minimal`] leaves out of the advertised schemas
/// to save tokens. The server still accepts them.
pub const MINIMAL_HIDDEN: &[(&str, &[&str])] = &[
    ("screenshot", &["display_id", "region", "max_dimension", "format", "quality"]),
    ("click", &["screenshot_id"]),
    ("scroll", &["screenshot_id"]),
    ("get_ui_tree", &["pid", "max_depth", "max_nodes", "include_offscreen", "detail"]),
    ("batch", &["stop_on_error", "pause_ms", "max_dimension", "format", "settle"]),
];

/// Every tool this crate can expose, before filtering.
pub fn all_definitions(config: &Config) -> Vec<ToolDef> {
    let space = match config.coordinates {
        CoordinateSpace::Screenshot => "pixels of the latest screenshot",
        CoordinateSpace::Points => "global screen points",
    };
    let max = config.max_dimension;
    let button = || json!({ "type": "string", "enum": ["left", "right", "middle"] });
    let mut defs = vec![
        ToolDef {
            name: "screenshot",
            title: "Take screenshot",
            description: format!(
                "Capture the screen (or a window/region), longest edge {max}px. x/y passed to other tools are \
                 pixels of the most recent screenshot."
            ),
            input_schema: object(
                props(json!({
                    "window_id": { "type": "integer", "description": "Only this window (from list_windows)." },
                    "display_id": { "type": "integer" },
                    "region": rect_schema(&format!("Only this rectangle, in {space}.")),
                    "max_dimension": { "type": "integer", "minimum": 64, "maximum": 4096 },
                    "format": { "type": "string", "enum": ["jpeg", "png"] },
                    "quality": { "type": "integer", "minimum": 1, "maximum": 100 }
                })),
                &[],
            ),
            output_schema: Some(json!({
                "type": "object",
                "properties": {
                    "screenshot_id": { "type": "integer" },
                    "width": { "type": "integer" }, "height": { "type": "integer" },
                    "format": { "type": "string" },
                    "bounds": rect_schema("Region of global screen points the image covers."),
                    "points_per_pixel": { "type": "number" }
                },
                "required": ["screenshot_id", "width", "height", "format", "bounds", "points_per_pixel"]
            })),
            annotations: READ,
        },
        ToolDef {
            name: "click",
            title: "Click",
            description: "Click at x/y, an element or a `target` (default: where the pointer is). count 2 = \
                          double-click. Returns once the screen has settled and says if nothing changed."
                .into(),
            input_schema: object(
                {
                    let mut p = point_props(space);
                    p.insert("target".into(), target_schema(true));
                    p.insert("button".into(), button());
                    p.insert("count".into(), json!({ "type": "integer", "minimum": 1, "maximum": 3 }));
                    p.insert("modifiers".into(), json!({ "type": "array", "items": { "type": "string", "enum": MODIFIERS } }));
                    p.insert("observe".into(), observe_schema(true));
                    p
                },
                &[],
            ),
            output_schema: None,
            annotations: ACT,
        },
        ToolDef {
            name: "move_mouse",
            title: "Move pointer",
            description: "Move the pointer to x/y or an element, e.g. to reveal hover menus.".into(),
            input_schema: object(
                {
                    let mut p = point_props(space);
                    p.insert("target".into(), target_schema(false));
                    p.insert("observe".into(), observe_schema(false));
                    p
                },
                &[],
            ),
            output_schema: None,
            annotations: SAFE_ACT,
        },
        ToolDef {
            name: "drag",
            title: "Drag",
            description: format!("Press at `from`, move to `to`, release. Both are [x, y] in {space}."),
            input_schema: object(
                props(json!({
                    "from": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                    "to": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                    "button": button(),
                    "duration_ms": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "Some apps need >0." },
                    "screenshot_id": { "type": "integer", "minimum": 0 },
                    "observe": observe_schema(false)
                })),
                &["from", "to"],
            ),
            output_schema: None,
            annotations: ACT,
        },
        ToolDef {
            name: "scroll",
            title: "Scroll",
            description: format!(
                "Scroll at x/y or over an element (default: under the pointer). \"down\" reveals content further \
                 down. amount: wheel notches of ~{} points, default 3.",
                exec::NOTCH_POINTS
            ),
            input_schema: object(
                {
                    let mut p = point_props(space);
                    p.insert("target".into(), target_schema(false));
                    p.insert("direction".into(), json!({ "type": "string", "enum": ["up", "down", "left", "right"] }));
                    p.insert("amount".into(), json!({ "type": "number", "exclusiveMinimum": 0, "maximum": 100 }));
                    p.insert("observe".into(), observe_schema(false));
                    p
                },
                &["direction"],
            ),
            output_schema: None,
            annotations: Annotations { idempotent: false, ..SAFE_ACT },
        },
        ToolDef {
            name: "type_text",
            title: "Type text",
            description: "Type text into the focused field, or into `target` (clicked first). submit presses Return \
                          afterwards. To fill a known field without clicking, prefer set_value."
                .into(),
            input_schema: object(
                props(json!({
                    "text": { "type": "string", "maxLength": exec::MAX_TYPE_CHARS },
                    "target": target_schema(false),
                    "submit": { "type": "boolean" },
                    "observe": observe_schema(false)
                })),
                &["text"],
            ),
            output_schema: None,
            annotations: ACT,
        },
        ToolDef {
            name: "press_key",
            title: "Press key",
            description: format!(
                "Press a key or chord: \"return\", \"escape\", \"{}\", \"{}\", \"page_down\". {}",
                crate::platform::COPY,
                crate::platform::REOPEN_TAB,
                crate::platform::MODIFIER_NOTE
            ),
            input_schema: object(
                props(json!({
                    "key": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "repeat": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "observe": observe_schema(false)
                })),
                &["key"],
            ),
            output_schema: None,
            annotations: ACT,
        },
        ToolDef {
            name: "get_ui_tree",
            title: "Read UI tree",
            description: if cfg!(feature = "observe") {
                "Read the frontmost app's UI (or a given app/window) as compact text with interactive elements \
                 numbered `[n]`. Pass n as `element` to other tools; numbers stay stable between calls. Cheaper and \
                 more precise than a screenshot for standard controls."
                    .to_string()
            } else {
                format!(
                    "Read the frontmost app's UI tree (or a given app/window), one element per line: \
                     `[n] role \"label\" value=… @x,y wxh` ({space}). Pass n as `element` to other tools; numbers \
                     stay stable between calls. Cheaper and more precise than a screenshot for standard controls."
                )
            },
            input_schema: object(
                {
                    let mut p = props(json!({
                        "pid": { "type": "integer", "description": "App (from list_apps)." },
                        "window_id": { "type": "integer" },
                        "max_depth": { "type": "integer", "minimum": 1, "maximum": 100 },
                        "max_nodes": { "type": "integer", "minimum": 1, "maximum": 5000, "description": format!("Default {}.", config.tree_max_nodes) },
                        "include_offscreen": { "type": "boolean" },
                        "diff": { "type": "boolean", "description": "Only what changed since the last tree." }
                    }));
                    if cfg!(feature = "observe") {
                        p.insert("detail".into(), json!({ "type": "string", "enum": ["compact", "full"], "description": "full lists every element with its frame." }));
                    }
                    p
                },
                &[],
            ),
            output_schema: None,
            annotations: READ,
        },
        ToolDef {
            name: "find_elements",
            title: "Find UI elements",
            description: if cfg!(feature = "query") {
                "Search the UI tree by visible text and/or role, or with a selector such as \
                 `window[title~=\"Save\"] button:enabled` or `textfield:below(\"Name\")`. Returns lines with indices \
                 usable as `element`."
                    .into()
            } else {
                "Search the UI tree by visible text and/or role (role \"button\", text \"Save\"). Returns lines with \
                 indices usable as `element`."
                    .into()
            },
            input_schema: object(
                {
                    let mut p = props(json!({
                        "text": { "type": "string", "maxLength": exec::MAX_QUERY_CHARS, "description": "Case-insensitive substring of title, description, value or identifier." },
                        "role": { "type": "string", "maxLength": 64, "description": "button, textfield, checkbox, menuitem, link, …" },
                        "pid": { "type": "integer" },
                        "window_id": { "type": "integer" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Default 20." }
                    }));
                    if cfg!(feature = "query") {
                        p.insert("selector".into(), json!({ "type": "string", "maxLength": MAX_SELECTOR_CHARS }));
                    }
                    p
                },
                &[],
            ),
            output_schema: None,
            annotations: READ,
        },
        ToolDef {
            name: "press_element",
            title: "Press element",
            description: "Activate an element (or `target`) through accessibility without moving the mouse. action \
                          defaults to press; others: show_menu, increment, decrement, confirm, cancel."
                .into(),
            input_schema: object(
                props(json!({ "element": element_schema(), "target": target_schema(false), "action": { "type": "string", "maxLength": 64 }, "observe": observe_schema(false) })),
                &[],
            ),
            output_schema: None,
            annotations: ACT,
        },
        ToolDef {
            name: "set_value",
            title: "Set element value",
            description: "Replace the value of a text field, slider or similar element through accessibility.".into(),
            input_schema: object(
                props(json!({ "element": element_schema(), "target": target_schema(false), "value": { "type": "string", "maxLength": exec::MAX_VALUE_CHARS }, "observe": observe_schema(false) })),
                &["value"],
            ),
            output_schema: None,
            annotations: Annotations { idempotent: true, ..ACT },
        },
        ToolDef {
            name: "focus_element",
            title: "Focus element",
            description: "Give an element keyboard focus (type_text / press_key then go to it).".into(),
            input_schema: object(
                props(json!({ "element": element_schema(), "target": target_schema(false), "observe": observe_schema(false) })),
                &[],
            ),
            output_schema: None,
            annotations: SAFE_ACT,
        },
        ToolDef {
            name: "list_apps",
            title: "List apps",
            description: "List running applications: pid, name, bundle id, which one is active.".into(),
            input_schema: object(Map::new(), &[]),
            output_schema: Some(json!({ "type": "object", "properties": { "apps": { "type": "array", "items": { "type": "object" } } }, "required": ["apps"] })),
            annotations: READ,
        },
        ToolDef {
            name: "list_windows",
            title: "List windows",
            description: format!("List windows front to back: id, pid, app, title, bounds ({space})."),
            input_schema: object(
                props(json!({
                    "pid": { "type": "integer" },
                    "include_offscreen": { "type": "boolean" }
                })),
                &[],
            ),
            output_schema: Some(json!({ "type": "object", "properties": { "windows": { "type": "array", "items": { "type": "object" } } }, "required": ["windows"] })),
            annotations: READ,
        },
        ToolDef {
            name: "launch_app",
            title: "Launch app",
            description: "Launch an application, or bring it forward if running, by name (\"Safari\"), bundle id \
                          (\"com.apple.Safari\") or .app path. Returns its pid."
                .into(),
            input_schema: object(
                props(json!({ "app": { "type": "string", "minLength": 1, "maxLength": exec::MAX_NAME_CHARS }, "observe": observe_schema(false) })),
                &["app"],
            ),
            output_schema: Some(json!({ "type": "object", "properties": { "pid": { "type": "integer" } }, "required": ["pid"] })),
            annotations: SAFE_ACT,
        },
        ToolDef {
            name: "activate_app",
            title: "Activate app",
            description: "Bring a running application to the front, by pid or name.".into(),
            input_schema: object(
                props(json!({ "pid": { "type": "integer" }, "app": { "type": "string", "maxLength": exec::MAX_NAME_CHARS }, "observe": observe_schema(false) })),
                &[],
            ),
            output_schema: None,
            annotations: SAFE_ACT,
        },
        ToolDef {
            name: "focus_window",
            title: "Focus window",
            description: "Raise a window and make it key (id from list_windows).".into(),
            input_schema: object(props(json!({ "window_id": { "type": "integer" }, "observe": observe_schema(false) })), &["window_id"]),
            output_schema: None,
            annotations: SAFE_ACT,
        },
        ToolDef {
            name: "open_url",
            title: "Open URL",
            description: format!(
                "Open a URL with its default application. Allowed schemes: {}.",
                if config.open_url_schemes.iter().any(|s| s == "*") {
                    "any, and file paths".to_string()
                } else {
                    config.open_url_schemes.join(", ")
                }
            ),
            input_schema: object(
                props(json!({ "url": { "type": "string", "minLength": 1, "maxLength": exec::MAX_URL_CHARS }, "observe": observe_schema(false) })),
                &["url"],
            ),
            output_schema: None,
            annotations: Annotations { idempotent: false, open_world: true, ..SAFE_ACT },
        },
        ToolDef {
            name: "find_text",
            title: "Find text on screen",
            description: format!(
                "OCR the screen (works on web content and images too). With `text`, returns only matching runs. \
                 Each result has its box and centre in {space}, ready to click."
            ),
            input_schema: object(
                props(json!({
                    "text": { "type": "string", "maxLength": exec::MAX_QUERY_CHARS },
                    "window_id": { "type": "integer" },
                    "region": rect_schema(&format!("Only this rectangle, in {space}.")),
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Default 50." }
                })),
                &[],
            ),
            output_schema: Some(json!({ "type": "object", "properties": { "matches": { "type": "array", "items": { "type": "object" } } }, "required": ["matches"] })),
            annotations: READ,
        },
        ToolDef {
            name: "wait",
            title: "Wait",
            description: "Fixed pause of `ms`. Rarely right: actions already wait for the screen to settle, and \
                          wait_for returns the moment a condition holds."
                .into(),
            input_schema: object(
                props(json!({
                    // The older condition form (text, element_text, element_role, gone,
                    // timeout_ms) is still accepted; wait_for is what the model is shown.
                    "ms": { "type": "integer", "minimum": 0, "maximum": config.max_wait_ms },
                    "observe": observe_schema(false)
                })),
                &[],
            ),
            output_schema: None,
            annotations: READ,
        },
        ToolDef {
            name: "wait_for",
            title: "Wait for condition",
            description: format!(
                "Wait for a condition instead of guessing a delay; returns the moment it holds. `element` ({}) \
                 and/or `role` appears or has `state`/`value`; `text` on screen; `app`/`window` title frontmost; \
                 `stable` screen. gone: the opposite (disappears). timeout_ms default {}.",
                if cfg!(feature = "query") { "label, index or selector" } else { "label or index" },
                wait::DEFAULT_TIMEOUT_MS
            ),
            input_schema: object(
                props(json!({
                    "element": { "type": ["integer", "string"] },
                    "role": { "type": "string" },
                    "state": { "type": "string", "enum": ["exists", "enabled", "disabled", "focused"] },
                    "value": { "type": "string" },
                    "text": { "type": "string" },
                    "app": { "type": "string" },
                    "window": { "type": "string" },
                    "stable": { "type": "boolean" },
                    "gone": { "type": "boolean" },
                    "timeout_ms": { "type": "integer", "minimum": 0, "maximum": config.max_wait_ms },
                    "observe": observe_schema(false)
                })),
                &[],
            ),
            output_schema: None,
            annotations: READ,
        },
    ];
    let batch_tools: Vec<&str> = BATCHABLE.to_vec();
    defs.push(ToolDef {
        name: "batch",
        title: "Run several actions",
        description: format!(
            "Run up to {} steps as one script; one observation at the end. A step is a tool name plus its \
             arguments. Each acting step waits for the screen to settle before the next, so never add waits. To \
             script past UI you cannot see yet, give a step a `target` (found when the step runs) instead of x/y, \
             and/or a `wait_for` condition (as the wait_for tool) that must hold before continuing: \
             [{{\"tool\":\"press_key\",\"key\":\"{save}\"}}, \
             {{\"tool\":\"type_text\",\"target\":{{\"role\":\"textfield\"}},\"text\":\"a.pdf\"}}, \
             {{\"tool\":\"click\",\"target\":{{\"text\":\"Save\",\"role\":\"button\"}},\"wait_for\":{{\"text\":\"Saved\"}}}}]. \
             x/y refer to the screenshot you see now. Stops at the first failed step and says which.",
            exec::MAX_BATCH,
            save = crate::platform::SAVE,
        ),
        input_schema: object(
            props(json!({
                "actions": {
                    "type": "array", "minItems": 1, "maxItems": exec::MAX_BATCH,
                    "items": {
                        "type": "object",
                        "properties": { "tool": { "type": "string", "enum": batch_tools } },
                        "required": ["tool"],
                        "additionalProperties": true
                    }
                },
                "observe": { "type": "string", "enum": ["screenshot", "tree", "diff", "none", "ui_tree"], "description": format!("Default {}.", exec::default_batch_observe_name(config)) },
                "settle": settle_schema(),
                "stop_on_error": { "type": "boolean" },
                "pause_ms": { "type": "integer", "minimum": 0, "maximum": 5000 },
                "max_dimension": { "type": "integer", "minimum": 64, "maximum": 4096 },
                "format": { "type": "string", "enum": ["jpeg", "png"] }
            })),
            &["actions"],
        ),
        output_schema: None,
        annotations: ACT,
    });
    defs.push(computer::definition(config));
    defs
}

/// The tools exposed under `config` (profile, allow/deny lists, read-only mode), in a stable order.
pub fn definitions(config: &Config) -> Vec<ToolDef> {
    all_definitions(config)
        .into_iter()
        .filter(|t| match config.profile {
            ToolProfile::Granular => t.name != "computer",
            ToolProfile::Computer => t.name == "computer",
            ToolProfile::Both => true,
            ToolProfile::Minimal => MINIMAL.contains(&t.name),
        })
        .filter(|t| config.allow.as_ref().is_none_or(|a| a.iter().any(|n| n == t.name)))
        .filter(|t| !config.deny.iter().any(|n| n == t.name))
        .filter(|t| !config.read_only || t.annotations.read_only)
        .map(|mut t| {
            if config.profile == ToolProfile::Minimal {
                let hidden =
                    MINIMAL_HIDDEN.iter().find(|(name, _)| *name == t.name).map_or(&[][..], |(_, h)| h);
                if let Some(props) = t.input_schema.get_mut("properties").and_then(Value::as_object_mut) {
                    props.retain(|key, _| !hidden.contains(&key.as_str()));
                }
            }
            t
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtering() {
        let names = |c: &Config| definitions(c).iter().map(|t| t.name).collect::<Vec<_>>();
        let all = names(&Config::default());
        assert!(all.contains(&"batch") && !all.contains(&"computer"));
        let ro = names(&Config { read_only: true, ..Config::default() });
        assert_eq!(
            ro,
            [
                "screenshot",
                "get_ui_tree",
                "find_elements",
                "list_apps",
                "list_windows",
                "find_text",
                "wait",
                "wait_for"
            ]
        );
        assert_eq!(names(&Config { profile: ToolProfile::Computer, ..Config::default() }), ["computer"]);
        let c = Config {
            allow: Some(vec!["click".into(), "drag".into()]),
            deny: vec!["drag".into()],
            ..Config::default()
        };
        assert_eq!(names(&c), ["click"]);
        let mut minimal = names(&Config { profile: ToolProfile::Minimal, ..Config::default() });
        minimal.sort_unstable();
        let mut expected = MINIMAL.to_vec();
        expected.sort_unstable();
        assert_eq!(minimal, expected);
        for name in OBSERVING.iter().chain(BATCHABLE).chain(MINIMAL) {
            assert!(all.contains(name) || *name == "batch", "{name} is not a tool");
        }
        for t in all_definitions(&Config::default()) {
            let has = t.input_schema["properties"].get("observe").is_some();
            assert_eq!(has, OBSERVING.contains(&t.name) || t.name == "batch", "{}", t.name);
            assert!(t.description.len() <= 1024, "{} description is long", t.name);
        }
    }

    #[test]
    fn schemas_are_tight_and_versioned() {
        for t in all_definitions(&Config::default()) {
            assert_eq!(t.input_schema["type"], "object", "{}", t.name);
            assert_eq!(t.input_schema["additionalProperties"], false, "{}", t.name);
            let props = t.input_schema["properties"].as_object().unwrap();
            for r in t.input_schema["required"].as_array().into_iter().flatten() {
                assert!(props.contains_key(r.as_str().unwrap()), "{}: required {r} missing", t.name);
            }
            assert!(t.name.len() <= 64 && t.name.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
        }
        let shot = &all_definitions(&Config::default())[0];
        let old = shot.to_value(Version::V2024_11_05);
        assert!(
            old.get("annotations").is_none()
                && old.get("outputSchema").is_none()
                && old.get("title").is_none()
        );
        let new = shot.to_value(Version::LATEST);
        assert_eq!(new["annotations"]["readOnlyHint"], true);
        assert!(new.get("outputSchema").is_some());
    }
}
