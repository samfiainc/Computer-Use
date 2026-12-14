//! Google Gemini: the `computer_use` tool of the Interactions API, whose predefined functions
//! address the screen on a normalized 0–999 grid.
//!
//! Shapes follow the documentation recorded in `PROVIDERS.md`.

use cu_core::{Action, Error, Key, KeyChord, Modifiers, MouseButton, Point, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::agent::{ModelClient, ModelTurn, TurnInput, TurnStop};
use crate::call::{OutputPayload, ToolCall, ToolOutput};
use crate::exec::Executor;
use crate::image::EncodedImage;
use crate::keys::{combo_from_keys, parse_combo, parse_key, KeyOptions};
use crate::ops::{self, InputTuning, Op};
use crate::scale::CoordMap;
use crate::transport::{
    error_message, exchange, AgentError, HttpRequest, SseEvent, SseParser, Transport, Usage,
};

/// Default model: the one the current documentation's examples use.
pub const DEFAULT_MODEL: &str = "gemini-4-hydrogen";
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com";
/// Cells per axis of the normalized coordinate grid (coordinates are `0..=999`).
pub const GRID: u32 = 1000;
/// Models the documentation lists as supporting computer use.
pub const MODELS: [&str; 7] = [
    "gemini-4-carbon",
    "gemini-4-argon",
    "gemini-4-neon",
    "gemini-4-hydrogen",
    "gemini-3.8-flash",
    "gemini-3.5-flash-lite",
    "gemini-3-flash-preview",
];

/// The environment the model is told it operates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    Browser,
    Mobile,
    #[default]
    Desktop,
}

/// The `computer_use` tool entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerUseTool {
    #[serde(rename = "type")]
    pub kind: String,
    pub environment: Environment,
    /// Predefined functions to withhold from the model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_predefined_functions: Vec<String>,
    /// Opt in to screenshot scanning for prompt injection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_prompt_injection_detection: Option<bool>,
    /// Safety policy categories to disable (e.g. `data_modification`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_safety_policies: Vec<String>,
}

impl ComputerUseTool {
    pub fn new(environment: Environment) -> Self {
        Self {
            kind: "computer_use".into(),
            environment,
            excluded_predefined_functions: Vec::new(),
            enable_prompt_injection_detection: None,
            disabled_safety_policies: Vec::new(),
        }
    }
}

/// The predefined function names across the browser, mobile and desktop environments.
pub const PREDEFINED_FUNCTIONS: [&str; 23] = [
    "click",
    "double_click",
    "triple_click",
    "middle_click",
    "right_click",
    "mouse_down",
    "mouse_up",
    "move",
    "type",
    "drag_and_drop",
    "wait",
    "press_key",
    "key_down",
    "key_up",
    "hotkey",
    "take_screenshot",
    "scroll",
    "go_back",
    "go_forward",
    "navigate",
    "open_app",
    "list_apps",
    "long_press",
];

/// Function names of the earlier computer-use models (`gemini-2.5-computer-use-preview-10-2025`
/// and the first Gemini 3 previews), still handled by Google's reference implementation and
/// accepted here as aliases.
pub const LEGACY_FUNCTIONS: [&str; 9] = [
    "open_web_browser",
    "click_at",
    "hover_at",
    "type_text_at",
    "scroll_document",
    "scroll_at",
    "wait_5_seconds",
    "search",
    "key_combination",
];

/// The page `search` opens, as in Google's reference implementation.
pub const SEARCH_URL: &str = "https://www.google.com";

/// A `safety_decision` attached to a function call's arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyDecision {
    pub decision: String,
    #[serde(default)]
    pub explanation: Option<String>,
}

impl SafetyDecision {
    /// Whether a human must confirm before the action runs. Anything other than an explicit
    /// allow is treated as needing confirmation.
    pub fn requires_confirmation(&self) -> bool {
        !matches!(self.decision.to_ascii_lowercase().as_str(), "regular" | "allowed" | "allow")
    }

    /// Whether the action was blocked outright and must not run even if a human agrees.
    pub fn is_blocked(&self) -> bool {
        matches!(self.decision.to_ascii_lowercase().as_str(), "block" | "blocked")
    }
}

/// A `function_call` step. Unknown fields (thought signatures, ...) are preserved in `extra`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub arguments: Map<String, Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl FunctionCall {
    /// Whether this is one of the tool's predefined functions (as opposed to one you defined).
    pub fn is_predefined(&self) -> bool {
        PREDEFINED_FUNCTIONS.contains(&self.name.as_str()) || LEGACY_FUNCTIONS.contains(&self.name.as_str())
    }

    /// The model's stated reason for the action.
    pub fn intent(&self) -> Option<&str> {
        self.arguments.get("intent").and_then(Value::as_str)
    }

    pub fn safety_decision(&self) -> Option<SafetyDecision> {
        serde_json::from_value(self.arguments.get("safety_decision")?.clone()).ok()
    }

    /// Parse the predefined function and its arguments.
    pub fn parse(&self) -> Result<ComputerFunction> {
        ComputerFunction::parse(&self.name, &self.arguments)
    }
}

