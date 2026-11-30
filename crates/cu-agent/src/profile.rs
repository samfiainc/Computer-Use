//! Where a run's time goes, turn by turn: a [`TranscriptRecorder`] that timestamps every event.
//!
//! ```
//! # use cu_agent::profile::Profiler;
//! let profiler = Profiler::new();
//! // let mut agent = Agent::new(client, executor).with_recorder(profiler.clone());
//! // agent.run("...")?;
//! for turn in profiler.turns() {
//!     println!("turn {}: model {:?}, tools {:?}, observe {:?}", turn.step, turn.request, turn.tools, turn.observe);
//! }
//! ```

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::agent::{TranscriptEvent, TranscriptRecorder};

/// The time one model turn took, split at the points the loop can see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnTiming {
    /// 1-based index of the model request.
    pub step: u32,
    /// When the loop handed the client this turn's input.
    pub started: Instant,
    /// From handing the client this turn's input to having its parsed reply: building and
    /// sending the request, the model, and parsing. With a real transport this is almost all
    /// model and network time. Tool calls a streaming client ran before the reply ended are
    /// inside this span too (and also counted in `tools`).
    pub request: Duration,
    /// Time spent answering this turn's tool calls, summed.
    pub tools: Duration,
    /// The settle and the observation attached to the turn's results once its calls had run.
    pub observe: Duration,
    /// The whole turn: from this request to the next one (or the end of the run). What is
    /// left after `request`, `tools` and `observe` is the loop's own bookkeeping.
    pub total: Duration,
    /// Tool calls answered.
    pub calls: u32,
    /// Retries this turn needed.
    pub retries: u32,
}

#[derive(Debug, Default)]
struct State {
    turns: Vec<TurnTiming>,
    request_at: Option<Instant>,
    turn_started: Option<Instant>,
    started: Option<Instant>,
    finished: Option<Instant>,
}

/// Records per-turn timings of a run. Clone it, give one clone to
/// [`Agent::with_recorder`](crate::Agent::with_recorder) and read the other afterwards.
#[derive(Debug, Clone, Default)]
pub struct Profiler {
    state: Arc<Mutex<State>>,
}

impl Profiler {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One entry per model request so far, in order.
    pub fn turns(&self) -> Vec<TurnTiming> {
        self.lock().turns.clone()
    }

    /// Wall-clock time of the last run, start to finish.
    pub fn elapsed(&self) -> Option<Duration> {
        let state = self.lock();
        Some(state.finished?.duration_since(state.started?))
    }

    /// A small table of the turns, for logs.
    pub fn report(&self) -> String {
        let mut out = String::from("turn  request   tools  observe    total  calls\n");
        for t in self.turns() {
            out.push_str(&format!(
                "{:>4} {:>8.1} {:>7.1} {:>8.1} {:>8.1} {:>6}\n",
                t.step,
                t.request.as_secs_f64() * 1e3,
                t.tools.as_secs_f64() * 1e3,
                t.observe.as_secs_f64() * 1e3,
                t.total.as_secs_f64() * 1e3,
                t.calls
            ));
        }
        out.push_str("(milliseconds)\n");
        out
    }
}

impl State {
    /// Close the turn in progress at `now`.
    fn close(&mut self, now: Instant) {
        if let (Some(started), Some(turn)) = (self.turn_started.take(), self.turns.last_mut()) {
            turn.total = now.duration_since(started);
        }
    }
}

impl TranscriptRecorder for Profiler {
    fn record(&mut self, event: &TranscriptEvent<'_>) {
        let now = Instant::now();
        let mut state = self.lock();
        match event {
            TranscriptEvent::RunStarted { .. } => {
                *state = State { started: Some(now), ..State::default() };
            }
            TranscriptEvent::Request { step, .. } => {
                state.close(now);
                state.request_at = Some(now);
                state.turn_started = Some(now);
                state.turns.push(TurnTiming {
                    step: *step,
                    started: now,
                    request: Duration::ZERO,
                    tools: Duration::ZERO,
                    observe: Duration::ZERO,
                    total: Duration::ZERO,
                    calls: 0,
                    retries: 0,
                });
            }
            TranscriptEvent::Retry { .. } => {
                if let Some(turn) = state.turns.last_mut() {
                    turn.retries += 1;
                }
            }
            TranscriptEvent::Response { .. } => {
                let since = state.request_at.take().map(|at| now.duration_since(at)).unwrap_or_default();
                if let Some(turn) = state.turns.last_mut() {
                    turn.request = since;
                }
            }
            TranscriptEvent::ToolResult { elapsed, .. } => {
                if let Some(turn) = state.turns.last_mut() {
                    turn.tools += *elapsed;
                    turn.calls += 1;
                }
            }
            TranscriptEvent::Observed { elapsed, .. } => {
                if let Some(turn) = state.turns.last_mut() {
                    turn.observe += *elapsed;
                }
            }
            TranscriptEvent::RunFinished { .. } | TranscriptEvent::RunFailed { .. } => {
                state.close(now);
                state.finished = Some(now);
            }
            _ => {}
        }
    }
}
