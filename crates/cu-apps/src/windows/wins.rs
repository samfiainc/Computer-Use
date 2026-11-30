//! The top-level window list, front to back (`EnumWindows` order), and a short-lived
//! process-wide cache of it.
//!
//! Each window costs a handful of user32/DWM calls (no cross-process messages: titles come from
//! the window manager's copy, never `WM_GETTEXT`), so a desktop with ~50 visible windows lists
//! in well under a millisecond; within one agent step the cache serves repeats from memory.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cu_core::{Error, Pid, Result, WindowId, WindowInfo};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetForegroundWindow,
    GetLayeredWindowAttributes, GetWindow, GetWindowDisplayAffinity, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, GA_ROOT, GWL_EXSTYLE,
    GWL_STYLE, GW_OWNER, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA,
};

use super::{dpi, hwnd, procs, window_id};
use crate::window::{SharingState, WindowDetails};
use crate::winlogic::{self, RawWindow, DWM_CLOAKED_SHELL, WS_EX_LAYERED};

/// One listed window with what the backend needs beyond [`WindowDetails`].
#[derive(Debug, Clone)]
pub struct Entry {
    pub details: WindowDetails,
    pub raw: RawWindow,
    /// Passes the Alt+Tab rule ([`winlogic::is_app_window`]).
    pub app_window: bool,
}

impl Entry {
    pub fn pid(&self) -> Pid {
        self.details.info.pid
    }

    pub fn hwnd(&self) -> HWND {
        hwnd(self.details.info.id)
    }
}

unsafe extern "system" fn push_hwnd(h: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `&mut Vec<HWND>` handed to EnumWindows / EnumChildWindows below,
    // alive for the whole enumeration.
    unsafe { (*(data.0 as *mut Vec<HWND>)).push(h) };
    BOOL(1)
}

/// Every top-level window handle, front to back.
pub fn top_level() -> Vec<HWND> {
    let mut out: Vec<HWND> = Vec::with_capacity(512);
    // SAFETY: the callback only pushes into `out`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(push_hwnd), LPARAM(&mut out as *mut _ as isize)) };
    out
}

fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: buffer of the stated length.
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// The window's title from the window manager's copy (never sends `WM_GETTEXT` to another
/// process, so a hung app cannot block it).
pub fn title(h: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: buffer of the stated length.
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn cloaked(h: HWND) -> u32 {
    let mut v = 0u32;
    // SAFETY: DWMWA_CLOAKED writes a DWORD.
    let _ = unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&mut v as *mut u32).cast(), 4) };
    v
}

/// The window's visible frame in physical pixels: DWM's extended frame bounds (without the
/// invisible resize borders), falling back to the window rect.
pub fn frame_phys(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    // SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS writes a RECT.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut r as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if dwm.is_ok() && (r.right > r.left || r.bottom > r.top) {
        return Some(r);
    }
    // SAFETY: valid out pointer.
    unsafe { GetWindowRect(h, &mut r) }.ok().map(|_| r)
}

/// The full window rect in physical pixels (including invisible borders).
pub fn window_rect_phys(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    // SAFETY: valid out pointer.
    unsafe { GetWindowRect(h, &mut r) }.ok().map(|_| r)
}

fn thread_pid(h: HWND) -> Pid {
    let mut pid = 0u32;
    // SAFETY: valid out pointer; a stale handle yields 0.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid as Pid
}

/// For a UWP frame (`ApplicationFrameWindow`, owned by ApplicationFrameHost), the pid of the
/// app whose `CoreWindow` it hosts; `None` while the app is suspended or minimized and the
/// core window is parked elsewhere.
fn hosted_pid(frame: HWND, host: Pid) -> Option<Pid> {
    let mut children: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `children`.
    let _ =
        unsafe { EnumChildWindows(Some(frame), Some(push_hwnd), LPARAM(&mut children as *mut _ as isize)) };
    children.into_iter().map(thread_pid).find(|&p| p != host && p > 0)
}

/// The pid that owns a top-level window, seeing through ApplicationFrameHost to the UWP app.
pub fn owner_pid(h: HWND) -> Pid {
    let pid = thread_pid(h);
    if class_name(h) == "ApplicationFrameWindow" {
        return hosted_pid(h, pid).unwrap_or(pid);
    }
    pid
}