/// Which click a click function performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickKind {
    Click,
    DoubleClick,
    TripleClick,
    MiddleClick,
    RightClick,
}

/// A predefined computer-use function with its arguments. Coordinates are grid cells 0–999.
#[derive(Debug, Clone, PartialEq)]
pub enum ComputerFunction {
    Click {
        kind: ClickKind,
        x: f64,
        y: f64,
    },
    MouseDown {
        x: f64,
        y: f64,
    },
    MouseUp {
        x: f64,
        y: f64,
    },
    Move {
        x: f64,
        y: f64,
    },
    Type {
        text: String,
        press_enter: bool,
        at: Option<(f64, f64)>,
    },
    DragAndDrop {
        start_x: f64,
        start_y: f64,
        end_x: f64,
        end_y: f64,
    },
    Wait {
        seconds: f64,
    },
    PressKey {
        key: String,
    },
    KeyDown {
        key: String,
    },
    KeyUp {
        key: String,
    },
    Hotkey {
        keys: Vec<String>,
    },
    TakeScreenshot,
    Scroll {
        x: f64,
        y: f64,
        direction: String,
        magnitude: f64,
    },
    GoBack,
    GoForward,
    Navigate {
        url: String,
    },
    OpenApp {
        app_name: String,
    },
    ListApps,
    LongPress {
        x: f64,
        y: f64,
        seconds: f64,
    },
    /// Legacy `type_text_at`: click, optionally clear the field, type, optionally press Enter.
    TypeTextAt {
        x: f64,
        y: f64,
        text: String,
        press_enter: bool,
        clear_before_typing: bool,
    },
    /// Legacy `scroll_document`: page the focused document up or down (or scroll sideways).
    ScrollDocument {
        direction: String,
    },
    /// Legacy `open_web_browser`: nothing to do on a desktop that is already showing.
    OpenWebBrowser,
    /// Legacy `search`: open a search engine ([`SEARCH_URL`]).
    Search,
}

fn arg_num(args: &Map<String, Value>, key: &str) -> Option<f64> {
    let value = args.get(key)?;
    value.as_f64().or_else(|| value.as_str().and_then(|s| s.trim().parse().ok())).filter(|n| n.is_finite())
}

fn need_num(args: &Map<String, Value>, name: &str, key: &str) -> Result<f64> {
    arg_num(args, key).ok_or_else(|| Error::InvalidArgument(format!("`{name}` requires numeric `{key}`")))
}

fn need_str(args: &Map<String, Value>, name: &str, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Error::InvalidArgument(format!("`{name}` requires string `{key}`")))
}

