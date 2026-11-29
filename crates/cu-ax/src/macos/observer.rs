//! Change tracking with `AXObserver`: one background run loop, one observer per watched
//! application. Every notification is counted, logged (which element, which notification) for
//! subtree-level cache invalidation, and published to the backend's [`ChangeHub`].

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::Instant;

use cu_core::Pid;
use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{
    kCFRunLoopDefaultMode, CFAbsoluteTimeGetCurrent, CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopTimer,
    CFString,
};

use super::sys::{self, AxElement};
use crate::change::{ChangeEvent, ChangeHub, ChangeKind, NOTIFICATIONS};
use crate::id;
use crate::registry::Registry;

struct SendPtr<T>(T);
// SAFETY: used only for CFRunLoop / CFRunLoopSource / AXObserver references and immutable
// CFStrings, which CoreFoundation documents as safe to retain, release and (for run loops)
// operate on from other threads.
unsafe impl<T> Send for SendPtr<T> {}
// SAFETY: as above; shared references are only used for the immutable strings.
unsafe impl<T> Sync for SendPtr<T> {}

/// Notifications kept per application for subtree invalidation. A cache that falls further
/// behind than this walks the whole tree again.
const LOG_LIMIT: usize = 512;

/// One notification: its sequence number, the element it is about and its name.
pub type Logged = (u64, AxElement, &'static str);

#[derive(Default)]
struct Log {
    /// Sequence number of the newest notification (they start at 1).
    newest: u64,
    entries: VecDeque<Logged>,
}

/// What the observer callback shares with the rest of the backend, per application.
pub struct Watched {
    pid: Pid,
    /// Mirrors `Log::newest` for lock-free reads.
    counter: AtomicU64,
    log: Mutex<Log>,
    hub: Arc<ChangeHub>,
    registry: Arc<Mutex<Registry<AxElement>>>,
}

impl Watched {
    /// How many notifications the application has posted since it was first watched.
    pub fn count(&self) -> u64 {
        self.counter.load(Ordering::Acquire)
    }

    /// The notifications posted after sequence number `after`, and the newest sequence number.
    /// `None` when some of them have already been dropped from the log.
    pub fn since(&self, after: u64) -> (u64, Option<Vec<Logged>>) {
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let wanted = log.newest.saturating_sub(after);
        if wanted as usize > log.entries.len() {
            return (log.newest, None);
        }
        let skip = log.entries.len() - wanted as usize;
        (log.newest, Some(log.entries.iter().skip(skip).cloned().collect()))
    }

    fn record(&self, element: AxElement, notification: &'static str) {
        {
            let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
            log.newest += 1;
            if log.entries.len() >= LOG_LIMIT {
                log.entries.pop_front();
            }
            let sequence = log.newest;
            log.entries.push_back((sequence, element.clone(), notification));
            self.counter.store(sequence, Ordering::Release);
        }
        if self.hub.wants(self.pid) {
            let id = {
                let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
                let (slot, generation) = registry.intern(&element);
                // Elements seen in a snapshot keep the path part of their id.
                id::with_tail(self.pid, (slot, generation), registry.note(slot, generation))
            };
            self.hub.emit(&ChangeEvent {
                pid: self.pid,
                kind: ChangeKind::from_notification(notification),
                notification,
                element: Some(id),
                at: Instant::now(),
            });
        }
    }
}

struct Watch {
    /// `None` when no notification could be registered: the application cannot be tracked.
    shared: Option<Arc<Watched>>,
    /// The observer and the application element it was registered on. Both are kept for as
    /// long as the tracker lives, registered or not: HIServices goes on using what it was
    /// handed in `AXObserverAddNotification` from a queue of its own after the call returns.
    _observer: Option<SendPtr<CFRetained<AXObserver>>>,
    _element: Option<AxElement>,
    /// The observer's key in the [`directory`].
    key: Option<usize>,
    source: Option<SendPtr<CFRetained<CFRunLoopSource>>>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(key) = self.key {
            directory().lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
        }
    }
}

/// The notification names as CFStrings that are never released.
///
/// `AXObserverAddNotification` is documented with the `kAX…Notification` constants in mind and
/// does not reliably retain the name: with a temporary string, HIServices was seen to crash in
/// `_AXObserverAddNotification` on one of its own dispatch queues a moment after registration.
fn notification_names() -> &'static [SendPtr<CFRetained<CFString>>] {
    static NAMES: OnceLock<Vec<SendPtr<CFRetained<CFString>>>> = OnceLock::new();
    NAMES.get_or_init(|| {
        NOTIFICATIONS.iter().map(|(name, _)| SendPtr(CFString::from_static_str(name))).collect()
    })
}

