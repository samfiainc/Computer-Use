use std::sync::Arc;

use cu_core::{Action, Rect};
use serde::{Deserialize, Serialize};

use crate::{AudioChunk, OverlayCommand, Result};

/// Provider connection settings. Secrets are supplied by provider implementations, never stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeConfig {
    /// Provider model identifier.
    pub model: String,
    /// Provider voice identifier for spoken responses.
    pub voice: String,
    /// System instructions for safe computer use.
    pub instructions: String,
}

impl RealtimeConfig {
    /// Validate required fields before opening a network connection.
    pub fn validate(&self) -> Result<()> {
        for (name, value) in [("model", &self.model), ("voice", &self.voice)] {
            if value.trim().is_empty() {
                return Err(crate::Error::InvalidConfig(format!("{name} may not be empty")));
            }
        }
        Ok(())
    }
}

/// A model-proposed operation. Computer actions are checked and executed by the session engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProposedAction {
    /// An action routed through `cu_core::Backend`.
    Computer { action: Action },
    /// A transient native overlay drawing.
    Overlay { command: OverlayCommand },
    /// Mark the current task complete without touching the computer.
    Finish { summary: String },
    /// Launch or bring forward an application by name, bundle id, or path.
    OpenApp { name: String },
    /// Open a URL or file path with its default handler.
    OpenUrl { url: String },
    /// Press, focus, or click the frontmost app's element labeled `name` (accessibility).
    Press { name: String },
    /// Quit the running app whose name matches `name`.
    QuitApp { name: String },
    /// Focus the element labeled `field` (accessibility), then type `text`.
    TypeInto { field: String, text: String, submit: bool },
    /// Move an app's front window (frontmost app when `app` is `None`) to a display and
    /// placement; see [`crate::automation::pick_display`] and [`crate::automation::Placement`].
    MoveWindow { app: Option<String>, display: String, placement: String },
    /// Music player or volume control, parsed by [`crate::automation::Media::parse`].
    Media { command: String },
    /// Replace the clipboard text.
    SetClipboard { text: String },
    /// Return the clipboard text to the model.
    ReadClipboard,
    /// Run app-automation AppleScript (shell escapes are rejected).
    AppleScript { script: String },
}

/// Commands sent to a streaming model. Audio and image payloads are never persisted by this crate.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ProviderCommand {
    /// Append mono PCM microphone audio.
    Audio(AudioChunk),
    /// Supply a new JPEG frame. `jpeg_base64` contains no data-URL prefix, `width` and `height`
    /// describe the encoded image, and `bounds` describes its global logical coordinate rectangle.
    Image { jpeg_base64: String, width: u32, height: u32, sequence: u64, bounds: Rect },
    /// Submit a complete typed turn.
    Text(String),
    /// Mark the current microphone utterance complete when manual commit is used.
    CommitAudio,
    /// Cancel response generation after barge-in or interruption.
    CancelResponse,
    /// Return the local result of a model tool call.
    ToolResult { call_id: String, output: String },
    /// Close the connection.
    Close,
}

/// Events emitted by a streaming model.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ProviderEvent {
    /// The user started speaking; playback should stop immediately.
    SpeechStarted,
    /// Incremental or final transcription of the user's speech.
    Transcript { text: String, is_final: bool },
    /// Incremental visible text from the assistant.
    TextDelta(String),
    /// Mono PCM16 assistant audio at 24 kHz.
    AudioDelta(Vec<i16>),
    /// A complete, parsed tool call.
    Action { call_id: String, action: ProposedAction },
    /// A complete call that failed validation and must receive an error result without execution.
    ActionRejected { call_id: String, message: String },
    /// The model finished the current response.
    ResponseDone,
    /// A provider or transport failure.
    Error(String),
    /// The provider closed and will emit no further events.
    Closed,
}

/// Receives provider events on an implementation-owned thread.
pub type ProviderCallback = Arc<dyn Fn(ProviderEvent) + Send + Sync>;

/// An active realtime connection. `send` must be non-blocking and use bounded internal queues.
pub trait RealtimeConnection: Send + Sync {
    /// Enqueue a command for immediate transmission, or report that the bounded queue is full.
    fn send(&self, command: ProviderCommand) -> Result<()>;

    /// Stop network activity and release resources. This method must be idempotent.
    fn close(&self) -> Result<()> {
        self.send(ProviderCommand::Close)
    }
}

/// Factory for realtime connections, implemented by network providers and deterministic test fakes.
pub trait RealtimeProvider: Send + Sync {
    /// Connect using `config` and deliver events to `callback` until closure.
    fn connect(
        &self,
        config: &RealtimeConfig,
        callback: ProviderCallback,
    ) -> Result<Arc<dyn RealtimeConnection>>;
}

impl<T> RealtimeProvider for Arc<T>
where
    T: RealtimeProvider + ?Sized,
{
    fn connect(
        &self,
        config: &RealtimeConfig,
        callback: ProviderCallback,
    ) -> Result<Arc<dyn RealtimeConnection>> {
        (**self).connect(config, callback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_connection_settings() {
        let mut config =
            RealtimeConfig { model: "model".into(), voice: "voice".into(), instructions: String::new() };
        assert!(config.validate().is_ok());
        config.voice = " ".into();
        assert!(config.validate().is_err());
    }
}
