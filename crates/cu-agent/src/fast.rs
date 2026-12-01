//! "Fast tools": a provider-neutral, accessibility-first tool set any tool-calling model can
//! use, with or without a vendor computer-use tool.
//!
//! Pixel tools cost a screenshot (1–5k tokens) and a round trip per step, and the model still
//! has to ground every click. These four tools work on numbered *marks* — the interactive
//! elements of the frontmost app, read from the accessibility tree — so a model can act on
//! `[7] button "Save"` directly, batch several actions in one call, and get back only what
//! changed:
//!
//! | Tool | Input | Does |
//! | --- | --- | --- |
//! | `observe` | `{delta?}` | lists marks (`[n] role "label"`), or what changed since last time |
//! | `act` | `{actions: [...], observe?}` | runs actions in order (stopping at the first failure), lets the UI settle once, returns one observation |
//! | `find` | `{query}` | marks whose label, value or role contain every word of `query` |
//! | `wait_for` | `{text \| mark \| label \| app \| window \| stable, state?, value?, gone?, timeout_ms?}` | waits until the condition holds (or, with `gone`, stops holding) |
//!
//! Each `act` action has one verb: `click` / `double_click` / `right_click` / `focus` (a mark),
//! `set` (a mark, plus `value`), `type` (text, optionally `into` a mark), `key` (`"cmd+s"`),
//! `scroll` (optional mark, `dy` / `dx` in wheel clicks, positive = down / right), `wait_ms`,
//! `open` (a URL, path or app name). Clicks on elements that support `AXPress` are pressed
//! through accessibility (no mouse movement, works when occluded).
//!
//! # Scripts: a whole flow in one call
//!
//! A model turn costs seconds, so `act` is a small script language rather than a list of
//! clicks on what is already visible:
//!
//! * **Late-bound targets.** Wherever a mark number goes, a *target* may go instead: a label
//!   (`"Save"`) or `{"text": "Save", "role": "button", "timeout_ms": 3000}`. It is looked up
//!   when the step runs — after the screen has settled from the steps before it — and waited
//!   for if it is not there yet, so a script can click through a dialog the model has not
//!   seen. A label that equals the text beats labels that merely contain it; anything still
//!   ambiguous fails with the candidates and their mark numbers; a disabled match is waited
//!   for until it is enabled. With no such element, text found on screen by OCR is clicked.
//! * **Conditions.** Any step may carry `wait_for` (the input of the `wait_for` tool): after
//!   the step's action, the script continues only once the condition holds. A step may also be
//!   a `wait_for` alone. This replaces fixed waits and doubles as the script's assertion.
//! * **Stop at the first failure.** The result names the failed step and carries the UI as
//!   it is at that point, so the model continues from there instead of starting over.
//!
//! ```text
//! {"actions": [
//!   {"key": "cmd+s"},
//!   {"type": "report.pdf", "into": {"role": "textfield"}},
//!   {"click": "Save", "wait_for": {"window": "report.pdf"}}]}
//! ```
//!
//! The vocabulary (`target` as text and role, `wait_for` conditions, stop at the first failed
//! step) is the one `cu-mcp`'s `batch` tool teaches, so a model moves between the two
//! frontends without relearning.
//!
//! The schemas are deliberately small (a few hundred tokens for all four). Declare them with
//! [`anthropic_tools`], [`openai_tools`] or [`gemini_tools`] and route calls to
//! [`FastTools::handle_call`] from [`crate::Agent::handle_custom_tools_with`]:
//!
//! ```
//! use cu_agent::fast::{self, FastTools};
//! use cu_agent::{Executor, ExecutorConfig, Settle};
//! use cu_core::mock::MockComputer;
//! use serde_json::json;
//!
//! let mock = MockComputer::new();
//! let executor = Executor::new(mock.backend(), ExecutorConfig { settle: Settle::None, ..Default::default() });
//! let mut tools = FastTools::new(executor);
//! let seen = tools.handle("observe", &json!({})).unwrap();
//! assert!(seen.text.contains(r#"button "OK""#));
//! let n = tools.marks().iter().find(|m| m.label.as_deref() == Some("OK")).unwrap().index;
//! let done = tools.handle("act", &json!({"actions": [{"click": n}], "observe": "none"})).unwrap();
//! assert!(!done.is_error, "{}", done.text);
//! # let _ = fast::anthropic_tools();
//! ```
//!
//! With the `observe` feature the marks and their text come from `cu-observe` (pruned tree,
//! OCR fusion, stable indices, token budgets, rich deltas); without it a small built-in walker
//! over the accessibility tree is used.

use std::time::{Duration, Instant};

use cu_core::{Action, Element, ElementId, Error, MouseButton, Point, Rect, Result};
use serde_json::{json, Value};

use crate::call::{CustomCall, CustomResult};
use crate::exec::Executor;
use crate::keys::parse_sequence;
use crate::ops::{self, Op};

/// Tool names.
pub const OBSERVE: &str = "observe";
macro_rules! act_description {
    ($save:literal) => {
        concat!(
            "Run a script of UI actions in order, stop at the first failure, then return what changed. Put \
             every step you are sure of in one call. Each action has one verb: \
             click|double_click|right_click|focus: mark; set: mark with value; type: text (into: mark); key: \
             e.g. \"",
            $save,
            "\"; scroll: mark (optional) with dy/dx wheel clicks (+ = down/right); open: URL, file or app. A \
             mark is a number, or a target found when the step runs and waited for: \"Save\" or {text, role}; \
             use it for UI an earlier step opens. Any step may add wait_for (same input as the wait_for tool) \
             to continue only once it holds. Never add fixed waits."
        )
    };
}

/// The `act` tool's description, with the save shortcut of the platform (Ctrl on Windows).
const ACT_DESCRIPTION: &str =
    if cfg!(windows) { act_description!("ctrl+s") } else { act_description!("cmd+s") };

pub const ACT: &str = "act";
pub const FIND: &str = "find";
pub const WAIT_FOR: &str = "wait_for";
/// Every fast tool name.
pub const NAMES: [&str; 4] = [OBSERVE, ACT, FIND, WAIT_FOR];

/// One tool's provider-neutral definition: name, description and JSON Schema of its input.
#[derive(Debug, Clone, PartialEq)]
pub struct FastToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

/// The four tool definitions, schemas tuned for low token cost.
pub fn definitions() -> Vec<FastToolDef> {
    let int = json!({"type": "integer"});
    let string = json!({"type": "string"});
    let target = json!({"type": ["integer", "string", "object"]});
    vec![
        FastToolDef {
            name: OBSERVE,
            description: "List the frontmost app's UI as numbered marks ([n] role \"label\"). Use the numbers with act.",
            parameters: json!({"type": "object", "properties": {
                "delta": {"type": "boolean", "description": "Only what changed since the last observation"}}}),
        },
        FastToolDef {
            name: ACT,
            description: ACT_DESCRIPTION,
            parameters: json!({"type": "object", "properties": {
                "actions": {"type": "array", "items": {"type": "object", "properties": {
                    "click": target, "double_click": target, "right_click": target, "focus": target,
                    "set": target, "value": string, "type": string, "into": target, "key": string,
                    "scroll": target, "dy": {"type": "number"}, "dx": {"type": "number"},
                    "wait_ms": int, "open": string, "wait_for": {"type": "object"}}}},
                "observe": {"type": "string", "enum": ["delta", "full", "none"]}},
                "required": ["actions"]}),
        },
        FastToolDef {
            name: FIND,
            description: "Find marks whose label, value or role contain every word of query.",
            parameters: json!({"type": "object", "properties": {"query": string}, "required": ["query"]}),
        },
        FastToolDef {
            name: WAIT_FOR,
            description: "Wait for one condition instead of guessing a delay, then return the observation: text \
                on screen; mark or label (element, optionally of a role) exists, or has state / value; app or \
                window (title) is frontmost; stable: the screen stopped changing. gone: the opposite.",
            parameters: json!({"type": "object", "properties": {
                "text": string, "mark": int, "label": string, "role": string,
                "state": {"type": "string", "enum": ["exists", "enabled", "disabled", "focused"]},
                "value": string, "app": string, "window": string, "stable": {"type": "boolean"},
                "gone": {"type": "boolean"}, "timeout_ms": int}}),
        },
    ]
}

