//! Apps, activation, quitting and window control.
//!
//! **Running apps** are processes that own at least one Alt+Tab-style window (see
//! [`crate::winlogic::is_app_window`]), front to back by their frontmost window; with
//! `include_background`, every process that owns any top-level window. UWP apps hosted by
//! ApplicationFrameHost are attributed to the app process.
//!
//! **Foreground rules.** Windows only lets a process take the foreground in some situations
//! (it is the foreground process, it received the last input event, ...). [`focus_hwnd`] tries,
//! in order: a plain `SetForegroundWindow`; the same while attached to the foreground thread's
//! input queue (`AttachThreadInput`); and, only if both were refused, one zero-distance relative
//! mouse-move `SendInput` (moves nothing, but makes this process the one that received the last
//! input, which lifts the foreground lock) followed by `SetForegroundWindow`. Each step is
//! verified; failure is reported, never assumed away.

use std::time::{Duration, Instant};

use cu_core::{AppInfo, Error, Pid, Rect, Result, Size, WindowId};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, TerminateProcess, PROCESS_ACCESS_RIGHTS,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsZoomed,
    PostMessageW, SetForegroundWindow, SetWindowPos, ShowWindow, ShowWindowAsync, SWP_NOACTIVATE,
    SWP_NOOWNERZORDER, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE, WM_CLOSE,
};

use super::{dpi, last_error, procs, wins};
use crate::winlogic;
use crate::{QuitOptions, DEFAULT_WINDOW_CACHE_TTL};

/// Access needed to wait on a process and read its facts.
pub const WAIT_ACCESS: PROCESS_ACCESS_RIGHTS =
    PROCESS_ACCESS_RIGHTS(PROCESS_SYNCHRONIZE.0 | PROCESS_QUERY_LIMITED_INFORMATION.0);

fn app_info(pid: Pid, entries: &[&wins::Entry], front: Option<Pid>) -> AppInfo {
    let info = procs::info(pid);
    let first_app = entries.iter().find(|e| e.app_window).or(entries.first());
    let (name, bundle_id) = match first_app {
        Some(e) => (e.details.info.app_name.clone(), e.details.bundle_id.clone()),
        None => (
            info.as_ref().map_or_else(|| format!("pid {pid}"), |i| i.name.clone()),
            info.as_ref().and_then(|i| i.aumid.clone().or_else(|| i.path.clone())),
        ),
    };
    let app_windows: Vec<_> = entries.iter().filter(|e| e.app_window).collect();
    AppInfo {
        pid,
        name,
        bundle_id,
        path: info.as_ref().and_then(|i| i.path.clone()),
        active: front == Some(pid),
        hidden: !app_windows.is_empty() && app_windows.iter().all(|e| e.raw.minimized),
    }
}

/// Running apps (see the module docs), front to back.
pub fn running_apps(include_background: bool) -> Result<Vec<AppInfo>> {
    let list = wins::get(false, DEFAULT_WINDOW_CACHE_TTL);
    let front = wins::front_pid();
    let mut order: Vec<Pid> = Vec::new();
    for e in list.iter() {
        if (e.app_window || include_background) && !order.contains(&e.pid()) {
            order.push(e.pid());
        }
    }
    let apps: Vec<AppInfo> = order
        .iter()
        .map(|&pid| {
            let mine: Vec<&wins::Entry> = list.iter().filter(|e| e.pid() == pid).collect();
            app_info(pid, &mine, front)
        })
        .collect();
    if !include_background {
        super::monitor::Monitor::get().absorb_apps(&apps);
    }
    Ok(apps)
}

/// One running process as an app (it need not own a window).
pub fn app(pid: Pid) -> Result<AppInfo> {
    if !procs::is_alive(pid) {
        return Err(Error::NotFound(format!("no running app with pid {pid}")));
    }
    let list = wins::get(false, DEFAULT_WINDOW_CACHE_TTL);
    let mine: Vec<&wins::Entry> = list.iter().filter(|e| e.pid() == pid).collect();
    Ok(app_info(pid, &mine, wins::front_pid()))
}

