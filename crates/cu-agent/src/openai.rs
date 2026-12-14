//! OpenAI: the `computer` tool of the Responses API (and the legacy `computer_use_preview`).
//!
//! Shapes follow the documentation recorded in `PROVIDERS.md`.

use std::time::Duration;

use cu_core::{Action, Error, Modifiers, MouseButton, Point, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::agent::{ModelClient, ModelTurn, TurnInput, TurnStop};
use crate::call::{OutputPayload, ToolCall, ToolOutput};
use crate::exec::Executor;
use crate::image::{EncodedImage, RgbImage};
use crate::keys::{combo_from_keys, KeyOptions};
use crate::ops::{self, InputTuning, Op};
use crate::scale::CoordMap;
use crate::transport::{
    error_message, exchange, AgentError, HttpRequest, SseEvent, SseParser, Transport, Usage,
};

/// Default model: the one the current documentation's examples use.
pub const DEFAULT_MODEL: &str = "gpt-6.2-sol";
/// Model for the legacy preview tool.
pub const PREVIEW_MODEL: &str = "computer-use-preview";
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";
/// How long a `wait` action pauses; the action carries no duration and the docs' handlers
/// sleep two seconds.
pub const WAIT: Duration = Duration::from_secs(2);

/// A `tools` array entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolDefinition {
    /// The GA tool: `{"type": "computer"}`.
    Computer {},
    /// The legacy preview tool, which needs the display size and environment.
    ComputerUsePreview { display_width: u32, display_height: u32, environment: String },
    /// A function tool you define.
    Function {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default)]
        parameters: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strict: Option<bool>,
    },
    /// Any other tool, verbatim.
    #[serde(untagged)]
    Other(Value),
}

/// A safety check attached to a computer call, to be acknowledged in its output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyCheck {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A `computer_call` output item. Unknown fields are preserved in `extra`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComputerCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default)]
    pub pending_safety_checks: Vec<SafetyCheck>,
    /// GA: an ordered batch of actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<Value>>,
    /// Legacy preview: a single action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ComputerCall {
    /// The actions to run, in order: `actions`, or the legacy single `action`.
    pub fn raw_actions(&self) -> Vec<Value> {
        match (&self.actions, &self.action) {
            (Some(actions), _) => actions.clone(),
            (None, Some(action)) if !action.is_null() => vec![action.clone()],
            _ => Vec::new(),
        }
    }

    /// The actions, parsed.
    pub fn parsed_actions(&self) -> Result<Vec<ComputerAction>> {
        self.raw_actions().iter().map(ComputerAction::parse).collect()
    }
}

/// A `function_call` output item (a call to a function tool you defined).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub call_id: String,
    pub name: String,
    /// JSON-encoded arguments.
    #[serde(default)]
    pub arguments: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl FunctionCall {
    /// The arguments parsed as JSON (the raw string if they are not valid JSON).
    pub fn arguments_json(&self) -> Value {
        serde_json::from_str(&self.arguments).unwrap_or_else(|_| Value::String(self.arguments.clone()))
    }
}

/// One action of a computer call. Coordinates are in screenshot pixels.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ComputerAction {
    Click {
        x: f64,
        y: f64,
        /// `left`, `right`, `wheel`, `back` or `forward`.
        button: String,
        /// Modifier keys held during the action.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        keys: Vec<String>,
    },
    DoubleClick {
        x: f64,
        y: f64,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        keys: Vec<String>,
    },
    Drag {
        path: Vec<[f64; 2]>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        keys: Vec<String>,
    },
    Move {
        x: f64,
        y: f64,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        keys: Vec<String>,
    },
    Scroll {
        x: f64,
        y: f64,
        /// Horizontal distance in screenshot pixels; positive scrolls right.
        scroll_x: f64,
        /// Vertical distance in screenshot pixels; positive scrolls down.
        scroll_y: f64,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        keys: Vec<String>,
    },
    Keypress {
        keys: Vec<String>,
    },
    Type {
        text: String,
    },
    Wait,
    Screenshot,
}

fn num(action: &Value, key: &str) -> Result<f64> {
    let value = action.get(key);
    value
        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
        .filter(|n| n.is_finite())
        .ok_or_else(|| {
            Error::InvalidArgument(format!(
                "action field `{key}` must be a number, got {}",
                value.unwrap_or(&Value::Null)
            ))
        })
}

