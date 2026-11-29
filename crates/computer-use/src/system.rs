//! The in-process macOS backends, with their concrete types kept reachable.

use std::sync::Arc;

use cu_core::{Backend, Error, Result};

/// Configuration for the in-process backends. Every field defaults to its crate's defaults.
#[derive(Debug, Clone, Default)]
pub struct SystemConfig {
    /// Screen capture: streaming, frame rate, pixel format, timeouts.
    pub capture: cu_capture::CaptureConfig,
    /// Synthetic input: timing between events, pointer motion, text chunking.
    pub input: cu_input::InputConfig,
    /// Where and how synthetic events are posted.
    pub post: cu_input::PostOptions,
    /// Accessibility walks: threads, messaging timeout, snapshot cache.
    pub ax: cu_ax::AxConfig,
    /// Text recognition. `None` leaves [`Backend::ocr`] empty.
    #[cfg(feature = "ocr")]
    pub ocr: Option<cu_ocr::OcrOptions>,
}

impl SystemConfig {
    /// The defaults, with text recognition on when the `ocr` feature is.
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "ocr")]
            ocr: Some(cu_ocr::OcrOptions::default()),
            ..Self::default()
        }
    }
}

/// The real operating-system backends behind their concrete types.
///
/// [`backend`](Self::backend) bundles them as the trait objects every frontend speaks; the
/// fields give access to what the traits do not cover (window moving and resizing on
/// [`cu_apps::Apps`], word boxes on [`cu_ocr::VisionOcr`], capture statistics, ...).
///
/// Calls made through these fields go straight to the OS: they bypass any safety policy or
/// recording that a [`Computer`](crate::Computer) wraps around its [`Backend`].
#[derive(Clone)]
pub struct System {
    /// Screen capture (ScreenCaptureKit). No stream runs until the first capture.
    pub capture: Arc<cu_capture::ScreenCapturer>,
    /// Synthetic mouse and keyboard input (CGEvent).
    pub input: Arc<cu_input::SystemInput>,
    /// Accessibility tree snapshots and element actions (AXUIElement).
    pub ax: Arc<cu_ax::AxBackend>,
    /// Apps, windows and displays.
    pub apps: Arc<cu_apps::Apps>,
    /// Text recognition (Vision), unless switched off.
    #[cfg(feature = "ocr")]
    pub ocr: Option<Arc<cu_ocr::VisionOcr>>,
}

impl System {
    /// Construct every backend with default configuration. See [`with_config`](Self::with_config).
    pub fn new() -> Result<Self> {
        Self::with_config(SystemConfig::new())
    }

    /// Construct every backend. Cheap, and free of side effects: no capture stream is started,
    /// no other application is contacted and no permission dialog is shown. Returns
    /// [`Error::Unsupported`] off macOS.
    pub fn with_config(config: SystemConfig) -> Result<Self> {
        if !cfg!(target_os = "macos") {
            return Err(Error::Unsupported("the system backend is only available on macOS".into()));
        }
        Ok(Self {
            capture: Arc::new(cu_capture::ScreenCapturer::with_config(config.capture)),
            input: Arc::new(cu_input::SystemInput::with_options(config.post, config.input)?),
            ax: Arc::new(cu_ax::AxBackend::with_config(config.ax)),
            apps: Arc::new(cu_apps::Apps::new()),
            #[cfg(feature = "ocr")]
            ocr: config.ocr.map(|options| Arc::new(cu_ocr::VisionOcr::with_options(options))),
        })
    }

    /// The backends as a [`Backend`]. Clones share the same underlying objects.
    pub fn backend(&self) -> Backend {
        Backend {
            screen: self.capture.clone(),
            input: self.input.clone(),
            accessibility: self.ax.clone(),
            apps: self.apps.clone(),
            #[cfg(feature = "ocr")]
            ocr: self.ocr.clone().map(|ocr| ocr as Arc<dyn cu_core::TextRecognizer>),
            #[cfg(not(feature = "ocr"))]
            ocr: None,
        }
    }
}

impl std::fmt::Debug for System {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("System").finish_non_exhaustive()
    }
}

/// A [`Backend`] wired to the real operating system: screen capture, synthetic input,
/// accessibility, app control and OCR. Returns [`Error::Unsupported`] off macOS.
///
/// Construction is cheap: no capture stream is started, nothing is read from other
/// applications and no permission dialog is ever shown. Missing permissions surface later as
/// [`Error::PermissionDenied`] from the individual calls that need them;
/// [`permissions`](crate::permissions()) reports them up front.
///
/// This signature is a stable contract that the CLI, FFI and benchmark crates build against.
pub fn system_backend() -> Result<Backend> {
    Ok(System::new()?.backend())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_backend_constructs_without_touching_the_machine() {
        match system_backend() {
            Ok(backend) => assert_eq!(backend.ocr.is_some(), cfg!(feature = "ocr")),
            Err(e) => assert!(matches!(e, Error::Unsupported(_)), "{e}"),
        }
    }

    #[test]
    #[cfg(all(target_os = "macos", feature = "ocr"))]
    fn ocr_can_be_switched_off() {
        let system = System::with_config(SystemConfig { ocr: None, ..SystemConfig::new() }).unwrap();
        assert!(system.backend().ocr.is_none());
    }
}
