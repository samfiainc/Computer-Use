//! High-level facade: one call to get a fully wired macOS computer-use backend.

use std::sync::Arc;

pub use cu_core as core;

/// A [`cu_core::Backend`] wired to the real operating system: screen capture, synthetic input,
/// accessibility, app control and OCR. Returns [`cu_core::Error::Unsupported`] off macOS.
///
/// Construction is cheap: no capture stream is started, nothing is read from other
/// applications and no permission dialog is ever shown. Missing permissions surface later as
/// [`cu_core::Error::PermissionDenied`] from the individual calls that need them.
///
/// This signature is a stable contract that the CLI, FFI and benchmark crates build against.
pub fn system_backend() -> cu_core::Result<cu_core::Backend> {
    if !cfg!(target_os = "macos") {
        return Err(cu_core::Error::Unsupported("the system backend is only available on macOS".into()));
    }
    Ok(cu_core::Backend {
        screen: Arc::new(cu_capture::ScreenCapturer::new()),
        input: Arc::new(cu_input::SystemInput::new()?),
        accessibility: Arc::new(cu_ax::AxBackend::new()),
        apps: Arc::new(cu_apps::Apps::new()),
        #[cfg(feature = "ocr")]
        ocr: Some(Arc::new(cu_ocr::VisionOcr::new())),
        #[cfg(not(feature = "ocr"))]
        ocr: None,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn system_backend_constructs_without_touching_the_machine() {
        match super::system_backend() {
            Ok(backend) => assert_eq!(backend.ocr.is_some(), cfg!(feature = "ocr")),
            Err(e) => assert!(matches!(e, cu_core::Error::Unsupported(_)), "{e}"),
        }
    }
}
