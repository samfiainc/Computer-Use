//! High-level facade: one call to get a fully wired macOS computer-use backend.

pub use cu_core as core;

/// A [`cu_core::Backend`] wired to the real operating system: screen capture, synthetic input,
/// accessibility, app control and OCR. Returns [`cu_core::Error::Unsupported`] off macOS.
///
/// This signature is a stable contract that the CLI, FFI and benchmark crates build against.
pub fn system_backend() -> cu_core::Result<cu_core::Backend> {
    Err(cu_core::Error::Unsupported("system backend is not wired up yet".into()))
}
