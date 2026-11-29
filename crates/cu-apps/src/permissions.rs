//! macOS privacy (TCC) permissions: check, request, and open the right System Settings pane.
//!
//! Checks are cheap and never prompt. [`request`] may show a one-time system prompt; call it
//! once in response to a user action, never in a loop. Permissions are granted to the
//! *responsible* process — usually the terminal or app that launched this one.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use cu_core::{Error, Permission, Result};
use serde::{Deserialize, Serialize};

/// The state of one permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    Granted,
    /// Not granted. For the CoreGraphics-backed checks this also covers "never asked", which the
    /// OS does not distinguish.
    Denied,
    /// The user has not been asked yet (only reported where the OS can tell).
    NotDetermined,
    /// Could not be determined (e.g. the Automation target app is not running, or non-macOS).
    Unknown,
}

impl PermissionState {
    pub fn is_granted(self) -> bool {
        self == PermissionState::Granted
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn from_bool(granted: bool) -> Self {
        if granted {
            PermissionState::Granted
        } else {
            PermissionState::Denied
        }
    }
}

/// A snapshot of every permission the toolkit can check without a target app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionStatus {
    /// Screen capture, and window titles of other apps in the window list.
    pub screen_recording: PermissionState,
    /// Reading and driving other apps' UI (also covers focusing/moving windows).
    pub accessibility: PermissionState,
    /// Listening to keyboard/mouse events from other apps (event taps).
    pub input_monitoring: PermissionState,
    /// Posting synthetic input events (shown under Accessibility in System Settings).
    pub post_events: PermissionState,
}

impl PermissionStatus {
    /// Permissions that are not granted, in a stable order. `post_events` is reported as
    /// [`Permission::Accessibility`], which is where System Settings lists it.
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

    /// Whether everything needed to see and drive the screen is granted.
    pub fn all_granted(&self) -> bool {
        self.missing().is_empty()
    }
}

/// The System Settings URL for a permission's pane.
pub fn settings_url(permission: Permission) -> &'static str {
    match permission {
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

/// How long a `Granted` answer is reused before asking TCC again.
pub const GRANTED_TTL: Duration = Duration::from_secs(10);
/// How long a not-granted answer is reused (short, so a fresh grant is noticed quickly).
pub const NOT_GRANTED_TTL: Duration = Duration::from_secs(1);

/// The TCC queries behind these checks cost 1–15 ms each, so answers are cached briefly.
#[derive(Clone, Copy)]
enum Slot {
    ScreenRecording = 0,
    Accessibility = 1,
    InputMonitoring = 2,
    PostEvents = 3,
}

static CACHE: Mutex<[Option<(PermissionState, Instant)>; 4]> = Mutex::new([None; 4]);

fn fresh(slot: Slot) -> Option<PermissionState> {
    let (state, at) = CACHE.lock().ok()?[slot as usize]?;
    let ttl = if state.is_granted() { GRANTED_TTL } else { NOT_GRANTED_TTL };
    (at.elapsed() < ttl).then_some(state)
}

fn cached(slot: Slot, query: impl FnOnce() -> PermissionState) -> PermissionState {
    if let Some(state) = fresh(slot) {
        return state;
    }
    let state = query();
    if let Ok(mut c) = CACHE.lock() {
        c[slot as usize] = Some((state, Instant::now()));
    }
    state
}

/// Forget cached answers, e.g. after the user says they granted something.
pub fn invalidate_cache() {
    if let Ok(mut c) = CACHE.lock() {
        *c = [None; 4];
    }
}

fn slot(permission: Permission) -> Option<Slot> {
    match permission {
        Permission::ScreenRecording => Some(Slot::ScreenRecording),
        Permission::Accessibility => Some(Slot::Accessibility),
        Permission::InputMonitoring => Some(Slot::InputMonitoring),
        Permission::Automation => None,
    }
}

/// Current state of `permission`. Never prompts. Answers are cached for [`GRANTED_TTL`] /
/// [`NOT_GRANTED_TTL`] because each OS query costs milliseconds; use [`check_uncached`] to force
/// a fresh one. [`Permission::Automation`] needs a target app, so it reports
/// [`PermissionState::Unknown`] here; use [`automation`] instead.
pub fn check(permission: Permission) -> PermissionState {
    match slot(permission) {
        Some(s) => cached(s, || imp::check(permission)),
        None => imp::check(permission),
    }
}

/// [`check`] without the cache (and refreshing it).
pub fn check_uncached(permission: Permission) -> PermissionState {
    let state = imp::check(permission);
    if let (Some(s), Ok(mut c)) = (slot(permission), CACHE.lock()) {
        c[s as usize] = Some((state, Instant::now()));
    }
    state
}

/// Whether synthetic input may be posted (cached like [`check`]).
pub fn check_post_events() -> PermissionState {
    cached(Slot::PostEvents, imp::check_post_events)
}

/// Snapshot of all target-free permissions. Never prompts. Uncached checks run in parallel, so
/// a cold call costs about one TCC round trip (~10 ms) and a warm one microseconds.
pub fn status() -> PermissionStatus {
    let warm = (
        fresh(Slot::ScreenRecording),
        fresh(Slot::Accessibility),
        fresh(Slot::InputMonitoring),
        fresh(Slot::PostEvents),
    );
    if let (Some(screen_recording), Some(accessibility), Some(input_monitoring), Some(post_events)) = warm {
        return PermissionStatus { screen_recording, accessibility, input_monitoring, post_events };
    }
    std::thread::scope(|s| {
        let screen = s.spawn(|| check(Permission::ScreenRecording));
        let listen = s.spawn(|| check(Permission::InputMonitoring));
        let post = s.spawn(check_post_events);
        let accessibility = check(Permission::Accessibility);
        let join = |h: std::thread::ScopedJoinHandle<'_, PermissionState>| {
            h.join().unwrap_or(PermissionState::Unknown)
        };
        PermissionStatus {
            screen_recording: join(screen),
            accessibility,
            input_monitoring: join(listen),
            post_events: join(post),
        }
    })
}

