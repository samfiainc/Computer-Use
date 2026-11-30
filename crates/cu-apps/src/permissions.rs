//! macOS privacy (TCC) permissions: check, request, and open the right System Settings pane —
//! and, on Windows, the limits that take their place.
//!
//! **Windows** has no grants for screen capture, input or UI automation: every check reports
//! [`PermissionState::Granted`]. What does stop an agent there is reported by [`limits`] and
//! [`can_drive`]: User Interface Privilege Isolation (a non-elevated process cannot send input
//! or window messages to an elevated app; the toolkit maps the resulting access-denied errors
//! to [`Error::PermissionDenied`] for Accessibility) and the secure desktop (lock screen, UAC
//! prompt), which nothing can drive. [`help`] explains the current situation in words.
//!
//! Checks are cheap and never prompt. [`request`] may show a one-time system prompt; call it
//! once in response to a user action, never in a loop. Permissions are granted to the
//! *responsible* process — usually the terminal or app that launched this one.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use cu_core::{Error, Permission, Result};
use serde::{Deserialize, Serialize};

pub use crate::winlogic::IntegrityLevel;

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

    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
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

/// How long a `Granted` answer is reused before asking TCC again, when the TCC databases
/// cannot be watched (see [`STAMPED_GRANTED_TTL`]).
pub const GRANTED_TTL: Duration = Duration::from_secs(10);
/// How long a not-granted answer is reused when the TCC databases cannot be watched (short, so
/// a fresh grant is noticed quickly).
pub const NOT_GRANTED_TTL: Duration = Duration::from_secs(1);
/// How long a `Granted` answer is reused while the TCC databases are unchanged.
pub const STAMPED_GRANTED_TTL: Duration = Duration::from_secs(300);
/// How long a not-granted answer is reused while the TCC databases are unchanged.
pub const STAMPED_NOT_GRANTED_TTL: Duration = Duration::from_secs(60);
/// How often the TCC database files are re-`stat`ed (5 `stat` calls, ~10 µs).
pub const STAMP_INTERVAL: Duration = Duration::from_millis(250);

/// Files whose metadata changes whenever a privacy decision is stored. Not documented by
/// Apple: `tccd` keeps decisions in these SQLite databases (system-wide services such as
/// Screen Recording, Accessibility and Input Monitoring live in the system one), and macOS 15+
/// records periodic screen-capture re-approvals in the replayd plist. Their contents are
/// protected, but `stat` on them is permitted (verified on macOS 26.6), so a change in size or
/// modification time is a cheap "something may have changed" signal.
const TCC_FILES: &[&str] = &[
    "/Library/Application Support/com.apple.TCC/TCC.db",
    "/Library/Application Support/com.apple.TCC",
    "~/Library/Application Support/com.apple.TCC/TCC.db",
    "~/Library/Application Support/com.apple.TCC",
    "~/Library/Group Containers/group.com.apple.replayd/ScreenCaptureApprovals.plist",
];

/// The TCC queries behind these checks cost 1–40 ms each when not granted (measured on macOS
/// 26.6: Screen Recording, Input Monitoring and post-event checks ~16 ms every call), so
/// answers are cached: for minutes while the TCC databases are unchanged, otherwise briefly.
#[derive(Clone, Copy)]
enum Slot {
    ScreenRecording = 0,
    Accessibility = 1,
    InputMonitoring = 2,
    PostEvents = 3,
}

type Entry = (PermissionState, Instant, Option<u64>);
static CACHE: Mutex<[Option<Entry>; 4]> = Mutex::new([None; 4]);

/// Whether a cached answer may still be used.
pub fn still_fresh(
    granted: bool,
    age: Duration,
    cached_stamp: Option<u64>,
    current_stamp: Option<u64>,
) -> bool {
    match (cached_stamp, current_stamp) {
        (Some(a), Some(b)) if a == b => {
            age < if granted { STAMPED_GRANTED_TTL } else { STAMPED_NOT_GRANTED_TTL }
        }
        (Some(_), Some(_)) => false,
        _ => age < if granted { GRANTED_TTL } else { NOT_GRANTED_TTL },
    }
}