/// The definitions as Anthropic custom tools.
pub fn anthropic_tools() -> Vec<crate::anthropic::ToolDefinition> {
    definitions()
        .into_iter()
        .map(|d| crate::anthropic::ToolDefinition::custom(d.name, d.description, d.parameters))
        .collect()
}

/// The definitions as OpenAI function tools.
pub fn openai_tools() -> Vec<crate::openai::ToolDefinition> {
    definitions()
        .into_iter()
        .map(|d| crate::openai::ToolDefinition::Function {
            name: d.name.into(),
            description: Some(d.description.into()),
            parameters: d.parameters,
            strict: None,
        })
        .collect()
}

/// The definitions as Gemini Interactions API function tools.
pub fn gemini_tools() -> Vec<Value> {
    definitions()
        .into_iter()
        .map(|d| json!({"type": "function", "name": d.name, "description": d.description, "parameters": d.parameters}))
        .collect()
}

/// An agent on Anthropic's Messages API with the fast tools wired in next to whatever
/// `config` already declares: their definitions are added to `config.extra_tools`, a system
/// prompt that teaches scripted turns is set unless `config` brings its own
/// ([`crate::prompt`]), and calls to them are routed to a [`FastTools`] sharing the agent's
/// backend, settle strategy and interrupt. The task message carries an `observe` of the
/// current UI, so the model can act on marks in its first turn. Start from [`AnthropicConfig::fast`] for a
/// streamed, few-turn setup; set `include_computer_tool = false` to run on the fast tools
/// alone.
///
/// The agent's custom-tool handler is taken: to add tools of your own, install a handler
/// with [`crate::Agent::handle_custom_tools_with`] that tries a [`FastTools`] of yours first.
///
/// [`AnthropicConfig::fast`]: crate::anthropic::AnthropicConfig::fast
pub fn anthropic_agent<T: crate::Transport>(
    mut config: crate::anthropic::AnthropicConfig,
    transport: T,
    executor: Executor,
) -> crate::Agent<crate::anthropic::AnthropicClient<T>> {
    use crate::prompt::{system_prompt, PromptOptions};
    let declared = |name: &str| {
        config.extra_tools.iter().any(|tool| {
            serde_json::to_value(tool).is_ok_and(|v| v.get("name").and_then(Value::as_str) == Some(name))
        })
    };
    let missing: Vec<_> = definitions().into_iter().filter(|d| !declared(d.name)).collect();
    config.extra_tools.extend(
        missing
            .into_iter()
            .map(|d| crate::anthropic::ToolDefinition::custom(d.name, d.description, d.parameters)),
    );
    // Our own computer-only prompt (from `AnthropicConfig::fast`) is upgraded; any other
    // prompt is the caller's and stays.
    let computer_only = system_prompt(&PromptOptions::default());
    if config.system.as_ref().is_none_or(|s| *s == computer_only) {
        config.system = Some(system_prompt(&PromptOptions {
            computer_tool: config.include_computer_tool,
            ..PromptOptions::with_fast_tools()
        }));
    }
    let agent = crate::Agent::new(crate::anthropic::AnthropicClient::new(config, transport), executor);
    // Cloned after the agent took the executor, so the tools stop on the agent's interrupt.
    let tools = std::rc::Rc::new(std::cell::RefCell::new(FastTools::new(agent.executor().clone())));
    let first_look = tools.clone();
    agent
        .handle_custom_tools_with(move |call| {
            tools.borrow_mut().handle_call(call).unwrap_or_else(|| {
                CustomResult::error(format!("Error: no handler is available for tool `{}`.", call.name))
            })
        })
        // The task arrives with the UI already observed, so the first turn can act on marks
        // instead of being spent on an `observe` call.
        .with_task_context(move || {
            let seen = first_look.borrow_mut().handle(OBSERVE, &json!({}))?;
            (!seen.is_error).then(|| format!("The UI right now ({OBSERVE} output):\n{}", seen.text))
        })
}

/// An actionable element as the fast tools see it.
#[derive(Debug, Clone, PartialEq)]
pub struct FastMark {
    /// The number the model uses.
    pub index: u32,
    /// Short role (`button`, `textfield`, ...).
    pub role: String,
    pub label: Option<String>,
    pub value: Option<String>,
    /// Frame in global points.
    pub frame: Option<Rect>,
    /// Where a mouse click lands (the frame's centre).
    pub point: Option<Point>,
    pub id: Option<ElementId>,
    /// Supports `AXPress`.
    pub pressable: bool,
    /// Takes text (fields, text areas, combo boxes).
    pub editable: bool,
}

impl FastMark {
    /// `[n] role "label"` plus a value when there is one.
    pub fn line(&self) -> String {
        let mut line = format!("[{}] {}", self.index, self.role);
        if let Some(label) = self.label.as_deref().filter(|l| !l.is_empty()) {
            line.push_str(&format!(" {:?}", truncate(label, 80)));
        }
        if let Some(value) = self.value.as_deref().filter(|v| !v.is_empty()) {
            line.push_str(&format!(" = {:?}", truncate(value, 60)));
        }
        line
    }

    fn matches(&self, words: &[String]) -> bool {
        let hay = format!(
            "{} {} {}",
            self.role,
            self.label.as_deref().unwrap_or(""),
            self.value.as_deref().unwrap_or("")
        )
        .to_lowercase();
        words.iter().all(|w| hay.contains(w.as_str()))
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Tunables for [`FastTools`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FastOptions {
    /// Most marks listed in one observation.
    pub max_marks: usize,
    /// Approximate token budget for one rendered observation (`cu-observe` only).
    pub token_budget: Option<usize>,
    /// Time between `wait_for` polls.
    pub wait_poll: Duration,
    /// Upper bound on `wait_for` timeouts and `wait_ms` actions.
    pub max_wait: Duration,
    /// Accessibility tree walk limit (built-in observer).
    pub max_nodes: u32,
    /// How long a late-bound target (`{"click": "Save"}`) is waited for when it is not on
    /// screen yet, unless the target says otherwise.
    pub target_timeout: Duration,
}

impl Default for FastOptions {
    fn default() -> Self {
        Self {
            max_marks: 150,
            token_budget: Some(1500),
            wait_poll: Duration::from_millis(150),
            max_wait: Duration::from_secs(15),
            max_nodes: 4000,
            target_timeout: Duration::from_secs(3),
        }
    }
}

/// A snapshot of the screen as marks and text.
struct Snapshot {
    marks: Vec<FastMark>,
    /// Full rendering.
    text: String,
    /// Rendering of what changed since the previous snapshot, when there was one.
    delta: Option<String>,
}

/// Executes fast tool calls. Keep one per conversation: mark numbers refer to its last
/// observation.
pub struct FastTools {
    executor: Executor,
    options: FastOptions,
    marks: Vec<FastMark>,
    text: String,
    #[cfg(feature = "observe")]
    last: Option<cu_observe::Observation>,
}

impl std::fmt::Debug for FastTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FastTools").field("options", &self.options).field("marks", &self.marks.len()).finish()
    }
}

impl FastTools {
    /// Fast tools acting through `executor` (its backend, key options, settle strategy and
    /// interrupt). A clone of the agent's executor shares its backend.
    pub fn new(executor: Executor) -> Self {
        Self {
            executor,
            options: FastOptions::default(),
            marks: Vec::new(),
            text: String::new(),
            #[cfg(feature = "observe")]
            last: None,
        }
    }

