//! Change notifications: what an application says has changed, delivered to whoever asked.
//!
//! On macOS the events come from an `AXObserver` per application
//! ([`AxBackend::watch`](crate::AxBackend::watch)); everything here is platform-free so that
//! consumers (event-driven settling, caches) can be written and tested against a [`ChangeHub`]
//! fed by hand.
//!
//! Two ways to consume:
//!
//! * a [`ChangeSubscription`] — a bounded queue with blocking [`wait`](ChangeSubscription::wait)
//!   and a ready-made [`wait_quiet`](ChangeSubscription::wait_quiet) for "the UI has settled";
//! * a callback ([`ChangeHub::on_change`]) run on the delivering thread, for callers that want
//!   to wake their own machinery.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use cu_core::{ElementId, Pid, Result};

/// What kind of change an accessibility notification reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ChangeKind {
    /// An element's value changed (text typed, a slider or scroll bar moved, a checkbox toggled).
    ValueChanged,
    /// An element's title changed.
    TitleChanged,
    /// Keyboard focus moved to another element or window.
    FocusChanged,
    /// A window, sheet or drawer appeared.
    WindowCreated,
    WindowMoved,
    WindowResized,
    /// A window was minimised or restored.
    WindowMinimized,
    /// Elements were laid out again, moved or resized, or their number changed.
    LayoutChanged,
    /// The selection (children, rows, cells, text) of an element changed.
    SelectionChanged,
    ElementCreated,
    ElementDestroyed,
    MenuOpened,
    MenuClosed,
    /// The application was activated, deactivated, hidden or shown.
    AppChanged,
    /// Web content finished loading, a live region changed, a busy flag flipped, …
    ContentChanged,
    /// A notification this crate does not classify.
    Other,
}

/// The notifications an observer registers for, with their classification.
pub const NOTIFICATIONS: &[(&str, ChangeKind)] = &[
    ("AXUIElementDestroyed", ChangeKind::ElementDestroyed),
    ("AXCreated", ChangeKind::ElementCreated),
    ("AXValueChanged", ChangeKind::ValueChanged),
    ("AXTitleChanged", ChangeKind::TitleChanged),
    ("AXFocusedUIElementChanged", ChangeKind::FocusChanged),
    ("AXFocusedWindowChanged", ChangeKind::FocusChanged),
    ("AXMainWindowChanged", ChangeKind::FocusChanged),
    ("AXWindowCreated", ChangeKind::WindowCreated),
    ("AXSheetCreated", ChangeKind::WindowCreated),
    ("AXDrawerCreated", ChangeKind::WindowCreated),
    ("AXWindowMoved", ChangeKind::WindowMoved),
    ("AXWindowResized", ChangeKind::WindowResized),
    ("AXWindowMiniaturized", ChangeKind::WindowMinimized),
    ("AXWindowDeminiaturized", ChangeKind::WindowMinimized),
    ("AXApplicationActivated", ChangeKind::AppChanged),
    ("AXApplicationDeactivated", ChangeKind::AppChanged),
    ("AXApplicationHidden", ChangeKind::AppChanged),
    ("AXApplicationShown", ChangeKind::AppChanged),
    ("AXSelectedChildrenChanged", ChangeKind::SelectionChanged),
    ("AXSelectedRowsChanged", ChangeKind::SelectionChanged),
    ("AXSelectedColumnsChanged", ChangeKind::SelectionChanged),
    ("AXSelectedCellsChanged", ChangeKind::SelectionChanged),
    ("AXSelectedTextChanged", ChangeKind::SelectionChanged),
    ("AXRowCountChanged", ChangeKind::LayoutChanged),
    ("AXRowExpanded", ChangeKind::LayoutChanged),
    ("AXRowCollapsed", ChangeKind::LayoutChanged),
    ("AXLayoutChanged", ChangeKind::LayoutChanged),
    ("AXResized", ChangeKind::LayoutChanged),
    ("AXMoved", ChangeKind::LayoutChanged),
    ("AXExpandedChanged", ChangeKind::LayoutChanged),
    ("AXMenuOpened", ChangeKind::MenuOpened),
    ("AXMenuClosed", ChangeKind::MenuClosed),
    ("AXMenuItemSelected", ChangeKind::SelectionChanged),
    ("AXElementBusyChanged", ChangeKind::ContentChanged),
    ("AXLoadComplete", ChangeKind::ContentChanged),
    ("AXLiveRegionChanged", ChangeKind::ContentChanged),
    ("AXLiveRegionCreated", ChangeKind::ContentChanged),
    ("AXEnabledChanged", ChangeKind::ContentChanged),
];

