//! Monitors: enumeration, DPI, ids, and the physical ↔ logical mapping.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once, PoisonError};
use std::time::Duration;

use cu_core::{DisplayId, DisplayInfo, Error, Result};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW,
    DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};

use crate::monitor_map::{self, MonitorGeom};
use crate::transform::Edges;

/// `MONITORINFOF_PRIMARY`.
const PRIMARY: u32 = 1;

/// Make the process Per-Monitor-DPI-Aware-V2 once, before any geometry call, so every rectangle
/// the system reports is in physical pixels. Failure (typically: already set, by the manifest or
/// another crate) is ignored.
pub(crate) fn ensure_dpi_awareness() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: no pointers involved; failure only means the awareness was already fixed.
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    });
}

/// One monitor as Windows describes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Monitor {
    pub id: u32,
    /// GDI device name, e.g. `\\.\DISPLAY1`, NUL-terminated.
    pub device: [u16; 32],
    /// Physical rectangle in virtual-screen pixels.
    pub rect: Edges,
    pub dpi: u32,
    pub primary: bool,
}

impl Monitor {
    pub fn scale(&self) -> f64 {
        f64::from(self.dpi.max(1)) / 96.0
    }

    pub fn geom(&self) -> MonitorGeom {
        MonitorGeom {
            x: self.rect.left,
            y: self.rect.top,
            width: self.rect.width() as i32,
            height: self.rect.height() as i32,
            scale: self.scale(),
        }
    }

    pub fn device_name(&self) -> String {
        let len = self.device.iter().position(|&c| c == 0).unwrap_or(self.device.len());
        String::from_utf16_lossy(&self.device[..len])
    }

    fn info(&self) -> DisplayInfo {
        DisplayInfo {
            id: DisplayId(self.id),
            bounds: self.geom().logical(),
            scale: self.scale(),
            is_main: self.primary,
            name: Some(friendly_name(&self.device).unwrap_or_else(|| self.device_name())),
        }
    }
}

/// The display id for a GDI device name (see [`monitor_map::display_id`]).
pub(crate) fn id_for_device(device: &[u16]) -> u32 {
    let len = device.iter().position(|&c| c == 0).unwrap_or(device.len());
    monitor_map::display_id(&String::from_utf16_lossy(&device[..len]))
}

unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut Vec<HMONITOR>` passed by `handles`, alive for the whole
    // enumeration, which runs synchronously on this thread.
    let handles = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    handles.push(monitor);
    BOOL(1)
}

fn handles() -> Vec<HMONITOR> {
    let mut handles: Vec<HMONITOR> = Vec::with_capacity(4);
    // SAFETY: the callback only pushes into `handles`, which outlives the call.
    let _ = unsafe {
        EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut Vec<HMONITOR> as isize))
    };
    handles
}

fn describe(handle: HMONITOR) -> Option<Monitor> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `info` is a MONITORINFOEXW with its size set, as the call requires for the
    // extended form.
    if !unsafe { GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    // SAFETY: plain out-parameters.
    if unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() {
        dpi_x = 96;
    }
    let r = info.monitorInfo.rcMonitor;
    Some(Monitor {
        id: id_for_device(&info.szDevice),
        device: info.szDevice,
        rect: Edges { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
        dpi: dpi_x,
        primary: info.monitorInfo.dwFlags & PRIMARY != 0,
    })
}

/// Every monitor attached to the desktop, primary first.
pub(crate) fn monitors() -> Vec<Monitor> {
    ensure_dpi_awareness();
    let mut list: Vec<Monitor> = handles().into_iter().filter_map(describe).collect();
    list.sort_by_key(|m| (!m.primary, m.rect.top, m.rect.left));
    list
}

/// Monitor placements for coordinate conversion.
pub(crate) fn geoms() -> Vec<MonitorGeom> {
    monitors().iter().map(Monitor::geom).collect()
}

/// The monitor with display id `id`.
pub(crate) fn monitor(id: u32) -> Result<Monitor> {
    monitors().into_iter().find(|m| m.id == id).ok_or_else(|| Error::NotFound(format!("display {id}")))
}

static GENERATION: AtomicU64 = AtomicU64::new(0);
static LAST_SEEN: Mutex<Vec<Monitor>> = Mutex::new(Vec::new());

/// Changes whenever a display query sees a different layout than the one before, or a stream
/// notices a mode change.
pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Note that the display configuration changed.
pub(crate) fn bump_generation() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// The displays in global logical points.
pub(crate) fn query() -> Result<Vec<DisplayInfo>> {
    let list = monitors();
    if list.is_empty() {
        return Err(Error::NotFound("no display is attached to this desktop".into()));
    }
    {
        let mut last = LAST_SEEN.lock().unwrap_or_else(PoisonError::into_inner);
        if *last != list {
            if !last.is_empty() {
                bump_generation();
            }
            *last = list.clone();
        }
    }
    Ok(list.iter().map(Monitor::info).collect())
}

/// The monitor's model name (e.g. "DELL U2720Q"), when the driver reports one.
fn friendly_name(device: &[u16; 32]) -> Option<String> {
    let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
    // SAFETY: `device` is NUL-terminated (it comes from MONITORINFOEXW) and `dd` has its size set.
    let found = unsafe { EnumDisplayDevicesW(PCWSTR(device.as_ptr()), 0, &mut dd, 0) }.as_bool();
    if !found {
        return None;
    }
    let len = dd.DeviceString.iter().position(|&c| c == 0).unwrap_or(dd.DeviceString.len());
    let name = String::from_utf16_lossy(&dd.DeviceString[..len]).trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// Time between refreshes of display `id`.
pub(crate) fn refresh_interval(id: u32) -> Option<Duration> {
    let monitor = monitor(id).ok()?;
    let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: the device name is NUL-terminated and `mode` has its size set.
    let ok =
        unsafe { EnumDisplaySettingsW(PCWSTR(monitor.device.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) };
    // 0 and 1 mean "the hardware default".
    (ok.as_bool() && mode.dmDisplayFrequency > 1).then(|| Duration::from_secs(1) / mode.dmDisplayFrequency)
}
