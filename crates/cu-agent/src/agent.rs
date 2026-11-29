//! A provider-agnostic agent loop: ask the model, run the tool calls it returns, send the
//! results back, repeat — with limits, interruption, approvals and per-step hooks.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::call::{CustomCall, CustomResult, SafetyPrompt, ToolCall, ToolOutput};
use crate::exec::{Executor, Observation};
use crate::scale::ImageSize;
use crate::transport::{AgentError, Usage};

/// What to send the model at the start of a turn.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnInput {
    /// A user message: the task (or a follow-up), optionally with the current screen.
    User { text: String, screenshot: Option<Observation> },
    /// The results of the previous turn's tool calls, one per call, in call order.
    ToolOutputs(Vec<ToolOutput>),
}

/// Why the model stopped generating.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnStop {
    /// It wants tool results.
    ToolUse,
    /// It is done.
    EndTurn,
    /// It ran out of output tokens (or context) mid-turn.
    MaxTokens,
    /// A safety system declined the request; carries the category when the provider gives one.
    Refusal(Option<String>),
    /// A provider-specific reason this crate does not interpret.
    Other(String),
}

/// One model turn, normalized.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelTurn {
    /// Assistant text in this turn (may be empty when it only called tools).
    pub text: String,
    /// Tool calls to answer, in the order they must run.
    pub calls: Vec<ToolCall>,
    pub usage: Usage,
    pub stop: TurnStop,
    /// The provider's response, for logging and anything this crate does not model.
    pub raw: Value,
}

/// A conversation with a model that has the computer-use tool configured. Implementations own
/// whatever state continuing the conversation needs (message history, or a server-side
/// conversation id), so the loop only ever sends the new input.
pub trait ModelClient {
    /// Called once before the first request with the pixel size of the screenshots the model
    /// will receive (tool definitions that declare a display size need it).
    fn prepare(&mut self, _screen: ImageSize) {}

    /// Send this turn's input and return the model's reply.
    ///
    /// When it fails, the client must be left as if it had not been called, so the loop can
    /// retry with the same input.
    fn send(&mut self, input: TurnInput) -> Result<ModelTurn, AgentError>;

    /// How long the server asked to wait before retrying the last failed [`send`](Self::send)
    /// (a `Retry-After` header or equivalent), if it said.
    fn retry_after(&self) -> Option<Duration> {
        None
    }
}

impl<C: ModelClient + ?Sized> ModelClient for Box<C> {
    fn prepare(&mut self, screen: ImageSize) {
        (**self).prepare(screen);
    }

    fn send(&mut self, input: TurnInput) -> Result<ModelTurn, AgentError> {
        (**self).send(input)
    }

    fn retry_after(&self) -> Option<Duration> {
        (**self).retry_after()
    }
}

/// Hard limits on a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Maximum model requests.
    pub max_steps: u32,
    /// Stop once the tokens processed across all requests (input, output and cached) reach
    /// this. Checked between requests, so the last request can overshoot.
    pub max_total_tokens: Option<u64>,
    /// Stop once this much wall-clock time has passed. Checked between requests.
    pub max_duration: Option<Duration>,
    /// Retries for retryable failures (HTTP 429/5xx, transport errors) per request.
    pub max_retries: u32,
    /// Pause before the first retry; doubles each time.
    pub retry_backoff: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_steps: 50,
            max_total_tokens: None,
            max_duration: None,
            max_retries: 2,
            retry_backoff: Duration::from_secs(2),
        }
    }
}

/// An approval hook's verdict on one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Run it.
    Allow,
    /// Do not run it; tell the model why and let it continue.
    Deny(String),
    /// Do not run it and end the run.
    Stop,
}

/// Why a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    /// The model finished without asking for more tool calls.
    Completed,
    MaxSteps,
    TokenBudget,
    TimeLimit,
    /// The interrupt flag was set.
    Interrupted,
    /// The model's output was cut off by its token limit.
    MaxTokens,
    /// A provider safety system declined the request.
    Refused(Option<String>),
    /// The `stop_when` predicate returned true.
    StopCondition,
    /// An approval hook returned [`Decision::Stop`].
    ApprovalStopped,
    /// The provider asked for human confirmation and it was not given.
    SafetyDeclined,
}

/// The result of [`Agent::run`].
#[derive(Debug, Clone, PartialEq)]
pub struct RunOutcome {
    pub stop: StopReason,
    /// The last non-empty assistant text.
    pub final_text: String,
    /// Model requests made.
    pub steps: u32,
    /// Token usage summed over every request.
    pub usage: Usage,
}

/// Passed to the per-step hook after a turn's tool calls have run.
#[derive(Debug)]
pub struct StepEvent<'a> {
    /// 1-based index of the model request.
    pub step: u32,
    pub turn: &'a ModelTurn,
    /// Results for `turn.calls`, in the same order (empty when the turn made no calls).
    pub outputs: &'a [ToolOutput],
    /// Cumulative usage including this turn.
    pub usage: Usage,
}