fn key_list(action: &Value) -> Vec<String> {
    match action.get("keys") {
        Some(Value::Array(keys)) => keys.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Some(Value::String(key)) => vec![key.clone()],
        _ => Vec::new(),
    }
}

impl ComputerAction {
    /// Parse one action object. Unknown fields are ignored; unknown action types are an
    /// [`Error::Unsupported`].
    pub fn parse(action: &Value) -> Result<Self> {
        let kind = action.get("type").and_then(Value::as_str).unwrap_or("");
        let keys = key_list(action);
        Ok(match kind {
            "click" => Self::Click {
                x: num(action, "x")?,
                y: num(action, "y")?,
                button: action.get("button").and_then(Value::as_str).unwrap_or("left").to_string(),
                keys,
            },
            "double_click" => Self::DoubleClick { x: num(action, "x")?, y: num(action, "y")?, keys },
            "drag" => {
                let points = action
                    .get("path")
                    .and_then(Value::as_array)
                    .ok_or_else(|| Error::InvalidArgument("drag action requires a path array".into()))?;
                // The docs' helpers accept both {x, y} objects and [x, y] pairs.
                let path = points
                    .iter()
                    .map(|p| match p {
                        Value::Array(pair) if pair.len() >= 2 => {
                            pair[0].as_f64().zip(pair[1].as_f64()).map(|(x, y)| [x, y])
                        }
                        Value::Object(_) => num(p, "x").ok().zip(num(p, "y").ok()).map(|(x, y)| [x, y]),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| {
                        Error::InvalidArgument(
                            "drag path entries must be coordinate pairs or {x, y} objects".into(),
                        )
                    })?;
                Self::Drag { path, keys }
            }
            "move" => Self::Move { x: num(action, "x")?, y: num(action, "y")?, keys },
            "scroll" => Self::Scroll {
                x: num(action, "x")?,
                y: num(action, "y")?,
                scroll_x: num(action, "scroll_x").unwrap_or(0.0),
                scroll_y: num(action, "scroll_y").unwrap_or(0.0),
                keys,
            },
            "keypress" => Self::Keypress { keys },
            "type" => Self::Type {
                text: action
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Error::InvalidArgument("type action requires `text`".into()))?
                    .to_string(),
            },
            "wait" => Self::Wait,
            "screenshot" => Self::Screenshot,
            other => return Err(Error::Unsupported(format!("unknown computer action `{other}`"))),
        })
    }

    /// Lower the action to executor ops. `screenshot` lowers to nothing: every computer call
    /// is answered with a fresh screenshot anyway.
    pub fn translate(&self, map: &CoordMap, tuning: &InputTuning, keys: KeyOptions) -> Result<Vec<Op>> {
        let keys = KeyOptions { fold_case: true, ..keys };
        let point = |x: f64, y: f64| -> Result<Point> {
            if !map.in_range(x, y) {
                return Err(Error::InvalidArgument(format!(
                    "coordinate ({x}, {y}) is outside the {}x{} screenshot",
                    map.space.width, map.space.height
                )));
            }
            Ok(map.to_point(x, y))
        };
        let held = |names: &[String]| -> Result<Modifiers> {
            if names.is_empty() {
                return Ok(Modifiers::NONE);
            }
            let combo = combo_from_keys(names, keys)?;
            if !combo.keys.is_empty() {
                return Err(Error::InvalidArgument(format!("{names:?} are not all modifier keys")));
            }
            Ok(combo.modifiers)
        };
        Ok(match self {
            Self::Click { x, y, button, keys } => {
                let button = match button.as_str() {
                    "left" | "" => MouseButton::Left,
                    "right" => MouseButton::Right,
                    "wheel" | "middle" => MouseButton::Middle,
                    "back" => MouseButton::Other(3),
                    "forward" => MouseButton::Other(4),
                    other => return Err(Error::InvalidArgument(format!("unknown mouse button {other:?}"))),
                };
                vec![ops::click(Some(point(*x, *y)?), button, 1, held(keys)?)]
            }
            Self::DoubleClick { x, y, keys } => {
                vec![ops::click(Some(point(*x, *y)?), MouseButton::Left, 2, held(keys)?)]
            }
            Self::Drag { path, keys } => {
                if path.len() < 2 {
                    return Err(Error::InvalidArgument(
                        "drag action requires at least two path points".into(),
                    ));
                }
                let points: Vec<Point> = path.iter().map(|p| point(p[0], p[1])).collect::<Result<_>>()?;
                ops::drag(&points, MouseButton::Left, held(keys)?, tuning)
            }
            Self::Move { x, y, keys } => {
                ops::with_modifiers(held(keys)?, vec![Op::Act(Action::MouseMove { to: point(*x, *y)? })])
            }
            Self::Scroll { x, y, scroll_x, scroll_y, keys } => {
                let (dx, dy) = map.delta_to_points(*scroll_x, *scroll_y);
                ops::scroll(Some(point(*x, *y)?), dx, dy, held(keys)?)
            }
            Self::Keypress { keys: names } => ops::press(&[combo_from_keys(names, keys)?], 1),
            Self::Type { text } => vec![Op::Act(Action::type_text(text.clone()))],
            Self::Wait => vec![Op::Sleep(WAIT)],
            Self::Screenshot => Vec::new(),
        })
    }
}

