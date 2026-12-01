//! Win32 helpers outside UI Automation: DPI awareness and monitors, processes, windows.

use std::sync::Once;

use ::windows::core::{BOOL, PWSTR};
use ::windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use ::windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use ::windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use ::windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetDesktopWindow, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsWindow, GWL_EXSTYLE, GWL_STYLE, GW_OWNER,
};
use cu_core::{Pid, Point, Rect};

use crate::uia::Monitor;

/// Make the process per-monitor-DPI-aware (v2) once, so every geometry this crate reads is in
/// physical pixels. "Already set" failures are ignored: whoever set it first wins.
pub fn ensure_dpi_awareness() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain Win32 call without pointer arguments.
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    });
}

unsafe extern "system" fn collect_monitor(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut Vec<Monitor>` passed to `EnumDisplayMonitors` below, alive
    // and exclusively ours for the duration of the enumeration.
    let out = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `info` is a properly sized MONITORINFO.
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let (mut dx, mut dy) = (96u32, 96u32);
        // SAFETY: out-pointers to locals.
        let scale = match unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) } {
            Ok(()) if dx > 0 => f64::from(dx) / 96.0,
            _ => 1.0,
        };
        let r = info.rcMonitor;
        out.push(Monitor {
            physical: Rect::new(
                f64::from(r.left),
                f64::from(r.top),
                f64::from(r.right - r.left),
                f64::from(r.bottom - r.top),
            ),
            scale,
        });
    }
    true.into()
}

/// Every monitor, in physical pixels with its scale.
pub fn monitors() -> Vec<Monitor> {
    ensure_dpi_awareness();
    let mut out: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only touches `out` through the pointer passed as `data`, and the
    // enumeration is synchronous.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM(&mut out as *mut Vec<Monitor> as isize),
        );
    }
    out
}

/// Whether a process with this id is running.
pub fn process_exists(pid: Pid) -> bool {
    let Ok(pid) = u32::try_from(pid) else { return false };
    // SAFETY: the handle is closed before returning; out-pointer to a local.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            // Access denied still means it exists (protected processes).
            return ::windows::core::Error::from_thread().code().0 == crate::uia::hresult::E_ACCESSDENIED;
        };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(handle, &mut code).is_ok() && code == 259; // STILL_ACTIVE
        let _ = CloseHandle(handle);
        alive
    }
}

/// The executable name of a process without its extension (`notepad`), or empty.
pub fn process_name(pid: Pid) -> String {
    let Ok(pid) = u32::try_from(pid) else { return String::new() };
    // SAFETY: the buffer outlives the call and its size is passed; the handle is closed.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut len)
            .is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        let file = path.rsplit(['\\', '/']).next().unwrap_or(&path);
        file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file).to_owned()
    }
}

/// The foreground window and the process that owns it.
pub fn foreground() -> Option<(HWND, Pid)> {
    // SAFETY: plain Win32 calls; out-pointer to a local.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid != 0).then_some((hwnd, pid as Pid))
    }
}

/// A window handle from a [`WindowId`](cu_core::WindowId) value, if it names a live window.
pub fn window(id: u32) -> Option<(HWND, Pid)> {
    let hwnd = HWND(id as usize as *mut std::ffi::c_void);
    // SAFETY: `IsWindow` accepts any value; out-pointer to a local.
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        Some((hwnd, pid as Pid))
    }
}

/// A window's rectangle in physical pixels.
pub fn window_rect(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: out-pointer to a local.
    unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
    Some(Rect::new(
        f64::from(r.left),
        f64::from(r.top),
        f64::from(r.right - r.left),
        f64::from(r.bottom - r.top),
    ))
}

/// A physical point as a Win32 `POINT`.
pub fn point(p: Point) -> POINT {
    POINT { x: p.x.round() as i32, y: p.y.round() as i32 }
}

/// The desktop window handle, as the raw value [`native_window`](super::com::native_window)
/// reports.
pub fn desktop_window() -> isize {
    // SAFETY: plain Win32 call without arguments.
    unsafe { GetDesktopWindow() }.0 as isize
}

/// One top-level window of a process as Win32 sees it: what UI Automation's list of the
/// process's top-level windows (and so a window's index in it) depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopLevel {
    hwnd: isize,
    owner: isize,
    style: u32,
    ex_style: u32,
}

impl TopLevel {
    /// The window handle, as a raw value.
    pub fn hwnd(&self) -> isize {
        self.hwnd
    }
}

struct StateSearch {
    pid: u32,
    out: Vec<TopLevel>,
}

unsafe extern "system" fn collect_top_level(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut StateSearch` passed by `top_level_state`, alive and exclusively
    // ours for the duration of the enumeration.
    let search = unsafe { &mut *(data.0 as *mut StateSearch) };
    let mut pid = 0u32;
    // SAFETY: plain Win32 reads; out-pointer to a local.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == search.pid {
            search.out.push(TopLevel {
                hwnd: hwnd.0 as isize,
                owner: GetWindow(hwnd, GW_OWNER).map_or(0, |h| h.0 as isize),
                style: GetWindowLongW(hwnd, GWL_STYLE) as u32,
                ex_style: GetWindowLongW(hwnd, GWL_EXSTYLE) as u32,
            });
        }
    }
    true.into()
}

/// A process's top-level windows in z-order, with owner and styles (tens of microseconds).
pub fn top_level_state(pid: Pid) -> Vec<TopLevel> {
    let Ok(pid) = u32::try_from(pid) else { return Vec::new() };
    let mut search = StateSearch { pid, out: Vec::new() };
    // SAFETY: the callback only touches `search` through the pointer, synchronously.
    unsafe {
        let _ = EnumWindows(Some(collect_top_level), LPARAM(&mut search as *mut StateSearch as isize));
    }
    search.out
}
