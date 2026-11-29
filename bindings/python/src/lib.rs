//! Python bindings for the computer-use toolkit, built with PyO3 and imported as
//! `computer_use._native` (the `computer_use` package re-exports everything).
//!
//! Every class is `frozen` (immutable from Python, no borrow tracking) and every call into the
//! toolkit releases the GIL, so Python threads can drive several computers or keep working
//! while a capture or encode runs.

mod cancel;
mod computer;
mod convert;
mod element;
mod errors;
mod flow;
mod gil;
mod json;
mod mock;
mod observe;
mod observer;
mod report;
mod screenshot;
mod subscription;
mod tools;

use pyo3::prelude::*;

pub use cancel::CancelToken;
pub use computer::Computer;
pub use element::{Element, Tree};
pub use mock::{Mock, MockDaemon};
pub use observe::Observation;
pub use observer::Observer;
pub use screenshot::Screenshot;
pub use subscription::Subscription;
pub use tools::ToolExecutor;

/// The largest size within the limits that keeps a `width` x `height` image's aspect ratio
/// (never enlarges). Mirrors `Screenshot.fit`.
#[pyfunction]
#[pyo3(signature = (width, height, *, max_dimension=None, max_pixels=None))]
fn fit_size(width: u32, height: u32, max_dimension: Option<u32>, max_pixels: Option<u64>) -> (u32, u32) {
    cu_image::Fit { max_long_edge: max_dimension, max_pixels, ..cu_image::Fit::NONE }.size(width, height, 1.0)
}

/// TEST ONLY: panic on purpose, with the GIL held (`release_gil=False`) or inside a
/// GIL-released section (`release_gil=True`), optionally while holding `computer`'s internal
/// lock (`poison=computer`). Exists so the test suite can prove that a Rust panic in a release
/// wheel surfaces as a Python exception instead of killing the interpreter. Not public API.
#[pyfunction]
#[pyo3(signature = (release_gil, *, poison=None))]
fn _panic_for_tests(py: Python<'_>, release_gil: bool, poison: Option<&Bound<'_, Computer>>) -> PyResult<()> {
    let computer = poison.map(|c| c.get());
    let boom = move || -> () {
        let _held = computer.map(|c| c.lock_for_tests());
        panic!("deliberate panic for tests (release_gil={release_gil})")
    };
    if release_gil {
        gil::detach(py, boom)
    } else {
        boom();
        Ok(())
    }
}

/// TEST ONLY: raise the exception a toolkit error of the given kind maps to (`"timeout"`,
/// `"platform"`, `"io"`, ...), so the suite can check every mapping, including the ones the
/// mock backend never produces. Not public API.
#[pyfunction]
fn _raise_for_tests(py: Python<'_>, kind: &str) -> PyResult<()> {
    match errors::sample(kind) {
        Some(e) => Err(errors::to_py_err(py, e)),
        None => Err(errors::invalid(format!("unknown error kind {kind:?}"))),
    }
}

/// PyO3's exception for a panic that reached the binding layer itself (a `BaseException`).
fn py_panic_exception(py: Python<'_>) -> Bound<'_, pyo3::types::PyType> {
    py.get_type::<pyo3::panic::PanicException>()
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Computer>()?;
    m.add_class::<Screenshot>()?;
    m.add_class::<Tree>()?;
    m.add_class::<Element>()?;
    m.add_class::<Observation>()?;
    m.add_class::<ToolExecutor>()?;
    m.add_class::<Mock>()?;
    m.add_class::<MockDaemon>()?;
    m.add_class::<CancelToken>()?;
    m.add_class::<Observer>()?;
    m.add_class::<Subscription>()?;
    m.add_function(wrap_pyfunction!(fit_size, m)?)?;
    m.add_function(wrap_pyfunction!(_panic_for_tests, m)?)?;
    m.add_function(wrap_pyfunction!(_raise_for_tests, m)?)?;
    m.add("PanicException", py_panic_exception(m.py()))?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    // Version of the JSON vocabulary shared with the C and Node bindings (settle / wait /
    // step options and reports), and of the conformance vectors that pin it.
    m.add("BRIDGE_VERSION", cu_bridge::BRIDGE_VERSION)?;
    Ok(())
}
