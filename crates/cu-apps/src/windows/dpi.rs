//! Per-monitor DPI awareness and the monitor list.
//!
//! The process is made Per-Monitor-DPI-Aware-V2 once (so the OS reports real pixels for every
//! window and monitor), and every thread that calls into geometry APIs is checked to run in
//! that context too — a host whose manifest already chose a different awareness keeps it for
//! its own windows, while our calls still see physical pixels.
//!
//! Global logical points: a monitor with physical rect (x, y, w, h) and scale s = dpi / 96 has
//! the logical rect (x/s, y/s, w/s, h/s); see [`crate::winlogic`] for the conversions.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use cu_core::{DisplayId, DisplayInfo, Error, Point, Rect, Result};
use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, GetDpiForMonitor, GetThreadDpiAwarenessContext,
    SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};

use super::from_wide;
use crate::winlogic::{self, MonitorGeom, PhysRect};

const MONITORINFOF_PRIMARY: u32 = 1;

/// Make this process (once) and this thread Per-Monitor-DPI-Aware-V2. Cheap after the first
/// call on a thread.
pub fn ensure() {
    static PROCESS: Once = Once::new();
    PROCESS.call_once(|| {
        // SAFETY: plain call; fails harmlessly if the awareness was already set (manifest or
        // an earlier call), which is checked per thread below.
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    });
    thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
    DONE.with(|done| {
        if done.get() {
            return;
        }
        // SAFETY: reads and (if needed) sets this thread's DPI context; no pointers involved.
        unsafe {
            let current = GetThreadDpiAwarenessContext();
            if !AreDpiAwarenessContextsEqual(current, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool() {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            }
        }
        done.set(true);
    });
}

/// How long the monitor list is reused (display changes also invalidate it at once when the
/// change monitor runs).
const TTL: Duration = Duration::from_millis(500);

static EPOCH: AtomicU64 = AtomicU64::new(0);
type Cached = Option<(Instant, u64, Arc<Vec<MonitorGeom>>)>;
static CACHE: Mutex<Cached> = Mutex::new(None);

/// Drop the cached monitor list (display configuration or DPI changed).
pub fn invalidate() {
    EPOCH.fetch_add(1, Ordering::AcqRel);
}

/// The monitors, primary first, cached for a short time.
pub fn monitors() -> Arc<Vec<MonitorGeom>> {
    let epoch = EPOCH.load(Ordering::Acquire);
    if let Ok(c) = CACHE.lock() {
        if let Some((at, e, list)) = c.as_ref() {
            if *e == epoch && at.elapsed() < TTL {
                return list.clone();
            }
        }
    }
    let list = Arc::new(query());
    if let Ok(mut c) = CACHE.lock() {
        *c = Some((Instant::now(), epoch, list.clone()));
    }
    list
}

unsafe extern "system" fn collect(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut Vec<HMONITOR>` passed to EnumDisplayMonitors below, alive for
    // the duration of the enumeration.
    let out = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    out.push(m);
    BOOL(1)
}

fn query() -> Vec<MonitorGeom> {
    ensure();
    let mut handles: Vec<HMONITOR> = Vec::with_capacity(4);
    // SAFETY: the callback only pushes into `handles`, which outlives the call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut _ as isize));
    }
    let mut out: Vec<MonitorGeom> = handles
        .into_iter()
        .enumerate()
        .filter_map(|(i, h)| {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            // SAFETY: `info` is a properly sized MONITORINFOEXW; the API accepts it through a
            // MONITORINFO pointer when cbSize says so.
            let ok = unsafe { GetMonitorInfoW(h, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) };
            if !ok.as_bool() {
                return None;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            // SAFETY: valid monitor handle and out pointers.
            let dpi =
                unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.map_or(96, |_| dx.max(1));
            let r = info.monitorInfo.rcMonitor;
            let device = from_wide(&info.szDevice);
            Some(MonitorGeom {
                number: winlogic::display_number(&device).unwrap_or(i as u32 + 1),
                phys: PhysRect::new(r.left, r.top, r.right, r.bottom),
                scale: f64::from(dpi) / 96.0,
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                device,
            })
        })
        .collect();
    out.sort_by_key(|m| (!m.primary, m.number));
    out
}

/// Displays as [`DisplayInfo`], primary first: id = the `n` of `\\.\DISPLAYn`, bounds in
/// global logical points, scale = effective DPI / 96, name = the GDI device name.
/// `NotFound` when the session has no monitor (e.g. a service session).
pub fn displays() -> Result<Vec<DisplayInfo>> {
    let ms = monitors();
    if ms.is_empty() {
        return Err(Error::NotFound("no display is attached to this session".into()));
    }
    Ok(ms
        .iter()
        .map(|m| DisplayInfo {
            id: DisplayId(m.number),
            bounds: m.logical(),
            scale: m.scale,
            is_main: m.primary,
            name: Some(m.device.clone()),
        })
        .collect())
}

/// Logical bounds of every display.
pub fn display_bounds() -> Vec<Rect> {
    monitors().iter().map(MonitorGeom::logical).collect()
}

/// A physical `RECT` in global logical points.
pub fn to_logical(r: &RECT) -> Rect {
    winlogic::phys_rect_to_logical(&monitors(), &PhysRect::new(r.left, r.top, r.right, r.bottom))
}

/// A logical point in physical pixels.
pub fn to_physical_point(p: Point) -> POINT {
    let (x, y) = winlogic::logical_point_to_phys(&monitors(), p);
    POINT { x, y }
}

/// A logical rect in physical pixels.
pub fn to_physical_rect(r: &Rect) -> PhysRect {
    winlogic::logical_rect_to_phys(&monitors(), r)
}
