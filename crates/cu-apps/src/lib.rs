//! macOS app, window, display and permission management.
//!
//! [`Apps`] implements [`cu_core::AppControl`] and adds richer, option-taking variants:
//!
//! * **Apps** — [`Apps::running_apps_with`], [`Apps::frontmost_app`] (a memory read once
//!   workspace notifications flow, otherwise a ~µs LaunchServices query), [`Apps::app`].
//! * **Windows** — [`Apps::windows_with`] over `CGWindowListCopyWindowInfo` with cheap
//!   pre-filters ([`WindowQuery`]), plus [`Apps::windows_for_app`], [`Apps::window_at_point`],
//!   [`Apps::frontmost_window`], [`Apps::window`]. Titles of other apps' windows need Screen
//!   Recording; without it they are empty strings.
//! * **Lifecycle** — [`Apps::launch_with`] (by bundle id, name or path, waiting until ready),
//!   [`Apps::activate`], [`Apps::hide`], [`Apps::unhide`], [`Apps::quit_with`],
//!   [`Apps::open_with`], [`Apps::resolve`].
//! * **Window control** (Accessibility) — [`Apps::focus_window`], [`Apps::move_window`],
//!   [`Apps::resize_window`], [`Apps::set_window_frame`], [`Apps::minimize_window`],
//!   [`Apps::set_fullscreen`].
//! * [`permissions`] — check / request TCC permissions and open System Settings panes.
//! * [`system`] — OS version, displays, dark mode, locale.
//!
//! All coordinates are global logical points, origin top-left of the main display. On other
//! platforms everything compiles and returns [`Error::Unsupported`].

use std::sync::Arc;
use std::time::Duration;

use cu_core::{AppControl, AppInfo, Error, Pid, Point, Rect, Result, Size, WindowId, WindowInfo};
use serde::{Deserialize, Serialize};

pub mod changes;
pub mod occlusion;
pub mod permissions;
pub mod resolve;
pub mod system;
pub mod window;

#[cfg(target_os = "macos")]
mod mac;

pub use changes::{Change, ChangeEvent, ChangeMask, ChangeSource, InterestGuard, Subscription};
pub use occlusion::{HitClass, OcclusionOptions, Visibility};
pub use permissions::{PermissionState, PermissionStatus};
pub use system::{OsVersion, SystemInfo};
pub use window::{SharingState, WindowDetails, WindowQuery};

/// When [`Apps::launch_with`] considers an app ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitFor {
    /// As soon as LaunchServices reports a pid.
    Launched,
    /// The app has finished launching (or already shows a window).
    FinishedLaunching,
    /// The app shows at least one on-screen window. Never satisfied by windowless or hidden
    /// apps, so prefer `FinishedLaunching` for those.
    Window,
}

/// Options for [`Apps::launch_with`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaunchOptions {
    /// Bring the app to the front (default `true`).
    pub activate: bool,
    /// Launch hidden (default `false`).
    pub hide: bool,
    /// Start another instance even if one is running (default `false`).
    pub new_instance: bool,
    /// Command-line arguments (only used when a new process is started).
    pub args: Vec<String>,
    /// Extra environment variables (only used when a new process is started).
    pub env: Vec<(String, String)>,
    /// Readiness condition (default [`WaitFor::FinishedLaunching`]).
    pub wait: WaitFor,
    /// Overall deadline for launching and becoming ready (default 15 s).
    pub timeout: Duration,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            activate: true,
            hide: false,
            new_instance: false,
            args: Vec::new(),
            env: Vec::new(),
            wait: WaitFor::FinishedLaunching,
            timeout: Duration::from_secs(15),
        }
    }
}

/// Options for [`Apps::quit_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuitOptions {
    /// How long to wait for a graceful quit (default 5 s).
    pub timeout: Duration,
    /// Force-quit if the app is still running after `timeout` (default `false`; unsaved work
    /// is lost).
    pub force: bool,
}

impl Default for QuitOptions {
    fn default() -> Self {
        Self { timeout: Duration::from_secs(5), force: false }
    }
}

/// An app resolved from a bundle id, name or path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppLocation {
    /// Display name.
    pub name: String,
    /// Path of the `.app` bundle.
    pub path: String,
    /// Bundle identifier, when known without reading the bundle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    /// Pid of a running instance, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<Pid>,
}

/// A callback invoked with the new frontmost app.
pub type FrontmostListener = Arc<dyn Fn(&AppInfo) + Send + Sync>;

/// App, window and permission control for macOS. Cheap to create and clone; all state is
/// process-wide. Safe to use from any thread.
#[derive(Debug, Clone, Default)]
pub struct Apps {
    launch: LaunchOptions,
    quit: QuitOptions,
}

