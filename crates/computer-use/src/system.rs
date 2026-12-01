//! The in-process operating-system backends. macOS and Windows expose concrete crate types;
//! Linux exposes its local X11 backend through [`System::backend`].

#[cfg(not(target_os = "linux"))]
use std::sync::Arc;

use cu_core::{Backend, Error, Result};

/// Whether this build has a local system backend.
pub(crate) const SUPPORTED: bool = cfg!(any(target_os = "macos", windows, target_os = "linux"));

pub(crate) const UNSUPPORTED_OS: &str = "the system backend is only available on macOS, Windows, and Linux";

/// Configuration for the in-process backends. Every field defaults to its crate's defaults.
/// Linux uses the local helper's defaults for capture, input timing, and accessibility options;
/// nondefault event-posting options are rejected because the helper cannot honor them.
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
    /// The defaults, with text recognition on when the `ocr` feature is. Linux currently has
    /// no OCR backend, regardless of this setting.
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "ocr")]
            ocr: Some(cu_ocr::OcrOptions::default()),
            ..Self::default()
        }
    }
}

/// The real operating-system backend bundle.
///
/// [`backend`](Self::backend) bundles the capabilities as the trait objects every frontend
/// speaks. macOS and Windows also expose concrete fields for platform-specific operations.
///
/// Calls made through these fields go straight to the OS: they bypass any safety policy or
/// recording that a [`Computer`](crate::Computer) wraps around its [`Backend`].
#[derive(Clone)]
pub struct System {
    #[cfg(not(target_os = "linux"))]
    /// Screen capture (ScreenCaptureKit on macOS, DXGI Desktop Duplication on Windows). No
    /// stream runs until the first capture.
    pub capture: Arc<cu_capture::ScreenCapturer>,
    #[cfg(not(target_os = "linux"))]
    /// Synthetic mouse and keyboard input (CGEvent on macOS, SendInput on Windows).
    pub input: Arc<cu_input::SystemInput>,
    #[cfg(not(target_os = "linux"))]
    /// Accessibility tree snapshots and element actions (AXUIElement on macOS, UI Automation
    /// on Windows).
    pub ax: Arc<cu_ax::AxBackend>,
    #[cfg(not(target_os = "linux"))]
    /// Apps, windows and displays.
    pub apps: Arc<cu_apps::Apps>,
    #[cfg(not(target_os = "linux"))]
    /// Text recognition (Vision on macOS, Windows.Media.Ocr on Windows), unless switched off.
    #[cfg(feature = "ocr")]
    pub ocr: Option<Arc<cu_ocr::VisionOcr>>,
    #[cfg(target_os = "linux")]
    backend: Backend,
}

impl System {
    /// Construct every backend with default configuration. See [`with_config`](Self::with_config).
    pub fn new() -> Result<Self> {
        Self::with_config(SystemConfig::new())
    }

    /// Construct every backend. On macOS and Windows this is cheap and side-effect free. On
    /// Linux it connects to the current X11 session through the local helper; Wayland is not
    /// supported. No permission dialog is shown.
    pub fn with_config(config: SystemConfig) -> Result<Self> {
        if !SUPPORTED {
            return Err(Error::Unsupported(UNSUPPORTED_OS.into()));
        }
        #[cfg(target_os = "linux")]
        {
            if config.post != cu_input::PostOptions::default() {
                return Err(Error::Unsupported(
                    "Linux local input does not support custom event-posting targets or source states".into(),
                ));
            }
            let _ = config;
            Ok(Self { backend: cu_linux::system_backend()? })
        }
        #[cfg(not(target_os = "linux"))]
        {
            Ok(Self {
                capture: Arc::new(cu_capture::ScreenCapturer::with_config(config.capture)),
                input: Arc::new(cu_input::SystemInput::with_options(config.post, config.input)?),
                ax: Arc::new(cu_ax::AxBackend::with_config(config.ax)),
                apps: Arc::new(cu_apps::Apps::new()),
                #[cfg(feature = "ocr")]
                ocr: config.ocr.map(|options| Arc::new(cu_ocr::VisionOcr::with_options(options))),
            })
        }
    }

    /// The backends as a [`Backend`]. Clones share the same underlying objects.
    pub fn backend(&self) -> Backend {
        #[cfg(target_os = "linux")]
        {
            self.backend.clone()
        }
        #[cfg(not(target_os = "linux"))]
        {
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
}

impl std::fmt::Debug for System {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("System").finish_non_exhaustive()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::*;

    #[test]
    fn rejects_custom_event_targets_without_needing_a_display() {
        let config = SystemConfig {
            post: cu_input::PostOptions {
                target: cu_input::PostTarget::Pid(42),
                ..cu_input::PostOptions::default()
            },
            ..SystemConfig::default()
        };
        let error = System::with_config(config).unwrap_err();
        assert!(matches!(error, Error::Unsupported(message) if message.contains("event-posting")));
    }
}

/// A [`Backend`] wired to the real operating system: screen capture, synthetic input,
/// accessibility, app control and OCR. On Linux this connects to the local X11 desktop via
/// `cu-linux`; Wayland is currently unsupported. Returns [`Error::Unsupported`] when the
/// platform or desktop session is unsupported.
///
/// Construction is cheap on macOS and Windows. Linux connects to its X11 helper immediately;
/// no permission dialog is shown. Missing permissions surface later as [`Error::PermissionDenied`]
/// from the individual calls that need them; [`permissions`](crate::permissions()) reports them.
///
/// This signature is a stable contract that the CLI, FFI and benchmark crates build against.
pub fn system_backend() -> Result<Backend> {
    #[cfg(target_os = "linux")]
    return cu_linux::system_backend();
    #[cfg(not(target_os = "linux"))]
    Ok(System::new()?.backend())
}

#[cfg(all(test, not(target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    #[cfg(not(target_os = "linux"))]
    fn system_backend_accepts_supported_sessions_or_reports_unsupported() {
        match system_backend() {
            Ok(backend) => assert_eq!(backend.ocr.is_some(), cfg!(feature = "ocr")),
            Err(e) => assert!(matches!(e, Error::Unsupported(_)), "{e}"),
        }
    }

    #[test]
    #[cfg(all(any(target_os = "macos", windows), feature = "ocr"))]
    fn ocr_can_be_switched_off() {
        match System::with_config(SystemConfig { ocr: None, ..SystemConfig::new() }) {
            Ok(system) => assert!(system.backend().ocr.is_none()),
            // A platform crate without its backend in this build.
            Err(e) => assert!(matches!(e, Error::Unsupported(_)), "{e}"),
        }
    }
}
