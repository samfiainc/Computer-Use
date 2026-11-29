//! NSWorkspace observers that keep the frontmost app in memory.
//!
//! Workspace notifications are delivered on the main thread, and only while something runs the
//! main run loop (an app, or a daemon calling `CFRunLoopRun` on its main thread). Until the first
//! activation notification arrives the cache is not trusted and reads fall back to a ~1.5 µs
//! LaunchServices query, so the cache can never serve a stale answer in a process without a run
//! loop.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

use block2::RcBlock;
use cu_core::{AppInfo, Pid};
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSRunningApplication, NSWorkspace, NSWorkspaceApplicationKey,
    NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidHideApplicationNotification,
    NSWorkspaceDidLaunchApplicationNotification, NSWorkspaceDidTerminateApplicationNotification,
    NSWorkspaceDidUnhideApplicationNotification,
};
use objc2_foundation::{NSNotification, NSNotificationName};

use super::monitor::Monitor;
use super::workspace::app_info;
use crate::changes::Change;
use crate::FrontmostListener;

pub struct Watcher {
    front: RwLock<Option<AppInfo>>,
    /// Set once a notification has proven the main run loop is delivering events.
    live: AtomicBool,
    generation: AtomicU64,
    listeners: Mutex<Vec<FrontmostListener>>,
}

#[derive(Clone, Copy)]
enum Event {
    Activate,
    Launch,
    Terminate,
    Hide,
    Unhide,
}

impl Watcher {
    /// The process-wide watcher, installing the observers on first use.
    pub fn get() -> &'static Watcher {
        static WATCHER: OnceLock<Watcher> = OnceLock::new();
        static INSTALL: std::sync::Once = std::sync::Once::new();
        let w = WATCHER.get_or_init(|| Watcher {
            front: RwLock::new(None),
            live: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            listeners: Mutex::new(Vec::new()),
        });
        INSTALL.call_once(|| install(w));
        w
    }

    /// The cached frontmost app, only if notifications are known to be flowing.
    pub fn live_front(&self) -> Option<AppInfo> {
        if !self.live.load(Ordering::Acquire) {
            return None;
        }
        self.front.read().ok()?.clone()
    }

    /// The cached app if it is `pid` (regardless of liveness).
    pub fn cached(&self, pid: Pid) -> Option<AppInfo> {
        self.front.read().ok()?.as_ref().filter(|a| a.pid == pid).cloned()
    }

    pub fn store(&self, app: AppInfo) {
        if let Ok(mut f) = self.front.write() {
            *f = Some(app);
        }
    }

    pub fn is_live(&self) -> bool {
        self.live.load(Ordering::Acquire)
    }

    /// Incremented on every frontmost change seen by the observers.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn add_listener(&self, listener: FrontmostListener) {
        if let Ok(mut l) = self.listeners.lock() {
            l.push(listener);
        }
    }

    fn handle(&self, event: Event, app: &NSRunningApplication) {
        let pid = app.processIdentifier();
        self.live.store(true, Ordering::Release);
        let change = match event {
            Event::Activate => Change::FrontmostChanged { pid },
            Event::Launch => Change::AppLaunched { pid },
            Event::Terminate => Change::AppTerminated { pid },
            Event::Hide => Change::AppHidden { pid },
            Event::Unhide => Change::AppUnhidden { pid },
        };
        match event {
            Event::Activate => {
                let mut info = app_info(app, Some(pid));
                info.hidden = false;
                self.store(info.clone());
                self.live.store(true, Ordering::Release);
                self.generation.fetch_add(1, Ordering::AcqRel);
                let listeners = self.listeners.lock().map(|l| l.clone()).unwrap_or_default();
                notify_listeners(&listeners, &info);
            }
            Event::Terminate => {
                if let Ok(mut f) = self.front.write() {
                    if f.as_ref().is_some_and(|a| a.pid == pid) {
                        *f = None;
                    }
                }
            }
            Event::Hide | Event::Unhide => {
                if let Ok(mut f) = self.front.write() {
                    if let Some(a) = f.as_mut().filter(|a| a.pid == pid) {
                        a.hidden = matches!(event, Event::Hide);
                    }
                }
            }
            Event::Launch => {}
        }
        Monitor::get().on_workspace(change);
    }
}

/// Call every listener, containing panics. Listeners are caller code running inside the
/// Objective-C block that `NSNotificationCenter` invokes; a panic must neither unwind through
/// AppKit's frames nor keep the remaining listeners from running.
fn notify_listeners(listeners: &[FrontmostListener], info: &AppInfo) {
    for l in listeners {
        let _ = catch_unwind(AssertUnwindSafe(|| l(info)));
    }
}

fn install(w: &'static Watcher) {
    objc2::rc::autoreleasepool(|_| {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: the notification-name statics are valid NSStrings exported by AppKit.
        let names: [(&NSNotificationName, Event); 5] = unsafe {
            [
                (NSWorkspaceDidActivateApplicationNotification, Event::Activate),
                (NSWorkspaceDidLaunchApplicationNotification, Event::Launch),
                (NSWorkspaceDidTerminateApplicationNotification, Event::Terminate),
                (NSWorkspaceDidHideApplicationNotification, Event::Hide),
                (NSWorkspaceDidUnhideApplicationNotification, Event::Unhide),
            ]
        };
        for (name, event) in names {
            let block = RcBlock::new(move |n: NonNull<NSNotification>| {
                // Never unwind into NSNotificationCenter (blocks are `C-unwind`, but AppKit's
                // frames are not written to survive a foreign exception).
                let _ = catch_unwind(AssertUnwindSafe(|| {
                    // SAFETY: the notification is valid for the duration of the callback.
                    let n = unsafe { n.as_ref() };
                    let Some(info) = n.userInfo() else { return };
                    // SAFETY: NSWorkspaceApplicationKey is a valid static NSString.
                    let key: &AnyObject = unsafe { NSWorkspaceApplicationKey }.as_ref();
                    let Some(obj) = info.objectForKey(key) else { return };
                    if let Ok(app) = obj.downcast::<NSRunningApplication>() {
                        w.handle(event, &app);
                    }
                }));
            });
            // SAFETY: no object filter; nil queue delivers synchronously on the posting (main)
            // thread; the block only touches `Sync` state.
            let token =
                unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) };
            // The registration must live for the whole process; the token is only needed to
            // unregister, which we never do.
            std::mem::forget(token);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    #[test]
    fn a_panicking_listener_is_contained_and_the_rest_still_run() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let listeners: Vec<FrontmostListener> = vec![
            Arc::new(|_: &AppInfo| panic!("listener bug")),
            Arc::new(move |a: &AppInfo| {
                assert_eq!(a.pid, 42);
                counted.fetch_add(1, Ordering::SeqCst);
            }),
        ];
        let info =
            AppInfo { pid: 42, name: "X".into(), bundle_id: None, path: None, active: true, hidden: false };
        notify_listeners(&listeners, &info);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
