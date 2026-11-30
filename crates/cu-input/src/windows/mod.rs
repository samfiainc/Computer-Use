//! The real sink on Windows: translates [`SynthEvent`]s into batched `SendInput` calls, or
//! into posted window messages for background targets.
//!
//! The type keeps the name [`CgSink`] so `SystemInput = Driver<CgSink>` and every caller
//! compiles unchanged on macOS and Windows; nothing about it involves CoreGraphics here.

mod clipboard;
mod post;
mod security;
mod system;

pub use clipboard::SystemPasteboard;
pub use security::{input_desktop_is_default, process_integrity};
pub use system::ensure_dpi_awareness;

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use cu_core::{Error, Modifiers, MouseButton, Point, Result};
use windows::Win32::Foundation::GetLastError;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};

use crate::background::{self, DeliveryRoute, PidRoute, WindowTarget};
use crate::config::{PostOptions, PostTarget};
use crate::confirm::{DeliveryObserver, DeliveryTicket};
use crate::event::SynthEvent;
use crate::keycode::KeyStroke;
use crate::sink::EventSink;
use crate::win::coords::ScreenMap;
use crate::win::post::{PostPlanner, PostedMessage};
use crate::win::translate::{TranslateOptions, Translator, WinInput};

/// Stamped into `dwExtraInfo` of every `INPUT` this crate sends (ASCII `"CU-INPUT"`), so
/// low-level hooks (`KBDLLHOOKSTRUCT::dwExtraInfo`, `MSLLHOOKSTRUCT::dwExtraInfo`) and
/// `GetMessageExtraInfo` can tell our input from the user's. Same value as on macOS.
pub const SYNTHETIC_USER_DATA: i64 = 0x4355_2D49_4E50_5554;

/// Whether synthetic input can reach applications now: the input desktop is the user's
/// (workstation unlocked, no UAC / secure desktop). Windows has no permission to grant.
pub fn has_post_access() -> bool {
    security::input_desktop_is_default()
}

/// `Ok` if input can reach the desktop and the foreground window (see [`CgSink`]'s checks):
/// [`Error::Blocked`] on a locked or secure desktop, [`Error::PermissionDenied`] when the
/// foreground app runs elevated and this process does not (UIPI). Never prompts.
pub fn check_access() -> Result<()> {
    security::AccessCache::default().check()
}

/// There is nothing to request on Windows; returns [`has_post_access`].
pub fn request_access() -> bool {
    has_post_access()
}

/// Always 0 off macOS.
pub fn macos_major_version() -> u32 {
    0
}

/// A fresh read of the monitor layout used for coordinate conversion (see
/// [`crate::win::coords`]).
pub fn screen_map() -> ScreenMap {
    system::read_screen_map()
}

/// Physical virtual-screen pixel of a global logical point (per-monitor DPI, see
/// [`crate::win::coords`]).
pub fn logical_to_physical(p: Point) -> (i32, i32) {
    screen_map().to_physical(p)
}

/// Global logical point of a physical virtual-screen pixel.
pub fn physical_to_logical(x: i32, y: i32) -> Point {
    screen_map().to_logical(x, y)
}

/// What the user's own devices are doing right now (`GetCursorPos`, `GetAsyncKeyState`), for
/// "the user took over" detection and kill switches. Note that Windows folds synthetic input
/// into this state too: read it while this driver holds nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct UserInputState {
    /// The real cursor, in global logical points.
    pub cursor: Point,
    /// Held modifier keys. `cmd` reports the Windows key (`ctrl` is Ctrl).
    pub modifiers: Modifiers,
    /// Held mouse buttons (physical buttons; not adjusted for swapped buttons).
    pub buttons: Vec<MouseButton>,
}

/// Read [`UserInputState`].
pub fn user_input_state() -> Result<UserInputState> {
    let (x, y) = system::cursor_physical()?;
    let cursor = physical_to_logical(x, y);
    // SAFETY: plain calls with virtual-key codes.
    let down = |vk: u16| unsafe { GetAsyncKeyState(i32::from(vk)) } as u16 & 0x8000 != 0;
    use crate::win::keys::vk;
    let modifiers = Modifiers {
        cmd: down(vk::LWIN) || down(vk::RWIN),
        shift: down(vk::SHIFT),
        alt: down(vk::MENU),
        ctrl: down(vk::CONTROL),
        function: false,
    };
    let buttons = [
        (vk::LBUTTON, MouseButton::Left),
        (0x02, MouseButton::Right),
        (0x04, MouseButton::Middle),
        (0x05, MouseButton::Other(3)),
        (0x06, MouseButton::Other(4)),
    ]
    .into_iter()
    .filter(|(v, _)| down(*v))
    .map(|(_, b)| b)
    .collect();
    Ok(UserInputState { cursor, modifiers, buttons })
}

