//! OS version, appearance, locale, the interactive session, and virtual desktops.

use cu_core::{Error, Result};
use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD,
};
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
    UOI_NAME,
};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};

use super::{ensure_com, from_wide, wide};
use crate::spaces::{DisplaySpaces, Space, SpaceKind};
use crate::system::{OsVersion, SessionState};

/// The real OS version (`RtlGetVersion`, which unlike `GetVersionEx` is not shimmed by
/// compatibility manifests): Windows 10 and 11 both report major 10; 11 has build ≥ 22000,
/// reported as `patch`.
pub fn os_version() -> Result<OsVersion> {
    let mut v = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: properly sized struct.
    let status = unsafe { windows::Wdk::System::SystemServices::RtlGetVersion(&mut v) };
    if status.0 != 0 {
        return Err(Error::platform(i64::from(status.0), "RtlGetVersion failed"));
    }
    Ok(OsVersion { major: v.dwMajorVersion, minor: v.dwMinorVersion, patch: v.dwBuildNumber })
}

fn reg_value(
    subkey: &str,
    value: &str,
    flags: windows::Win32::System::Registry::REG_ROUTINE_FLAGS,
    buf: &mut [u8],
) -> Option<usize> {
    let key = wide(subkey);
    let val = wide(value);
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` bytes; NUL-terminated names.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(val.as_ptr()),
            flags,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    (r.0 == 0).then_some(len as usize)
}

/// Apps use the dark theme (`AppsUseLightTheme` = 0 under the Personalize key).
pub fn dark_mode() -> Result<bool> {
    let mut buf = [0u8; 4];
    let n = reg_value(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        "AppsUseLightTheme",
        RRF_RT_REG_DWORD,
        &mut buf,
    );
    Ok(n == Some(4) && u32::from_le_bytes(buf) == 0)
}

/// The user's locale with an underscore (`en_US`), matching the macOS format.
pub fn locale() -> Result<String> {
    let mut buf = [0u16; 85];
    // SAFETY: buffer of the stated length.
    let n = unsafe { windows::Win32::Globalization::GetUserDefaultLocaleName(&mut buf) };
    if n <= 0 {
        return Err(super::last_error("GetUserDefaultLocaleName"));
    }
    Ok(from_wide(&buf).replace('-', "_"))
}

/// Whether the input desktop is the normal one. `Some(true)` while the lock screen, the UAC
/// secure desktop or the screen saver has the input (or the input desktop cannot even be
/// opened, which is what happens then).
fn secure_desktop_active() -> Option<bool> {
    // SAFETY: plain calls; the desktop handle is closed below.
    unsafe {
        let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) else {
            return Some(true);
        };
        let mut buf = [0u16; 64];
        let ok = GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            None,
        )
        .is_ok();
        let _ = CloseDesktop(desk);
        ok.then(|| !from_wide(&buf).eq_ignore_ascii_case("Default"))
    }
}

/// The session: `on_console` when this process's session owns the physical console (false in
/// a Remote Desktop session), `screen_locked` when the input desktop is not the user's
/// (lock screen, UAC prompt, screen saver) — nothing an agent does reaches apps then.
pub fn session() -> Result<SessionState> {
    let mut mine = 0u32;
    // SAFETY: valid out pointer.
    let ours = unsafe { ProcessIdToSessionId(std::process::id(), &mut mine) }.is_ok();
    // SAFETY: plain query.
    let console = unsafe { WTSGetActiveConsoleSessionId() };
    Ok(SessionState { on_console: ours && mine == console, screen_locked: secure_desktop_active() })
}

// ---- virtual desktops ----------------------------------------------------------------------

fn desktop_manager() -> Option<IVirtualDesktopManager> {
    thread_local!(static MGR: Option<IVirtualDesktopManager> = {
        ensure_com();
        // SAFETY: COM is initialised on this thread.
        unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) }.ok()
    });
    MGR.with(Clone::clone)
}

/// Whether a top-level window is on the current virtual desktop (public
/// `IVirtualDesktopManager`); `None` when the shell cannot say (no Explorer, or not a
/// top-level window).
pub fn on_current_desktop(h: HWND) -> Option<bool> {
    // SAFETY: valid COM interface; the call only reads.
    desktop_manager().and_then(|m| unsafe { m.IsWindowOnCurrentVirtualDesktop(h) }.ok()).map(|b| b.as_bool())
}

/// A virtual desktop GUID as a `u64` space id (its first eight bytes).
pub fn desktop_number(g: &GUID) -> u64 {
    (u64::from(g.data1) << 32) | (u64::from(g.data2) << 16) | u64::from(g.data3)
}

fn guid_string(g: &GUID) -> String {
    format!("{g:?}")
}

/// The virtual desktop a window is on (public `IVirtualDesktopManager::GetWindowDesktopId`).
pub fn window_desktop(h: HWND) -> Option<u64> {
    // SAFETY: valid COM interface; the call only reads.
    let g = desktop_manager().and_then(|m| unsafe { m.GetWindowDesktopId(h) }.ok())?;
    (g != GUID::zeroed()).then(|| desktop_number(&g))
}

fn guids(bytes: &[u8]) -> Vec<GUID> {
    bytes
        .as_chunks::<16>()
        .0
        .iter()
        .map(|b| {
            GUID::from_values(
                u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                u16::from_le_bytes([b[4], b[5]]),
                u16::from_le_bytes([b[6], b[7]]),
                [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
            )
        })
        .collect()
}

const VD_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VirtualDesktops";

/// UNDOCUMENTED: the virtual desktops in Task View order and the current one, read from
/// Explorer's registry state (`VirtualDesktopIDs`, `CurrentVirtualDesktop`; Windows 10 keeps
/// the latter under `SessionInfo\<session>`). Windows desktops span every monitor, so this is
/// one [`DisplaySpaces`] with display `"Main"`.
pub fn display_spaces() -> Option<Vec<DisplaySpaces>> {
    let mut buf = vec![0u8; 16 * 256];
    let n = reg_value(VD_KEY, "VirtualDesktopIDs", RRF_RT_REG_BINARY, &mut buf)?;
    let ids = guids(&buf[..n]);
    let mut cur = [0u8; 16];
    let current = reg_value(VD_KEY, "CurrentVirtualDesktop", RRF_RT_REG_BINARY, &mut cur)
        .or_else(|| {
            let mut session = 0u32;
            // SAFETY: valid out pointer.
            unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.ok()?;
            let key = format!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\SessionInfo\\{session}\\VirtualDesktops");
            reg_value(&key, "CurrentVirtualDesktop", RRF_RT_REG_BINARY, &mut cur)
        })
        .filter(|&n| n == 16)
        .and_then(|_| guids(&cur).into_iter().next());
    let spaces = ids
        .iter()
        .map(|g| Space { id: desktop_number(g), kind: SpaceKind::Desktop, uuid: Some(guid_string(g)) })
        .collect();
    Some(vec![DisplaySpaces { display: "Main".into(), current: current.map(|g| desktop_number(&g)), spaces }])
}

/// The current virtual desktop: from Explorer's registry state, else the desktop of the
/// foreground window.
pub fn active_space() -> Option<u64> {
    display_spaces()
        .and_then(|d| d.first().and_then(|d| d.current))
        .or_else(|| super::wins::foreground().and_then(window_desktop))
}
