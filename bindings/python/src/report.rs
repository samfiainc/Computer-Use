//! Results of the bridge calls as Python objects: `computer_use._results` dict subclasses
//! carrying the bridge's JSON report, plus the captured frame and observation as attributes.

use cu_core::Frame;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyType;
use serde_json::Value;

use crate::convert::to_py;
use crate::errors::OrRaise;
use crate::observe::Observation;
use crate::screenshot::Screenshot;

const MODULE: &str = "computer_use._results";

fn class<'py>(py: Python<'py>, name: &'static str) -> PyResult<Bound<'py, PyType>> {
    macro_rules! cached {
        ($($n:literal),*) => {
            match name {
                $($n => {
                    static CELL: PyOnceLock<Py<PyType>> = PyOnceLock::new();
                    return CELL.import(py, MODULE, $n).map(|t| t.clone());
                })*
                _ => {}
            }
        };
    }
    cached!("SettleReport", "WaitReport", "StepResult", "Turn", "Event");
    Ok(py.import(MODULE)?.getattr(name)?.cast_into()?)
}

/// Build `computer_use._results.<class_name>(report)` and attach the frame (as a `Screenshot`)
/// and the observation, when there are any.
pub fn build<'py>(
    py: Python<'py>,
    class_name: &'static str,
    report: &Value,
    frame: Option<Frame>,
    observation: Option<Observation>,
) -> PyResult<Bound<'py, PyAny>> {
    let result = class(py, class_name)?.call1((to_py(py, report)?,))?;
    if let Some(frame) = frame {
        result.setattr("screenshot", Screenshot::new(frame).or_raise()?)?;
    }
    if let Some(observation) = observation {
        result.setattr("observation", observation)?;
    }
    Ok(result)
}
