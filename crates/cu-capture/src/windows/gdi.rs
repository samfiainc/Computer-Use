//! GDI one-shots: `BitBlt` from the screen for displays when Desktop Duplication is unavailable
//! (remote sessions, some virtual GPUs) or not streaming, and `PrintWindow` for windows when
//! Windows.Graphics.Capture is.

use cu_core::{Error, Frame, Permission, PixelFormat, Rect, Result};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, GetWindowRect, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, ICONINFO,
};

use super::error::last_error;
use crate::layout::PixelRect;
use crate::transform::{opaque_frame, window_content_rect, Edges};

/// `PW_RENDERFULLCONTENT`: render DirectComposition / DirectX content too (Windows 8.1+).
const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

/// A memory DC with a top-down 32-bit DIB selected into it; everything is released on drop.
struct Canvas {
    screen: HDC,
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *const u8,
    width: u32,
    height: u32,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Result<Self> {
        if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
            return Err(Error::InvalidArgument(format!("cannot capture an area of {width}x{height} pixels")));
        }
        // SAFETY: every handle created here is owned by the returned value and released in
        // `drop`, in reverse order, on every path.
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err(last_error("opening the screen device context"));
            }
            let dc = CreateCompatibleDC(Some(screen));
            if dc.is_invalid() {
                ReleaseDC(None, screen);
                return Err(last_error("creating a memory device context"));
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) if !bits.is_null() => bitmap,
                result => {
                    if let Ok(bitmap) = result {
                        let _ = DeleteObject(bitmap.into());
                    }
                    let _ = DeleteDC(dc);
                    ReleaseDC(None, screen);
                    return Err(Error::other(format!("could not allocate a {width}x{height} bitmap")));
                }
            };
            let previous = SelectObject(dc, bitmap.into());
            Ok(Self { screen, dc, bitmap, previous, bits: bits as *const u8, width, height })
        }
    }

    /// The pixels drawn so far (BGRX, top-down, tightly packed).
    fn pixels(&self) -> &[u8] {
        // SAFETY: GDI is flushed so drawing has finished; the DIB section holds width × height
        // 32-bit pixels and lives as long as `self`.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts(self.bits, self.width as usize * self.height as usize * 4)
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: created in `new` and released exactly once here.
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
            ReleaseDC(None, self.screen);
        }
    }
}

/// Whether a secure desktop (UAC prompt, lock screen) is receiving input instead of the
/// user's desktop, which this process may not read.
fn secure_desktop_active() -> bool {
    // SAFETY: the handle is closed right away.
    unsafe {
        match OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
            Ok(desktop) => {
                let _ = CloseDesktop(desktop);
                false
            }
            Err(_) => true,
        }
    }
}

/// Draw the current pointer into `canvas`, whose top-left is at `origin` (physical pixels).
fn draw_pointer(canvas: &Canvas, origin: (i32, i32)) {
    let mut info = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    // SAFETY: out-parameters with their sizes set; the icon bitmaps GetIconInfo creates are
    // deleted right after.
    unsafe {
        if GetCursorInfo(&mut info).is_err()
            || info.flags.0 & CURSOR_SHOWING.0 == 0
            || info.hCursor.is_invalid()
        {
            return;
        }
        let mut icon = ICONINFO::default();
        let (hot_x, hot_y) = match GetIconInfo(info.hCursor.into(), &mut icon) {
            Ok(()) => {
                if !icon.hbmMask.is_invalid() {
                    let _ = DeleteObject(icon.hbmMask.into());
                }
                if !icon.hbmColor.is_invalid() {
                    let _ = DeleteObject(icon.hbmColor.into());
                }
                (icon.xHotspot as i32, icon.yHotspot as i32)
            }
            Err(_) => (0, 0),
        };
        let x = info.ptScreenPos.x - hot_x - origin.0;
        let y = info.ptScreenPos.y - hot_y - origin.1;
        let _ = DrawIconEx(canvas.dc, x, y, info.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
    }
}

/// Capture the physical screen area `area` with `BitBlt`, scaled to `size`; the frame covers
/// `bounds` (global points).
pub(crate) fn screen_shot(
    area: Edges,
    bounds: Rect,
    size: (u32, u32),
    show_cursor: bool,
    format: PixelFormat,
    sequence: u64,
) -> Result<Frame> {
    if secure_desktop_active() {
        return Err(Error::PermissionDenied(Permission::ScreenRecording));
    }
    let (width, height) = (area.width(), area.height());
    let canvas = Canvas::new(width, height)?;
    // SAFETY: both DCs are live; the copy stays inside the canvas.
    unsafe {
        BitBlt(
            canvas.dc,
            0,
            0,
            width as i32,
            height as i32,
            Some(canvas.screen),
            area.left,
            area.top,
            SRCCOPY | CAPTUREBLT,
        )
    }
    .map_err(|_| {
        if secure_desktop_active() {
            Error::PermissionDenied(Permission::ScreenRecording)
        } else {
            last_error("copying the screen")
        }
    })?;
    if show_cursor {
        draw_pointer(&canvas, (area.left, area.top));
    }
    let whole = PixelRect { x: 0, y: 0, width, height };
    Ok(opaque_frame(canvas.pixels(), width as usize * 4, whole, size, format, bounds, sequence))
}

/// Capture a window with `PrintWindow`, cut to its visible frame (`frame`, physical pixels),
/// scaled to `size`; the frame covers `bounds`. Works for covered windows that render through
/// GDI or DWM, but not while the window is minimized.
pub(crate) fn print_window(
    hwnd: HWND,
    frame: Edges,
    bounds: Rect,
    size: (u32, u32),
    format: PixelFormat,
    sequence: u64,
) -> Result<Frame> {
    let mut rect = RECT::default();
    // SAFETY: out-parameter.
    unsafe { GetWindowRect(hwnd, &mut rect) }.map_err(|_| Error::NotFound("window".into()))?;
    let window = Edges { left: rect.left, top: rect.top, right: rect.right, bottom: rect.bottom };
    let canvas = Canvas::new(window.width(), window.height())?;
    // SAFETY: a live window and memory DC.
    let printed = unsafe { PrintWindow(hwnd, canvas.dc, PW_RENDERFULLCONTENT) };
    if !printed.as_bool() {
        return Err(last_error("PrintWindow"));
    }
    let content = window_content_rect((window.width(), window.height()), window, frame);
    Ok(opaque_frame(canvas.pixels(), window.width() as usize * 4, content, size, format, bounds, sequence))
}