impl ChangeKind {
    /// Classify an accessibility notification name such as `AXValueChanged`.
    pub fn from_notification(name: &str) -> Self {
        NOTIFICATIONS.iter().find(|(n, _)| *n == name).map_or(ChangeKind::Other, |(_, kind)| *kind)
    }

    const fn bit(self) -> u32 {
        1 << self as u32
    }
}

/// A set of [`ChangeKind`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeMask(u32);

impl ChangeMask {
    /// Every kind, including ones added later.
    pub const ALL: ChangeMask = ChangeMask(u32::MAX);
    pub const NONE: ChangeMask = ChangeMask(0);

    pub fn of(kinds: &[ChangeKind]) -> Self {
        ChangeMask(kinds.iter().fold(0, |bits, kind| bits | kind.bit()))
    }

    pub fn with(self, kind: ChangeKind) -> Self {
        ChangeMask(self.0 | kind.bit())
    }

    pub fn contains(self, kind: ChangeKind) -> bool {
        self.0 & kind.bit() != 0
    }
}

impl Default for ChangeMask {
    fn default() -> Self {
        ChangeMask::ALL
    }
}

/// One change reported by an application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEvent {
    pub pid: Pid,
    pub kind: ChangeKind,
    /// The raw notification name, e.g. `AXValueChanged`.
    pub notification: &'static str,
    /// The element the notification is about, when the source could mint an id for it.
    pub element: Option<ElementId>,
    pub at: Instant,
}

/// Events a subscription holds before it starts dropping the oldest.
const QUEUE_LIMIT: usize = 1024;

struct Queue {
    events: VecDeque<ChangeEvent>,
    /// Events dropped because the subscriber did not keep up.
    lost: u64,
    closed: bool,
}

struct Inbox {
    pid: Option<Pid>,
    mask: ChangeMask,
    queue: Mutex<Queue>,
    ready: Condvar,
    /// Events ever accepted by this subscription (delivered, queued or lost).
    seen: AtomicU64,
}

impl Inbox {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wants(&self, event: &ChangeEvent) -> bool {
        self.pid.map_or(true, |pid| pid == event.pid) && self.mask.contains(event.kind)
    }
}

/// A waitable stream of [`ChangeEvent`]s. Dropping it unsubscribes.
pub struct ChangeSubscription {
    inbox: Arc<Inbox>,
    /// Keeps whatever produces the events alive (on macOS: the observer registration).
    _source: Option<Arc<dyn Send + Sync>>,
}

impl std::fmt::Debug for ChangeSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeSubscription")
            .field("pid", &self.inbox.pid)
            .field("seen", &self.seen())
            .finish_non_exhaustive()
    }
}

impl ChangeSubscription {
    /// Attach something that must live as long as the subscription.
    pub fn keep_alive(mut self, source: Arc<dyn Send + Sync>) -> Self {
        self._source = Some(source);
        self
    }

    /// The next queued event, without waiting.
    pub fn try_next(&self) -> Option<ChangeEvent> {
        self.inbox.lock().events.pop_front()
    }

    /// The next event, waiting up to `timeout` for one. `None` on timeout, or when the hub is
    /// gone and the queue is empty.
    pub fn wait(&self, timeout: Duration) -> Option<ChangeEvent> {
        let deadline = Instant::now() + timeout;
        let mut queue = self.inbox.lock();
        loop {
            if let Some(event) = queue.events.pop_front() {
                return Some(event);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || queue.closed {
                return None;
            }
            queue = self.inbox.ready.wait_timeout(queue, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Wait until no event has arrived for `quiet`, consuming events as they come. Returns
    /// `true` once that happens and `false` if `timeout` passes first — the application kept
    /// changing. This is "wait for the UI to settle" without polling the tree.
    pub fn wait_quiet(&self, quiet: Duration, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.wait(quiet.min(left)) {
                Some(_) if left.is_zero() => return false,
                Some(_) => {}
                // Nothing for `quiet` — unless the timeout cut the wait short.
                None => return left >= quiet,
            }
        }
    }

    /// Discard everything queued; returns how many events that was.
    pub fn drain(&self) -> usize {
        let mut queue = self.inbox.lock();
        let count = queue.events.len();
        queue.events.clear();
        count
    }

    /// How many matching events this subscription has been sent since it was created. Cheap
    /// (one atomic load): compare two readings to learn whether anything changed in between.
    pub fn seen(&self) -> u64 {
        self.inbox.seen.load(Ordering::Acquire)
    }

    /// Events dropped because the queue was full.
    pub fn lost(&self) -> u64 {
        self.inbox.lock().lost
    }
}

impl Drop for ChangeSubscription {
    fn drop(&mut self) {
        self.inbox.lock().closed = true;
    }
}

type Callback = dyn Fn(&ChangeEvent) + Send + Sync;

struct Listener {
    pid: Option<Pid>,
    mask: ChangeMask,
    callback: Box<Callback>,
}

/// Keeps a callback registered with a [`ChangeHub`]; dropping it unregisters the callback.
pub struct ChangeCallback {
    _listener: Arc<Listener>,
    _source: Option<Arc<dyn Send + Sync>>,
}

impl ChangeCallback {
    /// Attach something that must live as long as the registration.
    pub fn keep_alive(mut self, source: Arc<dyn Send + Sync>) -> Self {
        self._source = Some(source);
        self
    }
}

impl std::fmt::Debug for ChangeCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeCallback").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Subscribers {
    inboxes: Vec<Weak<Inbox>>,
    listeners: Vec<Weak<Listener>>,
}

/// Fans [`ChangeEvent`]s out to subscriptions and callbacks.
#[derive(Default)]
pub struct ChangeHub {
    subscribers: Mutex<Subscribers>,
    /// Live subscriptions plus callbacks, so `emit` can return early when nobody listens.
    count: AtomicU64,
}

impl std::fmt::Debug for ChangeHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeHub").field("subscribers", &self.count.load(Ordering::Relaxed)).finish()
    }
}

