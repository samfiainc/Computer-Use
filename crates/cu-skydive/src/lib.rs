//! Low-latency, provider-neutral voice and screen computer-use sessions.
//!
//! The session engine is platform-free and executes against [`cu_core::Backend`]. Use the mock
//! provider and [`cu_core::mock::MockComputer`] for development without microphone access or OS
//! input. Optional features add OpenAI Realtime, frame streaming, microphone input, and the real
//! system backend.

mod audio;
mod cancel;
mod error;
mod event;
mod executor;
mod overlay;
mod provider;
mod session;
pub mod mock;

#[cfg(feature = "frames")]
pub mod frames;
#[cfg(feature = "microphone")]
pub mod microphone;
#[cfg(feature = "openai")]
pub mod openai;
#[cfg(feature = "system")]
pub mod system;

pub use audio::{AudioChunk, pcm16_24khz, rms};
pub use cancel::CancellationToken;
pub use mock::MockProvider;
pub use error::{Error, Result};
pub use event::{SessionEvent, SessionState};
pub use overlay::{OverlayCommand, OverlayStyle};
pub use provider::{
    ProviderCommand, ProviderEvent, ProposedAction, RealtimeConfig, RealtimeConnection, RealtimeProvider,
};
pub use session::{Session, SessionHandle};
#[cfg(feature = "system")]
pub use system::GuardedSystem;

/// Native sample rate used by the realtime wire protocol.
pub const AUDIO_SAMPLE_RATE: u32 = 24_000;
