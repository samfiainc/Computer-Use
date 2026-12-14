//! Anthropic: the `computer_toolset_20260801` toolset, the earlier `computer_20251124` /
//! `computer_20250124` tools, the companion bash and text-editor tools, and the Messages API.
//!
//! Shapes follow the documentation recorded in `PROVIDERS.md`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use cu_core::{Action, Error, Modifiers, MouseButton, Point, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::agent::{ModelClient, ModelTurn, TurnInput, TurnStop};
use crate::call::{OutputPayload, ToolCall, ToolOutput};
use crate::exec::{Executor, Produced};
use crate::image::{EncodedImage, ImageEncoder, PngEncoder, RgbImage};
use crate::keys::{parse_combo, parse_modifiers, parse_sequence, KeyOptions};
use crate::ops::{self, InputTuning, Op};
use crate::scale::{CoordMap, ImageSize, ScalePolicy};
use crate::transport::{
    error_message, AgentError, HttpRequest, SseEvent, SseParser, Transport, Usage, WireRequest,
};

/// The `toolset_name` carried by computer toolset calls and echoed on their results.
pub const TOOLSET_NAME: &str = "computer";
/// The tool name of the earlier single-tool versions.
pub const LEGACY_TOOL_NAME: &str = "computer";
/// The exact text the toolset contract prescribes for calls skipped after a failure in a batch.
pub const HALT_TEXT: &str = "Not executed: an earlier computer action in this turn failed.";
/// Default model: the one the current documentation's examples use.
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
/// The API version the current documentation's quick start sends.
pub const DEFAULT_API_VERSION: &str = "2026-10-21";
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// The 17 member tools of `computer_toolset_20260801`.
pub const MEMBERS: [&str; 17] = [
    "screenshot",
    "zoom",
    "left_click",
    "right_click",
    "middle_click",
    "double_click",
    "triple_click",
    "left_click_drag",
    "mouse_move",
    "left_mouse_down",
    "left_mouse_up",
    "cursor_position",
    "scroll",
    "type",
    "key",
    "hold_key",
    "wait",
];

/// A published version of the computer use tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComputerToolVersion {
    /// `computer_toolset_20260801`: GA client toolset, no beta header, member tool calls.
    Toolset20260801,
    /// `computer_20251124`: beta, single `computer` tool with `input.action`, optional zoom.
    Computer20251124,
    /// `computer_20250124`: beta, single `computer` tool with `input.action`, no zoom.
    Computer20250124,
}

fn bare_model(model: &str) -> &str {
    // Bedrock ids carry an `anthropic.` prefix (and sometimes a region prefix before it).
    model.rsplit_once("anthropic.").map_or(model, |(_, rest)| rest)
}

impl ComputerToolVersion {
    /// The `type` string of the tool definition.
    pub fn type_name(self) -> &'static str {
        match self {
            Self::Toolset20260801 => "computer_toolset_20260801",
            Self::Computer20251124 => "computer_20251124",
            Self::Computer20250124 => "computer_20250124",
        }
    }

    /// The `anthropic-beta` value this version requires, if any.
    pub fn beta_header(self) -> Option<&'static str> {
        match self {
            Self::Toolset20260801 => None,
            Self::Computer20251124 => Some("computer-use-2025-11-24"),
            Self::Computer20250124 => Some("computer-use-2025-01-24"),
        }
    }

    /// The version to use with a model on the Claude API, per the documentation's support
    /// tables: the toolset wherever it is accepted, otherwise the beta tool listed for the
    /// model. Unknown (newer) models get the toolset.
    pub fn for_model(model: &str) -> Self {
        let m = bare_model(model);
        let has = |needles: &[&str]| needles.iter().any(|n| m.contains(n));
        if has(&["opus-4-7", "opus-4-6", "sonnet-4-6", "opus-4-5"]) {
            Self::Computer20251124
        } else if has(&["sonnet-4-5", "haiku-4-5", "opus-4-1", "sonnet-4-2", "opus-4-2"]) {
            Self::Computer20250124
        } else {
            Self::Toolset20260801
        }
    }
}

/// The image limits for a model: the high-resolution tier for Claude 4.7 and later, the
/// standard tier for the earlier models that still support computer use.
pub fn scale_policy_for_model(model: &str) -> ScalePolicy {
    let m = bare_model(model);
    let standard = [
        "opus-4-6",
        "sonnet-4-6",
        "opus-4-5",
        "sonnet-4-5",
        "haiku-4-5",
        "opus-4-1",
        "sonnet-4-2",
        "opus-4-2",
    ];
    if standard.iter().any(|n| m.contains(n)) {
        ScalePolicy::anthropic_standard()
    } else {
        ScalePolicy::anthropic_high_res()
    }
}

/// The image count limit per request for a model: 100 on models with a 200k-token context
/// window (Claude Haiku 4.5 and older), 600 otherwise.
pub fn max_images_for_model(model: &str) -> usize {
    let m = bare_model(model);
    let small = ["haiku-4-5", "sonnet-4-5", "opus-4-5", "opus-4-1", "sonnet-4-2", "opus-4-2"];
    if small.iter().any(|n| m.contains(n)) {
        100
    } else {
        600
    }
}

/// Requests carrying more images than this hold every image to [`MANY_IMAGES_MAX_SIDE`].
pub const MANY_IMAGES_THRESHOLD: usize = 20;
/// The per-side pixel limit for every image of a request with more than
/// [`MANY_IMAGES_THRESHOLD`] images. Both resolution tiers' long-edge limits are below it, so
/// screenshots sized by [`scale_policy_for_model`] always pass.
pub const MANY_IMAGES_MAX_SIDE: u32 = 3000;

/// Models on which the documentation says not to prune screenshots client-side, because
/// removing an earlier screenshot invalidates every later thinking block.
pub fn requires_append_only_history(model: &str) -> bool {
    let m = bare_model(model);
    ["fable-5-2", "mythos-5-2", "fable-5-1", "mythos-5-1", "opus-5-5", "sonnet-5-5", "haiku-5-5"]
        .iter()
        .any(|n| m.contains(n))
}

/// `{"type": "ephemeral"}` with an optional TTL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheControl {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

impl CacheControl {
    pub fn ephemeral() -> Self {
        Self { kind: "ephemeral".into(), ttl: None }
    }
}

/// Per-member settings inside a toolset entry's `configs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemberConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
}

/// A `tools` array entry. Unknown entries (your own tools, newer Anthropic tools) round-trip
/// through [`ToolDefinition::Other`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ToolDefinition {
    #[serde(rename = "computer_toolset_20260801")]
    ComputerToolset {
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        configs: BTreeMap<String, MemberConfig>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allowed_callers: Option<Vec<String>>,
    },
    #[serde(rename = "computer_20251124")]
    Computer20251124 {
        name: String,
        display_width_px: u32,
        display_height_px: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_number: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enable_zoom: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "computer_20250124")]
    Computer20250124 {
        name: String,
        display_width_px: u32,
        display_height_px: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_number: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "bash_20250124")]
    Bash {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    #[serde(rename = "text_editor_20250728")]
    TextEditor {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_characters: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
    /// Anything else, verbatim (user-defined tools have no `type` or `type: "custom"`).
    #[serde(untagged)]
    Other(Value),
}

impl ToolDefinition {
    /// The computer tool entry for a version. `display` is the pixel size of the screenshots
    /// you will send; the toolset ignores it (coordinates are always in screenshot pixels) and
    /// the earlier versions require it. `zoom` enables the zoom action/member.
    pub fn computer(version: ComputerToolVersion, display: ImageSize, zoom: bool) -> Self {
        match version {
            ComputerToolVersion::Toolset20260801 => {
                let mut configs = BTreeMap::new();
                if !zoom {
                    configs.insert(
                        "zoom".to_string(),
                        MemberConfig { enabled: Some(false), defer_loading: None },
                    );
                }
                Self::ComputerToolset { configs, cache_control: None, allowed_callers: None }
            }
            ComputerToolVersion::Computer20251124 => Self::Computer20251124 {
                name: LEGACY_TOOL_NAME.into(),
                display_width_px: display.width,
                display_height_px: display.height,
                display_number: None,
                enable_zoom: zoom.then_some(true),
                cache_control: None,
            },
            ComputerToolVersion::Computer20250124 => Self::Computer20250124 {
                name: LEGACY_TOOL_NAME.into(),
                display_width_px: display.width,
                display_height_px: display.height,
                display_number: None,
                cache_control: None,
            },
        }
    }

    /// `{"type": "bash_20250124", "name": "bash"}`.
    pub fn bash() -> Self {
        Self::Bash { name: "bash".into(), cache_control: None }
    }

    /// `{"type": "text_editor_20250728", "name": "str_replace_based_edit_tool"}`.
    pub fn text_editor(max_characters: Option<u32>) -> Self {
        Self::TextEditor { name: "str_replace_based_edit_tool".into(), max_characters, cache_control: None }
    }

    /// A user-defined tool.
    pub fn custom(name: &str, description: &str, input_schema: Value) -> Self {
        Self::Other(json!({"name": name, "description": description, "input_schema": input_schema}))
    }
}

/// Input of the bash tool: run `command`, or restart the session.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BashInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart: Option<bool>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Input of the text editor tool (`str_replace_based_edit_tool`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum TextEditorInput {
    View {
        path: String,
        /// 1-indexed `[start, end]`; `-1` as the end means "to the end of the file".
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view_range: Option<[i64; 2]>,
    },
    StrReplace {
        path: String,
        old_str: String,
        #[serde(default)]
        new_str: String,
    },
    Create {
        path: String,
        file_text: String,
    },
    Insert {
        path: String,
        /// Line after which to insert (0 = beginning of file).
        insert_line: i64,
        insert_text: String,
    },
}

