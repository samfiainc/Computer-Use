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
//! `PROVIDERS.md` next to this crate records the documentation each adapter was written
//! against and what could not be verified.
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
//! // Ready to send back as a `tool_result` block, screenshot included.
//! let result = outputs[0].to_json();
//! assert_eq!(result["toolset_name"], "computer");
//! assert_eq!(result["content"][1]["type"], "image");
//! ```

pub mod agent;
pub mod anthropic;
pub mod call;
pub mod exec;
pub mod fast;
pub mod gemini;
#[cfg(feature = "http")]
pub mod http;
pub mod image;
pub mod keys;
pub mod openai;
pub mod ops;
pub mod scale;
pub mod transport;

pub use agent::{
    Agent, Decision, Limits, ModelClient, ModelTurn, RunOutcome, StepEvent, StopReason, StuckAction,
    StuckPolicy, TranscriptEvent, TranscriptRecorder, TurnInput, TurnStop,
};
pub use call::{CustomCall, CustomResult, OutputPayload, SafetyPrompt, ToolCall, ToolOutput};
pub use exec::{Executor, ExecutorConfig, Observation, Produced, ScreenChange, Settle};
#[cfg(feature = "image")]
pub use image::CuImageEncoder;
pub use image::{EncodedImage, ImageEncoder, PngEncoder, RgbImage};
pub use keys::KeyOptions;
pub use ops::{InputTuning, Op};
pub use scale::{CoordMap, ImageSize, ScalePolicy};
pub use transport::{
    retry_after, AgentError, Headers, HttpRequest, HttpResponse, SseEvent, SseParser, Transport, Usage,
};
