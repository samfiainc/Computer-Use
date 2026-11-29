//! Trajectory recording and deterministic replay.

pub mod codec;
mod error;
mod event;
mod hash;
pub mod matching;
pub mod osworld;
mod record;
mod replay;
mod replayer;
mod report;
mod script;
mod stats;
mod store;
mod trajectory;
mod writer;

pub use codec::{Codecs, FrameEncoder, QoiEncoder, RawEncoder, RawImage};
pub use error::{RecordError, Result};
pub use event::*;
pub use hash::ContentHash;
pub use record::{Overflow, RecordOptions, RecordSummary, Recorder, RecordingBackend, TreeCapture};
pub use replay::{Divergence, DivergenceKind, MatchMode, ReplayBackend, ReplayHandle, ReplayOptions, ReplayReport};
pub use replayer::{
    frame_difference, tree_similarity, ElementDescriptor, OnMismatch, ReplayControl, ReplayRun, ReplayStep, Replayer,
    ReplayerOptions, StepOutcome, StepStatus, Verify, VerifyResult,
};
pub use report::{describe_call, ReportOptions};
pub use script::{Script, ScriptOp, ScriptOptions, ScriptStep, SCRIPT_VERSION};
pub use stats::{LatencyStats, PhaseStats, Stats};
pub use store::{Recovery, Sink};
pub use trajectory::{Summary, TrimRange, Trajectory};
pub use writer::{TrajectoryWriter, WriteStats};
