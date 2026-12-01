//! A small, dependency-free change hub: the OS-facing side [`emit`](ChangeSource::emit)s
//! [`Change`]s; consumers (the `cu-wait` crate, frontends, tests) either block on
//! [`ChangeSource::wait`], drain [`ChangeSource::events_since`], or register a callback with
//! [`ChangeSource::subscribe`] / a channel with [`ChangeSource::channel`].
//!
//! Every event carries a monotonically increasing sequence number, so a consumer can remember
//! "the last thing I saw" as a single `u64` and never miss or double-count an event as long as
//! it keeps up with the ring buffer ([`DEFAULT_CAPACITY`] events).
//!
//! The hub also tracks *interest*: which [`ChangeMask`] categories currently have a subscriber,
//! waiter or [`InterestGuard`]. The macOS backend only does polling work (window list diffing,
//! process list diffing) for categories someone is interested in, so an idle hub costs nothing.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use cu_core::Pid;
use serde::{Deserialize, Serialize};

/// How many events the ring buffer keeps for [`ChangeSource::events_since`] / `wait`.
pub const DEFAULT_CAPACITY: usize = 1024;

/// Something that changed on the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Change {
    /// Another app became frontmost (receives key events). Reported while someone is
    /// interested in [`ChangeMask::FRONTMOST`], or always when the main run loop runs.
    FrontmostChanged { pid: Pid },
    /// A LaunchServices-registered app (regular, accessory or background-only) appeared.
    /// Reported while someone is interested in [`ChangeMask::APPS`], when the main run loop
    /// runs, or at the next app-list query otherwise.
    AppLaunched { pid: Pid },
    /// A LaunchServices-registered app exited (reported immediately, via kqueue).
    AppTerminated { pid: Pid },
    /// An app was hidden (⌘H). Reported while someone is interested in [`ChangeMask::APPS`],
    /// or always when the main run loop runs.
    AppHidden { pid: Pid },
    /// An app was unhidden (same conditions as [`Change::AppHidden`]).
    AppUnhidden { pid: Pid },
    /// The on-screen window list changed: a window appeared, disappeared, moved, resized,
    /// changed layer or transparency, or the stacking order changed. Reported (by polling the
    /// window list) while someone is interested in [`ChangeMask::WINDOWS`].
    WindowsChanged,
    /// Any BSD process appeared (not only apps). Only reported while someone is interested in
    /// [`ChangeMask::PROCESSES`].
    ProcessLaunched { pid: Pid },
    /// Any BSD process exited. Watched processes ([`crate::Apps::watch_process`]) and apps are
    /// reported immediately; others only while someone is interested in
    /// [`ChangeMask::PROCESSES`].
    ProcessExited { pid: Pid },
}

impl Change {
    /// The category this change belongs to.
    pub fn category(&self) -> ChangeMask {
        match self {
            Change::FrontmostChanged { .. } => ChangeMask::FRONTMOST,
            Change::AppLaunched { .. }
            | Change::AppTerminated { .. }
            | Change::AppHidden { .. }
            | Change::AppUnhidden { .. } => ChangeMask::APPS,
            Change::WindowsChanged => ChangeMask::WINDOWS,
            Change::ProcessLaunched { .. } | Change::ProcessExited { .. } => ChangeMask::PROCESSES,
        }
    }

    /// The process the change is about, if any.
    pub fn pid(&self) -> Option<Pid> {
        match *self {
            Change::FrontmostChanged { pid }
            | Change::AppLaunched { pid }
            | Change::AppTerminated { pid }
            | Change::AppHidden { pid }
            | Change::AppUnhidden { pid }
            | Change::ProcessLaunched { pid }
            | Change::ProcessExited { pid } => Some(pid),
            Change::WindowsChanged => None,
        }
    }
}

/// A set of [`Change`] categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChangeMask(pub u32);