struct State {
    run_loop: Option<SendPtr<CFRetained<CFRunLoop>>>,
    thread: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    watches: HashMap<Pid, Watch>,
    /// Watches of applications that have exited. They are only released together with the
    /// tracker, once its run loop has stopped: nothing may free an observer that a callback
    /// could still be running for.
    retired: Vec<Watch>,
}

/// Tracks, per application, the accessibility notifications it posts.
pub struct ChangeTracker {
    state: Mutex<State>,
    hub: Arc<ChangeHub>,
    registry: Arc<Mutex<Registry<AxElement>>>,
}

/// The static name of a notification the observer registered for.
fn known_notification(name: &CFString) -> &'static str {
    let name = sys::string(name);
    NOTIFICATIONS.iter().map(|(n, _)| *n).find(|n| *n == name).unwrap_or("AXUnknown")
}

/// Every live watch, by the address of its observer.
///
/// The callback finds its state here instead of through the `refcon` argument, which is always
/// null. That is deliberate: on macOS 26, when the observed application has accessibility
/// content served by helper processes (system menu items, remote views), HIServices
/// re-registers the observer's notifications for them from a queue of its own
/// (`processObserverForRemoteProcessNotifications`) and, in doing so, passes the *refcon* where
/// `_AXObserverAddNotification` expects the notification name. A refcon that is a pointer to
/// anything but a string then crashes the observing process a moment after registration
/// (seen as a segfault with a Rust pointer and as `-[__NSCFNumber length]: unrecognized
/// selector` with a `CFNumber`); a null one is rejected as an illegal argument and nothing
/// happens.
fn directory() -> &'static Mutex<HashMap<usize, Weak<Watched>>> {
    static DIRECTORY: OnceLock<Mutex<HashMap<usize, Weak<Watched>>>> = OnceLock::new();
    DIRECTORY.get_or_init(Default::default)
}

unsafe extern "C-unwind" fn on_notification(
    observer: NonNull<AXObserver>,
    element: NonNull<AXUIElement>,
    notification: NonNull<CFString>,
    _refcon: *mut c_void,
) {
    // `record` runs user callbacks (`on_change`). A panic must not unwind into HIServices and
    // CFRunLoop, whose frames are not written to be unwound through (the run loop would be
    // left mid-callout); the panic hook has already reported it, so it is dropped here.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let key = observer.as_ptr() as usize;
        let watched =
            directory().lock().unwrap_or_else(PoisonError::into_inner).get(&key).and_then(Weak::upgrade);
        let Some(watched) = watched else { return };
        // SAFETY: the observer passes live objects that stay valid for the duration of the
        // call; `from_cf` retains the element for as long as the log keeps it.
        let (element, notification) = unsafe { (element.as_ref(), notification.as_ref()) };
        if let Some(element) = AxElement::from_cf(element.as_ref()) {
            watched.record(element, known_notification(notification));
        }
    }));
}

unsafe extern "C-unwind" fn keep_alive(_timer: *mut CFRunLoopTimer, _info: *mut c_void) {}

fn spawn_run_loop(stop: Arc<AtomicBool>) -> Option<(SendPtr<CFRetained<CFRunLoop>>, JoinHandle<()>)> {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("cu-ax-observer".into())
        .spawn(move || {
            let Some(run_loop) = CFRunLoop::current() else { return };
            // A run loop with no sources returns immediately; a timer that effectively never
            // fires keeps it parked until `stop`.
            // SAFETY: null allocator and context are allowed; the callout is a valid no-op.
            let timer = unsafe {
                CFRunLoopTimer::new(
                    None,
                    CFAbsoluteTimeGetCurrent() + 1.0e10,
                    1.0e10,
                    0,
                    0,
                    Some(keep_alive),
                    std::ptr::null_mut(),
                )
            };
            // SAFETY: the mode constant is an immutable framework global.
            run_loop.add_timer(timer.as_deref(), unsafe { kCFRunLoopDefaultMode });
            if tx.send(SendPtr(run_loop)).is_err() {
                return;
            }
            // `stop` can race with the loop starting, so the owner keeps stopping until this
            // thread has actually finished; re-entering here is only for a spurious return.
            while !stop.load(Ordering::Acquire) {
                CFRunLoop::run();
            }
        })
        .ok()?;
    let run_loop = rx.recv().ok()?;
    Some((run_loop, thread))
}

