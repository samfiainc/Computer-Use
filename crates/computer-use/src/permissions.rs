//! What this process is allowed to do, and what to tell the user when it is not.

use std::fmt;

use cu_core::{Error, Permission, Result};
use serde::{Deserialize, Serialize};

pub use cu_apps::PermissionState;

/// Where a [`Permissions`] report comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    /// This process: the answers are macOS's own (TCC).
    Process,
    /// An in-memory mock: everything is granted unless the mock says otherwise.
    Mock,
    /// Another process (a daemon) or a caller-supplied backend holds the permissions; only
    /// what the backend itself reports is known.
    Delegated,
}

/// A snapshot of the privacy permissions computer use depends on. Checking never prompts.
///
/// ```
/// let report = computer_use::Computer::mock().permissions();
/// assert!(report.all_granted());
/// assert!(report.check().is_ok());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permissions {
    /// Needed for screenshots, OCR, and the titles of other apps' windows.
    pub screen_recording: PermissionState,
    /// Needed to read other apps' UI trees and to act on elements and windows.
    pub accessibility: PermissionState,
    /// Needed to post synthetic mouse and keyboard events. System Settings lists it under
    /// Accessibility.
    pub post_events: PermissionState,
    /// Needed only to *listen* to the user's input (the kill-switch watcher).
    pub input_monitoring: PermissionState,
    /// Whose permissions these are.
    pub scope: PermissionScope,
}

impl Permissions {
    /// The permissions of this process, straight from macOS. Costs about one TCC round trip
    /// (~10 ms) cold and microseconds warm; never shows a dialog. Off macOS everything is
    /// [`PermissionState::Unknown`].
    pub fn of_this_process() -> Self {
        let status = cu_apps::permissions::status();
        Self {
            screen_recording: status.screen_recording,
            accessibility: status.accessibility,
            post_events: status.post_events,
            input_monitoring: status.input_monitoring,
            scope: PermissionScope::Process,
        }
    }

    pub(crate) fn delegated(scope: PermissionScope, trusted: bool) -> Self {
        let rest =
            if scope == PermissionScope::Mock { PermissionState::Granted } else { PermissionState::Unknown };
        let accessibility = if trusted { PermissionState::Granted } else { PermissionState::Denied };
        Self { screen_recording: rest, accessibility, post_events: rest, input_monitoring: rest, scope }
    }

    /// Screenshots and OCR will work.
    pub fn can_capture(&self) -> bool {
        usable(self.screen_recording)
    }

    /// Accessibility trees, selectors and element actions will work.
    pub fn can_read_ui(&self) -> bool {
        usable(self.accessibility)
    }

    /// Synthetic clicks and keystrokes will work.
    pub fn can_control(&self) -> bool {
        usable(self.post_events)
    }

    /// The permissions computer use needs that are known to be missing, in a stable order.
    /// Input Monitoring is not included: only the kill-switch watcher needs it.
    pub fn missing(&self) -> Vec<Permission> {
        let mut out = Vec::new();
        if blocked(self.screen_recording) {
            out.push(Permission::ScreenRecording);
        }
        if blocked(self.accessibility) || blocked(self.post_events) {
            out.push(Permission::Accessibility);
        }
        out
    }

    /// Nothing computer use needs is known to be missing.
    pub fn all_granted(&self) -> bool {
        self.missing().is_empty()
    }

    /// `Ok` when [`all_granted`](Self::all_granted), otherwise [`Error::PermissionDenied`] for
    /// the first missing permission. Use [`help`](Self::help) for the text to show a person.
    pub fn check(&self) -> Result<()> {
        match self.missing().first() {
            Some(&p) => Err(Error::PermissionDenied(p)),
            None => Ok(()),
        }
    }

    /// Step-by-step instructions for granting whatever is missing, or `None` when nothing is.
    pub fn help(&self) -> Option<String> {
        let missing = self.missing();
        if missing.is_empty() {
            return None;
        }
        Some(missing.iter().map(|&p| permission_help(p)).collect::<Vec<_>>().join("\n\n"))
    }
}

fn usable(state: PermissionState) -> bool {
    matches!(state, PermissionState::Granted | PermissionState::Unknown)
}

fn blocked(state: PermissionState) -> bool {
    matches!(state, PermissionState::Denied | PermissionState::NotDetermined)
}

impl fmt::Display for Permissions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let word = |s: PermissionState| match s {
            PermissionState::Granted => "granted",
            PermissionState::Denied => "not granted",
            PermissionState::NotDetermined => "not asked yet",
            PermissionState::Unknown => "unknown",
        };
        writeln!(f, "Screen Recording: {}", word(self.screen_recording))?;
        writeln!(f, "Accessibility:    {}", word(self.accessibility))?;
        writeln!(f, "Post events:      {}", word(self.post_events))?;
        write!(f, "Input Monitoring: {}", word(self.input_monitoring))?;
        if let Some(help) = self.help() {
            write!(f, "\n\n{help}")?;
        }
        Ok(())
    }
}

