//! [`Waiter`]: a backend plus everything a wait needs around it.

use std::sync::Arc;
use std::time::Duration;

use cu_core::{Backend, Result};

use crate::clock::{AbortSignal, Clock, SystemClock};
use crate::diff::{FrameDiffer, SampledDiffer};
use crate::source::{ChangeHub, ChangeKinds, ChangeSource, Cursor};

type DifferFactory = Arc<dyn Fn() -> Box<dyn FrameDiffer> + Send + Sync>;

/// How often a wait looks when nothing tells it to.
///
/// Waits start at `initial` and multiply the interval by `factor` after every look that found
/// nothing new, up to `max`; any sign of activity resets it. An interval is never shorter
/// than the previous probe took, so an expensive probe (a 30 ms accessibility walk) is not
/// run back to back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PollPolicy {
    /// First and shortest interval (default 8 ms).
    pub initial: Duration,
    /// Growth per idle poll (default 1.5).
    pub factor: f64,
    /// Longest interval (default 64 ms).
    pub max: Duration,
    /// When a [`ChangeSource`] pushes everything a wait depends on, the wait sleeps until an
    /// event — but still looks once per this interval in case a notification was lost
    /// (default 500 ms).
    pub event_fallback: Duration,
}

impl Default for PollPolicy {
    fn default() -> Self {
        Self {
            initial: Duration::from_millis(8),
            factor: 1.5,
            max: Duration::from_millis(64),
            event_fallback: Duration::from_millis(500),
        }
    }
}

impl PollPolicy {
    /// Poll at one fixed interval.
    pub fn fixed(interval: Duration) -> Self {
        Self { initial: interval, factor: 1.0, max: interval, ..Self::default() }
    }

    /// The interval after an idle poll at `current`.
    pub(crate) fn grow(&self, current: Duration) -> Duration {
        let grown = current.mul_f64(self.factor.clamp(1.0, 16.0));
        grown.clamp(self.initial.min(self.max), self.max.max(self.initial))
    }
}

/// Runs settles and waits against a [`Backend`].
///
/// Cheap to clone. The defaults are the real clock, no cancellation, no event sources (so
/// everything polls) and [`SampledDiffer`]; each `with_*` method swaps one of them.
#[derive(Clone)]
pub struct Waiter {
    pub(crate) backend: Backend,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) abort: AbortSignal,
    pub(crate) hub: Arc<ChangeHub>,
    pub(crate) differ: DifferFactory,
}

impl std::fmt::Debug for Waiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Waiter").field("abort", &self.abort).field("hub", &self.hub).finish_non_exhaustive()
    }
}

impl Waiter {
    pub fn new(backend: Backend) -> Self {
        Self {
            backend,
            clock: Arc::new(SystemClock),
            abort: AbortSignal::new(),
            hub: ChangeHub::new(),
            differ: Arc::new(|| Box::new(SampledDiffer::default())),
        }
    }

    /// Use another time source, e.g. [`ManualClock`](crate::ManualClock) in tests.
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Cancel this waiter's operations when `abort` fires.
    pub fn with_abort(mut self, abort: AbortSignal) -> Self {
        self.abort = abort;
        self
    }

    /// Watch `hub` for change events. Share one hub between waiters to share its sources.
    pub fn with_hub(mut self, hub: Arc<ChangeHub>) -> Self {
        self.hub = hub;
        self
    }

    /// Attach `source` to this waiter's hub, making waits on the kinds it pushes
    /// event-driven. Call once per source; clones of the waiter share the hub.
    pub fn with_source(self, source: &dyn ChangeSource) -> Result<Self> {
        self.hub.attach(source)?;
        Ok(self)
    }

    /// Compare frames with differs made by `factory` (one per operation) instead of
    /// [`SampledDiffer`].
    pub fn with_differ<D: FrameDiffer + 'static>(
        mut self,
        factory: impl Fn() -> D + Send + Sync + 'static,
    ) -> Self {
        self.differ = Arc::new(move || Box::new(factory()));
        self
    }

    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    pub fn abort_signal(&self) -> &AbortSignal {
        &self.abort
    }

    pub fn hub(&self) -> &Arc<ChangeHub> {
        &self.hub
    }

    /// Make sure an abort wakes this waiter's sleeps; called at the start of every operation.
    pub(crate) fn arm(&self) -> Cursor {
        self.abort.listen(self.hub.notify());
        self.hub.cursor()
    }

    /// Sleep for `timeout`, ending early on an event in `interest` or an abort. Returns the
    /// kinds that fired; `Err(Cancelled)` if aborted.
    pub(crate) fn pause(
        &self,
        cursor: &mut Cursor,
        interest: ChangeKinds,
        timeout: Duration,
    ) -> Result<ChangeKinds> {
        self.abort.check()?;
        let fired = self.hub.wait(&*self.clock, cursor, interest, timeout, &self.abort);
        self.abort.check()?;
        Ok(fired)
    }
}
