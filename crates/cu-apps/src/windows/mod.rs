//! The Windows implementation. Every function here is safe to call from any thread.
//!
//! * [`dpi`] — per-monitor DPI awareness and the physical ↔ logical coordinate mapping.
//! * [`procs`] — process facts (image path, display name, AppUserModelID, integrity level),
//!   cached per process.
//! * [`wins`] — the z-ordered top-level window list and its short-lived cache.
//! * [`control`] — apps, activation, quitting, window control.
//! * [`shell`] — resolving and launching apps (Start menu / `shell:AppsFolder`, App Paths,
//!   PATH) and opening files and URLs.
//! * [`monitor`] — the WinEvent-hook thread feeding [`crate::changes`].
//! * [`sys`] — OS version, appearance, locale, session, integrity and virtual desktops.

pub mod control;
pub mod dpi;
pub mod monitor;
pub mod procs;
pub mod shell;
pub mod sys;
pub mod wins;

use cu_core::{Error, WindowId};
use windows::Win32::Foundation::{GetLastError, HANDLE, HWND};
use windows::Win32::System::Com::{
    CoIncrementMTAUsage, CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    COINIT_MULTITHREADED,
};

use crate::winlogic::win32_error;

/// NUL-terminated UTF-16 for passing to `W` APIs.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 (up to the first NUL) to a `String`.
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// The calling thread's last Win32 error as a toolkit error.
pub fn last_error(what: &str) -> Error {
    // SAFETY: reads thread-local state.
    let code = unsafe { GetLastError() }.0;
    win32_error(code, what)
}

/// A `windows::core::Error` as a toolkit error (HRESULT_FROM_WIN32 codes are unwrapped).
pub fn com_error(e: &windows::core::Error, what: &str) -> Error {
    let hr = e.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        return win32_error(hr & 0xFFFF, what);
    }
    Error::platform(i64::from(hr), format!("{what} failed: {}", e.message()))
}

/// `HWND` ↔ [`WindowId`]: window handles are 32-bit values sign-extended to pointer width, so
/// the low 32 bits identify a window.
pub fn hwnd(id: WindowId) -> HWND {
    HWND(id.0 as i32 as isize as *mut core::ffi::c_void)
}

pub fn window_id(h: HWND) -> WindowId {
    WindowId(h.0 as isize as u32)
}

/// An owned kernel handle, closed on drop.
pub struct OwnedHandle(pub HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0 .0.is_null() {
            // SAFETY: we own the handle and close it exactly once.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

// SAFETY: kernel handles may be used and closed from any thread.
unsafe impl Send for OwnedHandle {}
// SAFETY: as above; the handle value is never mutated.
unsafe impl Sync for OwnedHandle {}

/// Make COM usable on this thread without choosing an apartment for it: the process-wide
/// multithreaded apartment is kept alive (`CoIncrementMTAUsage`), so any thread that has not
/// initialised COM itself runs as an implicit MTA member, and a host thread that later wants an
/// STA can still have one. Falls back to joining the MTA if that call is unavailable.
pub fn ensure_com() {
    static MTA: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // SAFETY: plain call; the cookie is deliberately never released (process lifetime).
    let kept = *MTA.get_or_init(|| unsafe { CoIncrementMTAUsage() }.is_ok());
    if !kept {
        thread_local!(static INIT: () = {
            // SAFETY: plain initialisation; S_FALSE / RPC_E_CHANGED_MODE are fine.
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        });
        INIT.with(|_| {});
    }
}

/// How long a Shell call may take before the caller gets [`Error::Timeout`] (the worker thread
/// is left to finish on its own, so a wedged shell extension never blocks the caller forever).
pub const SHELL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Run `f` on a fresh single-threaded-apartment thread, as the Shell APIs
/// (`ShellExecuteEx`, Shell items, app activation) require, and return its result, or
/// [`Error::Timeout`] after [`SHELL_TIMEOUT`].
pub fn on_sta_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> cu_core::Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("cu-apps-shell".into())
        .spawn(move || {
            // SAFETY: this thread is ours; it ends (and with it the apartment) after `f`.
            let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            dpi::ensure();
            let _ = tx.send(f());
        })
        .map_err(Error::Io)?;
    rx.recv_timeout(SHELL_TIMEOUT).map_err(|e| match e {
        std::sync::mpsc::RecvTimeoutError::Timeout => {
            Error::Timeout(SHELL_TIMEOUT, "a Windows Shell call did not return".into())
        }
        std::sync::mpsc::RecvTimeoutError::Disconnected => Error::other("shell worker thread panicked"),
    })
}
