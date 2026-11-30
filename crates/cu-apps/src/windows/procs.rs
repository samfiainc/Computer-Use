//! Process facts: image path, display name, AppUserModelID, integrity level, liveness. Paths and
//! names are cached per process (validated against the process creation time so a reused pid
//! is never confused with its predecessor); version resources are cached per path.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cu_core::Pid;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{FILETIME, HANDLE, HWND, WAIT_TIMEOUT};
use windows::Win32::Security::{
    GetTokenInformation, TokenIntegrityLevel, TokenUIAccess, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToBSTR};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    WaitForSingleObject, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};

use super::{ensure_com, from_wide, wide, OwnedHandle};
use crate::winlogic::{self, IntegrityLevel};

/// What the toolkit reports about a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    /// Full Win32 image path, when the process can be opened.
    pub path: Option<String>,
    /// Display name: the packaged app's name, the executable's FileDescription, or its stem.
    pub name: String,
    /// The packaged app's AppUserModelID (`Family_publisher!App`), for packaged processes.
    pub aumid: Option<String>,
}

/// Open a process with `access`.
pub fn open(pid: Pid, access: PROCESS_ACCESS_RIGHTS) -> Option<OwnedHandle> {
    if pid <= 0 {
        return None;
    }
    // SAFETY: plain call; the handle is owned by the returned guard.
    unsafe { OpenProcess(access, false, pid as u32) }.ok().map(OwnedHandle)
}

fn creation_time(h: HANDLE) -> u64 {
    let (mut c, mut e, mut k, mut u) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: valid handle with query rights and valid out pointers.
    match unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) } {
        Ok(()) => (u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime),
        Err(_) => 0,
    }
}

fn image_path_of(h: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` UTF-16 units; the API writes at most that many.
    unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// The process's full image path.
pub fn image_path(pid: Pid) -> Option<String> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    image_path_of(h.0)
}

fn package_aumid(h: HANDLE) -> Option<String> {
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` units.
    let r = unsafe { GetApplicationUserModelId(h, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    (r.0 == 0).then(|| from_wide(&buf)).filter(|s| !s.is_empty())
}

/// Whether the process is still running.
pub fn is_alive(pid: Pid) -> bool {
    match open(pid, PROCESS_SYNCHRONIZE) {
        // SAFETY: valid handle with SYNCHRONIZE access; zero timeout.
        Some(h) => (unsafe { WaitForSingleObject(h.0, 0) }) == WAIT_TIMEOUT,
        // Exists but we may not synchronize with it (protected process): treat as alive if we
        // can still read its image path.
        None => image_path(pid).is_some(),
    }
}

struct Entry {
    created: u64,
    checked: Instant,
    info: Arc<ProcInfo>,
}

/// How long a cached process entry is trusted before its creation time is re-checked.
const RECHECK: Duration = Duration::from_secs(2);

fn cache() -> &'static Mutex<HashMap<Pid, Entry>> {
    static C: OnceLock<Mutex<HashMap<Pid, Entry>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Forget a process (it exited).
pub fn forget(pid: Pid) {
    if let Ok(mut c) = cache().lock() {
        c.remove(&pid);
    }
}

/// Facts about a process, cached. `None` if it cannot be opened at all.
pub fn info(pid: Pid) -> Option<Arc<ProcInfo>> {
    if let Ok(c) = cache().lock() {
        if let Some(e) = c.get(&pid) {
            if e.checked.elapsed() < RECHECK {
                return Some(e.info.clone());
            }
        }
    }
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    let created = creation_time(h.0);
    if let Ok(mut c) = cache().lock() {
        if let Some(e) = c.get_mut(&pid) {
            if e.created == created {
                e.checked = Instant::now();
                return Some(e.info.clone());
            }
        }
    }
    let path = image_path_of(h.0);
    let aumid = package_aumid(h.0);
    let name = aumid
        .as_deref()
        .and_then(super::shell::aumid_display_name)
        .unwrap_or_else(|| path.as_deref().map_or_else(|| format!("pid {pid}"), exe_display_name));
    let info = Arc::new(ProcInfo { path, name, aumid });
    if let Ok(mut c) = cache().lock() {
        if c.len() > 2048 {
            c.clear();
        }
        c.insert(pid, Entry { created, checked: Instant::now(), info: info.clone() });
    }
    Some(info)
}

/// Display name of an executable: its FileDescription, else its stem. Cached per path.
pub fn exe_display_name(path: &str) -> String {
    static NAMES: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let names = NAMES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(n) = names.lock().ok().and_then(|m| m.get(path).cloned()) {
        return n;
    }
    let name = winlogic::app_display_name(file_description(path).as_deref(), path);
    if let Ok(mut m) = names.lock() {
        if m.len() > 1024 {
            m.clear();
        }
        m.insert(path.to_owned(), name.clone());
    }
    name
}

/// The `FileDescription` string of a file's version resource.
pub fn file_description(path: &str) -> Option<String> {
    let w = wide(path);
    // SAFETY: NUL-terminated path.
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(w.as_ptr()), None) };
    if size == 0 {
        return None;
    }
    let mut block = vec![0u8; size as usize];
    // SAFETY: `block` holds `size` bytes.
    unsafe { GetFileVersionInfoW(PCWSTR(w.as_ptr()), None, size, block.as_mut_ptr().cast()) }.ok()?;
    let query = |sub: &str| -> Option<(*const u8, u32)> {
        let sub = wide(sub);
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: `block` is a version-info block; the returned pointer points into it.
        let ok = unsafe { VerQueryValueW(block.as_ptr().cast(), PCWSTR(sub.as_ptr()), &mut ptr, &mut len) };
        (ok.as_bool() && !ptr.is_null() && len > 0).then_some((ptr as *const u8, len))
    };
    let mut langs: Vec<(u16, u16)> = Vec::new();
    if let Some((p, len)) = query("\\VarFileInfo\\Translation") {
        let n = len as usize / 4;
        // SAFETY: the translation table is `len` bytes of (u16 lang, u16 codepage) pairs inside
        // `block`; read unaligned to be safe.
        for i in 0..n {
            let lang = unsafe { std::ptr::read_unaligned(p.add(i * 4) as *const u16) };
            let cp = unsafe { std::ptr::read_unaligned(p.add(i * 4 + 2) as *const u16) };
            langs.push((lang, cp));
        }
    }
    langs.extend([(0x0409, 0x04B0), (0x0409, 0x04E4), (0x0000, 0x04B0)]);
    for (lang, cp) in langs {
        if let Some((p, len)) = query(&format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription")) {
            // SAFETY: `len` UTF-16 units (including the NUL) inside `block`.
            let units: Vec<u16> = (0..len as usize)
                .map(|i| unsafe { std::ptr::read_unaligned((p as *const u16).add(i)) })
                .collect();
            let s = from_wide(&units);
            if !s.trim().is_empty() {
                return Some(s.trim().to_owned());
            }
        }
    }
    None
}