/// Fingerprint of the TCC files' metadata, or `None` when the system database cannot be
/// `stat`ed (then only the short TTLs apply). Recomputed at most every [`STAMP_INTERVAL`].
fn tcc_stamp() -> Option<u64> {
    static STAMP: Mutex<Option<(Instant, Option<u64>)>> = Mutex::new(None);
    let mut guard = STAMP.lock().ok()?;
    if let Some((at, stamp)) = *guard {
        if at.elapsed() < STAMP_INTERVAL {
            return stamp;
        }
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let stamp = stamp_files(TCC_FILES.iter().map(|p| match p.strip_prefix('~') {
        Some(rest) => std::path::PathBuf::from(format!("{home}{rest}")),
        None => std::path::PathBuf::from(p),
    }));
    *guard = Some((Instant::now(), stamp));
    stamp
}

/// Hash size, inode and modification time of each path (missing files hash as absent).
/// `None` if the first path cannot be `stat`ed.
pub fn stamp_files(paths: impl IntoIterator<Item = std::path::PathBuf>) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (i, path) in paths.into_iter().enumerate() {
        match std::fs::metadata(&path) {
            Ok(m) => {
                m.len().hash(&mut h);
                m.modified().ok().hash(&mut h);
                #[cfg(unix)]
                std::os::unix::fs::MetadataExt::ino(&m).hash(&mut h);
            }
            Err(_) if i == 0 => return None,
            Err(e) => e.kind().hash(&mut h),
        }
    }
    Some(h.finish())
}

fn fresh(slot: Slot) -> Option<PermissionState> {
    let (state, at, stamp) = CACHE.lock().ok()?[slot as usize]?;
    let current = if stamp.is_some() { tcc_stamp() } else { None };
    still_fresh(state.is_granted(), at.elapsed(), stamp, current).then_some(state)
}

fn store(slot: Slot, state: PermissionState, stamp: Option<u64>) {
    if let Ok(mut c) = CACHE.lock() {
        c[slot as usize] = Some((state, Instant::now(), stamp));
    }
}

fn cached(slot: Slot, query: impl FnOnce() -> PermissionState) -> PermissionState {
    if let Some(state) = fresh(slot) {
        return state;
    }
    // Take the stamp before querying so a change during the query invalidates the answer.
    let stamp = tcc_stamp();
    let state = query();
    store(slot, state, stamp);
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

/// Current state of `permission`. Never prompts. Answers are cached because each OS query
/// costs milliseconds: while the TCC databases are unchanged for [`STAMPED_GRANTED_TTL`] /
/// [`STAMPED_NOT_GRANTED_TTL`], otherwise for [`GRANTED_TTL`] / [`NOT_GRANTED_TTL`]. A warm call
/// is a lock and a timestamp compare. Use [`check_uncached`] to force a fresh query. [`Permission::Automation`] needs a target app, so it reports
/// [`PermissionState::Unknown`] here; use [`automation`] instead.
pub fn check(permission: Permission) -> PermissionState {
    match slot(permission) {
        Some(s) => cached(s, || imp::check(permission)),
        None => imp::check(permission),
    }
}

/// [`check`] without the cache (and refreshing it).
pub fn check_uncached(permission: Permission) -> PermissionState {
    let stamp = tcc_stamp();
    let state = imp::check(permission);
    if let Some(s) = slot(permission) {
        store(s, state, stamp);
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

/// Which binary macOS attributes this process's permissions to (the responsible process:
/// usually the terminal, IDE or app that launched it), with a ready-to-show explanation via
/// [`Attribution::explain`](crate::attribution::Attribution::explain). Computed once per
/// process. Uses a private API when available; see [`crate::attribution`].
pub fn attribution() -> crate::attribution::Attribution {
    static CACHED: std::sync::OnceLock<crate::attribution::Attribution> = std::sync::OnceLock::new();
    CACHED.get_or_init(crate::attribution::current).clone()
}

/// Version-specific behaviour worth telling a user about `permission`, for the running macOS
/// (see [`caveats_for`]).
pub fn caveats(permission: Permission) -> Vec<&'static str> {
    if cfg!(windows) {
        return windows_caveats(permission);
    }
    caveats_for(permission, crate::system::os_version().ok())
}

/// What a user should know about `permission` on Windows, where nothing needs granting.
pub fn windows_caveats(permission: Permission) -> Vec<&'static str> {
    let mut out = vec![
        "Windows has no privacy grant for this; it is always reported as granted.",
        "A non-elevated process cannot send input or window messages to an elevated (\"Run as \
         administrator\") app (User Interface Privilege Isolation); such calls fail with \
         PermissionDenied. Run the agent elevated, or the target app non-elevated, to drive it.",
        "Nothing can be driven while the lock screen or a UAC prompt (the secure desktop) is shown.",
    ];
    if permission == Permission::Automation {
        out.push("automation(bundle_id) reports whether UIPI lets this process drive that running app.");
    }
    out
}

/// Limits on driving other apps that are not permission grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// This process's integrity level (Windows only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<IntegrityLevel>,
    /// This process runs elevated (Windows high integrity or above), so UIPI blocks nothing.
    pub elevated: bool,
    /// This process has `uiAccess` (exempt from UIPI).
    pub ui_access: bool,
    /// The input desktop is not the user's (lock screen, UAC prompt, screen saver); `None` when
    /// unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secure_desktop: Option<bool>,
}