/// `output` of a computer call output: the screenshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenshotOutput {
    #[serde(rename = "type")]
    pub kind: String,
    /// A `data:` URL of the screenshot.
    pub image_url: String,
    /// `original` keeps the image's resolution, which the docs recommend for computer use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A `computer_call_output` input item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputerCallOutput {
    #[serde(rename = "type")]
    pub kind: String,
    pub call_id: String,
    pub output: ScreenshotOutput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged_safety_checks: Option<Vec<SafetyCheck>>,
}

impl ComputerCallOutput {
    pub fn new(call_id: &str, image: &EncodedImage, acknowledged: Vec<SafetyCheck>) -> Self {
        Self {
            kind: "computer_call_output".into(),
            call_id: call_id.into(),
            output: ScreenshotOutput {
                kind: "computer_screenshot".into(),
                image_url: image.data_url(),
                detail: Some("original".into()),
            },
            acknowledged_safety_checks: (!acknowledged.is_empty()).then_some(acknowledged),
        }
    }
}

impl ComputerCallOutput {
    /// Replace the screenshot.
    pub fn set_screenshot(&mut self, image: &EncodedImage) {
        self.output.image_url = image.data_url();
    }
}

/// A 1x1 black PNG, sent when a computer call must be answered but the screen could not be
/// captured (the item has no other way to stay well-formed).
pub(crate) fn placeholder_image() -> EncodedImage {
    EncodedImage::encode(&RgbImage { width: 1, height: 1, data: vec![0; 3] }, &crate::PngEncoder::default())
        .unwrap_or(EncodedImage {
            media_type: "image/png",
            base64: String::new(),
            size: crate::ImageSize::new(1, 1),
        })
}

/// A `function_call_output` input item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionCallOutput {
    #[serde(rename = "type")]
    pub kind: String,
    pub call_id: String,
    pub output: String,
}

impl FunctionCallOutput {
    pub fn new(call_id: &str, output: &str) -> Self {
        Self { kind: "function_call_output".into(), call_id: call_id.into(), output: output.into() }
    }
}

impl Executor {
    fn openai_output(
        &mut self,
        call: &ComputerCall,
        acknowledged: Vec<SafetyCheck>,
        mut error: Option<String>,
    ) -> ToolOutput {
        if self.batching {
            // Filled in with the turn's single screenshot by `finish_turn`.
            self.pending_screenshots.push(call.call_id.clone());
            let empty = EncodedImage {
                media_type: "image/png",
                base64: String::new(),
                size: crate::ImageSize::new(0, 0),
            };
            return ToolOutput {
                payload: OutputPayload::OpenAi(ComputerCallOutput::new(&call.call_id, &empty, acknowledged)),
                error,
                observation: None,
                note: None,
            };
        }
        // The API requires a screenshot for every computer call, even one that failed.
        let observation = match self.observe() {
            Ok(obs) => Some(obs),
            Err(e) => {
                let text = format!("Error: could not capture the screen: {e}");
                error = Some(error.map_or(text.clone(), |earlier| format!("{earlier} {text}")));
                None
            }
        };
        let image = match &observation {
            Some(obs) => obs.image.clone(),
            // A 1x1 placeholder keeps the item well-formed so the conversation can continue.
            None => placeholder_image(),
        };
        ToolOutput {
            payload: OutputPayload::OpenAi(ComputerCallOutput::new(&call.call_id, &image, acknowledged)),
            error,
            observation,
            note: None,
        }
    }

