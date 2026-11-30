//! The change monitor: one thread we own, pumping messages, that feeds the process-wide
//! [`ChangeSource`] and keeps caches honest.
//!
//! * Always: an out-of-context WinEvent hook for `EVENT_SYSTEM_FOREGROUND` and
//!   `EVENT_SYSTEM_MINIMIZESTART/END`, so frontmost changes are reported the moment they happen
//!   (and listeners registered with [`crate::Apps::on_frontmost_change`] run on this thread),
//!   and a hidden window that hears `WM_DISPLAYCHANGE` / `WM_SETTINGCHANGE` / `WM_DPICHANGED`
//!   and drops the monitor cache.
//! * App and watched-process exits arrive through thread-pool waits on the process handles
//!   (`RegisterWaitForSingleObject`), the equivalent of kqueue `NOTE_EXIT`: instant, free while
//!   idle.
//! * While someone is interested in windows or apps, hooks for `EVENT_OBJECT_CREATE / DESTROY /
//!   SHOW / HIDE / REORDER / LOCATIONCHANGE / CLOAKED / UNCLOAKED` on top-level windows mark the
//!   window list dirty; the thread then re-lists windows (coalescing bursts, at most every
//!   [`MIN_RESCAN`]) and diffs them. A poll at the poll interval backs the hooks up (events of
//!   elevated windows, missed events) and diffs the process list for [`ChangeMask::PROCESSES`].
//!   With no interest those hooks are removed and the thread sleeps in `MsgWaitForMultipleObjects`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use cu_core::{AppInfo, Error, Pid, Result};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThreadId, RegisterWaitForSingleObject, UnregisterWaitEx, INFINITE, PROCESS_SYNCHRONIZE,
    WT_EXECUTEONLYONCE,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetAncestor, GetDesktopWindow,
    MsgWaitForMultipleObjectsEx, PeekMessageW, PostThreadMessageW, RegisterClassW, TranslateMessage,
    GA_PARENT, MSG, MWMO_INPUTAVAILABLE, PEEK_MESSAGE_REMOVE_TYPE, PM_REMOVE, QS_ALLINPUT, WINDOW_EX_STYLE,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_SETTINGCHANGE, WNDCLASSW, WS_POPUP,
};

use super::{dpi, procs, wide, wins, OwnedHandle};
use crate::changes::{self, Change, ChangeMask, ChangeSource};
use crate::window::signature;
use crate::FrontmostListener;

/// Default poll interval while someone is interested.
pub const DEFAULT_POLL: Duration = Duration::from_millis(100);
const MIN_POLL: Duration = Duration::from_millis(5);
/// Minimum spacing of event-triggered window re-lists (a window drag fires hundreds of
/// location events per second).
pub const MIN_RESCAN: Duration = Duration::from_millis(10);

const WM_INTEREST: u32 = WM_APP + 1;

const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
const EVENT_OBJECT_CREATE: u32 = 0x8000;
const EVENT_OBJECT_DESTROY: u32 = 0x8001;
const EVENT_OBJECT_REORDER: u32 = 0x8004;
const EVENT_OBJECT_LOCATIONCHANGE: u32 = 0x800B;
const EVENT_OBJECT_CLOAKED: u32 = 0x8017;
const EVENT_OBJECT_UNCLOAKED: u32 = 0x8018;
const OBJID_WINDOW: i32 = 0;
const CHILDID_SELF: i32 = 0;

struct Wait {
    wait: HANDLE,
    _process: OwnedHandle,
}

// SAFETY: wait handles and process handles are kernel handles usable from any thread.
unsafe impl Send for Wait {}

#[derive(Default)]
struct State {
    front: Option<Pid>,
    /// Apps we have announced (or seeded silently), with their hidden state.
    apps: HashMap<Pid, bool>,
    apps_seeded: bool,
    window_sig: Option<u64>,
    /// Sorted pid list of the last process scan.
    procs: Vec<u32>,
    procs_seeded: bool,
    watched: HashSet<Pid>,
    waits: HashMap<Pid, Wait>,
}

