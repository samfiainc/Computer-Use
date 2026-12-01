//! Local Linux desktop support through X11 and the shared OSWorld guest helper.
//!
//! Requires an X11 session, Python 3 and the helper's Python dependencies (`python-xlib`,
//! Pillow, `pyautogui`, `pyatspi`, and `lxml`). Wayland sessions are explicitly unsupported.
//! There is no OCR backend. Text input uses no per-character pacing by default.
//!
//! ```no_run
//! let backend = cu_linux::connect()?;
//! let frame = backend.screenshot()?;
//! # Ok::<(), cu_core::Error>(())
//! ```

use std::env;
use std::sync::Arc;
use std::time::Duration;

use cu_core::{Backend, Error, Result};
use cu_osworld::{Guest, GuestAccessibility, GuestApps, GuestInput, GuestScreen};
use serde_json::Value;

/// Local Linux X11 session details after the helper has connected successfully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostics {
    /// The X11 display selected by the current process.
    pub display: String,
    /// Main screen dimensions in pixels (also logical points on X11).
    pub width: u32,
    pub height: u32,
    /// Process id of the persistent Python helper.
    pub helper_pid: u32,
}

/// Build and connect the local X11 backend.
pub fn backend() -> Result<Backend> {
    connect()
}

/// Connect the local X11 backend and verify that its persistent helper can reach the desktop.
pub fn connect() -> Result<Backend> {
    ensure_x11()?;
    let guest = Arc::new(Guest::local()?);
    Ok(backend_for(guest))
}

/// Entry point for harnesses that select the current system backend.
pub fn system_backend() -> Result<Backend> {
    connect()
}

/// Check X11 connectivity and return the active display dimensions and helper process id.
pub fn diagnostics() -> Result<Diagnostics> {
    ensure_x11()?;
    let guest = Guest::local()?;
    let ping = guest.call_one(serde_json::json!({ "op": "ping" }))?;
    parse_diagnostics(&ping, env::var("DISPLAY").ok().unwrap_or_default())
}

fn backend_for(guest: Arc<Guest>) -> Backend {
    Backend {
        screen: Arc::new(GuestScreen::new(guest.clone())),
        // Local entry into the Linux desktop should not add artificial typing latency.
        input: Arc::new(GuestInput::new(guest.clone()).with_type_interval(0.0)),
        // Local UI can change without toolkit input, so never reuse a stale AT-SPI tree.
        accessibility: Arc::new(GuestAccessibility::new(guest.clone()).with_ttl(Duration::ZERO)),
        apps: Arc::new(GuestApps::new(guest)),
        ocr: None,
    }
}

fn ensure_x11() -> Result<()> {
    #[cfg(not(target_os = "linux"))]
    {
        return Err(Error::Unsupported("the local Linux backend requires Linux".into()));
    }
    #[cfg(target_os = "linux")]
    {
        validate_x11_env(
            env::var("XDG_SESSION_TYPE").ok().as_deref(),
            env::var_os("WAYLAND_DISPLAY").is_some(),
            env::var("DISPLAY").ok().as_deref(),
        )
    }
}

#[cfg(any(target_os = "linux", test))]
fn validate_x11_env(session_type: Option<&str>, wayland_display: bool, display: Option<&str>) -> Result<()> {
    if session_type.is_some_and(|session| session.eq_ignore_ascii_case("wayland")) || wayland_display {
        return Err(Error::Unsupported(
            "Wayland sessions are unsupported; use an X11 session to connect cu-linux".into(),
        ));
    }
    if display.is_none_or(str::is_empty) {
        return Err(Error::Unsupported("the local Linux backend requires an accessible X11 DISPLAY".into()));
    }
    Ok(())
}

fn parse_diagnostics(ping: &Value, fallback_display: String) -> Result<Diagnostics> {
    let malformed = || Error::other("local helper returned malformed diagnostics");
    let display = ping
        .get("display")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| (!fallback_display.is_empty()).then_some(fallback_display.as_str()))
        .ok_or_else(malformed)?;
    let width = ping
        .get("width")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(malformed)?;
    let height = ping
        .get("height")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(malformed)?;
    let helper_pid = ping
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(malformed)?;
    Ok(Diagnostics { display: display.to_string(), width, height, helper_pid })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_wayland_even_if_xwayland_display_exists() {
        let err = validate_x11_env(Some("wayland"), true, Some(":0")).unwrap_err();
        assert_eq!(err.code(), "unsupported");
        assert!(err.to_string().contains("Wayland"));
    }

    #[test]
    fn rejects_missing_x11_display() {
        let err = validate_x11_env(Some("x11"), false, None).unwrap_err();
        assert_eq!(err.code(), "unsupported");
        assert!(err.to_string().contains("DISPLAY"));
    }

    #[test]
    fn parses_helper_diagnostics() {
        let got = parse_diagnostics(
            &serde_json::json!({"display": ":7", "width": 1920, "height": 1080, "pid": 42}),
            ":0".into(),
        )
        .unwrap();
        assert_eq!(got, Diagnostics { display: ":7".into(), width: 1920, height: 1080, helper_pid: 42 });
    }

    #[test]
    fn rejects_incomplete_helper_diagnostics() {
        assert!(parse_diagnostics(&Value::Null, ":0".into()).is_err());
        assert!(parse_diagnostics(
            &serde_json::json!({"display": ":0", "width": 0, "height": 1080, "pid": 42}),
            ":0".into(),
        )
        .is_err());
    }

    #[test]
    fn uses_environment_display_when_helper_omits_it() {
        let got =
            parse_diagnostics(&serde_json::json!({"width": 1920, "height": 1080, "pid": 42}), ":0".into())
                .unwrap();
        assert_eq!(got.display, ":0");
    }
}
