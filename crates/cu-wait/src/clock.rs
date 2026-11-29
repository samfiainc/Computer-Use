//! Time and cancellation, both injectable.
//!
//! Every wait in this crate reads time from a [`Clock`] and blocks through [`Clock::wait`], so
//! tests can swap in [`ManualClock`] and run whole wait scenarios in zero wall time, with a
//! scripted world that changes at exact virtual instants.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use cu_core::{Error, Result};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A wake-up primitive: a generation counter that blocked waiters watch.
///
/// A waiter reads [`generation`](Notify::generation), checks its condition, then blocks with
/// [`Clock::wait`] passing the generation it saw; any [`notify`](Notify::notify) after that
/// read ends the wait, so wake-ups are never lost.
#[derive(Debug, Default)]
pub struct Notify {
    generation: Mutex<u64>,
    cv: Condvar,
}

impl Notify {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wake every waiter.
    pub fn notify(&self) {
        *lock(&self.generation) += 1;
        self.cv.notify_all();
    }

    /// The number of notifications so far.
    pub fn generation(&self) -> u64 {
        *lock(&self.generation)
    }

    /// Block the calling thread (in real time) until the generation differs from `seen` or
    /// `timeout` elapses. Clock implementations build on this.
    pub fn wait_timeout(&self, seen: u64, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut generation = lock(&self.generation);
        while *generation == seen {
            let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                break;
            };
            generation = self.cv.wait_timeout(generation, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// A monotonic time source that can also block.
pub trait Clock: Send + Sync {
    /// Monotonic time since an arbitrary origin fixed for the life of the clock.
    fn now(&self) -> Duration;

    /// Block until `notify`'s generation differs from `seen` or `timeout` has passed on this
    /// clock, whichever is first.
    fn wait(&self, notify: &Notify, seen: u64, timeout: Duration);

    /// Block for `duration` on this clock.
    fn sleep(&self, duration: Duration) {
        let never = Notify::new();
        self.wait(&never, 0, duration);
    }
}

/// The real clock: `Instant` time and condition-variable waits.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        ORIGIN.get_or_init(Instant::now).elapsed()
    }

    fn wait(&self, notify: &Notify, seen: u64, timeout: Duration) {
        notify.wait_timeout(seen, timeout);
    }
}

type Callback = Box<dyn FnOnce() + Send>;

struct Timer {
    at: Duration,
    seq: u64,
    run: Callback,
}

#[derive(Default)]
struct ManualState {
    now: Duration,
    seq: u64,
    timers: Vec<Timer>,
}

/// A virtual clock for deterministic tests. Time only moves when something waits on the clock
/// or calls [`advance`](ManualClock::advance); waiting never blocks the thread.
///
/// Callbacks scheduled with [`at`](ManualClock::at) run on the thread that moves time past
/// them, in time order, with [`now`](Clock::now) equal to their scheduled instant. A callback
/// that notifies the [`Notify`] being waited on (for example by sending a
/// [`ChangeEvent`](crate::ChangeEvent)) ends that wait at exactly that instant.
#[derive(Clone, Default)]
pub struct ManualClock {
    state: Arc<Mutex<ManualState>>,
}

impl std::fmt::Debug for ManualClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = lock(&self.state);
        f.debug_struct("ManualClock").field("now", &s.now).field("timers", &s.timers.len()).finish()
    }
}

impl ManualClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// Run `callback` when the clock reaches `at` (immediately on the next time movement if
    /// `at` is already past).
    pub fn at(&self, at: Duration, callback: impl FnOnce() + Send + 'static) {
        let mut s = lock(&self.state);
        s.seq += 1;
        let seq = s.seq;
        s.timers.push(Timer { at, seq, run: Box::new(callback) });
    }

    /// Run `callback` once `delay` has passed from now.
    pub fn after(&self, delay: Duration, callback: impl FnOnce() + Send + 'static) {
        let at = self.now() + delay;
        self.at(at, callback);
    }

    /// Move time forward by `by`, running every callback that falls due.
    pub fn advance(&self, by: Duration) {
        let deadline = self.now() + by;
        self.run_until(deadline, || false);
    }

    fn run_until(&self, deadline: Duration, stop: impl Fn() -> bool) {
        loop {
            if stop() {
                return;
            }
            let due = {
                let mut s = lock(&self.state);
                let next = (0..s.timers.len())
                    .filter(|&i| s.timers[i].at <= deadline)
                    .min_by_key(|&i| (s.timers[i].at, s.timers[i].seq));
                match next {
                    Some(i) => {
                        let timer = s.timers.swap_remove(i);
                        s.now = s.now.max(timer.at);
                        timer.run
                    }
                    None => {
                        s.now = s.now.max(deadline);
                        return;
                    }
                }
            };
            due();
        }
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        lock(&self.state).now
    }

    fn wait(&self, notify: &Notify, seen: u64, timeout: Duration) {
        let deadline = self.now() + timeout;
        self.run_until(deadline, || notify.generation() != seen);
    }
}

