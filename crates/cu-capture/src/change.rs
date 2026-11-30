//! Change notification: callbacks and waitable handles that fire when a stream delivers a frame
//! with new pixels.
//!
//! Nothing here polls. The capture stream's own callback publishes a [`FrameChange`] for every
//! frame the system marks as changed (idle "nothing happened" notices are not changes), with the
//! rectangles the window server redrew when it reports them.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use cu_core::{DisplayId, Rect, WindowId};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a capture stream is looking at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameSource {
    Display(DisplayId),
    Window(WindowId),
}

/// A stream delivered a frame whose pixels differ from the previous one.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameChange {
    pub source: FrameSource,
    /// Sequence number of the new frame (the one a capture would now return).
    pub sequence: u64,
    /// When the new pixels were on screen.
    pub displayed_at: Instant,
    /// The region of the global point space the stream covers.
    pub bounds: Rect,
    /// The parts of `bounds` that were redrawn or moved, in global points, when the system
    /// reports them. `None` means "unknown": treat all of `bounds` as changed.
    pub dirty: Option<Arc<[Rect]>>,
}

impl FrameChange {
    /// The smallest rectangle containing everything that changed (`bounds` when unknown).
    pub fn dirty_bounds(&self) -> Rect {
        match self.dirty.as_deref() {
            Some([first, rest @ ..]) => rest.iter().fold(*first, |all, r| all.union(r)),
            _ => self.bounds,
        }
    }

    /// Whether the change may have touched `region` (always true when the dirty area is unknown).
    pub fn touches(&self, region: &Rect) -> bool {
        match self.dirty.as_deref() {
            Some(rects) if !rects.is_empty() => rects.iter().any(|r| r.intersects(region)),
            _ => self.bounds.intersects(region),
        }
    }
}

type Listener = Arc<dyn Fn(&Event) + Send + Sync>;

/// What listeners are told.
pub(crate) enum Event<'a> {
    Changed(&'a FrameChange),
    /// The stream for this source stopped (idle, evicted, failed, displays reconfigured).
    Stopped(FrameSource),
}

/// The set of listeners of one capturer. Publishing with no listeners is one atomic load.
pub(crate) struct ChangeHub {
    listeners: ArcSwap<Vec<(u64, Listener)>>,
    count: AtomicUsize,
    next_id: AtomicU64,
    /// Serialises changes to the listener list.
    edit: Mutex<()>,
}

impl Default for ChangeHub {
    fn default() -> Self {
        Self {
            listeners: ArcSwap::from_pointee(Vec::new()),
            count: AtomicUsize::new(0),
            next_id: AtomicU64::new(0),
            edit: Mutex::new(()),
        }
    }
}

impl ChangeHub {
    /// Whether anybody is listening; producers skip building events when not.
    #[inline]
    pub fn is_watched(&self) -> bool {
        self.count.load(Ordering::Acquire) > 0
    }

    pub fn emit(&self, event: &Event) {
        if !self.is_watched() {
            return;
        }
        for (_, listener) in self.listeners.load().iter() {
            listener(event);
        }
    }

    fn add(self: &Arc<Self>, listener: Listener) -> Registration {
        let _edit = lock(&self.edit);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut list = Vec::clone(&self.listeners.load());
        list.push((id, listener));
        self.count.store(list.len(), Ordering::Release);
        self.listeners.store(Arc::new(list));
        Registration { hub: self.clone(), id }
    }

    fn remove(&self, id: u64) {
        let _edit = lock(&self.edit);
        let mut list = Vec::clone(&self.listeners.load());
        list.retain(|(other, _)| *other != id);
        self.count.store(list.len(), Ordering::Release);
        self.listeners.store(Arc::new(list));
    }

    pub fn subscribe(
        self: &Arc<Self>,
        callback: impl Fn(&FrameChange) + Send + Sync + 'static,
    ) -> ChangeSubscription {
        let listener: Listener = Arc::new(move |event| {
            if let Event::Changed(change) = event {
                callback(change);
            }
        });
        ChangeSubscription { _registration: self.add(listener) }
    }

    pub fn signal(
        self: &Arc<Self>,
        sources: Vec<FrameSource>,
        region: Option<Rect>,
        pin: Option<Pin>,
    ) -> ChangeSignal {
        let state = Arc::new(SignalState {
            sources,
            region,
            inner: Mutex::new(SignalInner { count: 0, last: None, stopped: false }),
            wake: Condvar::new(),
        });
        let listener: Listener = {
            let state = state.clone();
            Arc::new(move |event| state.on_event(event))
        };
        ChangeSignal { state, _registration: self.add(listener), _pin: pin }
    }
}

