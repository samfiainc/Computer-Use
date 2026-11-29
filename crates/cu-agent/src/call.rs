//! Provider-neutral wrappers around tool calls and their results, so the agent loop and
//! [`Executor`] can handle any provider's turn without knowing its wire format.

use serde_json::Value;

use crate::exec::{Executor, Observation};
use crate::{anthropic, gemini, openai};

/// A tool call from a model, in its provider's own shape.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolCall {
    /// An Anthropic `tool_use` block (computer member, legacy `computer`, or any other tool).
    Anthropic(anthropic::ToolUse),
    /// An OpenAI `computer_call` item carrying a batch of actions.
    OpenAi(openai::ComputerCall),
    /// An OpenAI `function_call` item (a tool you defined).
    OpenAiFunction(openai::FunctionCall),
    /// A Gemini `function_call` step (predefined computer function or one you defined).
    Gemini(gemini::FunctionCall),
}

/// Something the provider wants a human to confirm before the call runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyPrompt {
    pub code: Option<String>,
    pub message: String,
}

/// A call to a tool that is not computer use, for the application to handle.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

/// What a custom tool handler returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomResult {
    pub text: String,
    pub is_error: bool,
}

impl CustomResult {
    pub fn ok(text: impl Into<String>) -> Self {
        Self { text: text.into(), is_error: false }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self { text: text.into(), is_error: true }
    }
}

impl ToolCall {
    /// The identifier results are matched by.
    pub fn id(&self) -> &str {
        match self {
            ToolCall::Anthropic(c) => &c.id,
            ToolCall::OpenAi(c) => &c.call_id,
            ToolCall::OpenAiFunction(c) => &c.call_id,
            ToolCall::Gemini(c) => c.id.as_deref().unwrap_or(""),
        }
    }

    /// A short label for logs and approval prompts (`left_click`, `computer_call`, ...).
    pub fn name(&self) -> String {
        match self {
            ToolCall::Anthropic(c) => match c.computer_action_name() {
                Some(action) => action.to_string(),
                None => c.name.clone(),
            },
            ToolCall::OpenAi(c) => {
                let kinds: Vec<String> = c
                    .raw_actions()
                    .iter()
                    .filter_map(|a| a.get("type").and_then(Value::as_str))
                    .map(String::from)
                    .collect();
                if kinds.is_empty() {
                    "computer_call".to_string()
                } else {
                    kinds.join("+")
                }
            }
            ToolCall::OpenAiFunction(c) => c.name.clone(),
            ToolCall::Gemini(c) => c.name.clone(),
        }
    }

    /// The call's arguments as JSON, for logs and approval prompts.
    pub fn input(&self) -> Value {
        match self {
            ToolCall::Anthropic(c) => c.input.clone(),
            ToolCall::OpenAi(c) => Value::Array(c.raw_actions()),
            ToolCall::OpenAiFunction(c) => c.arguments_json(),
            ToolCall::Gemini(c) => Value::Object(c.arguments.clone()),
        }
    }

    /// True when the executor handles this call; false when it belongs to the application.
    pub fn is_computer(&self) -> bool {
        match self {
            ToolCall::Anthropic(c) => c.is_computer(),
            ToolCall::OpenAi(_) => true,
            ToolCall::OpenAiFunction(_) => false,
            ToolCall::Gemini(c) => c.is_predefined(),
        }
    }

    /// The call as a [`CustomCall`], when it is not a computer call.
    pub fn custom(&self) -> Option<CustomCall> {
        if self.is_computer() {
            return None;
        }
        Some(CustomCall { id: self.id().to_string(), name: self.name(), input: self.input() })
    }

