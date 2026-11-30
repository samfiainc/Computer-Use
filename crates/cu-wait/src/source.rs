//! Change notifications: how platform crates turn polled waits into event-driven ones.
//!
//! A platform crate that can observe the OS (on macOS a ScreenCaptureKit stream delivering
//! frames, an `AXObserver`, `NSWorkspace` activation notifications; on Windows DXGI dirty
//! rectangles, UI Automation event handlers, `SetWinEventHook` notifications) implements
//! [`ChangeSource`]. Sources
//! are attached to a [`ChangeHub`]; any number of them feed one hub, and any number of waits
//! watch it. A wait whose probe depends only on kinds the hub's sources push sleeps until an
//! event arrives instead of polling.

use std::any::Any;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use cu_core::{Backend, CaptureOptions, Frame, Pid, Rect, Result};

use crate::clock::{AbortSignal, Clock, Notify, SystemClock};
use crate::diff::{DiffScope, FrameDiffer, SampledDiffer};

/// What kind of thing changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ChangeKind {
    /// Screen contents changed (a new frame with dirty pixels arrived).
    Screen,
    /// The accessibility tree changed: elements created or destroyed, values, titles, enabled
    /// state, layout.
    Accessibility,
    /// Keyboard focus moved to another element.
    Focus,
    /// A window was created, closed, moved, resized or reordered.
    Windows,
    /// An application launched or terminated.
    Apps,
    /// A different application became frontmost.
    FrontmostApp,
}

const KIND_COUNT: usize = 6;

impl ChangeKind {
    pub const ALL: [ChangeKind; KIND_COUNT] = [
        ChangeKind::Screen,
        ChangeKind::Accessibility,
        ChangeKind::Focus,
        ChangeKind::Windows,
        ChangeKind::Apps,
        ChangeKind::FrontmostApp,
    ];

    const fn index(self) -> usize {
        match self {
            ChangeKind::Screen => 0,
            ChangeKind::Accessibility => 1,
            ChangeKind::Focus => 2,
            ChangeKind::Windows => 3,
            ChangeKind::Apps => 4,
            ChangeKind::FrontmostApp => 5,
        }
    }
}

/// A set of [`ChangeKind`]s.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ChangeKinds(u8);

impl ChangeKinds {
    pub const NONE: ChangeKinds = ChangeKinds(0);
    pub const SCREEN: ChangeKinds = ChangeKinds::of(ChangeKind::Screen);
    pub const ACCESSIBILITY: ChangeKinds = ChangeKinds::of(ChangeKind::Accessibility);
    pub const FOCUS: ChangeKinds = ChangeKinds::of(ChangeKind::Focus);
    pub const WINDOWS: ChangeKinds = ChangeKinds::of(ChangeKind::Windows);
    pub const APPS: ChangeKinds = ChangeKinds::of(ChangeKind::Apps);
    pub const FRONTMOST_APP: ChangeKinds = ChangeKinds::of(ChangeKind::FrontmostApp);

    pub const fn of(kind: ChangeKind) -> Self {
        ChangeKinds(1 << kind.index())
    }

    pub const fn union(self, other: ChangeKinds) -> Self {
        ChangeKinds(self.0 | other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, kind: ChangeKind) -> bool {
        self.0 & (1 << kind.index()) != 0
    }

    /// Every kind in `other` is also in `self`.
    pub const fn contains_all(self, other: ChangeKinds) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn intersects(self, other: ChangeKinds) -> bool {
        self.0 & other.0 != 0
    }

    pub fn iter(self) -> impl Iterator<Item = ChangeKind> {
        ChangeKind::ALL.into_iter().filter(move |k| self.contains(*k))
    }
}

impl std::ops::BitOr for ChangeKinds {
    type Output = ChangeKinds;
    fn bitor(self, rhs: ChangeKinds) -> ChangeKinds {
        self.union(rhs)
    }
}

impl std::ops::BitOrAssign for ChangeKinds {
    fn bitor_assign(&mut self, rhs: ChangeKinds) {
        self.0 |= rhs.0;
    }
}

impl From<ChangeKind> for ChangeKinds {
    fn from(kind: ChangeKind) -> Self {
        ChangeKinds::of(kind)
    }
}

impl std::fmt::Debug for ChangeKinds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

/// One notification from a [`ChangeSource`].
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct ChangeEvent {
    pub kind: ChangeKind,
    /// Where it happened in global points, when the source knows (a frame's dirty rectangle,
    /// an element's frame).
    pub rect: Option<Rect>,
    /// The process it concerns, when the source knows.
    pub pid: Option<Pid>,
}

impl ChangeEvent {
    pub const fn new(kind: ChangeKind) -> Self {
        Self { kind, rect: None, pid: None }
    }

