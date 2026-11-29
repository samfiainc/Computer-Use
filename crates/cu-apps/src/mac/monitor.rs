//! The background monitor: one thread we own, blocked in `kevent`, that keeps caches live and
//! feeds the process-wide [`ChangeSource`] in any host process — including CLIs and daemons
//! that never run the main run loop, where `NSWorkspace` notifications never arrive.
//!
//! * App and watched-process exits arrive instantly through kqueue `EVFILT_PROC`/`NOTE_EXIT`
//!   (public, needs nothing from the run loop). This costs nothing while idle.
//! * While someone is interested in a category (a subscriber, a waiter, an
//!   [`InterestGuard`](crate::InterestGuard)), an `EVFILT_TIMER` fires every poll interval and the
//!   thread diffs the frontmost app, the app/process list (`proc_listpids`) and the window list
//!   (refreshing the window cache as a side effect). With no interest the timer is removed.
//! * When the main run loop does run, the `NSWorkspace` observers in [`super::watcher`] report
//!   through the same deduplicating entry points, so each change is emitted once.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use cu_core::{Error, Pid, Result};
use objc2_app_kit::NSApplicationActivationPolicy;

use super::registry::{Refresh, Registry};
use super::{sys, watcher::Watcher, wincache, workspace};
use crate::changes::{self, Change, ChangeMask, ChangeSource};
use crate::window::signature;

/// Default poll interval while someone is interested.
pub const DEFAULT_POLL: Duration = Duration::from_millis(100);
const MIN_POLL: Duration = Duration::from_millis(5);
const TIMER_IDENT: usize = 1;

#[derive(Default)]
struct State {
    front: Option<Pid>,
    /// Apps we have announced (or seeded silently); dedups launch/terminate across sources.
    apps: HashSet<Pid>,
    apps_seeded: bool,
    /// Last known hidden state of regular apps, for polling hide/unhide without notifications.
    hidden: HashMap<Pid, bool>,
    window_sig: Option<u64>,
    /// Pids whose exit is always reported as `ProcessExited`.
    watched: HashSet<Pid>,
    /// Pids with a live `NOTE_EXIT` registration.
    exit_watch: HashSet<Pid>,
}

pub struct Monitor {
    source: ChangeSource,
    kq: i32,
    state: Mutex<State>,
    interest: AtomicU32,
    poll_us: AtomicU64,
}

