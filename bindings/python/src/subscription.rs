//! `Subscription`: daemon events as a sync iterator and an async iterator.

use std::sync::Arc;

use cu_bridge::EventStream;
use pyo3::exceptions::PyStopIteration;
use pyo3::prelude::*;
use serde_json::Value;

use crate::cancel::{run_cancellable, CancelToken};
use crate::convert::duration_from;
use crate::errors::OrRaise;
use crate::gil::detach;
use crate::report;

/// A stream of daemon events, from `Computer.subscribe()`.
///
/// ```python
/// with computer.subscribe(["focus", "apps"]) as events:
///     for event in events:                  # blocks; Ctrl-C interrupts
///         print(event["event"], event["data"])
///
/// async for event in computer.subscribe(["frames"], interval=0.1):
///     ...
/// ```
///
/// Events are `Event` dicts `{"seq", "event", "data"}`; frame events whose transport delivers
/// pixels also carry `.screenshot`. Iteration ends when the stream is closed. One reader at a
/// time: concurrent readers take turns. `close()` may be called from any thread.
#[pyclass(frozen, module = "computer_use._native")]
pub struct Subscription {
    stream: Arc<EventStream>,
}

impl Subscription {
    pub fn open(py: Python<'_>, client: &cu_daemon::Client, request: &Value) -> PyResult<Self> {
        let stream = detach(py, || EventStream::open(client, request)).or_raise()?;
        Ok(Self { stream: Arc::new(stream) })
    }

    fn read<'py>(
        &self,
        py: Python<'py>,
        timeout: Option<f64>,
        cancel: Option<&CancelToken>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        let timeout = timeout.map(|t| duration_from(t, "timeout")).transpose()?;
        let stream = &self.stream;
        match run_cancellable(py, cancel, |cancel| stream.next(timeout, Some(cancel)))? {
            Some((event, frame)) => report::build(py, "Event", &event, frame, None).map(Some),
            None => Ok(None),
        }
    }
}

#[pymethods]
impl Subscription {
    /// Wait up to `timeout` seconds (`None`: until an event arrives) for the next event.
    /// Returns `None` when the timeout passes or the stream is closed (see `closed`). Raises
    /// `CancelledError` when `cancel` fires, `KeyboardInterrupt` on Ctrl-C, and
    /// `ComputerUseIOError` once if the connection to the daemon is lost.
    #[pyo3(signature = (timeout=None, *, cancel=None))]
    fn next<'py>(
        &self,
        py: Python<'py>,
        timeout: Option<f64>,
        cancel: Option<PyRef<'py, CancelToken>>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        self.read(py, timeout, cancel.as_deref())
    }

    /// Stop the stream: a blocked `next()` returns `None` within about 50 ms and iteration
    /// ends. Idempotent; callable from any thread.
    fn close(&self) {
        self.stream.close();
    }

    /// Whether the stream was closed (by `close()` or because the connection was lost).
    #[getter]
    fn closed(&self) -> bool {
        self.stream.is_closed()
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.read(py, None, None)?.ok_or_else(|| PyStopIteration::new_err(()))
    }

    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    /// The next event without blocking the event loop (the read runs in a thread; cancelling
    /// the awaiting task stops it).
    fn __anext__<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        slf.py().import("computer_use.aio")?.getattr("_next_event")?.call1((slf,))
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, _args: &Bound<'_, pyo3::types::PyTuple>) -> bool {
        self.close();
        false
    }

    fn __repr__(&self) -> String {
        format!("<Subscription {}>", if self.closed() { "closed" } else { "open" })
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.stream.close();
    }
}