/// A `tool_use` content block. Fields this crate does not know are preserved in `extra`, so a
/// block serializes back exactly as it arrived.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolUse {
    pub id: String,
    pub name: String,
    /// `"computer"` on computer toolset member calls; absent on every other tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolset_name: Option<String>,
    #[serde(default)]
    pub input: Value,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ToolUse {
    /// Whether this is a computer use call of any tool version. Dispatches on the pair
    /// (`toolset_name`, `name`) as the docs require: a custom tool may share a member's name.
    pub fn is_computer(&self) -> bool {
        match self.toolset_name.as_deref() {
            Some(toolset) => toolset == TOOLSET_NAME,
            None => self.name == LEGACY_TOOL_NAME,
        }
    }

    /// The action name: the member name (toolset) or `input.action` (earlier versions).
    pub fn computer_action_name(&self) -> Option<&str> {
        match self.toolset_name.as_deref() {
            Some(TOOLSET_NAME) => Some(&self.name),
            None if self.name == LEGACY_TOOL_NAME => self.input.get("action").and_then(Value::as_str),
            _ => None,
        }
    }

    /// Parse the computer action. `None` when this is not a computer call.
    pub fn computer_action(&self) -> Option<Result<ComputerAction>> {
        if !self.is_computer() {
            return None;
        }
        Some(match self.computer_action_name() {
            Some(name) => ComputerAction::parse(name, &self.input),
            None => Err(Error::InvalidArgument("computer tool call has no `action`".into())),
        })
    }
}

/// Scroll direction, as the content moves into view (`down` reveals what is further down).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Which click a click member performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClickKind {
    LeftClick,
    RightClick,
    MiddleClick,
    DoubleClick,
    TripleClick,
}

/// A computer action, identical across tool versions apart from where its name travels.
/// Coordinates are in screenshot pixels.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ComputerAction {
    Screenshot,
    Zoom {
        /// `[x0, y0, x1, y1]`: top-left and bottom-right corners.
        region: [f64; 4],
    },
    LeftClickDrag {
        start_coordinate: [f64; 2],
        coordinate: [f64; 2],
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    MouseMove {
        coordinate: [f64; 2],
    },
    LeftMouseDown {
        #[serde(skip_serializing_if = "Option::is_none")]
        coordinate: Option<[f64; 2]>,
    },
    LeftMouseUp {
        #[serde(skip_serializing_if = "Option::is_none")]
        coordinate: Option<[f64; 2]>,
    },
    CursorPosition,
    Scroll {
        #[serde(skip_serializing_if = "Option::is_none")]
        coordinate: Option<[f64; 2]>,
        scroll_direction: ScrollDirection,
        /// Wheel clicks.
        scroll_amount: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Type {
        text: String,
    },
    Key {
        text: String,
        /// 1..=100, default 1.
        repeat: u32,
    },
    HoldKey {
        text: String,
        /// Seconds.
        duration: f64,
    },
    Wait {
        /// Seconds.
        duration: f64,
    },
    /// Any of the five click members; serializes with its own name as `action`.
    #[serde(untagged)]
    Click {
        action: ClickKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        coordinate: Option<[f64; 2]>,
        /// Modifier keys held during the click (`shift`, `ctrl+shift`, ...).
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        // Models occasionally quote numbers.
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
}

fn numbers<const N: usize>(input: &Value, key: &str) -> Result<Option<[f64; N]>> {
    let Some(value) = input.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
    let bad = || Error::InvalidArgument(format!("`{key}` must be an array of {N} numbers, got {value}"));
    let items = value.as_array().filter(|a| a.len() == N).ok_or_else(bad)?;
    let mut out = [0.0; N];
    for (slot, item) in out.iter_mut().zip(items) {
        *slot = number(item).ok_or_else(bad)?;
    }
    Ok(Some(out))
}

fn required<T>(value: Option<T>, action: &str, key: &str) -> Result<T> {
    value.ok_or_else(|| Error::InvalidArgument(format!("`{action}` requires `{key}`")))
}

fn string(input: &Value, key: &str) -> Option<String> {
    input.get(key).and_then(Value::as_str).map(str::to_string)
}

impl ComputerAction {
    /// Parse an action from its name and input object. Unknown fields are ignored; unknown
    /// action names are an [`Error::Unsupported`] the model is told about.
    pub fn parse(name: &str, input: &Value) -> Result<Self> {
        let click = |action| -> Result<Self> {
            Ok(Self::Click {
                action,
                coordinate: numbers(input, "coordinate")?,
                text: string(input, "text").filter(|t| !t.is_empty()),
            })
        };
        Ok(match name {
            "screenshot" => Self::Screenshot,
            "zoom" => Self::Zoom { region: required(numbers(input, "region")?, name, "region")? },
            "left_click" => click(ClickKind::LeftClick)?,
            "right_click" => click(ClickKind::RightClick)?,
            "middle_click" => click(ClickKind::MiddleClick)?,
            "double_click" => click(ClickKind::DoubleClick)?,
            "triple_click" => click(ClickKind::TripleClick)?,
            "left_click_drag" => Self::LeftClickDrag {
                start_coordinate: required(numbers(input, "start_coordinate")?, name, "start_coordinate")?,
                coordinate: required(numbers(input, "coordinate")?, name, "coordinate")?,
                text: string(input, "text").filter(|t| !t.is_empty()),
            },
            "mouse_move" => {
                Self::MouseMove { coordinate: required(numbers(input, "coordinate")?, name, "coordinate")? }
            }
            "left_mouse_down" => Self::LeftMouseDown { coordinate: numbers(input, "coordinate")? },
            "left_mouse_up" => Self::LeftMouseUp { coordinate: numbers(input, "coordinate")? },
            "cursor_position" => Self::CursorPosition,
            "scroll" => {
                let direction = required(string(input, "scroll_direction"), name, "scroll_direction")?;
                Self::Scroll {
                    coordinate: numbers(input, "coordinate")?,
                    scroll_direction: match direction.to_ascii_lowercase().as_str() {
                        "up" => ScrollDirection::Up,
                        "down" => ScrollDirection::Down,
                        "left" => ScrollDirection::Left,
                        "right" => ScrollDirection::Right,
                        other => {
                            return Err(Error::InvalidArgument(format!("unknown scroll_direction {other:?}")))
                        }
                    },
                    scroll_amount: required(
                        input.get("scroll_amount").and_then(number),
                        name,
                        "scroll_amount",
                    )?
                    .max(0.0),
                    text: string(input, "text").filter(|t| !t.is_empty()),
                }
            }
            "type" => Self::Type { text: required(string(input, "text"), name, "text")? },
            "key" => Self::Key {
                text: required(string(input, "text"), name, "text")?,
                repeat: input.get("repeat").and_then(number).map_or(1, |n| n.clamp(1.0, 100.0) as u32),
            },
            "hold_key" => Self::HoldKey {
                text: required(string(input, "text"), name, "text")?,
                duration: required(input.get("duration").and_then(number), name, "duration")?,
            },
            "wait" => Self::Wait { duration: input.get("duration").and_then(number).unwrap_or(1.0) },
            other => return Err(Error::Unsupported(format!("unknown computer action `{other}`"))),
        })
    }

    /// The action name on the wire.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Screenshot => "screenshot",
            Self::Zoom { .. } => "zoom",
            Self::Click { action, .. } => match action {
                ClickKind::LeftClick => "left_click",
                ClickKind::RightClick => "right_click",
                ClickKind::MiddleClick => "middle_click",
                ClickKind::DoubleClick => "double_click",
                ClickKind::TripleClick => "triple_click",
            },
            Self::LeftClickDrag { .. } => "left_click_drag",
            Self::MouseMove { .. } => "mouse_move",
            Self::LeftMouseDown { .. } => "left_mouse_down",
            Self::LeftMouseUp { .. } => "left_mouse_up",
            Self::CursorPosition => "cursor_position",
            Self::Scroll { .. } => "scroll",
            Self::Type { .. } => "type",
            Self::Key { .. } => "key",
            Self::HoldKey { .. } => "hold_key",
            Self::Wait { .. } => "wait",
        }
    }

    /// Lower the action to executor ops. `map` must describe the screenshot the model saw.
    pub fn translate(&self, map: &CoordMap, tuning: &InputTuning, keys: KeyOptions) -> Result<Vec<Op>> {
        let point = |c: &[f64; 2]| -> Result<Point> {
            if !map.in_range(c[0], c[1]) {
                return Err(Error::InvalidArgument(format!(
                    "coordinate ({}, {}) is outside the {}x{} screenshot",
                    c[0], c[1], map.space.width, map.space.height
                )));
            }
            Ok(map.to_point(c[0], c[1]))
        };
        let maybe_point = |c: &Option<[f64; 2]>| c.as_ref().map(point).transpose();
        let modifiers = |text: &Option<String>| -> Result<Modifiers> {
            text.as_deref().map_or(Ok(Modifiers::NONE), |t| parse_modifiers(t, keys))
        };
        Ok(match self {
            Self::Screenshot => vec![Op::Screenshot],
            Self::Zoom { region } => {
                let rect = map.rect_to_points(region[0], region[1], region[2], region[3]);
                if rect.is_empty() {
                    return Err(Error::InvalidArgument(format!("zoom region {region:?} is empty")));
                }
                vec![Op::Zoom(rect)]
            }
            Self::Click { action, coordinate, text } => {
                let (button, count) = match action {
                    ClickKind::LeftClick => (MouseButton::Left, 1),
                    ClickKind::RightClick => (MouseButton::Right, 1),
                    ClickKind::MiddleClick => (MouseButton::Middle, 1),
                    ClickKind::DoubleClick => (MouseButton::Left, 2),
                    ClickKind::TripleClick => (MouseButton::Left, 3),
                };
                vec![ops::click(maybe_point(coordinate)?, button, count, modifiers(text)?)]
            }
            Self::LeftClickDrag { start_coordinate, coordinate, text } => ops::drag(
                &[point(start_coordinate)?, point(coordinate)?],
                MouseButton::Left,
                modifiers(text)?,
                tuning,
            ),
            Self::MouseMove { coordinate } => vec![Op::Act(Action::MouseMove { to: point(coordinate)? })],
            Self::LeftMouseDown { coordinate } => {
                vec![Op::Act(Action::MouseDown { at: maybe_point(coordinate)?, button: MouseButton::Left })]
            }
            Self::LeftMouseUp { coordinate } => {
                vec![Op::Act(Action::MouseUp { at: maybe_point(coordinate)?, button: MouseButton::Left })]
            }
            Self::CursorPosition => vec![Op::CursorPosition],
            Self::Scroll { coordinate, scroll_direction, scroll_amount, text } => {
                let d = scroll_amount * tuning.scroll_points_per_click;
                let (dx, dy) = match scroll_direction {
                    ScrollDirection::Up => (0.0, -d),
                    ScrollDirection::Down => (0.0, d),
                    ScrollDirection::Left => (-d, 0.0),
                    ScrollDirection::Right => (d, 0.0),
                };
                ops::scroll(maybe_point(coordinate)?, dx, dy, modifiers(text)?)
            }
            Self::Type { text } => vec![Op::Act(Action::type_text(text.clone()))],
            Self::Key { text, repeat } => ops::press(&parse_sequence(text, keys)?, *repeat),
            Self::HoldKey { text, duration } => {
                vec![ops::hold(&parse_combo(text, keys)?, ops::seconds(*duration))]
            }
            Self::Wait { duration } => vec![Op::Sleep(ops::seconds(*duration))],
        })
    }
}