/// The current [`Limits`]. On macOS only `secure_desktop` (the screen is locked) is filled in.
pub fn limits() -> Limits {
    #[cfg(windows)]
    {
        let (level, ui_access) = crate::win::procs::own_integrity();
        Limits {
            integrity: Some(level),
            elevated: level >= IntegrityLevel::High,
            ui_access,
            secure_desktop: crate::system::session().ok().and_then(|s| s.screen_locked),
        }
    }
    #[cfg(not(windows))]
    Limits {
        integrity: None,
        elevated: false,
        ui_access: false,
        secure_desktop: crate::system::session().ok().and_then(|s| s.screen_locked),
    }
}

/// Whether this process may drive (send input and window messages to) the app with `pid`:
/// on Windows the UIPI rule (an app whose integrity level cannot be read is assumed elevated);
/// on macOS whether Accessibility is granted. `None` when unknown.
pub fn can_drive(pid: cu_core::Pid) -> Option<bool> {
    #[cfg(windows)]
    {
        Some(crate::win::procs::can_drive(pid))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = pid;
        Some(check(Permission::Accessibility).is_granted())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = pid;
        None
    }
}

/// A ready-to-show explanation of what, if anything, stands between this process and driving
/// the desktop: missing grants and where to give them (macOS), or the UIPI / secure-desktop
/// situation and which running apps cannot be driven (Windows).
pub fn help() -> String {
    #[cfg(windows)]
    {
        let l = limits();
        let mut s = String::from("No permission needs granting on Windows.");
        if l.secure_desktop == Some(true) {
            s.push_str(
                " The lock screen or a UAC prompt is showing: nothing can be driven until the user \
                 unlocks or answers it.",
            );
        }
        if l.elevated || l.ui_access {
            s.push_str(" This process is elevated, so every app can be driven.");
        } else {
            let blocked: Vec<String> = crate::win::control::running_apps(false)
                .unwrap_or_default()
                .into_iter()
                .filter(|a| !crate::win::procs::can_drive(a.pid))
                .map(|a| format!("{} (pid {})", a.name, a.pid))
                .collect();
            if blocked.is_empty() {
                s.push_str(" No running app is elevated, so all of them can be driven.");
            } else {
                s.push_str(&format!(
                    " These apps run elevated and cannot be driven from this non-elevated process \
                     (User Interface Privilege Isolation): {}. Run the agent as administrator, or \
                     restart those apps without elevation.",
                    blocked.join(", ")
                ));
            }
        }
        s
    }
    #[cfg(not(windows))]
    {
        let missing = status().missing();
        if missing.is_empty() {
            return "Every permission the toolkit uses is granted.".into();
        }
        let a = attribution();
        missing.iter().map(|&p| format!("{p}: {}", a.explain(p))).collect::<Vec<_>>().join("\n")
    }
}

/// Version-specific caveats for `permission` on macOS `os` (`None` = unknown version). Each
/// says whether it is from Apple's documentation or headers, measured here, or unverified.
pub fn caveats_for(permission: Permission, os: Option<crate::OsVersion>) -> Vec<&'static str> {
    let at_least = |major: u32| os.is_some_and(|v| v.major >= major);
    let mut out = vec![
        "Permissions are attributed to the responsible process (the terminal, IDE or app that \
         launched this one), not to this binary; see permissions::attribution().",
    ];
    match permission {
        Permission::ScreenRecording => {
            out.push(
                "CGRequestScreenCaptureAccess prompts only if the user has not decided yet; a \
                 previously denied process is not re-prompted and must be enabled in System \
                 Settings (Apple CGWindow.h header).",
            );
            out.push(
                "After enabling, the responsible app usually has to be quit and reopened before \
                 capture works (widely reported; unverified against Apple documentation).",
            );
            if at_least(15) {
                out.push(
                    "macOS 15 and later periodically ask the user to re-confirm screen capture for \
                     apps that use it (reported as monthly since macOS 15.0, and less often for \
                     frequently used apps since 15.1; from press reports, not Apple documentation, \
                     unverified). The preflight check cannot see this: status can say Granted while \
                     a capture triggers a system alert.",
                );
            }
            out.push(
                "Without Screen Recording the window list still works but other apps' window \
                 titles are empty and every window reports sharing state None (observed on macOS 26).",
            );
        }
        Permission::Accessibility => {
            out.push(
                "AXIsProcessTrusted caches its answer in-process after the first call (measured \
                 on macOS 26: ~40 ms cold, under 1 µs after); whether a later grant is picked up \
                 without restarting is unverified, so restart the responsible app after granting.",
            );
            out.push("Posting synthetic input is also listed under Accessibility in System Settings.");
        }
        Permission::InputMonitoring => {
            out.push(
                "Needed only to listen to other apps' keyboard and mouse events (event taps); \
                 posting events needs Accessibility instead.",
            );
        }
        Permission::Automation => {
            out.push(
                "Granted per target app; checking needs the target running, and asking blocks \
                 until the user answers (AEDeterminePermissionToAutomateTarget).",
            );
        }
    }
    out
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