impl ChangeMask {
    pub const NONE: ChangeMask = ChangeMask(0);
    /// [`Change::FrontmostChanged`].
    pub const FRONTMOST: ChangeMask = ChangeMask(1);
    /// App launched / terminated / hidden / unhidden.
    pub const APPS: ChangeMask = ChangeMask(2);
    /// [`Change::WindowsChanged`].
    pub const WINDOWS: ChangeMask = ChangeMask(4);
    /// Any-process launch / exit.
    pub const PROCESSES: ChangeMask = ChangeMask(8);
    pub const ALL: ChangeMask = ChangeMask(15);

    const BITS: [ChangeMask; 4] =
        [ChangeMask::FRONTMOST, ChangeMask::APPS, ChangeMask::WINDOWS, ChangeMask::PROCESSES];

    #[inline]
    pub const fn contains(self, other: ChangeMask) -> bool {
        self.0 & other.0 == other.0
    }

    #[inline]
    pub const fn intersects(self, other: ChangeMask) -> bool {
        self.0 & other.0 != 0
    }

    #[inline]
    pub const fn union(self, other: ChangeMask) -> ChangeMask {
        ChangeMask(self.0 | other.0)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether `change` falls in this mask.
    #[inline]
    pub fn matches(self, change: &Change) -> bool {
        self.intersects(change.category())
    }
}

impl std::ops::BitOr for ChangeMask {
    type Output = ChangeMask;
    fn bitor(self, rhs: ChangeMask) -> ChangeMask {
        self.union(rhs)
    }
}

/// One emitted change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeEvent {
    /// Strictly increasing, starting at 1. `0` means "nothing seen yet".
    pub seq: u64,
    /// When the backend observed the change.
    pub at: Instant,
    pub change: Change,
}

/// Result of [`ChangeSource::events_since`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChangeBatch {
    /// Matching events newer than the requested sequence number, oldest first.
    pub events: Vec<ChangeEvent>,
    /// True when events newer than the requested sequence number already fell out of the ring
    /// buffer: the caller missed something and should re-read state from scratch.
    pub missed: bool,
    /// The newest sequence number at the time of the call; pass it to the next call.
    pub latest: u64,
}

type Listener = Arc<dyn Fn(&ChangeEvent) + Send + Sync>;
type InterestHook = Box<dyn Fn(ChangeMask) + Send + Sync>;

struct Ring {
    seq: u64,
    events: VecDeque<ChangeEvent>,
    capacity: usize,
}

struct Inner {
    ring: Mutex<Ring>,
    cond: Condvar,
    listeners: Mutex<Vec<(u64, ChangeMask, Listener)>>,
    next_listener: AtomicU64,
    interest: [AtomicUsize; 4],
    hook: OnceLock<InterestHook>,
    hook_state: Mutex<HookState>,
    hook_idle: Condvar,
}

/// Serialises interest-hook calls (see [`ChangeSource::notify_interest`]).
#[derive(Default)]
struct HookState {
    /// The thread currently running the hook.
    running: Option<ThreadId>,
    /// Interest changed on `running` from inside the hook; run it once more afterwards.
    again: bool,
    /// The set the last completed hook call was given.
    applied: ChangeMask,
}

/// A cloneable handle to a change hub. All clones share the same events and subscribers.
#[derive(Clone)]
pub struct ChangeSource {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ChangeSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangeSource")
            .field("latest", &self.latest())
            .field("interest", &self.interest())
            .finish_non_exhaustive()
    }
}

impl Default for ChangeSource {
    fn default() -> Self {
        Self::new(DEFAULT_CAPACITY)
    }
}