    pub fn with_options(mut self, options: FastOptions) -> Self {
        self.options = options;
        self
    }

    /// The marks of the last observation.
    pub fn marks(&self) -> &[FastMark] {
        &self.marks
    }

    /// Whether `name` is one of the fast tools.
    pub fn handles(name: &str) -> bool {
        NAMES.contains(&name)
    }

    /// Handle a custom tool call if it is a fast tool; `None` for any other tool.
    pub fn handle_call(&mut self, call: &CustomCall) -> Option<CustomResult> {
        self.handle(&call.name, &call.input)
    }

    /// Handle a fast tool by name; `None` when `name` is not one. Failures are error results
    /// that still carry the current observation, so the model can replan in the same turn.
    pub fn handle(&mut self, name: &str, input: &Value) -> Option<CustomResult> {
        let result = match name {
            OBSERVE => self.observe(input.get("delta").and_then(Value::as_bool).unwrap_or(false)),
            ACT => self.act(input),
            FIND => self.find(input),
            WAIT_FOR => self.wait_for(input),
            _ => return None,
        };
        Some(result.unwrap_or_else(|e| CustomResult::error(format!("Error: {e}"))))
    }

    fn observe(&mut self, delta: bool) -> Result<CustomResult> {
        let snapshot = self.snapshot()?;
        let text = match (delta, snapshot.delta) {
            (true, Some(d)) => d,
            _ => snapshot.text,
        };
        Ok(CustomResult::ok(text))
    }

    fn act(&mut self, input: &Value) -> Result<CustomResult> {
        let actions = input
            .get("actions")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::InvalidArgument("`act` requires an `actions` array".into()))?;
        let mode = input.get("observe").and_then(Value::as_str).unwrap_or("delta");
        let mut done = 0;
        let mut failure = None;
        self.executor.set_call_name(ACT);
        for (i, action) in actions.iter().enumerate() {
            match self.step(action) {
                Ok(()) => done += 1,
                Err(e) => {
                    failure = Some(format!("action {} ({}) failed: {e}", i + 1, action));
                    break;
                }
            }
        }
        let mut text = match &failure {
            None => format!("ok: {done} action(s) done"),
            Some(why) => format!("{why}; {} action(s) done, {} not run", done, actions.len() - done - 1),
        };
        if mode != "none" || failure.is_some() {
            self.executor.settle();
            if let Some(effect) = self.executor.last_effect().filter(|_| done > 0) {
                text.push_str(". ");
                text.push_str(effect.text());
            }
            let snapshot = self.snapshot()?;
            let body = match (mode, snapshot.delta) {
                // After a failure the model needs the whole picture to replan.
                _ if failure.is_some() => snapshot.text,
                ("full", _) | (_, None) => snapshot.text,
                (_, Some(d)) => d,
            };
            text.push('\n');
            text.push_str(&body);
        }
        Ok(CustomResult { text, is_error: failure.is_some() })
    }

    /// One step of an `act` script: its action, then its `wait_for` condition if it has one.
    fn step(&mut self, action: &Value) -> Result<()> {
        let condition = action.get("wait_for").filter(|v| !v.is_null());
        let has_verb =
            action.as_object().is_some_and(|o| o.iter().any(|(k, v)| k != "wait_for" && !v.is_null()));
        if has_verb || condition.is_none() {
            let ops = self.lower(action)?;
            self.executor.run(&ops)?;
        }
        if let Some(condition) = condition {
            let (met, what, timeout) = self.await_condition(condition)?;
            if !met {
                return Err(Error::Timeout(timeout, what));
            }
        }
        Ok(())
    }

    /// The mark a step refers to: a number from the last observation, or a late-bound target
    /// looked up now.
    fn mark(&mut self, value: &Value, verb: &str) -> Result<FastMark> {
        let number = value
            .as_u64()
            .or_else(|| value.as_str().and_then(|s| s.trim().trim_matches(['[', ']']).parse().ok()));
        if let Some(index) = number {
            return self.marks.iter().find(|m| u64::from(m.index) == index).cloned().ok_or_else(|| {
                Error::NotFound(format!("no mark [{index}] in the last observation; observe again"))
            });
        }
        let want = Wanted::parse(value, self.options.target_timeout, self.options.max_wait)
            .map_err(|e| Error::InvalidArgument(format!("`{verb}` needs a mark number or a target: {e}")))?;
        self.resolve(want)
    }

    /// Find a late-bound target, waiting for it to appear (and to be enabled).
    fn resolve(&mut self, want: Wanted) -> Result<FastMark> {
        // What the earlier steps of the script did must be on screen before looking: the
        // target may be in the dialog they open, or share its label with something they close.
        self.executor.settle();
        let timeout = want.timeout;
        let what = want.what.clone();
        let mut condition = WaitCondition::Target { want, found: None, last: String::new() };
        let met = self.wait_until(&mut condition, false, timeout)?;
        match condition {
            WaitCondition::Target { found: Some(mark), .. } if met => Ok(mark),
            WaitCondition::Target { last, .. } => Err(Error::NotFound(format!(
                "no {what} appeared within {} ms{}",
                timeout.as_millis(),
                if last.is_empty() { String::new() } else { format!(" ({last})") }
            ))),
            _ => Err(Error::NotFound(format!("no {what}"))),
        }
    }

