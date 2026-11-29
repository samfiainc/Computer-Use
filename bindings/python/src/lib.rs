//! Python bindings for the computer-use toolkit, built with PyO3 and imported as
//! `computer_use._native` (the `computer_use` package re-exports everything).
//!
//! Every class is `frozen` (immutable from Python, no borrow tracking) and every call into the
//! toolkit releases the GIL, so Python threads can drive several computers or keep working
//! while a capture or encode runs.

mod computer;
mod convert;
mod element;
mod errors;
mod mock;
mod observe;
mod screenshot;
mod tools;

use pyo3::prelude::*;

pub use computer::Computer;
pub use element::{Element, Tree};
pub use mock::{Mock, MockDaemon};
pub use observe::Observation;
pub use screenshot::Screenshot;
pub use tools::ToolExecutor;

/// The largest size within the limits that keeps a `width` x `height` image's aspect ratio
/// (never enlarges). Mirrors `Screenshot.fit`.
#[pyfunction]
#[pyo3(signature = (width, height, *, max_dimension=None, max_pixels=None))]
fn fit_size(width: u32, height: u32, max_dimension: Option<u32>, max_pixels: Option<u64>) -> (u32, u32) {
    cu_image::Fit { max_long_edge: max_dimension, max_pixels, ..cu_image::Fit::NONE }.size(width, height, 1.0)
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
    m.add_function(wrap_pyfunction!(fit_size, m)?)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
