//! The kill switch: a shared flag that makes every guarded action fail fast.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Hook = Box<dyn Fn(&str) + Send + Sync>;

struct Inner {
    aborted: AtomicBool,
    reason: Mutex<Option<String>>,
    hooks: Mutex<Vec<Hook>>,
    epoch: Instant,
    /// Nanoseconds after `epoch` of the most recent synthetic input, plus one (0 = never).
    last_synthetic: AtomicU64,
    /// Same, for the most recent synthetic Escape key event.
    last_synthetic_escape: AtomicU64,
    watched: AtomicBool,
}

/// A cloneable kill switch. Give one clone to whatever should be able to stop the agent (a
/// hotkey watcher, a UI button, a signal handler) and build the
/// [`GuardedBackend`](crate::GuardedBackend) with another: once [`abort`](Self::abort) is
/// called, every later action through that guard returns `Error::Cancelled` without touching the
/// backend, and any mouse buttons or keys the guard is holding down are released.
///
/// Checking the flag is a single atomic load.
#[derive(Clone)]
pub struct AbortHandle {
    inner: Arc<Inner>,
}

impl Default for AbortHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AbortHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbortHandle")
            .field("aborted", &self.is_aborted())
            .field("reason", &self.reason())
            .finish()
    }
}

impl AbortHandle {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                aborted: AtomicBool::new(false),
                reason: Mutex::new(None),
                hooks: Mutex::new(Vec::new()),
                epoch: Instant::now(),
                last_synthetic: AtomicU64::new(0),
                last_synthetic_escape: AtomicU64::new(0),
                watched: AtomicBool::new(false),
            }),
        }
    }

    /// Trip the switch. Returns `true` if this call tripped it, `false` if it already was (the
    /// first reason is kept). Hooks run on the calling thread before this returns.
    pub fn abort(&self, reason: impl Into<String>) -> bool {
        // Take the reason lock first so a concurrent reader never sees "aborted" without one.
        let mut slot = self.inner.reason.lock().unwrap_or_else(|e| e.into_inner());
        if self.inner.aborted.swap(true, Ordering::SeqCst) {
            return false;
        }
        let reason = reason.into();
        *slot = Some(reason.clone());
        drop(slot);
        let hooks = self.inner.hooks.lock().unwrap_or_else(|e| e.into_inner());
        for hook in hooks.iter() {
            hook(&reason);
        }
        true
    }

    #[inline]
    pub fn is_aborted(&self) -> bool {
        self.inner.aborted.load(Ordering::SeqCst)
    }

    /// Why the switch was tripped, if it has been.
    pub fn reason(&self) -> Option<String> {
        self.inner.reason.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Re-arm after an abort. This is for the human side of the loop only; never expose it to
    /// the model being supervised.
    pub fn reset(&self) {
        let mut slot = self.inner.reason.lock().unwrap_or_else(|e| e.into_inner());
        *slot = None;
        self.inner.aborted.store(false, Ordering::SeqCst);
    }

    /// Run `hook` (with the abort reason) every time the switch is tripped. Hooks must not call
    /// [`on_abort`](Self::on_abort) themselves.
    pub fn on_abort(&self, hook: impl Fn(&str) + Send + Sync + 'static) {
        self.inner.hooks.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(hook));
    }

    /// Tell the handle that a watcher wants synthetic-input timestamps. Until this is called,
    /// [`mark_synthetic_input`](Self::mark_synthetic_input) is a no-op costing one atomic load.
    pub fn set_watched(&self, watched: bool) {
        self.inner.watched.store(watched, Ordering::Relaxed);
    }

    /// Whether a watcher asked for synthetic-input timestamps (see
    /// [`set_watched`](Self::set_watched)). The guard then also refuses ways of hiding the
    /// user's stop key: holding Escape down, or sending it more than about once a second.
    pub fn is_watched(&self) -> bool {
        self.inner.watched.load(Ordering::Relaxed)
    }

    /// Record that the agent itself is injecting input right now, so a watcher can tell the
    /// agent's own mouse movement from the user's. Called by the guard around every action.
    #[inline]
    pub fn mark_synthetic_input(&self) {
        if self.inner.watched.load(Ordering::Relaxed) {
            let nanos = self.inner.epoch.elapsed().as_nanos() as u64;
            self.inner.last_synthetic.store(nanos + 1, Ordering::Relaxed);
        }
    }

    /// Record that the agent itself is sending an Escape key event right now, so a watcher
    /// using Escape as the stop key does not mistake it for the user's.
    #[inline]
    pub fn mark_synthetic_escape(&self) {
        if self.inner.watched.load(Ordering::Relaxed) {
            let nanos = self.inner.epoch.elapsed().as_nanos() as u64;
            self.inner.last_synthetic_escape.store(nanos + 1, Ordering::Relaxed);
        }
    }

    fn since(&self, stamp: &AtomicU64) -> Option<Duration> {
        match stamp.load(Ordering::Relaxed) {
            0 => None,
            stamp => Some(self.inner.epoch.elapsed().saturating_sub(Duration::from_nanos(stamp - 1))),
        }
    }

    /// Time since the agent last injected input, or `None` if it never has (or nothing called
    /// [`set_watched`](Self::set_watched)).
    pub fn since_synthetic_input(&self) -> Option<Duration> {
        self.since(&self.inner.last_synthetic)
    }

    /// Time since the agent last sent an Escape key event itself, if it ever has while watched.
    pub fn since_synthetic_escape(&self) -> Option<Duration> {
        self.since(&self.inner.last_synthetic_escape)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn abort_is_sticky_and_runs_hooks_once() {
        let handle = AbortHandle::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(String::new()));
        {
            let (calls, seen) = (calls.clone(), seen.clone());
            handle.on_abort(move |reason| {
                calls.fetch_add(1, Ordering::SeqCst);
                *seen.lock().unwrap() = reason.to_string();
            });
        }
        assert!(!handle.is_aborted());
        assert_eq!(handle.reason(), None);
        let other = handle.clone();
        assert!(other.abort("user pressed escape"));
        assert!(!handle.abort("second"));
        assert!(handle.is_aborted());
        assert_eq!(handle.reason().as_deref(), Some("user pressed escape"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(*seen.lock().unwrap(), "user pressed escape");

        handle.reset();
        assert!(!other.is_aborted());
        assert_eq!(other.reason(), None);
        assert!(handle.abort("again"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn synthetic_input_stamps_only_when_watched() {
        let handle = AbortHandle::new();
        handle.mark_synthetic_input();
        assert_eq!(handle.since_synthetic_input(), None);
        handle.set_watched(true);
        handle.mark_synthetic_input();
        let since = handle.since_synthetic_input().unwrap();
        assert!(since < Duration::from_secs(5), "{since:?}");
        assert_eq!(handle.since_synthetic_escape(), None);
        handle.mark_synthetic_escape();
        assert!(handle.since_synthetic_escape().unwrap() < Duration::from_secs(5));
    }

    #[test]
    fn abort_from_many_threads_trips_once() {
        let handle = AbortHandle::new();
        let wins = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for i in 0..8 {
                let (handle, wins) = (handle.clone(), wins.clone());
                scope.spawn(move || {
                    if handle.abort(format!("thread {i}")) {
                        wins.fetch_add(1, Ordering::SeqCst);
                    }
                });
            }
        });
        assert_eq!(wins.load(Ordering::SeqCst), 1);
        assert!(handle.reason().unwrap().starts_with("thread "));
    }
}