    /// Execute an OpenAI `computer_call`: run its actions in order (stopping at the first
    /// failure), then answer with a fresh screenshot. Pass `safety_acknowledged = true` only
    /// after a human approved the call's `pending_safety_checks`; they are then echoed as
    /// `acknowledged_safety_checks`, and the call is refused otherwise.
    pub fn execute_openai(&mut self, call: &ComputerCall, safety_acknowledged: bool) -> ToolOutput {
        if !call.pending_safety_checks.is_empty() && !safety_acknowledged {
            return self.decline_openai(
                call,
                "Not executed: this action requires user confirmation, which was not given.",
            );
        }
        let (tuning, keys) = (self.config.tuning, self.config.keys);
        let run = |exec: &mut Executor| -> Result<()> {
            let actions = call.parsed_actions()?;
            if actions.is_empty() {
                return Err(Error::InvalidArgument("computer call did not contain an action".into()));
            }
            let raw = call.raw_actions();
            for (i, action) in actions.iter().enumerate() {
                let kind = raw.get(i).and_then(|a| a.get("type")).and_then(Value::as_str);
                exec.call_name = kind.unwrap_or("computer_call").to_string();
                // Re-read the map per action: coordinates refer to the last screenshot sent.
                let map = exec.coord_map()?;
                exec.run(&action.translate(&map, &tuning, keys)?)?;
            }
            Ok(())
        };
        let error = run(self).err().map(|e| format!("Error: {e}"));
        self.openai_output(call, call.pending_safety_checks.clone(), error)
    }

    /// Answer an OpenAI computer call without running it.
    pub fn decline_openai(&mut self, call: &ComputerCall, reason: &str) -> ToolOutput {
        self.openai_output(call, Vec::new(), Some(reason.to_string()))
    }
}

/// Everything that shapes a Responses API request apart from the turn's input.
///
/// `Debug` prints `api_key` as `[redacted]`.
#[derive(Clone, PartialEq)]
pub struct OpenAiConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    /// System-level instructions. Re-sent on every request (they are not carried over by
    /// `previous_response_id`).
    pub instructions: Option<String>,
    /// The computer tool entry.
    pub computer_tool: ToolDefinition,
    /// Function tools and anything else besides computer use.
    pub extra_tools: Vec<ToolDefinition>,
    /// `reasoning.effort`.
    pub reasoning_effort: Option<String>,
    /// Request a server-sent-event stream.
    pub stream: bool,
    /// `prompt_cache_key`, for separate cache accounting or (older models) cache routing.
    pub prompt_cache_key: Option<String>,
    /// Extra top-level body fields, merged last.
    pub extra_body: Map<String, Value>,
    /// Declare the computer tool. Turn off to run on [`crate::fast`] tools (or your own
    /// functions) alone.
    pub include_computer_tool: bool,
}

impl std::fmt::Debug for OpenAiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Destructured so a new field cannot be added without deciding how it is shown.
        let Self {
            api_key: _,
            base_url,
            model,
            instructions,
            computer_tool,
            extra_tools,
            reasoning_effort,
            stream,
            prompt_cache_key,
            extra_body,
            include_computer_tool,
        } = self;
        f.debug_struct("OpenAiConfig")
            .field("api_key", &crate::transport::REDACTED)
            .field("base_url", base_url)
            .field("model", model)
            .field("instructions", instructions)
            .field("computer_tool", computer_tool)
            .field("extra_tools", extra_tools)
            .field("reasoning_effort", reasoning_effort)
            .field("stream", stream)
            .field("prompt_cache_key", prompt_cache_key)
            .field("extra_body", extra_body)
            .field("include_computer_tool", include_computer_tool)
            .finish()
    }
}