    /// One look for a target: `Ok(Some)` when exactly one element fits and can be acted on,
    /// `Ok(None)` (with the reason in `why`) when it is not there yet, `Err` when the request
    /// is ambiguous and waiting cannot help.
    fn look_for(&mut self, want: &Wanted, why: &mut String) -> Result<Option<FastMark>> {
        self.snapshot()?;
        let scored: Vec<(u8, &FastMark)> =
            self.marks.iter().filter_map(|m| want.score(m).map(|score| (score, m))).collect();
        let best = scored.iter().map(|(score, _)| *score).max();
        let hits: Vec<&FastMark> =
            scored.iter().filter(|(score, _)| Some(*score) == best).map(|(_, m)| *m).collect();
        // Only a partial match among the marks: if a control with exactly this label exists
        // but is disabled (and so is not a mark), it is the one meant. Wait for it.
        if best == Some(1) {
            if let Some(text) = &want.text {
                let options = cu_core::TreeOptions {
                    max_nodes: Some(self.options.max_nodes),
                    visible_only: true,
                    timeout_ms: 1500,
                    ..cu_core::TreeOptions::default()
                };
                let tree = self.executor.backend().accessibility.tree(&options);
                let disabled = tree.is_ok_and(|tree| {
                    tree.root.iter().map(|(e, _)| e).any(|e| {
                        !e.enabled
                            && want.role.as_deref().is_none_or(|role| squash(&e.role) == role)
                            && [&e.title, &e.description].into_iter().flatten().any(|l| normal(l) == *text)
                    })
                });
                if disabled {
                    *why = format!("{} is disabled", want.what);
                    return Ok(None);
                }
            }
        }
        match hits.as_slice() {
            [] => {}
            [mark] => {
                let mark = (*mark).clone();
                // A control that exists but is disabled is usually about to be enabled.
                if let Some(id) = &mark.id {
                    match self.executor.backend().accessibility.element(id) {
                        Ok(element) if !element.enabled => {
                            *why = format!("{} is disabled", mark.line());
                            return Ok(None);
                        }
                        _ => {}
                    }
                }
                return Ok(Some(mark));
            }
            many => {
                let listed: Vec<String> = many.iter().take(8).map(|m| m.line()).collect();
                return Err(Error::InvalidArgument(format!(
                    "{} is ambiguous: {}. Use a mark number, or add a role.",
                    want.what,
                    listed.join("; ")
                )));
            }
        }
        // Nothing in the accessibility tree: text painted on screen can still be clicked.
        if let (Some(text), None) = (&want.text, &want.role) {
            if let Some(point) = self.text_on_screen(text) {
                return Ok(Some(FastMark {
                    index: 0,
                    role: "text".into(),
                    label: Some(text.clone()),
                    value: None,
                    frame: None,
                    point: Some(point),
                    id: None,
                    pressable: false,
                    editable: false,
                }));
            }
        }
        *why = "nothing on screen matches".into();
        Ok(None)
    }

    /// The centre of the one piece of recognised text that equals `text` (or, failing that,
    /// the one that contains it).
    fn text_on_screen(&self, text: &str) -> Option<Point> {
        let backend = self.executor.backend();
        let ocr = backend.ocr.as_ref()?;
        let frame =
            backend.screen.capture(&cu_core::CaptureOptions::target(self.executor.config().target)).ok()?;
        let regions = ocr.recognize(&frame).ok()?;
        let unique = |exact: bool| -> Option<Point> {
            let mut hits = regions.iter().filter(|r| {
                let seen = normal(&r.text);
                if exact {
                    seen == *text
                } else {
                    seen.contains(text)
                }
            });
            let first = hits.next()?;
            hits.next().is_none().then(|| first.bounds.center())
        };
        unique(true).or_else(|| unique(false))
    }

    fn point_of(mark: &FastMark) -> Result<Point> {
        mark.point
            .ok_or_else(|| Error::InvalidArgument(format!("mark [{}] has no on-screen position", mark.index)))
    }

