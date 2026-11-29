//! Change tracking with `AXObserver`: one background run loop, one observer per watched
//! application, and a counter per application that moves whenever it posts a notification.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use cu_core::Pid;
use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{
    kCFRunLoopDefaultMode, CFAbsoluteTimeGetCurrent, CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopTimer,
    CFString,
};

use super::sys::{self, AxElement};

/// Notifications that mean "a snapshot of this application may now be different".
const NOTIFICATIONS: &[&str] = &[
    "AXUIElementDestroyed",
    "AXCreated",
    "AXValueChanged",
    "AXTitleChanged",
    "AXFocusedUIElementChanged",
    "AXFocusedWindowChanged",
    "AXMainWindowChanged",
    "AXWindowCreated",
    "AXWindowMoved",
    "AXWindowResized",
    "AXWindowMiniaturized",
    "AXWindowDeminiaturized",
    "AXApplicationActivated",
    "AXApplicationDeactivated",
    "AXApplicationHidden",
    "AXApplicationShown",
    "AXSelectedChildrenChanged",
    "AXSelectedRowsChanged",
    "AXSelectedColumnsChanged",
    "AXSelectedCellsChanged",
    "AXSelectedTextChanged",
    "AXRowCountChanged",
    "AXRowExpanded",
    "AXRowCollapsed",
    "AXLayoutChanged",
    "AXResized",
    "AXMoved",
    "AXMenuOpened",
    "AXMenuClosed",
    "AXMenuItemSelected",
    "AXSheetCreated",
    "AXDrawerCreated",
    "AXElementBusyChanged",
    "AXLoadComplete",
    "AXLiveRegionChanged",
    "AXLiveRegionCreated",
    "AXExpandedChanged",
    "AXEnabledChanged",
];

struct SendPtr<T>(T);
// SAFETY: used only for CFRunLoop / CFRunLoopSource / AXObserver references, which CoreFoundation
// documents as safe to retain, release and (for run loops) operate on from other threads.
unsafe impl<T> Send for SendPtr<T> {}

struct Watch {
    /// `None` when no notification could be registered: the application cannot be tracked.
    counter: Option<Arc<AtomicU64>>,
    _observer: Option<SendPtr<CFRetained<AXObserver>>>,
    source: Option<SendPtr<CFRetained<CFRunLoopSource>>>,
}

struct State {
    run_loop: Option<SendPtr<CFRetained<CFRunLoop>>>,
    thread: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    watches: HashMap<Pid, Watch>,
    /// Counters stay allocated until the run-loop thread has stopped, because a callback that
    /// is already executing may still write to one after its watch was removed.
    retired: Vec<Arc<AtomicU64>>,
}

/// Tracks, per application, how many accessibility notifications it has posted.
pub struct ChangeTracker {
    state: Mutex<State>,
}

unsafe extern "C-unwind" fn on_notification(
    _observer: NonNull<AXObserver>,
    _element: NonNull<AXUIElement>,
    _notification: NonNull<CFString>,
    refcon: *mut c_void,
) {
    // SAFETY: `refcon` is the address of an `AtomicU64` kept alive (see `State::retired`) until
    // the run loop delivering this callback has been stopped and joined.
    if let Some(counter) = unsafe { refcon.cast::<AtomicU64>().as_ref() } {
        counter.fetch_add(1, Ordering::Relaxed);
    }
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
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                run_loop: None,
                thread: None,
                stop: Arc::new(AtomicBool::new(false)),
                watches: HashMap::new(),
                retired: Vec::new(),
            }),
        }
    }

    /// The change counter for an application, registering an observer on first use.
    ///
    /// `None` means the application cannot be observed (no notification could be registered),
    /// so nothing about it may be cached.
    pub fn counter(&self, pid: Pid, app: &AxElement) -> Option<Arc<AtomicU64>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(watch) = state.watches.get(&pid) {
            return watch.counter.clone();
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
        let watch = state.watch(pid, app);
        let counter = watch.counter.clone();
        state.watches.insert(pid, watch);
        counter
    }
}

impl State {
    fn watch(&mut self, pid: Pid, app: &AxElement) -> Watch {
        let untracked = Watch { counter: None, _observer: None, source: None };
        let Some(run_loop) = &self.run_loop else { return untracked };
        let mut raw: *mut AXObserver = std::ptr::null_mut();
        // SAFETY: valid callback and out pointer; on success `raw` holds a +1 observer.
        let error = unsafe { AXObserver::create(pid, Some(on_notification), NonNull::from(&mut raw)) };
        let Some(raw) = NonNull::new(raw).filter(|_| error == AXError::Success) else { return untracked };
        // SAFETY: AXObserverCreate returned a +1 reference that we now own.
        let observer = unsafe { CFRetained::from_raw(raw) };

        let counter = Arc::new(AtomicU64::new(0));
        let refcon = Arc::as_ptr(&counter).cast_mut().cast::<c_void>();
        let Some(element) = app.as_cf().downcast_ref::<AXUIElement>() else { return untracked };
        let mut registered = 0;
        for name in NOTIFICATIONS {
            let name = CFString::from_static_str(name);
            // SAFETY: `refcon` points at the counter, which outlives the observer's run loop.
            if unsafe { observer.add_notification(element, &name, refcon) } == AXError::Success {
                registered += 1;
            }
        }
        // The counter may already be referenced by the application's registration; never free
        // it before the run loop is gone.
        self.retired.push(counter.clone());
        if registered == 0 {
            return untracked;
        }
        // SAFETY: valid observer; the source is retained by the returned wrapper.
        let source = unsafe { observer.run_loop_source() };
        // SAFETY: the mode constant is an immutable framework global.
        run_loop.0.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
        run_loop.0.wake_up();
        Watch { counter: Some(counter), _observer: Some(SendPtr(observer)), source: Some(SendPtr(source)) }
    }

    fn unwatch(&mut self, pid: Pid) {
        if let Some(watch) = self.watches.remove(&pid) {
            if let (Some(run_loop), Some(source)) = (&self.run_loop, &watch.source) {
                // SAFETY: the mode constant is an immutable framework global.
                run_loop.0.remove_source(Some(&source.0), unsafe { kCFRunLoopDefaultMode });
            }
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
            // A stop issued before the thread entered its run loop is lost, so repeat it.
            while !thread.is_finished() {
                run_loop.0.stop();
                run_loop.0.wake_up();
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
            let _ = thread.join();
        }
        // Only now is it certain no callback can touch a counter.
        state.retired.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_loop_thread_starts_and_stops_cleanly() {
        for _ in 0..20 {
            let tracker = ChangeTracker::new();
            let pid = std::process::id() as Pid;
            // This process has no accessibility server (and possibly no permission), so no
            // notification can be registered: it must report "cannot be tracked", and say so
            // again from its memo, without hanging on drop.
            let first = tracker.counter(pid, &AxElement::application(pid));
            let second = tracker.counter(pid, &AxElement::application(pid));
            assert_eq!(first.is_some(), second.is_some());
            if !sys::is_trusted() {
                assert!(first.is_none());
            }
        }
        // Dropping a tracker that never started a thread is a no-op.
        drop(ChangeTracker::new());
    }
}