impl ChangeTracker {
    pub fn new(hub: Arc<ChangeHub>, registry: Arc<Mutex<Registry<AxElement>>>) -> Self {
        Self {
            state: Mutex::new(State {
                run_loop: None,
                thread: None,
                stop: Arc::new(AtomicBool::new(false)),
                watches: HashMap::new(),
                retired: Vec::new(),
            }),
            hub,
            registry,
        }
    }

    /// The notification state of an application that is already being observed.
    pub fn watched(&self, pid: Pid) -> Option<Arc<Watched>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.watches.get(&pid).and_then(|w| w.shared.clone())
    }

    /// The notification state of an application, registering an observer on first use.
    ///
    /// `None` means the application cannot be observed (no notification could be registered),
    /// so nothing about it may be cached.
    pub fn watch(&self, pid: Pid, app: &AxElement) -> Option<Arc<Watched>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(watch) = state.watches.get(&pid) {
            return watch.shared.clone();
        }
        // Drop watches of applications that have exited before adding another.
        let dead: Vec<Pid> = state.watches.keys().copied().filter(|&p| !sys::process_exists(p)).collect();
        for p in dead {
            state.unwatch(p);
        }
        if state.run_loop.is_none() {
            let (run_loop, thread) = spawn_run_loop(state.stop.clone())?;
            state.run_loop = Some(run_loop);
            state.thread = Some(thread);
        }
        let shared = Arc::new(Watched {
            pid,
            counter: AtomicU64::new(0),
            log: Mutex::new(Log::default()),
            hub: self.hub.clone(),
            registry: self.registry.clone(),
        });
        let watch = state.watch(pid, app, shared);
        let shared = watch.shared.clone();
        state.watches.insert(pid, watch);
        shared
    }
}

impl State {
    fn watch(&mut self, pid: Pid, app: &AxElement, shared: Arc<Watched>) -> Watch {
        let untracked = || Watch { shared: None, _observer: None, _element: None, key: None, source: None };
        let Some(run_loop) = &self.run_loop else { return untracked() };
        let mut raw: *mut AXObserver = std::ptr::null_mut();
        // SAFETY: valid callback and out pointer; on success `raw` holds a +1 observer.
        let error = unsafe { AXObserver::create(pid, Some(on_notification), NonNull::from(&mut raw)) };
        let Some(raw) = NonNull::new(raw).filter(|_| error == AXError::Success) else { return untracked() };
        // SAFETY: AXObserverCreate returned a +1 reference that we now own.
        let observer = unsafe { CFRetained::from_raw(raw) };

        let key = CFRetained::as_ptr(&observer).as_ptr() as usize;
        directory().lock().unwrap_or_else(PoisonError::into_inner).insert(key, Arc::downgrade(&shared));
        let mut watch = untracked();
        watch.key = Some(key);
        // From here on the watch owns the observer, whichever way this function returns.
        watch._observer = Some(SendPtr(observer.clone()));
        let Some(element) = app.as_cf().downcast_ref::<AXUIElement>() else { return watch };
        let mut registered = 0;
        for name in notification_names() {
            // SAFETY: valid observer and element; the name is a string that is never released;
            // the refcon is null on purpose (see `directory`).
            if unsafe { observer.add_notification(element, &name.0, std::ptr::null_mut()) }
                == AXError::Success
            {
                registered += 1;
            }
        }
        // Registered or not, the observer and element stay alive (see `Watch`).
        watch._element = Some(app.clone());
        if registered == 0 {
            return watch;
        }
        // SAFETY: valid observer; the source is retained by the returned wrapper.
        let source = unsafe { observer.run_loop_source() };
        // SAFETY: the mode constant is an immutable framework global.
        run_loop.0.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        run_loop.0.wake_up();
        watch.shared = Some(shared);
        watch.source = Some(SendPtr(source));
        watch
    }

    fn unwatch(&mut self, pid: Pid) {
        if let Some(mut watch) = self.watches.remove(&pid) {
            if let (Some(run_loop), Some(source)) = (&self.run_loop, &watch.source) {
                // SAFETY: the mode constant is an immutable framework global.
                run_loop.0.remove_source(Some(&source.0), unsafe { kCFRunLoopDefaultMode });
            }
            // Only the observer must outlive the run loop. The shared state (its log holds up
            // to `LOG_LIMIT` retained elements) goes now: a callback still in flight holds its
            // own `Arc`, and later ones find the directory's `Weak` dead and return.
            watch.shared = None;
            self.retired.push(watch);
        }
    }
}

