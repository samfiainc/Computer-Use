//! Kill-switch watcher: trips an [`AbortHandle`] when the *user* presses Escape (or another
//! chosen key) or grabs the mouse. Behind the `watch` feature; macOS and Windows.
//!
//! Two ways of watching, neither of which can alter or delay the user's input:
//!
//! * [`WatchMode::Poll`] samples the hardware key and mouse state a few dozen times a second.
//!   It needs no permission. On macOS it reads the HID key table and "time since last mouse
//!   event"; on Windows `GetAsyncKeyState` and the cursor position and button state (so
//!   scrolling alone is not seen in poll mode on Windows).
//! * [`WatchMode::EventTap`] reacts within the event itself and tells hardware events from
//!   synthetic ones exactly. On macOS it is a *listen-only* `CGEventTap` (synthetic events
//!   carry the posting process id) and needs the Input Monitoring permission. On Windows it is
//!   a pair of low-level hooks (`WH_KEYBOARD_LL`, `WH_MOUSE_LL`) that always pass the event on
//!   (synthetic events carry the `INJECTED` flag); they need no permission.
//!
//! Key codes are the platform's own: macOS virtual keycodes there ([`KEYCODE_ESCAPE`]),
//! Windows virtual-key codes on Windows ([`VK_ESCAPE`]). [`WatchConfig::escape`] always means
//! the Escape key of the platform.
//!
//! The agent's own input must not trip the switch. The guard stamps the handle whenever it
//! injects input ([`AbortHandle::mark_synthetic_input`]); poll mode ignores mouse activity and
//! Escape presses that closely follow such a stamp, event-tap mode ignores every event that
//! carries a posting process id.

// The detection logic is exercised by tests everywhere but only driven by the macOS backend.
#![cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use cu_core::{Error, Result};

use crate::abort::AbortHandle;

/// How the watcher observes user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WatchMode {
    /// Sample hardware input state on a timer. No permission needed.
    #[default]
    Poll,
    /// Listen-only event tap. Needs Input Monitoring.
    EventTap,
}

/// macOS virtual keycode of the Escape key.
pub const KEYCODE_ESCAPE: u16 = 53;

/// Windows virtual-key code of the Escape key (`VK_ESCAPE`).
pub const VK_ESCAPE: u16 = 0x1B;

#[derive(Debug, Clone, PartialEq)]
pub struct WatchConfig {
    pub mode: WatchMode,
    /// Trip when the user presses Escape. On by default.
    pub escape: bool,
    /// Further key codes that trip the switch: macOS virtual keycodes on macOS, Windows
    /// virtual-key codes (`VK_*`) on Windows. The watcher cannot tell the agent's
    /// own presses of these from the user's in poll mode, so pick keys the agent never sends.
    pub extra_keycodes: Vec<u16>,
    /// Trip when the user moves, clicks or scrolls the mouse. Off by default.
    pub user_mouse: bool,
    /// Poll mode: sampling period.
    pub poll_interval: Duration,
    /// Poll mode: ignore mouse activity, and Escape, seen this soon after the agent's own
    /// input (the agent's synthetic events may be visible in the sampled state).
    pub synthetic_grace: Duration,
    /// Ignore everything for this long after the watcher starts, so the keypress or mouse
    /// movement that launched the session does not end it.
    pub arm_delay: Duration,
    /// Event-tap mode: how many hardware mouse events within one second count as "the user
    /// took the mouse" (a single bump of the desk should not).
    pub mouse_events: u32,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            mode: WatchMode::Poll,
            escape: true,
            extra_keycodes: Vec::new(),
            user_mouse: false,
            poll_interval: Duration::from_millis(20),
            synthetic_grace: Duration::from_millis(300),
            arm_delay: Duration::from_millis(250),
            mouse_events: 3,
        }
    }
}

impl WatchConfig {
    fn keycodes(&self) -> Vec<u16> {
        let mut codes = self.extra_keycodes.clone();
        if self.escape && !codes.contains(&KEYCODE_ESCAPE) {
            codes.push(KEYCODE_ESCAPE);
        }
        codes
    }
}

const KEY_REASON: &str = "the user pressed the stop key";
const MOUSE_REASON: &str = "the user took over the mouse";

/// One sample of input state, as poll mode sees it.
#[derive(Debug, Clone, Copy, Default)]
struct Sample {
    /// Time since the watcher started.
    elapsed: Duration,
    escape_down: bool,
    other_key_down: bool,
    /// Time since the last hardware mouse event, if known.
    mouse_idle: Option<Duration>,
    since_synthetic_input: Option<Duration>,
    since_synthetic_escape: Option<Duration>,
}

