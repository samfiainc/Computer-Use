//! Adapters between LLM providers' computer-use tool schemas and this toolkit, plus a small
//! agent loop.
//!
//! Three layers, each usable on its own:
//!
//! 1. **Schemas** — [`anthropic`], [`openai`] and [`gemini`] hold typed models of each
//!    provider's tool definition, tool calls and tool results, tolerant of fields and actions
//!    this crate does not know, and translate calls into [`Op`]s over [`cu_core::Action`].
//! 2. **[`Executor`]** — runs a provider tool call against a [`cu_core::Backend`] and returns
//!    the provider-shaped result with a correctly sized screenshot, mapping model coordinates
//!    to global points per display ([`CoordMap`], [`ScalePolicy`]).
//! 3. **[`Agent`]** — a loop over a [`ModelClient`] with step, token and time limits, user
//!    interruption, approvals and per-step hooks. Clients for the three providers are built
//!    from pure request builders and response parsers over a [`Transport`]; the `http` feature
//!    supplies a blocking one.
//!
//! 4. **[`fast`] tools** — a provider-neutral, accessibility-first tool set (`observe`, `act`,
//!    `find`, `wait_for`) any tool-calling model can use instead of, or next to, a vendor
//!    computer-use tool: numbered marks instead of pixel grounding, several actions per call,
//!    one settle and one observation (or just what changed) per batch.
//!
//! Speed features: one shared screenshot per OpenAI/Gemini turn, pixel-identical screenshots
//! reused without re-encoding (and optionally not resent, [`ExecutorConfig::skip_unchanged`]),
//! changed-region crops ([`ExecutorConfig::send_changed_region`]), and pluggable encoders
//! ([`ImageEncoder`]; `CuImageEncoder` with the `image` feature).
//!
//! The fast path ([`fast::anthropic_agent`], [`anthropic::AnthropicConfig::fast`]; measured in
//! `docs/latency.md`): `act` scripts with late-bound targets and `wait_for` steps so one model
//! turn carries a whole flow, a system prompt that asks for it ([`prompt`]), tool calls run
//! as each block of a streamed reply closes, waits that end when the screen has settled,
//! observations encoded inside the settle's quiet period, request bodies assembled from the
//! serialized history, and optional server-side message threads. [`scripted`] and [`profile`]
//! measure and test all of it offline.
//!
//! Robustness: retries honour `Retry-After`; failed requests leave client history untouched;
//! context and image budgets end a run cleanly instead of sending an invalid request; stuck
//! detection ([`StuckPolicy`]); interrupts cut waits short; every key or button a model left
//! held is released when a run ends; a [`TranscriptRecorder`] sees every event.
//!
//! Features: `http` (blocking `ureq` transport and one-line agent constructors), `observe`
//! (fast tools observe through `cu-observe`), `image` (`cu-image` encoders). The crate builds
//! with none of them.
//!
//! `PROVIDERS.md` next to this crate records the documentation each adapter was written
//! against, the discrepancies a second review found, and what could not be verified.
//!
//! ```
//! use cu_agent::{anthropic, Executor, ExecutorConfig, ToolCall};
//! use cu_core::mock::MockComputer;
//!
//! // A tool call exactly as the Messages API returns it.
//! let call: anthropic::ToolUse = serde_json::from_str(
//!     r#"{"type": "tool_use", "id": "toolu_1", "name": "left_click",
//!         "toolset_name": "computer", "input": {"coordinate": [640, 400]}}"#,
//! )
//! .unwrap();
//!
//! let computer = MockComputer::new();
//! let mut executor = Executor::new(computer.backend(), ExecutorConfig::default());
//! let outputs = executor.execute_batch(&[ToolCall::Anthropic(call)]);
//!
//! // Ready to send back as a `tool_result` block, screenshot included — and, since the mock
//! // screen did not react to the click, a note saying so (with the default `wait` feature).
//! let result = outputs[0].to_json();
//! assert_eq!(result["toolset_name"], "computer");
//! let content = result["content"].as_array().unwrap();
//! assert_eq!(content.last().unwrap()["type"], "image");
//! # #[cfg(feature = "wait")]
//! assert_eq!(content[1]["text"], "No visible change.");
//! ```

pub mod agent;
pub mod anthropic;
pub mod call;
pub mod exec;
pub mod fast;
pub mod gate;
pub mod gemini;
#[cfg(feature = "http")]
pub mod http;
pub mod image;
pub mod keys;
pub mod openai;
pub mod ops;
pub mod profile;
pub mod prompt;
pub mod scale;
pub mod scripted;
pub mod transport;
#[cfg(feature = "wait")]
mod wait;

pub use agent::{
    Agent, Decision, Limits, ModelClient, ModelTurn, RunOutcome, StepEvent, StopReason, StuckAction,
    StuckPolicy, TranscriptEvent, TranscriptRecorder, TurnInput, TurnStop,
};
pub use call::{CustomCall, CustomResult, OutputPayload, SafetyPrompt, ToolCall, ToolOutput};
#[cfg(feature = "wait")]
pub use cu_wait;
pub use exec::{Effect, Executor, ExecutorConfig, Observation, Produced, ScreenChange, Settle};
pub use gate::{ActionGate, GateOutcome, GateRequest, Intent, Verdict};
#[cfg(feature = "image")]
pub use image::CuImageEncoder;
pub use image::{EncodedImage, ImageEncoder, PngEncoder, RgbImage};
pub use keys::KeyOptions;
pub use ops::{InputTuning, Op};
pub use scale::{CoordMap, ImageSize, ScalePolicy};
pub use transport::{
    retry_after, AgentError, ChunkSink, Headers, HttpRequest, HttpResponse, SseEvent, SseParser, Transport,
    Usage, WireRequest,
};