    /// Confirmations the provider attached to this call. Non-empty means: ask a human, and
    /// only execute (with `safety_acknowledged = true`) if they agree.
    pub fn safety_prompts(&self) -> Vec<SafetyPrompt> {
        match self {
            ToolCall::OpenAi(c) => c
                .pending_safety_checks
                .iter()
                .map(|s| SafetyPrompt {
                    code: s.code.clone(),
                    message: s.message.clone().unwrap_or_default(),
                })
                .collect(),
            ToolCall::Gemini(c) => c
                .safety_decision()
                .filter(|d| d.requires_confirmation())
                .map(|d| SafetyPrompt { code: Some(d.decision), message: d.explanation.unwrap_or_default() })
                .into_iter()
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Shape a custom tool handler's result for this call's provider.
    pub fn custom_output(&self, result: CustomResult) -> ToolOutput {
        let payload = match self {
            ToolCall::Anthropic(c) => {
                OutputPayload::Anthropic(anthropic::ToolResult::text(c, &result.text, result.is_error))
            }
            ToolCall::OpenAi(c) => {
                // Not reachable through `custom()`; answer in the only shape the API accepts.
                OutputPayload::OpenAiFunction(openai::FunctionCallOutput::new(&c.call_id, &result.text))
            }
            ToolCall::OpenAiFunction(c) => {
                OutputPayload::OpenAiFunction(openai::FunctionCallOutput::new(&c.call_id, &result.text))
            }
            ToolCall::Gemini(c) => {
                OutputPayload::Gemini(gemini::FunctionResult::text(c, &result.text, result.is_error))
            }
        };
        ToolOutput { payload, error: result.is_error.then_some(result.text), observation: None, note: None }
    }
}

/// A tool result in its provider's wire shape.
#[derive(Debug, Clone, PartialEq)]
pub enum OutputPayload {
    Anthropic(anthropic::ToolResult),
    OpenAi(openai::ComputerCallOutput),
    OpenAiFunction(openai::FunctionCallOutput),
    Gemini(gemini::FunctionResult),
}

/// The result of handling one [`ToolCall`].
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    /// What to send back to the model.
    pub payload: OutputPayload,
    /// Set when the call failed or was not run. Already reflected in `payload` for providers
    /// that have an error shape; OpenAI computer calls have none, so its client sends this as
    /// an extra message.
    pub error: Option<String>,
    /// The screenshot embedded in `payload`, if any.
    pub observation: Option<Observation>,
    /// Text for the model that has no place in `payload` (OpenAI computer call outputs carry
    /// only a screenshot); the OpenAI client sends it after the outputs, like `error`.
    pub note: Option<String>,
}

impl ToolOutput {
    pub fn is_error(&self) -> bool {
        self.error.is_some()
    }

    /// Add a note for the model to this result: a text block (Anthropic), a `note` field
    /// (Gemini, custom-function results), or — OpenAI computer call outputs have no text
    /// field — a line in the user message the OpenAI client sends after the outputs.
    pub fn add_note(&mut self, note: &str) {
        match &mut self.payload {
            OutputPayload::Anthropic(r) => r.push_blocks(vec![anthropic::ResultBlock::text(note)]),
            OutputPayload::Gemini(r) => r.set_field("note", serde_json::json!(note)),
            OutputPayload::OpenAiFunction(r) => {
                r.output.push_str("\n");
                r.output.push_str(note);
            }
            OutputPayload::OpenAi(_) => match &mut self.error {
                Some(error) => {
                    error.push('\n');
                    error.push_str(note);
                }
                None => self.note = Some(note.to_string()),
            },
        }
    }

    /// The payload as the JSON object the provider expects.
    pub fn to_json(&self) -> Value {
        let value = match &self.payload {
            OutputPayload::Anthropic(r) => serde_json::to_value(r),
            OutputPayload::OpenAi(r) => serde_json::to_value(r),
            OutputPayload::OpenAiFunction(r) => serde_json::to_value(r),
            OutputPayload::Gemini(r) => serde_json::to_value(r),
        };
        // These are plain structs of strings, numbers and maps; serialization cannot fail.
        value.unwrap_or(Value::Null)
    }
}

/// Text sent for calls skipped because an earlier one in the same turn failed, for providers
/// that do not prescribe one. (Anthropic prescribes [`anthropic::HALT_TEXT`].)
pub const SKIPPED_TEXT: &str = "Not executed: an earlier action in this turn failed.";

impl Executor {
    /// Execute one computer tool call and shape the result for its provider. Failures become
    /// error results, never `Err`: the model is expected to read them and replan.
    ///
    /// `safety_acknowledged` must be true only if a human approved every entry of
    /// [`ToolCall::safety_prompts`]; calls with prompts are refused otherwise.
    pub fn execute(&mut self, call: &ToolCall, safety_acknowledged: bool) -> ToolOutput {
        if !safety_acknowledged && !call.safety_prompts().is_empty() {
            return self
                .decline(call, "Not executed: this action requires user confirmation, which was not given.");
        }
        match call {
            ToolCall::Anthropic(c) if c.is_computer() => self.execute_anthropic(c),
            ToolCall::OpenAi(c) => self.execute_openai(c, safety_acknowledged),
            ToolCall::Gemini(c) if c.is_predefined() => self.execute_gemini(c, safety_acknowledged),
            other => other.custom_output(CustomResult::error(format!(
                "Error: no handler is available for tool `{}`.",
                other.name()
            ))),
        }
    }