impl Drop for ChangeTracker {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        let pids: Vec<Pid> = state.watches.keys().copied().collect();
        for pid in pids {
            state.unwatch(pid);
        }
        state.stop.store(true, Ordering::Release);
        if let (Some(run_loop), Some(thread)) = (state.run_loop.take(), state.thread.take()) {
            if thread.thread().id() == std::thread::current().id() {
                // Dropped by a change callback on the observer thread itself (one that held the
                // last reference to the backend): it cannot wait for its own thread to end.
                // Stopping takes effect once the callback returns, and the thread then ends
                // detached. The observers are leaked rather than released under a callout of
                // HIServices that may still be using one.
                run_loop.0.stop();
                std::mem::forget(std::mem::take(&mut state.retired));
                return;
            }
            // A stop issued before the thread entered its run loop is lost, so repeat it.
            while !thread.is_finished() {
                run_loop.0.stop();
                run_loop.0.wake_up();
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            let _ = thread.join();
        }
        // Only now is it certain no callback can touch the shared state.
        state.retired.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_loop_thread_starts_and_stops_cleanly() {
        let tracker =
            || ChangeTracker::new(Arc::new(ChangeHub::new()), Arc::new(Mutex::new(Registry::new(16, 0))));
        for _ in 0..20 {
            let tracker = tracker();
            let pid = std::process::id() as Pid;
            // This process has no accessibility server (and possibly no permission), so no
            // notification can be registered: it must report "cannot be tracked", and say so
            // again from its memo, without hanging on drop.
            let first = tracker.watch(pid, &AxElement::application(pid));
            let second = tracker.watch(pid, &AxElement::application(pid));
            assert_eq!(first.is_some(), second.is_some());
            if !sys::is_trusted() {
                assert!(first.is_none());
            }
        }
        // Dropping a tracker that never started a thread is a no-op.
        drop(tracker());
    }

    #[test]
    fn the_log_hands_out_what_was_posted_since_a_sequence_number() {
        let hub = Arc::new(ChangeHub::new());
        let registry = Arc::new(Mutex::new(Registry::new(16, 0)));
        let watched = Watched {
            pid: 1,
            counter: AtomicU64::new(0),
            log: Mutex::new(Log::default()),
            hub: hub.clone(),
            registry: registry.clone(),
        };
        let (a, b) = (AxElement::application(1), AxElement::application(2));
        assert_eq!(watched.since(0).0, 0);
        assert!(watched.since(0).1.unwrap().is_empty());
        watched.record(a.clone(), "AXValueChanged");
        watched.record(b.clone(), "AXWindowMoved");
        assert_eq!(watched.count(), 2);
        let (newest, all) = watched.since(0);
        let all = all.unwrap();
        assert_eq!((newest, all.len()), (2, 2));
        assert!(all[0].1 == a && all[0].2 == "AXValueChanged" && all[0].0 == 1);
        let (_, tail) = watched.since(1);
        let tail = tail.unwrap();
        assert!(tail.len() == 1 && tail[0].1 == b && tail[0].2 == "AXWindowMoved");
        assert!(watched.since(2).1.unwrap().is_empty());
        // Nobody subscribed: nothing was interned for events.
        assert_eq!(registry.lock().unwrap().len(), 0);

        // With a subscriber, events carry an id that resolves through the registry.
        let subscription = hub.subscribe(Some(1), crate::change::ChangeMask::ALL);
        watched.record(a.clone(), "AXFocusedUIElementChanged");
        let event = subscription.try_next().expect("event");
        assert_eq!((event.pid, event.kind), (1, ChangeKind::FocusChanged));
        let (slot, generation) = id::handle_of(event.element.unwrap().as_str()).unwrap();
        assert!(registry.lock().unwrap().get(slot, generation) == Some(a.clone()));

        // A reader that fell too far behind is told so instead of getting a partial list.
        for _ in 0..LOG_LIMIT + 5 {
            watched.record(a.clone(), "AXValueChanged");
        }
        assert!(watched.since(3).1.is_none());
        assert_eq!(watched.since(watched.count() - 10).1.unwrap().len(), 10);
        assert_eq!(known_notification(&CFString::from_static_str("AXMoved")), "AXMoved");
        assert_eq!(known_notification(&CFString::from_static_str("AXBogus")), "AXUnknown");
    }

    #[test]
    fn a_retired_watch_releases_its_log_at_once() {
        let shared = Arc::new(Watched {
            pid: 4343,
            counter: AtomicU64::new(0),
            log: Mutex::new(Log::default()),
            hub: Arc::new(ChangeHub::new()),
            registry: Arc::new(Mutex::new(Registry::new(16, 0))),
        });
        shared.record(AxElement::application(4343), "AXValueChanged");
        let mut state = State {
            run_loop: None,
            thread: None,
            stop: Arc::new(AtomicBool::new(false)),
            watches: HashMap::new(),
            retired: Vec::new(),
        };
        let watch =
            Watch { shared: Some(shared.clone()), _observer: None, _element: None, key: None, source: None };
        state.watches.insert(4343, watch);
        state.unwatch(4343);
        assert_eq!(state.retired.len(), 1);
        assert_eq!(Arc::strong_count(&shared), 1, "the retired watch no longer keeps the log alive");
    }

    #[test]
    fn a_tracker_dropped_on_its_own_observer_thread_does_not_hang() {
        use objc2_core_foundation::CFRunLoopTimerContext;
        type Payload = (Mutex<Option<ChangeTracker>>, mpsc::Sender<()>);

        unsafe extern "C-unwind" fn fire(_timer: *mut CFRunLoopTimer, info: *mut c_void) {
            // SAFETY: `info` is the leaked box below, and a one-shot timer fires once.
            let payload = unsafe { Box::from_raw(info.cast::<Payload>()) };
            // What a callback holding the last reference to the backend does.
            drop(payload.0.lock().unwrap().take());
            let _ = payload.1.send(());
        }

        let tracker =
            ChangeTracker::new(Arc::new(ChangeHub::new()), Arc::new(Mutex::new(Registry::new(16, 0))));
        let pid = std::process::id() as Pid;
        let _ = tracker.watch(pid, &AxElement::application(pid)); // starts the run-loop thread
        let run_loop =
            tracker.state.lock().unwrap().run_loop.as_ref().map(|r| r.0.clone()).expect("run loop");
        let (tx, rx) = mpsc::channel();
        let payload: Box<Payload> = Box::new((Mutex::new(Some(tracker)), tx));
        let mut context = CFRunLoopTimerContext {
            version: 0,
            info: Box::into_raw(payload).cast(),
            retain: None,
            release: None,
            copyDescription: None,
        };
        // SAFETY: a one-shot timer (interval 0) firing now; the context is copied by CF.
        let timer = unsafe {
            CFRunLoopTimer::new(None, CFAbsoluteTimeGetCurrent(), 0.0, 0, 0, Some(fire), &mut context)
        };
        // SAFETY: the mode constant is an immutable framework global.
        run_loop.add_timer(timer.as_deref(), unsafe { kCFRunLoopDefaultMode });
        run_loop.wake_up();
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok(),
            "dropping the tracker on its observer thread hung"
        );
    }

