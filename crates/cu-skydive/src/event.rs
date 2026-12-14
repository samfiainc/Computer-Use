use serde::{Deserialize, Serialize};

use crate::OverlayCommand;

/// Observable session lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    Listening,
    Thinking,
    Responding,
    Acting,
    Stopped,
}

/// Local UI events. Payloads are bounded before emission; slow UI receivers may miss deltas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SessionEvent {
    State {
        state: SessionState,
    },
    Transcript {
        text: String,
        is_final: bool,
    },
    ResponseText {
        delta: String,
    },
    /// Assistant audio intended for the local playback adapter, not for logging.
    ResponseAudio {
        samples: Vec<i16>,
        sample_rate: u32,
    },
    /// Discard all queued assistant playback after barge-in or interruption.
    PlaybackClear,
    MicrophoneLevel {
        level: f32,
    },
    ActionStarted {
        call_id: String,
        description: String,
    },
    ActionFinished {
        call_id: String,
        ok: bool,
        message: String,
    },
    Overlay {
        command: OverlayCommand,
    },
    Error {
        message: String,
    },
}
