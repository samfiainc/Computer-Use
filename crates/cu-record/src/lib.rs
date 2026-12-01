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
//!   transparently (a few microseconds per call on the caller's thread; redaction, hashing,
//!   delta encoding, compression, and I/O happen on a writer thread and a small encoder pool)
//!   and a [`Recorder`] for annotations.
//! * [`ReplayBackend::serve`] — serve a trajectory back as a `Backend`, fully offline: captures
//!   return recorded frames, trees return recorded trees, and incoming actions are checked
//!   against the recording ([`MatchMode::Strict`] or [`MatchMode::Lenient`]).
//! * [`Replayer`] — re-execute recorded actions against a live `Backend` with speed control,
//!   pause/step/cancel, optional screen/tree verification, stale element-id re-resolution, and
//!   coordinate retargeting.
//! * [`Trajectory`] — load (with crash/corruption recovery), inspect ([`Trajectory::summary`],
//!   [`Trajectory::stats`]), stream frames ([`Trajectory::frames`]),
//!   [`trim`](Trajectory::trim), [`merge`](Trajectory::merge), [`save`](Trajectory::save),
//!   [`scrub`](Trajectory::scrub), report ([`to_markdown`](Trajectory::to_markdown),
//!   [`to_html`](Trajectory::to_html), the interactive
//!   [`to_viewer_html`](Trajectory::to_viewer_html)), and export
//!   ([`to_script`](Trajectory::to_script) → JSON or Rust; [`osworld`] → OSWorld `traj.jsonl`).
//! * Regression testing — [`Assertions`] ("after step 12 an element matching X exists",
//!   "region R matches the baseline"), [`Trajectory::diff`] between two runs of one script,
//!   and [`testing`] helpers that run a closure against a fixture in three lines.
//! * [`TrajectoryWriter`] — build trajectories directly (converters, synthetic data).
//!
//! # Privacy
//!
//! Trajectories hold screen contents and typed text, so recording is private by default
//! ([`Redaction`]): typed text and set values are stored as salted hashes (replays still
//! match them), secure-field values and anything typed into a secure field are never stored,
//! and a caller-supplied callback can paint rectangles out of every stored frame.
//! [`Trajectory::scrub`] applies the same policies, plus literal-string removal, to an
//! existing file. Recordings that must be re-executable opt out with
//! [`Redaction::keep_text`]. See [`redact`] for exactly what is and is not covered.
//!
//! **Encryption at rest** is deliberately not implemented here. The format is append-only,
//! crash-recoverable, and read with random access, so encrypting it properly means a chunked
//! authenticated-stream construction with per-chunk nonces and key handling — cryptography
//! that should not be improvised inside a recording library, even on top of an audited AEAD
//! crate. Use what is already reviewed for the job instead:
//!
//! * while recording, write to storage that is encrypted underneath: FileVault covers the
//!   whole disk; for a narrower boundary, an encrypted APFS volume or sparse bundle
//!   (`hdiutil create -encryption AES-256 -type SPARSEBUNDLE ...`) mounted for the session;
//! * for archiving or sending, record with [`Sink::Packed`] (one file) and encrypt the finished
//!   file with [`age`](https://age-encryption.org) or `gpg`, deleting the plaintext after;
//! * and redact first — what is never written does not need protecting.
//!
//! # Robustness
//!
//! Readers treat files as untrusted input. Blob sizes, frame dimensions (64 megapixels by
//! default, [`Codecs::set_max_pixels`]), delta chains, and packed chunk lengths are bounded and
//! checked before anything is allocated; the directory layout never follows symlinks or reads
//! devices; codec names taken from a file never reach a path; and all arithmetic on recorded
//! numbers saturates. A deterministic mutation fuzzer in the test suite runs every reader-side
//! tool over thousands of corrupted files. Writers flush whenever they catch up with the
//! caller, and dropping the last handle finishes the recording, so a crash or abort loses at
//! most the calls still in flight.
//!
//! # Format
//!
//! Versioned ([`FORMAT_VERSION`] major, [`FORMAT_MINOR`] minor) and append-only, in two layouts
//! with identical content (see [`Sink`]):
//!
//! * a directory: `events.jsonl` (header line + one JSON event per line),
//!   `frames/<hash>.<codec>`, `trees/<hash>.json`;
//! * a single packed file of checksummed chunks (`CUTRAJ\0\x01` magic).
//!
//! Frames are stored once per content hash, encoded by a pluggable [`FrameEncoder`] (lossless
//! QOI by default, [`RawEncoder`] for speed, the `cu-image` encoders behind the `image-codecs`
//! feature), and, since format 1.1, as tile deltas against the previous stored frame with
//! periodic keyframes ([`DeltaOptions`]). Readers accept files from newer minor versions
//! (unknown event kinds and calls are preserved as [`EventKind::Unknown`]) and reject newer
//! major versions; files written by every earlier version keep loading, which frozen fixtures
//! under `tests/fixtures` enforce.
//!
//! On a synthetic 200-step session (400 Retina screenshots of 2560×1600, 201 distinct; run
//! `cargo run --release -p cu-record --example storage_report` to reproduce):
//!
//! | configuration | size | recorder CPU | read all frames |
//! |---|---:|---:|---:|
//! | QOI, whole frames, 1 thread (format 1.0) | 117.4 MB | 2.23 s | 1.58 s |
//! | QOI, whole frames, 3 encoder threads | 117.4 MB | 1.77 s | 1.54 s |
//! | QOI, delta frames, 3 encoder threads (default) | 7.7 MB | 0.48 s | 0.23 s |
//!
//! with a median of about 2.5 µs spent on the caller's thread per recorded call.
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
mod depth;
pub mod diff;
mod error;
mod event;
mod fsio;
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
pub use depth::MAX_TREE_DEPTH;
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
