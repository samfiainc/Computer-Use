//! `HRESULT` → [`cu_core::Error`].

use cu_core::{Error, Permission};
use windows::Win32::Foundation::{E_ACCESSDENIED, E_NOTIMPL, REGDB_E_CLASSNOTREG};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_UNSUPPORTED,
};

/// Map a Windows error from `what` onto the toolkit's error kinds.
///
/// Access denied (a secure desktop such as UAC or the lock screen is showing, or the session is
/// not allowed to read the screen) becomes `PermissionDenied`; "not here, not now" answers
/// (Desktop Duplication in a remote session, a missing WinRT class) become `Unsupported`.
pub(crate) fn from_win(error: &windows::core::Error, what: &str) -> Error {
    let code = error.code();
    if code == E_ACCESSDENIED {
        return Error::PermissionDenied(Permission::ScreenRecording);
    }
    let message = format!("{what}: {} ({:#010x})", error.message(), code.0 as u32);
    if [
        DXGI_ERROR_UNSUPPORTED,
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
        DXGI_ERROR_SESSION_DISCONNECTED,
        E_NOTIMPL,
        REGDB_E_CLASSNOTREG,
    ]
    .contains(&code)
    {
        return Error::Unsupported(message);
    }
    Error::platform(i64::from(code.0), message)
}

/// The calling thread's last Win32 error as a toolkit error.
pub(crate) fn last_error(what: &str) -> Error {
    from_win(&windows::core::Error::from_thread(), what)
}
