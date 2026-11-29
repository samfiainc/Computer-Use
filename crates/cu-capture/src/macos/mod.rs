//! The macOS [`Platform`]: ScreenCaptureKit streams and screenshots, CoreGraphics fallbacks.

mod cg;
mod clock;
mod display;
mod permission;
mod pixel_buffer;
mod sck;

use std::sync::Arc;

use cu_core::{DisplayInfo, Error, Frame, Rect, Result};

pub(crate) use permission::{has_permission, request_permission};

use crate::config::CaptureConfig;
use crate::engine::{Platform, StreamShared};

#[derive(Default)]
pub(crate) struct MacPlatform {
    content: sck::ContentCache,
}

pub(crate) fn platform() -> MacPlatform {
    MacPlatform::default()
}

/// Run a ScreenCaptureKit one-shot, falling back to a CoreGraphics capture when ScreenCaptureKit
/// is too old or fails for a reason other than "not allowed" / "no such thing".
fn with_fallback(via_sck: impl FnOnce() -> Result<Frame>, via_cg: impl FnOnce() -> Result<Frame>) -> Result<Frame> {
    let sck_result = if sck::has_screenshot_manager() {
        via_sck()
    } else {
        Err(Error::Unsupported("SCScreenshotManager needs macOS 14".into()))
    };
    match sck_result {
        Ok(frame) => Ok(frame),
        Err(error @ (Error::PermissionDenied(_) | Error::NotFound(_))) => Err(error),
        // Report the ScreenCaptureKit error if the fallback does no better.
        Err(sck_error) => via_cg().map_err(|_| sck_error),
    }
}

impl Platform for MacPlatform {
    type Stream = sck::Stream;

    fn ensure_permission(&self) -> Result<()> {
        permission::ensure()
    }

    fn display_generation(&self) -> u64 {
        display::generation()
    }

    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        display::query()
    }

    fn displays_changed(&self) {
        self.content.clear();
    }

    fn start_stream(
        &self,
        shared: &Arc<StreamShared>,
        _display: &DisplayInfo,
        config: &CaptureConfig,
    ) -> Result<Self::Stream> {
        sck::Stream::start(shared, config, &self.content)
    }

    fn display_shot(
        &self,
        display: &DisplayInfo,
        size: (u32, u32),
        show_cursor: bool,
        config: &CaptureConfig,
        sequence: u64,
    ) -> Result<Frame> {
        let (id, bounds) = (display.id.0, display.bounds);
        with_fallback(
            || sck::display_shot(&self.content, id, bounds, size, show_cursor, config, sequence),
            || {
                let image = cg::display_image(id)?;
                cg::image_to_frame(&image, size.0, size.1, bounds, config.pixel_format, sequence)
            },
        )
    }

    fn window_bounds(&self, window: u32) -> Option<Rect> {
        cg::window_bounds(window)
    }

    fn window_scale(&self, window: u32, config: &CaptureConfig) -> Option<f64> {
        if sck::has_screenshot_manager() && permission::has_permission() {
            sck::window_scale(&self.content, window, config.timeout)
        } else {
            None
        }
    }

    fn window_shot(
        &self,
        window: u32,
        bounds: Rect,
        size: (u32, u32),
        show_cursor: bool,
        config: &CaptureConfig,
        sequence: u64,
    ) -> Result<Frame> {
        with_fallback(
            || sck::window_shot(&self.content, window, bounds, size, show_cursor, config, sequence),
            || {
                let image = cg::window_image(window)?;
                cg::image_to_frame(&image, size.0, size.1, bounds, config.pixel_format, sequence)
            },
        )
    }
}