    /// Lower one `act` action to executor ops, resolving any late-bound target it names.
    fn lower(&mut self, action: &Value) -> Result<Vec<Op>> {
        let get = |k: &str| action.get(k).filter(|v| !v.is_null());
        let click = |mark: &FastMark, button: MouseButton, count: u8| -> Result<Vec<Op>> {
            if button == MouseButton::Left && count == 1 && mark.pressable {
                if let Some(id) = &mark.id {
                    return Ok(vec![Op::Act(Action::Press { element: id.clone(), action: None })]);
                }
            }
            Ok(vec![ops::click(Some(Self::point_of(mark)?), button, count, cu_core::Modifiers::NONE)])
        };
        if let Some(v) = get("click") {
            return click(&self.mark(v, "click")?, MouseButton::Left, 1);
        }
        if let Some(v) = get("double_click") {
            return click(&self.mark(v, "double_click")?, MouseButton::Left, 2);
        }
        if let Some(v) = get("right_click") {
            return click(&self.mark(v, "right_click")?, MouseButton::Right, 1);
        }
        if let Some(v) = get("focus") {
            let mark = self.mark(v, "focus")?;
            return match &mark.id {
                Some(id) => Ok(vec![Op::Act(Action::Focus { element: id.clone() })]),
                None => click(&mark, MouseButton::Left, 1),
            };
        }
        if let Some(v) = get("set") {
            let mark = self.mark(v, "set")?;
            let value = get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::InvalidArgument("`set` needs a string `value`".into()))?;
            return match &mark.id {
                Some(id) => Ok(vec![Op::Act(Action::SetValue { element: id.clone(), value: value.into() })]),
                None => {
                    // No element handle: click it, select all, type over.
                    let mut ops = click(&mark, MouseButton::Left, 1)?;
                    ops.push(Op::Act(Action::key(cu_core::KeyChord::new(
                        cu_core::Key::Char('a'),
                        cu_core::Modifiers::CMD,
                    ))));
                    ops.push(Op::Act(Action::type_text(value)));
                    Ok(ops)
                }
            };
        }
        if let Some(text) = get("type") {
            let text = text.as_str().ok_or_else(|| Error::InvalidArgument("`type` needs a string".into()))?;
            let mut ops = Vec::new();
            if let Some(v) = get("into") {
                let mark = self.mark(v, "into")?;
                ops.extend(match &mark.id {
                    Some(id) if mark.editable => vec![Op::Act(Action::Focus { element: id.clone() })],
                    _ => click(&mark, MouseButton::Left, 1)?,
                });
            }
            ops.push(Op::Act(Action::type_text(text)));
            return Ok(ops);
        }
        if let Some(keys) = get("key") {
            let keys = keys.as_str().ok_or_else(|| Error::InvalidArgument("`key` needs a string".into()))?;
            return Ok(ops::press(&parse_sequence(keys, self.executor.config().keys)?, 1));
        }
        if get("scroll").is_some() || get("dy").is_some() || get("dx").is_some() {
            let at = match get("scroll") {
                Some(m) if m.is_u64() || m.is_string() || m.is_object() => {
                    Some(Self::point_of(&self.mark(m, "scroll")?)?)
                }
                _ => None,
            };
            let per = self.executor.config().tuning.scroll_points_per_click;
            let dy = get("dy").and_then(Value::as_f64).unwrap_or(0.0) * per;
            let dx = get("dx").and_then(Value::as_f64).unwrap_or(0.0) * per;
            if dx == 0.0 && dy == 0.0 {
                return Err(Error::InvalidArgument("`scroll` needs a non-zero `dy` or `dx`".into()));
            }
            return Ok(ops::scroll(at, dx, dy, cu_core::Modifiers::NONE));
        }
        if let Some(ms) = get("wait_ms") {
            // `try_from` rather than `from_secs_f64`: a model can send any finite number, and
            // one too large for a `Duration` must not panic.
            let ms = ms.as_f64().unwrap_or(0.0).max(0.0);
            let wait = Duration::try_from_secs_f64(ms / 1000.0).unwrap_or(Duration::MAX);
            return Ok(vec![Op::Sleep(wait.min(self.options.max_wait))]);
        }
        if let Some(target) = get("open") {
            let target =
                target.as_str().ok_or_else(|| Error::InvalidArgument("`open` needs a string".into()))?;
            let is_location = target.contains("://") || target.starts_with('/') || target.starts_with('~');
            return Ok(vec![if is_location { Op::Open(target.into()) } else { Op::Launch(target.into()) }]);
        }
        Err(Error::InvalidArgument(format!("unknown action {action}")))
    }

    fn find(&mut self, input: &Value) -> Result<CustomResult> {
        let query = input
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::InvalidArgument("`find` requires `query`".into()))?;
        if self.marks.is_empty() {
            self.snapshot()?;
        }
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let hits: Vec<String> =
            self.marks.iter().filter(|m| m.matches(&words)).take(10).map(FastMark::line).collect();
        Ok(if hits.is_empty() {
            CustomResult::ok(format!("no mark matches {query:?}"))
        } else {
            CustomResult::ok(hits.join("\n"))
        })
    }

    fn wait_for(&mut self, input: &Value) -> Result<CustomResult> {
        let started = Instant::now();
        let (met, what, timeout) = self.await_condition(input)?;
        let snapshot = self.snapshot()?;
        let ms = if met { started.elapsed() } else { timeout }.as_millis();
        Ok(if met {
            CustomResult::ok(format!("ok after {ms} ms\n{}", snapshot.text))
        } else {
            CustomResult::error(format!("timed out after {ms} ms waiting for {what}\n{}", snapshot.text))
        })
    }

    /// Wait for the condition `input` describes (the `wait_for` tool's input, also accepted on
    /// any `act` step). Returns whether it came to hold, what was waited for, and the timeout.
    fn await_condition(&mut self, input: &Value) -> Result<(bool, String, Duration)> {
        let str_arg = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_string);
        let gone = input.get("gone").and_then(Value::as_bool).unwrap_or(false);
        let stable = input.get("stable").and_then(Value::as_bool).unwrap_or(false);
        let timeout = input
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .map_or(Duration::from_secs(5), Duration::from_millis)
            .min(self.options.max_wait);
        let (text, mut label, app, window, role) =
            (str_arg("text"), str_arg("label"), str_arg("app"), str_arg("window"), str_arg("role"));
        // `element` is what the MCP frontend calls it: a label, or a mark number.
        let mut mark = input.get("mark").filter(|v| !v.is_null());
        match input.get("element").filter(|v| !v.is_null()) {
            Some(v) if v.is_string() && label.is_none() => label = v.as_str().map(str::to_string),
            Some(v) if mark.is_none() => mark = Some(v),
            _ => {}
        }
        let element = label.is_some() || (role.is_some() && mark.is_none());
        let given = [text.is_some(), mark.is_some(), element, app.is_some(), window.is_some(), stable];
        if given.iter().filter(|g| **g).count() != 1 {
            return Err(Error::InvalidArgument(
                "`wait_for` needs exactly one of text, mark, label (and/or role), app, window or stable"
                    .into(),
            ));
        }
        let state = match input.get("state").and_then(Value::as_str) {
            None | Some("exists") => WaitState::Exists,
            Some("enabled") => WaitState::Enabled,
            Some("disabled") => WaitState::Disabled,
            Some("focused") => WaitState::Focused,
            Some(other) => return Err(Error::InvalidArgument(format!("unknown state {other:?}"))),
        };
        let value = str_arg("value").map(|v| v.to_lowercase());
        if stable {
            return Ok((self.wait_stable(timeout)?, "the screen to stop changing".to_string(), timeout));
        }
        let mut condition = if let Some(text) = text {
            WaitCondition::Text(text.to_lowercase())
        } else if let Some(v) = mark {
            let mark = self.mark(v, "mark")?;
            let id = mark.id.clone().ok_or_else(|| {
                Error::InvalidArgument(format!("mark [{}] is not an accessibility element", mark.index))
            })?;
            WaitCondition::Element { id: Some(id), label: None, role: None, state, value }
        } else if element {
            WaitCondition::Element {
                id: None,
                label: label.map(|l| l.to_lowercase()),
                role: role.map(|r| squash(&r)),
                state,
                value,
            }
        } else if let Some(app) = app {
            WaitCondition::App(app)
        } else {
            WaitCondition::Window(window.unwrap_or_default().to_lowercase())
        };
        let what = condition.describe(gone);
        Ok((self.wait_until(&mut condition, gone, timeout)?, what, timeout))
    }

    /// Check `condition` (inverted by `gone`) until it holds or `timeout` passes.
    #[cfg(feature = "wait")]
    fn wait_until(&mut self, condition: &mut WaitCondition, gone: bool, timeout: Duration) -> Result<bool> {
        let waiter = self.executor.waiter();
        let poll = cu_wait::PollPolicy { max: self.options.wait_poll, ..cu_wait::PollPolicy::default() };
        let probe = cu_wait::FnProbe {
            description: condition.describe(gone),
            interest: condition.interest(),
            check: |backend: &cu_core::Backend| -> Result<Option<()>> {
                Ok((condition.holds(self, backend)? != gone).then_some(()))
            },
        };
        match waiter.wait_for(probe, &cu_wait::WaitOptions { timeout, poll }) {
            Ok(_) => Ok(true),
            Err(Error::Timeout(..)) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Check `condition` (inverted by `gone`) every `wait_poll` until it holds or `timeout`
    /// passes.
    #[cfg(not(feature = "wait"))]
    fn wait_until(&mut self, condition: &mut WaitCondition, gone: bool, timeout: Duration) -> Result<bool> {
        let started = Instant::now();
        let mut waited = Duration::ZERO;
        loop {
            let backend = self.executor.backend().clone();
            if condition.holds(self, &backend)? != gone {
                return Ok(true);
            }
            // `waited` counts requested sleeps so an injected no-op sleeper still terminates.
            if waited >= timeout || started.elapsed() >= timeout {
                return Ok(false);
            }
            self.executor.sleep(self.options.wait_poll)?;
            waited += self.options.wait_poll.max(Duration::from_millis(1));
        }
    }

    /// Wait for the screen to stop changing; `false` if it was still changing at `timeout`.
    #[cfg(feature = "wait")]
    fn wait_stable(&mut self, timeout: Duration) -> Result<bool> {
        let options = cu_wait::SettleOptions {
            max_wait: timeout,
            capture: cu_core::CaptureOptions {
                target: self.executor.config().target,
                max_dimension: Some(512),
                show_cursor: false,
                max_age_ms: 0,
            },
            ..cu_wait::SettleOptions::default()
        };
        let report = self.executor.waiter().settle(&options)?;
        match report.outcome {
            cu_wait::SettleOutcome::Cancelled => Err(Error::Cancelled("interrupted".into())),
            outcome => Ok(outcome == cu_wait::SettleOutcome::Stable),
        }
    }

    /// Wait for two captures one poll apart to agree; `false` if they never did by `timeout`.
    #[cfg(not(feature = "wait"))]
    fn wait_stable(&mut self, timeout: Duration) -> Result<bool> {
        let options = cu_core::CaptureOptions {
            target: self.executor.config().target,
            max_dimension: Some(512),
            show_cursor: false,
            max_age_ms: 0,
        };
        let capture = |tools: &Self| tools.executor.backend().screen.capture(&options);
        let started = Instant::now();
        let mut waited = Duration::ZERO;
        let mut last = capture(self)?;
        loop {
            if waited >= timeout || started.elapsed() >= timeout {
                return Ok(false);
            }
            self.executor.sleep(self.options.wait_poll)?;
            waited += self.options.wait_poll.max(Duration::from_millis(1));
            let next = capture(self)?;
            if crate::image::changed_fraction(&last, &next, 64) == 0.0 {
                return Ok(true);
            }
            last = next;
        }
    }

    /// Observe the screen, remember the marks, and render the result (and the change since the
    /// previous observation).
    fn snapshot(&mut self) -> Result<Snapshot> {
        let snapshot = self.take_snapshot()?;
        self.marks = snapshot.marks.clone();
        self.text = snapshot.text.clone();
        Ok(snapshot)
    }

    #[cfg(feature = "observe")]
    fn take_snapshot(&mut self) -> Result<Snapshot> {
        use cu_observe::{observe, Format, Interaction, ObserveOptions, RenderOptions};
        let mut obs = observe(self.executor.backend(), &ObserveOptions::default());
        if let Some(prev) = &self.last {
            obs.stabilize_indices(prev);
        }
        let mut render = RenderOptions::new(Format::Outline);
        render.token_budget = self.options.token_budget;
        render.max_elements = Some(self.options.max_marks);
        let rendered = obs.render(&render);
        let delta = self.last.as_ref().map(|prev| {
            let d = obs.diff(prev);
            if d.is_empty() {
                "no change".to_string()
            } else {
                let text = d.render(&Default::default());
                let tokens = render.estimator.estimate(&text);
                if d.prefer_full(tokens, rendered.tokens, obs.marks.len()) {
                    rendered.text.clone()
                } else {
                    text
                }
            }
        });
        let marks = obs
            .marks
            .iter()
            .map(|m| FastMark {
                index: m.index,
                role: m.role.to_string(),
                label: m.label.clone(),
                value: m.value.clone(),
                frame: m.frame,
                point: m.point,
                id: m.id.clone(),
                pressable: m.pressable,
                editable: m.interaction == Interaction::Edit,
            })
            .collect();
        self.last = Some(obs);
        Ok(Snapshot { marks, text: rendered.text, delta })
    }

    #[cfg(not(feature = "observe"))]
    fn take_snapshot(&mut self) -> Result<Snapshot> {
        let backend = self.executor.backend();
        let tree = backend.accessibility.tree(&cu_core::TreeOptions {
            max_nodes: Some(self.options.max_nodes),
            visible_only: true,
            timeout_ms: 1500,
            ..cu_core::TreeOptions::default()
        })?;
        let mut marks = Vec::new();
        collect(&tree.root, &mut marks, self.options.max_marks);
        let focused = backend.accessibility.focused_element().ok();
        let mut text = format!("app: {}\n", tree.app_name);
        if let Some(f) = &focused {
            let mark = marks.iter().find(|m: &&FastMark| m.id.is_some() && m.id == f.id);
            match mark {
                Some(m) => text.push_str(&format!("focus: [{}]\n", m.index)),
                None => text.push_str(&format!("focus: {}\n", short_role(&f.role))),
            }
        }
        for mark in &marks {
            text.push_str(&mark.line());
            text.push('\n');
        }
        if tree.truncated || marks.len() >= self.options.max_marks {
            text.push_str("(list truncated)\n");
        }
        let delta = (!self.text.is_empty()).then(|| line_delta(&self.text, &text));
        Ok(Snapshot { marks, text, delta })
    }
}

impl Executor {
    /// Sleep through the executor's sleeper, stopping early with [`Error::Cancelled`] when its
    /// interrupt is set.
    pub fn sleep(&self, d: Duration) -> Result<()> {
        self.pause_for(d)
    }
}

/// The element state a `wait_for` on a mark or label waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitState {
    Exists,
    Enabled,
    Disabled,
    Focused,
}