    /// Answer a call without running it (denied by the user, or skipped after a failure).
    pub fn decline(&mut self, call: &ToolCall, reason: &str) -> ToolOutput {
        match call {
            ToolCall::OpenAi(c) => self.decline_openai(c, reason),
            ToolCall::Gemini(c) if c.is_predefined() => self.decline_gemini(c, reason),
            other => other.custom_output(CustomResult::error(reason)),
        }
    }

    /// Answer a call that was skipped because an earlier call in the turn failed.
    pub fn skip(&mut self, call: &ToolCall) -> ToolOutput {
        let text = match call {
            ToolCall::Anthropic(c) if c.is_computer() => anthropic::HALT_TEXT,
            _ => SKIPPED_TEXT,
        };
        self.decline(call, text)
    }

    /// Call once after a turn's calls have all been answered (it also ends a turn started with
    /// [`begin_turn`](Executor::begin_turn)).
    ///
    /// * OpenAI and Gemini results built during the turn without a screenshot get one, taken
    ///   once now and shared by all of them.
    /// * For Anthropic, attaches a fresh screenshot to the last computer result when the turn
    ///   did not end with one and nothing failed (see
    ///   [`crate::ExecutorConfig::screenshot_after_actions`]).
    pub fn finish_turn(&mut self, outputs: &mut [ToolOutput]) {
        self.batching = false;
        let pending = std::mem::take(&mut self.pending_screenshots);
        if !pending.is_empty() {
            self.fill_pending(outputs, &pending);
            return;
        }
        if !self.config.screenshot_after_actions || outputs.iter().any(ToolOutput::is_error) {
            return;
        }
        let Some(last) = outputs
            .iter_mut()
            .rev()
            .find(|o| matches!(&o.payload, OutputPayload::Anthropic(r) if r.is_computer()))
        else {
            return;
        };
        if last.observation.is_some() && !self.is_dirty() {
            return;
        }
        if let (Ok(observation), OutputPayload::Anthropic(result)) = (self.observe(), &mut last.payload) {
            result.push_blocks(anthropic::screenshot_blocks(&observation, &self.config));
            last.observation = Some(observation);
        }
    }

    fn fill_pending(&mut self, outputs: &mut [ToolOutput], pending: &[String]) {
        let observed = self.observe();
        let skip_unchanged = self.config.skip_unchanged;
        let is_pending = |o: &ToolOutput| match &o.payload {
            OutputPayload::OpenAi(r) => pending.contains(&r.call_id),
            OutputPayload::Gemini(r) => pending.contains(&r.call_id) && !r.has_image(),
            _ => false,
        };
        let last = outputs.iter().rposition(is_pending);
        for (i, output) in outputs.iter_mut().enumerate() {
            if !is_pending(output) {
                continue;
            }
            match (&observed, &mut output.payload) {
                (Ok(obs), OutputPayload::OpenAi(r)) => r.set_screenshot(&obs.image),
                (Ok(obs), OutputPayload::Gemini(r)) => r.attach_screenshot(obs, skip_unchanged),
                (Err(e), payload) => {
                    let text = format!("could not capture the screen: {e}");
                    match payload {
                        OutputPayload::OpenAi(r) => r.set_screenshot(&openai::placeholder_image()),
                        OutputPayload::Gemini(r) => {
                            r.set_field("error", serde_json::json!(text));
                            r.is_error = Some(true);
                        }
                        _ => {}
                    }
                    output.error.get_or_insert(text);
                }
                _ => {}
            }
            if Some(i) == last {
                output.observation = observed.as_ref().ok().cloned();
            }
        }
    }

    /// Execute a whole turn's calls in order, stopping at the first failure and answering the
    /// rest as skipped, then [`finish_turn`](Self::finish_turn). Calls with safety prompts are
    /// refused; use the agent loop (or [`execute`](Self::execute)) to approve them.
    pub fn execute_batch(&mut self, calls: &[ToolCall]) -> Vec<ToolOutput> {
        self.begin_turn();
        let mut outputs = Vec::with_capacity(calls.len());
        let mut failed = false;
        for call in calls {
            let output = if failed { self.skip(call) } else { self.execute(call, false) };
            failed |= output.is_error();
            outputs.push(output);
        }
        self.finish_turn(&mut outputs);
        outputs
    }
}