/// A window's explicit AppUserModelID (`PKEY_AppUserModel_ID` in its property store), set by
/// apps such as browsers and by `ApplicationFrameHost` frames for the UWP app they host.
pub fn window_aumid(h: HWND) -> Option<String> {
    ensure_com();
    // SAFETY: COM is initialised; the property store is released on drop; the PROPVARIANT is
    // cleared after conversion.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(h).ok()?;
        let mut value = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let s = PropVariantToBSTR(&value).ok().map(|b| b.to_string());
        let _ = PropVariantClear(&mut value);
        s.filter(|s| !s.is_empty())
    }
}

/// All process ids (`EnumProcesses`), into `out`. False on failure.
pub fn list_pids(out: &mut Vec<u32>) -> bool {
    let mut cap = out.capacity().max(1024);
    loop {
        out.clear();
        out.resize(cap, 0);
        let mut needed = 0u32;
        // SAFETY: `out` holds `cap` u32s.
        if unsafe { EnumProcesses(out.as_mut_ptr(), (cap * 4) as u32, &mut needed) }.is_err() {
            out.clear();
            return false;
        }
        let n = needed as usize / 4;
        if n < cap {
            out.truncate(n);
            return true;
        }
        cap *= 2;
    }
}

fn token_integrity(process: HANDLE) -> Option<(IntegrityLevel, bool)> {
    let mut token = HANDLE::default();
    // SAFETY: valid process handle and out pointer; the token is closed by the guard.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    let token = OwnedHandle(token);
    let mut buf = [0u8; 128];
    let mut len = 0u32;
    // SAFETY: `buf` is large enough for a TOKEN_MANDATORY_LABEL plus its SID.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            buf.len() as u32,
            &mut len,
        )
    }
    .ok()?;
    // SAFETY: the buffer now holds a TOKEN_MANDATORY_LABEL whose SID points inside it; the
    // integrity RID is the last subauthority.
    let rid = unsafe {
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = label.Label.Sid;
        let count = *windows::Win32::Security::GetSidSubAuthorityCount(sid);
        *windows::Win32::Security::GetSidSubAuthority(sid, u32::from(count).saturating_sub(1))
    };
    let mut ui = 0u32;
    // SAFETY: TokenUIAccess is a DWORD.
    let ui_access = unsafe {
        GetTokenInformation(token.0, TokenUIAccess, Some((&mut ui as *mut u32).cast()), 4, &mut len)
    }
    .is_ok()
        && ui != 0;
    Some((IntegrityLevel::from_rid(rid), ui_access))
}

/// The integrity level of a process, if its token can be read (elevated processes can only be
/// inspected by elevated callers; then `None`).
pub fn integrity(pid: Pid) -> Option<IntegrityLevel> {
    let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    token_integrity(h.0).map(|(l, _)| l)
}

/// This process's integrity level and whether it has `uiAccess`.
pub fn own_integrity() -> (IntegrityLevel, bool) {
    static OWN: OnceLock<(IntegrityLevel, bool)> = OnceLock::new();
    // SAFETY: the pseudo-handle of the current process needs no closing.
    *OWN.get_or_init(|| {
        token_integrity(unsafe { GetCurrentProcess() }).unwrap_or((IntegrityLevel::Medium, false))
    })
}

/// Whether this process may drive `pid`'s windows under UIPI. A target whose token we cannot
/// read while we are not elevated is assumed to be elevated (that is the usual reason).
pub fn can_drive(pid: Pid) -> bool {
    let (ours, ui_access) = own_integrity();
    match integrity(pid) {
        Some(target) => winlogic::uipi_allows(ours, target, ui_access),
        None => ui_access || ours >= IntegrityLevel::High,
    }
}