    #[test]
    fn a_panicking_change_callback_does_not_unwind_out_of_the_observer_callback() {
        let hub = Arc::new(ChangeHub::new());
        let watched = Arc::new(Watched {
            pid: 4242,
            counter: AtomicU64::new(0),
            log: Mutex::new(Log::default()),
            hub: hub.clone(),
            registry: Arc::new(Mutex::new(Registry::new(16, 0))),
        });
        let _guard = hub.on_change(Some(4242), crate::change::ChangeMask::ALL, |_| panic!("callback panics"));
        // The observer pointer is only a directory key; a private heap address stands in for it.
        let fake = Box::new(0u64);
        let observer = NonNull::from(&*fake).cast::<AXObserver>();
        directory().lock().unwrap().insert(observer.as_ptr() as usize, Arc::downgrade(&watched));
        let element = AxElement::application(4242);
        let name = CFString::from_static_str("AXValueChanged");
        let raw = NonNull::from(element.as_cf().downcast_ref::<AXUIElement>().unwrap());
        // SAFETY: live element and string; the observer pointer is never dereferenced.
        unsafe { on_notification(observer, raw, NonNull::from(&*name), std::ptr::null_mut()) };
        directory().lock().unwrap().remove(&(observer.as_ptr() as usize));
        assert_eq!(watched.count(), 1, "the notification was logged before the callback panicked");
    }
}
