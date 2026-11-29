//! `CancelToken`, and running a blocking toolkit call so that a token or Ctrl-C can stop it.
//!
//! Every blocking wait (`settle`, `act_and_settle`, `wait_for`, `step`, `Subscription.next`)
//! goes through [`run_cancellable`]:
//!
//! * The call gets its own [`cu_bridge::Cancel`]. A `CancelToken` passed by the caller is
//!   *linked* to it for the duration of the call, so firing the token (from any thread) ends
//!   the call with `CancelledError`, while an interrupt never marks the caller's token.
//! * Off the main thread the call runs inline with the GIL released.
//! * On the main thread — the only one Python delivers signals to — the call runs on a scoped
//!   worker thread while the main thread waits for it with the GIL released, waking every
//!   [`SIGNAL_POLL`] to run pending signal handlers. When one raises (`KeyboardInterrupt` for
//!   Ctrl-C), the call's `Cancel` is fired, the worker unwinds, and the exception is re-raised.
//!
//! Locks: a token's state is guarded by a plain mutex held only for a few instructions, never
//! while calling into Python, releasing the GIL, or running toolkit code.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use cu_bridge::Cancel;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;

use crate::errors::OrRaise;
use crate::gil::{detach, internal_error};

/// How often the main thread wakes to deliver signals while a cancellable call runs. Bounds
/// the latency of Ctrl-C; a call that finishes sooner returns at once.
const SIGNAL_POLL: Duration = Duration::from_millis(20);

#[derive(Default)]
struct State {
    /// `Some` once cancelled; the first reason wins.
    reason: Option<String>,
    next_id: u64,
    /// The calls currently running under this token.
    calls: Vec<(u64, Cancel)>,
    /// Tokens made with `child()`, cancelled along with this one.
    children: Vec<Weak<Shared>>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Cancel `root` and every token derived from it. Iterative: a long chain of children must not
/// overflow the stack.
fn fire(root: Arc<Shared>, reason: &str) {
    let mut pending = vec![root];
    while let Some(shared) = pending.pop() {
        let (calls, children) = {
            let mut state = shared.lock();
            if state.reason.is_some() {
                continue;
            }
            state.reason = Some(reason.to_owned());
            (std::mem::take(&mut state.calls), std::mem::take(&mut state.children))
        };
        for (_, call) in &calls {
            call.cancel(reason);
        }
        pending.extend(children.iter().filter_map(Weak::upgrade));
    }
}

/// A cancellation token for the blocking calls: `settle`, `act_and_settle`, `wait_for` (and
/// its helpers), `step` and `Subscription.next` accept one as `cancel=`.
///
/// `cancel()` may be called from any thread (or a signal handler, or an asyncio callback); a
/// call blocked under the token then raises `CancelledError` within milliseconds, and so does
/// every later call given the same token: cancellation is sticky. One token can serve any
/// number of calls, concurrently too.
#[pyclass(frozen, module = "computer_use._native")]
#[derive(Default)]
pub struct CancelToken {
    shared: Arc<Shared>,
}

/// Links one call's `Cancel` to a token for as long as it lives.
pub struct Link<'a> {
    token: &'a CancelToken,
    id: u64,
}

impl Drop for Link<'_> {
    fn drop(&mut self) {
        self.token.shared.lock().calls.retain(|(id, _)| *id != self.id);
    }
}

impl CancelToken {
    /// Have `call` fire when this token does (at once, if it already has).
    fn link(&self, call: &Cancel) -> Link<'_> {
        let mut state = self.shared.lock();
        let id = state.next_id;
        state.next_id += 1;
        match &state.reason {
            Some(reason) => call.cancel(reason),
            None => state.calls.push((id, call.clone())),
        }
        Link { token: self, id }
    }
}

const DEFAULT_REASON: &str = "cancelled";

#[pymethods]
impl CancelToken {
    #[new]
    fn new() -> Self {
        Self::default()
    }

    /// Cancel every call running under this token, and every later one. `reason` ends up in
    /// the `CancelledError` message; the first call's reason wins. Idempotent, thread-safe.
    #[pyo3(signature = (reason=""))]
    fn cancel(&self, reason: &str) {
        fire(self.shared.clone(), if reason.is_empty() { DEFAULT_REASON } else { reason });
    }

    /// Whether `cancel()` has been called (on this token or one it was derived from).
    #[getter]
    fn cancelled(&self) -> bool {
        self.shared.lock().reason.is_some()
    }

    /// The reason given to the first `cancel()`, or `None` while not cancelled.
    #[getter]
    fn reason(&self) -> Option<String> {
        self.shared.lock().reason.clone()
    }

    /// A new token that is cancelled when this one is (but not the other way round): give a
    /// child to one call to be able to stop just that call.
    fn child(&self) -> CancelToken {
        let child = CancelToken::default();
        let mut state = self.shared.lock();
        match &state.reason {
            Some(reason) => child.shared.lock().reason = Some(reason.clone()),
            None => {
                state.children.retain(|c| c.strong_count() > 0);
                state.children.push(Arc::downgrade(&child.shared));
            }
        }
        child
    }

