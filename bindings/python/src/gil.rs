//! Releasing the GIL around toolkit work, and containing panics from it.
//!
//! Every call into the toolkit goes through [`detach`]: the GIL is released, and a Rust panic
//! inside the closure is caught and raised as `computer_use.errors.InternalError` (a
//! `ComputerUseError`, code `"panic"`) instead of PyO3's `PanicException`, which derives from
//! `BaseException` and so slips past `except Exception`. This relies on the crate being built
//! with `panic = "unwind"` (see `Cargo.toml`).

use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};

use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;

/// Run `f` with the GIL released. A panic in `f` becomes `InternalError`.
///
/// `f` must not touch Python objects (enforced by the `Send` bounds: `Bound` is not `Send`).
/// State `f` borrows may be left half-updated by a panic; everything shared here is either
/// immutable or behind poison-tolerant locks, so later calls keep working.
pub fn detach<T: Send>(py: Python<'_>, f: impl FnOnce() -> T + Send) -> PyResult<T> {
    py.detach(|| catch_unwind(AssertUnwindSafe(f))).map_err(|payload| internal_error(py, &*payload))
}

/// Sleep with the GIL released, in slices, checking for pending signals in between so that
/// `KeyboardInterrupt` (raised here as the returned error) cuts the sleep short.
pub fn interruptible_sleep(py: Python<'_>, duration: std::time::Duration) -> PyResult<()> {
    const SLICE: std::time::Duration = std::time::Duration::from_millis(50);
    let deadline = std::time::Instant::now() + duration;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        py.detach(|| std::thread::sleep(left.min(SLICE)));
        py.check_signals()?;
    }
}

/// The text of a panic payload (`panic!("...")` gives a `&str` or a `String`).
pub fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

/// Build `computer_use.errors.InternalError` for a caught panic.
pub fn internal_error(py: Python<'_>, payload: &(dyn Any + Send)) -> PyErr {
    let message = format!("internal error (Rust panic): {}", panic_message(payload));
    let build = || -> PyResult<PyErr> {
        let cls = py.import("computer_use.errors")?.getattr("InternalError")?;
        Ok(PyErr::from_value(cls.call1((message.as_str(),))?))
    };
    // If the Python package is missing (the extension imported on its own), still raise.
    build().unwrap_or_else(|_| PyRuntimeError::new_err(message.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_payloads_become_text() {
        let caught = catch_unwind(|| panic!("boom {}", 7)).unwrap_err();
        assert_eq!(panic_message(&*caught), "boom 7");
        let caught = catch_unwind(|| panic!("static")).unwrap_err();
        assert_eq!(panic_message(&*caught), "static");
        let caught = catch_unwind(|| std::panic::panic_any(42_u8)).unwrap_err();
        assert_eq!(panic_message(&*caught), "unknown panic payload");
    }
}