impl OpenAiConfig {
    /// The GA `computer` tool on `model`.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.into(),
            model: model.into(),
            instructions: None,
            computer_tool: ToolDefinition::Computer {},
            extra_tools: Vec::new(),
            reasoning_effort: None,
            stream: false,
            prompt_cache_key: None,
            extra_body: Map::new(),
            include_computer_tool: true,
        }
    }

    /// The legacy `computer_use_preview` tool on `computer-use-preview`.
    pub fn preview(api_key: impl Into<String>, display_width: u32, display_height: u32) -> Self {
        Self {
            computer_tool: ToolDefinition::ComputerUsePreview {
                display_width,
                display_height,
                environment: "mac".into(),
            },
            ..Self::new(api_key, PREVIEW_MODEL)
        }
    }
}

/// The first turn's input: the task, optionally with a screenshot.
pub fn user_input(text: &str, screenshot: Option<&EncodedImage>) -> Value {
    let mut content = vec![json!({"type": "input_text", "text": text})];
    if let Some(image) = screenshot {
        content.push(json!({"type": "input_image", "image_url": image.data_url(), "detail": "original"}));
    }
    json!([{"role": "user", "content": content}])
}

/// Build a `POST /responses` request. `input` is this turn's input items;
/// `previous_response_id` continues a stored conversation. Pure: no I/O.
pub fn build_request(config: &OpenAiConfig, input: Value, previous_response_id: Option<&str>) -> HttpRequest {
    let mut tools = Vec::with_capacity(config.extra_tools.len() + 1);
    if config.include_computer_tool {
        tools.push(serde_json::to_value(&config.computer_tool).unwrap_or(Value::Null));
    }
    tools.extend(config.extra_tools.iter().map(|t| serde_json::to_value(t).unwrap_or(Value::Null)));
    let mut body = Map::new();
    body.insert("model".into(), json!(config.model));
    if let Some(instructions) = &config.instructions {
        body.insert("instructions".into(), json!(instructions));
    }
    body.insert("tools".into(), Value::Array(tools));
    if let Some(previous) = previous_response_id {
        body.insert("previous_response_id".into(), json!(previous));
    }
    if config.include_computer_tool
        && matches!(config.computer_tool, ToolDefinition::ComputerUsePreview { .. })
    {
        // Required by the preview tool; "not necessary" for the GA tool.
        body.insert("truncation".into(), json!("auto"));
    }
    if let Some(effort) = &config.reasoning_effort {
        body.insert("reasoning".into(), json!({"effort": effort}));
    }
    if let Some(key) = &config.prompt_cache_key {
        body.insert("prompt_cache_key".into(), json!(key));
    }
    if config.stream {
        body.insert("stream".into(), json!(true));
    }
    body.insert("input".into(), input);
    for (key, value) in &config.extra_body {
        body.insert(key.clone(), value.clone());
    }
    HttpRequest {
        method: "POST",
        url: format!("{}/responses", config.base_url.trim_end_matches('/')),
        headers: vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("authorization".to_string(), format!("Bearer {}", config.api_key)),
        ],
        body: Value::Object(body),
    }
}

