//! Errors for reading and writing trajectories.

use std::io;

/// Errors raised by trajectory I/O, decoding, and tooling.
///
/// Backend-facing code (the recording and replay backends) still returns [`cu_core::Error`];
/// this type converts into it via `From`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RecordError {
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// The file or directory is not a trajectory (bad magic, missing header).
    #[error("not a trajectory: {0}")]
    NotATrajectory(String),
    /// The trajectory was written by a newer, incompatible format version.
    #[error("unsupported trajectory format version {found} (this build reads up to {supported})")]
    UnsupportedVersion { found: u32, supported: u32 },
    /// A frame or tree blob is missing (not recorded, dropped, or lost to corruption).
    #[error("missing blob {0}")]
    MissingBlob(String),
    /// A blob was present but its bytes are damaged or undecodable.
    #[error("corrupt data: {0}")]
    Corrupt(String),
    /// No codec is registered under the name a frame blob was written with.
    #[error("unknown frame codec {0:?}")]
    UnknownCodec(String),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// The background writer has stopped (after an earlier error or `finish`).
    #[error("recorder is closed")]
    Closed,
}

/// Shorthand for results in this crate.
pub type Result<T, E = RecordError> = std::result::Result<T, E>;

impl From<RecordError> for cu_core::Error {
    fn from(e: RecordError) -> Self {
        match e {
            RecordError::Io(io) => cu_core::Error::Io(io),
            RecordError::MissingBlob(m) => cu_core::Error::NotFound(format!("recorded blob {m}")),
            RecordError::InvalidArgument(m) => cu_core::Error::InvalidArgument(m),
            other => cu_core::Error::Other(other.to_string()),
        }
    }
}