#[derive(Default)]
struct AbortInner {
    aborted: AtomicBool,
    reason: Mutex<Option<String>>,
    listeners: Mutex<Vec<Weak<Notify>>>,
    /// A flag owned by someone else that also means "abort" when set.
    external: Option<Arc<AtomicBool>>,
}

/// A cancellation flag shared between whoever wants to stop a wait and the wait itself.
///
/// Cloning yields another handle to the same flag. Aborting is sticky and wakes every wait
/// that is blocked under this signal, so waits return [`Error::Cancelled`] promptly rather
/// than at their next poll.
#[derive(Clone, Default)]
pub struct AbortSignal {
    inner: Arc<AbortInner>,
}

impl std::fmt::Debug for AbortSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbortSignal").field("aborted", &self.is_aborted()).finish()
    }
}

impl AbortSignal {
    pub fn new() -> Self {
        Self::default()
    }

    /// A signal that also counts as aborted whenever `flag` is true — a bridge from kill
    /// switches and cancel tokens that are plain atomic flags. Nothing wakes a sleeping wait
    /// when such a flag is set, so waits under this signal re-check it at least every
    /// [`FLAG_POLL`](AbortSignal::FLAG_POLL) instead; [`abort`](AbortSignal::abort) on the
    /// signal itself still wakes them at once.
    pub fn from_flag(flag: Arc<AtomicBool>) -> Self {
        Self { inner: Arc::new(AbortInner { external: Some(flag), ..AbortInner::default() }) }
    }

    /// How often a wait re-checks a flag given to [`from_flag`](AbortSignal::from_flag).
    pub const FLAG_POLL: Duration = Duration::from_millis(10);

    /// The longest a wait under this signal may sleep without re-checking it, if bounded.
    pub fn poll_interval(&self) -> Option<Duration> {
        self.inner.external.as_ref().map(|_| Self::FLAG_POLL)
    }

    /// Cancel every wait observing this signal.
    pub fn abort(&self) {
        self.abort_with("aborted");
    }

    /// Cancel with a reason that ends up in the [`Error::Cancelled`] message. The first reason
    /// given wins.
    pub fn abort_with(&self, reason: impl Into<String>) {
        lock(&self.inner.reason).get_or_insert_with(|| reason.into());
        self.inner.aborted.store(true, Ordering::SeqCst);
        for listener in lock(&self.inner.listeners).iter().filter_map(Weak::upgrade) {
            listener.notify();
        }
    }

    #[inline]
    pub fn is_aborted(&self) -> bool {
        self.inner.aborted.load(Ordering::SeqCst)
            || self.inner.external.as_ref().is_some_and(|flag| flag.load(Ordering::SeqCst))
    }

    /// `Err(Error::Cancelled)` once aborted.
    pub fn check(&self) -> Result<()> {
        if self.is_aborted() {
            Err(self.error())
        } else {
            Ok(())
        }
    }

    /// The error a cancelled wait returns.
    pub fn error(&self) -> Error {
        Error::Cancelled(lock(&self.inner.reason).clone().unwrap_or_else(|| "aborted".into()))
    }

    /// Re-arm the signal after an abort, so later waits under it run again. Waits that already
    /// returned `Cancelled` stay cancelled; a signal made [`from_flag`](AbortSignal::from_flag)
    /// still counts as aborted while that flag is set. Like the kill switch's own reset, this
    /// belongs to the human side of the loop.
    pub fn reset(&self) {
        let mut reason = lock(&self.inner.reason);
        *reason = None;
        self.inner.aborted.store(false, Ordering::SeqCst);
    }

    /// A signal that aborts when cu-safety's kill switch `handle` trips (immediately, if it
    /// already has), with the switch's reason, waking blocked waits at once. Feature `safety`.
    ///
    /// Each call registers a hook on `handle` that lives as long as the handle, so convert once
    /// and reuse the signal rather than converting per wait. Resetting the handle does not
    /// reset the signal; call [`reset`](AbortSignal::reset) on it too.
    #[cfg(feature = "safety")]
    pub fn from_abort_handle(handle: &cu_safety::AbortHandle) -> Self {
        let signal = AbortSignal::new();
        let weak = Arc::downgrade(&signal.inner);
        handle.on_abort(move |reason| {
            if let Some(inner) = weak.upgrade() {
                AbortSignal { inner }.abort_with(reason);
            }
        });
        // After registering, so a trip in between is seen one way or the other.
        if handle.is_aborted() {
            signal.abort_with(handle.reason().unwrap_or_else(|| "aborted".into()));
        }
        signal
    }

    /// Have [`abort`](AbortSignal::abort) wake waiters blocked on `notify`. Registering the
    /// same `Notify` again is a no-op; dropped ones are pruned.
    pub fn listen(&self, notify: &Arc<Notify>) {
        let mut listeners = lock(&self.inner.listeners);
        listeners.retain(|w| w.strong_count() > 0);
        let target = Arc::downgrade(notify);
        if !listeners.iter().any(|w| w.ptr_eq(&target)) {
            listeners.push(target);
        }
    }
}