/// The app owning the foreground window, built without enumerating windows.
pub fn frontmost_app() -> Result<AppInfo> {
    let h = wins::foreground()
        .ok_or_else(|| Error::NotFound("no foreground window (locked or secure desktop?)".into()))?;
    let pid = wins::owner_pid(h);
    if pid <= 0 {
        return Err(Error::NotFound("the foreground window has no owner process".into()));
    }
    let (name, bundle_id) = wins::app_identity_of(pid, h);
    Ok(AppInfo {
        pid,
        name,
        bundle_id,
        path: procs::info(pid).and_then(|i| i.path.clone()),
        active: true,
        hidden: false,
    })
}

/// The app's best window to bring forward: its frontmost visible app window, else its
/// frontmost minimized one.
fn main_window(pid: Pid) -> Result<HWND> {
    let list = wins::snapshot(false);
    let mine = || list.iter().filter(|e| e.pid() == pid && e.app_window);
    mine().find(|e| e.details.info.on_screen).or_else(|| mine().next()).map(wins::Entry::hwnd).ok_or_else(
        || {
            if procs::is_alive(pid) {
                Error::NotFound(format!("pid {pid} has no window to bring forward"))
            } else {
                Error::NotFound(format!("no running app with pid {pid}"))
            }
        },
    )
}

/// Bring an app's main window to the front.
pub fn activate(pid: Pid) -> Result<()> {
    focus_hwnd(main_window(pid)?)
}

/// Raise and focus one window.
pub fn focus_window(id: WindowId) -> Result<()> {
    let entry = wins::window(id)?;
    focus_hwnd(entry.hwnd())
}

fn is_foreground(h: HWND) -> bool {
    wins::foreground().is_some_and(|f| f == h)
}

