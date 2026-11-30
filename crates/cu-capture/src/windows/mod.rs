//! The Windows [`Platform`]: DXGI Desktop Duplication streams for displays, Windows.Graphics.Capture
//! for windows, GDI (`BitBlt`, `PrintWindow`) one-shots and fallbacks.
//!
//! Coordinates follow the toolkit's Windows convention (see `monitor_map`): the process is made
//! Per-Monitor-DPI-Aware-V2 and a monitor's physical rectangle divided by its scale is its
//! rectangle in global points.

mod d3d;
mod display;
mod dupl;
mod error;
mod gdi;
mod wgc;
mod window;

use std::sync::Arc;
use std::time::Duration;

use cu_core::{DisplayInfo, Error, Frame, Rect, Result};

use crate::config::CaptureConfig;
use crate::engine::{Platform, StreamShared};
use crate::FrameSource;

/// Windows has no capture permission: reading the screen of one's own session is allowed.
pub(crate) fn has_permission() -> bool {
    true
}

/// Nothing to ask for on Windows; always granted.
pub(crate) fn request_permission() -> bool {
    true
}

pub(crate) struct WinPlatform {
    hubs: Arc<dupl::Hubs>,
}

pub(crate) fn platform() -> WinPlatform {
    display::ensure_dpi_awareness();
    WinPlatform { hubs: dupl::Hubs::global() }
}

/// A running stream: a display fed by Desktop Duplication or a window fed by
/// Windows.Graphics.Capture. Dropping it stops it.
pub(crate) enum Stream {
    Display(#[allow(dead_code)] dupl::Stream),
    Window(#[allow(dead_code)] wgc::Stream),
}

impl Platform for WinPlatform {
    type Stream = Stream;

    fn ensure_permission(&self) -> Result<()> {
        Ok(())
    }

    fn display_generation(&self) -> u64 {
        display::generation()
    }

    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        display::query()
    }

    fn displays_changed(&self) {}

    fn refresh_interval(&self, display: u32) -> Option<Duration> {
        display::refresh_interval(display)
    }

    fn start_stream(&self, shared: &Arc<StreamShared>, config: &CaptureConfig) -> Result<Self::Stream> {
        match shared.key.source {
            FrameSource::Display(_) => dupl::Stream::start(&self.hubs, shared, config).map(Stream::Display),
            FrameSource::Window(_) => {
                if !wgc::supported() {
                    return Err(Error::Unsupported("Windows.Graphics.Capture is not available".into()));
                }
                wgc::Stream::start(shared, config).map(Stream::Window)
            }
        }
    }

    fn display_shot(
        &self,
        display: &DisplayInfo,
        size: (u32, u32),
        show_cursor: bool,
        config: &CaptureConfig,
        sequence: u64,
    ) -> Result<Frame> {
        let monitor = display::monitor(display.id.0)?;
        gdi::screen_shot(monitor.rect, display.bounds, size, show_cursor, config.pixel_format, sequence)
    }

    fn window_bounds(&self, window: u32) -> Option<Rect> {
        window::bounds(window)
    }

    fn window_scale(&self, window: u32, _config: &CaptureConfig) -> Option<f64> {
        window::scale(window)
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
        let hwnd = window::hwnd(window);
        let frame = window::frame(hwnd).ok_or_else(|| Error::NotFound(format!("window {window}")))?;
        if window::is_minimized(hwnd) {
            return Err(Error::Unsupported(format!(
                "window {window} is minimized and shows nothing to capture"
            )));
        }
        let via_wgc = if wgc::supported() {
            wgc::window_shot(hwnd, bounds, size, show_cursor, config, sequence)
        } else {
            Err(Error::Unsupported("Windows.Graphics.Capture is not available".into()))
        };
        match via_wgc {
            Ok(frame) => Ok(frame),
            Err(error @ (Error::PermissionDenied(_) | Error::NotFound(_))) => Err(error),
            // Report the Windows.Graphics.Capture error if the fallback does no better.
            Err(wgc_error) => gdi::print_window(hwnd, frame, bounds, size, config.pixel_format, sequence)
                .map_err(|_| wgc_error),
        }
    }
}
