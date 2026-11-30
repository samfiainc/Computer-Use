//! Stand-in [`Platform`] for systems without a capture backend.

use std::sync::Arc;

use cu_core::{DisplayInfo, Error, Frame, Rect, Result};

use crate::config::CaptureConfig;
use crate::engine::{Platform, StreamShared};

fn unsupported<T>() -> Result<T> {
    Err(Error::Unsupported("screen capture is only implemented for macOS and Windows".into()))
}

pub(crate) struct UnsupportedPlatform;

#[cfg_attr(any(target_os = "macos", windows), allow(dead_code))]
pub(crate) fn platform() -> UnsupportedPlatform {
    UnsupportedPlatform
}

impl Platform for UnsupportedPlatform {
    type Stream = ();

    fn ensure_permission(&self) -> Result<()> {
        unsupported()
    }

    fn display_generation(&self) -> u64 {
        0
    }

    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        unsupported()
    }

    fn displays_changed(&self) {}

    fn start_stream(&self, _: &Arc<StreamShared>, _: &CaptureConfig) -> Result<()> {
        unsupported()
    }

    fn display_shot(
        &self,
        _: &DisplayInfo,
        _: (u32, u32),
        _: bool,
        _: &CaptureConfig,
        _: u64,
    ) -> Result<Frame> {
        unsupported()
    }

    fn window_bounds(&self, _: u32) -> Option<Rect> {
        None
    }

    fn window_scale(&self, _: u32, _: &CaptureConfig) -> Option<f64> {
        None
    }

    fn window_shot(
        &self,
        _: u32,
        _: Rect,
        _: (u32, u32),
        _: bool,
        _: &CaptureConfig,
        _: u64,
    ) -> Result<Frame> {
        unsupported()
    }
}

#[cfg_attr(any(target_os = "macos", windows), allow(dead_code))]
pub(crate) fn has_permission() -> bool {
    false
}

#[cfg_attr(any(target_os = "macos", windows), allow(dead_code))]
pub(crate) fn request_permission() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use cu_core::{CaptureOptions, CaptureTarget, WindowId};

    #[test]
    fn everything_reports_unsupported() {
        let engine = Engine::new(UnsupportedPlatform, CaptureConfig::default());
        assert!(matches!(engine.displays(), Err(Error::Unsupported(_))));
        for target in [
            CaptureTarget::MainDisplay,
            CaptureTarget::Window(WindowId(1)),
            CaptureTarget::Region(Rect::new(0.0, 0.0, 10.0, 10.0)),
        ] {
            for max_age_ms in [0, 100] {
                let options = CaptureOptions { target, max_age_ms, ..CaptureOptions::default() };
                assert!(matches!(engine.capture(&options), Err(Error::Unsupported(_))), "{target:?}");
            }
        }
        assert_eq!(engine.stats(), crate::CaptureStats::default());
        engine.stop();
        assert!(!has_permission() && !request_permission());
    }
}