#[cfg(feature = "safety")]
impl From<&cu_safety::AbortHandle> for AbortSignal {
    /// See [`AbortSignal::from_abort_handle`].
    fn from(handle: &cu_safety::AbortHandle) -> Self {
        AbortSignal::from_abort_handle(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn manual_clock_runs_timers_in_order_at_their_instants() {
        let clock = ManualClock::new();
        let log = Arc::new(Mutex::new(Vec::new()));
        for (t, name) in [(30, "c"), (10, "a"), (10, "b"), (99, "late")] {
            let (log, c) = (log.clone(), clock.clone());
            clock.at(t * MS, move || log.lock().unwrap().push((name, c.now())));
        }
        clock.advance(50 * MS);
        assert_eq!(clock.now(), 50 * MS);
        assert_eq!(*log.lock().unwrap(), [("a", 10 * MS), ("b", 10 * MS), ("c", 30 * MS)]);
        clock.sleep(48 * MS);
        assert_eq!(log.lock().unwrap().len(), 3);
        clock.sleep(MS);
        assert_eq!(log.lock().unwrap().len(), 4);
    }

    #[test]
    fn manual_wait_ends_at_the_notifying_timer() {
        let clock = ManualClock::new();
        let notify = Arc::new(Notify::new());
        let n = notify.clone();
        clock.at(20 * MS, move || n.notify());
        let fired = Arc::new(AtomicU32::new(0));
        let f = fired.clone();
        clock.at(40 * MS, move || {
            f.fetch_add(1, Ordering::SeqCst);
        });
        clock.wait(&notify, notify.generation(), 100 * MS);
        assert_eq!(clock.now(), 20 * MS);
        assert_eq!(fired.load(Ordering::SeqCst), 0);
        // Already-notified generation returns without moving time.
        clock.wait(&notify, 0, 100 * MS);
        assert_eq!(clock.now(), 20 * MS);
    }

    #[test]
    fn system_clock_wait_wakes_on_notify_and_abort() {
        let notify = Arc::new(Notify::new());
        let abort = AbortSignal::new();
        abort.listen(&notify);
        abort.listen(&notify);
        assert_eq!(abort.inner.listeners.lock().unwrap().len(), 1);
        assert!(abort.check().is_ok());
        let a = abort.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            a.abort_with("kill switch");
        });
        let started = Instant::now();
        SystemClock.wait(&notify, notify.generation(), Duration::from_secs(30));
        assert!(started.elapsed() < Duration::from_secs(10));
        t.join().unwrap();
        assert!(matches!(abort.check(), Err(Error::Cancelled(r)) if r == "kill switch"));
        abort.abort_with("second");
        assert!(abort.error().to_string().contains("kill switch"));
    }

    #[test]
    fn an_external_flag_aborts_too() {
        let flag = Arc::new(AtomicBool::new(false));
        let abort = AbortSignal::from_flag(flag.clone());
        assert!(!abort.is_aborted() && abort.poll_interval() == Some(AbortSignal::FLAG_POLL));
        assert!(AbortSignal::new().poll_interval().is_none());
        flag.store(true, Ordering::SeqCst);
        assert!(matches!(abort.clone().check(), Err(Error::Cancelled(_))));
    }

    #[test]
    fn reset_re_arms_with_a_fresh_reason() {
        let abort = AbortSignal::new();
        abort.abort_with("first");
        abort.reset();
        assert!(abort.check().is_ok());
        abort.abort_with("second");
        assert!(matches!(abort.check(), Err(Error::Cancelled(m)) if m == "second"));
        // A set external flag still wins over a reset.
        let flag = Arc::new(AtomicBool::new(true));
        let flagged = AbortSignal::from_flag(flag);
        flagged.reset();
        assert!(flagged.is_aborted());
    }

    #[cfg(feature = "safety")]
    #[test]
    fn the_kill_switch_cancels_and_wakes_waits() {
        let handle = cu_safety::AbortHandle::new();
        let signal = AbortSignal::from(&handle);
        let notify = Arc::new(Notify::new());
        signal.listen(&notify);
        let seen = notify.generation();
        assert!(signal.check().is_ok());
        handle.abort("operator pressed stop");
        assert!(notify.generation() > seen, "a blocked wait is woken, not left to its next poll");
        assert!(matches!(signal.check(), Err(Error::Cancelled(m)) if m == "operator pressed stop"));
        // Already tripped: the signal starts aborted.
        let late = AbortSignal::from_abort_handle(&handle);
        assert!(late.is_aborted());
        // Dropping the signal leaves a harmless hook behind.
        drop((signal, late));
        handle.reset();
        handle.abort("again");
    }

    #[test]
    fn system_clock_times_out() {
        let notify = Notify::new();
        let before = SystemClock.now();
        SystemClock.wait(&notify, 0, Duration::from_millis(5));
        assert!(SystemClock.now() - before >= Duration::from_millis(5));
    }
}
