//! The in-process macOS backend and TCC permission queries, behind the default `system`
//! feature. Without it, `cu` links no Apple frameworks (no AppKit, Vision or ScreenCaptureKit to
//! load at process start) and drives the machine only through a daemon, or the mock.

use cu_core::{Backend, Permission, Result};

/// The state of one permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "system"), allow(dead_code))]
pub enum State {
    Granted,
    Denied,
    NotDetermined,
    Unknown,
}

impl State {
    pub fn is_granted(self) -> bool {
        self == State::Granted
    }

    pub fn name(self) -> &'static str {
        match self {
            State::Granted => "granted",
            State::Denied => "denied",
            State::NotDetermined => "not_determined",
            State::Unknown => "unknown",
        }
    }
}

/// Every permission the toolkit can check without a target app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub screen_recording: State,
    pub accessibility: State,
    pub input_monitoring: State,
    /// Posting synthetic input (listed under Accessibility in System Settings).
    pub post_events: State,
}

impl Status {
    /// Missing permissions in a stable order; `post_events` counts as Accessibility.
    pub fn missing(&self) -> Vec<Permission> {
        let mut out = Vec::new();
        if !self.screen_recording.is_granted() {
            out.push(Permission::ScreenRecording);
        }
        if !self.accessibility.is_granted() || !self.post_events.is_granted() {
            out.push(Permission::Accessibility);
        }
        if !self.input_monitoring.is_granted() {
            out.push(Permission::InputMonitoring);
        }
        out
    }

    pub fn all_granted(&self) -> bool {
        self.missing().is_empty()
    }
}

/// System Settings URL for a permission's pane.
pub fn settings_url(p: Permission) -> &'static str {
    match p {
        Permission::ScreenRecording => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
        }
        Permission::Accessibility => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
        }
        Permission::InputMonitoring => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
        }
        Permission::Automation => {
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation"
        }
    }
}

#[cfg(feature = "system")]
mod imp {
    use super::{State, Status};
    use cu_apps::permissions::{self, PermissionState};
    use cu_core::{Backend, Permission, Result};

    fn state(s: PermissionState) -> State {
        match s {
            PermissionState::Granted => State::Granted,
            PermissionState::Denied => State::Denied,
            PermissionState::NotDetermined => State::NotDetermined,
            PermissionState::Unknown => State::Unknown,
        }
    }

    pub fn backend() -> Result<Backend> {
        computer_use::system_backend()
    }

    pub fn status() -> Result<Status> {
        let s = permissions::status();
        Ok(Status {
            screen_recording: state(s.screen_recording),
            accessibility: state(s.accessibility),
            input_monitoring: state(s.input_monitoring),
            post_events: state(s.post_events),
        })
    }

    pub fn request(p: Option<Permission>) -> Result<State> {
        Ok(state(match p {
            Some(p) => permissions::request(p),
            None => permissions::request_post_events(),
        }))
    }

    pub fn open_settings(p: Permission) -> Result<()> {
        permissions::open_settings(p)
    }

    pub fn os_version() -> Result<(String, bool)> {
        let v = cu_apps::system::os_version()?;
        Ok((v.to_string(), v.at_least(13, 0)))
    }

    pub fn attribution() -> Result<serde_json::Value> {
        let a = permissions::attribution();
        let mut value = serde_json::to_value(&a).map_err(|e| cu_core::Error::other(e.to_string()))?;
        value["responsible_name"] = serde_json::json!(a.responsible.display_name());
        Ok(value)
    }

    pub fn explain(p: Permission) -> Result<String> {
        Ok(permissions::attribution().explain(p))
    }

    #[cfg(any(unix, windows))]
    pub fn host_daemon(
        config: cu_daemon::ServerConfig,
        policy: Option<cu_safety::Policy>,
        dry_run: bool,
    ) -> Result<(super::DaemonHost, cu_daemon::Server)> {
        let mut builder = computer_use::Computer::builder();
        if let Some(policy) = policy {
            builder = builder.policy(policy).confirm_with(crate::cmd::policy::TtyConfirmer);
        }
        if dry_run {
            builder = builder.dry_run(true);
        }
        let computer = builder.build()?;
        let server = computer.daemon_server(config)?;
        Ok((super::DaemonHost(Box::new(computer)), server))
    }

