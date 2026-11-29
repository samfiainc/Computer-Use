//! Thin wrappers over libproc (public, `<libproc.h>`), runtime symbol lookup, and the few
//! private or deprecated calls this crate can use as fallbacks. Everything resolved with
//! `dlsym` degrades to `None` if Apple removes the symbol, instead of failing to link.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::OnceLock;

use cu_core::Pid;

const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;
const PROC_ALL_PIDS: u32 = 1;

/// Look up a C symbol in everything already loaded and cast it to the fn-pointer type `F`.
///
/// # Safety
/// `F` must be an `extern "C"` function pointer type matching the symbol's real signature.
unsafe fn lookup<F: Copy>(name: &CStr) -> Option<F> {
    assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
    // SAFETY: dlsym is thread-safe; `name` is NUL-terminated.
    let p = unsafe { libc::dlsym(RTLD_DEFAULT, name.as_ptr()) };
    // SAFETY: caller guarantees `F` is the right fn-pointer type; sizes checked above.
    (!p.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, F>(&p) })
}

macro_rules! dyn_fn {
    ($(#[$m:meta])* fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty = $sym:literal;) => {
        $(#[$m])*
        #[allow(non_snake_case)]
        pub fn $name() -> Option<unsafe extern "C" fn($($ty),*) -> $ret> {
            static CELL: OnceLock<Option<unsafe extern "C" fn($($ty),*) -> $ret>> = OnceLock::new();
            // SAFETY: the signature below matches the documented / reverse-engineered one.
            *CELL.get_or_init(|| unsafe { lookup(CStr::from_bytes_with_nul($sym).ok()?) })
        }
    };
}

/// Every pid on the system, sorted ascending (one `proc_listpids` syscall, ~25 µs for ~1200
/// processes). Reuses `out`'s allocation. Returns `false` if the call failed.
pub fn list_pids(out: &mut Vec<Pid>) -> bool {
    if out.capacity() < 2048 {
        out.reserve(2048 - out.len());
    }
    loop {
        out.clear();
        let cap = out.capacity();
        let bytes = (cap * std::mem::size_of::<Pid>()) as c_int;
        // SAFETY: the buffer has room for `cap` pids; the kernel writes at most `bytes` bytes.
        let n = unsafe { libc::proc_listpids(PROC_ALL_PIDS, 0, out.as_mut_ptr().cast(), bytes) };
        if n <= 0 {
            return false;
        }
        let count = n as usize / std::mem::size_of::<Pid>();
        if count >= cap {
            out.reserve(cap * 2);
            continue;
        }
        // SAFETY: the kernel initialised `count` entries.
        unsafe { out.set_len(count) };
        out.retain(|&p| p > 0);
        out.sort_unstable();
        out.dedup();
        return true;
    }
}

/// The executable path of a process (`proc_pidpath`).
pub fn pid_path(pid: Pid) -> Option<String> {
    let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is PROC_PIDPATHINFO_MAXSIZE bytes long.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
}

/// Selected fields of `proc_bsdinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BsdInfo {
    pub ppid: Pid,
    pub uid: u32,
    /// Process start time (seconds, microseconds since the epoch). With the pid it uniquely
    /// identifies a process instance.
    pub start: (u64, u64),
    pub name: String,
}

pub fn bsd_info(pid: Pid) -> Option<BsdInfo> {
    // SAFETY: proc_bsdinfo is plain old data; zeroed is a valid value.
    let mut bi: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as c_int;
    // SAFETY: `bi` is a valid, correctly sized out-buffer.
    let n = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut bi as *mut libc::proc_bsdinfo).cast(), size)
    };
    if n != size {
        return None;
    }
    let cstr = |b: &[c_char]| {
        let bytes: Vec<u8> = b.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let name = cstr(&bi.pbi_name);
    Some(BsdInfo {
        ppid: bi.pbi_ppid as Pid,
        uid: bi.pbi_uid,
        start: (bi.pbi_start_tvsec, bi.pbi_start_tvusec),
        name: if name.is_empty() { cstr(&bi.pbi_comm) } else { name },
    })
}