/// The decision logic of poll mode, separated from the OS calls so it can be tested.
struct Detector {
    config: WatchConfig,
    /// Keys are edge-triggered: a key already down when watching starts must be released first.
    escape_was_down: bool,
    other_was_down: bool,
}

impl Detector {
    fn new(config: WatchConfig) -> Self {
        Self { config, escape_was_down: true, other_was_down: true }
    }

    fn observe(&mut self, sample: Sample) -> Option<&'static str> {
        let escape_pressed = sample.escape_down && !self.escape_was_down;
        let other_pressed = sample.other_key_down && !self.other_was_down;
        self.escape_was_down = sample.escape_down;
        self.other_was_down = sample.other_key_down;
        if sample.elapsed < self.config.arm_delay {
            return None;
        }
        let grace = self.config.synthetic_grace;
        let recent = |since: Option<Duration>| since.is_some_and(|d| d < grace);
        if other_pressed || (escape_pressed && !recent(sample.since_synthetic_escape)) {
            return Some(KEY_REASON);
        }
        let active = sample.mouse_idle.is_some_and(|idle| idle < self.config.poll_interval * 2);
        if self.config.user_mouse && active && !recent(sample.since_synthetic_input) {
            return Some(MOUSE_REASON);
        }
        None
    }
}

/// A running watcher. Dropping it (or calling [`stop`](Self::stop)) ends the watching thread
/// and, in event-tap mode, removes the tap.
pub struct KillSwitchWatcher {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    mode: WatchMode,
}

impl std::fmt::Debug for KillSwitchWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KillSwitchWatcher").field("mode", &self.mode).finish_non_exhaustive()
    }
}

impl KillSwitchWatcher {
    /// Whether this process may listen to input events (the Input Monitoring permission on
    /// macOS), checked without prompting. Always `true` on Windows, where low-level hooks need
    /// no permission, and `false` elsewhere.
    pub fn listen_access_granted() -> bool {
        platform::listen_access_granted()
    }

    /// Start watching and trip `abort` when the user intervenes.
    ///
    /// Errors: `Unsupported` on operating systems other than macOS and Windows;
    /// `InvalidArgument` if the configuration watches nothing; in event-tap mode on macOS,
    /// `PermissionDenied(InputMonitoring)` when the permission is missing (the watcher never
    /// asks for it); a platform error if the tap or hooks cannot be installed.
    pub fn spawn(abort: AbortHandle, config: WatchConfig) -> Result<Self> {
        if config.keycodes().is_empty() && !config.user_mouse {
            return Err(Error::InvalidArgument("watch configuration has no trigger enabled".into()));
        }
        if config.poll_interval.is_zero() {
            return Err(Error::InvalidArgument("poll_interval must be positive".into()));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let mode = config.mode;
        let thread = platform::spawn(abort, config, stop.clone())?;
        Ok(Self { stop, thread: Some(thread), mode })
    }

    pub fn mode(&self) -> WatchMode {
        self.mode
    }

    /// Stop watching and wait for the thread to finish.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for KillSwitchWatcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use super::*;

    pub(super) fn listen_access_granted() -> bool {
        false
    }

    pub(super) fn spawn(_: AbortHandle, _: WatchConfig, _: Arc<AtomicBool>) -> Result<JoinHandle<()>> {
        Err(Error::Unsupported("the kill-switch watcher is only available on macOS and Windows".into()))
    }
}

/// Counts hardware mouse events in one-second windows: "the user took the mouse" once
/// `threshold` of them land within a second (a single bump of the desk should not).
#[cfg(any(windows, test))]
#[derive(Debug, Default)]
struct MouseBurst {
    window_start: Option<std::time::Instant>,
    count: u32,
}

#[cfg(any(windows, test))]
impl MouseBurst {
    /// Record one event at `now`; true when the burst reaches `threshold`.
    fn hit(&mut self, now: std::time::Instant, threshold: u32) -> bool {
        match self.window_start {
            Some(start) if now.saturating_duration_since(start) <= Duration::from_secs(1) => {}
            _ => {
                self.window_start = Some(now);
                self.count = 0;
            }
        }
        self.count += 1;
        self.count >= threshold.max(1)
    }
}

/// Windows: `GetAsyncKeyState` / cursor polling, and low-level hooks.
#[cfg(windows)]
mod platform {
    use std::cell::RefCell;
    use std::sync::mpsc;
    use std::time::Instant;

    use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetCursorPos, MsgWaitForMultipleObjects, PeekMessageW,
        SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
        LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PM_REMOVE, QS_ALLINPUT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN,
        WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
        WM_SYSKEYDOWN, WM_XBUTTONDOWN,
    };