impl ComputerFunction {
    /// Parse by function name. Unknown argument fields (`intent`, `safety_decision`, ...) are
    /// ignored; unknown names are an [`Error::Unsupported`].
    pub fn parse(name: &str, args: &Map<String, Value>) -> Result<Self> {
        let xy = || -> Result<(f64, f64)> { Ok((need_num(args, name, "x")?, need_num(args, name, "y")?)) };
        let click = |kind| xy().map(|(x, y)| Self::Click { kind, x, y });
        Ok(match name {
            "click" => click(ClickKind::Click)?,
            "double_click" => click(ClickKind::DoubleClick)?,
            "triple_click" => click(ClickKind::TripleClick)?,
            "middle_click" => click(ClickKind::MiddleClick)?,
            "right_click" => click(ClickKind::RightClick)?,
            "mouse_down" => xy().map(|(x, y)| Self::MouseDown { x, y })?,
            "mouse_up" => xy().map(|(x, y)| Self::MouseUp { x, y })?,
            "move" => xy().map(|(x, y)| Self::Move { x, y })?,
            "type" => Self::Type {
                text: need_str(args, name, "text")?,
                press_enter: args.get("press_enter").and_then(Value::as_bool).unwrap_or(false),
                at: arg_num(args, "x").zip(arg_num(args, "y")),
            },
            // The reference implementation spells these `x`, `y`, `destination_x`, `destination_y`.
            "drag_and_drop" => Self::DragAndDrop {
                start_x: arg_num(args, "start_x").map_or_else(|| need_num(args, name, "x"), Ok)?,
                start_y: arg_num(args, "start_y").map_or_else(|| need_num(args, name, "y"), Ok)?,
                end_x: arg_num(args, "end_x").map_or_else(|| need_num(args, name, "destination_x"), Ok)?,
                end_y: arg_num(args, "end_y").map_or_else(|| need_num(args, name, "destination_y"), Ok)?,
            },
            "click_at" => click(ClickKind::Click)?,
            "hover_at" => xy().map(|(x, y)| Self::Move { x, y })?,
            "type_text_at" => {
                let (x, y) = xy()?;
                Self::TypeTextAt {
                    x,
                    y,
                    text: need_str(args, name, "text")?,
                    press_enter: args.get("press_enter").and_then(Value::as_bool).unwrap_or(false),
                    clear_before_typing: args
                        .get("clear_before_typing")
                        .and_then(Value::as_bool)
                        .unwrap_or(true),
                }
            }
            "scroll_document" => Self::ScrollDocument { direction: need_str(args, name, "direction")? },
            "scroll_at" => {
                let (x, y) = xy()?;
                Self::Scroll {
                    x,
                    y,
                    direction: need_str(args, name, "direction")?,
                    magnitude: arg_num(args, "magnitude").unwrap_or(800.0),
                }
            }
            "wait_5_seconds" => Self::Wait { seconds: 5.0 },
            "key_combination" => Self::Hotkey { keys: vec![need_str(args, name, "keys")?] },
            "open_web_browser" => Self::OpenWebBrowser,
            "search" => Self::Search,
            "wait" => Self::Wait { seconds: arg_num(args, "seconds").unwrap_or(1.0) },
            "press_key" => Self::PressKey { key: need_str(args, name, "key")? },
            "key_down" => Self::KeyDown { key: need_str(args, name, "key")? },
            "key_up" => Self::KeyUp { key: need_str(args, name, "key")? },
            "hotkey" => Self::Hotkey {
                keys: match args.get("keys") {
                    Some(Value::Array(keys)) => {
                        keys.iter().filter_map(Value::as_str).map(str::to_string).collect()
                    }
                    Some(Value::String(combo)) => vec![combo.clone()],
                    _ => return Err(Error::InvalidArgument("`hotkey` requires `keys`".into())),
                },
            },
            "take_screenshot" => Self::TakeScreenshot,
            "scroll" => {
                let (x, y) = xy()?;
                Self::Scroll {
                    x,
                    y,
                    direction: need_str(args, name, "direction")?,
                    // Google's reference implementation reads `magnitude`.
                    magnitude: arg_num(args, "magnitude_in_pixels")
                        .or_else(|| arg_num(args, "magnitude"))
                        .unwrap_or(300.0),
                }
            }
            "go_back" => Self::GoBack,
            "go_forward" => Self::GoForward,
            "navigate" => Self::Navigate { url: need_str(args, name, "url")? },
            "open_app" => Self::OpenApp { app_name: need_str(args, name, "app_name")? },
            "list_apps" => Self::ListApps,
            "long_press" => {
                let (x, y) = xy()?;
                Self::LongPress { x, y, seconds: arg_num(args, "seconds").unwrap_or(2.0) }
            }
            other => return Err(Error::Unsupported(format!("unknown computer use function `{other}`"))),
        })
    }

