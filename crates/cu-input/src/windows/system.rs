//! Reading the system state the translator needs: DPI awareness, monitors (cached), keyboard
//! layout, double-click parameters, swapped buttons, the clock.

use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use cu_core::{Error, Point, Result};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetKeyboardLayout, MapVirtualKeyExW, VkKeyScanExW, HKL, MAPVK_VK_TO_VSC_EX,
    MAPVK_VSC_TO_VK_EX,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, SM_CMONITORS,
    SM_CXDOUBLECLK, SM_CXVIRTUALSCREEN, SM_CYDOUBLECLK, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

use crate::keycode::KeyStroke;
use crate::win::coords::{Monitor, PhysRect, ScreenMap};
use crate::win::keys;
use crate::win::translate::{DoubleClick, WinEnv};

/// Make the process Per-Monitor-DPI-Aware V2 once, before any geometry call. Failure (most
/// often "already set" by the host or a manifest) is ignored, as the shared brief specifies.
pub fn ensure_dpi_awareness() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain call with a predefined pseudo-handle; failure is harmless.
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    });
}

/// How long a cached monitor list is trusted even when the virtual-screen metrics are
/// unchanged (a DPI change alone does not change them).
const SCREEN_TTL: Duration = Duration::from_millis(500);

type Fingerprint = [i32; 5];

fn fingerprint() -> Fingerprint {
    // SAFETY: GetSystemMetrics takes an index and has no other preconditions.
    unsafe {
        [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
            GetSystemMetrics(SM_CMONITORS),
        ]
    }
}

unsafe extern "system" fn collect_monitor(
    m: HMONITOR,
    _: HDC,
    _: *mut RECT,
    data: LPARAM,
) -> windows::core::BOOL {
    // SAFETY: `data` is the `&mut Vec<Monitor>` passed to EnumDisplayMonitors below, alive for
    // the duration of the enumeration, and the callback runs on the calling thread.
    let out = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `info` is a properly sized MONITORINFO.
    if unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
        let (mut dx, mut dy) = (96u32, 96u32);
        // SAFETY: valid monitor handle from the enumeration and valid out-pointers.
        if unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() {
            dx = 96;
        }
        let r = info.rcMonitor;
        out.push(Monitor::new(PhysRect::from_edges(r.left, r.top, r.right, r.bottom), dx));
    }
    true.into()
}

/// Enumerate monitors now.
pub fn read_screen_map() -> ScreenMap {
    ensure_dpi_awareness();
    let mut monitors: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only touches `monitors` through the pointer passed as `dwdata`.
    unsafe {
        let _ =
            EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut monitors as *mut _ as isize));
    }
    let f = fingerprint();
    ScreenMap::new(monitors, PhysRect::new(f[0], f[1], f[2], f[3]))
}

/// The monitor layout, re-read when the virtual-screen metrics change or the cache is older
/// than [`SCREEN_TTL`]. A check costs five `GetSystemMetrics` calls.
#[derive(Debug, Default)]
pub struct ScreenCache {
    inner: Mutex<Option<(Fingerprint, Instant, ScreenMap)>>,
}

impl ScreenCache {
    pub fn get(&self) -> ScreenMap {
        ensure_dpi_awareness();
        let f = fingerprint();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((fp, at, map)) = g.as_ref() {
            if *fp == f && at.elapsed() < SCREEN_TTL {
                return map.clone();
            }
        }
        let map = read_screen_map();
        *g = Some((f, Instant::now(), map.clone()));
        map
    }

    /// Run `f` with the current map without cloning it.
    pub fn with<R>(&self, f: impl FnOnce(&ScreenMap) -> R) -> R {
        ensure_dpi_awareness();
        let fp = fingerprint();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = matches!(g.as_ref(), Some((old, at, _)) if *old == fp && at.elapsed() < SCREEN_TTL);
        if !fresh {
            *g = Some((fp, Instant::now(), read_screen_map()));
        }
        match g.as_ref() {
            Some((_, _, map)) => f(map),
            None => f(&ScreenMap::default()),
        }
    }

    pub fn invalidate(&self) {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// The real cursor in physical pixels.
pub fn cursor_physical() -> Result<(i32, i32)> {
    ensure_dpi_awareness();
    let mut p = POINT::default();
    // SAFETY: valid out-pointer.
    unsafe { GetCursorPos(&mut p) }
        .map_err(|e| Error::platform(e.code().0, format!("GetCursorPos: {}", e.message())))?;
    Ok((p.x, p.y))
}

/// The keyboard layout of the foreground window's thread (what typed keys will be translated
/// with), else this thread's.
pub fn foreground_layout() -> HKL {
    // SAFETY: plain calls; a null window yields thread 0, which means "this thread".
    unsafe {
        let hwnd: HWND = GetForegroundWindow();
        let tid = if hwnd.0.is_null() { 0 } else { GetWindowThreadProcessId(hwnd, None) };
        GetKeyboardLayout(tid)
    }
}

/// The keystroke producing `c` on `layout`, as a native-VK keystroke (`VkKeyScanEx`). BMP
/// characters only; others go out as Unicode.
pub fn layout_lookup(c: char, layout: HKL) -> Option<KeyStroke> {
    let unit = u16::try_from(u32::from(c)).ok()?;
    // SAFETY: plain call; an unknown layout handle just yields -1.
    let r = unsafe { VkKeyScanExW(unit, layout) };
    keys::stroke_from_vk_scan(r)
}

/// The system's view of time, layout and buttons, read live (cheap calls only).
#[derive(Debug)]
pub struct SystemEnv<'a> {
    pub screen: &'a ScreenMap,
    pub layout: HKL,
}

impl WinEnv for SystemEnv<'_> {
    fn to_physical(&self, p: Point) -> (i32, i32) {
        self.screen.to_physical(p)
    }

    fn normalize(&self, (x, y): (i32, i32)) -> (i32, i32) {
        self.screen.normalize(x, y)
    }

    fn vk_for_scan(&self, scan: u16) -> Option<u16> {
        // SAFETY: plain call; returns 0 for no mapping.
        let v = unsafe { MapVirtualKeyExW(u32::from(scan), MAPVK_VSC_TO_VK_EX, Some(self.layout)) };
        (v != 0).then_some(v as u16)
    }

    fn scan_for_vk(&self, vk: u16) -> Option<u16> {
        // SAFETY: plain call; returns 0 for no mapping. With _EX, extended keys come back
        // with the E0 (or E1) prefix in the high byte.
        let s = unsafe { MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC_EX, Some(self.layout)) };
        (s != 0).then_some(s as u16)
    }

    fn buttons_swapped(&self) -> bool {
        // SAFETY: plain call.
        unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
    }

    fn double_click(&self) -> DoubleClick {
        // SAFETY: plain calls.
        unsafe {
            DoubleClick {
                time_ms: GetDoubleClickTime(),
                width: GetSystemMetrics(SM_CXDOUBLECLK),
                height: GetSystemMetrics(SM_CYDOUBLECLK),
            }
        }
    }

    fn now_ms(&self) -> u64 {
        now_ms()
    }
}

/// Milliseconds since boot (`GetTickCount64`), the clock `INPUT.time` and message times use.
pub fn now_ms() -> u64 {
    // SAFETY: plain call.
    unsafe { GetTickCount64() }
}
