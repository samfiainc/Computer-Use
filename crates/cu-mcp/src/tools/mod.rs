//! Tool definitions (names, descriptions, JSON Schemas, annotations) and shared result types.

mod computer;
mod exec;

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
            let mut ann =
                json!({ "title": self.title, "readOnlyHint": a.read_only, "openWorldHint": a.open_world });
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

/// An element reference: an index from the last tree listing (`3`, `"3"`, `"[3]"`) or a
/// backend element id string.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum ElementRef {
    Index(u64),
    Id(String),
}

fn element_schema() -> Value {
    json!({
        "type": ["integer", "string"],
        "description": "Element index from get_ui_tree / find_elements (e.g. 12), or an element id string."
    })
}

/// Coordinate parameters shared by pointer tools.
fn point_props(space: &str, what: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("x".into(), json!({ "type": "number", "description": format!("{what} x, in {space}.") }));
    m.insert("y".into(), json!({ "type": "number", "description": format!("{what} y, in {space}.") }));
    m.insert("element".into(), json!({
        "type": ["integer", "string"],
        "description": "Instead of x/y: an element index from get_ui_tree / find_elements (its centre is used)."
    }));
    m.insert(
        "screenshot_id".into(),
        json!({
            "type": "integer", "minimum": 0,
            "description": "Interpret x/y against this earlier screenshot instead of the latest one."
        }),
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
            "width": { "type": "number", "exclusiveMinimum": 0 }, "height": { "type": "number", "exclusiveMinimum": 0 }
        },
        "required": ["x", "y", "width", "height"],
        "additionalProperties": false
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
    "get_ui_tree",
    "find_elements",
    "find_text",
    "list_apps",
    "list_windows",
];

