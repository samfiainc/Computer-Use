//! Can input reach the desktop? Locked workstation / secure desktop detection and UIPI
//! (integrity level) checks.
//!
//! `SendInput` gives no reliable signal when it is blocked: UIPI drops input to a window of a
//! higher-integrity process silently ("neither GetLastError nor the return value will indicate
//! the failure was due to UIPI blocking"), and on the secure desktop (lock screen, UAC prompt,
//! Ctrl+Alt+Del) nothing reaches applications at all. So the sink checks before an operation:
//!
//! * the input desktop must be openable and named `Default` — otherwise the workstation is
//!   locked or a secure desktop is showing ([`cu_core::Error::Blocked`]);
//! * the foreground window's process must not run at a higher integrity level than this one
//!   (an elevated app while we are not) — otherwise [`cu_core::Error::PermissionDenied`]
//!   (`Permission::Accessibility`, the closest `cu_core` has; run the agent elevated, or with
//!   `uiAccess`, to control elevated apps).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use cu_core::{Error, Permission, Result};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
    UOI_NAME,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// `SECURITY_MANDATORY_HIGH_RID`.
const HIGH_RID: u32 = 0x3000;
/// How long a desktop check is trusted.
const DESKTOP_TTL: Duration = Duration::from_millis(250);

/// Whether the input desktop is the normal one (`Default`), i.e. the workstation is unlocked
/// and no secure desktop is up. Read-only; never prompts.
pub fn input_desktop_is_default() -> bool {
    // SAFETY: OpenInputDesktop returns a handle we close below; GetUserObjectInformationW
    // writes at most `buf.len() * 2` bytes into `buf`.
    unsafe {
        let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) else {
            return false;
        };
        let mut buf = [0u16; 64];
        let mut needed = 0u32;
        let ok = GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        )
        .is_ok();
        let _ = CloseDesktop(desk);
        if !ok {
            return false;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len]).eq_ignore_ascii_case("Default")
    }
}

/// The mandatory integrity level RID of a process (`0x2000` medium, `0x3000` high, `0x4000`
/// system). `None` if the process or its token cannot be opened.
pub fn process_integrity(pid: u32) -> Option<u32> {
    // SAFETY: every handle opened here is closed before returning; the token-information buffer
    // is u64-aligned and sized by the first call, and the SID pointer inside it stays valid
    // while the buffer lives.
    unsafe {
        let (process, close_process) = if pid == std::process::id() {
            (GetCurrentProcess(), false)
        } else {
            (OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?, true)
        };
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        if close_process {
            let _ = CloseHandle(process);
        }
        opened.ok()?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(4)];
        let got = GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 8) as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        got.ok()?;
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(sid, u32::from(count) - 1))
    }
}

/// This process's integrity level (cached).
pub fn own_integrity() -> u32 {
    static OWN: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *OWN.get_or_init(|| process_integrity(std::process::id()).unwrap_or(0x2000))
}

/// The process owning a window.
pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: valid out-pointer; a stale window yields 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

/// Whether input to windows of `pid` is blocked by UIPI: its integrity level is known to be
/// above ours. A process whose level cannot be read counts as *not* blocked — a wrong refusal
/// would stop all input, while a missed one only loses input the way UIPI already does (and a
/// short `SendInput` count is diagnosed again afterwards).
pub fn blocked_by_uipi(pid: u32) -> bool {
    let own = own_integrity();
    if own >= HIGH_RID || pid == 0 || pid == std::process::id() {
        return false;
    }
    process_integrity(pid).is_some_and(|level| level > own)
}

/// `Err(Blocked)` on a locked / secure desktop; `Err(PermissionDenied)` if `hwnd` belongs to a
/// process UIPI shields from us.
pub fn check_window(hwnd: HWND) -> Result<()> {
    if hwnd.0.is_null() {
        return Ok(());
    }
    let pid = window_pid(hwnd);
    if blocked_by_uipi(pid) {
        return Err(uipi_error(pid));
    }
    Ok(())
}

pub fn uipi_error(pid: u32) -> Error {
    let _ = pid;
    Error::PermissionDenied(Permission::Accessibility)
}

pub fn desktop_error() -> Error {
    Error::Blocked(
        "the input desktop is not the user's desktop (workstation locked, or a secure desktop such as \
         a UAC prompt or Ctrl+Alt+Del is showing); synthetic input cannot reach it"
            .into(),
    )
}

/// Cached per-operation access check: desktop (TTL) plus the foreground window's integrity
/// (re-checked whenever the foreground window changes).
#[derive(Debug, Default)]
pub struct AccessCache {
    inner: Mutex<AccessState>,
}

#[derive(Debug, Default)]
struct AccessState {
    desktop_ok_at: Option<Instant>,
    /// Last foreground window checked and whether it was allowed.
    foreground: Option<(isize, bool)>,
}

impl AccessCache {
    pub fn check(&self) -> Result<()> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !st.desktop_ok_at.is_some_and(|t| t.elapsed() < DESKTOP_TTL) {
            if !input_desktop_is_default() {
                st.desktop_ok_at = None;
                return Err(desktop_error());
            }
            st.desktop_ok_at = Some(Instant::now());
        }
        // SAFETY: plain call.
        let fg = unsafe { GetForegroundWindow() };
        let key = fg.0 as isize;
        let allowed = match st.foreground {
            Some((k, ok)) if k == key => ok,
            _ => {
                let ok = check_window(fg).is_ok();
                st.foreground = Some((key, ok));
                ok
            }
        };
        if allowed {
            Ok(())
        } else {
            Err(uipi_error(window_pid(fg)))
        }
    }

    /// Forget cached verdicts (after a failure, so the next call looks again).
    pub fn invalidate(&self) {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = AccessState::default();
    }
}