pub struct Monitor {
    source: ChangeSource,
    state: Mutex<State>,
    interest: AtomicU32,
    poll_us: AtomicU64,
    thread_id: AtomicU32,
    live: AtomicBool,
    dirty: AtomicBool,
    generation: AtomicU64,
    listeners: Mutex<Vec<FrontmostListener>>,
}

impl Monitor {
    /// The process-wide monitor; starts its thread on first use.
    pub fn get() -> &'static Monitor {
        static M: OnceLock<Monitor> = OnceLock::new();
        static START: std::sync::Once = std::sync::Once::new();
        static RUNNING: AtomicBool = AtomicBool::new(false);
        let m = M.get_or_init(|| Monitor {
            source: changes::global().clone(),
            state: Mutex::new(State::default()),
            interest: AtomicU32::new(0),
            poll_us: AtomicU64::new(DEFAULT_POLL.as_micros() as u64),
            thread_id: AtomicU32::new(0),
            live: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            listeners: Mutex::new(Vec::new()),
        });
        START.call_once(|| {
            let spawned = std::thread::Builder::new().name("cu-apps-monitor".into()).spawn(move || m.run());
            RUNNING.store(spawned.is_ok(), Ordering::Release);
        });
        if RUNNING.load(Ordering::Acquire) {
            m.source.set_interest_hook(move |mask| m.set_interest(mask));
        }
        m
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn interest(&self) -> ChangeMask {
        ChangeMask(self.interest.load(Ordering::Acquire))
    }

    pub fn poll_interval(&self) -> Duration {
        Duration::from_micros(self.poll_us.load(Ordering::Relaxed))
    }

    pub fn set_poll_interval(&self, every: Duration) {
        self.poll_us.store(every.max(MIN_POLL).as_micros() as u64, Ordering::Relaxed);
        self.wake();
    }

    /// Whether the WinEvent hooks are installed (frontmost changes are being observed).
    pub fn is_live(&self) -> bool {
        self.live.load(Ordering::Acquire)
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn add_listener(&self, l: FrontmostListener) {
        if let Ok(mut v) = self.listeners.lock() {
            v.push(l);
        }
    }

    fn wake(&self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            // SAFETY: plain call; a dead thread just makes it fail.
            let _ = unsafe { PostThreadMessageW(tid, WM_INTEREST, WPARAM(0), LPARAM(0)) };
        }
    }

    fn set_interest(&self, mask: ChangeMask) {
        let old = ChangeMask(self.interest.swap(mask.0, Ordering::AcqRel));
        let added = ChangeMask(mask.0 & !old.0);
        if !added.is_empty() {
            self.seed(added);
        }
        self.wake();
    }

    /// Learn the current state of newly watched categories silently, so the first poll only
    /// reports real changes.
    fn seed(&self, added: ChangeMask) {
        if added.intersects(ChangeMask::WINDOWS) {
            let list = wins::refresh(false);
            let sig = signature(list.iter().filter(|e| e.details.info.on_screen).map(|e| &e.details));
            self.lock().window_sig = Some(sig);
        }
        if added.intersects(ChangeMask::PROCESSES) {
            let mut pids = Vec::new();
            if procs::list_pids(&mut pids) {
                pids.sort_unstable();
                let mut st = self.lock();
                st.procs = pids;
                st.procs_seeded = true;
            }
        }
        if added.intersects(ChangeMask::FRONTMOST) {
            let front = wins::front_pid();
            self.lock().front = front;
        }
    }

    fn emit_all(&self, changes: Vec<Change>) {
        for c in changes {
            self.source.emit(c);
        }
    }

    // ---- entry points ---------------------------------------------------------------------