/// The foreground window's top-level ancestor, if any.
pub fn foreground() -> Option<HWND> {
    // SAFETY: plain calls; null when no window is in the foreground (e.g. the secure desktop).
    let h = unsafe { GetForegroundWindow() };
    if h.0.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(h, GA_ROOT) };
    Some(if root.0.is_null() { h } else { root })
}

/// The top-level window the OS would deliver a click at `p` (global points) to.
pub fn window_from_point(p: cu_core::Point) -> Option<HWND> {
    let pt = dpi::to_physical_point(p);
    // SAFETY: plain queries.
    let h = unsafe { windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(pt) };
    if h.0.is_null() {
        return None;
    }
    let root = unsafe { GetAncestor(h, GA_ROOT) };
    Some(if root.0.is_null() { h } else { root })
}

/// The frontmost app's pid (owner of the foreground window).
pub fn front_pid() -> Option<Pid> {
    foreground().map(owner_pid).filter(|&p| p > 0)
}

/// Per-snapshot memo of the app identity of each pid.
#[derive(Default)]
struct Ctx {
    apps: HashMap<Pid, (String, Option<String>)>,
}

/// pid -> (image path, explicit window AUMID); the path guards against pid reuse.
type AumidCache = Mutex<Option<HashMap<Pid, (Option<String>, Option<String>)>>>;
static WINDOW_AUMIDS: AumidCache = Mutex::new(None);

/// The app identity (display name, bundle id) of `pid`, given one of its app windows.
/// bundle id = packaged AUMID, else the window's explicit AUMID, else the image path.
fn app_identity(pid: Pid, h: HWND, app_window: bool, ctx: &mut Ctx) -> (String, Option<String>) {
    if let Some(v) = ctx.apps.get(&pid) {
        return v.clone();
    }
    let info = procs::info(pid);
    let mut name = info.as_ref().map_or_else(|| format!("pid {pid}"), |i| i.name.clone());
    let mut bundle = info.as_ref().and_then(|i| i.aumid.clone());
    if bundle.is_none() && app_window {
        let path = info.as_ref().and_then(|i| i.path.clone());
        let cached = WINDOW_AUMIDS
            .lock()
            .ok()
            .and_then(|c| c.as_ref().and_then(|m| m.get(&pid).cloned()))
            .filter(|(p, _)| *p == path)
            .map(|(_, a)| a);
        let aumid = match cached {
            Some(a) => a,
            None => {
                let a = procs::window_aumid(h);
                if let Ok(mut c) = WINDOW_AUMIDS.lock() {
                    let m = c.get_or_insert_with(HashMap::new);
                    if m.len() > 1024 {
                        m.clear();
                    }
                    m.insert(pid, (path, a.clone()));
                }
                a
            }
        };
        if let Some(a) = aumid {
            if info.as_ref().is_some_and(|i| procs_is_frame_host(i)) {
                if let Some(n) = super::shell::aumid_display_name(&a) {
                    name = n;
                }
            }
            bundle = Some(a);
        }
    }
    if bundle.is_none() {
        bundle = info.as_ref().and_then(|i| i.path.clone());
    }
    let v = (name, bundle);
    if app_window {
        ctx.apps.insert(pid, v.clone());
    }
    v
}

fn procs_is_frame_host(i: &procs::ProcInfo) -> bool {
    i.path.as_deref().is_some_and(|p| winlogic::exe_stem(p).eq_ignore_ascii_case("ApplicationFrameHost"))
}