    /// Lower the function to executor ops. `grid` must be a [`CoordMap::grid`] over the
    /// capture target. `take_screenshot` and `list_apps` lower to nothing: every result
    /// carries a screenshot, and the app list is added by the executor.
    pub fn translate(
        &self,
        grid: &CoordMap,
        tuning: &InputTuning,
        options: &GeminiOptions,
        keys: KeyOptions,
    ) -> Result<Vec<Op>> {
        let keys = KeyOptions { fold_case: true, ..keys };
        let point = |x: f64, y: f64| -> Result<Point> {
            if !grid.in_range(x, y) {
                return Err(Error::InvalidArgument(format!(
                    "coordinate ({x}, {y}) is outside the 0-999 grid"
                )));
            }
            Ok(grid.to_point(x, y))
        };
        let single = |name: &str| -> Result<Key> {
            let key = parse_key(name)?;
            Ok(if (keys.ctrl_as_cmd || keys.mac_shortcuts) && key == Key::Control {
                Key::Command
            } else {
                key
            })
        };
        let cmd = |key: Key| Op::Act(Action::key(KeyChord::new(key, Modifiers::CMD)));
        Ok(match self {
            Self::Click { kind, x, y } => {
                let (button, count) = match kind {
                    ClickKind::Click => (MouseButton::Left, 1),
                    ClickKind::DoubleClick => (MouseButton::Left, 2),
                    ClickKind::TripleClick => (MouseButton::Left, 3),
                    ClickKind::MiddleClick => (MouseButton::Middle, 1),
                    ClickKind::RightClick => (MouseButton::Right, 1),
                };
                vec![ops::click(Some(point(*x, *y)?), button, count, Modifiers::NONE)]
            }
            Self::MouseDown { x, y } => {
                vec![Op::Act(Action::MouseDown { at: Some(point(*x, *y)?), button: MouseButton::Left })]
            }
            Self::MouseUp { x, y } => {
                vec![Op::Act(Action::MouseUp { at: Some(point(*x, *y)?), button: MouseButton::Left })]
            }
            Self::Move { x, y } => vec![Op::Act(Action::MouseMove { to: point(*x, *y)? })],
            Self::Type { text, press_enter, at } => {
                let mut ops = Vec::new();
                if let Some((x, y)) = at {
                    ops.push(ops::click(Some(point(*x, *y)?), MouseButton::Left, 1, Modifiers::NONE));
                }
                if options.clear_before_typing {
                    ops.push(cmd(Key::Char('a')));
                    ops.push(Op::Act(Action::key(Key::Delete)));
                }
                ops.push(Op::Act(Action::type_text(text.clone())));
                if *press_enter {
                    ops.push(Op::Act(Action::key(Key::Return)));
                }
                ops
            }
            Self::DragAndDrop { start_x, start_y, end_x, end_y } => ops::drag(
                &[point(*start_x, *start_y)?, point(*end_x, *end_y)?],
                MouseButton::Left,
                Modifiers::NONE,
                tuning,
            ),
            Self::Wait { seconds } => vec![Op::Sleep(ops::seconds(*seconds))],
            Self::PressKey { key } => ops::press(&[parse_combo(key, keys)?], 1),
            Self::KeyDown { key } => vec![Op::Act(Action::KeyDown { key: single(key)? })],
            Self::KeyUp { key } => vec![Op::Act(Action::KeyUp { key: single(key)? })],
            Self::Hotkey { keys: names } => {
                // Accept both ["ctrl", "c"] and ["ctrl+c"].
                let parts: Vec<&str> = names
                    .iter()
                    .flat_map(|n| if n.len() > 1 { n.split('+').collect() } else { vec![n.as_str()] })
                    .collect();
                ops::press(&[combo_from_keys(&parts, keys)?], 1)
            }
            Self::TakeScreenshot | Self::ListApps => Vec::new(),
            Self::Scroll { x, y, direction, magnitude } => {
                // Magnitude is in grid units along the scroll axis.
                let (gx, gy) = grid.delta_to_points(*magnitude, *magnitude);
                let (dx, dy) = match direction.to_ascii_lowercase().as_str() {
                    "up" => (0.0, -gy),
                    "down" => (0.0, gy),
                    "left" => (-gx, 0.0),
                    "right" => (gx, 0.0),
                    other => {
                        return Err(Error::InvalidArgument(format!("unknown scroll direction {other:?}")))
                    }
                };
                ops::scroll(Some(point(*x, *y)?), dx, dy, Modifiers::NONE)
            }
            // The standard macOS browser history shortcuts.
            Self::GoBack => vec![cmd(Key::Char('['))],
            Self::GoForward => vec![cmd(Key::Char(']'))],
            Self::Navigate { url } => vec![Op::Open(url.clone())],
            Self::OpenApp { app_name } => vec![Op::Launch(app_name.clone())],
            Self::TypeTextAt { x, y, text, press_enter, clear_before_typing } => {
                let mut ops = vec![ops::click(Some(point(*x, *y)?), MouseButton::Left, 1, Modifiers::NONE)];
                if *clear_before_typing {
                    ops.push(cmd(Key::Char('a')));
                    ops.push(Op::Act(Action::key(Key::Delete)));
                }
                ops.push(Op::Act(Action::type_text(text.clone())));
                if *press_enter {
                    ops.push(Op::Act(Action::key(Key::Return)));
                }
                ops
            }
            Self::ScrollDocument { direction } => match direction.to_ascii_lowercase().as_str() {
                "up" => vec![Op::Act(Action::key(Key::PageUp))],
                "down" => vec![Op::Act(Action::key(Key::PageDown))],
                horizontal @ ("left" | "right") => {
                    let (gx, _) = grid.delta_to_points(400.0, 0.0);
                    let dx = if horizontal == "left" { -gx } else { gx };
                    ops::scroll(Some(grid.bounds.center()), dx, 0.0, Modifiers::NONE)
                }
                other => return Err(Error::InvalidArgument(format!("unknown scroll direction {other:?}"))),
            },
            Self::OpenWebBrowser => Vec::new(),
            Self::Search => vec![Op::Open(SEARCH_URL.into())],
            Self::LongPress { x, y, seconds } => {
                let at = Some(point(*x, *y)?);
                vec![
                    Op::Act(Action::MouseDown { at, button: MouseButton::Left }),
                    Op::Sleep(ops::seconds(*seconds)),
                    Op::Act(Action::MouseUp { at, button: MouseButton::Left }),
                ]
            }
        })
    }
}

/// Gemini-specific execution choices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GeminiOptions {
    /// Select all and delete before `type`, as the documentation's browser sample does. Off by
    /// default: on a desktop "select all" is not always confined to a text field.
    pub clear_before_typing: bool,
}

/// A part of a function result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResultPart {
    Text { text: String },
    Image { data: String, mime_type: String },
}

/// A `function_result` input step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionResult {
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub call_id: String,
    pub result: Vec<ResultPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

impl FunctionResult {
    fn new(
        call: &FunctionCall,
        body: &Map<String, Value>,
        image: Option<&EncodedImage>,
        is_error: bool,
    ) -> Self {
        let mut result = vec![ResultPart::Text { text: Value::Object(body.clone()).to_string() }];
        if let Some(image) = image {
            result.push(ResultPart::Image { data: image.base64.clone(), mime_type: image.media_type.into() });
        }
        Self {
            kind: "function_result".into(),
            name: call.name.clone(),
            call_id: call.id.clone().unwrap_or_default(),
            result,
            is_error: is_error.then_some(true),
        }
    }