    pub const fn with_rect(mut self, rect: Rect) -> Self {
        self.rect = Some(rect);
        self
    }

    pub const fn with_pid(mut self, pid: Pid) -> Self {
        self.pid = Some(pid);
        self
    }
}

impl From<ChangeKind> for ChangeEvent {
    fn from(kind: ChangeKind) -> Self {
        ChangeEvent::new(kind)
    }
}

/// Keeps a subscription alive; dropping it must stop the source from sending.
pub struct Subscription(#[allow(dead_code)] Box<dyn Any + Send + Sync>);

impl Subscription {
    /// Wrap whatever owns the OS-side registration; it is dropped with the subscription.
    pub fn new(guard: impl Any + Send + Sync) -> Self {
        Subscription(Box::new(guard))
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Subscription")
    }
}

/// Something that can push change notifications.
///
/// Implementations register with the OS in [`subscribe`](ChangeSource::subscribe) and call
/// [`ChangeSender::send`] from whatever thread the OS calls back on; `send` is a couple of
/// atomic operations and never blocks on a waiter.
pub trait ChangeSource: Send + Sync {
    /// The kinds this source reports *reliably*: a wait that depends only on these kinds
    /// stops polling and trusts the absence of events (apart from a slow fallback poll). Do
    /// not list a kind whose notifications can be missed in normal operation.
    fn kinds(&self) -> ChangeKinds;

    /// Start delivering events to `sink` until the returned [`Subscription`] is dropped.
    fn subscribe(&self, sink: ChangeSender) -> Result<Subscription>;
}

/// The sending half of a [`ChangeHub`]; cheap to clone, usable from any thread.
#[derive(Clone)]
pub struct ChangeSender {
    hub: Weak<ChangeHub>,
}

impl ChangeSender {
    /// Deliver an event. Returns false once the hub is gone, at which point the source may
    /// stop.
    pub fn send(&self, event: impl Into<ChangeEvent>) -> bool {
        match self.hub.upgrade() {
            Some(hub) => {
                hub.publish(event.into());
                true
            }
            None => false,
        }
    }
}

impl std::fmt::Debug for ChangeSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChangeSender")
    }
}

/// A wait's position in a hub's event stream. Events published after the cursor was taken
/// (or last advanced) are reported to that wait exactly once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor([u64; KIND_COUNT]);

/// Where change events from any number of sources meet any number of waits.
///
/// An empty hub (the default for a [`Waiter`](crate::Waiter)) pushes nothing, so waits poll.
#[derive(Default)]
pub struct ChangeHub {
    notify: Arc<Notify>,
    counts: [AtomicU64; KIND_COUNT],
    pushed: AtomicU8,
    subscriptions: Mutex<Vec<Subscription>>,
    /// The newest events with their details (`rect`, `pid`), oldest first.
    recent: Mutex<std::collections::VecDeque<ChangeEvent>>,
}

impl std::fmt::Debug for ChangeHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeHub").field("pushed", &self.pushed()).finish_non_exhaustive()
    }
}

