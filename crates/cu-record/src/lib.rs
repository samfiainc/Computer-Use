//! Trajectory recording and deterministic replay for computer-use agents.
//!
//! A **trajectory** is everything that went through a [`cu_core::Backend`] during a run: every
//! trait call with its arguments, result, and timing; the frames and accessibility trees it
//! returned (stored once per unique content hash); app/window context; and the agent's own
//! annotations (reasoning, notes, step boundaries, errors). It is the substrate for debugging
//! agents, building eval datasets, regression-testing the toolkit, and turning a good run into a
//! reusable script.
//!
//! # Pieces
//!
//! * [`RecordingBackend::wrap`] — wrap any `Backend`; returns a `Backend` that records
//!   transparently (≈0.1–1 µs per call on the hot path; hashing, encoding, and I/O happen on a
//!   background writer thread behind a bounded channel) and a [`Recorder`] for annotations.
//! * [`ReplayBackend::serve`] — serve a trajectory back as a `Backend`, fully offline: captures
//!   return recorded frames, trees return recorded trees, and incoming actions are checked
//!   against the recording ([`MatchMode::Strict`] or [`MatchMode::Lenient`]).
//! * [`Replayer`] — re-execute recorded actions against a live `Backend` with speed control,
//!   pause/step/cancel, optional screen/tree verification, stale element-id re-resolution, and
//!   coordinate retargeting.
//! * [`Trajectory`] — load (with crash/corruption recovery), inspect ([`Trajectory::summary`],
//!   [`Trajectory::stats`]), [`trim`](Trajectory::trim), [`merge`](Trajectory::merge),
//!   [`save`](Trajectory::save), report ([`to_markdown`](Trajectory::to_markdown),
//!   [`to_html`](Trajectory::to_html)), and export ([`to_script`](Trajectory::to_script) →
//!   JSON or Rust; [`osworld`] → OSWorld `traj.jsonl`).
//! * [`TrajectoryWriter`] — build trajectories directly (converters, synthetic data).
//!
//! # Format
//!
//! Versioned ([`FORMAT_VERSION`] major, [`FORMAT_MINOR`] minor) and append-only, in two layouts
//! with identical content (see [`Sink`]):
//!
//! * a directory: `events.jsonl` (header line + one JSON event per line), `frames/<hash>.qoi`,
//!   `trees/<hash>.json`;
//! * a single packed file of checksummed chunks (`CUTRAJ\0\x01` magic).
//!
//! Frames are encoded by a pluggable [`FrameEncoder`]; the default is lossless QOI
//! ([`QoiEncoder`]), with [`RawEncoder`] for speed. Readers accept files from newer minor versions
//! (unknown event kinds are preserved as [`EventKind::Unknown`]) and reject newer major versions.
//!
//! ```
//! use std::sync::Arc;
//! use cu_core::{mock::MockComputer, Action, Point};
//! use cu_record::{RecordOptions, RecordingBackend, ReplayBackend, ReplayOptions, Sink};
//!
//! // Record a session.
//! let mock = MockComputer::new();
//! let (backend, recorder) =
//!     RecordingBackend::wrap(mock.backend(), Sink::Memory, RecordOptions::default()).unwrap();
//! recorder.reasoning("Click OK.");
//! backend.perform(&Action::click(Point::new(340.0, 415.0))).unwrap();
//! let traj = Arc::new(recorder.finish().unwrap().trajectory.unwrap());
//!
//! // Replay it offline: the same action matches, anything else is a divergence.
//! let (replay, handle) = ReplayBackend::serve(traj.clone(), ReplayOptions::strict());
//! replay.perform(&Action::click(Point::new(340.0, 415.0))).unwrap();
//! assert!(handle.report().is_exact());
//! ```

pub mod check;
pub mod codec;
pub mod delta;
pub mod diff;
mod error;
mod event;
mod hash;
pub mod matching;
pub mod osworld;
mod record;
pub mod redact;
mod replay;
mod replayer;
mod report;
mod script;
mod stats;
mod store;
pub mod testing;
mod trajectory;
pub mod viewer;
mod writer;

pub use check::{Assertion, Assertions, At, Check, CheckReport, ElementMatcher, Verdict};
#[cfg(feature = "image-codecs")]
pub use codec::ImageEncoder;
pub use codec::DEFAULT_MAX_PIXELS;
pub use codec::{Codecs, FrameEncoder, QoiEncoder, RawEncoder, RawImage};
pub use delta::DeltaOptions;
pub use diff::{DiffOptions, TrajectoryDiff};
pub use error::{RecordError, Result};
pub use event::*;
pub use hash::ContentHash;
pub use record::{Overflow, RecordOptions, RecordSummary, Recorder, RecordingBackend, TreeCapture};
pub use redact::{FrameRedactor, Redaction, Redactor, ScrubOptions, TextPolicy};
pub use replay::{
    Divergence, DivergenceKind, MatchMode, ReplayBackend, ReplayHandle, ReplayOptions, ReplayReport,
};
pub use replayer::{
    frame_difference, tree_similarity, ElementDescriptor, OnMismatch, ReplayControl, ReplayRun, ReplayStep,
    Replayer, ReplayerOptions, StepOutcome, StepStatus, Verify, VerifyResult,
};
pub use report::{describe_call, ReportOptions};
pub use script::{Script, ScriptOp, ScriptOptions, ScriptStep, SCRIPT_VERSION};
pub use stats::{LatencyStats, PhaseStats, Stats};
pub use store::{Recovery, Sink};
pub use trajectory::{FrameItem, Summary, Trajectory, TrimRange};
pub use viewer::ViewerOptions;
pub use writer::{TrajectoryWriter, WriteStats, WriterOptions};