    use super::*;

    pub(super) fn listen_access_granted() -> bool {
        true
    }

    /// The Windows key codes to watch: Escape (when on) plus the extra virtual-key codes.
    fn keys(config: &WatchConfig) -> (bool, Vec<u16>) {
        (config.escape, config.extra_keycodes.iter().copied().filter(|&k| k != VK_ESCAPE).collect())
    }

    fn key_down(vk: u16) -> bool {
        // SAFETY: plain value argument; reads the asynchronous key-state table. The high bit
        // means "down now".
        (unsafe { GetAsyncKeyState(i32::from(vk)) } as u16) & 0x8000 != 0
    }

    /// Cursor position and pressed buttons: a change between samples is mouse activity.
    fn mouse_state() -> Option<(i32, i32, bool, bool, bool)> {
        let mut p = POINT::default();
        // SAFETY: `p` is a valid out pointer. Fails (and is skipped) on a secure desktop.
        unsafe { GetCursorPos(&mut p) }.ok()?;
        let button = |vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| key_down(vk.0);
        Some((p.x, p.y, button(VK_LBUTTON), button(VK_RBUTTON), button(VK_MBUTTON)))
    }

    pub(super) fn spawn(
        abort: AbortHandle,
        config: WatchConfig,
        stop: Arc<AtomicBool>,
    ) -> Result<JoinHandle<()>> {
        abort.set_watched(true);
        let builder = std::thread::Builder::new().name("cu-safety-watch".into());
        match config.mode {
            WatchMode::Poll => Ok(builder.spawn(move || poll(abort, config, stop))?),
            WatchMode::EventTap => {
                let (ready, created) = mpsc::channel();
                let thread = builder.spawn(move || hooks(abort, config, stop, ready))?;
                match created.recv() {
                    Ok(Ok(())) => Ok(thread),
                    Ok(Err(error)) => {
                        let _ = thread.join();
                        Err(error)
                    }
                    Err(_) => Err(Error::other("kill-switch watcher thread exited before starting")),
                }
            }
        }
    }