    fn on_front(&self, pid: Pid) {
        wins::invalidate();
        let changed = self.lock().front.replace(pid) != Some(pid);
        if !changed {
            return;
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.source.emit(Change::FrontmostChanged { pid });
        let listeners: Vec<FrontmostListener> = self.listeners.lock().map(|l| l.clone()).unwrap_or_default();
        if !listeners.is_empty() {
            if let Ok(info) = super::control::frontmost_app() {
                for l in listeners {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| l(&info)));
                }
            }
        }
    }

    /// A process exited (thread-pool wait callback).
    fn on_exit(&self, pid: Pid) {
        procs::forget(pid);
        wins::invalidate();
        let mut out = Vec::new();
        let wait = {
            let mut st = self.lock();
            if st.apps.remove(&pid).is_some() {
                out.push(Change::AppTerminated { pid });
            }
            let in_scan = match st.procs.binary_search(&(pid as u32)) {
                Ok(i) => {
                    st.procs.remove(i);
                    true
                }
                Err(_) => false,
            };
            if st.watched.remove(&pid) || (in_scan && self.interest().contains(ChangeMask::PROCESSES)) {
                out.push(Change::ProcessExited { pid });
            }
            if st.front == Some(pid) {
                st.front = None;
            }
            st.waits.remove(&pid)
        };
        if let Some(w) = wait {
            // SAFETY: the wait fired (WT_EXECUTEONLYONCE); unregistering without a completion
            // event does not block, so it is allowed from inside the callback.
            let _ = unsafe { UnregisterWaitEx(w.wait, None) };
        }
        self.emit_all(out);
    }

    /// Start waiting for `pid` to exit (idempotent). Must not be called with the state lock.
    fn watch_exit(&self, pid: Pid) -> Result<()> {
        let mut st = self.lock();
        if st.waits.contains_key(&pid) {
            return Ok(());
        }
        let Some(process) = procs::open(pid, PROCESS_SYNCHRONIZE) else {
            drop(st);
            if !procs::is_alive(pid) {
                self.on_exit(pid);
                return Ok(());
            }
            return Err(super::last_error(&format!("waiting for pid {pid}")));
        };
        let mut wait = HANDLE::default();
        // SAFETY: valid process handle kept alive in `st.waits` until the wait is
        // unregistered; the callback receives the pid by value as its context. The state lock
        // is held while registering, so the callback (which takes it) sees the entry.
        unsafe {
            RegisterWaitForSingleObject(
                &mut wait,
                process.0,
                Some(exit_callback),
                Some(pid as isize as *const core::ffi::c_void),
                INFINITE,
                WT_EXECUTEONLYONCE,
            )
        }
        .map_err(|e| super::com_error(&e, &format!("waiting for pid {pid}")))?;
        st.waits.insert(pid, Wait { wait, _process: process });
        Ok(())
    }

    /// Report this process's exit as [`Change::ProcessExited`] the moment it happens.
    pub fn watch_process(&self, pid: Pid) -> Result<()> {
        if pid <= 0 {
            return Err(Error::InvalidArgument(format!("invalid pid {pid}")));
        }
        self.lock().watched.insert(pid);
        self.watch_exit(pid)
    }

    /// Fold an app list (from [`super::control::running_apps`]) into the known set: new apps
    /// are announced (once the set is seeded) and watched for exit.
    pub fn absorb_apps(&self, apps: &[AppInfo]) {
        let mut out = Vec::new();
        let mut new = Vec::new();
        {
            let mut st = self.lock();
            let seeded = st.apps_seeded;
            for a in apps {
                match st.apps.insert(a.pid, a.hidden) {
                    None => {
                        new.push(a.pid);
                        if seeded {
                            out.push(Change::AppLaunched { pid: a.pid });
                        }
                    }
                    Some(was) if was != a.hidden && seeded => out.push(if a.hidden {
                        Change::AppHidden { pid: a.pid }
                    } else {
                        Change::AppUnhidden { pid: a.pid }
                    }),
                    Some(_) => {}
                }
            }
            st.apps_seeded = true;
            // Apps we could not attach an exit wait to (e.g. protected processes) are noticed
            // here instead: gone from the list and no longer running.
            let unwatched_gone: Vec<Pid> = st
                .apps
                .keys()
                .copied()
                .filter(|p| !st.waits.contains_key(p) && !apps.iter().any(|a| a.pid == *p))
                .collect();
            for pid in unwatched_gone {
                if !procs::is_alive(pid) {
                    st.apps.remove(&pid);
                    out.push(Change::AppTerminated { pid });
                }
            }
        }
        for pid in new {
            let _ = self.watch_exit(pid);
        }
        self.emit_all(out);
    }

    // ---- the thread -----------------------------------------------------------------------

    fn rescan(&self) {
        let interest = self.interest();
        let mut out = Vec::new();
        if interest.intersects(ChangeMask::FRONTMOST) {
            if let Some(pid) = wins::front_pid() {
                self.on_front(pid);
            }
        }
        if interest.intersects(ChangeMask::WINDOWS | ChangeMask::APPS) {
            let list = wins::refresh(false);
            if interest.intersects(ChangeMask::WINDOWS) {
                let sig = signature(list.iter().filter(|e| e.details.info.on_screen).map(|e| &e.details));
                let mut st = self.lock();
                if st.window_sig.replace(sig).is_some_and(|old| old != sig) {
                    out.push(Change::WindowsChanged);
                }
            }
            if interest.intersects(ChangeMask::APPS) {
                if let Ok(apps) = super::control::running_apps(false) {
                    // `running_apps` already folded the list in; terminations come from waits.
                    let _ = apps;
                }
            }
        }
        if interest.intersects(ChangeMask::PROCESSES) {
            let mut pids = Vec::new();
            if procs::list_pids(&mut pids) {
                pids.sort_unstable();
                let mut st = self.lock();
                if st.procs_seeded {
                    let (mut added, mut removed) = (Vec::new(), Vec::new());
                    changes::diff_sorted(&st.procs, &pids, &mut added, &mut removed);
                    out.extend(added.iter().map(|&p| Change::ProcessLaunched { pid: p as Pid }));
                    for p in removed {
                        let pid = p as Pid;
                        st.watched.remove(&pid);
                        out.push(Change::ProcessExited { pid });
                    }
                }
                st.procs = pids;
                st.procs_seeded = true;
            }
        }
        self.emit_all(out);
    }

    fn run(&self) {
        dpi::ensure();
        let _display_window = create_display_window();
        let mut base = Hooks::default();
        base.add(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND);
        base.add(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND);
        self.live.store(!base.0.is_empty(), Ordering::Release);
        // Publish the thread id only now that the thread has a message queue (created by the
        // user32 calls above), so a wake-up posted by `set_interest` is never lost.
        let mut msg = MSG::default();
        // SAFETY: forces the queue into existence (no-op if it exists); removes nothing.
        let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PEEK_MESSAGE_REMOVE_TYPE(0)) };
        // SAFETY: plain query.
        self.thread_id.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        // Learn the current front app and apps up front so their exits are reported at once.
        self.lock().front = wins::front_pid();
        let _ = super::control::running_apps(false);

        let mut object_hooks = Hooks::default();
        let mut next_poll: Option<Instant> = None;
        let mut last_rescan = Instant::now().checked_sub(MIN_RESCAN).unwrap_or_else(Instant::now);
        loop {
            let interest = self.interest();
            let wants_objects = interest.intersects(ChangeMask::WINDOWS | ChangeMask::APPS);
            if wants_objects && object_hooks.0.is_empty() {
                object_hooks.add(EVENT_OBJECT_CREATE, EVENT_OBJECT_REORDER);
                object_hooks.add(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE);
                object_hooks.add(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED);
            } else if !wants_objects && !object_hooks.0.is_empty() {
                object_hooks = Hooks::default();
            }
            let now = Instant::now();
            if interest.is_empty() {
                next_poll = None;
            } else if next_poll.is_none() {
                next_poll = Some(now + self.poll_interval());
            }
            let dirty = self.dirty.load(Ordering::Acquire) && wants_objects;
            let mut wake_at = next_poll;
            if dirty {
                let at = last_rescan + MIN_RESCAN;
                wake_at = Some(wake_at.map_or(at, |w| w.min(at)));
            }
            let timeout = wake_at.map_or(INFINITE, |w| {
                w.saturating_duration_since(now).as_millis().min(u128::from(INFINITE - 1)) as u32
            });
            // SAFETY: no handles; waits for any message or the timeout.
            unsafe { MsgWaitForMultipleObjectsEx(None, timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE) };
            // SAFETY: standard message pump on this thread; WinEvent callbacks run inside it.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.hwnd.0.is_null() && msg.message == WM_INTEREST {
                        continue; // the loop re-reads interest and the poll interval
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let now = Instant::now();
            let poll_due = next_poll.is_some_and(|p| now >= p);
            let dirty =
                self.dirty.load(Ordering::Acquire) && wants_objects && now >= last_rescan + MIN_RESCAN;
            if poll_due || dirty {
                self.dirty.store(false, Ordering::Release);
                last_rescan = now;
                self.rescan();
                if poll_due {
                    next_poll = Some(now + self.poll_interval());
                }
            }
        }
    }
}