    fn __repr__(&self) -> String {
        match self.reason() {
            Some(reason) => format!("<CancelToken cancelled reason={reason:?}>"),
            None => "<CancelToken>".to_owned(),
        }
    }
}

/// Whether the calling thread is the interpreter's main thread, the one signal handlers (and so
/// `KeyboardInterrupt`) run on.
fn on_main_thread(py: Python<'_>) -> bool {
    static MAIN_THREAD: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    static GET_IDENT: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let check = || -> PyResult<bool> {
        let main = MAIN_THREAD.import(py, "threading", "main_thread")?.call0()?.getattr("ident")?;
        let here = GET_IDENT.import(py, "threading", "get_ident")?.call0()?;
        main.eq(here)
    };
    // If `threading` is unusable (interpreter shutting down), take the path that still
    // delivers signals.
    check().unwrap_or(true)
}

/// Run a blocking toolkit call with the GIL released, cancellable by `token` and, on the main
/// thread, by Ctrl-C (see the module docs). `f` receives the call's own `Cancel`. A panic in
/// `f` is raised as `InternalError`.
pub fn run_cancellable<T: Send>(
    py: Python<'_>,
    token: Option<&CancelToken>,
    f: impl FnOnce(&Cancel) -> cu_core::Result<T> + Send,
) -> PyResult<T> {
    let cancel = Cancel::new();
    let _link = token.map(|t| t.link(&cancel));
    // Deliver anything already pending before starting (also what makes a Ctrl-C between two
    // calls of a loop land promptly).
    py.check_signals()?;
    if !on_main_thread(py) {
        return detach(py, || f(&cancel)).or_raise();
    }

    // The closure sits in a slot so that it can still be run inline if no thread can be spawned.
    let slot = Mutex::new(Some(f));
    let take = || slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    // Where the worker leaves its result; the condition variable wakes the waiting main thread.
    let done = (Mutex::new(None), Condvar::new());
    let finish = |outcome| {
        *done.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        done.1.notify_all();
    };
    let mut interrupt: Option<PyErr> = None;
    let outcome = std::thread::scope(|scope| {
        let worker = std::thread::Builder::new().name("computer-use-call".into()).spawn_scoped(scope, || {
            let outcome = match take() {
                Some(f) => catch_unwind(AssertUnwindSafe(|| f(&cancel))),
                None => Ok(Err(cu_core::Error::other("the call was already taken"))),
            };
            finish(outcome);
        });
        if worker.is_err() {
            return match take() {
                Some(f) => py.detach(|| catch_unwind(AssertUnwindSafe(|| f(&cancel)))),
                None => Ok(Err(cu_core::Error::other("could not start the call"))),
            };
        }
        loop {
            let finished = py.detach(|| {
                let slot = done.0.lock().unwrap_or_else(PoisonError::into_inner);
                let (mut slot, _) = done
                    .1
                    .wait_timeout_while(slot, SIGNAL_POLL, |outcome| outcome.is_none())
                    .unwrap_or_else(PoisonError::into_inner);
                slot.take()
            });
            if let Some(outcome) = finished {
                return outcome;
            }
            if interrupt.is_none() {
                if let Err(raised) = py.check_signals() {
                    // Stop the call, then keep waiting: it unwinds within milliseconds, and
                    // its borrows end before we return.
                    cancel.cancel("interrupted");
                    interrupt = Some(raised);
                }
            }
        }
    });
    if let Some(raised) = interrupt {
        return Err(raised);
    }
    outcome.map_err(|payload| internal_error(py, &*payload)).or_raise()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_fire_linked_calls_and_children() {
        let token = CancelToken::new();
        let child = token.child();
        let grandchild = child.child();
        let (a, b) = (Cancel::new(), Cancel::new());
        let link_a = token.link(&a);
        let _link_b = grandchild.link(&b);
        assert!(!token.cancelled() && !a.is_cancelled());

        // A finished call is unlinked and no longer touched.
        drop(link_a);
        token.cancel("stop");
        token.cancel("later");
        assert!(!a.is_cancelled());
        assert!(b.is_cancelled());
        assert_eq!(grandchild.reason().as_deref(), Some("stop"));
        assert!(b.check().unwrap_err().to_string().contains("stop"));

        // Sticky: calls and children created afterwards start cancelled.
        let late = Cancel::new();
        let _link = token.link(&late);
        assert!(late.is_cancelled());
        assert!(token.child().cancelled());
        assert_eq!(token.__repr__(), "<CancelToken cancelled reason=\"stop\">");
    }

    #[test]
    fn a_child_does_not_cancel_its_parent_and_dead_children_are_pruned() {
        let token = CancelToken::new();
        let child = token.child();
        child.cancel("");
        assert_eq!(child.reason().as_deref(), Some("cancelled"));
        assert!(!token.cancelled());
        for _ in 0..1000 {
            token.child();
        }
        assert!(token.shared.lock().children.len() <= 2);
        // A very long chain is cancelled without recursion.
        let mut chain = vec![CancelToken::new()];
        for _ in 0..200_000 {
            let next = chain.last().unwrap().child();
            chain.push(next);
        }
        chain[0].cancel("deep");
        assert!(chain.last().unwrap().cancelled());
    }
}