/// Removes its listener when dropped.
struct Registration {
    hub: Arc<ChangeHub>,
    id: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.hub.remove(self.id);
    }
}

/// Keeps a change callback registered; dropping it unregisters the callback. See
/// [`ScreenCapturer::on_change`](crate::ScreenCapturer::on_change).
#[must_use = "the callback is unregistered when this is dropped"]
pub struct ChangeSubscription {
    _registration: Registration,
}

impl std::fmt::Debug for ChangeSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeSubscription").finish_non_exhaustive()
    }
}

/// Keeps streams from idling out for as long as it is held.
pub(crate) struct Pin {
    release: Option<Box<dyn Fn() + Send + Sync>>,
    _members: Vec<Pin>,
}

impl Pin {
    /// `release` runs once, when the pin is dropped.
    pub fn new(release: impl Fn() + Send + Sync + 'static) -> Self {
        Self { release: Some(Box::new(release)), _members: Vec::new() }
    }

    /// One pin holding several.
    pub fn group(members: Vec<Pin>) -> Self {
        Self { release: None, _members: members }
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        if let Some(release) = &self.release {
            release();
        }
    }
}

struct SignalInner {
    count: u64,
    last: Option<FrameChange>,
    stopped: bool,
}

struct SignalState {
    /// Streams this signal listens to; empty means all.
    sources: Vec<FrameSource>,
    region: Option<Rect>,
    inner: Mutex<SignalInner>,
    wake: Condvar,
}

impl SignalState {
    fn on_event(&self, event: &Event) {
        match event {
            Event::Changed(change) => {
                if !(self.sources.is_empty() || self.sources.contains(&change.source))
                    || self.region.is_some_and(|region| !change.touches(&region))
                {
                    return;
                }
                let mut inner = lock(&self.inner);
                inner.count += 1;
                inner.last = Some((*change).clone());
                inner.stopped = false;
            }
            Event::Stopped(source) => {
                if !self.sources.contains(source) {
                    return;
                }
                lock(&self.inner).stopped = true;
            }
        }
        self.wake.notify_all();
    }
}

/// Why [`ChangeSignal::wait`] returned.
#[derive(Debug, Clone, PartialEq)]
pub enum Wake {
    /// At least one change arrived; this is the newest. `count` is the signal's change counter
    /// after it, to pass to the next [`ChangeSignal::wait`].
    Changed { count: u64, change: FrameChange },
    /// Nothing changed before the timeout.
    TimedOut,
    /// The watched stream stopped (displays reconfigured, window closed, stream failed or was
    /// evicted). Changes are no longer being observed; obtain a new signal.
    Stopped,
}

/// A waitable handle on screen changes. See
/// [`ScreenCapturer::watch`](crate::ScreenCapturer::watch) and
/// [`ScreenCapturer::changes`](crate::ScreenCapturer::changes).
///
/// The handle counts the changes it has seen, so nothing is lost between two waits: read
/// [`count`](Self::count), do something, then [`wait`](Self::wait) for the count to move past
/// what was read.
pub struct ChangeSignal {
    state: Arc<SignalState>,
    _registration: Registration,
    _pin: Option<Pin>,
}

impl std::fmt::Debug for ChangeSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeSignal")
            .field("sources", &self.state.sources)
            .field("region", &self.state.region)
            .field("count", &self.count())
            .finish()
    }
}

impl ChangeSignal {
    /// The streams this signal is limited to; empty means every stream of the capturer.
    pub fn sources(&self) -> &[FrameSource] {
        &self.state.sources
    }

    /// Changes seen since the signal was created.
    pub fn count(&self) -> u64 {
        lock(&self.state.inner).count
    }

    /// The newest change seen, if any.
    pub fn last_change(&self) -> Option<FrameChange> {
        lock(&self.state.inner).last.clone()
    }

    /// Whether the watched stream has stopped since the last change.
    pub fn is_stopped(&self) -> bool {
        lock(&self.state.inner).stopped
    }

