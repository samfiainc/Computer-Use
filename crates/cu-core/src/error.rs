use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A macOS privacy (TCC) permission the toolkit may need.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    ScreenRecording,
    Accessibility,
    InputMonitoring,
    Automation,
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Permission::ScreenRecording => "Screen Recording",
            Permission::Accessibility => "Accessibility",
            Permission::InputMonitoring => "Input Monitoring",
            Permission::Automation => "Automation",
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("permission denied: {0} (grant it in System Settings > Privacy & Security)")]
    PermissionDenied(Permission),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("timed out after {0:?}: {1}")]
    Timeout(Duration, String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("invalid argument: {0}")]
    InvalidArgument(String),
    /// The element handle no longer refers to a live UI element.
    #[error("stale element: {0}")]
    StaleElement(String),
    /// A safety policy refused the action.
    #[error("blocked by policy: {0}")]
    Blocked(String),
    /// The caller cancelled the operation (kill switch, client cancel, interrupt).
    #[error("cancelled: {0}")]
    Cancelled(String),
    #[error("platform error {code}: {message}")]
    Platform { code: i64, message: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn platform(code: impl Into<i64>, message: impl Into<String>) -> Self {
        Error::Platform { code: code.into(), message: message.into() }
    }

    pub fn other(message: impl Into<String>) -> Self {
        Error::Other(message.into())
    }

    /// A stable machine-readable code, for wire protocols and FFI.
    pub fn code(&self) -> &'static str {
        match self {
            Error::PermissionDenied(_) => "permission_denied",
            Error::NotFound(_) => "not_found",
            Error::Timeout(..) => "timeout",
            Error::Unsupported(_) => "unsupported",
            Error::InvalidArgument(_) => "invalid_argument",
            Error::StaleElement(_) => "stale_element",
            Error::Blocked(_) => "blocked",
            Error::Cancelled(_) => "cancelled",
            Error::Platform { .. } => "platform",
            Error::Io(_) => "io",
            Error::Other(_) => "other",
        }
    }
}