impl ChangeHub {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Subscribers> {
        self.subscribers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Subscribe to events of `pid` (`None` = every application) whose kind is in `mask`.
    pub fn subscribe(&self, pid: Option<Pid>, mask: ChangeMask) -> ChangeSubscription {
        let inbox = Arc::new(Inbox {
            pid,
            mask,
            queue: Mutex::new(Queue { events: VecDeque::new(), lost: 0, closed: false }),
            ready: Condvar::new(),
            seen: AtomicU64::new(0),
        });
        let mut subscribers = self.lock();
        subscribers.inboxes.retain(|w| w.strong_count() > 0);
        subscribers.inboxes.push(Arc::downgrade(&inbox));
        self.recount(&subscribers);
        ChangeSubscription { inbox, _source: None }
    }

    /// Run `callback` for every matching event, on whichever thread delivers it (on macOS the
    /// observer's own thread). Keep it short and do not call back into the hub from it.
    pub fn on_change(
        &self,
        pid: Option<Pid>,
        mask: ChangeMask,
        callback: impl Fn(&ChangeEvent) + Send + Sync + 'static,
    ) -> ChangeCallback {
        let listener = Arc::new(Listener { pid, mask, callback: Box::new(callback) });
        let mut subscribers = self.lock();
        subscribers.listeners.retain(|w| w.strong_count() > 0);
        subscribers.listeners.push(Arc::downgrade(&listener));
        self.recount(&subscribers);
        ChangeCallback { _listener: listener, _source: None }
    }

    fn recount(&self, subscribers: &Subscribers) {
        let live = subscribers.inboxes.len() + subscribers.listeners.len();
        self.count.store(live as u64, Ordering::Release);
    }

    /// Whether anybody might be listening. May briefly stay `true` after the last subscriber
    /// is dropped; never `false` while one exists.
    pub fn has_subscribers(&self) -> bool {
        self.count.load(Ordering::Acquire) > 0
    }

    /// Whether a subscriber is interested in events of `pid`.
    pub fn wants(&self, pid: Pid) -> bool {
        if !self.has_subscribers() {
            return false;
        }
        let subscribers = self.lock();
        let matches = |p: Option<Pid>| p.map_or(true, |p| p == pid);
        subscribers.inboxes.iter().filter_map(Weak::upgrade).any(|i| matches(i.pid))
            || subscribers.listeners.iter().filter_map(Weak::upgrade).any(|l| matches(l.pid))
    }