impl Apps {
    /// Create a controller and install the frontmost-app observers (once per process).
    pub fn new() -> Self {
        #[cfg(target_os = "macos")]
        mac::watcher::Watcher::get();
        Self::default()
    }

    /// Options used by [`AppControl::launch`].
    pub fn with_launch_options(mut self, options: LaunchOptions) -> Self {
        self.launch = options;
        self
    }

    /// Options used by [`AppControl::quit`].
    pub fn with_quit_options(mut self, options: QuitOptions) -> Self {
        self.quit = options;
        self
    }

    /// Pay one-time setup costs (the LaunchServices connection, ~tens of ms) now rather than on
    /// the first real call.
    pub fn warm_up(&self) {
        let _ = self.frontmost_app();
    }
}

#[cfg(target_os = "macos")]
impl Apps {
    /// Running apps: regular (Dock) apps, plus accessory and background-only apps when
    /// `include_background` is set. `active` is computed from a fresh frontmost query.
    pub fn running_apps_with(&self, include_background: bool) -> Result<Vec<AppInfo>> {
        Ok(mac::workspace::running_apps(include_background))
    }

    /// One running app by pid.
    pub fn app(&self, pid: Pid) -> Result<AppInfo> {
        mac::workspace::app_info_for_pid(pid, mac::workspace::front_pid())
    }

    /// The frontmost app's pid, without building an [`AppInfo`].
    pub fn frontmost_pid(&self) -> Result<Pid> {
        if let Some(app) = mac::watcher::Watcher::get().live_front() {
            return Ok(app.pid);
        }
        mac::workspace::front_pid().ok_or_else(|| Error::NotFound("no frontmost app".into()))
    }

    /// Run `listener` (on the main thread) every time another app becomes frontmost. Only fires
    /// while the main run loop runs.
    pub fn on_frontmost_change(&self, listener: FrontmostListener) {
        mac::watcher::Watcher::get().add_listener(listener);
    }

    /// Counter bumped on every observed frontmost change; compare two reads to detect a switch
    /// without copying an [`AppInfo`]. Stays at 0 without a running main run loop.
    pub fn frontmost_generation(&self) -> u64 {
        mac::watcher::Watcher::get().generation()
    }

    /// Whether workspace notifications are arriving, i.e. [`AppControl::frontmost_app`] is
    /// being served from memory.
    pub fn notifications_live(&self) -> bool {
        mac::watcher::Watcher::get().is_live()
    }

    /// Windows matching `query`, front to back.
    pub fn windows_with(&self, query: &WindowQuery) -> Result<Vec<WindowInfo>> {
        mac::cg::windows(query)
    }

    /// One window by id, on screen or not.
    pub fn window(&self, id: WindowId) -> Result<WindowInfo> {
        mac::cg::window(id)
    }

    /// On-screen normal windows of one app, front to back.
    pub fn windows_for_app(&self, pid: Pid) -> Result<Vec<WindowInfo>> {
        self.windows_with(&WindowQuery { pid: Some(pid), ..WindowQuery::app_windows() })
    }

    /// The topmost visible window under a point (menu bar and status items included; desktop,
    /// cursor and system overlays excluded).
    pub fn window_at_point(&self, point: Point) -> Result<Option<WindowInfo>> {
        let q = WindowQuery {
            include_transparent: false,
            layers: Some((window::NORMAL_LAYER, window::STATUS_LAYER)),
            ..WindowQuery::default()
        };
        let ws = self.windows_with(&q)?;
        Ok(window::window_at(&ws, point).cloned())
    }

    /// The front window of the frontmost app (falling back to the front normal window).
    pub fn frontmost_window(&self) -> Result<Option<WindowInfo>> {
        let ws = self.windows_with(&WindowQuery::app_windows())?;
        Ok(window::frontmost_window(&ws, self.frontmost_pid().ok()).cloned())
    }

    /// Resolve a bundle id, app name (fuzzy) or `.app` path without launching anything.
    pub fn resolve(&self, app: &str) -> Result<AppLocation> {
        mac::workspace::resolve(app)
    }

    /// Launch an app (or activate it if already running and `new_instance` is false) and wait
    /// until it is ready. Returns its pid.
    pub fn launch_with(&self, app: &str, options: &LaunchOptions) -> Result<Pid> {
        mac::workspace::launch(app, options)
    }

    /// Hide an app (like ⌘H).
    pub fn hide(&self, pid: Pid) -> Result<()> {
        mac::workspace::hide(pid)
    }

    /// Unhide a hidden app without activating it.
    pub fn unhide(&self, pid: Pid) -> Result<()> {
        mac::workspace::unhide(pid)
    }