impl ChangeSource {
    /// A new, empty hub keeping the last `capacity` events (at least 1).
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            inner: Arc::new(Inner {
                ring: Mutex::new(Ring { seq: 0, events: VecDeque::with_capacity(capacity), capacity }),
                cond: Condvar::new(),
                listeners: Mutex::new(Vec::new()),
                next_listener: AtomicU64::new(1),
                interest: Default::default(),
                hook: OnceLock::new(),
                hook_state: Mutex::new(HookState::default()),
                hook_idle: Condvar::new(),
            }),
        }
    }

    /// Publish a change: stamps it, stores it, wakes waiters, then runs matching callbacks on
    /// the calling thread (outside every internal lock). Returns its sequence number.
    pub fn emit(&self, change: Change) -> u64 {
        let event = {
            let mut ring = self.inner.ring.lock().unwrap_or_else(|p| p.into_inner());
            ring.seq += 1;
            let event = ChangeEvent { seq: ring.seq, at: Instant::now(), change };
            if ring.events.len() == ring.capacity {
                ring.events.pop_front();
            }
            ring.events.push_back(event);
            event
        };
        self.inner.cond.notify_all();
        let listeners: Vec<Listener> = {
            let l = self.inner.listeners.lock().unwrap_or_else(|p| p.into_inner());
            l.iter().filter(|(_, m, _)| m.matches(&change)).map(|(_, _, f)| f.clone()).collect()
        };
        for f in listeners {
            // A panicking callback must not take the emitting (backend) thread down with it.
            let _ = catch_unwind(AssertUnwindSafe(|| f(&event)));
        }
        event.seq
    }

    /// The newest sequence number (0 before the first event).
    pub fn latest(&self) -> u64 {
        self.inner.ring.lock().map(|r| r.seq).unwrap_or(0)
    }

    /// Matching events with `seq > since`, oldest first. Cheap: one lock and a scan of at most
    /// the ring buffer.
    pub fn events_since(&self, since: u64, mask: ChangeMask) -> ChangeBatch {
        let ring = self.inner.ring.lock().unwrap_or_else(|p| p.into_inner());
        let oldest = ring.events.front().map_or(ring.seq + 1, |e| e.seq);
        ChangeBatch {
            events: ring
                .events
                .iter()
                .filter(|e| e.seq > since && mask.matches(&e.change))
                .copied()
                .collect(),
            missed: since + 1 < oldest && since < ring.seq,
            latest: ring.seq,
        }
    }

    /// Block until an event with `seq > since` matching `mask` exists, or `timeout` passes.
    /// Returns the first such event. While waiting, `mask` counts as interest (so the backend
    /// polls for it). Use [`latest`](Self::latest) *before* acting to get a `since` that
    /// cannot race with the change you are about to cause.
    pub fn wait(&self, since: u64, mask: ChangeMask, timeout: Duration) -> Option<ChangeEvent> {
        self.wait_for(since, timeout, |e| mask.matches(&e.change), mask)
    }

    /// Like [`wait`](Self::wait) with an arbitrary predicate; `interest` says which categories
    /// the backend should watch meanwhile.
    pub fn wait_for(
        &self,
        since: u64,
        timeout: Duration,
        mut pred: impl FnMut(&ChangeEvent) -> bool,
        interest: ChangeMask,
    ) -> Option<ChangeEvent> {
        let _guard = self.keep_alive(interest);
        let deadline = Instant::now().checked_add(timeout);
        let mut ring = self.inner.ring.lock().unwrap_or_else(|p| p.into_inner());
        let mut scanned = since;
        loop {
            if let Some(e) = ring.events.iter().filter(|e| e.seq > scanned).find(|e| pred(e)) {
                return Some(*e);
            }
            scanned = scanned.max(ring.seq);
            let left = match deadline {
                Some(d) => d.saturating_duration_since(Instant::now()),
                None => Duration::from_secs(3600),
            };
            if left.is_zero() {
                return None;
            }
            ring = self.inner.cond.wait_timeout(ring, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// Run `f` for every future change matching `mask`, on whichever thread observed it (the
    /// backend's monitor thread or the main thread). Keep it short and non-blocking; do not
    /// call [`subscribe`](Self::subscribe) from inside it. Dropping the returned
    /// [`Subscription`] unregisters the callback.
    pub fn subscribe(
        &self,
        mask: ChangeMask,
        f: impl Fn(&ChangeEvent) + Send + Sync + 'static,
    ) -> Subscription {
        let id = self.inner.next_listener.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut l) = self.inner.listeners.lock() {
            l.push((id, mask, Arc::new(f)));
        }
        Subscription { source: self.clone(), id, _interest: self.keep_alive(mask) }
    }

    /// Deliver future matching changes into a channel. The channel is unbounded; drain it.
    pub fn channel(&self, mask: ChangeMask) -> (mpsc::Receiver<ChangeEvent>, Subscription) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let sub = self.subscribe(mask, move |e| {
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(*e);
            }
        });
        (rx, sub)
    }

    /// Declare interest in `mask` without a callback, so the backend keeps watching those
    /// categories (and keeps its caches live) until the guard is dropped.
    ///
    /// Returns once the backend's interest hook has been told about a set containing `mask`,
    /// so its baselines are taken before the caller acts (not when called from inside the hook
    /// itself, e.g. by a listener: then the hook is re-run right after the current call).
    pub fn keep_alive(&self, mask: ChangeMask) -> InterestGuard {
        let mut changed = false;
        for (i, bit) in ChangeMask::BITS.iter().enumerate() {
            if mask.contains(*bit) && self.inner.interest[i].fetch_add(1, Ordering::AcqRel) == 0 {
                changed = true;
            }
        }
        if changed {
            self.notify_interest();
        } else if !mask.is_empty() {
            self.await_applied(mask);
        }
        InterestGuard { source: self.clone(), mask }
    }

    /// Categories that currently have at least one subscriber, waiter or guard.
    pub fn interest(&self) -> ChangeMask {
        ChangeMask::BITS
            .iter()
            .enumerate()
            .filter(|(i, _)| self.inner.interest[*i].load(Ordering::Acquire) > 0)
            .fold(ChangeMask::NONE, |m, (_, b)| m | *b)
    }

    /// Install the backend's interest hook (once per hub); it runs whenever the interest set
    /// gains or loses a category. Returns `false` if a hook was already installed.
    pub fn set_interest_hook(&self, hook: impl Fn(ChangeMask) + Send + Sync + 'static) -> bool {
        let ok = self.inner.hook.set(Box::new(hook)).is_ok();
        if ok {
            self.notify_interest();
        }
        ok
    }

    fn hook_state(&self) -> std::sync::MutexGuard<'_, HookState> {
        self.inner.hook_state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Tell the hook the current interest set. Calls are serialised and each reads the counters
    /// inside the serialised section, so the last call always carries the newest set: a thread
    /// that read the counters and was then preempted can never overwrite a newer report with a
    /// stale one. Blocks while another thread runs the hook. A call made from inside the hook
    /// (same thread) does not recurse; it makes the running call go round once more.
    fn notify_interest(&self) {
        let Some(hook) = self.inner.hook.get() else { return };
        let me = std::thread::current().id();
        let mut st = self.hook_state();
        if st.running == Some(me) {
            st.again = true;
            return;
        }
        while st.running.is_some() {
            st = self.inner.hook_idle.wait(st).unwrap_or_else(|p| p.into_inner());
        }
        st.running = Some(me);
        drop(st);
        let _idle = HookRun(self);
        loop {
            let mask = self.interest();
            hook(mask);
            let mut st = self.hook_state();
            st.applied = mask;
            if !std::mem::take(&mut st.again) {
                return;
            }
        }
    }

    /// Wait until the hook has been told about a set containing `mask`. For a watcher joining a
    /// category someone else just started watching: its baseline may still be being taken.
    fn await_applied(&self, mask: ChangeMask) {
        if self.inner.hook.get().is_none() {
            return;
        }
        let me = std::thread::current().id();
        let mut st = self.hook_state();
        loop {
            match st.running {
                Some(t) if t == me => return,
                Some(_) => st = self.inner.hook_idle.wait(st).unwrap_or_else(|p| p.into_inner()),
                None if st.applied.contains(mask) => return,
                // Nobody is about to report it (e.g. the reporting call panicked): do it now.
                None => {
                    drop(st);
                    return self.notify_interest();
                }
            }
        }
    }

    fn release(&self, mask: ChangeMask) {
        let mut changed = false;
        for (i, bit) in ChangeMask::BITS.iter().enumerate() {
            if mask.contains(*bit) && self.inner.interest[i].fetch_sub(1, Ordering::AcqRel) == 1 {
                changed = true;
            }
        }
        if changed {
            self.notify_interest();
        }
    }
}

