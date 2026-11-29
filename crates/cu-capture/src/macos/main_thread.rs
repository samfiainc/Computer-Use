//! Getting along with the main thread: running AppKit reads there when something is servicing
//! it, and waiting for completion handlers without assuming which queue they arrive on.

use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use cu_core::{Error, Result};
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFRunLoop};

/// How long a wait on the main thread blocks before it starts servicing the main run loop.
/// ScreenCaptureKit's handlers normally arrive on private queues well within this.
const PUMP_AFTER: Duration = Duration::from_millis(250);

/// Whether the main thread is currently inside its run loop (an app or `CFRunLoopRun` is
/// servicing it), as opposed to being parked in ordinary code.
pub(crate) fn main_loop_running() -> bool {
    CFRunLoop::main().is_some_and(|main| main.current_mode().is_some())
}

/// Run `work`, which touches main-thread-only AppKit state, as safely as the process allows:
///
/// * on the main thread: directly;
/// * elsewhere, while the main run loop is being serviced: on the main queue, waiting up to
///   `patience` (`None` if it did not run in time — it still runs later, so `work` should store
///   its result somewhere useful);
/// * elsewhere, with nobody servicing the main thread: directly, since no AppKit event loop
///   exists that could be mutating that state concurrently.
pub(crate) fn run<T: Send + 'static>(
    patience: Duration,
    work: impl FnOnce(MainThreadMarker) -> T + Send + 'static,
) -> Option<T> {
    if let Some(mtm) = MainThreadMarker::new() {
        return Some(work(mtm));
    }
    if !main_loop_running() {
        // SAFETY: the marker only asserts that main-thread-only state is not being used
        // concurrently. The main thread is not running a run loop, so no AppKit event handling
        // is in progress; callers restrict `work` to reading immutable snapshots.
        return Some(work(unsafe { MainThreadMarker::new_unchecked() }));
    }
    let (tx, rx) = sync_channel(1);
    DispatchQueue::main().exec_async(move || {
        // SAFETY: blocks on the main queue run on the main thread.
        let _ = tx.try_send(work(unsafe { MainThreadMarker::new_unchecked() }));
    });
    rx.recv_timeout(patience).ok()
}

/// Wait for a completion handler to deliver through `rx`.
///
/// Off the main thread this simply blocks. On the main thread it blocks briefly and then
/// services the main run loop in short slices while waiting, so a handler that the system
/// chooses to deliver on the main queue still arrives instead of deadlocking against us.
pub(crate) fn wait<T>(rx: &Receiver<T>, timeout: Duration, what: &str) -> Result<T> {
    let dropped = || Error::other(format!("{what}: completion handler was dropped"));
    let timed_out = || Error::Timeout(timeout, what.to_owned());
    if MainThreadMarker::new().is_none() {
        return rx.recv_timeout(timeout).map_err(|e| match e {
            RecvTimeoutError::Timeout => timed_out(),
            RecvTimeoutError::Disconnected => dropped(),
        });
    }
    // `None`: so far off it cannot be represented, i.e. wait without a deadline.
    let deadline = Instant::now().checked_add(timeout);
    match rx.recv_timeout(timeout.min(PUMP_AFTER)) {
        Ok(value) => return Ok(value),
        Err(RecvTimeoutError::Disconnected) => return Err(dropped()),
        Err(RecvTimeoutError::Timeout) => {}
    }
    loop {
        match rx.try_recv() {
            Ok(value) => return Ok(value),
            Err(TryRecvError::Disconnected) => return Err(dropped()),
            Err(TryRecvError::Empty) => {}
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(timed_out());
        }
        // SAFETY: reading an immutable extern constant; running the current thread's run loop
        // in the default mode for a bounded slice is always allowed.
        let mode = unsafe { kCFRunLoopDefaultMode };
        CFRunLoop::run_in_mode(mode, 0.005, true);
        // With no sources attached the run loop returns at once; do not spin.
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_executes_work_when_no_main_loop_is_running() {
        // The test harness parks the main thread in ordinary code, so the work runs inline.
        if main_loop_running() {
            eprintln!("skipped: a main run loop is active in this test process");
            return;
        }
        assert_eq!(run(Duration::from_millis(10), |_| 41 + 1), Some(42));
    }

    #[test]
    fn wait_returns_values_timeouts_and_disconnects() {
        let (tx, rx) = sync_channel(1);
        tx.send(7).unwrap();
        assert_eq!(wait(&rx, Duration::from_secs(1), "x").unwrap(), 7);
        let started = Instant::now();
        assert!(matches!(wait(&rx, Duration::from_millis(20), "x"), Err(Error::Timeout(..))));
        assert!(started.elapsed() >= Duration::from_millis(20));
        drop(tx);
        assert!(matches!(wait(&rx, Duration::from_secs(1), "x"), Err(Error::Other(_))));
    }
}
