//! Stand-in for platforms without a capture backend.

use cu_core::{CaptureOptions, DisplayInfo, Error, Frame, Result};

use crate::config::CaptureConfig;
use crate::stats::CaptureStats;

fn unsupported<T>() -> Result<T> {
    Err(Error::Unsupported("screen capture is only implemented for macOS".into()))
}

pub(crate) struct Inner;

impl Inner {
    pub fn new(_config: CaptureConfig) -> Self {
        Self
    }

    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        unsupported()
    }

    pub fn capture(&self, _options: &CaptureOptions) -> Result<Frame> {
        unsupported()
    }

    pub fn stats(&self) -> CaptureStats {
        CaptureStats::default()
    }

    pub fn stop(&self) {}
}

pub(crate) fn has_permission() -> bool {
    false
}

pub(crate) fn request_permission() -> bool {
    false
}