/// `source` of an image block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageSource {
    #[serde(rename = "type")]
    pub kind: String,
    pub media_type: String,
    pub data: String,
}

/// A block inside a tool result (only `text` and `image` are allowed there).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResultBlock {
    Text { text: String },
    Image { source: ImageSource },
}

impl ResultBlock {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    pub fn image(image: &EncodedImage) -> Self {
        Self::Image {
            source: ImageSource {
                kind: "base64".into(),
                media_type: image.media_type.into(),
                data: image.base64.clone(),
            },
        }
    }
}

/// `content` of a tool result: a plain string or a list of blocks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResultContent {
    Text(String),
    Blocks(Vec<ResultBlock>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
enum ToolResultTag {
    #[default]
    #[serde(rename = "tool_result")]
    ToolResult,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A `tool_result` content block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    #[serde(rename = "type")]
    tag: ToolResultTag,
    pub tool_use_id: String,
    /// Echoes `"computer"` for toolset member calls; must be absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolset_name: Option<String>,
    pub content: ResultContent,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
    /// Whether this answers a computer call (legacy results carry no marker on the wire).
    #[serde(skip)]
    computer: bool,
}

impl ToolResult {
    fn new(call: &ToolUse, content: ResultContent, is_error: bool) -> Self {
        Self {
            tag: ToolResultTag::ToolResult,
            tool_use_id: call.id.clone(),
            toolset_name: call.toolset_name.clone(),
            content,
            is_error,
            cache_control: None,
            computer: call.is_computer(),
        }
    }

    /// A text result for `call`, echoing its `toolset_name`.
    pub fn text(call: &ToolUse, text: &str, is_error: bool) -> Self {
        let content = if is_error {
            ResultContent::Text(text.into())
        } else {
            ResultContent::Blocks(vec![ResultBlock::text(text)])
        };
        Self::new(call, content, is_error)
    }

    /// A result made of blocks.
    pub fn blocks(call: &ToolUse, blocks: Vec<ResultBlock>) -> Self {
        Self::new(call, ResultContent::Blocks(blocks), false)
    }

    /// Whether this result answers a computer use call.
    pub fn is_computer(&self) -> bool {
        self.computer
    }

    /// Append an image block (turning string content into a text block first).
    pub fn push_image(&mut self, image: &EncodedImage) {
        self.push_blocks(vec![ResultBlock::image(image)]);
    }

    /// Append blocks (turning string content into a text block first).
    pub fn push_blocks(&mut self, extra: Vec<ResultBlock>) {
        let mut blocks = match std::mem::replace(&mut self.content, ResultContent::Blocks(Vec::new())) {
            ResultContent::Text(t) => vec![ResultBlock::text(t)],
            ResultContent::Blocks(b) => b,
        };
        blocks.extend(extra);
        self.content = ResultContent::Blocks(blocks);
    }

    /// True when the content includes an image.
    pub fn has_image(&self) -> bool {
        matches!(&self.content, ResultContent::Blocks(b) if b.iter().any(|b| matches!(b, ResultBlock::Image { .. })))
    }
}

impl Executor {
    /// Execute one Anthropic computer call (`tool_use` of any tool version) and build its
    /// `tool_result`. `screenshot` and `zoom` answer with an image, `cursor_position` with
    /// `X=…, Y=…` in screenshot pixels, everything else with `OK`. Failures — including a
    /// call that is not a computer call at all — become `is_error` results.
    pub fn execute_anthropic(&mut self, call: &ToolUse) -> ToolOutput {
        self.call_name = call.computer_action_name().unwrap_or(&call.name).to_string();
        let (tuning, keys) = (self.config.tuning, self.config.keys);
        let run = |exec: &mut Executor| -> Result<Vec<Produced>> {
            let action = call.computer_action().unwrap_or_else(|| {
                Err(Error::Unsupported(format!("`{}` is not a computer use tool call", call.name)))
            })?;
            let map = exec.coord_map()?;
            let ops = action.translate(&map, &tuning, keys)?;
            exec.run(&ops)
        };
        match run(self) {
            Ok(produced) => {
                let mut blocks = Vec::with_capacity(produced.len().max(1));
                let mut observation = None;
                for item in produced {
                    match item {
                        Produced::Screenshot(obs) => {
                            blocks.extend(screenshot_blocks(&obs, &self.config));
                            observation = Some(obs);
                        }
                        Produced::Zoom(image) => blocks.push(ResultBlock::image(&image)),
                        Produced::Cursor { x, y } => blocks.push(ResultBlock::text(format!("X={x}, Y={y}"))),
                    }
                }
                if blocks.is_empty() {
                    blocks.push(ResultBlock::text("OK"));
                }
                ToolOutput {
                    payload: OutputPayload::Anthropic(ToolResult::blocks(call, blocks)),
                    error: None,
                    observation,
                    note: None,
                }
            }
            Err(e) => {
                let text = format!("Error: {e}");
                ToolOutput {
                    payload: OutputPayload::Anthropic(ToolResult::text(call, &text, true)),
                    error: Some(text),
                    observation: None,
                    note: None,
                }
            }
        }
    }
}

/// The blocks that answer with a screenshot: the image, or under
/// [`ExecutorConfig::skip_unchanged`](crate::ExecutorConfig::skip_unchanged) a note that nothing
/// changed, or under [`send_changed_region`](crate::ExecutorConfig::send_changed_region) a
/// note plus just the changed region. When the settle before it judged the preceding input
/// ([`crate::Effect`]), a one-line text block saying so comes first.
pub fn screenshot_blocks(
    observation: &crate::Observation,
    config: &crate::ExecutorConfig,
) -> Vec<ResultBlock> {
    let mut blocks = Vec::with_capacity(3);
    if let Some(effect) = observation.effect {
        blocks.push(ResultBlock::text(effect.text()));
    }
    blocks.extend(screenshot_image_blocks(observation, config));
    blocks
}

fn screenshot_image_blocks(
    observation: &crate::Observation,
    config: &crate::ExecutorConfig,
) -> Vec<ResultBlock> {
    match &observation.change {
        crate::ScreenChange::Unchanged if config.skip_unchanged => {
            vec![ResultBlock::text(crate::exec::UNCHANGED_TEXT)]
        }
        crate::ScreenChange::Changed { region, image: Some(crop) } if config.send_changed_region => {
            vec![ResultBlock::text(crate::exec::region_text(region)), ResultBlock::image(crop)]
        }
        _ => vec![ResultBlock::image(&observation.image)],
    }
}

/// How the client bounds the screenshots it resends on every request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryPolicy {
    /// Never edit earlier messages. Required on the models for which
    /// [`requires_append_only_history`] is true.
    AppendOnly,
    /// Every `every_turns` tool turns, replace all but the newest `keep_last` screenshots with
    /// a short text placeholder. Batching keeps the cached prefix stable between prunes.
    Prune { keep_last: usize, every_turns: u32 },
    /// Like `Prune`, but swap old screenshots for their thumbnails when the executor provided
    /// them ([`crate::ExecutorConfig::thumbnail_long_edge`]), so the model keeps a visual trace.
    Downsize { keep_last: usize, every_turns: u32 },
}

