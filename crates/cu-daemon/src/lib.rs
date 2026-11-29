//! Wire protocol, persistent daemon and client for out-of-process control.
//!
//! A long-lived daemon holds the macOS permissions, the warm capture stream and the caches;
//! any process, in any language, connects over a local socket and drives the machine through
//! it. The protocol is specified in `PROTOCOL.md` next to this crate.
//!
//! * [`proto`] — the messages, shared by both encodings.
//! * [`codec`] — JSON and compact binary payload encodings.
//! * [`framing`] — the 12-byte frame header and a buffered frame reader.

pub mod codec;
pub mod framing;
pub mod proto;
#[cfg(unix)]
pub mod shm;

pub use codec::Encoding;
pub use proto::{
    capability, code, BatchReport, Call, ClientMessage, Event, FrameData, FrameInfo, Hello, HelloOk,
    OcrSource, Reply, ServerMessage, ShmRef, Stats, StepResult, StepStatus, Subscribe, Topic, Transport,
    VersionInfo, WireError, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION,
};