/// Marks the hook idle when a [`ChangeSource::notify_interest`] call ends, even by panic.
struct HookRun<'a>(&'a ChangeSource);

impl Drop for HookRun<'_> {
    fn drop(&mut self) {
        let mut st = self.0.hook_state();
        st.running = None;
        st.again = false;
        drop(st);
        self.0.inner.hook_idle.notify_all();
    }
}

/// Keeps a callback registered; dropping it unsubscribes.
#[must_use = "dropping a Subscription unsubscribes immediately"]
pub struct Subscription {
    source: ChangeSource,
    id: u64,
    _interest: InterestGuard,
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").field("id", &self.id).finish()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Ok(mut l) = self.source.inner.listeners.lock() {
            l.retain(|(id, _, _)| *id != self.id);
        }
    }
}

/// Keeps interest in some categories alive; see [`ChangeSource::keep_alive`].
#[must_use = "dropping an InterestGuard releases the interest immediately"]
pub struct InterestGuard {
    source: ChangeSource,
    mask: ChangeMask,
}

impl std::fmt::Debug for InterestGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterestGuard").field("mask", &self.mask).finish()
    }
}

impl Drop for InterestGuard {
    fn drop(&mut self) {
        self.source.release(self.mask);
    }
}

/// The process-wide hub the macOS backend feeds ([`crate::Apps::changes`]).
pub(crate) fn global() -> &'static ChangeSource {
    static GLOBAL: OnceLock<ChangeSource> = OnceLock::new();
    GLOBAL.get_or_init(ChangeSource::default)
}

