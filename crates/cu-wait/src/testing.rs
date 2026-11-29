//! Test support: a screen whose contents follow a script on a [`ManualClock`], and helpers
//! for painting small frames. Used by this crate's tests and available to crates that build
//! on it, so their settle and wait logic can be tested deterministically too.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{
    Backend, CaptureOptions, DisplayId, DisplayInfo, Frame, PixelFormat, Rect, Result, ScreenCapture,
};

use crate::clock::{Clock, ManualClock};

pub mod forwarding;
pub mod fuzz;

/// A frame filled with one BGRA colour.
pub fn solid(width: u32, height: u32, bounds: Rect, bgra: [u8; 4]) -> Frame {
    let data: Vec<u8> = bgra.iter().copied().cycle().take(width as usize * height as usize * 4).collect();
    Frame::new(width, height, width as usize * 4, PixelFormat::Bgra8, bounds, data)
}

/// A copy of `frame` with `rect` (global points, rounded outward to pixels) filled with
/// `bgra`.
pub fn paint(frame: &Frame, rect: Rect, bgra: [u8; 4]) -> Frame {
    let mut data = frame.data.to_vec();
    let (sx, sy) = (frame.scale_x(), frame.scale_y());
    let clamp = |v: f64, max: u32| v.clamp(0.0, f64::from(max)) as usize;
    let x0 = clamp(((rect.x - frame.bounds.x) * sx + 1e-6).floor(), frame.width);
    let x1 = clamp(((rect.right() - frame.bounds.x) * sx - 1e-6).ceil(), frame.width);
    let y0 = clamp(((rect.y - frame.bounds.y) * sy + 1e-6).floor(), frame.height);
    let y1 = clamp(((rect.bottom() - frame.bounds.y) * sy - 1e-6).ceil(), frame.height);
    for y in y0..y1 {
        for px in data[y * frame.stride + x0 * 4..y * frame.stride + x1 * 4].as_chunks_mut::<4>().0.iter_mut()
        {
            px.copy_from_slice(&bgra);
        }
    }
    Frame::new(frame.width, frame.height, frame.stride, frame.format, frame.bounds, data)
}

type Script = Box<dyn Fn(Duration) -> Frame + Send + Sync>;

/// A [`ScreenCapture`] whose contents are a function of virtual time.
pub struct ScriptedScreen {
    clock: ManualClock,
    script: Script,
    capture_cost: Duration,
    captures: AtomicU64,
}

impl ScriptedScreen {
    /// The screen shows `script(now)`.
    pub fn new(clock: &ManualClock, script: impl Fn(Duration) -> Frame + Send + Sync + 'static) -> Self {
        Self {
            clock: clock.clone(),
            script: Box::new(script),
            capture_cost: Duration::ZERO,
            captures: AtomicU64::new(0),
        }
    }

    /// The screen shows the frame of the latest entry whose time has been reached; before
    /// the first entry's time it shows the first frame. Panics if `timeline` is empty.
    pub fn timeline(clock: &ManualClock, mut timeline: Vec<(Duration, Frame)>) -> Self {
        assert!(!timeline.is_empty(), "timeline needs at least one frame");
        timeline.sort_by_key(|(at, _)| *at);
        Self::new(clock, move |now| {
            let i = timeline.partition_point(|(at, _)| *at <= now);
            timeline[i.saturating_sub(1)].1.clone()
        })
    }

    /// Make every capture take this long on the virtual clock (the frame shows the screen as
    /// it was when the capture began).
    pub fn with_capture_cost(mut self, cost: Duration) -> Self {
        self.capture_cost = cost;
        self
    }

    /// How many captures have been taken.
    pub fn captures(&self) -> u64 {
        self.captures.load(Ordering::SeqCst)
    }

    /// A backend that captures from `screen` and delegates everything else to `mock`.
    pub fn backend(screen: &Arc<ScriptedScreen>, mock: &MockComputer) -> Backend {
        Backend { screen: screen.clone(), ..mock.backend() }
    }
}

impl ScreenCapture for ScriptedScreen {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        let frame = (self.script)(self.clock.now());
        Ok(vec![DisplayInfo {
            id: DisplayId(1),
            bounds: frame.bounds,
            scale: frame.scale_x(),
            is_main: true,
            name: None,
        }])
    }

    fn capture(&self, _options: &CaptureOptions) -> Result<Frame> {
        let mut frame = (self.script)(self.clock.now());
        frame.sequence = self.captures.fetch_add(1, Ordering::SeqCst) + 1;
        if !self.capture_cost.is_zero() {
            self.clock.advance(self.capture_cost);
        }
        Ok(frame)
    }

    /// A scripted screen can always be captured.
    fn has_permission(&self) -> Option<bool> {
        Some(true)
    }
}
