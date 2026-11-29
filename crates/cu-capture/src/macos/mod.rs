//! The macOS [`Platform`]: ScreenCaptureKit streams and screenshots, CoreGraphics fallbacks.

mod cg;
mod clock;
mod cursor;
mod display;
mod main_thread;
mod permission;
mod pixel_buffer;
mod sck;

use std::sync::{Arc, Weak};

use cu_core::{DisplayInfo, Error, Frame, Rect, Result};
use objc2::rc::autoreleasepool;

pub(crate) use permission::{has_permission, request_permission};

use crate::config::CaptureConfig;
use crate::engine::{Platform, StreamShared};

/// Every method drains its own autorelease pool: callers are arbitrary Rust threads that have
/// none, and Objective-C temporaries would otherwise pile up until the thread exits.
#[derive(Default)]
pub(crate) struct MacPlatform {
    content: sck::ContentCache,
}

pub(crate) fn platform() -> MacPlatform {
    MacPlatform::default()
}

/// Run a ScreenCaptureKit one-shot, falling back to a CoreGraphics capture when ScreenCaptureKit
/// is too old or fails for a reason other than "not allowed" / "no such thing".
fn with_fallback(
    via_sck: impl FnOnce() -> Result<Frame>,
    via_cg: impl FnOnce() -> Result<Frame>,
) -> Result<Frame> {
    let sck_result = if sck::supported() && sck::has_screenshot_manager() {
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

    fn refresh_interval(&self, display: u32) -> Option<std::time::Duration> {
        display::refresh_interval(display)
    }

    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        autoreleasepool(|_| display::query())
    }

    fn displays_changed(&self) {
        autoreleasepool(|_| self.content.clear());
    }

    fn on_reconfiguration(&self, listener: Weak<dyn Fn() + Send + Sync>) {
        display::add_listener(listener);
    }

    fn start_stream(&self, shared: &Arc<StreamShared>, config: &CaptureConfig) -> Result<Self::Stream> {
        autoreleasepool(|_| {
            let started = sck::Stream::start(shared, config, &self.content);
            if matches!(&started, Err(error) if !matches!(error, Error::PermissionDenied(_))) {
                // The cached display / window object may be what the system rejected; look
                // everything up again for the next attempt.
                self.content.clear();
            }
            started
        })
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
        autoreleasepool(|_| {
            with_fallback(
                || sck::display_shot(&self.content, id, bounds, size, show_cursor, config, sequence),
                || {
                    let image = cg::display_image(id)?;
                    let cursor = show_cursor.then(cursor::current).flatten();
                    let format = config.pixel_format;
                    cg::image_to_frame(&image, size.0, size.1, bounds, format, sequence, cursor.as_ref())
                },
            )
        })
    }

    fn window_bounds(&self, window: u32) -> Option<Rect> {
        autoreleasepool(|_| cg::window_bounds(window))
    }

    fn window_scale(&self, window: u32, config: &CaptureConfig) -> Option<f64> {
        if sck::supported() && sck::has_screenshot_manager() && permission::has_permission() {
            autoreleasepool(|_| sck::window_scale(&self.content, window, config.timeout))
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
        autoreleasepool(|_| {
            with_fallback(
                || sck::window_shot(&self.content, window, bounds, size, show_cursor, config, sequence),
                || {
                    let image = cg::window_image(window)?;
                    let cursor = show_cursor.then(cursor::current).flatten();
                    let format = config.pixel_format;
                    cg::image_to_frame(&image, size.0, size.1, bounds, format, sequence, cursor.as_ref())
                },
            )
        })
    }
}