/// Elements of `new` not in `old` and of `old` not in `new`. Both inputs must be sorted
/// ascending without duplicates; outputs are sorted. Linear time, no allocation beyond output.
pub fn diff_sorted<T: Ord + Copy>(old: &[T], new: &[T], added: &mut Vec<T>, removed: &mut Vec<T>) {
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        match old[i].cmp(&new[j]) {
            std::cmp::Ordering::Equal => {
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => {
                removed.push(old[i]);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                added.push(new[j]);
                j += 1;
            }
        }
    }
    removed.extend_from_slice(&old[i..]);
    added.extend_from_slice(&new[j..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn emits_with_increasing_sequence_and_filters_by_mask() {
        let s = ChangeSource::new(8);
        assert_eq!(s.latest(), 0);
        assert_eq!(s.emit(Change::WindowsChanged), 1);
        assert_eq!(s.emit(Change::AppLaunched { pid: 7 }), 2);
        assert_eq!(s.emit(Change::FrontmostChanged { pid: 7 }), 3);
        let b = s.events_since(0, ChangeMask::ALL);
        assert_eq!(b.events.len(), 3);
        assert!(!b.missed);
        assert_eq!(b.latest, 3);
        let apps = s.events_since(0, ChangeMask::APPS | ChangeMask::FRONTMOST);
        assert_eq!(
            apps.events.iter().map(|e| e.change).collect::<Vec<_>>(),
            vec![Change::AppLaunched { pid: 7 }, Change::FrontmostChanged { pid: 7 }]
        );
        assert!(s.events_since(3, ChangeMask::ALL).events.is_empty());
    }

    #[test]
    fn ring_overflow_reports_missed() {
        let s = ChangeSource::new(4);
        for pid in 0..10 {
            s.emit(Change::ProcessLaunched { pid });
        }
        let b = s.events_since(0, ChangeMask::ALL);
        assert!(b.missed);
        assert_eq!(b.events.len(), 4);
        assert_eq!(b.events[0].seq, 7);
        assert!(!s.events_since(6, ChangeMask::ALL).missed);
        assert!(!s.events_since(10, ChangeMask::ALL).missed);
    }

    #[test]
    fn wait_returns_existing_or_future_events_and_times_out() {
        let s = ChangeSource::new(16);
        s.emit(Change::WindowsChanged);
        let e = s.wait(0, ChangeMask::WINDOWS, Duration::ZERO).unwrap();
        assert_eq!(e.seq, 1);
        assert!(s.wait(1, ChangeMask::WINDOWS, Duration::from_millis(5)).is_none());
        let s2 = s.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            s2.emit(Change::AppLaunched { pid: 1 });
            s2.emit(Change::WindowsChanged);
        });
        let e = s.wait(1, ChangeMask::WINDOWS, Duration::from_secs(5)).unwrap();
        assert_eq!(e.change, Change::WindowsChanged);
        assert_eq!(e.seq, 3);
        t.join().unwrap();
        let hit = s.wait_for(0, Duration::ZERO, |e| e.change.pid() == Some(1), ChangeMask::APPS);
        assert_eq!(hit.unwrap().seq, 2);
    }

    #[test]
    fn subscriptions_and_channels_receive_matching_events_until_dropped() {
        let s = ChangeSource::new(16);
        let count = Arc::new(AtomicU32::new(0));
        let c = count.clone();
        let sub = s.subscribe(ChangeMask::APPS, move |_| {
            c.fetch_add(1, Ordering::Relaxed);
        });
        let (rx, chan) = s.channel(ChangeMask::WINDOWS);
        s.emit(Change::AppLaunched { pid: 3 });
        s.emit(Change::WindowsChanged);
        s.emit(Change::AppTerminated { pid: 3 });
        assert_eq!(count.load(Ordering::Relaxed), 2);
        assert_eq!(rx.try_recv().unwrap().change, Change::WindowsChanged);
        assert!(rx.try_recv().is_err());
        drop(sub);
        drop(chan);
        s.emit(Change::AppLaunched { pid: 4 });
        s.emit(Change::WindowsChanged);
        assert_eq!(count.load(Ordering::Relaxed), 2);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn panicking_listener_does_not_break_emit() {
        let s = ChangeSource::new(4);
        let _sub = s.subscribe(ChangeMask::ALL, |_| panic!("listener bug"));
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let seq = s.emit(Change::WindowsChanged);
        std::panic::set_hook(prev);
        assert_eq!(seq, 1);
    }

    #[test]
    fn interest_is_reference_counted_and_reported_to_the_hook() {
        let s = ChangeSource::new(4);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        assert!(s.set_interest_hook(move |m| seen2.lock().unwrap().push(m)));
        assert!(!s.set_interest_hook(|_| {}));
        let a = s.keep_alive(ChangeMask::WINDOWS);
        let b = s.keep_alive(ChangeMask::WINDOWS | ChangeMask::PROCESSES);
        assert_eq!(s.interest(), ChangeMask::WINDOWS | ChangeMask::PROCESSES);
        drop(a);
        assert_eq!(s.interest(), ChangeMask::WINDOWS | ChangeMask::PROCESSES);
        drop(b);
        assert_eq!(s.interest(), ChangeMask::NONE);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                ChangeMask::NONE,
                ChangeMask::WINDOWS,
                ChangeMask::WINDOWS | ChangeMask::PROCESSES,
                ChangeMask::NONE
            ]
        );
    }

    #[test]
    fn categories_and_serialization() {
        assert_eq!(Change::AppHidden { pid: 1 }.category(), ChangeMask::APPS);
        assert_eq!(Change::ProcessExited { pid: 1 }.category(), ChangeMask::PROCESSES);
        assert_eq!(Change::WindowsChanged.pid(), None);
        assert!(ChangeMask::ALL.contains(ChangeMask::PROCESSES));
        let json = serde_json::to_value(Change::FrontmostChanged { pid: 9 }).unwrap();
        assert_eq!(json, serde_json::json!({"type": "frontmost_changed", "pid": 9}));
    }

    /// A stand-in for the macOS monitor's process watching: the hook records the interest it is
    /// told about, a newly watched `PROCESSES` takes a silent baseline of a fake process table,
    /// and `poll` reports launches only while the hook's last word included `PROCESSES`.
    struct FakeMonitor {
        source: ChangeSource,
        interest: AtomicU32,
        table: Mutex<Vec<Pid>>,
        baseline: Mutex<Vec<Pid>>,
    }

    impl FakeMonitor {
        fn new(source: &ChangeSource) -> Arc<Self> {
            Arc::new(Self {
                source: source.clone(),
                interest: AtomicU32::new(0),
                table: Mutex::new(vec![1, 2, 3]),
                baseline: Mutex::new(Vec::new()),
            })
        }

        fn set_interest(&self, mask: ChangeMask) {
            let old = ChangeMask(self.interest.swap(mask.0, Ordering::AcqRel));
            if mask.contains(ChangeMask::PROCESSES) && !old.contains(ChangeMask::PROCESSES) {
                *self.baseline.lock().unwrap() = self.table.lock().unwrap().clone();
            }
        }

        fn spawn(&self, pid: Pid) {
            self.table.lock().unwrap().push(pid);
        }

        fn poll(&self) {
            let now = self.table.lock().unwrap().clone();
            let mut seen = self.baseline.lock().unwrap();
            if ChangeMask(self.interest.load(Ordering::Acquire)).contains(ChangeMask::PROCESSES) {
                for &pid in now.iter().filter(|p| !seen.contains(p)) {
                    self.source.emit(Change::ProcessLaunched { pid });
                }
            }
            *seen = now;
        }

        fn saw_launch(&self, since: u64, pid: Pid) -> bool {
            let launched = |e: &ChangeEvent| e.change == Change::ProcessLaunched { pid };
            self.source.wait_for(since, Duration::ZERO, launched, ChangeMask::NONE).is_some()
        }
    }

    /// A hook driving `fake` whose first call with a mask matching `gate` signals `entered`,
    /// then holds until `release` fires before applying the mask: a thread preempted inside
    /// the hook, or a slow baseline scan.
    fn gated_hook(
        fake: &Arc<FakeMonitor>,
        gate: fn(ChangeMask) -> bool,
    ) -> (impl Fn(ChangeMask) + Send + Sync + 'static, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let pending = Mutex::new(Some((entered_tx, release_rx)));
        let fake = fake.clone();
        let hook = move |mask: ChangeMask| {
            let held = if gate(mask) { pending.lock().unwrap().take() } else { None };
            if let Some((entered, release)) = held {
                entered.send(()).unwrap();
                let _ = release.recv_timeout(Duration::from_secs(5));
            }
            fake.set_interest(mask);
        };
        (hook, entered_rx, release_tx)
    }

    /// CI flake (`monitor_observes_a_child_process_appear_and_exit`): another test's thread
    /// installed the hook and read "no interest", then lost the CPU before reporting it. The
    /// waiter declared `PROCESSES` meanwhile, and the stale report landed last, switching
    /// process watching off: the launch was never reported.
    #[test]
    fn a_stale_interest_report_cannot_land_after_a_newer_one() {
        let s = ChangeSource::new(64);
        let fake = FakeMonitor::new(&s);
        let (hook, entered, release) = gated_hook(&fake, |m| m.is_empty());
        let installer = {
            let s = s.clone();
            std::thread::spawn(move || assert!(s.set_interest_hook(hook)))
        };
        entered.recv().unwrap(); // the installer has read `NONE` and is stuck in the hook
        let (done_tx, done_rx) = mpsc::channel();
        let waiter = {
            let s = s.clone();
            std::thread::spawn(move || {
                let guard = s.keep_alive(ChangeMask::PROCESSES);
                done_tx.send(()).unwrap();
                guard
            })
        };
        let returned_early = done_rx.recv_timeout(Duration::from_millis(200)).is_ok();
        release.send(()).unwrap();
        installer.join().unwrap();
        let _guard = waiter.join().unwrap();
        let since = s.latest();
        fake.spawn(4242);
        fake.poll();
        let told = ChangeMask(fake.interest.load(Ordering::Acquire));
        assert!(fake.saw_launch(since, 4242), "launch lost: the backend was last told {told:?}");
        assert!(!returned_early, "keep_alive returned before the backend caught up");
    }

    /// A second watcher of an already-watched category must not return while the first
    /// watcher's baseline is still being taken: whatever it does next would be absorbed into
    /// that baseline instead of being reported.
    #[test]
    fn joining_watchers_wait_for_the_baseline_in_progress() {
        let s = ChangeSource::new(64);
        let fake = FakeMonitor::new(&s);
        let (hook, entered, release) = gated_hook(&fake, |m| m.contains(ChangeMask::PROCESSES));
        assert!(s.set_interest_hook(hook));
        let first = {
            let s = s.clone();
            std::thread::spawn(move || s.keep_alive(ChangeMask::PROCESSES))
        };
        entered.recv().unwrap(); // the first watcher's baseline is under way
        let (done_tx, done_rx) = mpsc::channel();
        let second = {
            let (s, fake) = (s.clone(), fake.clone());
            std::thread::spawn(move || {
                let guard = s.keep_alive(ChangeMask::PROCESSES);
                let since = s.latest();
                fake.spawn(4243);
                done_tx.send(()).unwrap();
                (guard, since)
            })
        };
        let returned_early = done_rx.recv_timeout(Duration::from_millis(200)).is_ok();
        release.send(()).unwrap();
        let _first = first.join().unwrap();
        let (_second, since) = second.join().unwrap();
        fake.poll();
        assert!(fake.saw_launch(since, 4243), "launch absorbed into another watcher's baseline");
        assert!(!returned_early, "keep_alive returned before the baseline was taken");
    }

    /// A hook (or a listener running inside one) that changes interest itself must neither
    /// deadlock nor leave the backend with an outdated set.
    #[test]
    fn interest_changed_from_inside_the_hook_is_applied_afterwards() {
        let s = ChangeSource::new(4);
        let last = Arc::new(Mutex::new(ChangeMask::NONE));
        let inner: Arc<Mutex<Option<InterestGuard>>> = Arc::default();
        {
            let (s2, last, inner) = (s.clone(), last.clone(), inner.clone());
            assert!(s.set_interest_hook(move |mask| {
                if mask.contains(ChangeMask::WINDOWS) && !mask.contains(ChangeMask::PROCESSES) {
                    let g = s2.keep_alive(ChangeMask::PROCESSES);
                    *inner.lock().unwrap_or_else(|p| p.into_inner()) = Some(g);
                }
                *last.lock().unwrap_or_else(|p| p.into_inner()) = mask;
            }));
        }
        let told = || *last.lock().unwrap_or_else(|p| p.into_inner());
        let outer = s.keep_alive(ChangeMask::WINDOWS);
        assert_eq!(s.interest(), ChangeMask::WINDOWS | ChangeMask::PROCESSES);
        assert_eq!(told(), s.interest());
        drop(outer);
        let nested = inner.lock().unwrap().take();
        drop(nested);
        assert_eq!(told(), ChangeMask::NONE);
    }

    #[test]
    fn diffs_sorted_lists() {
        let (mut added, mut removed) = (Vec::new(), Vec::new());
        diff_sorted(&[1, 3, 5, 7], &[1, 2, 5, 8, 9], &mut added, &mut removed);
        assert_eq!(added, vec![2, 8, 9]);
        assert_eq!(removed, vec![3, 7]);
        added.clear();
        removed.clear();
        diff_sorted::<i32>(&[], &[4], &mut added, &mut removed);
        assert_eq!((added.as_slice(), removed.as_slice()), (&[4][..], &[][..]));
    }
}
