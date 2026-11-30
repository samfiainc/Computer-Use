//! Low-latency screen capture for macOS and Windows.
//!
//! [`ScreenCapturer`] implements [`cu_core::ScreenCapture`]. Instead of asking the window server
//! for a screenshot on every call, it keeps a ScreenCaptureKit stream running per display and
//! copies each frame the system delivers into a [`FrameSlot`]. A capture is then a pointer load
//! and a reference-count bump — no syscall, no copy, no lock:
//!
//! ```no_run
//! use cu_core::{CaptureOptions, ScreenCapture};
//!
//! let screen = cu_capture::ScreenCapturer::new();
//! // First call starts the stream (a few hundred ms); later calls return from memory.
//! let options = CaptureOptions { max_age_ms: 50, ..CaptureOptions::default() };
//! let frame = screen.capture(&options)?;
//! println!("{}x{} frame #{}", frame.width, frame.height, frame.sequence);
//! # Ok::<(), cu_core::Error>(())
//! ```
//!
//! # Freshness
//!
//! ScreenCaptureKit pushes a frame whenever the screen changes and an "idle" notice when it
//! does not, so a running stream always holds the current screen contents:
//!
//! * `max_age_ms > 0` returns whatever the stream holds, immediately. The stream is the
//!   freshness guarantee; the number only matters for one-shot results (windows, or everything
//!   when [`CaptureConfig::streaming`] is off), which are reused while younger than it.
//! * `max_age_ms == 0` waits until the stream delivers or confirms a frame that was on screen
//!   *after* the call (at most about two frame intervals), and falls back to a one-shot capture
//!   if the stream stays silent for [`CaptureConfig::fresh_wait`].
//!
//! [`Frame::captured_at`](cu_core::Frame) is when the pixels were on screen, so on a static
//! screen it can be old even though the frame is current. `sequence` is unique per distinct
//! image across the whole capturer; a region cropped from a display frame shares its sequence.
//!
//! A running stream costs one buffer copy per changed frame (about a millisecond for a Retina
//! display) and nothing while the screen is still; macOS shows its screen-recording indicator
//! for as long as it runs. Streams nobody reads from or watches stop after
//! [`CaptureConfig::idle_stop`] and restart on the next capture.
//!
//! With [`CopyMode::OnDemand`] a stream copies nothing by itself: it keeps the newest capture
//! buffer and copies it when a capture first asks for that frame (later captures of the same
//! frame share the copy), and [`ScreenCapturer::with_frame`] reads it in place.
//!
//! # Targets
//!
//! * Displays come from the stream, scaled by ScreenCaptureKit when `max_dimension` is set (one
//!   stream per display / size / cursor combination, see [`CaptureConfig::max_streams`]).
//! * Regions are cropped from the native-resolution streams of the displays they lie on and
//!   clipped to them. A region spanning displays is assembled at the highest pixel density
//!   involved; parts of its bounding box that no display covers are transparent. The returned
//!   frame's `bounds` say exactly what was captured.
//! * Windows are one-shot `SCScreenshotManager` captures of the window alone, without shadow,
//!   or, with [`CaptureConfig::window_streams`], frames from a persistent stream of that window
//!   (which keeps showing the window's own pixels while other windows cover it).
//!
//! # Changes
//!
//! The streams know when the screen changes, so nothing has to poll for it:
//! [`ScreenCapturer::watch`] returns a [`ChangeSignal`] to block on,
//! [`ScreenCapturer::on_change`] registers a callback, and each [`FrameChange`] carries the
//! rectangles the window server redrew when the system reports them.
//!
//! ```no_run
//! use std::time::Duration;
//! use cu_core::CaptureOptions;
//!
//! let screen = cu_capture::ScreenCapturer::new();
//! let signal = screen.watch(&CaptureOptions::default())?;
//! // ... click something ...
//! // Wait until the main display has been still for 150 ms, at most 2 s.
//! let settled = signal.wait_quiet(Duration::from_millis(150), Duration::from_secs(2));
//! # let _ = settled;
//! # Ok::<(), cu_core::Error>(())
//! ```
//!
//! # Permission
//!
//! Capturing needs Screen Recording. Nothing here prompts on its own: without the permission
//! every capture returns [`Error::PermissionDenied`](cu_core::Error) and [`request_permission`]
//! is the only call that can show the system dialog. [`ScreenCapture::displays`] needs none.
//!
//! # Windows
//!
//! The same API, backed by:
//!
//! * **DXGI Desktop Duplication** for displays: one background thread per display blocks in
//!   `AcquireNextFrame`, copies only the moved and dirty rectangles the system reports into a
//!   CPU-readable staging texture, and serves every stream of that display (each size, with or
//!   without the pointer) from it. Those rectangles are the [`FrameChange`] dirty rectangles; a
//!   wait that times out confirms the held frame for `max_age_ms == 0`. Rotated displays are
//!   turned upright and `max_dimension` is a box-filter downscale on the CPU (buffers reused).
//!   The pointer, when asked for, is drawn from the shape the duplication reports. Lost access
//!   (UAC or lock screen, mode change) recreates the duplication; a display that changed shape
//!   ends its streams, which the next capture restarts.
//! * **Windows.Graphics.Capture** for windows (the window alone, covered parts included, no
//!   shadow), one-shot or, with [`CaptureConfig::window_streams`], a persistent session; window
//!   bounds are DWM's extended frame bounds. `PrintWindow` is the fallback.
//! * **GDI `BitBlt`** for one-shot display captures (`streaming == false`, remote sessions where
//!   duplication is unavailable, and fresh-capture fallbacks).
//!
//! Coordinates: the process is made Per-Monitor-DPI-Aware-V2; a monitor with physical rectangle
//! (x, y, w, h) and scale s = dpi / 96 covers (x / s, y / s, w / s, h / s) in global points, and
//! [`Frame`] pixels are physical. Display ids are the `n` of `\\.\DISPLAYn`; window ids are
//! window handles. There is no permission to grant: [`has_permission`] and
//! [`request_permission`] return true, and a secure desktop (UAC prompt, lock screen) is
//! reported as [`Error::PermissionDenied`](cu_core::Error). [`CaptureConfig::exclude_own_windows`]
//! and [`CaptureConfig::color_space`] have no effect there.
//!
//! On other platforms everything compiles and returns [`Error::Unsupported`](cu_core::Error).