fn describe(h: HWND, on_screen_only: bool, ctx: &mut Ctx) -> Option<Entry> {
    // SAFETY (whole function): plain user32/DWM queries on a window handle; a window destroyed
    // meanwhile just yields zeros/errors, which are handled.
    let visible = unsafe { IsWindowVisible(h) }.as_bool();
    if on_screen_only && !visible {
        return None;
    }
    let minimized = unsafe { IsIconic(h) }.as_bool();
    if on_screen_only && minimized {
        return None;
    }
    let cloak = if visible { cloaked(h) } else { 0 };
    if on_screen_only && cloak != 0 {
        return None;
    }
    let style = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongW(h, GWL_EXSTYLE) } as u32;
    let owned = unsafe { GetWindow(h, GW_OWNER) }.is_ok_and(|o| !o.0.is_null());
    let raw = RawWindow { class: class_name(h), style, ex_style, visible, minimized, cloaked: cloak, owned };
    let phys = if visible { frame_phys(h) } else { window_rect_phys(h) }?;
    let bounds = dpi::to_logical(&phys);
    let on_screen = winlogic::on_screen(&raw, &bounds);
    if on_screen_only && !on_screen {
        return None;
    }
    let app_window = winlogic::is_app_window(&raw);
    let host_pid = thread_pid(h);
    if host_pid <= 0 {
        return None;
    }
    let pid = if raw.class == "ApplicationFrameWindow" {
        hosted_pid(h, host_pid).unwrap_or(host_pid)
    } else {
        host_pid
    };
    let (app_name, bundle_id) = if raw.class == "ApplicationFrameWindow" && pid == host_pid {
        // A UWP frame whose app is suspended or minimized: one host process serves many apps,
        // so identify this frame by its own AppUserModelID, never by the shared pid.
        let aumid = procs::window_aumid(h);
        let name = aumid.as_deref().and_then(super::shell::aumid_display_name);
        (name.unwrap_or_else(|| title(h)), aumid)
    } else {
        app_identity(pid, h, app_window, ctx)
    };
    let alpha = if ex_style & WS_EX_LAYERED != 0 {
        let mut a = 255u8;
        let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
        let ok = unsafe { GetLayeredWindowAttributes(h, None, Some(&mut a), Some(&mut flags)) }.is_ok();
        if ok && flags.0 & LWA_ALPHA.0 != 0 {
            f64::from(a) / 255.0
        } else {
            1.0
        }
    } else {
        1.0
    };
    let sharing = if on_screen {
        let mut affinity = 0u32;
        match unsafe { GetWindowDisplayAffinity(h, &mut affinity) } {
            Ok(()) if affinity == 0 => SharingState::ReadOnly,
            Ok(()) => SharingState::None,
            Err(_) => SharingState::Unknown,
        }
    } else {
        SharingState::Unknown
    };
    let on_active_space = if on_screen {
        Some(true)
    } else if cloak & DWM_CLOAKED_SHELL != 0 && app_window {
        Some(false)
    } else if app_window && minimized {
        super::sys::on_current_desktop(h)
    } else {
        None
    };
    let info = WindowInfo {
        id: window_id(h),
        pid,
        app_name,
        title: title(h),
        bounds,
        layer: winlogic::layer_for(&raw),
        on_screen,
    };
    Some(Entry {
        details: WindowDetails { info, alpha, sharing, bundle_id, on_active_space, memory_usage: None },
        raw,
        app_window,
    })
}

/// The app identity (display name, bundle id) of `pid` given one of its windows, from the
/// same caches the window list uses.
pub fn app_identity_of(pid: Pid, h: HWND) -> (String, Option<String>) {
    app_identity(pid, h, true, &mut Ctx::default())
}

fn quick_raw(h: HWND) -> RawWindow {
    // SAFETY: plain user32 queries.
    unsafe {
        RawWindow {
            class: class_name(h),
            style: GetWindowLongW(h, GWL_STYLE) as u32,
            ex_style: GetWindowLongW(h, GWL_EXSTYLE) as u32,
            visible: IsWindowVisible(h).as_bool(),
            minimized: IsIconic(h).as_bool(),
            cloaked: 0,
            owned: GetWindow(h, GW_OWNER).is_ok_and(|o| !o.0.is_null()),
        }
    }
}

/// Whether `pid` shows an on-screen app window (visible, not minimized, not cloaked). Cheaper
/// than a full snapshot: only windows of that pid are examined.
pub fn pid_has_window(pid: Pid) -> bool {
    top_level().into_iter().any(|h| {
        // SAFETY: plain query.
        if !unsafe { IsWindowVisible(h) }.as_bool() || owner_pid(h) != pid {
            return false;
        }
        let mut raw = quick_raw(h);
        raw.cloaked = cloaked(h);
        !raw.minimized && raw.cloaked == 0 && winlogic::is_app_window(&raw)
    })
}