    /// Ask an app to quit and wait for it to exit; optionally force-quit after the timeout.
    pub fn quit_with(&self, pid: Pid, options: &QuitOptions) -> Result<()> {
        mac::workspace::quit(pid, options)
    }

    /// Open a URL or file with its default app, or with `app` (bundle id, name or path). Waits
    /// up to 10 s for LaunchServices to confirm.
    pub fn open_with(&self, target: &str, app: Option<&str>) -> Result<()> {
        mac::workspace::open(target, app, Duration::from_secs(10))
    }

    /// Move a window's top-left corner (Accessibility).
    pub fn move_window(&self, id: WindowId, to: Point) -> Result<()> {
        mac::ax::move_to(&self.window(id)?, to)
    }

    /// Resize a window keeping its top-left corner (Accessibility).
    pub fn resize_window(&self, id: WindowId, size: Size) -> Result<()> {
        mac::ax::resize(&self.window(id)?, size)
    }

    /// Set a window's frame in global points (Accessibility).
    pub fn set_window_frame(&self, id: WindowId, frame: Rect) -> Result<()> {
        mac::ax::set_frame(&self.window(id)?, frame)
    }

    /// Minimize (`true`) or restore (`false`) a window (Accessibility).
    pub fn minimize_window(&self, id: WindowId, minimized: bool) -> Result<()> {
        mac::ax::set_minimized(&self.window(id)?, minimized)
    }

    /// Enter or leave native full screen (Accessibility).
    pub fn set_fullscreen(&self, id: WindowId, fullscreen: bool) -> Result<()> {
        mac::ax::set_fullscreen(&self.window(id)?, fullscreen)
    }

    /// Whether a window is in native full screen (Accessibility); `None` if the app doesn't say.
    pub fn is_fullscreen(&self, id: WindowId) -> Result<Option<bool>> {
        mac::ax::is_fullscreen(&self.window(id)?)
    }

    /// A window's title via Accessibility — works without Screen Recording, which the window
    /// list needs for other apps' titles.
    pub fn window_title_ax(&self, id: WindowId) -> Result<Option<String>> {
        mac::ax::title(&self.window(id)?)
    }
}

#[cfg(target_os = "macos")]
impl AppControl for Apps {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        self.running_apps_with(false)
    }

    /// A memory read once workspace notifications flow; otherwise a ~1.5 µs LaunchServices
    /// query plus a cached [`AppInfo`] when the frontmost app has not changed.
    fn frontmost_app(&self) -> Result<AppInfo> {
        let watcher = mac::watcher::Watcher::get();
        if let Some(app) = watcher.live_front() {
            return Ok(app);
        }
        let pid = mac::workspace::front_pid().ok_or_else(|| Error::NotFound("no frontmost app".into()))?;
        if let Some(app) = watcher.cached(pid) {
            return Ok(app);
        }
        let mut app = mac::workspace::app_info_for_pid(pid, Some(pid))?;
        app.hidden = false;
        watcher.store(app.clone());
        Ok(app)
    }

    /// On-screen windows of every layer, front to back ([`WindowQuery::default`]).
    fn windows(&self) -> Result<Vec<WindowInfo>> {
        self.windows_with(&WindowQuery::default())
    }

    fn launch(&self, app: &str) -> Result<Pid> {
        self.launch_with(app, &self.launch)
    }

    fn activate(&self, pid: Pid) -> Result<()> {
        mac::workspace::activate(pid)
    }

    /// Graceful quit using the controller's [`QuitOptions`].
    fn quit(&self, pid: Pid) -> Result<()> {
        self.quit_with(pid, &self.quit)
    }

    /// Unminimize if needed, bring the app forward, raise the window and make it main (needs
    /// Accessibility). Windows on other Spaces cannot be reached.
    fn focus_window(&self, id: WindowId) -> Result<()> {
        let win = self.window(id)?;
        // Check first so a missing permission has no side effects.
        permissions::require(cu_core::Permission::Accessibility)?;
        let _ = mac::workspace::activate(win.pid);
        mac::ax::focus(&win)
    }

    fn open(&self, target: &str) -> Result<()> {
        self.open_with(target, None)
    }

    /// Hide an app (like ⌘H); same as [`Apps::hide`].
    fn hide(&self, pid: Pid) -> Result<()> {
        Apps::hide(self, pid)
    }

    /// Unhide an app without activating it; same as [`Apps::unhide`].
    fn unhide(&self, pid: Pid) -> Result<()> {
        Apps::unhide(self, pid)
    }
}

#[cfg(not(target_os = "macos"))]
fn unsupported<T>() -> Result<T> {
    Err(Error::Unsupported("app and window control is only implemented on macOS".into()))
}