    pub fn background_input(
        target: &crate::ctx::Background,
    ) -> Result<std::sync::Arc<dyn cu_core::InputDriver>> {
        use computer_use::input::{InputConfig, SystemInput, WindowTarget};
        let target = match (target.window, target.bounds) {
            (Some(window), Some(bounds)) => WindowTarget::window(target.pid, window, bounds),
            _ => WindowTarget::app(target.pid),
        };
        Ok(std::sync::Arc::new(SystemInput::for_window(target, InputConfig::default())?))
    }
}

#[cfg(not(feature = "system"))]
mod imp {
    use super::{State, Status};
    use cu_core::{Backend, Error, Permission, Result};

    fn thin<T>() -> Result<T> {
        Err(Error::Unsupported(
            "this cu was built without the `system` feature: start a daemon with a full build \
             (`cu daemon start`), or use --mock"
                .into(),
        ))
    }

    pub fn backend() -> Result<Backend> {
        thin()
    }

    pub fn status() -> Result<Status> {
        thin()
    }

    pub fn request(_p: Option<Permission>) -> Result<State> {
        thin()
    }

    pub fn open_settings(_p: Permission) -> Result<()> {
        thin()
    }

    pub fn os_version() -> Result<(String, bool)> {
        thin()
    }

    pub fn attribution() -> Result<serde_json::Value> {
        thin()
    }

    pub fn explain(_p: Permission) -> Result<String> {
        thin()
    }

    #[cfg(any(unix, windows))]
    pub fn host_daemon(
        _config: cu_daemon::ServerConfig,
        _policy: Option<cu_safety::Policy>,
        _dry_run: bool,
    ) -> Result<(super::DaemonHost, cu_daemon::Server)> {
        thin()
    }

    pub fn background_input(
        _target: &crate::ctx::Background,
    ) -> Result<std::sync::Arc<dyn cu_core::InputDriver>> {
        thin()
    }
}

/// The in-process backend (`computer_use::system_backend()`).
pub fn backend() -> Result<Backend> {
    imp::backend()
}

/// Permission states of this process (never prompts).
pub fn status() -> Result<Status> {
    imp::status()
}

/// Ask for a permission (may show a one-time system prompt). `None` means post-events.
pub fn request(p: Option<Permission>) -> Result<State> {
    imp::request(p)
}

/// Open System Settings at a permission's pane.
pub fn open_settings(p: Permission) -> Result<()> {
    imp::open_settings(p)
}

/// The OS version, and whether it is supported (macOS 13+).
pub fn os_version() -> Result<(String, bool)> {
    imp::os_version()
}

/// Which process macOS (TCC) attributes this process's permissions to: `process`,
/// `responsible`, `host`, `method`, `chain`, plus `responsible_name` (what System Settings
/// most likely lists).
pub fn attribution() -> Result<serde_json::Value> {
    imp::attribution()
}

/// Where to grant `p` for this process, and what to do afterwards, in one paragraph.
pub fn explain(p: Permission) -> Result<String> {
    imp::explain(p)
}

/// An input driver that delivers to one app window in the background (cu-input's
/// window-targeted mode).
pub fn background_input(target: &crate::ctx::Background) -> Result<std::sync::Arc<dyn cu_core::InputDriver>> {
    imp::background_input(target)
}

/// Keeps what feeds a hosted daemon its change notifications alive; drop it after the server
/// has stopped.
#[cfg(any(unix, windows))]
#[cfg_attr(not(feature = "system"), allow(dead_code))]
pub struct DaemonHost(#[allow(dead_code)] Box<dyn std::any::Any>);

/// Bind a daemon on the real machine through the facade (`Computer::daemon_server`): the
/// capture stream, the accessibility observer and the app monitor drive
/// `ServerHandle::notify`, so subscribers hear of changes as they happen. `policy` and
/// `dry_run` wrap the served backend in the safety guard, as `--policy` / `--dry-run` do.
#[cfg(any(unix, windows))]
pub fn host_daemon(
    config: cu_daemon::ServerConfig,
    policy: Option<cu_safety::Policy>,
    dry_run: bool,
) -> Result<(DaemonHost, cu_daemon::Server)> {
    imp::host_daemon(config, policy, dry_run)
}