impl HistoryPolicy {
    /// The documentation's defaults: append-only where pruning would invalidate thinking
    /// blocks, otherwise keep the last three screenshots and prune every 25 turns.
    pub fn for_model(model: &str) -> Self {
        if requires_append_only_history(model) {
            Self::AppendOnly
        } else {
            Self::Prune { keep_last: 3, every_turns: 25 }
        }
    }
}

fn count_images(value: &Value) -> usize {
    match value {
        Value::Object(map) => {
            usize::from(map.get("type").and_then(Value::as_str) == Some("image"))
                + map.get("content").map_or(0, count_images)
        }
        Value::Array(items) => items.iter().map(count_images).sum(),
        _ => 0,
    }
}

/// The pixel size of a base64 PNG, read from its IHDR chunk (the first 24 bytes).
pub(crate) fn png_size(base64: &str) -> Option<ImageSize> {
    let head: Vec<u8> = base64.bytes().take(32).collect();
    if head.len() < 32 {
        return None;
    }
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        })
    };
    let mut bytes = Vec::with_capacity(24);
    for quad in head.chunks(4) {
        let n = quad.iter().try_fold(0u32, |acc, c| Some(acc << 6 | value(*c)?))?;
        bytes.extend_from_slice(&n.to_be_bytes()[1..]);
    }
    (bytes.get(..8)? == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] && bytes.get(12..16)? == b"IHDR")
        .then(|| {
            ImageSize::new(
                u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
                u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
            )
        })
}

/// Rough input-token estimate of a message or block: text at ~3.5 characters a token, images
/// by `policy`'s patch formula (PNG sizes are read from the data; others count as a full-size
/// image).
pub fn estimate_tokens(value: &Value, policy: &ScalePolicy) -> u64 {
    match value {
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("image") {
                let data =
                    map.get("source").and_then(|s| s.get("data")).and_then(Value::as_str).unwrap_or("");
                return match png_size(data) {
                    Some(size) => policy.patches(size.width, size.height),
                    None => u64::from(policy.max_patches),
                };
            }
            map.iter()
                .filter(|(k, _)| {
                    k.as_str() != "signature" && k.as_str() != "id" && k.as_str() != "tool_use_id"
                })
                .map(|(_, v)| estimate_tokens(v, policy))
                .sum()
        }
        Value::Array(items) => items.iter().map(|v| estimate_tokens(v, policy)).sum(),
        Value::String(s) => (s.len() as u64 * 2).div_ceil(7),
        _ => 1,
    }
}

/// Text left in place of a pruned screenshot.
pub const PRUNED_TEXT: &str = "[screenshot removed to save context]";

/// Offer every image block in `messages` except the newest `keep_last` to `replace`, which
/// receives the `tool_use_id` of the enclosing tool result (if any) and returns the block to
/// put there, or `None` to leave the image as it is. Returns how many images were replaced.
pub fn compact_images(
    messages: &mut [Value],
    keep_last: usize,
    replace: &mut dyn FnMut(Option<&str>) -> Option<Value>,
) -> usize {
    fn visit(blocks: &mut [Value], owner: Option<&str>, f: &mut dyn FnMut(&mut Value, Option<&str>)) {
        for block in blocks.iter_mut().rev() {
            match block.get("type").and_then(Value::as_str) {
                Some("image") => f(block, owner),
                Some("tool_result") => {
                    let id = block.get("tool_use_id").and_then(Value::as_str).map(str::to_string);
                    if let Some(inner) = block.get_mut("content").and_then(Value::as_array_mut) {
                        visit(inner, id.as_deref(), f);
                    }
                }
                _ => {}
            }
        }
    }
    let (mut seen, mut replaced) = (0usize, 0usize);
    // Newest first, so the first `keep_last` images encountered are the ones to keep.
    for message in messages.iter_mut().rev() {
        if let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) {
            visit(blocks, None, &mut |block, owner| {
                seen += 1;
                if seen > keep_last {
                    if let Some(replacement) = replace(owner) {
                        *block = replacement;
                        replaced += 1;
                    }
                }
            });
        }
    }
    replaced
}

/// Everything that shapes a Messages API request apart from the conversation itself.
///
/// `Debug` prints `api_key` as `[redacted]`.
#[derive(Clone, PartialEq)]
pub struct AnthropicConfig {
    pub api_key: String,
    pub base_url: String,
    /// `anthropic-version` header.
    pub api_version: String,
    pub model: String,
    pub max_tokens: u32,
    pub system: Option<String>,
    pub tool_version: ComputerToolVersion,
    /// Screenshot size, required by the earlier tool versions' `display_*_px` fields.
    pub display: ImageSize,
    /// Offer the zoom member / action.
    pub zoom: bool,
    /// Tools besides computer use (bash, text editor, your own).
    pub extra_tools: Vec<ToolDefinition>,
    /// Additional `anthropic-beta` values (the tool version's own header is added for you).
    pub betas: Vec<String>,
    /// `output_config.effort` (`low` … `max`). `None` uses the model's default.
    pub effort: Option<String>,
    /// `thinking.display` (`summarized` to get readable reasoning). `None` omits `thinking`.
    pub thinking_display: Option<String>,
    /// Request a server-sent-event stream (avoids HTTP timeouts on long turns).
    pub stream: bool,
    /// Place prompt-cache breakpoints (system/tools, and the last tool result of the three
    /// most recent tool turns).
    pub cache: bool,
    /// At most one tool call per turn (`tool_choice.disable_parallel_tool_use`).
    pub disable_parallel_tool_use: bool,
    /// Extra top-level body fields, merged last (e.g. `fallbacks`, `context_management`).
    pub extra_body: Map<String, Value>,
    /// Declare the computer use tool. Turn off to run on [`crate::fast`] tools (or your own)
    /// alone.
    pub include_computer_tool: bool,
    /// Refuse to send (ending the run with [`crate::StopReason::ContextBudget`]) once the
    /// estimated request exceeds this many input tokens and pruning screenshots is not allowed
    /// or does not free enough. `None` disables the token check.
    pub max_context_tokens: Option<u64>,
    /// The most images one request may carry (the API allows 600, or 100 on models with a
    /// 200k-token context window). Older screenshots are pruned to stay under it when the
    /// history policy allows edits; otherwise the run ends with
    /// [`crate::StopReason::ContextBudget`].
    pub max_images: usize,
    /// `speed` (`"fast"`): fast mode, up to 2.5x the output tokens per second at premium
    /// pricing on the models that have it (2x the standard rates on Claude Opus 5.5 and
    /// Claude Fable 5.2 at the time of writing; see `docs/latency.md`). It does not shorten the
    /// time to the first token, has its own rate limit, and requests at different speeds do
    /// not share a prompt cache. `None` omits the field.
    pub speed: Option<String>,
    /// Keep the conversation in a server-side message thread (beta
    /// `message-threads-2026-08-12`), so every turn after the first uploads only its new
    /// messages instead of the whole history with all its screenshots. Best-effort by design:
    /// the client keeps the full conversation and replays it when the API cannot continue a
    /// thread, and falls back to plain requests when threads are unsupported. Needs an
    /// append-only history ([`HistoryPolicy::AppendOnly`]; a pruning policy restarts the
    /// thread at each prune). Not eligible for zero data retention. Off by default.
    pub threads: bool,
}

impl std::fmt::Debug for AnthropicConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Destructured so a new field cannot be added without deciding how it is shown.
        let Self {
            api_key: _,
            base_url,
            api_version,
            model,
            max_tokens,
            system,
            tool_version,
            display,
            zoom,
            extra_tools,
            betas,
            effort,
            thinking_display,
            stream,
            cache,
            disable_parallel_tool_use,
            extra_body,
            include_computer_tool,
            max_context_tokens,
            max_images,
            speed,
            threads,
        } = self;
        f.debug_struct("AnthropicConfig")
            .field("api_key", &crate::transport::REDACTED)
            .field("base_url", base_url)
            .field("api_version", api_version)
            .field("model", model)
            .field("max_tokens", max_tokens)
            .field("system", system)
            .field("tool_version", tool_version)
            .field("display", display)
            .field("zoom", zoom)
            .field("extra_tools", extra_tools)
            .field("betas", betas)
            .field("effort", effort)
            .field("thinking_display", thinking_display)
            .field("stream", stream)
            .field("cache", cache)
            .field("disable_parallel_tool_use", disable_parallel_tool_use)
            .field("extra_body", extra_body)
            .field("include_computer_tool", include_computer_tool)
            .field("max_context_tokens", max_context_tokens)
            .field("max_images", max_images)
            .field("speed", speed)
            .field("threads", threads)
            .finish()
    }
}

