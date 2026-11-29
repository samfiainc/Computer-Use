//! Waiting for the screen to stop changing.
//!
//! This is a small frame-polling settle local to the facade: capture, compare with the
//! previous frame, stop once consecutive frames match. It needs Screen Recording; without it
//! the wait degrades to a fixed pause.

use std::time::Duration;

use cu_core::Frame;

/// How [`Computer::settle`](crate::Computer::settle) decides the screen is stable.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SettleOptions {
    /// Give up (returning `settled: false`) after this long. Default 2 s.
    pub timeout: Duration,
    /// Pause between captures. Default 10 ms; a streaming capturer adds its own wait for the
    /// next frame.
    pub interval: Duration,
    /// Never return before this much time has passed, however calm the screen looks - for
    /// UIs that react after a delay. Default zero.
    pub min_wait: Duration,
    /// How frames are compared and how many calm frames are required.
    pub detector: cu_image::SettleOptions,
    /// How long to sleep instead when the screen cannot be captured (no Screen Recording
    /// permission). Default 150 ms.
    pub blind_wait: Duration,
}

impl Default for SettleOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(2),
            interval: Duration::from_millis(10),
            min_wait: Duration::ZERO,
            detector: cu_image::SettleOptions::default(),
            blind_wait: Duration::from_millis(150),
        }
    }
}

impl SettleOptions {
    /// The defaults with a different timeout.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self { timeout, ..Self::default() }
    }
}

/// The outcome of a settle.
#[derive(Debug, Clone)]
pub struct Settled {
    /// The screen was stable when the wait ended. False means the timeout hit while it was
    /// still changing (a video, a spinner), or that the screen could not be watched.
    pub settled: bool,
    /// The screen changed at some point during the wait. For
    /// [`Computer::act`](crate::Computer::act) the comparison starts from a frame taken
    /// before the action, so false means the action had no visible effect.
    pub changed: bool,
    /// How long the wait took.
    pub elapsed: Duration,
    /// Frames captured while waiting.
    pub frames: u32,
    /// The last frame seen: the settled screen, ready to encode or OCR. `None` when the
    /// screen could not be captured.
    pub frame: Option<Frame>,
}
