//! The few Windows facts the facade reads itself (everything else comes from the platform
//! crates). Every function here exists on every OS and answers `None` off Windows.

/// Whether this process runs elevated (its token is elevated), or `None` when it cannot be
/// told or off Windows. One token query, no allocation.
pub(crate) fn is_elevated() -> Option<bool> {
    imp::is_elevated()
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub(super) fn is_elevated() -> Option<bool> {
        let mut token = HANDLE::default();
        // SAFETY: the current-process pseudo handle needs no closing; `token` receives a handle
        // we own and close below.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
        let mut elevation = TOKEN_ELEVATION::default();
        let mut written = 0u32;
        // SAFETY: `elevation` is a TOKEN_ELEVATION and its exact size is passed; `token` is a
        // live token handle opened with TOKEN_QUERY.
        let read = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some(std::ptr::from_mut(&mut elevation).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut written,
            )
        };
        // SAFETY: `token` was opened above and is closed exactly once.
        let _ = unsafe { CloseHandle(token) };
        read.ok()?;
        Some(elevation.TokenIsElevated != 0)
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn is_elevated() -> Option<bool> {
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn elevation_is_known_exactly_on_windows() {
        assert_eq!(super::is_elevated().is_some(), cfg!(windows));
    }
}
