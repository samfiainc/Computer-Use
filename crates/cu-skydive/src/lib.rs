//! Low-latency, provider-neutral voice and screen computer-use sessions.
//!
//! The session engine is platform-free and executes against [`cu_core::Backend`]. Use the mock
//! provider and [`cu_core::mock::MockComputer`] for development without microphone access or OS
//! input. Optional features add OpenAI Realtime, frame streaming, microphone and playback adapters,
//! native AppKit overlays, and the guarded real system backend.

mod audio;
pub mod automation;
mod cancel;
pub mod dictation;
mod error;
mod event;
mod executor;
pub mod intent;
pub mod mock;
mod overlay;
mod provider;
mod session;
pub mod ui_find;

#[cfg(feature = "frames")]
pub mod frames;
#[cfg(feature = "kimi")]
pub mod kimi;
#[cfg(feature = "microphone")]
pub mod microphone;
#[cfg(feature = "native-overlay")]
pub mod native_overlay;
#[cfg(feature = "openai")]
pub mod openai;
#[cfg(feature = "kimi")]
pub mod speech;
#[cfg(feature = "system")]
pub mod system;

pub use audio::{pcm16_24khz, rms, AudioChunk};
pub use cancel::CancellationToken;
pub use error::{Error, Result};
pub use event::{SessionEvent, SessionState};
#[cfg(feature = "kimi")]
pub use kimi::KimiProvider;
pub use mock::MockProvider;
#[cfg(feature = "native-overlay")]
pub use native_overlay::{NativeOverlay, NativeOverlayHandle};
pub use overlay::{OverlayCommand, OverlayStyle};
pub use provider::{
    ProposedAction, ProviderCommand, ProviderEvent, RealtimeConfig, RealtimeConnection, RealtimeProvider,
};
pub use session::{Session, SessionHandle};
#[cfg(feature = "kimi")]
pub use speech::{SpeechEvent, SpeechTranscriber, UtteranceJoiner};
#[cfg(feature = "system")]
pub use system::GuardedSystem;

/// Native sample rate used by the realtime wire protocol.
pub const AUDIO_SAMPLE_RATE: u32 = 24_000;