    /// Deliver an event. Returns how many subscriptions and callbacks received it.
    pub fn emit(&self, event: &ChangeEvent) -> usize {
        if !self.has_subscribers() {
            return 0;
        }
        let (inboxes, listeners) = {
            let mut subscribers = self.lock();
            let before = subscribers.inboxes.len() + subscribers.listeners.len();
            subscribers.inboxes.retain(|w| w.strong_count() > 0);
            subscribers.listeners.retain(|w| w.strong_count() > 0);
            if subscribers.inboxes.len() + subscribers.listeners.len() != before {
                self.recount(&subscribers);
            }
            let inboxes: Vec<Arc<Inbox>> = subscribers.inboxes.iter().filter_map(Weak::upgrade).collect();
            let listeners: Vec<Arc<Listener>> =
                subscribers.listeners.iter().filter_map(Weak::upgrade).collect();
            (inboxes, listeners)
        };
        // Deliver outside the hub lock, so a callback may subscribe or unsubscribe.
        let mut delivered = 0;
        for inbox in inboxes.iter().filter(|i| i.wants(event)) {
            let mut queue = inbox.lock();
            if queue.closed {
                continue;
            }
            if queue.events.len() >= QUEUE_LIMIT {
                queue.events.pop_front();
                queue.lost += 1;
            }
            queue.events.push_back(event.clone());
            inbox.seen.fetch_add(1, Ordering::AcqRel);
            drop(queue);
            inbox.ready.notify_all();
            delivered += 1;
        }
        for listener in listeners.iter().filter(|l| l.pid.map_or(true, |p| p == event.pid)) {
            if listener.mask.contains(event.kind) {
                (listener.callback)(event);
                delivered += 1;
            }
        }
        delivered
    }
}

/// Something that can report changes in applications. [`AxBackend`](crate::AxBackend)
/// implements it over `AXObserver`; [`ChangeHub`] implements it for tests and for feeding
/// events from elsewhere.
pub trait ChangeSource: Send + Sync {
    /// Start reporting changes of `pid` whose kind is in `mask`.
    fn subscribe(&self, pid: Pid, mask: ChangeMask) -> Result<ChangeSubscription>;
}

impl ChangeSource for ChangeHub {
    fn subscribe(&self, pid: Pid, mask: ChangeMask) -> Result<ChangeSubscription> {
        Ok(ChangeHub::subscribe(self, Some(pid), mask))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn event(pid: Pid, notification: &'static str) -> ChangeEvent {
        ChangeEvent {
            pid,
            kind: ChangeKind::from_notification(notification),
            notification,
            element: Some(ElementId::new(format!("{pid}.1.1"))),
            at: Instant::now(),
        }
    }

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn notifications_are_classified() {
        assert_eq!(ChangeKind::from_notification("AXValueChanged"), ChangeKind::ValueChanged);
        assert_eq!(ChangeKind::from_notification("AXFocusedUIElementChanged"), ChangeKind::FocusChanged);
        assert_eq!(ChangeKind::from_notification("AXWindowCreated"), ChangeKind::WindowCreated);
        assert_eq!(ChangeKind::from_notification("AXWindowMoved"), ChangeKind::WindowMoved);
        assert_eq!(ChangeKind::from_notification("AXLayoutChanged"), ChangeKind::LayoutChanged);
        assert_eq!(ChangeKind::from_notification("AXUIElementDestroyed"), ChangeKind::ElementDestroyed);
        assert_eq!(ChangeKind::from_notification("AXSomethingNew"), ChangeKind::Other);
        // Every registered name is distinct and classified as something specific.
        let mut names: Vec<&str> = NOTIFICATIONS.iter().map(|(n, _)| *n).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), NOTIFICATIONS.len());
        assert!(NOTIFICATIONS.iter().all(|(_, kind)| *kind != ChangeKind::Other));
    }

    #[test]
    fn masks() {
        let mask = ChangeMask::of(&[ChangeKind::ValueChanged, ChangeKind::FocusChanged]);
        assert!(mask.contains(ChangeKind::ValueChanged) && mask.contains(ChangeKind::FocusChanged));
        assert!(!mask.contains(ChangeKind::WindowMoved));
        assert!(mask.with(ChangeKind::WindowMoved).contains(ChangeKind::WindowMoved));
        assert!(ChangeMask::ALL.contains(ChangeKind::Other) && !ChangeMask::NONE.contains(ChangeKind::Other));
        assert_eq!(ChangeMask::default(), ChangeMask::ALL);
    }

    #[test]
    fn subscriptions_filter_by_application_and_kind() {
        let hub = ChangeHub::new();
        assert!(!hub.has_subscribers());
        assert_eq!(hub.emit(&event(1, "AXValueChanged")), 0);

        let values = hub.subscribe(Some(1), ChangeMask::of(&[ChangeKind::ValueChanged]));
        let everything = hub.subscribe(None, ChangeMask::ALL);
        assert!(hub.wants(1) && hub.wants(2));
        assert_eq!(hub.emit(&event(1, "AXValueChanged")), 2);
        assert_eq!(hub.emit(&event(1, "AXWindowMoved")), 1);
        assert_eq!(hub.emit(&event(2, "AXValueChanged")), 1);

        assert_eq!(values.seen(), 1);
        assert_eq!(values.try_next().map(|e| e.notification), Some("AXValueChanged"));
        assert_eq!(values.try_next(), None);
        assert_eq!(everything.seen(), 3);
        assert_eq!(everything.drain(), 3);

        drop(values);
        assert!(!hub.wants(1) || hub.wants(2), "the catch-all subscription still wants everything");
        drop(everything);
        assert_eq!(hub.emit(&event(1, "AXValueChanged")), 0);
        assert!(!hub.has_subscribers(), "emit prunes dead subscribers");
    }