impl AnthropicConfig {
    /// Defaults for `model`: the tool version and limits the docs list for it, 4096 output
    /// tokens, caching on.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        let model = model.into();
        let model_for_limits = model.clone();
        Self {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.into(),
            api_version: DEFAULT_API_VERSION.into(),
            tool_version: ComputerToolVersion::for_model(&model),
            model,
            max_tokens: 4096,
            system: None,
            display: ImageSize::new(1280, 800),
            zoom: true,
            extra_tools: Vec::new(),
            betas: Vec::new(),
            effort: None,
            thinking_display: None,
            stream: false,
            cache: true,
            disable_parallel_tool_use: false,
            extra_body: Map::new(),
            include_computer_tool: true,
            max_context_tokens: None,
            max_images: max_images_for_model(&model_for_limits),
            speed: None,
            threads: false,
        }
    }

    /// [`new`](Self::new) tuned for wall-clock time: the reply is streamed (so the loop can
    /// run each tool call the moment the model finishes writing it, and long turns cannot hit
    /// an HTTP timeout), `max_tokens` leaves room for long scripted turns, and the system
    /// prompt is [`crate::prompt::system_prompt`], which asks for whole plans in few turns.
    /// Nothing here costs more per token; `speed`, `effort` and `threads` are left for you
    /// to choose.
    pub fn fast(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            stream: true,
            max_tokens: 16_000,
            system: Some(crate::prompt::system_prompt(&crate::prompt::PromptOptions::default())),
            ..Self::new(api_key, model)
        }
    }

    /// The `tools` array this configuration declares.
    pub fn tools(&self) -> Vec<ToolDefinition> {
        let mut tools = Vec::with_capacity(self.extra_tools.len() + 1);
        if self.include_computer_tool {
            tools.push(ToolDefinition::computer(self.tool_version, self.display, self.zoom));
        }
        tools.extend(self.extra_tools.iter().cloned());
        tools
    }
}

fn mark_cache(block: &mut Value) {
    if let Some(object) = block.as_object_mut() {
        object.insert("cache_control".into(), json!({"type": "ephemeral"}));
    }
}

fn count_cache_markers(value: &Value) -> usize {
    match value {
        Value::Object(map) => {
            usize::from(map.contains_key("cache_control"))
                + map.values().map(count_cache_markers).sum::<usize>()
        }
        Value::Array(items) => items.iter().map(count_cache_markers).sum(),
        _ => 0,
    }
}

/// The beta that message threads need on every request of a thread.
pub const THREADS_BETA: &str = "message-threads-2026-08-12";

/// How a request relates to a server-side message thread.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ThreadMode {
    /// No thread: the whole conversation, cache breakpoints on message blocks.
    Plain,
    /// The whole conversation, stored by the API under the response id.
    Create,
    /// Only the messages since the response `previous`.
    Continue { previous: String },
}

/// Everything in the request body except `messages`.
fn request_head(config: &AnthropicConfig, mode: &ThreadMode) -> Map<String, Value> {
    let mut tools: Vec<Value> =
        config.tools().iter().map(|t| serde_json::to_value(t).unwrap_or(Value::Null)).collect();
    let mut body = Map::new();
    body.insert("model".into(), json!(config.model));
    body.insert("max_tokens".into(), json!(config.max_tokens));
    let continuing = matches!(mode, ThreadMode::Continue { .. });
    match (&config.system, config.cache) {
        // A thread keeps `system` and `tools` from its create request; sending either again is
        // an error.
        _ if continuing => {}
        (Some(system), true) => {
            // Tools render before the system prompt, so one breakpoint here covers both.
            body.insert(
                "system".into(),
                json!([{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}]),
            );
        }
        (Some(system), false) => {
            body.insert("system".into(), json!(system));
        }
        (None, true) => {
            if let Some(last) = tools.last_mut() {
                mark_cache(last);
            }
        }
        (None, false) => {}
    }
    if !continuing {
        body.insert("tools".into(), Value::Array(tools));
    }
    if config.disable_parallel_tool_use {
        body.insert("tool_choice".into(), json!({"type": "auto", "disable_parallel_tool_use": true}));
    }
    if let Some(display) = &config.thinking_display {
        body.insert("thinking".into(), json!({"type": "adaptive", "display": display}));
    }
    if let Some(effort) = &config.effort {
        body.insert("output_config".into(), json!({"effort": effort}));
    }
    if config.stream {
        body.insert("stream".into(), json!(true));
    }
    if let Some(speed) = &config.speed {
        body.insert("speed".into(), json!(speed));
    }
    match mode {
        ThreadMode::Plain => {}
        ThreadMode::Create => {
            body.insert("thread".into(), json!({"type": "create"}));
        }
        ThreadMode::Continue { previous } => {
            body.insert("thread".into(), json!({"type": "continue", "previous_message_id": previous}));
        }
    }
    if *mode != ThreadMode::Plain && config.cache {
        // In a thread the cache breakpoint is the automatic one: it sits on the last block of
        // each request and may not move by hand.
        body.insert("cache_control".into(), json!({"type": "ephemeral"}));
    }
    for (key, value) in &config.extra_body {
        body.insert(key.clone(), value.clone());
    }
    body
}

/// How many message blocks may carry a cache breakpoint: the API allows four per request,
/// less the ones already on the system prompt, the tools and the messages; never more than
/// the three most recent tool turns.
fn message_marker_budget(config: &AnthropicConfig, head: &Map<String, Value>, in_messages: usize) -> usize {
    if !config.cache {
        return 0;
    }
    let existing = head.get("tools").map_or(0, count_cache_markers) + in_messages;
    let fixed = usize::from(config.system.is_some());
    4usize.saturating_sub(existing + fixed).min(3)
}

fn request_headers(config: &AnthropicConfig) -> Vec<(String, String)> {
    let mut headers = vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("x-api-key".to_string(), config.api_key.clone()),
        ("anthropic-version".to_string(), config.api_version.clone()),
    ];
    let mut betas: Vec<&str> = config.tool_version.beta_header().into_iter().collect();
    if config.threads {
        betas.push(THREADS_BETA);
    }
    for beta in &config.betas {
        if !betas.contains(&beta.as_str()) {
            betas.push(beta);
        }
    }
    if !betas.is_empty() {
        headers.push(("anthropic-beta".to_string(), betas.join(",")));
    }
    headers
}

fn messages_url(config: &AnthropicConfig) -> String {
    format!("{}/v1/messages", config.base_url.trim_end_matches('/'))
}

/// Build a `POST /v1/messages` request for `messages` (the full conversation, oldest first).
/// Pure: no I/O, and `messages` is not modified — cache breakpoints are added to a copy.
///
/// Breakpoints go on the system prompt (covering the tools, which render before it) and on
/// the last `tool_result` of each of the three most recent tool turns, so every turn reads the
/// whole earlier conversation from the cache and pays full price only for its new tail.
///
/// [`AnthropicClient`] produces the same body without walking the history: it keeps each
/// message serialized and splices the breakpoints into the text. This function is the
/// reference it is tested against, and the way to build a request by hand.
pub fn build_request(config: &AnthropicConfig, messages: &[Value]) -> HttpRequest {
    let mut body = request_head(config, &ThreadMode::Plain);
    let mut messages = messages.to_vec();
    if config.cache {
        // The last tool_result of each of the most recent tool turns, within the API's limit of
        // four breakpoints per request (counting any the caller placed on tools or messages).
        let existing = messages.iter().map(count_cache_markers).sum();
        let budget = message_marker_budget(config, &body, existing);
        let mut marked = 0;
        for message in messages.iter_mut().rev() {
            if marked >= budget {
                break;
            }
            let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else { continue };
            let last_result = blocks
                .iter_mut()
                .rev()
                .find(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"));
            if let Some(block) = last_result {
                mark_cache(block);
                marked += 1;
            }
        }
    }
    body.insert("messages".into(), Value::Array(messages));
    for (key, value) in &config.extra_body {
        body.insert(key.clone(), value.clone());
    }
    HttpRequest {
        method: "POST",
        url: messages_url(config),
        headers: request_headers(config),
        body: Value::Object(body),
    }
}

/// The `usage` object of a Messages response.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MessagesUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl From<&MessagesUsage> for Usage {
    fn from(u: &MessagesUsage) -> Self {
        Usage {
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
            cached_input_tokens: u.cache_read_input_tokens.unwrap_or(0),
            cache_write_tokens: u.cache_creation_input_tokens.unwrap_or(0),
        }
    }
}

/// A Messages API response. `content` blocks are kept as raw JSON so they can be appended to
/// the conversation byte-for-byte (thinking blocks must be replayed unchanged).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MessagesResponse {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub content: Vec<Value>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub usage: MessagesUsage,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl MessagesResponse {
    /// All `text` blocks joined.
    pub fn text(&self) -> String {
        let parts: Vec<&str> = self
            .content
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect();
        parts.join("")
    }

    /// Every `tool_use` block, in order.
    pub fn tool_uses(&self) -> std::result::Result<Vec<ToolUse>, AgentError> {
        self.content
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
            .map(|b| serde_json::from_value(b.clone()).map_err(AgentError::parse("tool_use block")))
            .collect()
    }

    /// The refusal category, when the request was declined by a safety classifier.
    pub fn refusal_category(&self) -> Option<String> {
        self.extra.get("stop_details")?.get("category")?.as_str().map(str::to_string)
    }
}

/// Parse a non-streaming Messages response body.
pub fn parse_response(body: &str) -> std::result::Result<MessagesResponse, AgentError> {
    let value: Value = serde_json::from_str(body).map_err(AgentError::parse("Messages response"))?;
    if value.get("type").and_then(Value::as_str) == Some("error") {
        return Err(AgentError::Api {
            status: 200,
            message: error_message(&value).unwrap_or_else(|| body.to_string()),
        });
    }
    serde_json::from_value(value).map_err(AgentError::parse("Messages response"))
}