/// WinEvent hooks owned by the monitor thread, removed on drop.
#[derive(Default)]
struct Hooks(Vec<HWINEVENTHOOK>);

impl Hooks {
    fn add(&mut self, min: u32, max: u32) {
        // SAFETY: out-of-context hook with a static callback; it is delivered on this thread
        // while it pumps messages.
        let h = unsafe {
            SetWinEventHook(
                min,
                max,
                None,
                Some(win_event),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if !h.0.is_null() {
            self.0.push(h);
        }
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        for h in self.0.drain(..) {
            // SAFETY: a hook we installed on this thread.
            let _ = unsafe { UnhookWinEvent(h) };
        }
    }
}

fn is_top_level(h: HWND) -> bool {
    // SAFETY: plain queries.
    unsafe { GetAncestor(h, GA_PARENT) == GetDesktopWindow() }
}

unsafe extern "system" fn win_event(
    _: HWINEVENTHOOK,
    event: u32,
    h: HWND,
    id_object: i32,
    id_child: i32,
    _: u32,
    _: u32,
) {
    let m = Monitor::get();
    match event {
        EVENT_SYSTEM_FOREGROUND => {
            if !h.0.is_null() {
                let root = wins::foreground().unwrap_or(h);
                let pid = wins::owner_pid(root);
                if pid > 0 {
                    m.on_front(pid);
                }
            }
        }
        EVENT_SYSTEM_MINIMIZESTART | EVENT_SYSTEM_MINIMIZEEND => {
            wins::invalidate();
            m.dirty.store(true, Ordering::Release);
        }
        _ => {
            if id_object != OBJID_WINDOW || id_child != CHILDID_SELF || h.0.is_null() {
                return;
            }
            if event != EVENT_OBJECT_DESTROY && !is_top_level(h) {
                return;
            }
            wins::invalidate();
            m.dirty.store(true, Ordering::Release);
        }
    }
}

unsafe extern "system" fn exit_callback(context: *mut core::ffi::c_void, _timed_out: bool) {
    Monitor::get().on_exit(context as isize as Pid);
}

unsafe extern "system" fn display_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(msg, WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_DPICHANGED) {
        dpi::invalidate();
        wins::invalidate();
    }
    // SAFETY: default handling for our own window.
    unsafe { DefWindowProcW(h, msg, w, l) }
}

/// A hidden top-level window (message-only windows do not receive broadcasts) for display
/// configuration changes.
fn create_display_window() -> Option<HWND> {
    let class = wide("cu-apps-display-monitor");
    // SAFETY: registering a class with a static window procedure and creating an invisible
    // popup owned by this thread.
    unsafe {
        let instance = GetModuleHandleW(PCWSTR::null()).ok()?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(display_proc),
            hInstance: instance.into(),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(class.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok()
    }
}
