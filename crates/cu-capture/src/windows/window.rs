//! Window geometry: handles, visible frame bounds (DWM extended frame bounds, no shadow) and
//! scale.

use cu_core::Rect;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow};

use super::display;
use crate::monitor_map;
use crate::transform::Edges;

/// The window handle behind a [`WindowId`](cu_core::WindowId). Window handles are 32-bit values
/// sign-extended to pointer size, which is how every Windows crate of the toolkit mints ids.
pub(crate) fn hwnd(id: u32) -> HWND {
    HWND(id as i32 as isize as *mut std::ffi::c_void)
}

fn edges(r: RECT) -> Edges {
    Edges { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

/// The whole window rectangle in physical pixels, invisible resize borders included.
pub(crate) fn window_rect(hwnd: HWND) -> Option<Edges> {
    let mut rect = RECT::default();
    // SAFETY: out-parameter.
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some(edges(rect))
}

/// The visible frame of a live window in physical pixels: DWM's extended frame bounds (no
/// shadow, no invisible borders), else the window rectangle.
pub(crate) fn frame(hwnd: HWND) -> Option<Edges> {
    // SAFETY: plain query; any value is accepted.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return None;
    }
    let mut rect = RECT::default();
    // SAFETY: the buffer is a RECT and its size is passed.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut std::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    };
    match dwm {
        Ok(()) if rect.right > rect.left && rect.bottom > rect.top => Some(edges(rect)),
        _ => window_rect(hwnd),
    }
}

/// Whether the window is minimized (it then has nothing to capture).
pub(crate) fn is_minimized(hwnd: HWND) -> bool {
    // SAFETY: plain query.
    unsafe { IsIconic(hwnd) }.as_bool()
}

/// Bounds of window `id` in global logical points.
pub(crate) fn bounds(id: u32) -> Option<Rect> {
    display::ensure_dpi_awareness();
    let f = frame(hwnd(id))?;
    Some(monitor_map::physical_rect_to_logical(&display::geoms(), f.left, f.top, f.right, f.bottom))
}

/// Pixels per point the window is rendered at: its DPI / 96.
pub(crate) fn scale(id: u32) -> Option<f64> {
    display::ensure_dpi_awareness();
    // SAFETY: plain query; 0 for an invalid window.
    let dpi = unsafe { GetDpiForWindow(hwnd(id)) };
    (dpi > 0).then(|| f64::from(dpi) / 96.0)
}
