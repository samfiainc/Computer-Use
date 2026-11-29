//! The boundary between planning input and delivering it.
//!
//! [`Driver`](crate::Driver) turns high-level requests into [`SynthEvent`]s and hands each to an
//! [`EventSink`]. The real sink ([`CgSink`](crate::CgSink) on macOS) builds and posts `CGEvent`s;
//! [`RecordingSink`] captures them for tests and dry runs; [`NullSink`] discards them for
//! benchmarks. Nothing outside a sink ever touches the OS.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use cu_core::{Error, Permission, Point, Result};

use crate::background::WindowTarget;
use crate::event::SynthEvent;
use crate::keycode::KeyStroke;
use crate::layout::CharMap;

/// Delivers events to the system (or somewhere else).
pub trait EventSink: Send + Sync {
    /// Deliver one event.
    fn post(&self, event: &SynthEvent) -> Result<()>;

    /// Wait between events. Recording sinks note the delay instead of sleeping.
    fn sleep(&self, duration: Duration) {
        if !duration.is_zero() {
            std::thread::sleep(duration);
        }
    }

    /// Current cursor location in global points.
    fn cursor_position(&self) -> Result<Point>;

    /// The keystroke producing `c` on the *current* keyboard layout, if any.
    fn layout_lookup(&self, c: char) -> Option<KeyStroke>;

    /// Whether this process may post events. Called once per driver operation, so it should be
    /// cheap (cache the answer).
    fn check_access(&self) -> Result<()> {
        Ok(())
    }
}

impl<S: EventSink + ?Sized> EventSink for std::sync::Arc<S> {
    fn post(&self, event: &SynthEvent) -> Result<()> {
        (**self).post(event)
    }
    fn sleep(&self, duration: Duration) {
        (**self).sleep(duration)
    }
    fn cursor_position(&self) -> Result<Point> {
        (**self).cursor_position()
    }
    fn layout_lookup(&self, c: char) -> Option<KeyStroke> {
        (**self).layout_lookup(c)
    }
    fn check_access(&self) -> Result<()> {
        (**self).check_access()
    }
}

/// One recorded step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Event(SynthEvent),
    Sleep(Duration),
}

#[derive(Debug)]
struct Recording {
    steps: Vec<Step>,
    cursor: Point,
    posts: usize,
    fail_at: Option<usize>,
    access: bool,
    window: Option<WindowTarget>,
}

/// Captures every event and delay instead of delivering it, and simulates the cursor (mouse
/// events move it). Uses the US ANSI layout unless given another. Never touches the OS.
#[derive(Debug)]
pub struct RecordingSink {
    inner: Mutex<Recording>,
    layout: CharMap,
}

impl Default for RecordingSink {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordingSink {
    pub fn new() -> Self {
        Self::with_layout(CharMap::us_ansi())
    }

    pub fn with_layout(layout: CharMap) -> Self {
        Self {
            inner: Mutex::new(Recording {
                steps: Vec::new(),
                cursor: Point::ZERO,
                posts: 0,
                fail_at: None,
                access: true,
                window: None,
            }),
            layout,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Recording> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Set the simulated cursor.
    pub fn set_cursor(&self, p: Point) {
        self.lock().cursor = p;
    }

    /// Make the `n`th post from now (0-based) fail, once, to exercise error recovery.
    pub fn fail_post_after(&self, n: usize) {
        let mut r = self.lock();
        r.fail_at = Some(r.posts + n);
    }

    /// Simulate background delivery to a window: events are checked exactly as the system sink
    /// checks them for a [`WindowTarget`] ([`crate::background::plan`]), so points outside the
    /// window are refused with [`Error::Blocked`] while releases still go through.
    pub fn set_window_target(&self, target: Option<WindowTarget>) {
        self.lock().window = target;
    }

    /// Simulate the event-posting permission being granted or revoked.
    pub fn set_access(&self, granted: bool) {
        self.lock().access = granted;
    }

    /// Everything recorded so far.
    pub fn steps(&self) -> Vec<Step> {
        self.lock().steps.clone()
    }

    /// Recorded events only (delays dropped).
    pub fn events(&self) -> Vec<SynthEvent> {
        self.lock()
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Event(e) => Some(*e),
                Step::Sleep(_) => None,
            })
            .collect()
    }

    /// Take and clear everything recorded.
    pub fn take(&self) -> Vec<Step> {
        std::mem::take(&mut self.lock().steps)
    }

    /// Take and clear, keeping only events.
    pub fn take_events(&self) -> Vec<SynthEvent> {
        self.take()
            .into_iter()
            .filter_map(|s| match s {
                Step::Event(e) => Some(e),
                Step::Sleep(_) => None,
            })
            .collect()
    }
}

impl EventSink for RecordingSink {
    fn post(&self, event: &SynthEvent) -> Result<()> {
        let mut r = self.lock();
        let n = r.posts;
        r.posts += 1;
        if r.fail_at == Some(n) {
            r.fail_at = None;
            return Err(Error::platform(-1, "injected post failure"));
        }
        if let Some(target) = r.window {
            crate::background::plan(event, &target, Some(r.cursor))?;
        }
        if let SynthEvent::Mouse(m) = event {
            r.cursor = m.at;
        }
        r.steps.push(Step::Event(*event));
        Ok(())
    }

    fn sleep(&self, duration: Duration) {
        if !duration.is_zero() {
            self.lock().steps.push(Step::Sleep(duration));
        }
    }

    fn cursor_position(&self) -> Result<Point> {
        Ok(self.lock().cursor)
    }

    fn layout_lookup(&self, c: char) -> Option<KeyStroke> {
        self.layout.get(c)
    }

    fn check_access(&self) -> Result<()> {
        if self.lock().access {
            Ok(())
        } else {
            Err(Error::PermissionDenied(Permission::Accessibility))
        }
    }
}

/// Discards everything; the cursor stays at the origin. For benchmarking the planner.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullSink;

impl EventSink for NullSink {
    #[inline]
    fn post(&self, event: &SynthEvent) -> Result<()> {
        std::hint::black_box(event);
        Ok(())
    }

    #[inline]
    fn sleep(&self, _duration: Duration) {}

    fn cursor_position(&self) -> Result<Point> {
        Ok(Point::ZERO)
    }

    fn layout_lookup(&self, c: char) -> Option<KeyStroke> {
        crate::keycode::us_ansi_lookup(c)
    }
}