    fn poll(abort: AbortHandle, config: WatchConfig, stop: Arc<AtomicBool>) {
        let started = Instant::now();
        let (escape, others) = keys(&config);
        let interval = config.poll_interval;
        let watch_mouse = config.user_mouse;
        let mut detector = Detector::new(config);
        let mut last_mouse = watch_mouse.then(mouse_state).flatten();
        let mut moved_at: Option<Instant> = None;
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(interval);
            let now = Instant::now();
            if watch_mouse {
                let mouse = mouse_state();
                if mouse.is_some() && mouse != last_mouse {
                    if last_mouse.is_some() {
                        moved_at = Some(now);
                    }
                    last_mouse = mouse;
                }
            }
            let sample = Sample {
                elapsed: started.elapsed(),
                escape_down: escape && key_down(VK_ESCAPE),
                other_key_down: others.iter().any(|&vk| key_down(vk)),
                mouse_idle: moved_at.map(|at| now.duration_since(at)),
                since_synthetic_input: abort.since_synthetic_input(),
                since_synthetic_escape: abort.since_synthetic_escape(),
            };
            if let Some(reason) = detector.observe(sample) {
                abort.abort(reason);
            }
        }
    }

    const TRIP_KEY: u8 = 1;
    const TRIP_MOUSE: u8 = 2;

    /// What the hook procedures need. Low-level hooks are called on the thread that installed
    /// them, inside its message loop, so the context lives in that thread's local storage.
    struct HookContext {
        keys: Vec<u16>,
        user_mouse: bool,
        mouse_events: u32,
        arm_at: Instant,
        burst: MouseBurst,
        tripped: u8,
    }

    thread_local! {
        static CONTEXT: RefCell<Option<HookContext>> = const { RefCell::new(None) };
    }

    unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let message = wparam.0 as u32;
        if code >= 0 && (message == WM_KEYDOWN || message == WM_SYSKEYDOWN) {
            // SAFETY: for WH_KEYBOARD_LL with code >= 0, lparam points at a KBDLLHOOKSTRUCT
            // valid for the duration of the call.
            let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            if !info.flags.contains(LLKHF_INJECTED) {
                CONTEXT.with_borrow_mut(|context| {
                    if let Some(c) = context {
                        if Instant::now() >= c.arm_at && c.keys.iter().any(|&k| u32::from(k) == info.vkCode) {
                            c.tripped = TRIP_KEY;
                        }
                    }
                });
            }
        }
        // SAFETY: passes the event on unchanged; the hook never swallows input.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let message = wparam.0 as u32;
        let watched = [
            WM_MOUSEMOVE,
            WM_LBUTTONDOWN,
            WM_RBUTTONDOWN,
            WM_MBUTTONDOWN,
            WM_XBUTTONDOWN,
            WM_MOUSEWHEEL,
            WM_MOUSEHWHEEL,
        ];
        if code >= 0 && watched.contains(&message) {
            // SAFETY: for WH_MOUSE_LL with code >= 0, lparam points at an MSLLHOOKSTRUCT valid
            // for the duration of the call.
            let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            if info.flags & LLMHF_INJECTED == 0 {
                CONTEXT.with_borrow_mut(|context| {
                    if let Some(c) = context {
                        let now = Instant::now();
                        if c.user_mouse && now >= c.arm_at && c.burst.hit(now, c.mouse_events) {
                            c.tripped = TRIP_MOUSE;
                        }
                    }
                });
            }
        }
        // SAFETY: as in `on_key`.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    fn hooks(
        abort: AbortHandle,
        config: WatchConfig,
        stop: Arc<AtomicBool>,
        ready: mpsc::Sender<Result<()>>,
    ) {
        let (escape, mut keys) = keys(&config);
        if escape {
            keys.push(VK_ESCAPE);
        }
        let want_keys = !keys.is_empty();
        let want_mouse = config.user_mouse;
        CONTEXT.set(Some(HookContext {
            keys,
            user_mouse: config.user_mouse,
            mouse_events: config.mouse_events,
            arm_at: Instant::now() + config.arm_delay,
            burst: MouseBurst::default(),
            tripped: 0,
        }));
        let install = |kind, proc_: unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT| {
            // SAFETY: a low-level hook needs no module handle; `proc_` has the HOOKPROC
            // signature and runs on this thread, which owns CONTEXT.
            unsafe { SetWindowsHookExW(kind, Some(proc_), None, 0) }
                .map_err(|e| Error::platform(i64::from(e.code().0), format!("SetWindowsHookExW: {e}")))
        };
        let mut installed: Vec<HHOOK> = Vec::new();
        let result = (|| {
            if want_keys {
                installed.push(install(WH_KEYBOARD_LL, on_key)?);
            }
            if want_mouse {
                installed.push(install(WH_MOUSE_LL, on_mouse)?);
            }
            Ok(())
        })();
        let unhook = |hooks: &[HHOOK]| {
            for &hook in hooks {
                // SAFETY: each hook was installed above by this thread and is removed once.
                let _ = unsafe { UnhookWindowsHookEx(hook) };
            }
        };
        if let Err(error) = result {
            unhook(&installed);
            CONTEXT.set(None);
            let _ = ready.send(Err(error));
            return;
        }
        let _ = ready.send(Ok(()));

        let mut msg = MSG::default();
        while !stop.load(Ordering::SeqCst) {
            // SAFETY: waits up to 50 ms for input or messages for this thread; the hooks are
            // called from inside the message retrieval below.
            unsafe { MsgWaitForMultipleObjects(None, false, 50, QS_ALLINPUT) };
            // SAFETY: `msg` is a valid MSG; messages for this thread are drained and dispatched.
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                // SAFETY: as above.
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let tripped =
                CONTEXT.with_borrow_mut(|c| c.as_mut().map_or(0, |c| std::mem::take(&mut c.tripped)));
            match tripped {
                TRIP_KEY => drop(abort.abort(KEY_REASON)),
                TRIP_MOUSE => drop(abort.abort(MOUSE_REASON)),
                _ => {}
            }
        }
        unhook(&installed);
        CONTEXT.set(None);
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicU8};
    use std::sync::mpsc;
    use std::time::Instant;

    use cu_core::Permission;

    use super::*;

    type CGEventRef = *mut c_void;
    type CFMachPortRef = *mut c_void;
    type TapCallback =
        extern "C" fn(proxy: *mut c_void, kind: u32, event: CGEventRef, user: *mut c_void) -> CGEventRef;

    /// `kCGEventSourceStateHIDSystemState`: the state table fed by hardware only.
    const HID_STATE: i32 = 1;
    const EVENT_LEFT_DOWN: u32 = 1;
    const EVENT_RIGHT_DOWN: u32 = 3;
    const EVENT_MOUSE_MOVED: u32 = 5;
    const EVENT_LEFT_DRAGGED: u32 = 6;
    const EVENT_KEY_DOWN: u32 = 10;
    const EVENT_SCROLL: u32 = 22;
    const MOUSE_EVENTS: [u32; 5] =
        [EVENT_LEFT_DOWN, EVENT_RIGHT_DOWN, EVENT_MOUSE_MOVED, EVENT_LEFT_DRAGGED, EVENT_SCROLL];
    const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
    const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
    /// `kCGSessionEventTap`
    const SESSION_TAP: u32 = 1;
    /// `kCGTailAppendEventTap`: behind every other tap, so nothing waits on us.
    const TAIL_APPEND: u32 = 1;
    /// `kCGEventTapOptionListenOnly`: the tap cannot modify or drop events.
    const LISTEN_ONLY: u32 = 1;
    /// `kCGKeyboardEventKeycode`
    const FIELD_KEYCODE: u32 = 9;
    /// `kCGEventSourceUnixProcessID`: 0 for hardware events, the poster's pid for synthetic ones.
    const FIELD_SOURCE_PID: u32 = 41;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGPreflightListenEventAccess() -> bool;
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
        fn CGEventSourceSecondsSinceLastEventType(state: i32, kind: u32) -> f64;
        fn CGEventTapCreate(
            tap: u32,
            place: u32,
            options: u32,
            events_of_interest: u64,
            callback: TapCallback,
            user: *mut c_void,
        ) -> CFMachPortRef;
        fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
        fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFMachPortCreateRunLoopSource(
            allocator: *const c_void,
            port: CFMachPortRef,
            order: isize,
        ) -> *mut c_void;
        fn CFMachPortInvalidate(port: CFMachPortRef);
        fn CFRunLoopGetCurrent() -> *mut c_void;
        fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRunLoopRemoveSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, return_after_source_handled: u8) -> i32;
        fn CFRelease(object: *const c_void);
    }

    pub(super) fn listen_access_granted() -> bool {
        // SAFETY: takes no arguments, only reads this process's TCC status, never prompts.
        unsafe { CGPreflightListenEventAccess() }
    }

    fn key_down(code: u16) -> bool {
        // SAFETY: plain value arguments; reads the HID key-state table.
        unsafe { CGEventSourceKeyState(HID_STATE, code) }
    }

    fn mouse_idle() -> Option<Duration> {
        MOUSE_EVENTS
            .iter()
            // SAFETY: plain value arguments; reads a timestamp kept by the window server.
            .map(|&kind| unsafe { CGEventSourceSecondsSinceLastEventType(HID_STATE, kind) })
            .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
            .min_by(f64::total_cmp)
            .map(Duration::from_secs_f64)
    }

    pub(super) fn spawn(
        abort: AbortHandle,
        config: WatchConfig,
        stop: Arc<AtomicBool>,
    ) -> Result<JoinHandle<()>> {
        abort.set_watched(true);
        let builder = std::thread::Builder::new().name("cu-safety-watch".into());
        match config.mode {
            WatchMode::Poll => Ok(builder.spawn(move || poll(abort, config, stop))?),
            WatchMode::EventTap => {
                if !listen_access_granted() {
                    return Err(Error::PermissionDenied(Permission::InputMonitoring));
                }
                let (ready, created) = mpsc::channel();
                let thread = builder.spawn(move || tap(abort, config, stop, ready))?;
                match created.recv() {
                    Ok(Ok(())) => Ok(thread),
                    Ok(Err(error)) => {
                        let _ = thread.join();
                        Err(error)
                    }
                    Err(_) => Err(Error::other("kill-switch watcher thread exited before starting")),
                }
            }
        }
    }

    fn poll(abort: AbortHandle, config: WatchConfig, stop: Arc<AtomicBool>) {
        let started = Instant::now();
        let others: Vec<u16> =
            config.extra_keycodes.iter().copied().filter(|c| *c != KEYCODE_ESCAPE).collect();
        let watch_escape = config.keycodes().contains(&KEYCODE_ESCAPE);
        let interval = config.poll_interval;
        let mut detector = Detector::new(config);
        while !stop.load(Ordering::SeqCst) {
            std::thread::sleep(interval);
            let sample = Sample {
                elapsed: started.elapsed(),
                escape_down: watch_escape && key_down(KEYCODE_ESCAPE),
                other_key_down: others.iter().any(|&code| key_down(code)),
                mouse_idle: detector.config.user_mouse.then(mouse_idle).flatten(),
                since_synthetic_input: abort.since_synthetic_input(),
                since_synthetic_escape: abort.since_synthetic_escape(),
            };
            if let Some(reason) = detector.observe(sample) {
                abort.abort(reason);
            }
        }
    }

    const TRIP_KEY: u8 = 1;
    const TRIP_MOUSE: u8 = 2;

    /// State shared with the tap callback. Lives on the watcher thread's stack for as long as
    /// the tap exists.
    struct TapContext {
        keycodes: Vec<u16>,
        user_mouse: bool,
        mouse_events: u32,
        arm_at: Instant,
        tripped: AtomicU8,
        mouse_count: AtomicU32,
        /// Milliseconds after `arm_at` at which the current one-second counting window began.
        mouse_window_start: AtomicU64,
        port: AtomicPtr<c_void>,
    }

    extern "C" fn on_event(
        _proxy: *mut c_void,
        kind: u32,
        event: CGEventRef,
        user: *mut c_void,
    ) -> CGEventRef {
        // SAFETY: `user` is the `TapContext` passed to `CGEventTapCreate`, which outlives the
        // tap (the tap is invalidated before the context is dropped), and the callback only
        // runs on the thread that owns it.
        let context = unsafe { &*(user as *const TapContext) };
        if kind == TAP_DISABLED_BY_TIMEOUT || kind == TAP_DISABLED_BY_USER_INPUT {
            let port = context.port.load(Ordering::SeqCst);
            if !port.is_null() {
                // SAFETY: `port` is the live tap this callback belongs to.
                unsafe { CGEventTapEnable(port, true) };
            }
            return event;
        }
        let now = Instant::now();
        if event.is_null() || now < context.arm_at {
            return event;
        }
        // SAFETY: `event` is a valid event for the duration of the callback.
        let source_pid = unsafe { CGEventGetIntegerValueField(event, FIELD_SOURCE_PID) };
        if source_pid != 0 {
            // Posted by a process (ours or another): synthetic, not the user.
            return event;
        }
        if kind == EVENT_KEY_DOWN {
            // SAFETY: as above.
            let code = unsafe { CGEventGetIntegerValueField(event, FIELD_KEYCODE) };
            if context.keycodes.iter().any(|&k| i64::from(k) == code) {
                context.tripped.store(TRIP_KEY, Ordering::SeqCst);
            }
        } else if context.user_mouse && MOUSE_EVENTS.contains(&kind) {
            let at = now.duration_since(context.arm_at).as_millis() as u64;
            if at.saturating_sub(context.mouse_window_start.load(Ordering::Relaxed)) > 1000 {
                context.mouse_window_start.store(at, Ordering::Relaxed);
                context.mouse_count.store(0, Ordering::Relaxed);
            }
            if context.mouse_count.fetch_add(1, Ordering::Relaxed) + 1 >= context.mouse_events.max(1) {
                context.tripped.store(TRIP_MOUSE, Ordering::SeqCst);
            }
        }
        // Listen-only: the event is returned untouched (and the return value is ignored).
        event
    }

    fn tap(abort: AbortHandle, config: WatchConfig, stop: Arc<AtomicBool>, ready: mpsc::Sender<Result<()>>) {
        let keycodes = config.keycodes();
        let mut mask = 0u64;
        if !keycodes.is_empty() {
            mask |= 1 << EVENT_KEY_DOWN;
        }
        if config.user_mouse {
            mask |= MOUSE_EVENTS.iter().fold(0u64, |m, kind| m | (1 << kind));
        }
        let context = TapContext {
            keycodes,
            user_mouse: config.user_mouse,
            mouse_events: config.mouse_events,
            arm_at: Instant::now() + config.arm_delay,
            tripped: AtomicU8::new(0),
            mouse_count: AtomicU32::new(0),
            mouse_window_start: AtomicU64::new(0),
            port: AtomicPtr::new(std::ptr::null_mut()),
        };
        let user = &context as *const TapContext as *mut c_void;
        // SAFETY: `on_event` matches the callback signature; `user` points at `context`, which
        // stays alive until after the tap is invalidated at the end of this function.
        let port = unsafe { CGEventTapCreate(SESSION_TAP, TAIL_APPEND, LISTEN_ONLY, mask, on_event, user) };
        if port.is_null() {
            let _ = ready.send(Err(Error::platform(
                0,
                "CGEventTapCreate returned no tap (is Input Monitoring granted to this process?)",
            )));
            return;
        }
        context.port.store(port, Ordering::SeqCst);
        // SAFETY: `port` is a valid mach port; a null allocator selects the default one.
        let source = unsafe { CFMachPortCreateRunLoopSource(std::ptr::null(), port, 0) };
        if source.is_null() {
            // SAFETY: `port` is valid and owned by us.
            unsafe {
                CFMachPortInvalidate(port);
                CFRelease(port);
            }
            let _ =
                ready.send(Err(Error::platform(0, "could not create a run-loop source for the event tap")));
            return;
        }
        // SAFETY: all objects are valid; the source is added to this thread's own run loop,
        // which nothing else touches.
        let run_loop = unsafe {
            let run_loop = CFRunLoopGetCurrent();
            CFRunLoopAddSource(run_loop, source, kCFRunLoopDefaultMode);
            CGEventTapEnable(port, true);
            run_loop
        };
        let _ = ready.send(Ok(()));

        while !stop.load(Ordering::SeqCst) {
            // SAFETY: runs this thread's run loop for at most 50 ms, returning early after an
            // event has been delivered to the callback.
            unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.05, 1) };
            match context.tripped.swap(0, Ordering::SeqCst) {
                TRIP_KEY => drop(abort.abort(KEY_REASON)),
                TRIP_MOUSE => drop(abort.abort(MOUSE_REASON)),
                _ => {}
            }
        }

        // SAFETY: tear down in reverse order on the thread that built everything; after
        // `CFMachPortInvalidate` the callback can no longer run, so `context` may be dropped.
        unsafe {
            CGEventTapEnable(port, false);
            CFRunLoopRemoveSource(run_loop, source, kCFRunLoopDefaultMode);
            CFMachPortInvalidate(port);
            CFRelease(source);
            CFRelease(port);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn armed(elapsed_ms: u32) -> Sample {
        Sample { elapsed: MS * elapsed_ms, ..Sample::default() }
    }

    #[test]
    fn escape_is_edge_triggered_and_respects_arming() {
        let mut detector = Detector::new(WatchConfig::default());
        // Held when watching starts (it launched the session): ignored until released.
        assert_eq!(detector.observe(Sample { escape_down: true, ..armed(0) }), None);
        assert_eq!(detector.observe(Sample { escape_down: true, ..armed(400) }), None);
        assert_eq!(detector.observe(armed(420)), None);
        assert_eq!(detector.observe(Sample { escape_down: true, ..armed(440) }), Some(KEY_REASON));
        // Still held on the next sample: no second trip.
        assert_eq!(detector.observe(Sample { escape_down: true, ..armed(460) }), None);
        assert_eq!(detector.observe(armed(480)), None);
        assert_eq!(detector.observe(Sample { escape_down: true, ..armed(500) }), Some(KEY_REASON));

        // A press during the arming delay is not remembered.
        let mut detector = Detector::new(WatchConfig::default());
        assert_eq!(detector.observe(armed(0)), None);
        assert_eq!(detector.observe(Sample { escape_down: true, ..armed(100) }), None);
        assert_eq!(detector.observe(Sample { escape_down: true, ..armed(300) }), None);
    }

    #[test]
    fn the_agents_own_escape_is_not_the_users() {
        let mut detector = Detector::new(WatchConfig::default());
        detector.observe(armed(300));
        let own = Sample { escape_down: true, since_synthetic_escape: Some(5 * MS), ..armed(320) };
        assert_eq!(detector.observe(own), None);
        detector.observe(armed(340));
        // Long after the agent last sent Escape, a press is the user's.
        let users = Sample { escape_down: true, since_synthetic_escape: Some(900 * MS), ..armed(1300) };
        assert_eq!(detector.observe(users), Some(KEY_REASON));
        detector.observe(armed(1320));
        // Other synthetic input does not excuse Escape.
        let typing = Sample { escape_down: true, since_synthetic_input: Some(MS), ..armed(1340) };
        assert_eq!(detector.observe(typing), Some(KEY_REASON));
        // Extra stop keys always count.
        detector.observe(armed(1360));
        let extra = Sample { other_key_down: true, since_synthetic_escape: Some(MS), ..armed(1380) };
        assert_eq!(detector.observe(extra), Some(KEY_REASON));
    }

    #[test]
    fn mouse_activity_trips_only_when_enabled_and_not_synthetic() {
        let moving = |elapsed| Sample { mouse_idle: Some(5 * MS), ..armed(elapsed) };
        let mut off = Detector::new(WatchConfig::default());
        off.observe(armed(0));
        assert_eq!(off.observe(moving(300)), None);

        let mut on = Detector::new(WatchConfig { user_mouse: true, ..WatchConfig::default() });
        on.observe(armed(0));
        assert_eq!(on.observe(moving(100)), None, "not armed yet");
        assert_eq!(on.observe(Sample { mouse_idle: Some(500 * MS), ..armed(300) }), None, "idle mouse");
        assert_eq!(on.observe(Sample { mouse_idle: None, ..armed(320) }), None, "unknown");
        let own = Sample { since_synthetic_input: Some(50 * MS), ..moving(340) };
        assert_eq!(on.observe(own), None, "the agent just moved it");
        let later = Sample { since_synthetic_input: Some(800 * MS), ..moving(360) };
        assert_eq!(on.observe(later), Some(MOUSE_REASON));
        assert_eq!(on.observe(moving(380)), Some(MOUSE_REASON));
    }

    #[test]
    fn configuration_is_validated() {
        let nothing = WatchConfig { escape: false, ..WatchConfig::default() };
        assert!(matches!(
            KillSwitchWatcher::spawn(AbortHandle::new(), nothing),
            Err(Error::InvalidArgument(_))
        ));
        let zero = WatchConfig { poll_interval: Duration::ZERO, ..WatchConfig::default() };
        assert!(matches!(KillSwitchWatcher::spawn(AbortHandle::new(), zero), Err(Error::InvalidArgument(_))));
        let config = WatchConfig { extra_keycodes: vec![KEYCODE_ESCAPE, 105], ..WatchConfig::default() };
        assert_eq!(config.keycodes(), [KEYCODE_ESCAPE, 105]);
        assert_eq!(WatchConfig { escape: false, extra_keycodes: vec![105], ..config }.keycodes(), [105]);
    }

    #[test]
    fn mouse_bursts_count_within_one_second() {
        let start = std::time::Instant::now();
        let mut burst = MouseBurst::default();
        assert!(!burst.hit(start, 3));
        assert!(!burst.hit(start + 100 * MS, 3));
        assert!(burst.hit(start + 200 * MS, 3));
        // A new second starts a new count.
        assert!(!burst.hit(start + 1500 * MS, 3));
        assert!(burst.hit(start + 1500 * MS, 1));
        assert!(MouseBurst::default().hit(start, 0), "a zero threshold means one event");
    }

    #[cfg(windows)]
    #[test]
    fn windows_needs_no_listen_permission() {
        assert!(KillSwitchWatcher::listen_access_granted());
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn unsupported_off_macos() {
        assert!(!KillSwitchWatcher::listen_access_granted());
        assert!(matches!(
            KillSwitchWatcher::spawn(AbortHandle::new(), WatchConfig::default()),
            Err(Error::Unsupported(_))
        ));
    }

    /// Creates and tears down the real watchers. Nothing is injected and nothing is modified:
    /// poll mode reads input state, the tap is listen-only. If the person at this Mac happens
    /// to press Escape during the test, only this test's private handle trips.
    #[cfg(target_os = "macos")]
    #[test]
    fn watchers_start_and_stop_on_this_machine() {
        let abort = AbortHandle::new();
        let fast = WatchConfig { poll_interval: 5 * MS, arm_delay: Duration::ZERO, ..WatchConfig::default() };
        let watcher =
            KillSwitchWatcher::spawn(abort.clone(), fast.clone()).expect("poll mode needs no permission");
        assert_eq!(watcher.mode(), WatchMode::Poll);
        std::thread::sleep(30 * MS);
        watcher.stop();

        let tap = WatchConfig { mode: WatchMode::EventTap, user_mouse: true, ..fast };
        if !KillSwitchWatcher::listen_access_granted() {
            eprintln!("skipping event-tap creation: Input Monitoring is not granted to this process");
            assert!(matches!(
                KillSwitchWatcher::spawn(abort, tap),
                Err(Error::PermissionDenied(cu_core::Permission::InputMonitoring))
            ));
            return;
        }
        let watcher = KillSwitchWatcher::spawn(abort, tap).expect("event tap with Input Monitoring granted");
        std::thread::sleep(60 * MS);
        drop(watcher);
    }

    /// Windows: starts and stops the poll watcher and the low-level hooks. Nothing is injected
    /// and the hooks pass every event on.
    #[cfg(windows)]
    #[test]
    fn watchers_start_and_stop_on_windows() {
        let abort = AbortHandle::new();
        let fast = WatchConfig { poll_interval: 5 * MS, arm_delay: Duration::ZERO, ..WatchConfig::default() };
        let watcher = KillSwitchWatcher::spawn(abort.clone(), fast.clone()).expect("poll mode");
        std::thread::sleep(30 * MS);
        watcher.stop();
        let hooks = WatchConfig { mode: WatchMode::EventTap, user_mouse: true, ..fast };
        match KillSwitchWatcher::spawn(abort, hooks) {
            Ok(watcher) => {
                std::thread::sleep(60 * MS);
                drop(watcher);
            }
            // A service session without a desktop cannot hook input.
            Err(e) => eprintln!("skipping hook watcher: {e}"),
        }
    }
}
