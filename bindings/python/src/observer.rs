//! `Observer`: observations with stable mark numbers across turns, rendered as deltas.

use std::sync::{Arc, Mutex};

use cu_core::Backend;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::errors::OrRaise;
use crate::gil::detach;
use crate::json::options_from;
use crate::observe::Observation;
use crate::report;

/// The observation `Computer.click_mark()` acts on, shared between a computer and the
/// observers made from it.
pub type LastObservation = Arc<Mutex<Option<Arc<cu_observe::Observation>>>>;

pub fn remember(last: &LastObservation, observation: &Observation) {
    *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(observation.obs.clone());
}

/// A stateful observer, from `Computer.observer()`. Each `observe()` is one turn: mark numbers
/// stay with their element for as long as it is on screen (retired numbers are not reused),
/// and after the first turn the text is a delta ("+ [7] button "Save"") whenever that is
/// shorter than the full observation.
///
/// Thread-safe: turns requested from several threads run one after another.
#[pyclass(frozen, module = "computer_use._native")]
pub struct Observer {
    pub inner: Arc<cu_bridge::Observer>,
    backend: Backend,
    last: LastObservation,
}

impl Observer {
    pub fn create(
        py: Python<'_>,
        backend: Backend,
        last: LastObservation,
        options: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let options = options_from(options, kwargs)?;
        let inner = detach(py, || cu_bridge::Observer::new(&options)).or_raise()?;
        Ok(Self { inner: Arc::new(inner), backend, last })
    }
}

#[pymethods]
impl Observer {
    /// Observe now and return the turn: a `Turn` dict `{"text", "tokens", "full", "turn",
    /// "marks", "delta"}` with `.observation` (the `Observation`, so `turn.observation.click(3)`
    /// works; it also becomes the one `Computer.click_mark()` uses) and `.screenshot` (when the
    /// observer's options ask for one).
    ///
    /// Keyword arguments are render options: `format` ("outline", "compact", "markdown",
    /// "json", "html"), `coords` ("none", "point", "frame"), `token_budget`, `max_elements`,
    /// `max_label`, `max_value`, `include_text`, `include_containers`, `group_headings`,
    /// `affordances`; or pass them as one dict. Missing permissions do not raise: the
    /// observation then carries less and says why in its notes.
    #[pyo3(signature = (options=None, **render))]
    fn observe<'py>(
        &self,
        py: Python<'py>,
        options: Option<&Bound<'py, PyAny>>,
        render: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let render = options_from(options, render)?;
        let (inner, backend) = (&self.inner, &self.backend);
        let turn = detach(py, || inner.observe(backend, &render)).or_raise()?;
        let summary = turn.summary();
        let observation = Observation::new(turn.observation, self.backend.clone(), turn.frame.clone());
        remember(&self.last, &observation);
        report::build(py, "Turn", &summary, turn.frame, Some(observation))
    }

    /// Forget everything: the next turn is a first turn (full text) and numbering starts over.
    /// Call it when the agent's context is cleared, since old numbers then mean nothing to it.
    fn reset(&self, py: Python<'_>) -> PyResult<()> {
        let inner = &self.inner;
        detach(py, || inner.reset())
    }

    /// Number of turns since creation or the last `reset()`.
    #[getter]
    fn turns(&self, py: Python<'_>) -> PyResult<u64> {
        let inner = &self.inner;
        detach(py, || inner.turns())
    }

    /// The latest `Observation`, or `None` before the first turn.
    #[getter]
    fn last(&self, py: Python<'_>) -> PyResult<Option<Observation>> {
        let inner = &self.inner;
        let last = detach(py, || inner.last())?;
        Ok(last.map(|obs| Observation::new(obs, self.backend.clone(), None)))
    }

    /// Change the observe options for later turns (same keys as `Computer.observer()`);
    /// numbering continues.
    #[pyo3(signature = (options=None, **changes))]
    fn set_options(
        &self,
        py: Python<'_>,
        options: Option<&Bound<'_, PyAny>>,
        changes: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        let options = options_from(options, changes)?;
        let inner = &self.inner;
        detach(py, || inner.set_options(&options)).or_raise()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!("<Observer turns={}>", self.turns(py)?))
    }
}