/// One `wait_for` condition (before `gone` inverts it).
enum WaitCondition {
    /// The rendered observation contains this (lower-case) text.
    Text(String),
    /// An element — a known handle, or any element whose title, description or value contains
    /// `label` (and whose role is `role`) — is in `state` (and its value contains `value`).
    Element {
        id: Option<ElementId>,
        label: Option<String>,
        role: Option<String>,
        state: WaitState,
        value: Option<String>,
    },
    /// A late-bound target can be found; `found` holds it once it has been, `last` why not.
    Target { want: Wanted, found: Option<FastMark>, last: String },
    /// The frontmost app's name or bundle id.
    App(String),
    /// The frontmost window's title or app name contains this (lower-case).
    Window(String),
}

impl WaitCondition {
    fn holds(&mut self, tools: &mut FastTools, backend: &cu_core::Backend) -> Result<bool> {
        let absent = |e: &Error| matches!(e, Error::NotFound(_) | Error::StaleElement(_));
        match self {
            WaitCondition::Text(text) => Ok(tools.snapshot()?.text.to_lowercase().contains(text.as_str())),
            WaitCondition::Target { want, found, last } => {
                *found = tools.look_for(want, last)?;
                Ok(found.is_some())
            }
            WaitCondition::Element { id, label, role, state, value } => {
                let ok = |e: &Element| {
                    let state_ok = match state {
                        WaitState::Exists => true,
                        WaitState::Enabled => e.enabled,
                        WaitState::Disabled => !e.enabled,
                        WaitState::Focused => e.focused,
                    };
                    state_ok
                        && value.as_deref().is_none_or(|want| {
                            e.value.as_deref().is_some_and(|v| v.to_lowercase().contains(want))
                        })
                };
                if let Some(id) = id {
                    return match backend.accessibility.element(id) {
                        Ok(e) => Ok(ok(&e)),
                        Err(e) if absent(&e) => Ok(false),
                        Err(e) => Err(e),
                    };
                }
                let tree = match backend.accessibility.tree(&cu_core::TreeOptions {
                    max_nodes: Some(tools.options.max_nodes),
                    visible_only: true,
                    timeout_ms: 1500,
                    ..cu_core::TreeOptions::default()
                }) {
                    Ok(tree) => tree,
                    Err(e) if absent(&e) => return Ok(false),
                    Err(e) => return Err(e),
                };
                let needle = label.as_deref().unwrap_or_default();
                Ok(tree.root.iter().map(|(e, _)| e).any(|e| {
                    role.as_deref().is_none_or(|r| squash(&role_name(&e.role)) == r)
                        && (needle.is_empty()
                            || [&e.title, &e.description, &e.value]
                                .into_iter()
                                .flatten()
                                .any(|s| s.to_lowercase().contains(needle)))
                        && ok(e)
                }))
            }
            WaitCondition::App(app) => match backend.apps.frontmost_app() {
                Ok(a) => Ok(a.name.eq_ignore_ascii_case(app)
                    || a.bundle_id.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(app))),
                Err(e) if absent(&e) => Ok(false),
                Err(e) => Err(e),
            },
            WaitCondition::Window(title) => {
                Ok(backend.apps.windows()?.iter().find(|w| w.layer == 0 && w.on_screen).is_some_and(|w| {
                    w.title.to_lowercase().contains(title.as_str())
                        || w.app_name.to_lowercase().contains(title.as_str())
                }))
            }
        }
    }

    fn describe(&self, gone: bool) -> String {
        let (what, verb) = match self {
            WaitCondition::Text(t) => (format!("{t:?}"), if gone { "to disappear" } else { "to appear" }),
            WaitCondition::Target { want, .. } => (want.what.clone(), "to appear"),
            WaitCondition::Element { id, label, role, state, value } => {
                let what = match (id, label, role) {
                    (Some(id), _, _) => format!("element {id}"),
                    (None, Some(l), Some(r)) => format!("{r} {l:?}"),
                    (None, Some(l), None) => format!("element {l:?}"),
                    (None, None, Some(r)) => format!("a {r}"),
                    (None, None, None) => "an element".into(),
                };
                let verb = match (gone, state) {
                    (true, _) => "to disappear",
                    (false, WaitState::Exists) => "to appear",
                    (false, WaitState::Enabled) => "to be enabled",
                    (false, WaitState::Disabled) => "to be disabled",
                    (false, WaitState::Focused) => "to be focused",
                };
                let what = match value {
                    Some(v) if !gone => format!("{what} (value containing {v:?})"),
                    _ => what,
                };
                (what, verb)
            }
            WaitCondition::App(a) => (a.clone(), if gone { "to leave the front" } else { "to be frontmost" }),
            WaitCondition::Window(t) => {
                (format!("window {t:?}"), if gone { "to leave the front" } else { "to be frontmost" })
            }
        };
        format!("{what} {verb}")
    }

    /// The kinds of change that can make the condition true (event-driven waits).
    #[cfg(feature = "wait")]
    fn interest(&self) -> cu_wait::ChangeKinds {
        use cu_wait::ChangeKinds as K;
        match self {
            WaitCondition::Text(_) | WaitCondition::Target { .. } => K::ACCESSIBILITY,
            WaitCondition::Element { state: WaitState::Focused, .. } => K::ACCESSIBILITY | K::FOCUS,
            WaitCondition::Element { .. } => K::ACCESSIBILITY,
            WaitCondition::App(_) => K::FRONTMOST_APP,
            WaitCondition::Window(_) => K::WINDOWS | K::FRONTMOST_APP,
        }
    }
}