impl Monitor {
    /// The process-wide monitor; starts its thread on first use.
    pub fn get() -> &'static Monitor {
        static M: OnceLock<Monitor> = OnceLock::new();
        static START: std::sync::Once = std::sync::Once::new();
        let m = M.get_or_init(|| Monitor {
            source: changes::global().clone(),
            // SAFETY: plain syscall; -1 on failure, which every user checks.
            kq: unsafe { libc::kqueue() },
            state: Mutex::new(State::default()),
            interest: AtomicU32::new(0),
            poll_us: AtomicU64::new(DEFAULT_POLL.as_micros() as u64),
        });
        static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        START.call_once(|| {
            if m.kq >= 0 {
                let spawned =
                    std::thread::Builder::new().name("cu-apps-monitor".into()).spawn(move || m.run());
                RUNNING.store(spawned.is_ok(), Ordering::Release);
            }
        });
        // Outside `call_once`: installing the hook may seed baselines, which must be free to
        // call back into `Monitor::get`. Installing is idempotent.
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
        let every = every.max(MIN_POLL);
        self.poll_us.store(every.as_micros() as u64, Ordering::Relaxed);
        if !self.interest().is_empty() {
            self.arm_timer(true);
        }
    }

    fn emit_all(&self, changes: Vec<Change>) {
        for c in changes {
            self.source.emit(c);
        }
    }

    // ---- kqueue ---------------------------------------------------------------------------

    fn kevent_change(&self, ident: usize, filter: i16, flags: u16, fflags: u32, data: isize) -> Result<()> {
        // SAFETY: kevent is plain data; zeroed is valid.
        let mut ev: libc::kevent = unsafe { std::mem::zeroed() };
        ev.ident = ident;
        ev.filter = filter;
        ev.flags = flags;
        ev.fflags = fflags;
        ev.data = data;
        // SAFETY: one valid change, no event list; kevent may be called from any thread.
        let r = unsafe { libc::kevent(self.kq, &ev, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if r < 0 {
            Err(Error::Io(std::io::Error::last_os_error()))
        } else {
            Ok(())
        }
    }

    fn arm_timer(&self, on: bool) {
        let _ = if on {
            let us = self.poll_us.load(Ordering::Relaxed) as isize;
            self.kevent_change(
                TIMER_IDENT,
                libc::EVFILT_TIMER,
                libc::EV_ADD | libc::EV_ENABLE,
                libc::NOTE_USECONDS,
                us,
            )
        } else {
            self.kevent_change(TIMER_IDENT, libc::EVFILT_TIMER, libc::EV_DELETE, 0, 0)
        };
    }

    /// Register a `NOTE_EXIT` watch. If the process is already gone, report its exit now.
    fn watch_exit(&self, pid: Pid) {
        if self.kq < 0 || pid <= 0 || !self.lock().exit_watch.insert(pid) {
            return;
        }
        let r = self.kevent_change(
            pid as usize,
            libc::EVFILT_PROC,
            libc::EV_ADD | libc::EV_ONESHOT,
            libc::NOTE_EXIT,
            0,
        );
        if r.is_err() {
            self.on_exit(pid, true);
        }
    }

    fn run(&self) {
        // Learn the current apps up front so their exits are reported (and caches invalidated)
        // the moment they happen, even if nobody ever asks for the app list.
        objc2::rc::autoreleasepool(|_| {
            // Only if nobody scanned yet: a later scan would swallow process launches that a
            // waiter is entitled to see.
            if let Some(diff) = Registry::get().refresh(Duration::MAX) {
                let out = self.absorb_quiet(&diff, true);
                self.emit_all(out);
            }
        });
        // SAFETY: plain data.
        let mut events: [libc::kevent; 32] = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: valid kqueue and output buffer; no changes; block indefinitely.
            let n = unsafe {
                libc::kevent(
                    self.kq,
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as i32,
                    std::ptr::null(),
                )
            };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            let mut poll = false;
            for ev in &events[..n as usize] {
                match ev.filter {
                    libc::EVFILT_PROC if ev.fflags & libc::NOTE_EXIT != 0 => {
                        self.on_exit(ev.ident as Pid, true)
                    }
                    libc::EVFILT_TIMER => poll = true,
                    _ => {}
                }
            }
            if poll {
                objc2::rc::autoreleasepool(|_| self.poll());
            }
        }
    }

    // ---- deduplicating entry points -------------------------------------------------------

    /// A process exited. `from_kqueue` distinguishes a `NOTE_EXIT` from a list diff.
    fn on_exit(&self, pid: Pid, from_kqueue: bool) {
        let present = if from_kqueue { Registry::get().forget(pid).0 } else { true };
        let mut out = Vec::new();
        {
            let mut st = self.lock();
            st.exit_watch.remove(&pid);
            st.hidden.remove(&pid);
            if st.apps.remove(&pid) {
                out.push(Change::AppTerminated { pid });
            }
            let watched = st.watched.remove(&pid);
            if watched || (present && self.interest().contains(ChangeMask::PROCESSES)) {
                out.push(Change::ProcessExited { pid });
            }
            if st.front == Some(pid) {
                st.front = None;
            }
        }
        wincache::invalidate();
        self.emit_all(out);
    }

    /// Apply a registry diff (from the monitor's poll or from any `running_apps` call).
    pub fn absorb(&self, diff: &Refresh) {
        let out = self.absorb_quiet(diff, false);
        self.emit_all(out);
    }

    fn absorb_quiet(&self, diff: &Refresh, quiet_procs: bool) -> Vec<Change> {
        let mut out = Vec::new();
        let report_procs = !quiet_procs && !diff.initial && self.interest().contains(ChangeMask::PROCESSES);
        let mut new_apps = Vec::new();
        {
            let mut st = self.lock();
            let seeded = st.apps_seeded;
            for &pid in &diff.apps_added {
                if st.apps.insert(pid) {
                    new_apps.push(pid);
                    if seeded && !diff.initial {
                        out.push(Change::AppLaunched { pid });
                    }
                }
            }
            st.apps_seeded = true;
            if report_procs {
                out.extend(diff.procs_added.iter().map(|&pid| Change::ProcessLaunched { pid }));
            }
            for &pid in &diff.procs_removed {
                st.hidden.remove(&pid);
                if st.apps.remove(&pid) {
                    out.push(Change::AppTerminated { pid });
                }
                let watched = st.watched.remove(&pid);
                if report_procs || watched {
                    out.push(Change::ProcessExited { pid });
                }
            }
        }
        for pid in new_apps {
            self.watch_exit(pid);
        }
        if !diff.initial && (!diff.apps_added.is_empty() || !diff.apps_removed.is_empty()) {
            wincache::invalidate();
        }
        out
    }

    /// NSWorkspace notification (main run loop) for `pid`.
    pub fn on_workspace(&self, change: Change) {
        let mut out = Vec::new();
        {
            let mut st = self.lock();
            match change {
                Change::FrontmostChanged { pid } => {
                    if st.front.replace(pid) != Some(pid) {
                        out.push(change);
                    }
                }
                Change::AppLaunched { pid } => {
                    if st.apps.insert(pid) {
                        out.push(change);
                    }
                }
                Change::AppTerminated { pid } => {
                    if st.apps.remove(&pid) {
                        out.push(change);
                    }
                }
                Change::AppHidden { pid } | Change::AppUnhidden { pid } => {
                    let hidden = matches!(change, Change::AppHidden { .. });
                    if st.hidden.insert(pid, hidden) != Some(hidden) {
                        out.push(change);
                    }
                }
                other => out.push(other),
            }
        }
        if let Change::AppLaunched { pid } = change {
            self.watch_exit(pid);
        }
        wincache::invalidate();
        self.emit_all(out);
    }

    /// Always report this process's exit as [`Change::ProcessExited`].
    pub fn watch_process(&self, pid: Pid) -> Result<()> {
        if self.kq < 0 {
            return Err(Error::Unsupported("the monitor thread is not running".into()));
        }
        if pid <= 0 {
            return Err(Error::InvalidArgument(format!("invalid pid {pid}")));
        }
        self.lock().watched.insert(pid);
        self.watch_exit(pid);
        Ok(())
    }

    // ---- interest and polling -------------------------------------------------------------

    fn set_interest(&self, mask: ChangeMask) {
        let old = ChangeMask(self.interest.swap(mask.0, Ordering::AcqRel));
        let added = ChangeMask(mask.0 & !old.0);
        if !added.is_empty() {
            // Establish baselines synchronously, so a change the caller makes right after
            // declaring interest is observed rather than absorbed into the baseline.
            objc2::rc::autoreleasepool(|_| self.seed(added, old));
        }
        let removed = ChangeMask(old.0 & !mask.0);
        if removed.contains(ChangeMask::WINDOWS) {
            self.lock().window_sig = None;
        }
        if old.is_empty() != mask.is_empty() {
            self.arm_timer(!mask.is_empty());
        }
    }

    fn seed(&self, added: ChangeMask, old: ChangeMask) {
        if added.contains(ChangeMask::FRONTMOST) {
            let front = current_front();
            self.lock().front = front;
        }
        if added.intersects(ChangeMask::APPS | ChangeMask::PROCESSES) {
            if let Some(diff) = Registry::get().refresh(Duration::ZERO) {
                // Process changes since the last scan are old news to a new watcher, but not to
                // one that was already watching.
                let out = self.absorb_quiet(&diff, !old.contains(ChangeMask::PROCESSES));
                self.emit_all(out);
            }
        }
        if added.contains(ChangeMask::APPS) {
            let hidden = hidden_states();
            self.lock().hidden = hidden;
        }
        if added.contains(ChangeMask::WINDOWS) {
            if let Ok(list) = wincache::refresh(true, false) {
                self.lock().window_sig = Some(signature(list.iter()));
            }
        }
    }

    fn poll(&self) {
        let interest = self.interest();
        let mut out = Vec::new();
        if interest.contains(ChangeMask::FRONTMOST) {
            if let Some(pid) = current_front() {
                if self.lock().front.replace(pid) != Some(pid) {
                    out.push(Change::FrontmostChanged { pid });
                    wincache::invalidate();
                }
            }
        }
        if interest.intersects(ChangeMask::APPS | ChangeMask::PROCESSES) {
            if let Some(diff) = Registry::get().refresh(Duration::ZERO) {
                out.extend(self.absorb_quiet(&diff, false));
            }
        }
        if interest.contains(ChangeMask::APPS) && !Watcher::get().is_live() {
            let now = hidden_states();
            let mut st = self.lock();
            for (&pid, &h) in &now {
                if let Some(&was) = st.hidden.get(&pid) {
                    if was != h {
                        out.push(if h { Change::AppHidden { pid } } else { Change::AppUnhidden { pid } });
                    }
                }
            }
            st.hidden = now;
        }
        if interest.contains(ChangeMask::WINDOWS) {
            if let Ok(list) = wincache::refresh(true, false) {
                let sig = signature(list.iter());
                let mut st = self.lock();
                if st.window_sig.replace(sig).is_some_and(|old| old != sig) {
                    out.push(Change::WindowsChanged);
                }
            }
        }
        self.emit_all(out);
    }
}

/// The frontmost pid from the best available source.
pub fn current_front() -> Option<Pid> {
    match Watcher::get().live_front() {
        Some(app) => Some(app.pid),
        None => workspace::front_pid(),
    }
}

/// Hidden state of regular (Dock) apps, read fresh where possible.
fn hidden_states() -> HashMap<Pid, bool> {
    let live = Watcher::get().is_live();
    Registry::get()
        .apps()
        .into_iter()
        .filter(|a| a.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .map(|a| {
            let pid = a.processIdentifier();
            let hidden =
                if live { a.isHidden() } else { sys::legacy_is_hidden(pid).unwrap_or_else(|| a.isHidden()) };
            (pid, hidden)
        })
        .collect()
}
