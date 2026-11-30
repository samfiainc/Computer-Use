//! [`Apps`] on Windows: the same API as on macOS, backed by [`crate::win`].
//!
//! Differences worth knowing:
//! * `bundle_id` is the AppUserModelID when the app has one (packaged apps, and apps that set
//!   one on their windows), else the executable path.
//! * "Hidden" means every app window is minimized; [`Apps::hide`] minimizes them,
//!   [`Apps::unhide`] restores them without activating.
//! * [`Apps::set_fullscreen`] maximizes / restores (Windows has no app-independent full-screen
//!   mode); [`Apps::is_fullscreen`] is "maximized or covering a whole monitor".
//! * No permission is needed for any of it; the real limit is UIPI — windows of elevated apps
//!   cannot be driven from a non-elevated process (see [`crate::permissions::limits`]).

use std::time::Duration;

use cu_core::{AppControl, AppInfo, Error, Pid, Point, Rect, Result, Size, WindowId, WindowInfo};

use crate::occlusion::{self, OcclusionOptions, Visibility};
use crate::win::{control, dpi, monitor::Monitor, shell, wins};
use crate::window::{self, WindowDetails, WindowQuery};
use crate::winlogic::DESKTOP_LAYER;
use crate::{AppLocation, Apps, FrontmostListener, LaunchOptions, QuitOptions};

fn accepts(query: &WindowQuery, e: &wins::Entry) -> bool {
    let i = &e.details.info;
    !(query.exclude_desktop && i.layer == DESKTOP_LAYER)
        && query.accepts(i.pid, i.layer, i.on_screen, Some(e.details.alpha), &i.bounds)
}

impl Apps {
    /// Running apps: processes with an app (Alt+Tab) window, plus every process owning any
    /// top-level window when `include_background` is set. `active` is the foreground app.
    pub fn running_apps_with(&self, include_background: bool) -> Result<Vec<AppInfo>> {
        control::running_apps(include_background)
    }

    /// One running app by pid.
    pub fn app(&self, pid: Pid) -> Result<AppInfo> {
        control::app(pid)
    }

    /// The frontmost app's pid (owner of the foreground window).
    pub fn frontmost_pid(&self) -> Result<Pid> {
        wins::front_pid().ok_or_else(|| Error::NotFound("no frontmost app".into()))
    }

    /// Run `listener` on the monitor thread every time another app becomes frontmost.
    pub fn on_frontmost_change(&self, listener: FrontmostListener) {
        Monitor::get().add_listener(listener);
    }

    /// Counter bumped on every observed frontmost change.
    pub fn frontmost_generation(&self) -> u64 {
        Monitor::get().generation()
    }

    /// Whether the foreground WinEvent hook is installed.
    pub fn notifications_live(&self) -> bool {
        Monitor::get().is_live()
    }

    /// Windows matching `query`, front to back, from the window-list cache when fresh.
    pub fn windows_with(&self, query: &WindowQuery) -> Result<Vec<WindowInfo>> {
        let list = wins::get(query.on_screen_only, self.window_ttl);
        Ok(list.iter().filter(|e| accepts(query, e)).map(|e| e.details.info.clone()).collect())
    }

    /// Like [`windows_with`](Self::windows_with) with alpha, capture-exclusion state
    /// (`SetWindowDisplayAffinity`), bundle id and virtual-desktop membership.
    pub fn window_details(&self, query: &WindowQuery) -> Result<Vec<WindowDetails>> {
        let list = wins::get(query.on_screen_only, self.window_ttl);
        Ok(list.iter().filter(|e| accepts(query, e)).map(|e| e.details.clone()).collect())
    }

    /// Drop the cached window list.
    pub fn invalidate_window_cache(&self) {
        wins::invalidate();
    }

    /// Which parts of a window are visible, given the on-screen windows in front of it.
    pub fn visibility(&self, id: WindowId, options: &OcclusionOptions) -> Result<Visibility> {
        let list = wins::get(true, self.window_ttl);
        let details: Vec<WindowDetails> = list.iter().map(|e| e.details.clone()).collect();
        let displays = dpi::display_bounds();
        if let Some(v) = occlusion::visibility(&details, id, &displays, options) {
            return Ok(v);
        }
        let w = self.window(id)?;
        occlusion::visibility(&[WindowDetails::from_info(w)], id, &displays, options)
            .ok_or_else(|| Error::NotFound(format!("window {}", id.0)))
    }

    /// The window a click at `point` would reach: the OS's own hit test (`WindowFromPoint`,
    /// which knows about click-through windows) when it lands on a listed window, else the
    /// z-order heuristic of [`occlusion::window_at_point`].
    pub fn window_details_at_point(&self, point: Point) -> Result<Option<WindowDetails>> {
        let list = wins::get(true, self.window_ttl);
        if let Some(h) = wins::window_from_point(point) {
            if let Some(e) = list.iter().find(|e| e.hwnd() == h) {
                return Ok(Some(e.details.clone()));
            }
        }
        let details: Vec<WindowDetails> = list.iter().map(|e| e.details.clone()).collect();
        Ok(occlusion::window_at_point(&details, point, &dpi::display_bounds()).cloned())
    }

    /// Report this process's exit as [`crate::Change::ProcessExited`] the moment it happens.
    pub fn watch_process(&self, pid: Pid) -> Result<()> {
        Monitor::get().watch_process(pid)
    }

