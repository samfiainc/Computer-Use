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
    vec![
        FastToolDef {
            name: OBSERVE,
            description: "List the frontmost app's UI as numbered marks ([n] role \"label\"). Use the numbers with act.",
            parameters: json!({"type": "object", "properties": {
                "delta": {"type": "boolean", "description": "Only what changed since the last observation"}}}),
        },
        FastToolDef {
            name: ACT,
            description: "Run UI actions in order, stop at the first failure, then return what changed. \
                Each action has one verb: click|double_click|right_click|focus: mark; set: mark with value; \
                type: text (into: mark); key: e.g. \"cmd+s\"; scroll: mark (optional) with dy/dx wheel clicks \
                (+ = down/right); wait_ms; open: URL, file or app.",
            parameters: json!({"type": "object", "properties": {
                "actions": {"type": "array", "items": {"type": "object", "properties": {
                    "click": int, "double_click": int, "right_click": int, "focus": int,
                    "set": int, "value": string, "type": string, "into": int, "key": string,
                    "scroll": int, "dy": {"type": "number"}, "dx": {"type": "number"},
                    "wait_ms": int, "open": string}}},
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
                on screen; mark or label (element) exists, or has state / value; app or window (title) is \
                frontmost; stable: the screen stopped changing. gone: the opposite.",
            parameters: json!({"type": "object", "properties": {
                "text": string, "mark": int, "label": string,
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
}

impl Default for FastOptions {
    fn default() -> Self {
        Self {
            max_marks: 150,
            token_budget: Some(1500),
            wait_poll: Duration::from_millis(150),
            max_wait: Duration::from_secs(15),
            max_nodes: 4000,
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
            match self.lower(action).and_then(|ops| self.executor.run(&ops)) {
                Ok(_) => done += 1,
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

    fn mark(&self, value: &Value, verb: &str) -> Result<&FastMark> {
        let index = value
            .as_u64()
            .or_else(|| value.as_str().and_then(|s| s.trim().trim_matches(['[', ']']).parse().ok()))
            .ok_or_else(|| Error::InvalidArgument(format!("`{verb}` needs a mark number, got {value}")))?;
        self.marks.iter().find(|m| u64::from(m.index) == index).ok_or_else(|| {
            Error::NotFound(format!("no mark [{index}] in the last observation; observe again"))
        })
    }

    fn point_of(mark: &FastMark) -> Result<Point> {
        mark.point
            .ok_or_else(|| Error::InvalidArgument(format!("mark [{}] has no on-screen position", mark.index)))
    }

    /// Lower one `act` action to executor ops.
    fn lower(&self, action: &Value) -> Result<Vec<Op>> {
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
            return click(self.mark(v, "click")?, MouseButton::Left, 1);
        }
        if let Some(v) = get("double_click") {
            return click(self.mark(v, "double_click")?, MouseButton::Left, 2);
        }
        if let Some(v) = get("right_click") {
            return click(self.mark(v, "right_click")?, MouseButton::Right, 1);
        }
        if let Some(v) = get("focus") {
            let mark = self.mark(v, "focus")?;
            return match &mark.id {
                Some(id) => Ok(vec![Op::Act(Action::Focus { element: id.clone() })]),
                None => click(mark, MouseButton::Left, 1),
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
                    let mut ops = click(mark, MouseButton::Left, 1)?;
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
                    _ => click(mark, MouseButton::Left, 1)?,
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
                Some(m) if m.is_u64() || m.is_string() => Some(Self::point_of(self.mark(m, "scroll")?)?),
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
            let ms = ms.as_f64().unwrap_or(0.0).max(0.0);
            return Ok(vec![Op::Sleep(Duration::from_secs_f64(ms / 1000.0).min(self.options.max_wait))]);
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
        let str_arg = |k: &str| input.get(k).and_then(Value::as_str).map(str::to_string);
        let gone = input.get("gone").and_then(Value::as_bool).unwrap_or(false);
        let stable = input.get("stable").and_then(Value::as_bool).unwrap_or(false);
        let timeout = input
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .map_or(Duration::from_secs(5), Duration::from_millis)
            .min(self.options.max_wait);
        let (text, label, app, window) =
            (str_arg("text"), str_arg("label"), str_arg("app"), str_arg("window"));
        let mark = input.get("mark").filter(|v| !v.is_null());
        let given =
            [text.is_some(), mark.is_some(), label.is_some(), app.is_some(), window.is_some(), stable];
        if given.iter().filter(|g| **g).count() != 1 {
            return Err(Error::InvalidArgument(
                "`wait_for` needs exactly one of text, mark, label, app, window or stable".into(),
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
        let started = Instant::now();
        let (met, what) = if stable {
            (self.wait_stable(timeout)?, "the screen to stop changing".to_string())
        } else {
            let mut condition = if let Some(text) = text {
                WaitCondition::Text(text.to_lowercase())
            } else if let Some(v) = mark {
                let mark = self.mark(v, "mark")?;
                let id = mark.id.clone().ok_or_else(|| {
                    Error::InvalidArgument(format!("mark [{}] is not an accessibility element", mark.index))
                })?;
                WaitCondition::Element { id: Some(id), label: None, state, value }
            } else if let Some(label) = label {
                WaitCondition::Element { id: None, label: Some(label.to_lowercase()), state, value }
            } else if let Some(app) = app {
                WaitCondition::App(app)
            } else {
                WaitCondition::Window(window.unwrap_or_default().to_lowercase())
            };
            let what = condition.describe(gone);
            (self.wait_until(&mut condition, gone, timeout)?, what)
        };
        let snapshot = self.snapshot()?;
        let ms = if met { started.elapsed() } else { timeout }.as_millis();
        Ok(if met {
            CustomResult::ok(format!("ok after {ms} ms\n{}", snapshot.text))
        } else {
            CustomResult::error(format!("timed out after {ms} ms waiting for {what}\n{}", snapshot.text))
        })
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
    /// `label` — is in `state` (and its value contains `value`).
    Element { id: Option<ElementId>, label: Option<String>, state: WaitState, value: Option<String> },
    /// The frontmost app's name or bundle id.
    App(String),
    /// The frontmost window's title or app name contains this (lower-case).
    Window(String),
}

impl WaitCondition {
    fn holds(&self, tools: &mut FastTools, backend: &cu_core::Backend) -> Result<bool> {
        let absent = |e: &Error| matches!(e, Error::NotFound(_) | Error::StaleElement(_));
        match self {
            WaitCondition::Text(text) => Ok(tools.snapshot()?.text.to_lowercase().contains(text.as_str())),
            WaitCondition::Element { id, label, state, value } => {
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
                    [&e.title, &e.description, &e.value]
                        .into_iter()
                        .flatten()
                        .any(|s| s.to_lowercase().contains(needle))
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
            WaitCondition::Element { id, label, state, value } => {
                let what = match (id, label) {
                    (Some(id), _) => format!("element {id}"),
                    (None, Some(l)) => format!("element {l:?}"),
                    (None, None) => "an element".into(),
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
            WaitCondition::Text(_) => K::ACCESSIBILITY,
            WaitCondition::Element { state: WaitState::Focused, .. } => K::ACCESSIBILITY | K::FOCUS,
            WaitCondition::Element { .. } => K::ACCESSIBILITY,
            WaitCondition::App(_) => K::FRONTMOST_APP,
            WaitCondition::Window(_) => K::WINDOWS | K::FRONTMOST_APP,
        }
    }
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
        // About 1,700 characters for all four tools: roughly 450 tokens.
        assert!(all.len() < 2_200, "{}", all.len());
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
    fn deltas_ignore_renumbering() {
        assert_eq!(line_delta("[1] button \"A\"\n", "[1] button \"A\"\n"), "no change");
        let before = "app: X\n[1] button \"A\"\n[2] button \"B\"\n[3] button \"C\"\n[4] button \"D\"\n";
        let after = "app: X\n[1] button \"A\"\n[2] button \"C\"\n[3] button \"D\"\n[4] button \"E\"\n";
        assert_eq!(line_delta(before, after), "changed:\n+ [4] button \"E\"\n- button \"B\"\n");
    }
}
