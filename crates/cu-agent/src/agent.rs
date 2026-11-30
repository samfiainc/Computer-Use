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

    /// Like [`send`](Self::send), for clients that can read the reply as it is written:
    /// `on_call` is given each tool call the moment it is complete, in order, so the loop can
    /// run it while the model is still writing the rest of the turn. Every call — delivered
    /// early or not — is also in the returned turn; the loop runs the ones it was not handed.
    ///
    /// Because delivered calls have side effects, an implementation must not fail after
    /// delivering one: if its stream breaks, it returns the turn as far as it got.
    ///
    /// The default delivers nothing early and calls [`send`](Self::send).
    fn send_streaming(
        &mut self,
        input: TurnInput,
        _on_call: &mut dyn FnMut(&ToolCall),
    ) -> Result<ModelTurn, AgentError> {
        self.send(input)
    }

    /// Called once when a run starts, before the first screenshot is taken: open connections
    /// or do anything else that can overlap with that work. Must not block.
    fn prewarm(&mut self) {}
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

    fn send_streaming(
        &mut self,
        input: TurnInput,
        on_call: &mut dyn FnMut(&ToolCall),
    ) -> Result<ModelTurn, AgentError> {
        (**self).send_streaming(input, on_call)
    }

    fn prewarm(&mut self) {
        (**self).prewarm();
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
    /// Upper bound on any one pause between retries, including one the server asked for with
    /// `Retry-After` (a longer request is cut to this).
    pub max_retry_wait: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_steps: 50,
            max_total_tokens: None,
            max_duration: None,
            max_retries: 2,
            retry_backoff: Duration::from_secs(2),
            max_retry_wait: Duration::from_secs(60),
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
    /// The conversation outgrew the client's context or image budget (see
    /// [`AgentError::ContextBudget`]).
    ContextBudget(String),
    /// The model repeated the same actions with no effect on the screen (see
    /// [`StuckPolicy`]).
    Stuck,
}

/// What to do when the model is stuck: the same tool calls, turn after turn, with the screen
/// unchanged after each. "Unchanged" is judged from the executor's screenshots, so turns that
/// take none (fast tools only) never count as stuck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StuckPolicy {
    /// Consecutive identical, ineffective turns that count as stuck (at least 2).
    pub repeats: u32,
    pub action: StuckAction,
}

impl Default for StuckPolicy {
    fn default() -> Self {
        Self { repeats: 3, action: StuckAction::Warn }
    }
}

/// See [`StuckPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StuckAction {
    /// Tell the model, in the turn's results, that its actions are having no visible effect.
    Warn,
    /// End the run with [`StopReason::Stuck`].
    Stop,
}

/// The note added to a turn's results under [`StuckAction::Warn`].
pub const STUCK_NOTE: &str =
    "Note: the last few turns repeated the same actions and the screen did not change. \
     They are not having the intended effect; try a different approach.";

/// Something that happened during a run, for a [`TranscriptRecorder`].
#[derive(Debug)]
#[non_exhaustive]
pub enum TranscriptEvent<'a> {
    RunStarted {
        task: &'a str,
    },
    /// About to send `input` as model request number `step`.
    Request {
        step: u32,
        input: &'a TurnInput,
    },
    /// The model answered.
    Response {
        step: u32,
        turn: &'a ModelTurn,
    },
    /// A request failed and will be retried after `wait`.
    Retry {
        step: u32,
        attempt: u32,
        error: &'a AgentError,
        wait: Duration,
    },
    /// A tool call was answered (run, declined or skipped) in `elapsed`.
    ToolResult {
        step: u32,
        call: &'a ToolCall,
        output: &'a ToolOutput,
        elapsed: Duration,
    },
    /// The turn's calls were all answered and the settle and observation that follow them
    /// (the screenshot attached to the results) took `elapsed`.
    Observed {
        step: u32,
        elapsed: Duration,
    },
    /// Keys or buttons the model left held were released.
    Released {
        held_keys: usize,
        held_buttons: usize,
    },
    RunFinished {
        outcome: &'a RunOutcome,
    },
    /// The run ended with an error.
    RunFailed {
        error: &'a AgentError,
    },
}