impl ChangeHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Subscribe `source` to this hub and record the kinds it pushes. The subscription lives
    /// as long as the hub.
    pub fn attach(self: &Arc<Self>, source: &dyn ChangeSource) -> Result<()> {
        let subscription = source.subscribe(self.sender())?;
        self.subscriptions.lock().unwrap_or_else(|e| e.into_inner()).push(subscription);
        self.declare(source.kinds());
        Ok(())
    }

    /// A sender for code that pushes events without implementing [`ChangeSource`]. Pair it
    /// with [`declare`](ChangeHub::declare) if its events are reliable.
    pub fn sender(self: &Arc<Self>) -> ChangeSender {
        ChangeSender { hub: Arc::downgrade(self) }
    }

    /// Mark `kinds` as reliably pushed into this hub.
    pub fn declare(&self, kinds: ChangeKinds) {
        self.pushed.fetch_or(kinds.0, Ordering::SeqCst);
    }

    /// The kinds some attached source pushes reliably.
    pub fn pushed(&self) -> ChangeKinds {
        ChangeKinds(self.pushed.load(Ordering::SeqCst))
    }

    /// How many events [`recent_events`](ChangeHub::recent_events) keeps.
    pub const RECENT: usize = 64;

    /// Record an event and wake waiters. Its details (`rect`, `pid`) are kept among the
    /// [`recent_events`](ChangeHub::recent_events).
    pub fn publish(&self, event: ChangeEvent) {
        {
            let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
            if recent.len() == Self::RECENT {
                recent.pop_front();
            }
            recent.push_back(event);
        }
        self.counts[event.kind.index()].fetch_add(1, Ordering::SeqCst);
        self.notify.notify();
    }

    /// The newest published events (at most [`RECENT`](ChangeHub::RECENT)), oldest first, with
    /// whatever `rect` and `pid` their sources attached.
    pub fn recent_events(&self) -> Vec<ChangeEvent> {
        self.recent.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect()
    }

    /// The newest published event of `kind`, if one is still among the recent events.
    pub fn last_event(&self, kind: ChangeKind) -> Option<ChangeEvent> {
        self.recent.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().find(|e| e.kind == kind).copied()
    }

    /// A cursor positioned at the present: only later events are seen through it.
    pub fn cursor(&self) -> Cursor {
        Cursor(std::array::from_fn(|i| self.counts[i].load(Ordering::SeqCst)))
    }

    /// The kinds that fired since `cursor`, advancing it. Never blocks.
    pub fn poll(&self, cursor: &mut Cursor) -> ChangeKinds {
        let mut fired = ChangeKinds::NONE;
        for kind in ChangeKind::ALL {
            let count = self.counts[kind.index()].load(Ordering::SeqCst);
            if count != cursor.0[kind.index()] {
                cursor.0[kind.index()] = count;
                fired |= kind.into();
            }
        }
        fired
    }

    /// The `Notify` that wakes this hub's waiters; [`AbortSignal::listen`] on it makes an
    /// abort interrupt them.
    pub fn notify(&self) -> &Arc<Notify> {
        &self.notify
    }

    /// Block until an event of a kind in `interest` arrives, `timeout` passes on `clock`, or
    /// `abort` fires. Returns every kind that fired since `cursor` (including ones outside
    /// `interest`), which is empty on timeout or abort.
    ///
    /// `abort` must have been registered with [`AbortSignal::listen`] on
    /// [`notify`](ChangeHub::notify) for an abort to wake the wait early.
    pub fn wait(
        &self,
        clock: &dyn Clock,
        cursor: &mut Cursor,
        interest: ChangeKinds,
        timeout: Duration,
        abort: &AbortSignal,
    ) -> ChangeKinds {
        let deadline = clock.now() + timeout;
        let mut fired = ChangeKinds::NONE;
        loop {
            let seen = self.notify.generation();
            fired |= self.poll(cursor);
            if fired.intersects(interest) || abort.is_aborted() {
                return fired;
            }
            let left = deadline.saturating_sub(clock.now());
            if left.is_zero() {
                return fired;
            }
            // An abort signal backed by a foreign flag cannot wake us; look at it regularly.
            clock.wait(&self.notify, seen, abort.poll_interval().map_or(left, |slice| left.min(slice)));
        }
    }
}

#[derive(Default)]
struct PollState {
    primed: bool,
    frontmost: Option<Pid>,
    windows: u64,
    apps: u64,
    focus: u64,
    frame: Option<Frame>,
}

struct PollShared {
    backend: Backend,
    kinds: ChangeKinds,
    state: Mutex<PollState>,
    differ: Mutex<SampledDiffer>,
}

/// A [`ChangeSource`] for backends with no notifications of their own: one background thread
/// probes the [`Backend`] at a fixed interval and reports what changed, so many concurrent
/// waits share a single poller instead of each polling for itself.
///
/// By default it watches only what is cheap to read: the frontmost application, the window
/// list and the set of running applications. Add [`ChangeKinds::FOCUS`] (one accessibility
/// call per tick) or [`ChangeKinds::SCREEN`] (one capture and sampled comparison per tick)
/// with [`with_kinds`](PollingSource::with_kinds) if that suits the backend.
/// [`ChangeKinds::ACCESSIBILITY`] cannot be polled cheaply and is ignored.
pub struct PollingSource {
    shared: Arc<PollShared>,
    clock: Arc<dyn Clock>,
    interval: Duration,
}