    #[test]
    fn wait_blocks_until_an_event_or_the_timeout() {
        let hub = Arc::new(ChangeHub::new());
        let subscription = hub.subscribe(Some(1), ChangeMask::ALL);
        let started = Instant::now();
        assert_eq!(subscription.wait(20 * MS), None);
        assert!(started.elapsed() >= 20 * MS);

        let sender = hub.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(20 * MS);
            sender.emit(&event(1, "AXFocusedUIElementChanged"));
        });
        let got = subscription.wait(Duration::from_secs(5)).expect("event");
        assert_eq!(got.kind, ChangeKind::FocusChanged);
        assert_eq!(got.element, Some(ElementId::new("1.1.1")));
        thread.join().unwrap();
    }

    #[test]
    fn wait_quiet_reports_settling() {
        let hub = Arc::new(ChangeHub::new());
        let subscription = hub.subscribe(Some(1), ChangeMask::ALL);
        // Nothing happening at all is quiet.
        assert!(subscription.wait_quiet(10 * MS, 500 * MS));

        // A burst of events, then silence: settles after the burst.
        let sender = hub.clone();
        let burst = std::thread::spawn(move || {
            for _ in 0..5 {
                sender.emit(&event(1, "AXValueChanged"));
                std::thread::sleep(5 * MS);
            }
        });
        let started = Instant::now();
        assert!(subscription.wait_quiet(40 * MS, Duration::from_secs(5)));
        burst.join().unwrap();
        assert!(started.elapsed() >= 40 * MS);
        assert_eq!(subscription.try_next(), None, "settling consumed the burst");

        // An application that never stops changing does not settle.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (sender, flag) = (hub.clone(), stop.clone());
        let noisy = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                sender.emit(&event(1, "AXValueChanged"));
                std::thread::sleep(2 * MS);
            }
        });
        assert!(!subscription.wait_quiet(60 * MS, 150 * MS));
        stop.store(true, Ordering::Relaxed);
        noisy.join().unwrap();
        // A quiet period longer than the timeout can never be observed.
        assert!(!subscription.wait_quiet(50 * MS, 10 * MS));
    }

    #[test]
    fn callbacks_run_until_their_guard_is_dropped() {
        let hub = ChangeHub::new();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let guard = hub.on_change(Some(1), ChangeMask::of(&[ChangeKind::WindowCreated]), move |e| {
            assert_eq!(e.pid, 1);
            counter.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(hub.emit(&event(1, "AXWindowCreated")), 1);
        assert_eq!(hub.emit(&event(1, "AXSheetCreated")), 1);
        assert_eq!(hub.emit(&event(1, "AXValueChanged")), 0);
        assert_eq!(hub.emit(&event(2, "AXWindowCreated")), 0);
        assert_eq!(hits.load(Ordering::Relaxed), 2);
        drop(guard);
        assert_eq!(hub.emit(&event(1, "AXWindowCreated")), 0);
        assert_eq!(hits.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_slow_subscriber_loses_the_oldest_events_not_the_newest() {
        let hub = ChangeHub::new();
        let subscription = hub.subscribe(None, ChangeMask::ALL);
        for pid in 0..(QUEUE_LIMIT as Pid + 10) {
            hub.emit(&event(pid, "AXValueChanged"));
        }
        assert_eq!(subscription.lost(), 10);
        assert_eq!(subscription.seen(), QUEUE_LIMIT as u64 + 10);
        assert_eq!(subscription.try_next().map(|e| e.pid), Some(10));
        // Dropping the hub wakes waiters instead of leaving them to time out... eventually:
        // a closed subscription returns what is queued and then `None`.
        assert_eq!(subscription.drain(), QUEUE_LIMIT - 1);
    }

    #[test]
    fn the_hub_is_a_change_source() {
        let hub = ChangeHub::new();
        let source: &dyn ChangeSource = &hub;
        let subscription = source.subscribe(4, ChangeMask::ALL).unwrap();
        hub.emit(&event(4, "AXTitleChanged"));
        hub.emit(&event(5, "AXTitleChanged"));
        assert_eq!(subscription.seen(), 1);
    }
}