/// A Responses API response. `output` items are kept as raw JSON.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ResponsesResponse {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub output: Vec<Value>,
    #[serde(default)]
    pub usage: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ResponsesResponse {
    fn items<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
        self.output.iter().filter(move |item| item.get("type").and_then(Value::as_str) == Some(kind))
    }

    /// The text of every `message` item (`output_text` parts), joined with newlines.
    pub fn text(&self) -> String {
        let mut parts = Vec::new();
        for item in self.items("message") {
            for part in item.get("content").and_then(Value::as_array).into_iter().flatten() {
                if matches!(part.get("type").and_then(Value::as_str), Some("output_text" | "refusal")) {
                    parts.extend(part.get("text").or_else(|| part.get("refusal")).and_then(Value::as_str));
                }
            }
        }
        parts.join("\n")
    }

    /// The refusal text, when the model declined (a `refusal` part in a `message` item).
    pub fn refusal(&self) -> Option<String> {
        self.items("message")
            .flat_map(|item| item.get("content").and_then(Value::as_array).into_iter().flatten())
            .find(|part| part.get("type").and_then(Value::as_str) == Some("refusal"))
            .map(|part| part.get("refusal").and_then(Value::as_str).unwrap_or("").to_string())
    }

    /// `incomplete_details.reason` (`max_output_tokens`, `content_filter`, ...).
    pub fn incomplete_reason(&self) -> Option<&str> {
        self.extra.get("incomplete_details")?.get("reason")?.as_str()
    }

    /// The normalized stop reason. `failed` responses are errors, not stops; see
    /// [`OpenAiClient`].
    pub fn turn_stop(&self, has_calls: bool) -> TurnStop {
        if has_calls {
            return TurnStop::ToolUse;
        }
        match self.status.as_deref() {
            Some("incomplete") if self.incomplete_reason() == Some("content_filter") => {
                TurnStop::Refusal(Some("content_filter".into()))
            }
            Some("incomplete") => TurnStop::MaxTokens,
            _ if self.refusal().is_some() => TurnStop::Refusal(None),
            Some("completed") | None => TurnStop::EndTurn,
            Some(other) => TurnStop::Other(other.to_string()),
        }
    }

    /// Every tool call the application must answer, in output order.
    pub fn tool_calls(&self) -> std::result::Result<Vec<ToolCall>, AgentError> {
        let mut calls = Vec::new();
        for item in &self.output {
            match item.get("type").and_then(Value::as_str) {
                Some("computer_call") => calls.push(ToolCall::OpenAi(
                    serde_json::from_value(item.clone()).map_err(AgentError::parse("computer_call item"))?,
                )),
                Some("function_call") => calls.push(ToolCall::OpenAiFunction(
                    serde_json::from_value(item.clone()).map_err(AgentError::parse("function_call item"))?,
                )),
                _ => {}
            }
        }
        Ok(calls)
    }

    /// Normalized token usage. OpenAI's `input_tokens` includes cached tokens; they are split
    /// out here.
    pub fn usage(&self) -> Usage {
        let get = |path: &[&str]| -> u64 {
            let mut value = self.usage.as_ref();
            for key in path {
                value = value.and_then(|v| v.get(key));
            }
            value.and_then(Value::as_u64).unwrap_or(0)
        };
        let cached = get(&["input_tokens_details", "cached_tokens"]);
        Usage {
            input_tokens: get(&["input_tokens"]).saturating_sub(cached),
            output_tokens: get(&["output_tokens"]),
            cached_input_tokens: cached,
            cache_write_tokens: 0,
        }
    }
}

/// Parse a non-streaming Responses API body.
pub fn parse_response(body: &str) -> std::result::Result<ResponsesResponse, AgentError> {
    let value: Value = serde_json::from_str(body).map_err(AgentError::parse("Responses response"))?;
    if let Some(error) = value.get("error").filter(|e| !e.is_null()) {
        return Err(AgentError::Api {
            status: 200,
            message: error_message(error).unwrap_or_else(|| error.to_string()),
        });
    }
    serde_json::from_value(value).map_err(AgentError::parse("Responses response"))
}

/// Rebuilds a [`ResponsesResponse`] from streaming events.
#[derive(Debug, Default)]
pub struct StreamAccumulator {
    response: Option<Value>,
    items: Vec<Value>,
    /// Text streamed so far (`response.output_text.delta`), for progress display.
    pub text: String,
}