    /// Add the screenshot, or — when `skip_unchanged` and the screen did not change — the
    /// field `"screen_unchanged": true` in the JSON text part instead of the image.
    ///
    /// When the settle before the screenshot judged the preceding input ([`crate::Effect`]),
    /// the JSON part also gets an `effect` field (`"No visible change."`, ...).
    pub fn attach_screenshot(&mut self, observation: &crate::Observation, skip_unchanged: bool) {
        if let Some(effect) = observation.effect {
            self.set_field("effect", json!(effect.text()));
        }
        if skip_unchanged && observation.change.is_unchanged() {
            self.set_field("screen_unchanged", json!(true));
        } else {
            self.result.push(ResultPart::Image {
                data: observation.image.base64.clone(),
                mime_type: observation.image.media_type.into(),
            });
        }
    }

    /// Set a field of the JSON object in the first text part (creating the part if needed).
    pub fn set_field(&mut self, key: &str, value: Value) {
        if let Some(ResultPart::Text { text }) = self.result.first_mut() {
            let mut body: Map<String, Value> = serde_json::from_str(text).unwrap_or_default();
            body.insert(key.into(), value);
            *text = Value::Object(body).to_string();
        } else {
            let mut body = Map::new();
            body.insert(key.into(), value);
            self.result.insert(0, ResultPart::Text { text: Value::Object(body).to_string() });
        }
    }

    /// Whether the result carries an image part.
    pub fn has_image(&self) -> bool {
        self.result.iter().any(|p| matches!(p, ResultPart::Image { .. }))
    }

    /// A text-only result (custom functions): `{"output": text}` or `{"error": text}`.
    pub fn text(call: &FunctionCall, text: &str, is_error: bool) -> Self {
        let mut body = Map::new();
        body.insert(if is_error { "error" } else { "output" }.into(), json!(text));
        Self::new(call, &body, None, is_error)
    }
}

impl Executor {
    fn gemini_output(
        &mut self,
        call: &FunctionCall,
        mut body: Map<String, Value>,
        mut error: Option<String>,
    ) -> ToolOutput {
        if self.batching {
            // The screenshot is taken once, after the last call of the turn (`finish_turn`).
            if let Some(message) = &error {
                body.insert("error".into(), json!(message));
            }
            self.pending_screenshots.push(call.id.clone().unwrap_or_default());
            let result = FunctionResult::new(call, &body, None, error.is_some());
            return ToolOutput {
                payload: OutputPayload::Gemini(result),
                error,
                observation: None,
                note: None,
            };
        }
        let observation = match self.observe() {
            Ok(obs) => Some(obs),
            Err(e) => {
                error.get_or_insert_with(|| format!("could not capture the screen: {e}"));
                None
            }
        };
        if let Some(message) = &error {
            body.insert("error".into(), json!(message));
        }
        let mut result = FunctionResult::new(call, &body, None, error.is_some());
        if let Some(obs) = &observation {
            result.attach_screenshot(obs, self.config.skip_unchanged);
        }
        ToolOutput { payload: OutputPayload::Gemini(result), error, observation, note: None }
    }

    /// Execute a Gemini predefined computer-use function and build its `function_result`: a
    /// JSON text part (`{}`; `{"error": …}` on failure; `"safety_acknowledgement": true` when
    /// a required confirmation was given) followed by a fresh screenshot.
    ///
    /// Pass `safety_acknowledged = true` only after a human approved the call's
    /// `safety_decision`; a call that requires confirmation is refused otherwise, and a
    /// blocked call is always refused.
    pub fn execute_gemini(&mut self, call: &FunctionCall, safety_acknowledged: bool) -> ToolOutput {
        self.execute_gemini_with(call, safety_acknowledged, &GeminiOptions::default())
    }

    /// [`execute_gemini`](Self::execute_gemini) with explicit [`GeminiOptions`].
    pub fn execute_gemini_with(
        &mut self,
        call: &FunctionCall,
        safety_acknowledged: bool,
        options: &GeminiOptions,
    ) -> ToolOutput {
        let mut body = Map::new();
        if let Some(decision) = call.safety_decision() {
            if decision.is_blocked() {
                return self
                    .decline_gemini(call, "Not executed: this action was blocked by the safety system.");
            }
            if decision.requires_confirmation() {
                if !safety_acknowledged {
                    return self.decline_gemini(
                        call,
                        "Not executed: this action requires user confirmation, which was not given.",
                    );
                }
                body.insert("safety_acknowledgement".into(), json!(true));
            }
        }
        self.call_name = call.name.clone();
        let (tuning, keys) = (self.config.tuning, self.config.keys);
        let mut run = |exec: &mut Executor| -> Result<()> {
            let function = call.parse()?;
            let grid = exec.grid_map(GRID)?;
            exec.run(&function.translate(&grid, &tuning, options, keys)?)?;
            if function == ComputerFunction::ListApps {
                let apps: Vec<Value> = exec
                    .backend()
                    .apps
                    .running_apps()?
                    .into_iter()
                    .map(|app| json!({"name": app.name, "package_name": app.bundle_id}))
                    .collect();
                body.insert("apps".into(), Value::Array(apps));
            }
            Ok(())
        };
        let error = run(self).err().map(|e| e.to_string());
        self.gemini_output(call, body, error)
    }