/// Every tool this crate can expose, before filtering.
pub fn all_definitions(config: &Config) -> Vec<ToolDef> {
    let space = match config.coordinates {
        CoordinateSpace::Screenshot => "pixels of the latest screenshot",
        CoordinateSpace::Points => "global screen points",
    };
    let max = config.max_dimension;
    let mut defs = vec![
        ToolDef {
            name: "screenshot",
            title: "Take screenshot",
            description: format!(
                "Capture the screen (or one window / region) as an image. Returns the image plus its \
                 screenshot_id and size. All x/y coordinates you pass to other tools are pixels of the \
                 most recent screenshot, so take one before pointing at things. Default longest edge: {max}px."
            ),
            input_schema: object(
                props(json!({
                    "window_id": { "type": "integer", "description": "Capture only this window (id from list_windows)." },
                    "display_id": { "type": "integer", "description": "Capture this display instead of the main one." },
                    "region": rect_schema(&format!("Capture only this rectangle, given in {space}.")),
                    "max_dimension": { "type": "integer", "minimum": 64, "maximum": 4096, "description": format!("Longest edge in pixels (default {max}).") },
                    "format": { "type": "string", "enum": ["jpeg", "png"], "description": "jpeg is smaller and faster; png is lossless." },
                    "quality": { "type": "integer", "minimum": 1, "maximum": 100, "description": "JPEG quality." }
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
            description: format!(
                "Click at x/y ({space}) or on an element. count 2 = double-click, 3 = triple-click; \
                 button \"right\" opens context menus; modifiers are held during the click (e.g. [\"cmd\"]). \
                 With no position, clicks where the pointer is."
            ),
            input_schema: object(
                {
                    let mut p = point_props(space, "Target");
                    p.insert("button".into(), json!({ "type": "string", "enum": ["left", "right", "middle"], "default": "left" }));
                    p.insert("count".into(), json!({ "type": "integer", "minimum": 1, "maximum": 3, "default": 1 }));
                    p.insert("modifiers".into(), json!({ "type": "array", "items": { "type": "string", "enum": MODIFIERS }, "uniqueItems": true }));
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
            description: format!("Move the pointer to x/y ({space}) or an element, e.g. to reveal hover menus or tooltips."),
            input_schema: object(point_props(space, "Target"), &[]),
            output_schema: None,
            annotations: SAFE_ACT,
        },
        ToolDef {
            name: "drag",
            title: "Drag",
            description: format!("Press at `from`, move to `to`, release. Coordinates are [x, y] in {space}."),
            input_schema: object(
                props(json!({
                    "from": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                    "to": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2 },
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                    "duration_ms": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "Time to spend moving (some apps need >0)." },
                    "screenshot_id": { "type": "integer", "minimum": 0 }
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
                "Scroll at x/y ({space}) or over an element (default: under the pointer). \
                 direction is which way the content moves into view: \"down\" reveals content further down. \
                 amount is in wheel notches (~{} points each).",
                exec::NOTCH_POINTS
            ),
            input_schema: object(
                {
                    let mut p = point_props(space, "Position");
                    p.insert("direction".into(), json!({ "type": "string", "enum": ["up", "down", "left", "right"] }));
                    p.insert("amount".into(), json!({ "type": "number", "exclusiveMinimum": 0, "maximum": 100, "default": 3 }));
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
            description: "Type text into the focused field (Unicode, independent of keyboard layout). \
                          Set submit to press Return afterwards. To fill a specific field without clicking, \
                          prefer set_value."
                .into(),
            input_schema: object(
                props(json!({
                    "text": { "type": "string", "maxLength": 20000 },
                    "submit": { "type": "boolean", "default": false }
                })),
                &["text"],
            ),
            output_schema: None,
            annotations: ACT,
        },
        ToolDef {
            name: "press_key",
            title: "Press key",
            description: "Press a key or chord, e.g. \"return\", \"escape\", \"cmd+c\", \"cmd+shift+t\", \"page_down\", \
                          \"f5\". Modifiers: cmd, shift, alt (option), ctrl, fn."
                .into(),
            input_schema: object(
                props(json!({
                    "key": { "type": "string", "minLength": 1, "description": "Key or chord joined with '+'." },
                    "repeat": { "type": "integer", "minimum": 1, "maximum": 100, "default": 1 }
                })),
                &["key"],
            ),
            output_schema: None,
            annotations: ACT,
        },
        ToolDef {
            name: "get_ui_tree",
            title: "Read UI tree",
            description: format!(
                "Read the accessibility tree of the frontmost app (or a given app/window) as compact text, one \
                 element per line: `[index] role \"label\" value=… @x,y wxh` ({space}). Pass an index as `element` \
                 to click, press_element, set_value or focus_element. Cheaper and more precise than a screenshot \
                 for standard controls."
            ),
            input_schema: object(
                props(json!({
                    "pid": { "type": "integer", "description": "App process id (from list_apps). Default: frontmost app." },
                    "window_id": { "type": "integer", "description": "Only this window (from list_windows)." },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "max_nodes": { "type": "integer", "minimum": 1, "maximum": 5000, "description": format!("Default {}.", config.tree_max_nodes) },
                    "include_offscreen": { "type": "boolean", "default": false }
                })),
                &[],
            ),
            output_schema: None,
            annotations: READ,
        },
        ToolDef {
            name: "find_elements",
            title: "Find UI elements",
            description: "Search the accessibility tree for elements by visible text and/or role (e.g. role \
                          \"button\", text \"Save\"). Returns matching lines with indices usable as `element`."
                .into(),
            input_schema: object(
                props(json!({
                    "text": { "type": "string", "description": "Case-insensitive substring of the title, description, value or identifier." },
                    "role": { "type": "string", "description": "Role such as button, textfield, checkbox, menuitem, link." },
                    "pid": { "type": "integer" },
                    "window_id": { "type": "integer" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "default": 20 }
                })),
                &[],
            ),
            output_schema: None,
            annotations: READ,
        },
        ToolDef {
            name: "press_element",
            title: "Press element",
            description: "Activate an element through accessibility without moving the mouse (buttons, menu items, \
                          checkboxes). action defaults to press; others include show_menu, increment, decrement, confirm, cancel."
                .into(),
            input_schema: object(
                props(json!({ "element": element_schema(), "action": { "type": "string", "default": "press" } })),
                &["element"],
            ),
            output_schema: None,
            annotations: ACT,
        },
        ToolDef {
            name: "set_value",
            title: "Set element value",
            description: "Replace the value of a text field, slider or similar element directly through accessibility.".into(),
            input_schema: object(props(json!({ "element": element_schema(), "value": { "type": "string" } })), &["element", "value"]),
            output_schema: None,
            annotations: Annotations { idempotent: true, ..ACT },
        },
        ToolDef {
            name: "focus_element",
            title: "Focus element",
            description: "Give an element keyboard focus (then type_text / press_key go to it).".into(),
            input_schema: object(props(json!({ "element": element_schema() })), &["element"]),
            output_schema: None,
            annotations: SAFE_ACT,
        },
        ToolDef {
            name: "list_apps",
            title: "List apps",
            description: "List running applications with pid, name, bundle id, and which one is active.".into(),
            input_schema: object(Map::new(), &[]),
            output_schema: Some(json!({ "type": "object", "properties": { "apps": { "type": "array", "items": { "type": "object" } } }, "required": ["apps"] })),
            annotations: READ,
        },
        ToolDef {
            name: "list_windows",
            title: "List windows",
            description: format!("List windows front to back with id, pid, app, title and bounds ({space})."),
            input_schema: object(
                props(json!({
                    "pid": { "type": "integer", "description": "Only this app's windows." },
                    "include_offscreen": { "type": "boolean", "default": false }
                })),
                &[],
            ),
            output_schema: Some(json!({ "type": "object", "properties": { "windows": { "type": "array", "items": { "type": "object" } } }, "required": ["windows"] })),
            annotations: READ,
        },
        ToolDef {
            name: "launch_app",
            title: "Launch app",
            description: "Launch an application (or bring it forward if running) by name (\"Safari\"), bundle id \
                          (\"com.apple.Safari\") or path. Returns its pid."
                .into(),
            input_schema: object(props(json!({ "app": { "type": "string", "minLength": 1 } })), &["app"]),
            output_schema: Some(json!({ "type": "object", "properties": { "pid": { "type": "integer" } }, "required": ["pid"] })),
            annotations: SAFE_ACT,
        },
        ToolDef {
            name: "activate_app",
            title: "Activate app",
            description: "Bring a running application to the front, by pid or name.".into(),
            input_schema: object(props(json!({ "pid": { "type": "integer" }, "app": { "type": "string" } })), &[]),
            output_schema: None,
            annotations: SAFE_ACT,
        },
        ToolDef {
            name: "focus_window",
            title: "Focus window",
            description: "Raise a window and make it key (id from list_windows).".into(),
            input_schema: object(props(json!({ "window_id": { "type": "integer" } })), &["window_id"]),
            output_schema: None,
            annotations: SAFE_ACT,
        },
        ToolDef {
            name: "open_url",
            title: "Open URL",
            description: "Open a URL (https://…, mailto:…, app schemes) or file path with its default application.".into(),
            input_schema: object(props(json!({ "url": { "type": "string", "minLength": 1 } })), &["url"]),
            output_schema: None,
            annotations: Annotations { idempotent: false, open_world: true, ..SAFE_ACT },
        },
        ToolDef {
            name: "find_text",
            title: "Find text on screen",
            description: format!(
                "Read text on screen with OCR (works on anything visible, including web content and images). \
                 With `text`, returns only matching runs. Each result gives its box and centre in {space}, ready to click."
            ),
            input_schema: object(
                props(json!({
                    "text": { "type": "string", "description": "Case-insensitive substring to look for." },
                    "window_id": { "type": "integer" },
                    "region": rect_schema(&format!("Only read this rectangle, given in {space}.")),
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 50 }
                })),
                &[],
            ),
            output_schema: Some(json!({ "type": "object", "properties": { "matches": { "type": "array", "items": { "type": "object" } } }, "required": ["matches"] })),
            annotations: READ,
        },
        ToolDef {
            name: "wait",
            title: "Wait",
            description: "Pause for `ms`, or poll until something appears (or disappears with gone=true): `text` on \
                          screen via OCR, or an element matching element_text / element_role. Fails after timeout_ms."
                .into(),
            input_schema: object(
                props(json!({
                    "ms": { "type": "integer", "minimum": 0, "maximum": config.max_wait_ms },
                    "text": { "type": "string" },
                    "element_text": { "type": "string" },
                    "element_role": { "type": "string" },
                    "gone": { "type": "boolean", "default": false },
                    "timeout_ms": { "type": "integer", "minimum": 0, "maximum": config.max_wait_ms, "default": 10000 }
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
            "Run a sequence of actions in one call and get one observation at the end (a screenshot by default). \
             Each step is {{\"tool\": <name>, ...that tool's arguments}}, e.g. \
             [{{\"tool\":\"click\",\"x\":100,\"y\":200}}, {{\"tool\":\"type_text\",\"text\":\"hi\",\"submit\":true}}]. \
             Coordinates in every step refer to the screenshot you are looking at now. Use this whenever you \
             already know the next few steps: each round trip is slow. Stops at the first failing step unless \
             stop_on_error is false. Up to {} steps.",
            exec::MAX_BATCH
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
                "observe": { "type": "string", "enum": ["screenshot", "ui_tree", "none"], "default": "screenshot" },
                "stop_on_error": { "type": "boolean", "default": true },
                "pause_ms": { "type": "integer", "minimum": 0, "maximum": 5000, "default": 0, "description": "Pause between steps." },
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
        })
        .filter(|t| config.allow.as_ref().map_or(true, |a| a.iter().any(|n| n == t.name)))
        .filter(|t| !config.deny.iter().any(|n| n == t.name))
        .filter(|t| !config.read_only || t.annotations.read_only)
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
            ["screenshot", "get_ui_tree", "find_elements", "list_apps", "list_windows", "find_text", "wait"]
        );
        assert_eq!(names(&Config { profile: ToolProfile::Computer, ..Config::default() }), ["computer"]);
        let c = Config {
            allow: Some(vec!["click".into(), "drag".into()]),
            deny: vec!["drag".into()],
            ..Config::default()
        };
        assert_eq!(names(&c), ["click"]);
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