/// Whether `pid` owns any visible top-level window (minimized or not).
pub fn pid_has_any_visible_window(pid: Pid) -> bool {
    top_level().into_iter().any(|h| {
        // SAFETY: plain query.
        unsafe { IsWindowVisible(h) }.as_bool() && owner_pid(h) == pid
    })
}

/// Enumerate now (no cache). `on_screen_only` skips invisible, minimized and cloaked windows
/// before doing any per-window work beyond two cheap checks.
pub fn snapshot(on_screen_only: bool) -> Vec<Entry> {
    dpi::ensure();
    let mut ctx = Ctx::default();
    let mut list: Vec<Entry> =
        top_level().into_iter().filter_map(|h| describe(h, on_screen_only, &mut ctx)).collect();
    // A pid's helper windows (tooltips, popups) can come before its first app window in
    // z-order; give every window of an app the identity its app windows established.
    for e in &mut list {
        let is_frame = e.raw.class == "ApplicationFrameWindow";
        if let (false, Some((name, bundle))) = (is_frame, ctx.apps.get(&e.details.info.pid)) {
            e.details.info.app_name.clone_from(name);
            e.details.bundle_id.clone_from(bundle);
        }
    }
    list
}

/// Whether `h` is a live window.
pub fn is_window(h: HWND) -> bool {
    // SAFETY: IsWindow accepts any value.
    unsafe { IsWindow(Some(h)) }.as_bool()
}

/// One window by id, on screen or not.
pub fn window(id: WindowId) -> Result<Entry> {
    dpi::ensure();
    let h = hwnd(id);
    // SAFETY: IsWindow accepts any value.
    if id.0 == 0 || !unsafe { IsWindow(Some(h)) }.as_bool() {
        return Err(Error::NotFound(format!("window {}", id.0)));
    }
    describe(h, false, &mut Ctx::default()).ok_or_else(|| Error::NotFound(format!("window {}", id.0)))
}

// ---- cache ---------------------------------------------------------------------------------

struct Cached {
    at: Instant,
    epoch: u64,
    list: Arc<Vec<Entry>>,
}

static EPOCH: AtomicU64 = AtomicU64::new(0);
static CACHE: Mutex<[Option<Cached>; 2]> = Mutex::new([None, None]);
static REFRESH: Mutex<()> = Mutex::new(());

/// Drop every cached list (one atomic increment).
pub fn invalidate() {
    EPOCH.fetch_add(1, Ordering::AcqRel);
}

fn fresh(slot: usize, max_age: Duration) -> Option<Arc<Vec<Entry>>> {
    if max_age.is_zero() {
        return None;
    }
    let cache = CACHE.lock().ok()?;
    let c = cache[slot].as_ref()?;
    (c.epoch == EPOCH.load(Ordering::Acquire) && c.at.elapsed() <= max_age).then(|| c.list.clone())
}

/// The window list, from cache if younger than `max_age` and not invalidated since.
/// Concurrent misses are coalesced into one enumeration.
pub fn get(on_screen_only: bool, max_age: Duration) -> Arc<Vec<Entry>> {
    let slot = usize::from(on_screen_only);
    if let Some(l) = fresh(slot, max_age) {
        return l;
    }
    let _one = REFRESH.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(l) = fresh(slot, max_age) {
        return l;
    }
    refresh_locked(on_screen_only)
}

/// Enumerate now and replace the cached list.
pub fn refresh(on_screen_only: bool) -> Arc<Vec<Entry>> {
    let _one = REFRESH.lock().unwrap_or_else(|p| p.into_inner());
    refresh_locked(on_screen_only)
}

fn refresh_locked(on_screen_only: bool) -> Arc<Vec<Entry>> {
    let epoch = EPOCH.load(Ordering::Acquire);
    let list = Arc::new(snapshot(on_screen_only));
    if let Ok(mut c) = CACHE.lock() {
        c[usize::from(on_screen_only)] = Some(Cached { at: Instant::now(), epoch, list: list.clone() });
        if !on_screen_only {
            // The full list contains the on-screen one: serve on-screen queries from it too.
            let on: Vec<Entry> = list.iter().filter(|e| e.details.info.on_screen).cloned().collect();
            c[1] = Some(Cached { at: Instant::now(), epoch, list: Arc::new(on) });
        }
    }
    list
}