type StepHook = Box<dyn FnMut(&StepEvent<'_>)>;
type ApproveHook = Box<dyn FnMut(&ToolCall) -> Decision>;
type SafetyHook = Box<dyn FnMut(&ToolCall, &[SafetyPrompt]) -> bool>;
type CustomHook = Box<dyn FnMut(&CustomCall) -> CustomResult>;
type StopHook = Box<dyn FnMut(&ModelTurn) -> bool>;

/// Drives a [`ModelClient`] and an [`Executor`] until the task is done or a limit is hit.
///
/// After a run ends for any reason other than [`StopReason::Completed`] the conversation may
/// hold unanswered tool calls; start a new agent rather than calling `run` again.
pub struct Agent<C: ModelClient> {
    client: C,
    executor: Executor,
    /// Limits applied to each [`run`](Self::run).
    pub limits: Limits,
    /// Send a screenshot along with the task so the model can act on its first turn.
    pub initial_screenshot: bool,
    interrupt: Arc<AtomicBool>,
    on_step: Option<StepHook>,
    approve: Option<ApproveHook>,
    confirm_safety: Option<SafetyHook>,
    custom: Option<CustomHook>,
    stop_when: Option<StopHook>,
    sleeper: Arc<dyn Fn(Duration) + Send + Sync>,
}

impl<C: ModelClient> Agent<C> {
    pub fn new(client: C, executor: Executor) -> Self {
        Self {
            client,
            executor,
            limits: Limits::default(),
            initial_screenshot: true,
            interrupt: Arc::new(AtomicBool::new(false)),
            on_step: None,
            approve: None,
            confirm_safety: None,
            custom: None,
            stop_when: None,
            sleeper: Arc::new(std::thread::sleep),
        }
    }

    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Called after every model turn (and its tool calls). Use it for logging, UI, recording.
    pub fn on_step(mut self, hook: impl FnMut(&StepEvent<'_>) + 'static) -> Self {
        self.on_step = Some(Box::new(hook));
        self
    }

    /// Called before each tool call runs. Without a hook every call is allowed. Because a turn
    /// can batch several actions, this is the place for "confirm before consequential actions".
    pub fn approve_with(mut self, hook: impl FnMut(&ToolCall) -> Decision + 'static) -> Self {
        self.approve = Some(Box::new(hook));
        self
    }

    /// Called when a provider attaches a safety confirmation to a call (OpenAI
    /// `pending_safety_checks`, Gemini `require_confirmation`). Return true only if a human
    /// agreed. Without a hook such calls are not run and the run ends with
    /// [`StopReason::SafetyDeclined`].
    pub fn confirm_safety_with(
        mut self,
        hook: impl FnMut(&ToolCall, &[SafetyPrompt]) -> bool + 'static,
    ) -> Self {
        self.confirm_safety = Some(Box::new(hook));
        self
    }

    /// Handles calls to tools other than computer use (bash, text editor, your own functions).
    /// Without a handler those calls are answered with an error.
    pub fn handle_custom_tools_with(
        mut self,
        hook: impl FnMut(&CustomCall) -> CustomResult + 'static,
    ) -> Self {
        self.custom = Some(Box::new(hook));
        self
    }

    /// End the run when the predicate returns true for a turn (checked after its calls ran).
    pub fn stop_when(mut self, predicate: impl FnMut(&ModelTurn) -> bool + 'static) -> Self {
        self.stop_when = Some(Box::new(predicate));
        self
    }

    /// Replace `std::thread::sleep` for retry backoff.
    pub fn with_sleeper(mut self, sleeper: impl Fn(Duration) + Send + Sync + 'static) -> Self {
        self.sleeper = Arc::new(sleeper);
        self
    }

    /// A flag another thread (a hotkey listener, a UI) can set to stop the run. It is checked
    /// before every model request and before every tool call.
    pub fn interrupt_handle(&self) -> Arc<AtomicBool> {
        self.interrupt.clone()
    }

    pub fn client(&self) -> &C {
        &self.client
    }

    pub fn client_mut(&mut self) -> &mut C {
        &mut self.client
    }

    pub fn executor(&self) -> &Executor {
        &self.executor
    }

    pub fn executor_mut(&mut self) -> &mut Executor {
        &mut self.executor
    }

    fn interrupted(&self) -> bool {
        self.interrupt.load(Ordering::Relaxed)
    }

    fn send(&mut self, input: TurnInput) -> Result<ModelTurn, AgentError> {
        let mut backoff = self.limits.retry_backoff;
        let mut input = Some(input);
        for attempt in 0.. {
            // Inputs carry screenshots; clone one only while a retry is still possible.
            let last = attempt >= self.limits.max_retries;
            let Some(this) = (if last { input.take() } else { input.clone() }) else { break };
            match self.client.send(this) {
                Err(e) if e.is_retryable() && !last && !self.interrupted() => {
                    (self.sleeper)(backoff);
                    backoff = backoff.saturating_mul(2);
                }
                other => return other,
            }
        }
        Err(AgentError::Protocol("retry loop ended without a result".into()))
    }

    /// Run the calls of one turn in order. Returns the outputs and, if the run must end
    /// afterwards, why.
    fn run_calls(&mut self, calls: &[ToolCall]) -> (Vec<ToolOutput>, Option<StopReason>) {
        self.executor.begin_turn();
        let mut outputs = Vec::with_capacity(calls.len());
        let mut halt: Option<StopReason> = None;
        let mut failed = false;
        for call in calls {
            if failed {
                outputs.push(self.executor.skip(call));
                continue;
            }
            if self.interrupted() {
                outputs.push(self.executor.decline(call, "Not executed: the user interrupted the run."));
                (failed, halt) = (true, Some(StopReason::Interrupted));
                continue;
            }
            match self.approve.as_mut().map_or(Decision::Allow, |hook| hook(call)) {
                Decision::Allow => {}
                Decision::Deny(reason) => {
                    outputs.push(
                        self.executor
                            .decline(call, &format!("Not executed: the user declined this action. {reason}")),
                    );
                    failed = true;
                    continue;
                }
                Decision::Stop => {
                    outputs.push(self.executor.decline(call, "Not executed: the user stopped the run."));
                    (failed, halt) = (true, Some(StopReason::ApprovalStopped));
                    continue;
                }
            }
            let prompts = call.safety_prompts();
            let acknowledged =
                !prompts.is_empty() && self.confirm_safety.as_mut().is_some_and(|hook| hook(call, &prompts));
            if !prompts.is_empty() && !acknowledged {
                outputs.push(self.executor.decline(
                    call,
                    "Not executed: this action requires user confirmation, which was not given.",
                ));
                (failed, halt) = (true, Some(StopReason::SafetyDeclined));
                continue;
            }
            let output = match (call.custom(), self.custom.as_mut()) {
                (Some(custom), Some(handler)) => call.custom_output(handler(&custom)),
                _ => self.executor.execute(call, acknowledged),
            };
            failed = output.is_error();
            outputs.push(output);
        }
        self.executor.finish_turn(&mut outputs);
        (outputs, halt)
    }

    /// Give the model a task and loop until it finishes or a limit, hook or interrupt stops it.
    /// Tool failures are reported to the model, not returned; `Err` means the model could not
    /// be reached (after retries) or the screen could not be captured at all.
    pub fn run(&mut self, task: &str) -> Result<RunOutcome, AgentError> {
        let started = Instant::now();
        let screenshot = if self.initial_screenshot { Some(self.executor.observe()?) } else { None };
        self.client.prepare(self.executor.coord_map()?.space);
        let mut input = TurnInput::User { text: task.to_string(), screenshot };
        let mut outcome = RunOutcome {
            stop: StopReason::Completed,
            final_text: String::new(),
            steps: 0,
            usage: Usage::default(),
        };
        loop {
            let limit = if self.interrupted() {
                Some(StopReason::Interrupted)
            } else if outcome.steps >= self.limits.max_steps {
                Some(StopReason::MaxSteps)
            } else if self.limits.max_total_tokens.is_some_and(|max| outcome.usage.total() >= max) {
                Some(StopReason::TokenBudget)
            } else if self.limits.max_duration.is_some_and(|max| started.elapsed() >= max) {
                Some(StopReason::TimeLimit)
            } else {
                None
            };
            if let Some(stop) = limit {
                outcome.stop = stop;
                return Ok(outcome);
            }

            let turn = self.send(input)?;
            outcome.steps += 1;
            outcome.usage.add(&turn.usage);
            if !turn.text.trim().is_empty() {
                outcome.final_text = turn.text.clone();
            }

            let refused = match &turn.stop {
                TurnStop::Refusal(category) => Some(StopReason::Refused(category.clone())),
                _ => None,
            };
            let (outputs, halt) =
                if refused.is_some() { (Vec::new(), None) } else { self.run_calls(&turn.calls) };
            if let Some(hook) = self.on_step.as_mut() {
                hook(&StepEvent {
                    step: outcome.steps,
                    turn: &turn,
                    outputs: &outputs,
                    usage: outcome.usage,
                });
            }
            let finished = if let Some(stop) = refused.or(halt) {
                Some(stop)
            } else if self.stop_when.as_mut().is_some_and(|predicate| predicate(&turn)) {
                Some(StopReason::StopCondition)
            } else if turn.calls.is_empty() {
                Some(if turn.stop == TurnStop::MaxTokens {
                    StopReason::MaxTokens
                } else {
                    StopReason::Completed
                })
            } else {
                None
            };
            if let Some(stop) = finished {
                outcome.stop = stop;
                return Ok(outcome);
            }
            input = TurnInput::ToolOutputs(outputs);
        }
    }
}