#[cfg(not(target_os = "macos"))]
#[allow(unused_variables)]
impl Apps {
    pub fn running_apps_with(&self, include_background: bool) -> Result<Vec<AppInfo>> {
        unsupported()
    }
    pub fn app(&self, pid: Pid) -> Result<AppInfo> {
        unsupported()
    }
    pub fn frontmost_pid(&self) -> Result<Pid> {
        unsupported()
    }
    pub fn on_frontmost_change(&self, listener: FrontmostListener) {}
    pub fn frontmost_generation(&self) -> u64 {
        0
    }
    pub fn notifications_live(&self) -> bool {
        false
    }
    pub fn windows_with(&self, query: &WindowQuery) -> Result<Vec<WindowInfo>> {
        unsupported()
    }
    pub fn window(&self, id: WindowId) -> Result<WindowInfo> {
        unsupported()
    }
    pub fn windows_for_app(&self, pid: Pid) -> Result<Vec<WindowInfo>> {
        unsupported()
    }
    pub fn window_at_point(&self, point: Point) -> Result<Option<WindowInfo>> {
        unsupported()
    }
    pub fn frontmost_window(&self) -> Result<Option<WindowInfo>> {
        unsupported()
    }
    pub fn resolve(&self, app: &str) -> Result<AppLocation> {
        unsupported()
    }
    pub fn launch_with(&self, app: &str, options: &LaunchOptions) -> Result<Pid> {
        unsupported()
    }
    pub fn hide(&self, pid: Pid) -> Result<()> {
        unsupported()
    }
    pub fn unhide(&self, pid: Pid) -> Result<()> {
        unsupported()
    }
    pub fn quit_with(&self, pid: Pid, options: &QuitOptions) -> Result<()> {
        unsupported()
    }
    pub fn open_with(&self, target: &str, app: Option<&str>) -> Result<()> {
        unsupported()
    }
    pub fn move_window(&self, id: WindowId, to: Point) -> Result<()> {
        unsupported()
    }
    pub fn resize_window(&self, id: WindowId, size: Size) -> Result<()> {
        unsupported()
    }
    pub fn set_window_frame(&self, id: WindowId, frame: Rect) -> Result<()> {
        unsupported()
    }
    pub fn minimize_window(&self, id: WindowId, minimized: bool) -> Result<()> {
        unsupported()
    }
    pub fn set_fullscreen(&self, id: WindowId, fullscreen: bool) -> Result<()> {
        unsupported()
    }
    pub fn is_fullscreen(&self, id: WindowId) -> Result<Option<bool>> {
        unsupported()
    }
    pub fn window_title_ax(&self, id: WindowId) -> Result<Option<String>> {
        unsupported()
    }
}

#[cfg(not(target_os = "macos"))]
#[allow(unused_variables)]
impl AppControl for Apps {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        unsupported()
    }
    fn frontmost_app(&self) -> Result<AppInfo> {
        unsupported()
    }
    fn windows(&self) -> Result<Vec<WindowInfo>> {
        unsupported()
    }
    fn launch(&self, app: &str) -> Result<Pid> {
        unsupported()
    }
    fn activate(&self, pid: Pid) -> Result<()> {
        unsupported()
    }
    fn quit(&self, pid: Pid) -> Result<()> {
        unsupported()
    }
    fn focus_window(&self, id: WindowId) -> Result<()> {
        unsupported()
    }
    fn open(&self, target: &str) -> Result<()> {
        unsupported()
    }
    fn hide(&self, pid: Pid) -> Result<()> {
        unsupported()
    }
    fn unhide(&self, pid: Pid) -> Result<()> {
        unsupported()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_have_sensible_defaults() {
        let l = LaunchOptions::default();
        assert!(l.activate && !l.hide && !l.new_instance);
        assert_eq!(l.wait, WaitFor::FinishedLaunching);
        let q = QuitOptions::default();
        assert!(!q.force && q.timeout >= Duration::from_secs(1));
        let json = serde_json::to_string(&WaitFor::FinishedLaunching).unwrap();
        assert_eq!(json, "\"finished_launching\"");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn everything_is_unsupported_off_macos() {
        let a = Apps::new();
        assert!(matches!(a.running_apps(), Err(Error::Unsupported(_))));
        assert!(matches!(a.windows(), Err(Error::Unsupported(_))));
        assert!(matches!(a.launch("Safari"), Err(Error::Unsupported(_))));
        assert!(matches!(system::os_version(), Err(Error::Unsupported(_))));
        assert_eq!(permissions::check(cu_core::Permission::Accessibility), PermissionState::Unknown);
    }
}