    /// How often the monitor thread polls while someone is interested (default 100 ms).
    pub fn set_poll_interval(&self, every: Duration) {
        Monitor::get().set_poll_interval(every)
    }

    /// The current poll interval.
    pub fn poll_interval(&self) -> Duration {
        Monitor::get().poll_interval()
    }

    /// One window by id (its `HWND`), on screen or not.
    pub fn window(&self, id: WindowId) -> Result<WindowInfo> {
        wins::window(id).map(|e| e.details.info)
    }

    /// On-screen normal windows of one app, front to back.
    pub fn windows_for_app(&self, pid: Pid) -> Result<Vec<WindowInfo>> {
        self.windows_with(&WindowQuery { pid: Some(pid), ..WindowQuery::app_windows() })
    }

    /// The window a click at `point` would most likely reach.
    pub fn window_at_point(&self, point: Point) -> Result<Option<WindowInfo>> {
        Ok(self.window_details_at_point(point)?.map(|d| d.info))
    }

    /// The foreground window when it is a normal app window, else the front normal window of
    /// the frontmost app (falling back to the front normal window).
    pub fn frontmost_window(&self) -> Result<Option<WindowInfo>> {
        let ws = self.windows_with(&WindowQuery::app_windows())?;
        if let Some(fg) = wins::foreground() {
            if let Some(w) = ws.iter().find(|w| crate::win::hwnd(w.id) == fg) {
                return Ok(Some(w.clone()));
            }
        }
        Ok(window::frontmost_window(&ws, self.frontmost_pid().ok()).cloned())
    }

    /// Resolve a name, executable name, path or AppUserModelID without launching anything.
    pub fn resolve(&self, app: &str) -> Result<AppLocation> {
        shell::resolve(app)
    }

    /// Launch an app (or activate it if running and `new_instance` is false) and wait until it
    /// is ready. Returns its pid.
    pub fn launch_with(&self, app: &str, options: &LaunchOptions) -> Result<Pid> {
        shell::launch(app, options)
    }

    /// Minimize every app window of `pid`.
    pub fn hide(&self, pid: Pid) -> Result<()> {
        control::hide(pid)
    }

    /// Restore `pid`'s minimized app windows without activating them.
    pub fn unhide(&self, pid: Pid) -> Result<()> {
        control::unhide(pid)
    }

    /// Close an app's windows (`WM_CLOSE`) and wait for it to quit; optionally terminate it
    /// after the timeout.
    pub fn quit_with(&self, pid: Pid, options: &QuitOptions) -> Result<()> {
        control::quit(pid, options)
    }

    /// Open a URL or file with its default app, or with `app`.
    pub fn open_with(&self, target: &str, app: Option<&str>) -> Result<()> {
        shell::open(target, app)
    }

    /// Move a window's top-left corner.
    pub fn move_window(&self, id: WindowId, to: Point) -> Result<()> {
        control::move_to(id, to)
    }

    /// Resize a window keeping its top-left corner.
    pub fn resize_window(&self, id: WindowId, size: Size) -> Result<()> {
        control::resize(id, size)
    }

    /// Set a window's visible frame in global points.
    pub fn set_window_frame(&self, id: WindowId, frame: Rect) -> Result<()> {
        control::set_frame(id, frame)
    }

    /// Minimize (`true`) or restore (`false`) a window.
    pub fn minimize_window(&self, id: WindowId, minimized: bool) -> Result<()> {
        control::set_minimized(id, minimized)
    }

    /// Maximize (`true`) or restore (`false`) a window.
    pub fn set_fullscreen(&self, id: WindowId, fullscreen: bool) -> Result<()> {
        control::set_fullscreen(id, fullscreen)
    }

    /// Whether a window is maximized or covers a whole monitor.
    pub fn is_fullscreen(&self, id: WindowId) -> Result<Option<bool>> {
        control::is_fullscreen(id)
    }

    /// A window's title (no permission needed on Windows).
    pub fn window_title_ax(&self, id: WindowId) -> Result<Option<String>> {
        control::title(id)
    }
}

impl AppControl for Apps {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        self.running_apps_with(false)
    }

    /// The foreground window's app, from cached process facts (no window enumeration).
    fn frontmost_app(&self) -> Result<AppInfo> {
        control::frontmost_app()
    }

    /// On-screen windows of every layer, front to back ([`WindowQuery::default`]).
    fn windows(&self) -> Result<Vec<WindowInfo>> {
        self.windows_with(&WindowQuery::default())
    }

    fn launch(&self, app: &str) -> Result<Pid> {
        self.launch_with(app, &self.launch)
    }

    fn activate(&self, pid: Pid) -> Result<()> {
        control::activate(pid)
    }

    /// Graceful quit using the controller's [`QuitOptions`].
    fn quit(&self, pid: Pid) -> Result<()> {
        self.quit_with(pid, &self.quit)
    }

    /// Restore if minimized and bring the window to the foreground.
    fn focus_window(&self, id: WindowId) -> Result<()> {
        control::focus_window(id)
    }

    fn open(&self, target: &str) -> Result<()> {
        self.open_with(target, None)
    }

    fn hide(&self, pid: Pid) -> Result<()> {
        Apps::hide(self, pid)
    }

    fn unhide(&self, pid: Pid) -> Result<()> {
        Apps::unhide(self, pid)
    }
}