dyn_fn! {
    /// PRIVATE (libsystem, used by Apple's own tools): the pid TCC attributes a process's
    /// privacy permissions to.
    fn responsibility_get_pid_responsible_for_pid_fn(pid: Pid) -> Pid = b"responsibility_get_pid_responsible_for_pid\0";
}

/// PRIVATE API: the "responsible" process of `pid` — the one macOS privacy (TCC) checks are
/// attributed to. `None` if the symbol is missing or the call fails.
pub fn responsible_pid(pid: Pid) -> Option<Pid> {
    let f = responsibility_get_pid_responsible_for_pid_fn()?;
    // SAFETY: takes a pid by value; returns a pid or a negative value on failure.
    let r = unsafe { f(pid) };
    (r > 0).then_some(r)
}

dyn_fn! {
    /// PRIVATE (HIServices, used by every window manager on macOS): the `CGWindowID` behind an AX
    /// window element. `AXError _AXUIElementGetWindow(AXUIElementRef, CGWindowID *)`.
    fn ax_element_window_fn(element: *const c_void, out: *mut u32) -> i32 = b"_AXUIElementGetWindow\0";
}

// ---------------------------------------------------------------------------------------------
// Process Manager (deprecated since 10.9, still shipped). Last-resort fallback only.

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Psn {
    high: u32,
    low: u32,
}

dyn_fn! { fn GetFrontProcess(psn: *mut Psn) -> i16 = b"GetFrontProcess\0"; }
dyn_fn! { fn GetProcessPID(psn: *const Psn, pid: *mut Pid) -> i32 = b"GetProcessPID\0"; }
dyn_fn! { fn GetProcessForPID(pid: Pid, psn: *mut Psn) -> i32 = b"GetProcessForPID\0"; }
dyn_fn! { fn IsProcessVisible(psn: *const Psn) -> u8 = b"IsProcessVisible\0"; }

/// DEPRECATED API (Process Manager `GetFrontProcess`): the frontmost app's pid, straight from
/// LaunchServices (~1.5 µs) — accurate without a main run loop, which no supported API is.
pub fn legacy_front_pid() -> Option<Pid> {
    let (front, to_pid) = (GetFrontProcess()?, GetProcessPID()?);
    let mut psn = Psn::default();
    let mut pid: Pid = 0;
    // SAFETY: both out-pointers are valid for writes.
    let ok = unsafe { front(&mut psn) == 0 && to_pid(&psn, &mut pid) == 0 };
    (ok && pid > 0).then_some(pid)
}

/// DEPRECATED API (Process Manager `IsProcessVisible`): whether an app is hidden, fresh even
/// without a main run loop. `None` if unavailable or `pid` is not an app.
pub fn legacy_is_hidden(pid: Pid) -> Option<bool> {
    let (for_pid, visible) = (GetProcessForPID()?, IsProcessVisible()?);
    let mut psn = Psn::default();
    // SAFETY: valid out-pointer; a PSN for a dead process just reports "not visible".
    unsafe { (for_pid(pid, &mut psn) == 0).then(|| visible(&psn) == 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_this_process() {
        let mut pids = Vec::new();
        assert!(list_pids(&mut pids));
        let me = std::process::id() as Pid;
        assert!(pids.binary_search(&me).is_ok());
        assert!(pids.windows(2).all(|w| w[0] < w[1]));
        let info = bsd_info(me).unwrap();
        assert!(info.ppid > 0);
        assert!(info.start.0 > 0);
        assert!(pid_path(me).is_some_and(|p| p.starts_with('/')));
        assert!(bsd_info(-1).is_none());
    }

    #[test]
    fn optional_symbols_resolve_without_crashing() {
        // Whatever the OS ships, these must not panic; on current macOS they resolve.
        let _ = responsible_pid(std::process::id() as Pid);
        let _ = legacy_front_pid();
        let _ = legacy_is_hidden(1);
    }
}