#[cfg(windows)]
mod imp {
    use super::PermissionState;
    use cu_core::{Error, Permission, Result};

    pub fn check(p: Permission) -> PermissionState {
        match p {
            Permission::Automation => PermissionState::Unknown,
            _ => PermissionState::Granted,
        }
    }
    pub fn check_post_events() -> PermissionState {
        PermissionState::Granted
    }
    pub fn request(p: Permission) -> PermissionState {
        check(p)
    }
    pub fn request_post_events() -> PermissionState {
        PermissionState::Granted
    }
    pub fn automation(bundle_id: &str, _ask: bool) -> PermissionState {
        let apps = crate::win::control::running_apps(false).unwrap_or_default();
        match apps.iter().find(|a| a.bundle_id.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(bundle_id)))
        {
            Some(a) => PermissionState::from_bool(crate::win::procs::can_drive(a.pid)),
            None => PermissionState::Unknown,
        }
    }
    pub fn open_url(_: &str) -> Result<()> {
        Err(Error::Unsupported(
            "Windows has no privacy setting for this; nothing needs granting (see permissions::help())"
                .into(),
        ))
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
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
    fn freshness_rules() {
        let s = Some(1);
        // Unchanged databases: long TTLs.
        assert!(still_fresh(true, Duration::from_secs(200), s, s));
        assert!(!still_fresh(true, Duration::from_secs(400), s, s));
        assert!(still_fresh(false, Duration::from_secs(30), s, s));
        assert!(!still_fresh(false, Duration::from_secs(90), s, s));
        // Changed databases: stale immediately.
        assert!(!still_fresh(true, Duration::ZERO, s, Some(2)));
        // No stamp: short TTLs.
        assert!(still_fresh(true, Duration::from_secs(5), None, None));
        assert!(!still_fresh(false, Duration::from_secs(2), None, s));
        assert!(!still_fresh(false, Duration::from_secs(2), s, None));
    }

    #[test]
    fn stamps_change_with_file_metadata() {
        let dir = std::env::temp_dir().join(format!("cu-apps-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.db");
        std::fs::write(&a, b"one").unwrap();
        let paths = || vec![a.clone(), dir.join("missing")];
        let s1 = stamp_files(paths()).unwrap();
        assert_eq!(stamp_files(paths()), Some(s1));
        std::fs::write(&a, b"three").unwrap();
        assert_ne!(stamp_files(paths()), Some(s1));
        assert_eq!(stamp_files(vec![dir.join("missing")]), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn caveats_depend_on_version() {
        let v14 = Some(crate::OsVersion { major: 14, minor: 5, patch: 0 });
        let v15 = Some(crate::OsVersion { major: 15, minor: 0, patch: 0 });
        let old = caveats_for(Permission::ScreenRecording, v14);
        let new = caveats_for(Permission::ScreenRecording, v15);
        assert_eq!(new.len(), old.len() + 1);
        assert!(new.iter().any(|c| c.contains("re-confirm")));
        assert!(!old.iter().any(|c| c.contains("re-confirm")));
        for p in [Permission::Accessibility, Permission::InputMonitoring, Permission::Automation] {
            assert!(caveats_for(p, None).len() >= 2);
        }
        for p in [
            Permission::ScreenRecording,
            Permission::Accessibility,
            Permission::InputMonitoring,
            Permission::Automation,
        ] {
            for c in caveats_for(p, v15) {
                assert!(!c.contains("  "), "whitespace run in caveat: {c:?}");
            }
        }
    }

    #[test]
    fn windows_caveats_and_limits() {
        for p in [Permission::ScreenRecording, Permission::Accessibility, Permission::Automation] {
            let c = windows_caveats(p);
            assert!(c.iter().any(|c| c.contains("User Interface Privilege Isolation")));
            assert!(c.iter().all(|c| !c.contains("  ")), "{c:?}");
        }
        assert_eq!(
            windows_caveats(Permission::Automation).len(),
            windows_caveats(Permission::Accessibility).len() + 1
        );
        let l = Limits {
            integrity: Some(IntegrityLevel::High),
            elevated: true,
            ui_access: false,
            secure_desktop: None,
        };
        let json = serde_json::to_value(l).unwrap();
        assert_eq!(json, serde_json::json!({"integrity": "high", "elevated": true, "ui_access": false}));
        assert!(!help().is_empty());
    }

    #[test]
    fn serializes_snake_case() {
        assert_eq!(serde_json::to_string(&PermissionState::NotDetermined).unwrap(), "\"not_determined\"");
    }
}