#[derive(Debug, Default)]
struct Background {
    window: Option<WindowTarget>,
    cursor: Option<Point>,
}

/// Reusable buffers and translation state, used under one lock so events go out in order.
#[derive(Default)]
struct Work {
    tr: Translator,
    planner: PostPlanner,
    inputs: Vec<WinInput>,
    raw: Vec<INPUT>,
    msgs: Vec<PostedMessage>,
}

/// Delivers events with `SendInput` (foreground, [`PostTarget::Hid`] and the other non-pid
/// targets, which are the same thing on Windows) or by posting window messages to a background
/// target ([`PostTarget::Pid`], [`CgSink::set_window_target`]; see [`crate::win::post`]).
///
/// [`EventSink::check_access`] runs before every driver operation: the desktop must be the
/// user's (cached 250 ms) and the foreground window must not belong to a higher-integrity
/// process (cached per foreground window). Delivery routes report as
/// [`DeliveryRoute::Hid`] (`SendInput`) and [`DeliveryRoute::PublicPid`] (`PostMessage`).
pub struct CgSink {
    /// Encoded [`PostTarget`]: `-1` HID, `-2` session, `-3` annotated session, `>= 0` a pid.
    target: AtomicI64,
    screen: system::ScreenCache,
    access: security::AccessCache,
    work: Mutex<Work>,
    bg: Mutex<Background>,
    last_route: AtomicU8,
    seq: AtomicU64,
    last_ticket: Mutex<Option<DeliveryTicket>>,
    observer: RwLock<Option<Arc<dyn DeliveryObserver>>>,
    has_observer: AtomicBool,
}

impl std::fmt::Debug for CgSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CgSink").field("target", &self.target()).finish_non_exhaustive()
    }
}

fn encode_target(t: PostTarget) -> i64 {
    match t {
        PostTarget::Hid => -1,
        PostTarget::Session => -2,
        PostTarget::AnnotatedSession => -3,
        PostTarget::Pid(pid) => i64::from(pid.max(0)),
    }
}

fn decode_target(v: i64) -> PostTarget {
    match v {
        -2 => PostTarget::Session,
        -3 => PostTarget::AnnotatedSession,
        v if v >= 0 => PostTarget::Pid(v as i32),
        _ => PostTarget::Hid,
    }
}

fn encode_route(r: DeliveryRoute) -> u8 {
    match r {
        DeliveryRoute::Hid => 1,
        DeliveryRoute::Session => 2,
        DeliveryRoute::AnnotatedSession => 3,
        DeliveryRoute::PublicPid => 4,
        DeliveryRoute::SkyLightPid => 5,
    }
}

fn decode_route(v: u8) -> Option<DeliveryRoute> {
    Some(match v {
        1 => DeliveryRoute::Hid,
        2 => DeliveryRoute::Session,
        3 => DeliveryRoute::AnnotatedSession,
        4 => DeliveryRoute::PublicPid,
        5 => DeliveryRoute::SkyLightPid,
        _ => return None,
    })
}

fn to_input(i: &WinInput, time: u32) -> INPUT {
    let extra = SYNTHETIC_USER_DATA as usize;
    match *i {
        WinInput::Key { vk, scan, flags } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags),
                    time,
                    dwExtraInfo: extra,
                },
            },
        },
        WinInput::Mouse { dx, dy, data, flags } => INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time,
                    dwExtraInfo: extra,
                },
            },
        },
    }
}

impl CgSink {
    /// Prepare the sink (and make the process per-monitor DPI aware). Posts nothing, checks
    /// nothing. `options.source` has no Windows equivalent and is ignored.
    pub fn new(options: PostOptions) -> Result<Self> {
        system::ensure_dpi_awareness();
        Ok(Self {
            target: AtomicI64::new(encode_target(options.target)),
            screen: system::ScreenCache::default(),
            access: security::AccessCache::default(),
            work: Mutex::new(Work::default()),
            bg: Mutex::new(Background::default()),
            last_route: AtomicU8::new(0),
            seq: AtomicU64::new(0),
            last_ticket: Mutex::new(None),
            observer: RwLock::new(None),
            has_observer: AtomicBool::new(false),
        })
    }