/// The permissions of this process. Shorthand for [`Permissions::of_this_process`]; never
/// prompts.
pub fn permissions() -> Permissions {
    Permissions::of_this_process()
}

/// What a missing permission blocks and how to grant it, as text for a person.
pub fn permission_help(permission: Permission) -> String {
    let unlocks = match permission {
        Permission::ScreenRecording => "screenshots, OCR and the titles of other apps' windows",
        Permission::Accessibility => {
            "reading other apps' UI, acting on elements and windows, and synthetic mouse and keyboard input"
        }
        Permission::InputMonitoring => "watching for the user's own input (the kill switch)",
        Permission::Automation => "sending Apple events to other apps",
    };
    format!(
        "{permission} is not granted, which blocks {unlocks}.\n\
         1. Open System Settings > Privacy & Security > {permission}\n   \
            (or run: open \"{url}\").\n\
         2. Enable the app that launched this process - macOS grants permissions to the \
            responsible app, usually your terminal or IDE, not to the binary itself.\n\
         3. Quit and reopen that app; a grant only takes effect for processes started afterwards.\n\
         To grant it once for every client instead, run the daemon and connect to it.",
        url = cu_apps::permissions::settings_url(permission),
    )
}

/// An error message with the next step spelled out, for showing to a person or a model.
///
/// Permission errors get the full grant instructions; stale elements, timeouts and policy
/// blocks get a one-line hint. Everything else is the error's own text.
///
/// ```
/// use computer_use::core::{Error, Permission};
/// let text = computer_use::explain(&Error::PermissionDenied(Permission::ScreenRecording));
/// assert!(text.contains("System Settings > Privacy & Security > Screen Recording"));
/// ```
pub fn explain(error: &Error) -> String {
    match error {
        Error::PermissionDenied(p) => permission_help(*p),
        Error::StaleElement(_) => {
            format!("{error}. The UI changed since the element was found: observe or query again and retry.")
        }
        Error::Blocked(_) => {
            format!(
                "{error}. The safety policy refused this action; change the policy or choose another action."
            )
        }
        Error::Cancelled(_) => {
            format!("{error}. The kill switch is engaged; reset it before sending more input.")
        }
        Error::Timeout(..) => {
            format!("{error}. The condition never became true; check the target or raise the timeout.")
        }
        Error::Unsupported(_) if !cfg!(target_os = "macos") => {
            format!("{error}. Real backends need macOS; use Computer::mock() or connect to a daemon.")
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(screen: PermissionState, ax: PermissionState, post: PermissionState) -> Permissions {
        Permissions {
            screen_recording: screen,
            accessibility: ax,
            post_events: post,
            input_monitoring: PermissionState::Denied,
            scope: PermissionScope::Process,
        }
    }

    #[test]
    fn missing_lists_what_blocks_computer_use() {
        use PermissionState::*;
        let all = report(Granted, Granted, Granted);
        assert!(all.all_granted() && all.check().is_ok() && all.help().is_none());
        assert!(all.can_capture() && all.can_read_ui() && all.can_control());

        let none = report(Denied, NotDetermined, Denied);
        assert_eq!(none.missing(), [Permission::ScreenRecording, Permission::Accessibility]);
        assert!(matches!(none.check(), Err(Error::PermissionDenied(Permission::ScreenRecording))));
        assert!(!none.can_capture() && !none.can_read_ui() && !none.can_control());

        // Posting events is listed under Accessibility in System Settings.
        let no_post = report(Granted, Granted, Denied);
        assert_eq!(no_post.missing(), [Permission::Accessibility]);
        assert!(no_post.can_read_ui() && !no_post.can_control());

        // Unknown (a daemon, or not macOS) is not reported as missing.
        assert!(report(Unknown, Unknown, Unknown).all_granted());
    }

    #[test]
    fn help_is_actionable() {
        use PermissionState::*;
        let help = report(Denied, Granted, Granted).help().unwrap();
        assert!(help.contains("Privacy & Security > Screen Recording"), "{help}");
        assert!(help.contains("x-apple.systempreferences:"), "{help}");
        assert!(help.contains("terminal"), "{help}");
        let shown = report(Denied, Denied, Denied).to_string();
        assert!(shown.contains("Screen Recording: not granted") && shown.contains("Accessibility"));
    }

    #[test]
    fn explain_adds_a_next_step() {
        assert!(explain(&Error::StaleElement("x".into())).contains("observe or query again"));
        assert!(explain(&Error::Blocked("cmd+q".into())).contains("safety policy"));
        assert_eq!(explain(&Error::NotFound("thing".into())), "not found: thing");
    }

    #[test]
    fn this_process_report_never_fails() {
        let report = permissions();
        assert_eq!(report.scope, PermissionScope::Process);
        let json = serde_json::to_value(report).unwrap();
        assert!(json["screen_recording"].is_string());
    }
}
