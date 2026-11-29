//! Waiting for the screen to stop changing.
//!
//! With the `wait` feature (on by default) settles run on `cu-wait`'s tracker, which tells
//! real change from carets, clocks and spinners, polls adaptively and honours the kill
//! switch. Without it a small frame-polling loop local to this crate does the job. Both need
//! Screen Recording; without it the wait degrades to a fixed pause.

use std::time::Duration;

use cu_core::{Frame, Rect};

/// How [`Computer::settle`](crate::Computer::settle) and
/// [`Computer::act`](crate::Computer::act) decide the screen is stable.
///
/// ```
/// use std::time::Duration;
/// use computer_use::SettleOptions;
///
/// // A slow app: allow five seconds, and require half a second of calm.
/// let patient = SettleOptions { quiet: Duration::from_millis(500), ..SettleOptions::with_timeout(Duration::from_secs(5)) };
/// assert_eq!(patient.min_wait, Duration::ZERO);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SettleOptions {
    /// Give up (returning `settled: false`) after this long. Default 2 s.
    pub timeout: Duration,
    /// The screen must show no significant change for this long. Default 100 ms.
    pub quiet: Duration,
    /// Never return before this much time has passed, however calm the screen looks.
    /// Default zero.
    pub min_wait: Duration,
    /// After an action ([`Computer::act`](crate::Computer::act) and auto-settle): while
    /// nothing has changed at all, wait at least this long for a change to begin before
    /// concluding that none will. Default 250 ms. A plain
    /// [`settle`](crate::Computer::settle) does not use it.
    pub reaction_window: Duration,
    /// Pause between captures in the built-in loop (the `wait` feature polls adaptively
    /// instead). Default 10 ms.
    pub interval: Duration,
    /// How long to sleep instead when the screen cannot be captured (no Screen Recording
    /// permission). Default 150 ms.
    pub blind_wait: Duration,
}

impl Default for SettleOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(2),
            quiet: Duration::from_millis(100),
            min_wait: Duration::ZERO,
            reaction_window: Duration::from_millis(250),
            interval: Duration::from_millis(10),
            blind_wait: Duration::from_millis(150),
        }
    }
}

impl SettleOptions {
    /// The defaults with a different timeout.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self { timeout, ..Self::default() }
    }

    /// As fast as a settle can be: one frame interval of calm and no reaction window. For
    /// UIs known to react within a frame, and for tests.
    pub fn quick() -> Self {
        Self { quiet: Duration::from_millis(16), reaction_window: Duration::ZERO, ..Self::default() }
    }
}

/// The outcome of a settle.
#[derive(Debug, Clone)]
pub struct Settled {
    /// The screen was stable when the wait ended. False means the timeout hit while it was
    /// still changing (a video, a spinner), the kill switch fired, or the screen could not
    /// be watched.
    pub settled: bool,
    /// The screen changed at some point during the wait. For
    /// [`Computer::act`](crate::Computer::act) the comparison starts from a frame taken
    /// before the action, so false means the action had no visible effect.
    pub changed: bool,
    /// Bounding box of what changed, in global points, when the engine reports it (the
    /// `wait` feature does).
    pub changed_bounds: Option<Rect>,
    /// How long the wait took.
    pub elapsed: Duration,
    /// Frames captured while waiting.
    pub frames: u32,
    /// The last frame seen: the settled screen, ready to encode or OCR. `None` when the
    /// screen could not be captured.
    pub frame: Option<Frame>,
}