    fn work(&self) -> MutexGuard<'_, Work> {
        self.work.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bg(&self) -> MutexGuard<'_, Background> {
        self.bg.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wheel scale, whole-notch mode and single-click separation (see [`TranslateOptions`]).
    pub fn set_translate_options(&self, options: TranslateOptions) {
        let mut w = self.work();
        w.tr.options = options;
        w.planner.options = options;
    }

    pub fn translate_options(&self) -> TranslateOptions {
        self.work().tr.options
    }

    /// See the macOS `CgSink::set_observer`. Tickets carry `GetTickCount64` milliseconds as
    /// their timestamp, and the same value (truncated to 32 bits) is the `INPUT.time` of
    /// `SendInput` records, so a low-level hook can match them.
    pub fn set_observer(&self, observer: Option<Arc<dyn DeliveryObserver>>) {
        let mut slot = self.observer.write().unwrap_or_else(|e| e.into_inner());
        self.has_observer.store(observer.is_some(), Ordering::Release);
        *slot = observer;
    }

    /// The ticket of the most recently posted event.
    pub fn last_ticket(&self) -> Option<DeliveryTicket> {
        *self.last_ticket.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, event: &SynthEvent, route: DeliveryRoute, timestamp: u64) {
        self.last_route.store(encode_route(route), Ordering::Relaxed);
        let ticket = DeliveryTicket {
            seq: self.seq.fetch_add(1, Ordering::Relaxed) + 1,
            event_type: event.event_type(),
            timestamp,
            route,
        };
        *self.last_ticket.lock().unwrap_or_else(|e| e.into_inner()) = Some(ticket);
        if self.has_observer.load(Ordering::Acquire) {
            if let Some(o) = self.observer.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
                o.posted(&ticket);
            }
        }
    }

    /// Deliver to one window in the background (its `WindowId` is the `HWND`); sets the target
    /// to its pid. `None` forgets the window (events then go to the pid's main window).
    pub fn set_window_target(&self, target: Option<WindowTarget>) {
        let mut bg = self.bg();
        if let Some(t) = target {
            self.target.store(encode_target(PostTarget::Pid(t.pid)), Ordering::Relaxed);
            if !bg.window.is_some_and(|w| w.pid == t.pid && w.window == t.window) {
                bg.cursor = None;
                self.work().planner.reset();
            }
        }
        bg.window = target;
    }

    pub fn window_target(&self) -> Option<WindowTarget> {
        self.bg().window
    }

    /// Only [`PidRoute::Public`] (posted messages) exists on Windows.
    pub fn set_pid_route(&self, route: PidRoute) -> Result<()> {
        match route {
            PidRoute::Public => Ok(()),
            PidRoute::SkyLight => Err(Error::Unsupported("PidRoute::SkyLight is macOS-only".into())),
        }
    }

    pub fn pid_route(&self) -> PidRoute {
        PidRoute::Public
    }

    /// How the most recent event was delivered.
    pub fn last_route(&self) -> Option<DeliveryRoute> {
        decode_route(self.last_route.load(Ordering::Relaxed))
    }

    /// Where the last background mouse event went.
    pub fn virtual_cursor(&self) -> Option<Point> {
        self.bg().cursor
    }

    pub fn target(&self) -> PostTarget {
        decode_target(self.target.load(Ordering::Relaxed))
    }

    /// Change where events go. A window target for a different pid is forgotten.
    pub fn set_target(&self, target: PostTarget) {
        let mut bg = self.bg();
        if bg.window.is_some_and(|w| target != PostTarget::Pid(w.pid)) {
            bg.window = None;
            bg.cursor = None;
        }
        self.target.store(encode_target(target), Ordering::Relaxed);
    }

    /// Forget cached monitor geometry (it also refreshes itself when displays change). The
    /// keyboard layout is read live, so there is nothing else to invalidate.
    pub fn invalidate_layout_cache(&self) {
        self.screen.invalidate();
    }

    /// The `SendInput` records `event` would produce right now, without sending them (also
    /// advances translation state such as held modifiers, exactly as sending would).
    pub fn translate(&self, event: &SynthEvent) -> Result<Vec<WinInput>> {
        let mut w = self.work();
        let screen = self.screen.get();
        let env = system::SystemEnv { screen: &screen, layout: system::foreground_layout() };
        let mut out = Vec::new();
        w.tr.translate(event, &env, &mut out)?;
        Ok(out)
    }

    fn send(&self, event: &SynthEvent) -> Result<()> {
        let mut guard = self.work();
        let w = &mut *guard;
        w.inputs.clear();
        let layout = system::foreground_layout();
        let wait = self.screen.with(|screen| {
            let env = system::SystemEnv { screen, layout };
            w.tr.translate(event, &env, &mut w.inputs)
        })?;
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        let now = system::now_ms();
        if !w.inputs.is_empty() {
            let time = now as u32;
            w.raw.clear();
            w.raw.extend(w.inputs.iter().map(|i| to_input(i, time)));
            // SAFETY: `raw` is a slice of fully initialised INPUT structs and the size argument
            // is the size of one INPUT, as SendInput requires.
            let sent = unsafe { SendInput(&w.raw, std::mem::size_of::<INPUT>() as i32) } as usize;
            if sent != w.raw.len() {
                // SAFETY: plain call, read right after the failing call on this thread.
                let code = unsafe { GetLastError() }.0;
                self.access.invalidate();
                return Err(self.diagnose_send_failure(sent, w.raw.len(), code));
            }
        }
        drop(guard);
        self.record(event, DeliveryRoute::Hid, now);
        Ok(())
    }

    fn diagnose_send_failure(&self, sent: usize, total: usize, code: u32) -> Error {
        if !security::input_desktop_is_default() {
            return security::desktop_error();
        }
        // SAFETY: plain call.
        let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        if security::check_window(fg).is_err() || code == 5 {
            return security::uipi_error(security::window_pid(fg));
        }
        Error::platform(i64::from(code), format!("SendInput inserted {sent} of {total} events"))
    }

    fn post_to_process(&self, pid: cu_core::Pid, event: &SynthEvent) -> Result<()> {
        let mut bg = self.bg();
        let target = bg.window.filter(|w| w.pid == pid).unwrap_or(WindowTarget::app(pid));
        let plan = background::plan(event, &target, bg.cursor)?;
        let hwnd = match target.window {
            Some(id) => post::hwnd_from_id(id.0),
            None => post::main_window(pid)
                .ok_or_else(|| Error::NotFound(format!("process {pid} has no visible top-level window")))?,
        };
        let screen = self.screen.get();
        let mut w = self.work();
        let w = &mut *w;
        w.msgs.clear();
        let env = system::SystemEnv { screen: &screen, layout: system::foreground_layout() };
        w.planner.plan(event, plan.location, &env, &mut w.msgs)?;
        post::post_all(hwnd, &w.msgs, &screen)?;
        if let (SynthEvent::Mouse(_) | SynthEvent::Scroll(_), Some(p)) = (event, plan.location) {
            bg.cursor = Some(p);
        }
        drop(bg);
        self.record(event, DeliveryRoute::PublicPid, system::now_ms());
        Ok(())
    }
}