    /// Answer a Gemini computer-use function call without running it.
    pub fn decline_gemini(&mut self, call: &FunctionCall, reason: &str) -> ToolOutput {
        self.gemini_output(call, Map::new(), Some(reason.to_string()))
    }
}

/// Everything that shapes an Interactions API request apart from the turn's input.
///
/// `Debug` prints `api_key` as `[redacted]`.
#[derive(Clone, PartialEq)]
pub struct GeminiConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    /// Re-sent on every request (it is not carried over by `previous_interaction_id`).
    pub system_instruction: Option<String>,
    pub computer_tool: ComputerUseTool,
    /// Function tools besides computer use, as raw tool objects.
    pub extra_tools: Vec<Value>,
    /// Request a server-sent-event stream.
    pub stream: bool,
    /// Extra top-level body fields, merged last (e.g. `generation_config`).
    pub extra_body: Map<String, Value>,
    /// Declare the `computer_use` tool. Turn off to run on [`crate::fast`] tools (or your own
    /// functions) alone.
    pub include_computer_tool: bool,
}

impl std::fmt::Debug for GeminiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Destructured so a new field cannot be added without deciding how it is shown.
        let Self {
            api_key: _,
            base_url,
            model,
            system_instruction,
            computer_tool,
            extra_tools,
            stream,
            extra_body,
            include_computer_tool,
        } = self;
        f.debug_struct("GeminiConfig")
            .field("api_key", &crate::transport::REDACTED)
            .field("base_url", base_url)
            .field("model", model)
            .field("system_instruction", system_instruction)
            .field("computer_tool", computer_tool)
            .field("extra_tools", extra_tools)
            .field("stream", stream)
            .field("extra_body", extra_body)
            .field("include_computer_tool", include_computer_tool)
            .finish()
    }
}

impl GeminiConfig {
    /// The `computer_use` tool in the desktop environment on `model`.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.into(),
            model: model.into(),
            system_instruction: None,
            computer_tool: ComputerUseTool::new(Environment::Desktop),
            extra_tools: Vec::new(),
            stream: false,
            extra_body: Map::new(),
            include_computer_tool: true,
        }
    }
}

/// The first turn's input: the task, optionally with a screenshot.
pub fn user_input(text: &str, screenshot: Option<&EncodedImage>) -> Value {
    let mut parts = vec![json!({"type": "text", "text": text})];
    if let Some(image) = screenshot {
        parts.push(json!({"type": "image", "data": image.base64, "mime_type": image.media_type}));
    }
    Value::Array(parts)
}

/// Build a `POST /v1/interactions` request. `input` is this turn's input;
/// `previous_interaction_id` continues a stored conversation. Pure: no I/O.
pub fn build_request(
    config: &GeminiConfig,
    input: Value,
    previous_interaction_id: Option<&str>,
) -> HttpRequest {
    let mut tools = Vec::with_capacity(config.extra_tools.len() + 1);
    if config.include_computer_tool {
        tools.push(serde_json::to_value(&config.computer_tool).unwrap_or(Value::Null));
    }
    tools.extend(config.extra_tools.iter().cloned());
    let mut body = Map::new();
    body.insert("model".into(), json!(config.model));
    if let Some(system) = &config.system_instruction {
        body.insert("system_instruction".into(), json!(system));
    }
    if let Some(previous) = previous_interaction_id {
        body.insert("previous_interaction_id".into(), json!(previous));
    }
    body.insert("input".into(), input);
    body.insert("tools".into(), Value::Array(tools));
    if config.stream {
        body.insert("stream".into(), json!(true));
    }
    for (key, value) in &config.extra_body {
        body.insert(key.clone(), value.clone());
    }
    HttpRequest {
        method: "POST",
        url: format!("{}/v1/interactions", config.base_url.trim_end_matches('/')),
        headers: vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("x-goog-api-key".to_string(), config.api_key.clone()),
        ],
        body: Value::Object(body),
    }
}

/// The follow-up request for an interaction in `requires_continuation`: the same model and
/// tools, `previous_interaction_id`, the `continuation_token` passed back unchanged, and no
/// `input`.
pub fn continuation_request(config: &GeminiConfig, interaction_id: &str, token: &str) -> HttpRequest {
    let mut request = build_request(config, Value::Null, Some(interaction_id));
    if let Some(body) = request.body.as_object_mut() {
        body.remove("input");
        body.insert("continuation_token".into(), json!(token));
    }
    request
}