/// A late-bound target as requested: what to look for and for how long.
#[derive(Debug, Clone, PartialEq)]
struct Wanted {
    /// Normalised (see [`normal`]) text of the label.
    text: Option<String>,
    /// Role without case, spaces or underscores (`textfield`).
    role: Option<String>,
    /// The target in the model's own words, for messages: `button "Save"`.
    what: String,
    timeout: Duration,
}

impl Wanted {
    /// `"Save"`, or `{"text": "Save", "role": "button", "timeout_ms": 3000}` (`name` and
    /// `label` are accepted for `text`).
    fn parse(value: &Value, default_timeout: Duration, max: Duration) -> std::result::Result<Self, String> {
        let (text, role, timeout) = match value {
            Value::String(text) => (Some(text.as_str()), None, None),
            Value::Object(spec) => {
                if let Some(key) = spec
                    .keys()
                    .find(|k| !["text", "name", "label", "role", "timeout_ms"].contains(&k.as_str()))
                {
                    return Err(format!("unknown target field `{key}`"));
                }
                (
                    ["text", "name", "label"].iter().find_map(|k| spec.get(*k)).and_then(Value::as_str),
                    spec.get("role").and_then(Value::as_str),
                    spec.get("timeout_ms").and_then(Value::as_u64).map(Duration::from_millis),
                )
            }
            other => return Err(format!("got {other}")),
        };
        let text = text.map(normal).filter(|t| !t.is_empty());
        let role = role.map(squash).filter(|r| !r.is_empty());
        let what = match (&text, &role) {
            (Some(t), Some(r)) => format!("{r} {t:?}"),
            (Some(t), None) => format!("element {t:?}"),
            (None, Some(r)) => r.clone(),
            (None, None) => return Err("a target needs `text` or `role`".into()),
        };
        Ok(Self { text, role, what, timeout: timeout.unwrap_or(default_timeout).min(max) })
    }

    /// How well a mark fits: 2 when its label is the text (or only a role was asked for),
    /// 1 when its label or value contains the text, `None` when it does not fit.
    fn score(&self, mark: &FastMark) -> Option<u8> {
        if self.role.as_deref().is_some_and(|role| squash(&mark.role) != role) {
            return None;
        }
        let Some(text) = &self.text else { return Some(2) };
        let label = mark.label.as_deref().map(normal).unwrap_or_default();
        if label == *text {
            return Some(2);
        }
        let value = mark.value.as_deref().map(normal).unwrap_or_default();
        (label.contains(text.as_str()) || (label.is_empty() && value.contains(text.as_str()))).then_some(1)
    }
}

/// Lower-case and trimmed, without the decorations labels carry: a trailing ellipsis or colon.
fn normal(s: &str) -> String {
    let s = s.trim().to_lowercase();
    s.trim_end_matches(['…', ':']).trim_end_matches("...").trim_end().to_string()
}