impl EventSink for CgSink {
    fn post(&self, event: &SynthEvent) -> Result<()> {
        match self.target() {
            PostTarget::Pid(pid) => self.post_to_process(pid, event),
            PostTarget::Hid | PostTarget::Session | PostTarget::AnnotatedSession => self.send(event),
        }
    }

    /// Background targets: the virtual cursor, else the window centre, else the real cursor.
    fn cursor_position(&self) -> Result<Point> {
        if let PostTarget::Pid(_) = self.target() {
            let bg = self.bg();
            if let Some(p) = bg.cursor.or(bg.window.and_then(|w| w.bounds).map(|b| b.center())) {
                return Ok(p);
            }
        }
        let (x, y) = system::cursor_physical()?;
        Ok(self.screen.with(|m| m.to_logical(x, y)))
    }

    /// The foreground keyboard layout's key for `c` (`VkKeyScanEx`). Background targets get
    /// `None`, so characters travel as `WM_CHAR` (posted keys cannot carry Shift).
    fn layout_lookup(&self, c: char) -> Option<KeyStroke> {
        if let PostTarget::Pid(_) = self.target() {
            return None;
        }
        system::layout_lookup(c, system::foreground_layout())
    }

    fn check_access(&self) -> Result<()> {
        match self.target() {
            PostTarget::Pid(_) => Ok(()),
            _ => self.access.check(),
        }
    }
}

#[cfg(test)]
mod tests;