// The producer side of the engine (publishing, idle stop, failure reporting) is only driven by
// the macOS and Windows backends.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

mod change;
mod config;
mod engine;
pub mod layout;
// Platform-free helpers of the Windows backend, unit-tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
mod monitor_map;
pub mod pixels;
mod slot;
mod stats;
#[cfg_attr(not(windows), allow(dead_code))]
mod transform;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos::{self as imp, MacPlatform as NativePlatform};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use crate::windows::{self as imp, WinPlatform as NativePlatform};

#[cfg(any(test, not(any(target_os = "macos", windows))))]
mod unsupported;
#[cfg(not(any(target_os = "macos", windows)))]
use unsupported::{self as imp, UnsupportedPlatform as NativePlatform};

use cu_core::{CaptureOptions, DisplayInfo, Frame, Result, ScreenCapture};

pub use change::{ChangeSignal, ChangeSubscription, FrameChange, FrameSource, Wake};
pub use config::{CaptureConfig, ColorSpace, CopyMode, ScreenCapturerBuilder};
pub use slot::{FrameMeta, FrameSlot, FrameView, PixelSource};
pub use stats::CaptureStats;

/// Whether this process currently has the Screen Recording permission. Never prompts.
///
/// A grant is cached for the life of the process; a denial is re-checked at most twice a
/// second. macOS usually only reports a new grant after the process restarts. Always true on
/// Windows, which has no such permission.
pub fn has_permission() -> bool {
    imp::has_permission()
}

/// Ask the user for the Screen Recording permission and report whether it is granted.
///
/// This is the only function in the crate that can show the system prompt, and it does so at
/// most once per process; later calls just report the current state. Always true on Windows.
pub fn request_permission() -> bool {
    imp::request_permission()
}

/// Screen capture backed by persistent ScreenCaptureKit streams. See the [crate docs](crate).
///
/// Cheap to create: nothing starts until the first capture. Share one instance (it is
/// `Send + Sync`); each instance runs its own streams, which stop when it is dropped.
pub struct ScreenCapturer {
    config: CaptureConfig,
    inner: engine::Engine<NativePlatform>,
}

impl ScreenCapturer {
    /// A capturer with the default configuration.
    pub fn new() -> Self {
        Self::with_config(CaptureConfig::default())
    }

    /// Start building a capturer with a custom configuration.
    pub fn builder() -> ScreenCapturerBuilder {
        ScreenCapturerBuilder::default()
    }

    /// A capturer with `config`, with out-of-range values clamped
    /// (see [`CaptureConfig::normalized`]).
    pub fn with_config(config: CaptureConfig) -> Self {
        let config = config.normalized();
        Self { inner: engine::Engine::new(imp::platform(), config.clone()), config }
    }

    /// The configuration in effect.
    pub fn config(&self) -> &CaptureConfig {
        &self.config
    }