/// Rebuilds a [`MessagesResponse`] from streaming events. Feed every event in order, then call
/// [`finish`](Self::finish).
#[derive(Debug, Default)]
pub struct StreamAccumulator {
    message: Option<Map<String, Value>>,
    blocks: Vec<Value>,
    partial_json: HashMap<usize, String>,
    stopped: bool,
    /// Indices of the blocks whose `content_block_stop` has arrived.
    complete: HashSet<usize>,
}

impl StreamAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply one event. Unknown event and delta types are ignored, as the API asks.
    pub fn push(&mut self, event: &SseEvent) -> std::result::Result<(), AgentError> {
        self.push_event(event).map(|_| ())
    }

    /// A content block, by its index in the message, as far as it has streamed.
    pub fn block(&self, index: usize) -> Option<&Value> {
        self.blocks.get(index).filter(|b| !b.is_null())
    }

    /// Whether `message_stop` has arrived.
    pub fn is_finished(&self) -> bool {
        self.stopped
    }

    /// What a broken stream leaves behind: a message made of the blocks that had completed
    /// (each is whole, signed where it needs to be, and so can be replayed), with
    /// `stop_reason` set to `tool_use` when one of them is a tool call. The agent loop uses it
    /// when a stream fails after some of its calls have already been run.
    pub fn into_partial(self) -> MessagesResponse {
        let mut message = self.message.unwrap_or_default();
        let blocks: Vec<Value> = self
            .blocks
            .into_iter()
            .enumerate()
            .filter(|(i, b)| self.complete.contains(i) && !b.is_null())
            .map(|(_, b)| b)
            .collect();
        let has_call = blocks.iter().any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"));
        message.insert("content".into(), Value::Array(blocks));
        message.insert("stop_reason".into(), if has_call { json!("tool_use") } else { Value::Null });
        serde_json::from_value(Value::Object(message)).unwrap_or_default()
    }

    /// Apply one event, like [`push`](Self::push), and return the index of the content block
    /// it completed, if it completed one: from then on [`block`](Self::block) holds that block
    /// in full, so a `tool_use` can be run while the rest of the message is still streaming.
    pub fn push_event(&mut self, event: &SseEvent) -> std::result::Result<Option<usize>, AgentError> {
        if event.data.is_empty() {
            return Ok(None);
        }
        let data: Value = serde_json::from_str(&event.data).map_err(AgentError::parse("stream event"))?;
        let kind = data.get("type").and_then(Value::as_str).unwrap_or(&event.event);
        let index = data.get("index").and_then(Value::as_u64).map(|i| i as usize);
        match kind {
            "message_start" => {
                self.message = data.get("message").and_then(Value::as_object).cloned();
            }
            "content_block_start" => {
                let Some(i) = index else { return Ok(None) };
                crate::transport::check_stream_index(i)?;
                if self.blocks.len() <= i {
                    self.blocks.resize(i + 1, Value::Null);
                }
                self.blocks[i] = data.get("content_block").cloned().unwrap_or(Value::Null);
            }
            "content_block_delta" => {
                let (Some(i), Some(delta)) = (index, data.get("delta")) else { return Ok(None) };
                let Some(block) = self.blocks.get_mut(i).and_then(Value::as_object_mut) else {
                    return Ok(None);
                };
                let append = |block: &mut Map<String, Value>, key: &str, piece: Option<&str>| {
                    if let Some(piece) = piece {
                        let current = block.get(key).and_then(Value::as_str).unwrap_or("");
                        block.insert(key.into(), json!(format!("{current}{piece}")));
                    }
                };
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => append(block, "text", delta.get("text").and_then(Value::as_str)),
                    Some("thinking_delta") => {
                        append(block, "thinking", delta.get("thinking").and_then(Value::as_str))
                    }
                    Some("signature_delta") => {
                        if let Some(signature) = delta.get("signature") {
                            block.insert("signature".into(), signature.clone());
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(piece) = delta.get("partial_json").and_then(Value::as_str) {
                            self.partial_json.entry(i).or_default().push_str(piece);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let Some(i) = index else { return Ok(None) };
                if let Some(json_text) = self.partial_json.remove(&i).filter(|t| !t.trim().is_empty()) {
                    let input: Value =
                        serde_json::from_str(&json_text).map_err(AgentError::parse("streamed tool input"))?;
                    if let Some(block) = self.blocks.get_mut(i).and_then(Value::as_object_mut) {
                        block.insert("input".into(), input);
                    }
                }
                self.complete.insert(i);
                return Ok(Some(i));
            }
            "message_delta" => {
                let message = self.message.get_or_insert_with(Map::new);
                if let Some(delta) = data.get("delta").and_then(Value::as_object) {
                    for (key, value) in delta {
                        message.insert(key.clone(), value.clone());
                    }
                }
                if let Some(usage) = data.get("usage").and_then(Value::as_object) {
                    let target = message.entry("usage").or_insert_with(|| json!({}));
                    if let Some(target) = target.as_object_mut() {
                        for (key, value) in usage {
                            target.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
            "message_stop" => self.stopped = true,
            "error" => {
                return Err(AgentError::Api {
                    status: 200,
                    message: error_message(&data).unwrap_or_else(|| event.data.clone()),
                });
            }
            _ => {}
        }
        Ok(None)
    }

    /// The assembled response. Fails if the stream ended before `message_stop`.
    pub fn finish(self) -> std::result::Result<MessagesResponse, AgentError> {
        if !self.stopped {
            return Err(AgentError::Protocol("stream ended before message_stop".into()));
        }
        let mut message = self.message.unwrap_or_default();
        message.insert(
            "content".into(),
            Value::Array(self.blocks.into_iter().filter(|b| !b.is_null()).collect()),
        );
        serde_json::from_value(Value::Object(message)).map_err(AgentError::parse("streamed message"))
    }
}

/// Parse a complete streaming response body.
pub fn parse_stream(body: &str) -> std::result::Result<MessagesResponse, AgentError> {
    let mut acc = StreamAccumulator::new();
    for event in SseParser::parse_all(body) {
        acc.push(&event)?;
    }
    acc.finish()
}

/// One message of the conversation as JSON text, ready to be copied into a request body.
#[derive(Debug, Clone, Default)]
struct WireText {
    text: String,
    /// The byte just after the `{` that opens the message's last `tool_result` block: where
    /// a cache breakpoint is spliced in.
    mark_at: Option<usize>,
    /// The message is not the plain `{role, content: [...]}` this client builds, or already
    /// carries a cache breakpoint: requests then take the reference path.
    irregular: bool,
}

const MARKER: &str = "\"cache_control\":{\"type\":\"ephemeral\"},";

impl WireText {
    fn of(message: &Value) -> Self {
        use std::fmt::Write;
        let parts = message
            .as_object()
            .filter(|m| m.len() == 2)
            .and_then(|m| Some((m.get("role")?.as_str()?, m.get("content")?.as_array()?)));
        let Some((role, blocks)) = parts.filter(|_| count_cache_markers(message) == 0) else {
            return Self { text: message.to_string(), mark_at: None, irregular: true };
        };
        let mut text = String::new();
        let mut mark_at = None;
        text.push_str("{\"content\":[");
        for (i, block) in blocks.iter().enumerate() {
            if i > 0 {
                text.push(',');
            }
            if block.is_object() && block.get("type").and_then(Value::as_str) == Some("tool_result") {
                mark_at = Some(text.len() + 1);
            }
            // `Value`'s `Display` is compact JSON, written straight into the buffer.
            let _ = write!(text, "{block}");
        }
        let _ = write!(text, "],\"role\":{}}}", Value::String(role.to_string()));
        Self { text, mark_at, irregular: false }
    }

    fn write(&self, out: &mut String, marked: bool) {
        match self.mark_at.filter(|_| marked) {
            Some(at) => {
                out.push_str(&self.text[..at]);
                out.push_str(MARKER);
                out.push_str(&self.text[at..]);
            }
            None => out.push_str(&self.text),
        }
    }
}

/// The conversation as text, and the request body buffer it is assembled into. A turn costs
/// serializing its own new messages plus copying the few messages whose cache breakpoints
/// moved; everything older is already in the buffer.
#[derive(Debug, Default)]
struct Wire {
    /// `texts[i]` is `messages[i]`; may trail `messages` by the not-yet-serialized tail.
    texts: Vec<WireText>,
    body: String,
    /// The head (everything before the messages) the buffer starts with.
    head: String,
    /// How many leading messages in `body` are final, and the buffer length after them.
    stable: (usize, usize),
}

impl Wire {
    fn invalidate(&mut self) {
        self.texts.clear();
        // An empty head never matches, so the next assembly starts the buffer afresh.
        self.head.clear();
    }

    fn truncate(&mut self, len: usize) {
        self.texts.truncate(len);
        if self.stable.0 > len {
            self.head.clear();
        }
    }

    fn sync(&mut self, messages: &[Value]) {
        self.texts.truncate(messages.len());
        for message in &messages[self.texts.len()..] {
            self.texts.push(WireText::of(message));
        }
    }

    /// Assemble `head` + `messages[from..]` into the buffer, with breakpoints on `marked`.
    fn assemble(&mut self, head: &Map<String, Value>, from: usize, marked: &[usize]) {
        let mut head_text = Value::Object(head.clone()).to_string();
        head_text.pop();
        head_text.push_str(if head.is_empty() { "\"messages\":[" } else { ",\"messages\":[" });
        let first_marked = marked.iter().copied().min().unwrap_or(self.texts.len());
        if from != 0 || head_text != self.head || self.stable.0 > first_marked {
            self.body.clear();
            self.body.push_str(&head_text);
            self.stable = (from, self.body.len());
            self.head = if from == 0 { head_text } else { String::new() };
        }
        self.body.truncate(self.stable.1);
        for index in self.stable.0..self.texts.len() {
            if index == first_marked.max(from) && from == 0 {
                self.stable = (index, self.body.len());
            }
            if index > from {
                self.body.push(',');
            }
            self.texts[index].write(&mut self.body, marked.contains(&index));
        }
        if from == 0 && first_marked >= self.texts.len() {
            self.stable = (self.texts.len(), self.body.len());
        }
        self.body.push_str("]}");
    }
}

/// Where the conversation stands in its server-side thread.
#[derive(Debug, Default)]
struct ThreadState {
    /// The response id to continue from.
    previous: Option<String>,
    /// How many of `messages` the thread already holds.
    sent: usize,
    /// The last successful request was a replay of the whole conversation.
    replayed: bool,
    /// The API cannot keep this conversation in a thread; send plain requests from now on.
    unsupported: bool,
}

/// A [`ModelClient`] for the Messages API. Owns the conversation history.
pub struct AnthropicClient<T: Transport> {
    pub config: AnthropicConfig,
    pub history_policy: HistoryPolicy,
    transport: T,
    messages: Vec<Value>,
    thumbnails: HashMap<String, Arc<RgbImage>>,
    downsized: HashSet<String>,
    tool_turns_since_compaction: u32,
    encoder: Arc<dyn ImageEncoder>,
    retry_hint: Option<std::time::Duration>,
    wire: Wire,
    thread: ThreadState,
}

/// How many `pause_turn` continuations one [`ModelClient::send`] follows before giving up.
pub const MAX_PAUSE_CONTINUATIONS: u32 = 8;

/// Called with each tool call the moment the model has finished writing it.
type OnCall<'a> = &'a mut dyn FnMut(&ToolCall);

impl<T: Transport> AnthropicClient<T> {
    pub fn new(config: AnthropicConfig, transport: T) -> Self {
        let history_policy = HistoryPolicy::for_model(&config.model);
        Self {
            config,
            history_policy,
            transport,
            messages: Vec::new(),
            thumbnails: HashMap::new(),
            downsized: HashSet::new(),
            tool_turns_since_compaction: 0,
            encoder: Arc::new(PngEncoder::default()),
            retry_hint: None,
            wire: Wire::default(),
            thread: ThreadState::default(),
        }
    }

    /// Earlier messages were edited: the serialized copies and any server-side thread no
    /// longer match the conversation.
    fn history_edited(&mut self) {
        self.wire.invalidate();
        self.thread.previous = None;
    }

    /// Estimated input tokens of the next request: text at ~3.5 characters a token, images by
    /// their visual-token formula, plus the computer toolset's documented overhead.
    pub fn estimated_input_tokens(&self) -> u64 {
        let policy = scale_policy_for_model(&self.config.model);
        let overhead = if self.config.include_computer_tool { 4_600 } else { 0 };
        let system = self.config.system.as_ref().map_or(0, |s| s.len() as u64 * 2 / 7);
        overhead + system + self.messages.iter().map(|m| estimate_tokens(m, &policy)).sum::<u64>()
    }

    /// Image blocks in the conversation.
    pub fn image_count(&self) -> usize {
        self.messages.iter().map(count_images).sum()
    }

    /// Enforce [`AnthropicConfig::max_images`] and [`AnthropicConfig::max_context_tokens`],
    /// pruning old screenshots (never whole messages, so every `tool_use` keeps its
    /// `tool_result`) when the history policy allows it.
    fn enforce_budget(&mut self) -> std::result::Result<(), AgentError> {
        let over_images = |c: &Self| c.image_count() > c.config.max_images;
        let over_tokens =
            |c: &Self| c.config.max_context_tokens.is_some_and(|max| c.estimated_input_tokens() > max);
        if !over_images(self) && !over_tokens(self) {
            return Ok(());
        }
        if self.history_policy != HistoryPolicy::AppendOnly {
            let keep = match self.history_policy {
                HistoryPolicy::Prune { keep_last, .. } | HistoryPolicy::Downsize { keep_last, .. } => {
                    keep_last.max(1)
                }
                HistoryPolicy::AppendOnly => 1,
            };
            // Prune down to `keep`, then keep halving what is left until it fits.
            let mut keep = keep.min(self.config.max_images.max(1));
            loop {
                compact_images(&mut self.messages, keep, &mut |_| {
                    Some(json!({"type": "text", "text": PRUNED_TEXT}))
                });
                self.history_edited();
                self.tool_turns_since_compaction = 0;
                if (!over_images(self) && !over_tokens(self)) || keep <= 1 {
                    break;
                }
                keep /= 2;
            }
        }
        if over_images(self) {
            return Err(AgentError::ContextBudget(format!(
                "{} images exceed the limit of {} per request",
                self.image_count(),
                self.config.max_images
            )));
        }
        if over_tokens(self) {
            return Err(AgentError::ContextBudget(format!(
                "about {} input tokens exceed the budget of {}",
                self.estimated_input_tokens(),
                self.config.max_context_tokens.unwrap_or(0)
            )));
        }
        Ok(())
    }

    /// The conversation so far, as it will be sent.
    pub fn messages(&self) -> &[Value] {
        &self.messages
    }

    fn compact(&mut self) {
        let (keep_last, every, downsize) = match self.history_policy {
            HistoryPolicy::AppendOnly => return,
            HistoryPolicy::Prune { keep_last, every_turns } => (keep_last, every_turns, false),
            HistoryPolicy::Downsize { keep_last, every_turns } => (keep_last, every_turns, true),
        };
        if self.tool_turns_since_compaction < every.max(1) {
            return;
        }
        self.tool_turns_since_compaction = 0;
        let (thumbnails, downsized, encoder) =
            (&mut self.thumbnails, &mut self.downsized, self.encoder.as_ref());
        let replaced = compact_images(&mut self.messages, keep_last, &mut |owner| {
            let placeholder = || Some(json!({"type": "text", "text": PRUNED_TEXT}));
            let Some(id) = owner.filter(|_| downsize) else { return placeholder() };
            if downsized.contains(id) {
                // Already a thumbnail from an earlier pass; leave it (and the cached prefix) alone.
                return None;
            }
            match thumbnails.remove(id).and_then(|t| EncodedImage::encode(&t, encoder).ok()) {
                Some(small) => {
                    downsized.insert(id.to_string());
                    serde_json::to_value(ResultBlock::image(&small)).ok()
                }
                None => placeholder(),
            }
        });
        if replaced > 0 {
            self.history_edited();
        }
    }

    fn push_input(&mut self, input: TurnInput) -> std::result::Result<(), AgentError> {
        match input {
            TurnInput::User { text, screenshot } => {
                // Instruction text goes before the image: the docs note this improves accuracy.
                let mut content = vec![json!({"type": "text", "text": text})];
                if let Some(obs) = screenshot {
                    content.push(serde_json::to_value(ResultBlock::image(&obs.image)).unwrap_or(Value::Null));
                }
                self.messages.push(json!({"role": "user", "content": content}));
            }
            TurnInput::ToolOutputs(outputs) => {
                let mut content = Vec::with_capacity(outputs.len());
                for output in outputs {
                    let OutputPayload::Anthropic(result) = &output.payload else {
                        return Err(AgentError::Protocol(
                            "a non-Anthropic tool output was passed to the Anthropic client".into(),
                        ));
                    };
                    // Thumbnails are only ever used by the Downsize policy; do not hoard them.
                    if matches!(self.history_policy, HistoryPolicy::Downsize { .. }) {
                        if let Some(thumb) = output.observation.as_ref().and_then(|o| o.thumbnail.clone()) {
                            self.thumbnails.insert(result.tool_use_id.clone(), thumb);
                        }
                    }
                    content.push(output.to_json());
                }
                self.messages.push(json!({"role": "user", "content": content}));
                self.tool_turns_since_compaction += 1;
                self.compact();
            }
        }
        Ok(())
    }

    fn send_input(
        &mut self,
        input: TurnInput,
        on_call: Option<OnCall<'_>>,
    ) -> std::result::Result<ModelTurn, AgentError> {
        // Remember the history so a failed attempt leaves no trace and can be retried.
        let (len, turns) = (self.messages.len(), self.tool_turns_since_compaction);
        let result =
            self.push_input(input).and_then(|()| self.enforce_budget()).and_then(|()| self.exchange(on_call));
        if result.is_err() {
            self.messages.truncate(len);
            self.wire.truncate(len);
            self.tool_turns_since_compaction = turns;
        }
        result
    }
}

impl<T: Transport> ModelClient for AnthropicClient<T> {
    fn prepare(&mut self, screen: ImageSize) {
        self.config.display = screen;
    }

    fn send(&mut self, input: TurnInput) -> std::result::Result<ModelTurn, AgentError> {
        self.send_input(input, None)
    }

    /// With [`AnthropicConfig::stream`] on, `on_call` receives each `tool_use` block as its
    /// `content_block_stop` arrives, while the rest of the message is still being written. A
    /// stream that breaks after calls were delivered is not an error: the turn is returned
    /// with the blocks that completed (see [`StreamAccumulator::into_partial`]), since the
    /// calls already ran and the request must not be repeated.
    fn send_streaming(
        &mut self,
        input: TurnInput,
        on_call: &mut dyn FnMut(&ToolCall),
    ) -> std::result::Result<ModelTurn, AgentError> {
        self.send_input(input, Some(on_call))
    }

    fn retry_after(&self) -> Option<std::time::Duration> {
        self.retry_hint
    }

    fn prewarm(&mut self) {
        self.transport.prewarm(&messages_url(&self.config));
    }
}

/// What one HTTP exchange produced.
enum Exchanged {
    Message {
        message: MessagesResponse,
        salvaged: bool,
    },
    /// The API could not use the thread; carries `error.details.error_code`.
    ThreadError(String),
}

/// `error.details.error_code` of an error body, when it is one of the message-thread codes.
fn thread_error_code(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let code = value.get("error")?.get("details")?.get("error_code")?.as_str()?;
    code.starts_with("thread_").then(|| code.to_string())
}

impl<T: Transport> AnthropicClient<T> {
    /// The thread mode of the next request.
    fn thread_mode(&self) -> ThreadMode {
        if !self.config.threads || self.thread.unsupported {
            return ThreadMode::Plain;
        }
        match &self.thread.previous {
            Some(previous) if self.thread.sent <= self.messages.len() => {
                ThreadMode::Continue { previous: previous.clone() }
            }
            _ => ThreadMode::Create,
        }
    }

    /// The request body for `mode` in `self.wire.body`; false when the conversation needs the
    /// reference path ([`build_request`]).
    fn assemble(&mut self, mode: &ThreadMode) -> bool {
        if self.config.extra_body.contains_key("messages") {
            return false;
        }
        self.wire.sync(&self.messages);
        if self.wire.texts.iter().any(|t| t.irregular) {
            return false;
        }
        let head = request_head(&self.config, mode);
        let mut marked = Vec::new();
        if *mode == ThreadMode::Plain {
            let budget = message_marker_budget(&self.config, &head, 0);
            marked.extend(
                (0..self.wire.texts.len())
                    .rev()
                    .filter(|i| self.wire.texts[*i].mark_at.is_some())
                    .take(budget),
            );
        }
        let from = match mode {
            ThreadMode::Continue { .. } => self.thread.sent,
            _ => 0,
        };
        self.wire.assemble(&head, from, &marked);
        true
    }

    /// One request and its reply, streamed when configured.
    fn exchange_once(
        &mut self,
        mode: &ThreadMode,
        on_call: &mut Option<OnCall<'_>>,
    ) -> std::result::Result<Exchanged, AgentError> {
        let url = messages_url(&self.config);
        let headers = request_headers(&self.config);
        let reference;
        let body: String = if self.assemble(mode) {
            std::mem::take(&mut self.wire.body)
        } else if *mode != ThreadMode::Plain {
            // A conversation that needs the reference builder cannot be sent as a thread.
            return Ok(Exchanged::ThreadError("thread_unsupported_request".into()));
        } else {
            reference = build_request(&self.config, &self.messages);
            reference.body.to_string()
        };
        let request = WireRequest { method: "POST", url: &url, headers: &headers, body: &body };
        self.retry_hint = None;
        let mut parser = SseParser::new();
        let mut accumulator = StreamAccumulator::new();
        let mut delivered = 0usize;
        let sent = if self.config.stream {
            let mut sink = |chunk: &str| -> std::result::Result<(), AgentError> {
                for event in parser.push(chunk) {
                    let Some(index) = accumulator.push_event(&event)? else { continue };
                    let (Some(on_call), Some(block)) = (on_call.as_mut(), accumulator.block(index)) else {
                        continue;
                    };
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        let call: ToolUse = serde_json::from_value(block.clone())
                            .map_err(AgentError::parse("tool_use block"))?;
                        delivered += 1;
                        on_call(&ToolCall::Anthropic(call));
                    }
                }
                Ok(())
            };
            self.transport.send_wire(&request, Some(&mut sink))
        } else {
            self.transport.send_wire(&request, None)
        };
        // Hand the buffer back for the next turn.
        if self.wire.body.is_empty() {
            self.wire.body = body;
        }
        let (response, response_headers) = match sent {
            Ok(pair) => pair,
            // The calls that streamed in have run; keep what completed instead of failing a
            // turn that cannot be repeated.
            Err(_) if delivered > 0 => {
                return Ok(Exchanged::Message { message: accumulator.into_partial(), salvaged: true });
            }
            Err(e) => return Err(e),
        };
        if !(200..300).contains(&response.status) {
            if let Some(code) = thread_error_code(&response.body).filter(|_| *mode != ThreadMode::Plain) {
                return Ok(Exchanged::ThreadError(code));
            }
            self.retry_hint = crate::transport::retry_after(&response_headers, &response.body);
            crate::transport::check_status(&response)?;
        }
        let message = if self.config.stream {
            // A transport without incremental delivery returns the stream in the body.
            let mut finish = |accumulator: &mut StreamAccumulator| -> std::result::Result<(), AgentError> {
                let mut events = parser.push(&response.body);
                events.extend(parser.finish());
                events.iter().try_for_each(|event| accumulator.push(event))
            };
            match finish(&mut accumulator).and_then(|()| {
                if accumulator.is_finished() {
                    Ok(())
                } else {
                    Err(AgentError::Protocol("stream ended before message_stop".into()))
                }
            }) {
                Ok(()) => accumulator.finish()?,
                Err(_) if delivered > 0 => {
                    return Ok(Exchanged::Message { message: accumulator.into_partial(), salvaged: true });
                }
                Err(e) => return Err(e),
            }
        } else {
            parse_response(&response.body)?
        };
        Ok(Exchanged::Message { message, salvaged: false })
    }

    /// One reply from the model, creating, continuing or replaying the message thread as
    /// needed.
    fn round_trip(
        &mut self,
        on_call: &mut Option<OnCall<'_>>,
    ) -> std::result::Result<(MessagesResponse, bool), AgentError> {
        // Continue, then at most one replay, then at most one plain request.
        for _ in 0..3 {
            let mode = self.thread_mode();
            match self.exchange_once(&mode, on_call)? {
                Exchanged::Message { message, salvaged } => {
                    let fell_back =
                        message.usage.extra.get("iterations").and_then(Value::as_array).is_some_and(|i| {
                            i.iter().any(|e| e.get("type") == Some(&json!("fallback_message")))
                        });
                    let keep = mode != ThreadMode::Plain
                        && !salvaged
                        && !fell_back
                        && !message.id.is_empty()
                        && message.stop_reason.as_deref() != Some("refusal");
                    self.thread.replayed = mode == ThreadMode::Create && self.thread.sent > 0;
                    self.thread.previous = keep.then(|| message.id.clone());
                    return Ok((message, salvaged));
                }
                Exchanged::ThreadError(code) => {
                    let continuing = matches!(mode, ThreadMode::Continue { .. });
                    // A thread that cannot be found right after it was created by a replay
                    // is a conversation the API cannot store.
                    if code == "thread_unsupported_request"
                        || !continuing
                        || (code == "thread_not_found" && self.thread.replayed)
                    {
                        self.thread.unsupported = true;
                    }
                    self.thread.previous = None;
                }
            }
        }
        Err(AgentError::Protocol("the message thread could not be created or replayed".into()))
    }

    /// Send the conversation, following `pause_turn` continuations, and append the reply.
    fn exchange(&mut self, mut on_call: Option<OnCall<'_>>) -> std::result::Result<ModelTurn, AgentError> {
        let mut usage = Usage::default();
        let mut text = String::new();
        for _ in 0..=MAX_PAUSE_CONTINUATIONS {
            let (message, salvaged) = self.round_trip(&mut on_call)?;
            let calls: Vec<ToolCall> = message.tool_uses()?.into_iter().map(ToolCall::Anthropic).collect();
            usage.add(&Usage::from(&message.usage));
            text.push_str(&message.text());
            let mut raw = serde_json::to_value(&message).unwrap_or(Value::Null);
            if let (true, Some(raw)) = (salvaged, raw.as_object_mut()) {
                raw.insert("salvaged_from_broken_stream".into(), json!(true));
            }
            // Replay the assistant turn exactly as received.
            self.messages.push(json!({"role": "assistant", "content": message.content}));
            self.thread.sent = self.messages.len();
            let stop = match message.stop_reason.as_deref() {
                // A server-side tool loop paused; send the conversation back as it is to resume.
                Some("pause_turn") if calls.is_empty() => continue,
                Some("tool_use") => TurnStop::ToolUse,
                Some("end_turn") | Some("stop_sequence") | None => TurnStop::EndTurn,
                Some("max_tokens") | Some("model_context_window_exceeded") => TurnStop::MaxTokens,
                Some("refusal") => TurnStop::Refusal(message.refusal_category()),
                Some(other) => TurnStop::Other(other.to_string()),
            };
            return Ok(ModelTurn { text, calls, usage, stop, raw });
        }
        Err(AgentError::Protocol(format!(
            "still paused after {MAX_PAUSE_CONTINUATIONS} pause_turn continuations"
        )))
    }
}