/// Receives every [`TranscriptEvent`] of a run, in order. A plain trait so recording and
/// replay crates can plug in without this crate depending on them.
pub trait TranscriptRecorder {
    fn record(&mut self, event: &TranscriptEvent<'_>);
}

impl<F: FnMut(&TranscriptEvent<'_>)> TranscriptRecorder for F {
    fn record(&mut self, event: &TranscriptEvent<'_>) {
        self(event)
    }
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
type ContextHook = Box<dyn FnMut() -> Option<String>>;

/// Drives a [`ModelClient`] and an [`Executor`] until the task is done or a limit is hit.
///
/// After a run ends for any reason other than [`StopReason::Completed`] the conversation may
/// hold unanswered tool calls; start a new agent rather than calling `run` again.
pub struct Agent<C: ModelClient> {
    client: C,
    calls: CallRunner,
    /// Limits applied to each [`run`](Self::run).
    pub limits: Limits,
    /// Send a screenshot along with the task so the model can act on its first turn.
    pub initial_screenshot: bool,
    /// Run each tool call as soon as a streaming client has received it, while the model is
    /// still writing the rest of the turn (see [`ModelClient::send_streaming`]). On by
    /// default; it changes nothing for clients that do not stream. Turn it off to have no
    /// call run before the whole reply, including its stop reason, is known: with it on, the
    /// calls that completed before a mid-stream refusal or a broken stream have already run.
    pub execute_while_streaming: bool,
    interrupt: Arc<AtomicBool>,
    on_step: Option<StepHook>,
    stop_when: Option<StopHook>,
    task_context: Option<ContextHook>,
    sleeper: Arc<dyn Fn(Duration) + Send + Sync>,
    recorder: Option<Box<dyn TranscriptRecorder>>,
    stuck: Option<StuckPolicy>,
    /// (signature of the last turn's calls, screen fingerprint after it, repeats so far)
    last_turn: Option<(u64, Option<u64>, u32)>,
    step: u32,
}

/// Runs the tool calls of one turn, in order, as they are handed over: all at once after a
/// complete reply, or one by one while a streamed reply is still arriving.
struct CallRunner {
    executor: Executor,
    interrupt: Arc<AtomicBool>,
    approve: Option<ApproveHook>,
    confirm_safety: Option<SafetyHook>,
    custom: Option<CustomHook>,
    /// Results so far for the turn in progress, in call order.
    outputs: Vec<ToolOutput>,
    /// How long each of them took.
    call_times: Vec<Duration>,
    /// A call of this turn failed or was declined; the rest are skipped.
    failed: bool,
    /// The run must end after this turn, and why.
    halt: Option<StopReason>,
    /// [`Executor::begin_turn`] has been called for this turn.
    begun: bool,
}

impl CallRunner {
    /// Forget the previous turn.
    fn reset(&mut self) {
        self.outputs.clear();
        self.call_times.clear();
        (self.failed, self.halt, self.begun) = (false, None, false);
    }

    /// Answer the turn's next call.
    fn run(&mut self, call: &ToolCall) {
        if !std::mem::replace(&mut self.begun, true) {
            self.executor.begin_turn();
        }
        let started = Instant::now();
        let before = self.outputs.len();
        self.run_call(call);
        if self.outputs.len() > before {
            self.call_times.push(started.elapsed());
        }
    }

    /// End the turn: settle, attach the observation, and hand back the results, how long
    /// that took, and whether anything failed.
    fn finish(&mut self) -> (Vec<ToolOutput>, Duration, bool) {
        if !std::mem::replace(&mut self.begun, true) {
            self.executor.begin_turn();
        }
        let mut outputs = std::mem::take(&mut self.outputs);
        let observing = Instant::now();
        self.executor.finish_turn(&mut outputs);
        (outputs, observing.elapsed(), self.failed)
    }
}

impl<C: ModelClient> Agent<C> {
    /// An agent over `client` and `executor`. The executor is given this agent's interrupt
    /// handle so model-requested waits stop as soon as it is set.
    pub fn new(client: C, mut executor: Executor) -> Self {
        let interrupt = Arc::new(AtomicBool::new(false));
        executor.set_interrupt(Some(interrupt.clone()));
        Self {
            client,
            calls: CallRunner {
                executor,
                interrupt: interrupt.clone(),
                approve: None,
                confirm_safety: None,
                custom: None,
                outputs: Vec::new(),
                call_times: Vec::new(),
                failed: false,
                halt: None,
                begun: false,
            },
            limits: Limits::default(),
            initial_screenshot: true,
            execute_while_streaming: true,
            interrupt,
            on_step: None,
            stop_when: None,
            task_context: None,
            sleeper: Arc::new(std::thread::sleep),
            recorder: None,
            stuck: None,
            last_turn: None,
            step: 0,
        }
    }

    /// Send every [`TranscriptEvent`] of each run to `recorder`.
    pub fn with_recorder(mut self, recorder: impl TranscriptRecorder + 'static) -> Self {
        self.recorder = Some(Box::new(recorder));
        self
    }

    /// Detect a model stuck repeating ineffective actions (off by default).
    pub fn detect_stuck(mut self, policy: StuckPolicy) -> Self {
        self.stuck = Some(policy);
        self
    }

    fn emit(&mut self, event: TranscriptEvent<'_>) {
        if let Some(recorder) = self.recorder.as_mut() {
            recorder.record(&event);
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
        self.calls.approve = Some(Box::new(hook));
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
        self.calls.confirm_safety = Some(Box::new(hook));
        self
    }

    /// Handles calls to tools other than computer use (bash, text editor, your own functions).
    /// Without a handler those calls are answered with an error.
    pub fn handle_custom_tools_with(
        mut self,
        hook: impl FnMut(&CustomCall) -> CustomResult + 'static,
    ) -> Self {
        self.calls.custom = Some(Box::new(hook));
        self
    }

    /// End the run when the predicate returns true for a turn (checked after its calls ran).
    pub fn stop_when(mut self, predicate: impl FnMut(&ModelTurn) -> bool + 'static) -> Self {
        self.stop_when = Some(Box::new(predicate));
        self
    }

    /// Called once at the start of each run; the text it returns is appended to the task in
    /// the first message. Use it to hand the model what it would otherwise spend its first
    /// turn asking for (the fast tools' observation of the current UI, for instance).
    pub fn with_task_context(mut self, hook: impl FnMut() -> Option<String> + 'static) -> Self {
        self.task_context = Some(Box::new(hook));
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
        &self.calls.executor
    }

    pub fn executor_mut(&mut self) -> &mut Executor {
        &mut self.calls.executor
    }

    /// See [`execute_while_streaming`](Self::execute_while_streaming).
    pub fn with_execute_while_streaming(mut self, on: bool) -> Self {
        self.execute_while_streaming = on;
        self
    }

    fn interrupted(&self) -> bool {
        self.interrupt.load(Ordering::Relaxed)
    }

    /// Ask the model for its next turn, retrying retryable failures. With
    /// [`execute_while_streaming`](Self::execute_while_streaming), calls a streaming client
    /// hands over early are run at once; `self.calls` then already holds their results.
    fn send(&mut self, input: TurnInput) -> Result<ModelTurn, AgentError> {
        let mut backoff = self.limits.retry_backoff;
        let mut input = Some(input);
        let step = self.step;
        if let (Some(recorder), Some(input)) = (self.recorder.as_mut(), input.as_ref()) {
            recorder.record(&TranscriptEvent::Request { step, input });
        }
        self.calls.reset();
        for attempt in 0.. {
            // Inputs carry screenshots; clone one only while a retry is still possible.
            let last = attempt >= self.limits.max_retries;
            let Some(this) = (if last { input.take() } else { input.clone() }) else { break };
            let result = if self.execute_while_streaming {
                let runner = &mut self.calls;
                self.client.send_streaming(this, &mut |call| runner.run(call))
            } else {
                self.client.send(this)
            };
            match result {
                // Never repeat a request some of whose calls have already run.
                Err(e)
                    if e.is_retryable() && !last && !self.interrupted() && self.calls.outputs.is_empty() =>
                {
                    // Honour the server's Retry-After when it asks for longer than the schedule.
                    let wait = self
                        .client
                        .retry_after()
                        .map_or(backoff, |hint| hint.max(backoff))
                        .min(self.limits.max_retry_wait);
                    self.emit(TranscriptEvent::Retry { step, attempt: attempt + 1, error: &e, wait });
                    (self.sleeper)(wait);
                    backoff = backoff.saturating_mul(2);
                }
                other => return other,
            }
        }
        Err(AgentError::Protocol("retry loop ended without a result".into()))
    }

    /// Run the calls of one turn that were not already run while it streamed, then settle and
    /// observe. Returns the outputs, how long the observation took, and, if the run must end
    /// afterwards, why.
    fn run_calls(&mut self, calls: &[ToolCall]) -> (Vec<ToolOutput>, Duration, Option<StopReason>) {
        let done = self.calls.outputs.len().min(calls.len());
        for call in &calls[done..] {
            self.calls.run(call);
        }
        let (outputs, observing, failed) = self.calls.finish();
        if failed {
            // The rest of the turn was skipped; do not leave anything held while the model
            // replans.
            self.release_held();
        }
        (outputs, observing, self.calls.halt.take())
    }

    /// Release anything the model left held, telling the recorder.
    fn release_held(&mut self) {
        let (keys, buttons) = self.calls.executor.held_input();
        let (held_keys, held_buttons) = (keys.len(), buttons.len());
        let _ = self.calls.executor.release_held();
        if held_keys + held_buttons > 0 {
            self.emit(TranscriptEvent::Released { held_keys, held_buttons });
        }
    }

    /// Update stuck tracking after a turn; true when the policy's threshold is reached.
    fn stuck_after(&mut self, turn: &ModelTurn) -> bool {
        let Some(policy) = self.stuck else { return false };
        if turn.calls.is_empty() {
            self.last_turn = None;
            return false;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for call in &turn.calls {
            std::hash::Hash::hash(&call.name(), &mut hasher);
            std::hash::Hash::hash(&call.input().to_string(), &mut hasher);
        }
        let signature = std::hash::Hasher::finish(&hasher);
        let screen = self.calls.executor.last_screen_fingerprint();
        let repeats = match self.last_turn {
            Some((sig, before, n)) if sig == signature && before == screen && screen.is_some() => n + 1,
            _ => 1,
        };
        self.last_turn = Some((signature, screen, repeats));
        repeats >= policy.repeats.max(2)
    }

    /// Give the model a task and loop until it finishes or a limit, hook or interrupt stops it.
    /// Tool failures are reported to the model, not returned; `Err` means the model could not
    /// be reached (after retries) or the screen could not be captured at all.
    ///
    /// However the run ends — completed, limited, interrupted, or with an error — every key
    /// and mouse button the model left held is released before this returns.
    pub fn run(&mut self, task: &str) -> Result<RunOutcome, AgentError> {
        self.emit(TranscriptEvent::RunStarted { task });
        self.last_turn = None;
        let result = self.run_inner(task);
        self.release_held();
        match &result {
            Ok(outcome) => self.emit(TranscriptEvent::RunFinished { outcome }),
            Err(error) => self.emit(TranscriptEvent::RunFailed { error }),
        }
        result
    }

    fn run_inner(&mut self, task: &str) -> Result<RunOutcome, AgentError> {
        let started = Instant::now();
        // Connection setup overlaps with the first capture and encode.
        self.client.prewarm();
        let screenshot = if self.initial_screenshot { Some(self.calls.executor.observe()?) } else { None };
        self.client.prepare(self.calls.executor.coord_map()?.space);
        let mut text = task.to_string();
        if let Some(context) = self.task_context.as_mut().and_then(|hook| hook()) {
            text.push_str("\n\n");
            text.push_str(&context);
        }
        let mut input = TurnInput::User { text, screenshot };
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

            self.step = outcome.steps + 1;
            let turn = match self.send(input) {
                Ok(turn) => turn,
                Err(AgentError::ContextBudget(why)) => {
                    outcome.stop = StopReason::ContextBudget(why);
                    return Ok(outcome);
                }
                Err(e) => return Err(e),
            };
            self.emit(TranscriptEvent::Response { step: self.step, turn: &turn });
            outcome.steps += 1;
            outcome.usage.add(&turn.usage);
            if !turn.text.trim().is_empty() {
                outcome.final_text = turn.text.clone();
            }

            let refused = match &turn.stop {
                TurnStop::Refusal(category) => Some(StopReason::Refused(category.clone())),
                _ => None,
            };
            let (mut outputs, observing, mut halt) = if refused.is_some() {
                // Calls that streamed in before the refusal have run; report them as they are.
                self.calls.executor.batching = false;
                self.calls.executor.pending_screenshots.clear();
                (std::mem::take(&mut self.calls.outputs), Duration::ZERO, None)
            } else {
                self.run_calls(&turn.calls)
            };
            if refused.is_none() && halt.is_none() && self.stuck_after(&turn) {
                match self.stuck.map(|p| p.action) {
                    Some(StuckAction::Stop) => halt = Some(StopReason::Stuck),
                    _ => {
                        if let Some(last) = outputs.last_mut() {
                            last.add_note(STUCK_NOTE);
                        }
                    }
                }
            }
            if self.recorder.is_some() {
                let step = self.step;
                let times = std::mem::take(&mut self.calls.call_times);
                for (i, (call, output)) in turn.calls.iter().zip(&outputs).enumerate() {
                    let elapsed = times.get(i).copied().unwrap_or_default();
                    self.emit(TranscriptEvent::ToolResult { step, call, output, elapsed });
                }
                if !turn.calls.is_empty() && refused.is_none() {
                    self.emit(TranscriptEvent::Observed { step, elapsed: observing });
                }
            }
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

impl CallRunner {
    /// Answer one call of a turn: skip, decline, or run it.
    fn run_call(&mut self, call: &ToolCall) {
        let (outputs, failed, halt) = (&mut self.outputs, &mut self.failed, &mut self.halt);
        if *failed {
            outputs.push(self.executor.skip(call));
            return;
        }
        if self.interrupt.load(Ordering::Relaxed) {
            outputs.push(self.executor.decline(call, "Not executed: the user interrupted the run."));
            (*failed, *halt) = (true, Some(StopReason::Interrupted));
            return;
        }
        match self.approve.as_mut().map_or(Decision::Allow, |hook| hook(call)) {
            Decision::Allow => {}
            Decision::Deny(reason) => {
                outputs.push(
                    self.executor
                        .decline(call, &format!("Not executed: the user declined this action. {reason}")),
                );
                *failed = true;
                return;
            }
            Decision::Stop => {
                outputs.push(self.executor.decline(call, "Not executed: the user stopped the run."));
                (*failed, *halt) = (true, Some(StopReason::ApprovalStopped));
                return;
            }
        }
        let prompts = call.safety_prompts();
        let acknowledged =
            !prompts.is_empty() && self.confirm_safety.as_mut().is_some_and(|hook| hook(call, &prompts));
        if !prompts.is_empty() && !acknowledged {
            outputs.push(
                self.executor.decline(
                    call,
                    "Not executed: this action requires user confirmation, which was not given.",
                ),
            );
            (*failed, *halt) = (true, Some(StopReason::SafetyDeclined));
            return;
        }
        let output = match (call.custom(), self.custom.as_mut()) {
            (Some(custom), Some(handler)) => call.custom_output(handler(&custom)),
            _ => self.executor.execute(call, acknowledged),
        };
        *failed = output.is_error();
        outputs.push(output);
    }
}