/// An Interaction resource as returned by `interactions.create`. Steps are kept as raw JSON.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Interaction {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub steps: Vec<Value>,
    #[serde(default)]
    pub usage: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Interaction {
    /// Text of every `model_output` step, joined with spaces (as the docs' loop does).
    pub fn text(&self) -> String {
        let mut parts = Vec::new();
        for step in
            self.steps.iter().filter(|s| s.get("type").and_then(Value::as_str) == Some("model_output"))
        {
            for block in step.get("content").and_then(Value::as_array).into_iter().flatten() {
                if block.get("type").and_then(Value::as_str) == Some("text") {
                    parts.extend(block.get("text").and_then(Value::as_str));
                }
            }
        }
        parts.join(" ")
    }

    /// Every `function_call` step, in order.
    pub fn function_calls(&self) -> std::result::Result<Vec<FunctionCall>, AgentError> {
        self.steps
            .iter()
            .filter(|s| s.get("type").and_then(Value::as_str) == Some("function_call"))
            .map(|s| serde_json::from_value(s.clone()).map_err(AgentError::parse("function_call step")))
            .collect()
    }

    /// Normalized token usage (`total_input_tokens` includes cached tokens; split out here).
    pub fn usage(&self) -> Usage {
        let get =
            |key: &str| self.usage.as_ref().and_then(|u| u.get(key)).and_then(Value::as_u64).unwrap_or(0);
        let cached = get("total_cached_tokens");
        Usage {
            input_tokens: get("total_input_tokens").saturating_sub(cached),
            output_tokens: get("total_output_tokens") + get("total_thought_tokens"),
            cached_input_tokens: cached,
            cache_write_tokens: 0,
        }
    }
}

/// Parse a non-streaming Interactions API body.
pub fn parse_response(body: &str) -> std::result::Result<Interaction, AgentError> {
    let value: Value = serde_json::from_str(body).map_err(AgentError::parse("Interaction"))?;
    if let Some(error) = value.get("error").filter(|e| !e.is_null()) {
        return Err(AgentError::Api {
            status: 200,
            message: error_message(error).unwrap_or_else(|| error.to_string()),
        });
    }
    serde_json::from_value(value).map_err(AgentError::parse("Interaction"))
}

/// Rebuilds an [`Interaction`] from streaming events (`step.start` / `step.delta` /
/// `step.stop`, bracketed by `interaction.created` and `interaction.completed`).
#[derive(Debug, Default)]
pub struct StreamAccumulator {
    interaction: Map<String, Value>,
    steps: Vec<Value>,
    arguments: std::collections::HashMap<usize, String>,
    completed: bool,
}