fn became_foreground(h: HWND) -> bool {
    let deadline = Instant::now() + Duration::from_millis(100);
    loop {
        if is_foreground(h) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Restore if minimized, then make `h` the foreground window (see the module docs for the
/// steps taken against the foreground lock).
pub fn focus_hwnd(h: HWND) -> Result<()> {
    if !wins::is_window(h) {
        return Err(Error::NotFound(format!("window {}", h.0 as isize)));
    }
    // SAFETY (whole function): plain user32 calls on a window handle; a window destroyed in the
    // meantime makes them fail, which is reported.
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        if is_foreground(h) {
            return Ok(());
        }
        if SetForegroundWindow(h).as_bool() && became_foreground(h) {
            return Ok(());
        }
        // Attach to the foreground thread's input state, which lets us pass the foreground on.
        let fg = GetForegroundWindow();
        let fg_thread = if fg.0.is_null() { 0 } else { GetWindowThreadProcessId(fg, None) };
        let me = GetCurrentThreadId();
        if fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool() {
            let _ = BringWindowToTop(h);
            let ok = SetForegroundWindow(h).as_bool();
            let _ = AttachThreadInput(me, fg_thread, false);
            if ok && became_foreground(h) {
                return Ok(());
            }
        }
        // Last resort: a zero-distance relative mouse move makes us the last-input process.
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        if SetForegroundWindow(h).as_bool() && became_foreground(h) {
            return Ok(());
        }
    }
    let locked = super::sys::session().ok().and_then(|s| s.screen_locked) == Some(true);
    Err(Error::other(if locked {
        "cannot bring a window forward while the session is locked or the secure desktop is shown".to_string()
    } else {
        format!("Windows refused to bring window {} to the foreground (foreground lock)", h.0 as isize)
    }))
}

fn app_windows(pid: Pid) -> Vec<wins::Entry> {
    wins::snapshot(false).into_iter().filter(|e| e.pid() == pid && e.app_window).collect()
}

/// Minimize every app window of `pid` (the closest Windows has to hiding an app).
pub fn hide(pid: Pid) -> Result<()> {
    let ws = app_windows(pid);
    if ws.is_empty() {
        return Err(Error::NotFound(format!("pid {pid} has no window to hide")));
    }
    for e in ws.iter().filter(|e| !e.raw.minimized) {
        // SAFETY: plain call; asynchronous so a hung app cannot block us.
        let _ = unsafe { ShowWindowAsync(e.hwnd(), SW_MINIMIZE) };
    }
    wins::invalidate();
    Ok(())
}

/// Restore `pid`'s minimized app windows without activating them.
pub fn unhide(pid: Pid) -> Result<()> {
    let ws = app_windows(pid);
    if ws.is_empty() {
        return Err(Error::NotFound(format!("pid {pid} has no window to unhide")));
    }
    for e in ws.iter().filter(|e| e.raw.minimized) {
        // SAFETY: plain call; asynchronous.
        let _ = unsafe { ShowWindowAsync(e.hwnd(), SW_SHOWNOACTIVATE) };
    }
    wins::invalidate();
    Ok(())
}

fn wait_until(deadline: Instant, mut done: impl FnMut() -> bool) -> bool {
    let mut interval = Duration::from_millis(2);
    loop {
        if done() {
            return true;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(interval.min(left));
        interval = (interval * 2).min(Duration::from_millis(25));
    }
}

/// Grace period for the process to exit once all its windows are gone.
const EXIT_GRACE: Duration = Duration::from_secs(1);

/// Ask an app to quit by posting `WM_CLOSE` to its windows, then wait. It counts as quit when
/// the process exits, or when all its windows are gone and it keeps running windowless (tray
/// apps, suspended UWP apps) for [`EXIT_GRACE`]. With `force`, an app still running after the
/// timeout is terminated (`TerminateProcess`; unsaved work is lost).
pub fn quit(pid: Pid, opts: &QuitOptions) -> Result<()> {
    if !procs::is_alive(pid) {
        return Err(Error::NotFound(format!("no running app with pid {pid}")));
    }
    // Never the desktop or taskbar: closing those asks the user to shut Windows down.
    let shell = |e: &wins::Entry| {
        winlogic::is_desktop_class(&e.raw.class) || winlogic::is_taskbar_class(&e.raw.class)
    };
    let all: Vec<wins::Entry> =
        wins::snapshot(false).into_iter().filter(|e| e.pid() == pid && !shell(e)).collect();
    let pick =
        |f: &dyn Fn(&wins::Entry) -> bool| -> Vec<&wins::Entry> { all.iter().filter(|e| f(e)).collect() };
    let mut targets = pick(&|e| e.app_window);
    if targets.is_empty() {
        targets = pick(&|e| e.raw.visible);
    }
    if targets.is_empty() {
        targets = all.iter().collect();
    }
    let mut posted = 0;
    let mut denied = false;
    for e in &targets {
        // SAFETY: plain call; posting never blocks on the target.
        match unsafe { PostMessageW(Some(e.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0)) } {
            Ok(()) => posted += 1,
            Err(err) if err.code().0 as u32 == 0x8007_0005 => denied = true,
            Err(_) => {}
        }
    }
    wins::invalidate();
    if posted == 0 && denied && !opts.force {
        return Err(Error::PermissionDenied(cu_core::Permission::Accessibility));
    }
    let deadline = Instant::now() + opts.timeout;
    let mut windowless_since: Option<Instant> = None;
    let quit = wait_until(deadline, || {
        if !procs::is_alive(pid) {
            return true;
        }
        if posted > 0 && !wins::pid_has_any_visible_window(pid) {
            let since = *windowless_since.get_or_insert_with(Instant::now);
            return since.elapsed() >= EXIT_GRACE;
        }
        windowless_since = None;
        false
    });
    if quit {
        return Ok(());
    }
    if opts.force {
        let h = procs::open(pid, PROCESS_ACCESS_RIGHTS(PROCESS_TERMINATE.0 | PROCESS_SYNCHRONIZE.0))
            .ok_or_else(|| last_error(&format!("opening pid {pid} to terminate it")))?;
        // SAFETY: valid handle with PROCESS_TERMINATE access.
        unsafe { TerminateProcess(h.0, 1) }
            .map_err(|e| super::com_error(&e, &format!("terminating pid {pid}")))?;
        if wait_until(Instant::now() + Duration::from_secs(2), || !procs::is_alive(pid)) {
            return Ok(());
        }
        return Err(Error::Timeout(opts.timeout, format!("pid {pid} survived termination")));
    }
    if posted == 0 {
        return Err(Error::other(format!("pid {pid} has no window to close; quit it with force")));
    }
    Err(Error::Timeout(opts.timeout, format!("pid {pid} did not quit (it may be showing a dialog)")))
}

fn ensure_responsive(h: HWND) -> Result<()> {
    // SAFETY: plain query.
    if unsafe { IsHungAppWindow(h) }.as_bool() {
        return Err(Error::other(format!("window {} is not responding", h.0 as isize)));
    }
    Ok(())
}

/// Set a window's visible frame (global logical points), restoring it first if it is
/// minimized or maximized. The invisible resize borders Windows adds around most windows are
/// accounted for, so the visible frame lands exactly on `frame`. Moving onto a monitor with a
/// different scale makes per-monitor-aware apps rescale themselves afterwards.
pub fn set_frame(id: WindowId, frame: Rect) -> Result<()> {
    if frame.width <= 0.0 || frame.height <= 0.0 {
        return Err(Error::InvalidArgument(format!("window frame must have a positive size: {frame:?}")));
    }
    let h = wins::window(id)?.hwnd();
    ensure_responsive(h)?;
    dpi::ensure();
    // SAFETY: plain user32 calls on a live window.
    unsafe {
        if IsIconic(h).as_bool() || IsZoomed(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
    }
    let outer = wins::window_rect_phys(h).ok_or_else(|| last_error("reading the window rect"))?;
    let visible = wins::frame_phys(h).unwrap_or(outer);
    let (ml, mt) = (visible.left - outer.left, visible.top - outer.top);
    let (mr, mb) = (outer.right - visible.right, outer.bottom - visible.bottom);
    let t = dpi::to_physical_rect(&frame);
    // SAFETY: plain call on a live window.
    unsafe {
        SetWindowPos(
            h,
            None,
            t.left - ml,
            t.top - mt,
            t.width() + ml + mr,
            t.height() + mt + mb,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )
    }
    .map_err(|e| super::com_error(&e, "moving the window"))?;
    wins::invalidate();
    Ok(())
}

/// Move a window's top-left corner, keeping its size.
pub fn move_to(id: WindowId, to: cu_core::Point) -> Result<()> {
    let b = wins::window(id)?.details.info.bounds;
    set_frame(id, Rect::new(to.x, to.y, b.width, b.height))
}

/// Resize a window, keeping its top-left corner.
pub fn resize(id: WindowId, size: Size) -> Result<()> {
    let b = wins::window(id)?.details.info.bounds;
    set_frame(id, Rect::new(b.x, b.y, size.width, size.height))
}

/// Minimize or restore a window.
pub fn set_minimized(id: WindowId, minimized: bool) -> Result<()> {
    let h = wins::window(id)?.hwnd();
    // SAFETY: plain call; asynchronous so a hung app cannot block us.
    let _ = unsafe { ShowWindowAsync(h, if minimized { SW_MINIMIZE } else { SW_RESTORE }) };
    wins::invalidate();
    Ok(())
}

/// Windows has no app-independent full-screen mode: `true` maximizes, `false` restores a
/// maximized window.
pub fn set_fullscreen(id: WindowId, fullscreen: bool) -> Result<()> {
    let h = wins::window(id)?.hwnd();
    // SAFETY: plain calls; asynchronous.
    unsafe {
        if fullscreen {
            let _ = ShowWindowAsync(h, SW_MAXIMIZE);
        } else if IsZoomed(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
    }
    wins::invalidate();
    Ok(())
}

/// Maximized, or covering a whole monitor (borderless full screen as games and F11 browsers
/// do).
pub fn is_fullscreen(id: WindowId) -> Result<Option<bool>> {
    let e = wins::window(id)?;
    // SAFETY: plain query.
    let zoomed = unsafe { IsZoomed(e.hwnd()) }.as_bool();
    let displays = dpi::display_bounds();
    let covers = displays.iter().any(|d| crate::window::covers_display(&e.details.info.bounds, d));
    Ok(Some(zoomed || covers))
}

/// The window's title (Windows needs no permission for it).
pub fn title(id: WindowId) -> Result<Option<String>> {
    let e = wins::window(id)?;
    Ok(Some(e.details.info.title).filter(|t| !t.is_empty()))
}