/// A role as models and accessibility APIs variously spell it, reduced to one form:
/// `AXTextField`, `text field` and `text_field` are all `textfield`.
fn squash(role: &str) -> String {
    let role = role.trim();
    let role = role.strip_prefix("AX").unwrap_or(role);
    role.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Short lower-case role of an accessibility element (`AXButton` is `button`).
fn role_name(role: &str) -> String {
    role.strip_prefix("AX").unwrap_or(role).to_lowercase()
}

/// Lines added and removed between two renderings (mark numbers ignored when matching), or the
/// new rendering when most of it changed.
#[cfg_attr(feature = "observe", allow(dead_code))]
fn line_delta(before: &str, after: &str) -> String {
    let strip = |line: &str| -> String {
        match line.strip_prefix('[').and_then(|r| r.split_once("] ")) {
            Some((_, rest)) => rest.to_string(),
            None => line.to_string(),
        }
    };
    let old: Vec<String> = before.lines().map(strip).collect();
    let new_lines: Vec<&str> = after.lines().collect();
    let new: Vec<String> = new_lines.iter().map(|l| strip(l)).collect();
    let added: Vec<&str> =
        new_lines.iter().zip(&new).filter(|(_, s)| !old.contains(s)).map(|(l, _)| *l).collect();
    let removed: Vec<&String> = old.iter().filter(|s| !new.contains(s)).collect();
    if added.is_empty() && removed.is_empty() {
        return "no change".into();
    }
    if added.len() + removed.len() > new.len() / 2 + 2 {
        return after.to_string();
    }
    let mut out = String::from("changed:\n");
    for line in added {
        out.push_str("+ ");
        out.push_str(line);
        out.push('\n');
    }
    for line in removed {
        out.push_str("- ");
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[cfg_attr(feature = "observe", allow(dead_code))]
fn short_role(role: &str) -> String {
    role.strip_prefix("AX").unwrap_or(role).to_lowercase()
}

/// Roles the built-in observer marks as interactive even without an advertised action.
#[cfg_attr(feature = "observe", allow(dead_code))]
const INTERACTIVE: [&str; 18] = [
    "AXButton",
    "AXTextField",
    "AXTextArea",
    "AXSearchField",
    "AXSecureTextField",
    "AXCheckBox",
    "AXRadioButton",
    "AXPopUpButton",
    "AXComboBox",
    "AXMenuButton",
    "AXMenuItem",
    "AXMenuBarItem",
    "AXLink",
    "AXSlider",
    "AXIncrementor",
    "AXDisclosureTriangle",
    "AXTab",
    "AXCell",
];

#[cfg_attr(feature = "observe", allow(dead_code))]
fn collect(element: &Element, out: &mut Vec<FastMark>, max: usize) {
    for (e, _) in element.iter() {
        if out.len() >= max {
            return;
        }
        let pressable = e.actions.iter().any(|a| a == "AXPress");
        let editable = matches!(
            e.role.as_str(),
            "AXTextField" | "AXTextArea" | "AXSearchField" | "AXComboBox" | "AXSecureTextField"
        );
        if !(pressable || editable || INTERACTIVE.contains(&e.role.as_str())) || !e.enabled {
            continue;
        }
        let frame = e.frame.filter(|f| !f.is_empty());
        out.push(FastMark {
            index: out.len() as u32 + 1,
            role: short_role(&e.role),
            label: e.title.clone().or_else(|| e.description.clone()).filter(|l| !l.is_empty()),
            // Secure fields never reveal their contents.
            value: e.value.clone().filter(|_| e.role != "AXSecureTextField"),
            frame,
            point: frame.map(|f| f.center()),
            id: e.id.clone(),
            pressable,
            editable,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testutil::*;
    use cu_core::mock::InputEvent;

    fn tools() -> (cu_core::mock::MockComputer, FastTools) {
        let (mock, exec, _) = mock_executor(fast_config());
        (mock, FastTools::new(exec))
    }

    #[test]
    fn schemas_are_small_and_well_formed() {
        let defs = definitions();
        assert_eq!(defs.iter().map(|d| d.name).collect::<Vec<_>>(), NAMES);
        let all = serde_json::to_string(&gemini_tools()).unwrap();
        // About 2,600 characters for all four tools, the script language included: roughly
        // 650 tokens, paid once and then read from the prompt cache.
        assert!(all.len() < 2_800, "{}", all.len());
        for tool in anthropic_tools() {
            let v = serde_json::to_value(tool).unwrap();
            assert_eq!(v["input_schema"]["type"], "object");
        }
        for tool in openai_tools() {
            assert_eq!(serde_json::to_value(tool).unwrap()["type"], "function");
        }
        assert!(FastTools::handles("act") && !FastTools::handles("left_click"));
    }

    #[test]
    fn observe_act_find_and_wait() {
        let (mock, mut tools) = tools();
        let seen = tools.handle(OBSERVE, &json!({})).unwrap();
        assert!(!seen.is_error);
        assert!(seen.text.contains(r#"button "OK""#), "{}", seen.text);
        assert!(seen.text.contains(r#"textfield "Name""#), "{}", seen.text);
        let ok = tools.marks().iter().find(|m| m.label.as_deref() == Some("OK")).unwrap().index;
        let field = tools.marks().iter().find(|m| m.label.as_deref() == Some("Name")).unwrap().index;
        mock.take_events();
        let result = tools
            .handle(
                ACT,
                &json!({"actions": [{"set": field, "value": "Ada"}, {"click": ok}, {"key": "cmd+s"}]}),
            )
            .unwrap();
        assert!(!result.is_error, "{}", result.text);
        assert!(result.text.starts_with("ok: 3 action(s) done"));
        // The field's new value shows up in the delta.
        assert!(result.text.contains("Ada"), "{}", result.text);
        let events = mock.take_events();
        assert_eq!(events[0], InputEvent::SetValue { id: ElementId::new("mock:field"), value: "Ada".into() });
        assert_eq!(
            events[1],
            InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() }
        );
        assert!(matches!(events[2], InputEvent::KeyDown { key: cu_core::Key::Char('s'), .. }));

        let found = tools.handle(FIND, &json!({"query": "ok button"})).unwrap();
        assert_eq!(found.text, format!("[{ok}] button \"OK\""));
        assert!(tools
            .handle(FIND, &json!({"query": "nothing like this"}))
            .unwrap()
            .text
            .starts_with("no mark"));

        let waited = tools.handle(WAIT_FOR, &json!({"text": "ada"})).unwrap();
        assert!(!waited.is_error && waited.text.starts_with("ok after"));
        let timeout = tools.handle(WAIT_FOR, &json!({"text": "never", "timeout_ms": 300})).unwrap();
        assert!(timeout.is_error && timeout.text.contains("timed out"));
        assert!(tools.handle("left_click", &json!({})).is_none());
    }

    #[test]
    fn act_stops_at_the_first_failure_and_still_observes() {
        let (mock, mut tools) = tools();
        tools.handle(OBSERVE, &json!({})).unwrap();
        mock.take_events();
        let result = tools
            .handle(
                ACT,
                &json!({"actions": [{"type": "hi"}, {"click": 99}, {"type": "never"}], "observe": "none"}),
            )
            .unwrap();
        assert!(result.is_error);
        assert!(result.text.contains("action 2"), "{}", result.text);
        assert!(result.text.contains("no mark [99]"), "{}", result.text);
        assert!(result.text.contains("1 action(s) done, 1 not run"), "{}", result.text);
        // The observation is included so the model can replan.
        assert!(result.text.contains("button"), "{}", result.text);
        assert_eq!(mock.take_events(), [InputEvent::TypeText("hi".into())]);
        let bad = tools.handle(ACT, &json!({"actions": [{"fly": 1}]})).unwrap();
        assert!(bad.is_error && bad.text.contains("unknown action"));
        assert!(tools.handle(ACT, &json!({})).unwrap().is_error);
    }

    #[test]
    fn scroll_open_type_into_and_mouse_fallbacks() {
        let (mock, mut tools) = tools();
        tools.handle(OBSERVE, &json!({})).unwrap();
        let field = tools.marks().iter().find(|m| m.editable).unwrap().clone();
        mock.take_events();
        let result = tools
            .handle(
                ACT,
                &json!({"actions": [
                    {"type": "x", "into": field.index},
                    {"scroll": field.index, "dy": 2},
                    {"double_click": field.index},
                    {"open": "https://example.com"},
                    {"open": "MockApp"},
                    {"wait_ms": 50}],
                    "observe": "none"}),
            )
            .unwrap();
        assert!(!result.is_error, "{}", result.text);
        let events = mock.take_events();
        assert_eq!(events[0], InputEvent::Focus(ElementId::new("mock:field")));
        assert_eq!(events[1], InputEvent::TypeText("x".into()));
        let p = field.point.unwrap();
        assert_eq!(events[2], InputEvent::Scroll { at: Some(p), dx: 0.0, dy: 200.0 });
        assert!(events.contains(&InputEvent::Open("https://example.com".into())));
        assert!(events.contains(&InputEvent::Launch("MockApp".into())));
    }

    #[test]
    fn absurd_waits_are_capped_not_a_panic() {
        let (_mock, mut tools) = tools();
        let max = tools.options.max_wait;
        for ms in [json!(1e300), json!(f64::MAX), json!(u64::MAX), json!(-5)] {
            let ops = tools.lower(&json!({ "wait_ms": ms })).unwrap();
            let [Op::Sleep(d)] = ops.as_slice() else { panic!("expected a sleep for {ms}") };
            assert!(*d <= max, "{ms}: {d:?}");
        }
    }

    #[test]
    fn deltas_ignore_renumbering() {
        assert_eq!(line_delta("[1] button \"A\"\n", "[1] button \"A\"\n"), "no change");
        let before = "app: X\n[1] button \"A\"\n[2] button \"B\"\n[3] button \"C\"\n[4] button \"D\"\n";
        let after = "app: X\n[1] button \"A\"\n[2] button \"C\"\n[3] button \"D\"\n[4] button \"E\"\n";
        assert_eq!(line_delta(before, after), "changed:\n+ [4] button \"E\"\n- button \"B\"\n");
    }
}
