use std::sync::mpsc::TrySendError;

/// Errors produced by a realtime session or its local adapters.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(transparent)]
    Core(#[from] cu_core::Error),
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    #[error("realtime provider is disconnected")]
    Disconnected,
    #[error("realtime command queue is full; command was dropped")]
    QueueFull,
    #[error("realtime provider: {0}")]
    Provider(String),
    #[error("session was interrupted")]
    Interrupted,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Result type used by this crate.
pub type Result<T> = std::result::Result<T, Error>;

impl<T> From<TrySendError<T>> for Error {
    fn from(error: TrySendError<T>) -> Self {
        match error {
            TrySendError::Full(_) => Error::QueueFull,
            TrySendError::Disconnected(_) => Error::Disconnected,
        }
    }
}