fn fnv(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash = (*hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    // Field separator, so ("ab", "c") and ("a", "bc") differ.
    *hash = (*hash ^ 0xFF).wrapping_mul(0x0000_0100_0000_01B3);
}

fn hash_rect(hash: &mut u64, r: &Rect) {
    for v in [r.x, r.y, r.width, r.height] {
        fnv(hash, &v.to_bits().to_le_bytes());
    }
}

const FNV_SEED: u64 = 0xCBF2_9CE4_8422_2325;

impl PollingSource {
    pub fn new(backend: Backend) -> Self {
        Self {
            shared: Arc::new(PollShared {
                backend,
                kinds: ChangeKinds::FRONTMOST_APP | ChangeKinds::WINDOWS | ChangeKinds::APPS,
                state: Mutex::default(),
                differ: Mutex::default(),
            }),
            clock: Arc::new(SystemClock),
            interval: Duration::from_millis(25),
        }
    }

    /// Choose what to watch. Must be called before the source is shared or subscribed.
    pub fn with_kinds(mut self, kinds: ChangeKinds) -> Self {
        let kinds = ChangeKinds(kinds.0 & !ChangeKinds::ACCESSIBILITY.0);
        match Arc::get_mut(&mut self.shared) {
            Some(shared) => shared.kinds = kinds,
            None => {
                self.shared = Arc::new(PollShared {
                    backend: self.shared.backend.clone(),
                    kinds,
                    state: Mutex::default(),
                    differ: Mutex::default(),
                })
            }
        }
        self
    }

    /// Time between probes of the background thread (default 25 ms).
    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Probe the backend now and return what changed since the previous probe (nothing on
    /// the first). The background thread calls this; it is public so a caller can drive the
    /// source from its own loop instead.
    pub fn poll_once(&self) -> ChangeKinds {
        self.shared.poll_once()
    }
}

impl PollShared {
    fn poll_once(&self) -> ChangeKinds {
        let kinds = self.kinds;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut fired = ChangeKinds::NONE;
        let mut note = |changed: bool, kind: ChangeKinds| {
            if changed {
                fired |= kind;
            }
        };
        if kinds.contains(ChangeKind::FrontmostApp) {
            let pid = self.backend.apps.frontmost_app().ok().map(|a| a.pid);
            note(pid != state.frontmost, ChangeKinds::FRONTMOST_APP);
            state.frontmost = pid;
        }
        if kinds.contains(ChangeKind::Windows) {
            let mut hash = FNV_SEED;
            for w in self.backend.apps.windows().unwrap_or_default() {
                fnv(&mut hash, &w.id.0.to_le_bytes());
                fnv(&mut hash, w.title.as_bytes());
                hash_rect(&mut hash, &w.bounds);
                fnv(&mut hash, &[u8::from(w.on_screen)]);
            }
            note(hash != state.windows, ChangeKinds::WINDOWS);
            state.windows = hash;
        }
        if kinds.contains(ChangeKind::Apps) {
            let mut pids: Vec<Pid> =
                self.backend.apps.running_apps().unwrap_or_default().iter().map(|a| a.pid).collect();
            pids.sort_unstable();
            let mut hash = FNV_SEED;
            pids.iter().for_each(|p| fnv(&mut hash, &p.to_le_bytes()));
            note(hash != state.apps, ChangeKinds::APPS);
            state.apps = hash;
        }
        if kinds.contains(ChangeKind::Focus) {
            let mut hash = FNV_SEED;
            if let Ok(e) = self.backend.accessibility.focused_element() {
                fnv(&mut hash, e.id.as_ref().map_or("", |i| i.as_str()).as_bytes());
                fnv(&mut hash, e.role.as_bytes());
                e.frame.iter().for_each(|r| hash_rect(&mut hash, r));
            }
            note(hash != state.focus, ChangeKinds::FOCUS);
            state.focus = hash;
        }
        if kinds.contains(ChangeKind::Screen) {
            if let Ok(frame) = self.backend.screen.capture(&CaptureOptions::default()) {
                if let Some(prev) = &state.frame {
                    let mut differ = self.differ.lock().unwrap_or_else(|e| e.into_inner());
                    let delta = differ.diff(prev, &frame, &DiffScope::default());
                    note(!delta.is_empty(), ChangeKinds::SCREEN);
                }
                state.frame = Some(frame);
            }
        }
        if !std::mem::replace(&mut state.primed, true) {
            return ChangeKinds::NONE;
        }
        fired
    }
}

struct StopOnDrop {
    stop: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake.notify();
    }
}

impl ChangeSource for PollingSource {
    fn kinds(&self) -> ChangeKinds {
        self.shared.kinds
    }

    fn subscribe(&self, sink: ChangeSender) -> Result<Subscription> {
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(Notify::new());
        let guard = StopOnDrop { stop: stop.clone(), wake: wake.clone() };
        let (shared, clock, interval) = (self.shared.clone(), self.clock.clone(), self.interval);
        // Prime on the subscribing thread so changes from this moment on are reported.
        shared.poll_once();
        std::thread::Builder::new().name("cu-wait-poll".into()).spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let seen = wake.generation();
                for kind in shared.poll_once().iter() {
                    if !sink.send(kind) {
                        return;
                    }
                }
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                clock.wait(&wake, seen, interval);
            }
        })?;
        Ok(Subscription::new(guard))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;
    use cu_core::mock::MockComputer;
    use cu_core::AppControl;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn published_details_are_kept_not_dropped() {
        let hub = ChangeHub::new();
        let sender = hub.sender();
        let rect = Rect::new(1.0, 2.0, 3.0, 4.0);
        assert!(sender.send(ChangeEvent::new(ChangeKind::Screen).with_rect(rect)));
        assert!(sender.send(ChangeEvent::new(ChangeKind::Focus).with_pid(42)));
        assert_eq!(hub.last_event(ChangeKind::Screen).unwrap().rect, Some(rect));
        assert_eq!(hub.last_event(ChangeKind::Focus).unwrap().pid, Some(42));
        assert!(hub.last_event(ChangeKind::Windows).is_none());
        for _ in 0..ChangeHub::RECENT {
            hub.publish(ChangeKind::Windows.into());
        }
        let recent = hub.recent_events();
        assert_eq!(recent.len(), ChangeHub::RECENT);
        assert!(recent.iter().all(|e| e.kind == ChangeKind::Windows));
    }

    #[test]
    fn kinds_set_operations() {
        let k = ChangeKinds::SCREEN | ChangeKinds::FOCUS;
        assert!(k.contains(ChangeKind::Screen) && !k.contains(ChangeKind::Windows));
        assert!(
            k.contains_all(ChangeKinds::FOCUS) && !k.contains_all(ChangeKinds::FOCUS | ChangeKinds::APPS)
        );
        assert!(k.contains_all(ChangeKinds::NONE) && !ChangeKinds::NONE.intersects(k));
        assert_eq!(k.iter().collect::<Vec<_>>(), [ChangeKind::Screen, ChangeKind::Focus]);
        assert_eq!(format!("{k:?}"), "{Screen, Focus}");
    }

    #[test]
    fn hub_wakes_on_interest_and_reports_each_event_once_per_cursor() {
        let clock = ManualClock::new();
        let hub = ChangeHub::new();
        let abort = AbortSignal::new();
        let (a, b) = (hub.sender(), hub.sender());
        clock.at(10 * MS, move || {
            a.send(ChangeKind::Windows);
        });
        clock.at(30 * MS, move || {
            b.send(ChangeEvent::new(ChangeKind::Screen).with_rect(Rect::new(0.0, 0.0, 1.0, 1.0)).with_pid(7));
        });
        let mut first = hub.cursor();
        let mut second = hub.cursor();
        // The Windows event at 10 ms is not of interest: the wait runs on to the Screen event.
        let fired = hub.wait(&clock, &mut first, ChangeKinds::SCREEN, 100 * MS, &abort);
        assert_eq!(clock.now(), 30 * MS);
        assert_eq!(fired, ChangeKinds::SCREEN | ChangeKinds::WINDOWS);
        assert_eq!(hub.poll(&mut first), ChangeKinds::NONE);
        // An independent cursor still sees both.
        assert_eq!(hub.poll(&mut second), ChangeKinds::SCREEN | ChangeKinds::WINDOWS);
        // Nothing more: times out with an empty set.
        assert_eq!(hub.wait(&clock, &mut first, ChangeKinds::SCREEN, 50 * MS, &abort), ChangeKinds::NONE);
        assert_eq!(clock.now(), 80 * MS);
    }

    #[test]
    fn abort_ends_a_hub_wait_at_once() {
        let clock = ManualClock::new();
        let hub = ChangeHub::new();
        let abort = AbortSignal::new();
        abort.listen(hub.notify());
        let a = abort.clone();
        clock.at(5 * MS, move || a.abort());
        let mut cursor = hub.cursor();
        hub.wait(&clock, &mut cursor, ChangeKinds::SCREEN, 100 * MS, &abort);
        assert_eq!(clock.now(), 5 * MS);
    }

    struct FakeSource(ChangeKinds, Arc<AtomicBool>);

    impl ChangeSource for FakeSource {
        fn kinds(&self) -> ChangeKinds {
            self.0
        }
        fn subscribe(&self, sink: ChangeSender) -> Result<Subscription> {
            for kind in self.0.iter() {
                sink.send(kind);
            }
            struct Flag(Arc<AtomicBool>);
            impl Drop for Flag {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }
            Ok(Subscription::new(Flag(self.1.clone())))
        }
    }

    #[test]
    fn several_sources_combine_in_one_hub() {
        let dropped = Arc::new(AtomicBool::new(false));
        let hub = ChangeHub::new();
        let mut cursor = hub.cursor();
        hub.attach(&FakeSource(ChangeKinds::SCREEN, dropped.clone())).unwrap();
        hub.attach(&FakeSource(ChangeKinds::FOCUS | ChangeKinds::WINDOWS, dropped.clone())).unwrap();
        assert_eq!(hub.pushed(), ChangeKinds::SCREEN | ChangeKinds::FOCUS | ChangeKinds::WINDOWS);
        assert_eq!(hub.poll(&mut cursor), hub.pushed());
        let sender = hub.sender();
        assert!(sender.send(ChangeKind::Apps));
        drop(hub);
        assert!(dropped.load(Ordering::SeqCst), "subscriptions end with the hub");
        assert!(!sender.send(ChangeKind::Apps));
    }

    #[test]
    fn polling_source_reports_what_changed() {
        let mock = MockComputer::new();
        let source = PollingSource::new(mock.backend()).with_kinds(
            ChangeKinds::FRONTMOST_APP | ChangeKinds::WINDOWS | ChangeKinds::APPS | ChangeKinds::FOCUS,
        );
        assert_eq!(source.poll_once(), ChangeKinds::NONE, "first probe only primes");
        assert_eq!(source.poll_once(), ChangeKinds::NONE);
        let mut windows = mock.windows().unwrap();
        windows[0].title = "Renamed".into();
        mock.set_windows(windows);
        assert_eq!(source.poll_once(), ChangeKinds::WINDOWS);
        cu_core::Accessibility::focus(&mock, &cu_core::ElementId::new("mock:field")).unwrap();
        assert_eq!(source.poll_once(), ChangeKinds::FOCUS);
        mock.set_apps(Vec::new());
        assert_eq!(source.poll_once(), ChangeKinds::FRONTMOST_APP | ChangeKinds::APPS);
        assert_eq!(source.poll_once(), ChangeKinds::NONE);
    }

    #[test]
    fn polling_source_thread_delivers_and_stops() {
        let mock = MockComputer::new();
        let hub = ChangeHub::new();
        let source = PollingSource::new(mock.backend()).with_interval(MS);
        hub.attach(&source).unwrap();
        assert!(hub.pushed().contains_all(ChangeKinds::WINDOWS | ChangeKinds::APPS));
        let mut cursor = hub.cursor();
        mock.set_windows(Vec::new());
        let fired = hub.wait(
            &SystemClock,
            &mut cursor,
            ChangeKinds::WINDOWS,
            Duration::from_secs(20),
            &AbortSignal::new(),
        );
        assert!(fired.contains(ChangeKind::Windows));
    }
}