    /// Block until the change counter exceeds `seen` (returns immediately if it already does),
    /// the watched stream stops, or `timeout` passes.
    pub fn wait(&self, seen: u64, timeout: Duration) -> Wake {
        // `None`: so far off it cannot be represented, i.e. wait without a deadline.
        let deadline = Instant::now().checked_add(timeout);
        let mut inner = lock(&self.state.inner);
        loop {
            if inner.count > seen {
                if let Some(change) = inner.last.clone() {
                    return Wake::Changed { count: inner.count, change };
                }
            }
            if inner.stopped {
                return Wake::Stopped;
            }
            let left = match deadline {
                Some(deadline) => match deadline.checked_duration_since(Instant::now()) {
                    Some(left) if !left.is_zero() => left,
                    _ => return Wake::TimedOut,
                },
                None => timeout,
            };
            inner = self.state.wake.wait_timeout(inner, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Block until nothing has changed for `quiet`, giving up after `timeout`. Returns true when
    /// the screen settled (a stopped stream counts as settled: nothing more will arrive).
    ///
    /// The quiet period is measured from the call, or from the last change seen during it.
    pub fn wait_quiet(&self, quiet: Duration, timeout: Duration) -> bool {
        let started = Instant::now();
        let mut seen = self.count();
        loop {
            let left = timeout.saturating_sub(started.elapsed());
            match self.wait(seen, quiet.min(left)) {
                Wake::Changed { count, .. } => seen = count,
                Wake::Stopped => return true,
                Wake::TimedOut => return quiet <= left,
            }
            if started.elapsed() >= timeout {
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(source: FrameSource, sequence: u64, dirty: Option<Vec<Rect>>) -> FrameChange {
        FrameChange {
            source,
            sequence,
            displayed_at: Instant::now(),
            bounds: Rect::new(0.0, 0.0, 100.0, 100.0),
            dirty: dirty.map(Into::into),
        }
    }

    const MAIN: FrameSource = FrameSource::Display(DisplayId(1));
    const SIDE: FrameSource = FrameSource::Display(DisplayId(2));

    #[test]
    fn dirty_bounds_and_touches() {
        let unknown = change(MAIN, 1, None);
        assert_eq!(unknown.dirty_bounds(), unknown.bounds);
        assert!(unknown.touches(&Rect::new(90.0, 90.0, 50.0, 50.0)));
        assert!(!unknown.touches(&Rect::new(200.0, 0.0, 5.0, 5.0)));

        let known =
            change(MAIN, 2, Some(vec![Rect::new(10.0, 10.0, 5.0, 5.0), Rect::new(40.0, 20.0, 10.0, 10.0)]));
        assert_eq!(known.dirty_bounds(), Rect::new(10.0, 10.0, 40.0, 20.0));
        assert!(known.touches(&Rect::new(44.0, 24.0, 1.0, 1.0)));
        assert!(!known.touches(&Rect::new(20.0, 10.0, 5.0, 5.0)), "between the rectangles");
        // An empty list is "reported nothing": treated as unknown rather than as no change.
        assert!(change(MAIN, 3, Some(Vec::new())).touches(&Rect::new(1.0, 1.0, 1.0, 1.0)));
    }

    #[test]
    fn callbacks_fire_until_their_subscription_is_dropped() {
        let hub = Arc::new(ChangeHub::default());
        assert!(!hub.is_watched());
        hub.emit(&Event::Changed(&change(MAIN, 1, None))); // nobody listening: no-op

        let seen = Arc::new(Mutex::new(Vec::new()));
        let subscription = {
            let seen = seen.clone();
            hub.subscribe(move |c| lock(&seen).push(c.sequence))
        };
        let second = hub.subscribe(|_| {});
        assert!(hub.is_watched());
        hub.emit(&Event::Changed(&change(MAIN, 2, None)));
        hub.emit(&Event::Stopped(MAIN));
        hub.emit(&Event::Changed(&change(SIDE, 3, None)));
        assert_eq!(*lock(&seen), [2, 3]);

        drop(subscription);
        hub.emit(&Event::Changed(&change(MAIN, 4, None)));
        assert_eq!(*lock(&seen), [2, 3]);
        assert!(hub.is_watched());
        drop(second);
        assert!(!hub.is_watched());
    }

    #[test]
    fn signals_count_filter_and_wake() {
        let hub = Arc::new(ChangeHub::default());
        let all = hub.signal(Vec::new(), None, None);
        let side = hub.signal(vec![SIDE], None, None);
        let corner = hub.signal(vec![MAIN], Some(Rect::new(0.0, 0.0, 10.0, 10.0)), None);
        assert_eq!(all.wait(0, Duration::from_millis(5)), Wake::TimedOut);

        hub.emit(&Event::Changed(&change(MAIN, 1, Some(vec![Rect::new(50.0, 50.0, 5.0, 5.0)]))));
        assert_eq!((all.count(), side.count(), corner.count()), (1, 0, 0));
        hub.emit(&Event::Changed(&change(MAIN, 2, Some(vec![Rect::new(5.0, 5.0, 50.0, 5.0)]))));
        hub.emit(&Event::Changed(&change(SIDE, 3, None)));
        assert_eq!((all.count(), side.count(), corner.count()), (3, 1, 1));
        assert_eq!(corner.last_change().unwrap().sequence, 2);
        assert_eq!(side.sources(), [SIDE]);

        // Already past `seen`: returns at once with the newest change.
        match all.wait(1, Duration::from_secs(5)) {
            Wake::Changed { count: 3, change } => assert_eq!(change.sequence, 3),
            other => panic!("{other:?}"),
        }
        assert_eq!(all.wait(3, Duration::from_millis(5)), Wake::TimedOut);

        // A waiter is woken by a change arriving on another thread.
        let producer = {
            let hub = hub.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                hub.emit(&Event::Changed(&change(SIDE, 4, None)));
            })
        };
        let started = Instant::now();
        assert!(matches!(side.wait(1, Duration::from_secs(5)), Wake::Changed { count: 2, .. }));
        assert!(started.elapsed() < Duration::from_secs(4));
        producer.join().unwrap();
    }

    #[test]
    fn an_unrepresentable_timeout_means_no_deadline() {
        let hub = Arc::new(ChangeHub::default());
        let signal = hub.signal(vec![MAIN], None, None);
        let producer = {
            let hub = hub.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                hub.emit(&Event::Changed(&change(MAIN, 1, None)));
            })
        };
        // Used to panic adding the timeout to `Instant::now()`.
        assert!(matches!(signal.wait(0, Duration::MAX), Wake::Changed { count: 1, .. }));
        producer.join().unwrap();
        hub.emit(&Event::Stopped(MAIN));
        assert!(signal.wait_quiet(Duration::MAX, Duration::MAX), "a stopped stream is settled");
    }

    #[test]
    fn a_stopped_stream_wakes_only_its_own_signals() {
        let hub = Arc::new(ChangeHub::default());
        let (all, main, side) = (
            hub.signal(Vec::new(), None, None),
            hub.signal(vec![MAIN], None, None),
            hub.signal(vec![SIDE], None, None),
        );
        hub.emit(&Event::Stopped(MAIN));
        assert_eq!(main.wait(0, Duration::from_secs(5)), Wake::Stopped);
        assert!(main.is_stopped() && !side.is_stopped() && !all.is_stopped());
        assert_eq!(side.wait(0, Duration::from_millis(5)), Wake::TimedOut);
        // A change after a restart clears the stopped state.
        hub.emit(&Event::Changed(&change(MAIN, 1, None)));
        assert!(!main.is_stopped());
        assert!(matches!(main.wait(0, Duration::ZERO), Wake::Changed { count: 1, .. }));
    }

    #[test]
    fn wait_quiet_settles_after_the_last_change() {
        let hub = Arc::new(ChangeHub::default());
        let signal = hub.signal(Vec::new(), None, None);
        let started = Instant::now();
        assert!(signal.wait_quiet(Duration::from_millis(20), Duration::from_secs(5)));
        assert!(started.elapsed() >= Duration::from_millis(20));

        // Changes every 10 ms for 60 ms: quiet (200 ms, far above the gaps because hosted CI
        // runners stall threads for 100 ms and more) can only be reached after they end.
        let producer = {
            let hub = hub.clone();
            std::thread::spawn(move || {
                for sequence in 0..6 {
                    hub.emit(&Event::Changed(&change(MAIN, sequence, None)));
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
        };
        let started = Instant::now();
        assert!(signal.wait_quiet(Duration::from_millis(200), Duration::from_secs(5)));
        assert!(started.elapsed() >= Duration::from_millis(240), "{:?}", started.elapsed());
        producer.join().unwrap();
        assert_eq!(signal.count(), 6);

        // Never quiet for long enough: gives up at the timeout.
        assert!(!signal.wait_quiet(Duration::from_millis(50), Duration::from_millis(10)));
    }

    #[test]
    fn pins_release_when_the_signal_is_dropped() {
        let hub = Arc::new(ChangeHub::default());
        let released = Arc::new(AtomicU64::new(0));
        let pin = {
            let released = released.clone();
            Pin::new(move || {
                released.fetch_add(1, Ordering::SeqCst);
            })
        };
        let signal = hub.signal(vec![MAIN], None, Some(pin));
        assert_eq!(released.load(Ordering::SeqCst), 0);
        drop(signal);
        assert_eq!(released.load(Ordering::SeqCst), 1);
        assert!(!hub.is_watched());
    }
}
