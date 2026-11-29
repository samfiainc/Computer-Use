//! Trajectory recording and deterministic replay.

pub mod codec;
mod error;
mod event;
mod hash;
mod record;
mod store;
mod trajectory;
mod writer;

pub use codec::{Codecs, FrameEncoder, QoiEncoder, RawEncoder, RawImage};
pub use error::{RecordError, Result};
pub use event::*;
pub use hash::ContentHash;
pub use record::{Overflow, RecordOptions, RecordSummary, Recorder, RecordingBackend, TreeCapture};
pub use store::{Recovery, Sink};
pub use trajectory::{Summary, TrimRange, Trajectory};
pub use writer::{TrajectoryWriter, WriteStats};