/// `Ok(())` if granted, else [`Error::PermissionDenied`].
pub fn require(permission: Permission) -> Result<()> {
    if check(permission).is_granted() {
        Ok(())
    } else {
        Err(Error::PermissionDenied(permission))
    }
}

/// Ask for `permission`. If the user has not decided yet the OS shows its prompt (once per
/// process at most); otherwise nothing is shown. Returns the state right after asking — a grant
/// usually only takes effect after the app is restarted. For Automation use [`automation`] with
/// `ask = true`.
pub fn request(permission: Permission) -> PermissionState {
    invalidate_cache();
    imp::request(permission)
}

/// Ask to post synthetic events (listed under Accessibility).
pub fn request_post_events() -> PermissionState {
    invalidate_cache();
    imp::request_post_events()
}

/// Whether this process may send Apple Events to the app with `bundle_id`. With `ask = true` the
/// OS may prompt (and this call blocks until the user answers), so never call it with `ask` on
/// the main thread. The target must be running, else [`PermissionState::Unknown`].
pub fn automation(bundle_id: &str, ask: bool) -> PermissionState {
    imp::automation(bundle_id, ask)
}

/// Open System Settings at the pane for `permission`. This launches/activates System Settings,
/// so only call it on explicit user request.
pub fn open_settings(permission: Permission) -> Result<()> {
    imp::open_url(settings_url(permission))
}

#[cfg(target_os = "macos")]
mod imp {
    use super::PermissionState;
    use crate::mac::{ax, perm};
    use cu_core::{Permission, Result};
    use objc2_core_graphics::{
        CGPreflightListenEventAccess, CGPreflightPostEventAccess, CGPreflightScreenCaptureAccess,
        CGRequestListenEventAccess, CGRequestPostEventAccess, CGRequestScreenCaptureAccess,
    };

    pub fn check(p: Permission) -> PermissionState {
        match p {
            Permission::ScreenRecording => PermissionState::from_bool(CGPreflightScreenCaptureAccess()),
            Permission::Accessibility => PermissionState::from_bool(ax::is_trusted()),
            Permission::InputMonitoring => PermissionState::from_bool(CGPreflightListenEventAccess()),
            Permission::Automation => PermissionState::Unknown,
        }
    }

    pub fn check_post_events() -> PermissionState {
        PermissionState::from_bool(CGPreflightPostEventAccess())
    }

    pub fn request(p: Permission) -> PermissionState {
        match p {
            Permission::ScreenRecording => PermissionState::from_bool(CGRequestScreenCaptureAccess()),
            Permission::Accessibility => PermissionState::from_bool(ax::request_trust()),
            Permission::InputMonitoring => PermissionState::from_bool(CGRequestListenEventAccess()),
            Permission::Automation => PermissionState::Unknown,
        }
    }

    pub fn request_post_events() -> PermissionState {
        PermissionState::from_bool(CGRequestPostEventAccess())
    }

    pub fn automation(bundle_id: &str, ask: bool) -> PermissionState {
        perm::automation(bundle_id, ask)
    }

    pub fn open_url(url: &str) -> Result<()> {
        crate::mac::workspace::open_url_default(url)
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::PermissionState;
    use cu_core::{Error, Permission, Result};

    pub fn check(_: Permission) -> PermissionState {
        PermissionState::Unknown
    }
    pub fn check_post_events() -> PermissionState {
        PermissionState::Unknown
    }
    pub fn request(_: Permission) -> PermissionState {
        PermissionState::Unknown
    }
    pub fn request_post_events() -> PermissionState {
        PermissionState::Unknown
    }
    pub fn automation(_: &str, _: bool) -> PermissionState {
        PermissionState::Unknown
    }
    pub fn open_url(_: &str) -> Result<()> {
        Err(Error::Unsupported("System Settings is macOS-only".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_lists_ungranted_in_order() {
        let mut s = PermissionStatus {
            screen_recording: PermissionState::Granted,
            accessibility: PermissionState::Granted,
            input_monitoring: PermissionState::Granted,
            post_events: PermissionState::Granted,
        };
        assert!(s.all_granted());
        s.post_events = PermissionState::Denied;
        assert_eq!(s.missing(), vec![Permission::Accessibility]);
        s.screen_recording = PermissionState::NotDetermined;
        s.input_monitoring = PermissionState::Unknown;
        assert_eq!(
            s.missing(),
            vec![Permission::ScreenRecording, Permission::Accessibility, Permission::InputMonitoring]
        );
    }

    #[test]
    fn settings_urls_are_privacy_panes() {
        for p in [
            Permission::ScreenRecording,
            Permission::Accessibility,
            Permission::InputMonitoring,
            Permission::Automation,
        ] {
            assert!(settings_url(p)
                .starts_with("x-apple.systempreferences:com.apple.preference.security?Privacy_"));
        }
    }

    #[test]
    fn status_is_consistent_with_check() {
        let s = status();
        assert_eq!(s.screen_recording, check(Permission::ScreenRecording));
        assert_eq!(s.accessibility, check(Permission::Accessibility));
        assert_eq!(check(Permission::Automation), PermissionState::Unknown);
        assert_eq!(require(Permission::Accessibility).is_ok(), s.accessibility.is_granted());
    }

    #[test]
    fn serializes_snake_case() {
        assert_eq!(serde_json::to_string(&PermissionState::NotDetermined).unwrap(), "\"not_determined\"");
    }
}