impl StreamAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply one event. Unknown event and delta types are ignored.
    pub fn push(&mut self, event: &SseEvent) -> std::result::Result<(), AgentError> {
        if event.data.is_empty() || event.data == "[DONE]" {
            return Ok(());
        }
        let data: Value = serde_json::from_str(&event.data).map_err(AgentError::parse("stream event"))?;
        let index = data.get("index").and_then(Value::as_u64).map(|i| i as usize);
        match data.get("event_type").and_then(Value::as_str).unwrap_or(&event.event) {
            kind @ ("interaction.created" | "interaction.completed" | "interaction.status_update") => {
                if let Some(interaction) = data.get("interaction").and_then(Value::as_object) {
                    for (key, value) in interaction {
                        self.interaction.insert(key.clone(), value.clone());
                    }
                }
                if let Some(status) = data.get("status") {
                    self.interaction.insert("status".into(), status.clone());
                }
                self.completed |= kind == "interaction.completed";
            }
            "step.start" => {
                let Some(i) = index else { return Ok(()) };
                crate::transport::check_stream_index(i)?;
                if self.steps.len() <= i {
                    self.steps.resize(i + 1, Value::Null);
                }
                self.steps[i] = data.get("step").cloned().unwrap_or(Value::Null);
            }
            "step.delta" => {
                let (Some(i), Some(delta)) = (index, data.get("delta")) else { return Ok(()) };
                let Some(step) = self.steps.get_mut(i).and_then(Value::as_object_mut) else { return Ok(()) };
                match delta.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let piece = delta.get("text").and_then(Value::as_str).unwrap_or("");
                        let content = step.entry("content").or_insert_with(|| json!([]));
                        let Some(blocks) = content.as_array_mut() else { return Ok(()) };
                        match blocks
                            .last_mut()
                            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                        {
                            Some(block) => {
                                let current = block.get("text").and_then(Value::as_str).unwrap_or("");
                                block["text"] = json!(format!("{current}{piece}"));
                            }
                            None => blocks.push(json!({"type": "text", "text": piece})),
                        }
                    }
                    Some("arguments_delta") => {
                        let piece = delta.get("arguments").and_then(Value::as_str).unwrap_or("");
                        self.arguments.entry(i).or_default().push_str(piece);
                    }
                    _ => {}
                }
            }
            "step.stop" => {
                let Some(i) = index else { return Ok(()) };
                if let Some(text) = self.arguments.remove(&i).filter(|t| !t.trim().is_empty()) {
                    let arguments: Value = serde_json::from_str(&text)
                        .map_err(AgentError::parse("streamed function arguments"))?;
                    if let Some(step) = self.steps.get_mut(i).and_then(Value::as_object_mut) {
                        step.insert("arguments".into(), arguments);
                    }
                }
            }
            "error" => {
                return Err(AgentError::Api {
                    status: 200,
                    message: error_message(&data).unwrap_or_else(|| event.data.clone()),
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// The assembled interaction. Fails if the stream ended before `interaction.completed`.
    pub fn finish(mut self) -> std::result::Result<Interaction, AgentError> {
        if !self.completed {
            return Err(AgentError::Protocol("stream ended before interaction.completed".into()));
        }
        // The completion event may or may not repeat the steps; prefer the ones it carries.
        let has_steps =
            self.interaction.get("steps").and_then(Value::as_array).is_some_and(|s| !s.is_empty());
        if !has_steps {
            let steps: Vec<Value> = self.steps.into_iter().filter(|s| !s.is_null()).collect();
            self.interaction.insert("steps".into(), Value::Array(steps));
        }
        serde_json::from_value(Value::Object(self.interaction))
            .map_err(AgentError::parse("streamed interaction"))
    }
}

/// Parse a complete streaming response body.
pub fn parse_stream(body: &str) -> std::result::Result<Interaction, AgentError> {
    let mut acc = StreamAccumulator::new();
    for event in SseParser::parse_all(body) {
        acc.push(&event)?;
    }
    acc.finish()
}

/// A [`ModelClient`] for the Interactions API. The conversation lives server-side and is
/// continued with `previous_interaction_id`, which is also what makes the provider's implicit
/// caching effective.
pub struct GeminiClient<T: Transport> {
    pub config: GeminiConfig,
    transport: T,
    previous_interaction_id: Option<String>,
    retry_hint: Option<std::time::Duration>,
}

/// How many `requires_continuation` follow-ups one [`ModelClient::send`] makes before giving up.
pub const MAX_CONTINUATIONS: u32 = 8;

impl<T: Transport> GeminiClient<T> {
    pub fn new(config: GeminiConfig, transport: T) -> Self {
        Self { config, transport, previous_interaction_id: None, retry_hint: None }
    }

    /// The id of the last interaction, i.e. the conversation's current head.
    pub fn previous_interaction_id(&self) -> Option<&str> {
        self.previous_interaction_id.as_deref()
    }
}

impl<T: Transport> ModelClient for GeminiClient<T> {
    fn send(&mut self, input: TurnInput) -> std::result::Result<ModelTurn, AgentError> {
        let input = match input {
            TurnInput::User { text, screenshot } => user_input(&text, screenshot.as_ref().map(|o| &o.image)),
            TurnInput::ToolOutputs(outputs) => {
                let mut items = Vec::with_capacity(outputs.len());
                for output in &outputs {
                    if !matches!(output.payload, OutputPayload::Gemini(_)) {
                        return Err(AgentError::Protocol(
                            "a non-Gemini tool output was passed to the Gemini client".into(),
                        ));
                    }
                    items.push(output.to_json());
                }
                Value::Array(items)
            }
        };
        let mut request = build_request(&self.config, input, self.previous_interaction_id.as_deref());
        let (mut text, mut calls, mut usage) = (Vec::new(), Vec::new(), Usage::default());
        for _ in 0..=MAX_CONTINUATIONS {
            let response = exchange(&self.transport, &request, &mut self.retry_hint)?;
            let interaction = if self.config.stream {
                parse_stream(&response.body)?
            } else {
                parse_response(&response.body)?
            };
            if interaction.id.is_empty() {
                return Err(AgentError::Protocol("interaction has no id to continue from".into()));
            }
            if interaction.status.as_deref() == Some("failed") {
                let message = interaction
                    .extra
                    .get("error")
                    .and_then(error_message)
                    .unwrap_or_else(|| "interaction failed".into());
                return Err(AgentError::Api { status: 200, message });
            }
            calls.extend(interaction.function_calls()?.into_iter().map(ToolCall::Gemini));
            let piece = interaction.text();
            if !piece.is_empty() {
                text.push(piece);
            }
            usage.add(&interaction.usage());
            let token = interaction.extra.get("continuation_token").and_then(Value::as_str);
            if let (Some("requires_continuation"), Some(token)) = (interaction.status.as_deref(), token) {
                // Decoding was cut short; resume it from the token, with no new input.
                request = continuation_request(&self.config, &interaction.id, token);
                continue;
            }
            self.previous_interaction_id = Some(interaction.id.clone());
            let stop = match interaction.status.as_deref() {
                _ if !calls.is_empty() => TurnStop::ToolUse,
                Some("completed") | Some("requires_action") | None => TurnStop::EndTurn,
                Some("incomplete") => TurnStop::MaxTokens,
                Some(other) => TurnStop::Other(other.to_string()),
            };
            return Ok(ModelTurn {
                text: text.join(" "),
                calls,
                usage,
                stop,
                raw: serde_json::to_value(&interaction).unwrap_or(Value::Null),
            });
        }
        Err(AgentError::Protocol(format!("still requires continuation after {MAX_CONTINUATIONS} follow-ups")))
    }

    fn retry_after(&self) -> Option<std::time::Duration> {
        self.retry_hint
    }
}