    /// Counters and latencies accumulated since this capturer was created.
    pub fn stats(&self) -> CaptureStats {
        self.inner.stats()
    }

    /// Stop every running stream and drop cached frames. The next capture restarts what it
    /// needs, paying the stream start-up cost again.
    pub fn stop_streams(&self) {
        self.inner.stop();
    }

    /// See [`has_permission`].
    pub fn has_permission(&self) -> bool {
        has_permission()
    }

    /// Capture like [`ScreenCapture::capture`], but lend the pixels to `visit` instead of
    /// returning an owned [`Frame`].
    ///
    /// With [`CopyMode::OnDemand`], a display capture served by a stream is read where
    /// ScreenCaptureKit keeps it: no copy at all. The view is then in the buffer's native layout
    /// (BGRA, padded rows) whatever [`CaptureConfig::pixel_format`] says; check `view.format`.
    /// Every other case captures normally and lends that frame.
    ///
    /// `visit` should be quick and must not capture from this capturer with `max_age_ms == 0`:
    /// it may be holding the buffer the next frame needs.
    pub fn with_frame<R>(
        &self,
        options: &CaptureOptions,
        visit: impl FnOnce(FrameView<'_>) -> R,
    ) -> Result<R> {
        let mut visit = Some(visit);
        let mut result = None;
        self.inner.with_frame(options, &mut |view| {
            if let Some(visit) = visit.take() {
                result = Some(visit(view));
            }
        })?;
        result.ok_or_else(|| cu_core::Error::other("capture produced no frame"))
    }

    /// Call `callback` for every frame with new pixels that any stream of this capturer
    /// delivers, until the returned subscription is dropped. Registering starts nothing: streams
    /// run while captures or [`watch`](Self::watch) keep them running.
    ///
    /// The callback runs on the capture thread, between the system delivering a frame and the
    /// frame becoming visible to waiting captures: keep it short (set a flag, send on a channel)
    /// and do not capture with `max_age_ms == 0` from inside it.
    pub fn on_change(&self, callback: impl Fn(&FrameChange) + Send + Sync + 'static) -> ChangeSubscription {
        self.inner.on_change(callback)
    }

    /// A waitable handle on changes from every stream of this capturer. Starts nothing.
    pub fn changes(&self) -> ChangeSignal {
        self.inner.changes()
    }

    /// Watch `options.target` for changes: start the stream(s) a capture with these options
    /// would use, keep them running (exempt from [`CaptureConfig::idle_stop`]) while the
    /// returned signal is alive, and report their changed frames through it.
    ///
    /// * A display reports every changed frame of that display.
    /// * A region reports changes whose dirty rectangles touch it (all changes of its displays
    ///   when the system does not report dirty rectangles).
    /// * A window gets its own stream, which also sees changes while the window is covered.
    ///
    /// Needs the Screen Recording permission and [`CaptureConfig::streaming`]. If a watched
    /// stream ends (displays reconfigured, window closed or resized, stream evicted by
    /// [`CaptureConfig::max_streams`]), waits return [`Wake::Stopped`]; call `watch` again.
    pub fn watch(&self, options: &CaptureOptions) -> Result<ChangeSignal> {
        self.inner.watch(options)
    }
}

impl Default for ScreenCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ScreenCapturer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenCapturer").field("config", &self.config).finish_non_exhaustive()
    }
}

impl ScreenCapture for ScreenCapturer {
    /// Displays, bounds in global points. Needs no permission. Never an empty `Ok`: while every
    /// display is asleep (display sleep, usually with the lock screen) CoreGraphics reports no
    /// *active* display, and the online displays are listed instead; `NotFound` only when the
    /// session has no display at all.
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        self.inner.displays()
    }

    /// Capture `options.target`. See the [crate docs](crate) for how `max_age_ms`,
    /// `max_dimension` and each target are handled.
    ///
    /// Errors: `PermissionDenied(ScreenRecording)` without the permission, `NotFound` for an
    /// unknown display or window or a region off every display, `InvalidArgument` for an empty
    /// region or a zero `max_dimension`.
    fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        self.inner.capture(options)
    }

    /// `Some(`[`has_permission()`]`)` on macOS (a preflight check that never prompts, with the
    /// same caching) and on Windows (always `true`: there is no capture permission). `None` on
    /// other platforms, where capture is unsupported rather than denied.
    fn has_permission(&self) -> Option<bool> {
        cfg!(any(target_os = "macos", windows)).then(has_permission)
    }
}

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ScreenCapturer>();
    assert_send_sync::<FrameSlot>();
};