impl StreamAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply one event. Unknown event types are ignored.
    pub fn push(&mut self, event: &SseEvent) -> std::result::Result<(), AgentError> {
        if event.data.is_empty() || event.data == "[DONE]" {
            return Ok(());
        }
        let data: Value = serde_json::from_str(&event.data).map_err(AgentError::parse("stream event"))?;
        match data.get("type").and_then(Value::as_str).unwrap_or(&event.event) {
            "response.output_text.delta" => {
                self.text.push_str(data.get("delta").and_then(Value::as_str).unwrap_or(""))
            }
            "response.output_item.done" => self.items.extend(data.get("item").cloned()),
            "response.completed" | "response.incomplete" => self.response = data.get("response").cloned(),
            "response.failed" => {
                let message =
                    data.get("response").and_then(error_message).unwrap_or_else(|| "response failed".into());
                return Err(AgentError::Api { status: 200, message });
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

    /// The final response: the one carried by `response.completed`. Fails if the stream ended
    /// without it.
    pub fn finish(self) -> std::result::Result<ResponsesResponse, AgentError> {
        let response = self
            .response
            .ok_or_else(|| AgentError::Protocol("stream ended before response.completed".into()))?;
        let mut parsed: ResponsesResponse =
            serde_json::from_value(response).map_err(AgentError::parse("streamed response"))?;
        if parsed.output.is_empty() {
            parsed.output = self.items;
        }
        Ok(parsed)
    }
}

/// Parse a complete streaming response body.
pub fn parse_stream(body: &str) -> std::result::Result<ResponsesResponse, AgentError> {
    let mut acc = StreamAccumulator::new();
    for event in SseParser::parse_all(body) {
        acc.push(&event)?;
    }
    acc.finish()
}

/// A [`ModelClient`] for the Responses API. The conversation lives server-side and is
/// continued with `previous_response_id`, so each request carries only the new items and the
/// provider's automatic prompt caching applies to the stored prefix.
pub struct OpenAiClient<T: Transport> {
    pub config: OpenAiConfig,
    transport: T,
    previous_response_id: Option<String>,
    retry_hint: Option<std::time::Duration>,
}

impl<T: Transport> OpenAiClient<T> {
    pub fn new(config: OpenAiConfig, transport: T) -> Self {
        Self { config, transport, previous_response_id: None, retry_hint: None }
    }

    /// The id of the last response, i.e. the conversation's current head.
    pub fn previous_response_id(&self) -> Option<&str> {
        self.previous_response_id.as_deref()
    }
}

impl<T: Transport> ModelClient for OpenAiClient<T> {
    fn prepare(&mut self, screen: crate::ImageSize) {
        if let ToolDefinition::ComputerUsePreview { display_width, display_height, .. } =
            &mut self.config.computer_tool
        {
            (*display_width, *display_height) = (screen.width, screen.height);
        }
    }

    fn send(&mut self, input: TurnInput) -> std::result::Result<ModelTurn, AgentError> {
        let input = match input {
            TurnInput::User { text, screenshot } => user_input(&text, screenshot.as_ref().map(|o| &o.image)),
            TurnInput::ToolOutputs(outputs) => {
                let mut items = Vec::with_capacity(outputs.len());
                let mut notes = Vec::new();
                for output in &outputs {
                    match &output.payload {
                        OutputPayload::OpenAi(_) => {
                            items.push(output.to_json());
                            // Computer call outputs have no error field; say it in words.
                            notes.extend(output.error.clone());
                            notes.extend(output.note.clone());
                        }
                        OutputPayload::OpenAiFunction(_) => items.push(output.to_json()),
                        _ => {
                            return Err(AgentError::Protocol(
                                "a non-OpenAI tool output was passed to the OpenAI client".into(),
                            ))
                        }
                    }
                }
                if !notes.is_empty() {
                    items.push(json!({"role": "user", "content": [{"type": "input_text", "text": notes.join("\n")}]}));
                }
                Value::Array(items)
            }
        };
        let request = build_request(&self.config, input, self.previous_response_id.as_deref());
        let response = exchange(&self.transport, &request, &mut self.retry_hint)?;
        let parsed =
            if self.config.stream { parse_stream(&response.body)? } else { parse_response(&response.body)? };
        if parsed.status.as_deref() == Some("failed") {
            let message =
                parsed.extra.get("error").and_then(error_message).unwrap_or_else(|| "response failed".into());
            return Err(AgentError::Api { status: 200, message });
        }
        if parsed.id.is_empty() {
            return Err(AgentError::Protocol("response has no id to continue from".into()));
        }
        let calls = parsed.tool_calls()?;
        self.previous_response_id = Some(parsed.id.clone());
        let stop = parsed.turn_stop(!calls.is_empty());
        Ok(ModelTurn {
            text: parsed.text(),
            calls,
            usage: parsed.usage(),
            stop,
            raw: serde_json::to_value(&parsed).unwrap_or(Value::Null),
        })
    }

    fn retry_after(&self) -> Option<std::time::Duration> {
        self.retry_hint
    }
}
