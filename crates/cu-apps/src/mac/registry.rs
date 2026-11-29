//! A fresh view of running apps that needs no main run loop and no deprecated API.
//!
//! `NSWorkspace.runningApplications` "will only change when the main run loop runs in a common
//! mode" (Apple docs), so in a CLI or plain daemon it freezes at first use. Instead we list every
//! BSD process with `proc_listpids` (~25 µs) and ask LaunchServices about each pid we have not
//! seen before with `+[NSRunningApplication runningApplicationWithProcessIdentifier:]` (~1–5 µs,
//! answered fresh by LaunchServices). Pids that are not apps are remembered as such; pids
//! younger than [`RECHECK_WINDOW`] are re-asked every [`RECHECK_EVERY`], because an app process
//! registers with LaunchServices a little after it starts.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use cu_core::Pid;
use objc2::rc::Retained;
use objc2_app_kit::NSRunningApplication;

use super::sys;
use crate::changes::diff_sorted;

/// How long after first sighting a non-app pid is re-checked.
pub const RECHECK_WINDOW: Duration = Duration::from_secs(5);
/// How often a young non-app pid is re-checked.
pub const RECHECK_EVERY: Duration = Duration::from_millis(100);

/// Whether a pid first seen `age` ago and last checked `since_check` ago should be asked again.
pub fn needs_recheck(age: Duration, since_check: Duration) -> bool {
    age < RECHECK_WINDOW && since_check >= RECHECK_EVERY
}

struct Entry {
    app: Option<Retained<NSRunningApplication>>,
    first_seen: Instant,
    checked: Instant,
}

/// What changed in one refresh.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Refresh {
    /// The very first scan: everything is "added", so callers should not emit events.
    pub initial: bool,
    pub procs_added: Vec<Pid>,
    pub procs_removed: Vec<Pid>,
    pub apps_added: Vec<Pid>,
    pub apps_removed: Vec<Pid>,
}

#[derive(Default)]
struct State {
    pids: Vec<Pid>,
    scratch: Vec<Pid>,
    entries: HashMap<Pid, Entry>,
    refreshed: Option<Instant>,
}

pub struct Registry {
    state: Mutex<State>,
}

fn lookup(pid: Pid) -> Option<Retained<NSRunningApplication>> {
    objc2::rc::autoreleasepool(|_| NSRunningApplication::runningApplicationWithProcessIdentifier(pid))
}

impl Registry {
    pub fn get() -> &'static Registry {
        static R: OnceLock<Registry> = OnceLock::new();
        R.get_or_init(|| Registry { state: Mutex::new(State::default()) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Re-scan if the last scan is older than `max_age` (`Duration::MAX`: only if never
    /// scanned). Returns what changed, or `None` if the cached scan was fresh enough (or
    /// `proc_listpids` failed).
    pub fn refresh(&self, max_age: Duration) -> Option<Refresh> {
        let mut st = self.lock();
        if st.refreshed.is_some_and(|t| max_age == Duration::MAX || t.elapsed() < max_age) {
            return None;
        }
        let mut new = std::mem::take(&mut st.scratch);
        if !sys::list_pids(&mut new) {
            st.scratch = new;
            return None;
        }
        let now = Instant::now();
        let initial = st.refreshed.is_none();
        let mut out = Refresh { initial, ..Refresh::default() };
        diff_sorted(&st.pids, &new, &mut out.procs_added, &mut out.procs_removed);
        for pid in &out.procs_removed {
            if st.entries.remove(pid).is_some_and(|e| e.app.is_some()) {
                out.apps_removed.push(*pid);
            }
        }
        // On the first scan, processes older than the re-check window are settled: if they
        // were apps, LaunchServices already knows them.
        let settled = now.checked_sub(RECHECK_WINDOW).unwrap_or(now);
        for &pid in &out.procs_added {
            let app = lookup(pid);
            let first_seen =
                if initial && app.is_none() && started_before(pid, RECHECK_WINDOW) { settled } else { now };
            if app.is_some() {
                out.apps_added.push(pid);
            }
            st.entries.insert(pid, Entry { app, first_seen, checked: now });
        }
        if !initial {
            for (pid, e) in st.entries.iter_mut() {
                if e.app.is_none() && needs_recheck(now - e.first_seen, now - e.checked) {
                    e.checked = now;
                    if let Some(app) = lookup(*pid) {
                        e.app = Some(app);
                        out.apps_added.push(*pid);
                    }
                }
            }
        }
        out.apps_added.sort_unstable();
        out.apps_added.dedup();
        st.scratch = std::mem::replace(&mut st.pids, new);
        st.refreshed = Some(now);
        Some(out)
    }

    /// App instances as of the last refresh.
    pub fn apps(&self) -> Vec<Retained<NSRunningApplication>> {
        self.lock().entries.values().filter_map(|e| e.app.clone()).collect()
    }

    /// The app instance for `pid`, as of the last refresh.
    pub fn app(&self, pid: Pid) -> Option<Retained<NSRunningApplication>> {
        self.lock().entries.get(&pid)?.app.clone()
    }

    /// Drop a process that is known to have exited (kqueue `NOTE_EXIT`). Returns whether it was
    /// in the last scan and whether it was an app.
    pub fn forget(&self, pid: Pid) -> (bool, bool) {
        let mut st = self.lock();
        let present = match st.pids.binary_search(&pid) {
            Ok(i) => {
                st.pids.remove(i);
                true
            }
            Err(_) => false,
        };
        (present, st.entries.remove(&pid).is_some_and(|e| e.app.is_some()))
    }
}

fn started_before(pid: Pid, ago: Duration) -> bool {
    let Some(info) = sys::bsd_info(pid) else { return true };
    let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else { return true };
    let start = Duration::from_secs(info.start.0) + Duration::from_micros(info.start.1);
    now.saturating_sub(start) >= ago
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recheck_policy() {
        assert!(needs_recheck(Duration::from_millis(500), Duration::from_millis(150)));
        assert!(!needs_recheck(Duration::from_millis(500), Duration::from_millis(50)));
        assert!(!needs_recheck(Duration::from_secs(6), Duration::from_secs(1)));
    }

    #[test]
    fn scans_and_sees_a_child_process_come_and_go() {
        let r = Registry { state: Mutex::new(State::default()) };
        let first = r.refresh(Duration::ZERO).unwrap();
        assert!(first.initial);
        assert!(!r.apps().is_empty(), "a GUI session has LaunchServices apps (Finder, Dock)");
        assert!(r.refresh(Duration::from_secs(60)).is_none(), "fresh scan is reused");
        let mut child = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        let pid = child.id() as Pid;
        let seen = r.refresh(Duration::ZERO).unwrap();
        assert!(!seen.initial);
        assert!(seen.procs_added.contains(&pid), "{seen:?}");
        assert!(r.app(pid).is_none(), "/bin/sleep is not a LaunchServices app");
        child.kill().unwrap();
        child.wait().unwrap();
        let gone = r.refresh(Duration::ZERO).unwrap();
        assert!(gone.procs_removed.contains(&pid), "{gone:?}");
        assert_eq!(r.forget(pid), (false, false));
    }
}
