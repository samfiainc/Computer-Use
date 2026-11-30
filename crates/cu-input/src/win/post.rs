//! Background delivery on Windows: [`SynthEvent`]s → window messages, as plain data.
//!
//! A background target ([`crate::WindowTarget`]) gets input as messages posted to its windows
//! (`PostMessageW`) instead of through `SendInput`: the user's cursor does not move, the window
//! is not activated, and the foreground app keeps the keyboard.
//!
//! * Mouse events become `WM_MOUSEMOVE` / `WM_[LRMX]BUTTON{DOWN,UP,DBLCLK}` for the deepest
//!   child window under the point, with client coordinates and `MK_*` state in `wParam`.
//!   Presses with an even click state become `…DBLCLK` (as Windows itself reports the second
//!   press of a double click; the sink sends `…DOWN` instead to windows whose class lacks
//!   `CS_DBLCLKS`).
//! * Scrolls become `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` (screen coordinates) for the window under
//!   the point.
//! * Keys become `WM_KEYDOWN` / `WM_KEYUP` (`WM_SYSKEY*` while Alt is held without Ctrl) for
//!   the window with keyboard focus in the target's thread, with a real scan code in `lParam`.
//!   The target's own message loop runs `TranslateMessage`, so Return, Backspace and Tab
//!   produce their characters. Unicode text becomes `WM_CHAR`, one per UTF-16 unit.
//!
//! # Caveats (the same class of limits as macOS per-process events)
//!
//! * Posted modifier keys do **not** change the target's keyboard state (`GetKeyState`), so
//!   shortcuts like Ctrl+S usually do nothing in the background and `TranslateMessage` applies
//!   the *real* keyboard's Shift state. That is why the Windows sink sends `Key::Char`s as
//!   `WM_CHAR` in the background rather than as keys. Modifier `MK_*` bits on mouse messages
//!   are set from the planned modifiers.
//! * Apps that read raw input, DirectInput, or poll `GetAsyncKeyState` / `GetCursorPos` (games,
//!   some remote-desktop clients) ignore posted messages. Chromium and other apps that draw
//!   their own controls generally accept posted mouse messages for their top-level window but
//!   may require it to be active for some actions.
//! * Mouse capture (`SetCapture`) is not set up, so drags that rely on it can end early.
//! * Messages to a window of a higher-integrity (elevated) process are blocked by UIPI; the
//!   sink reports that as `Error::PermissionDenied`.
//! * Media keys have no message equivalent and are refused in the background.

use cu_core::{Error, Point, Result};

use super::keys::{self, Role, WinKey};
use super::translate::{TranslateOptions, WheelAccumulator, WinEnv, XBUTTON1, XBUTTON2};
use crate::event::{EventType, Flags, KeyEvent, MouseEvent, ScrollEvent, SynthEvent};
use crate::keycode::{kvk, UNICODE_KEYCODE};

#[allow(missing_docs)]
pub mod wm {
    pub const KEYDOWN: u32 = 0x0100;
    pub const KEYUP: u32 = 0x0101;
    pub const CHAR: u32 = 0x0102;
    pub const SYSKEYDOWN: u32 = 0x0104;
    pub const SYSKEYUP: u32 = 0x0105;
    pub const MOUSEMOVE: u32 = 0x0200;
    pub const LBUTTONDOWN: u32 = 0x0201;
    pub const LBUTTONUP: u32 = 0x0202;
    pub const LBUTTONDBLCLK: u32 = 0x0203;
    pub const RBUTTONDOWN: u32 = 0x0204;
    pub const RBUTTONUP: u32 = 0x0205;
    pub const RBUTTONDBLCLK: u32 = 0x0206;
    pub const MBUTTONDOWN: u32 = 0x0207;
    pub const MBUTTONUP: u32 = 0x0208;
    pub const MBUTTONDBLCLK: u32 = 0x0209;
    pub const MOUSEWHEEL: u32 = 0x020A;
    pub const XBUTTONDOWN: u32 = 0x020B;
    pub const XBUTTONUP: u32 = 0x020C;
    pub const XBUTTONDBLCLK: u32 = 0x020D;
    pub const MOUSEHWHEEL: u32 = 0x020E;
}

/// `MK_*` bits for mouse-message `wParam`.
#[allow(missing_docs)]
pub mod mk {
    pub const LBUTTON: usize = 0x0001;
    pub const RBUTTON: usize = 0x0002;
    pub const SHIFT: usize = 0x0004;
    pub const CONTROL: usize = 0x0008;
    pub const MBUTTON: usize = 0x0010;
    pub const XBUTTON1: usize = 0x0020;
    pub const XBUTTON2: usize = 0x0040;
}

/// Which window of the target a message goes to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MsgTarget {
    /// The window with keyboard focus in the target's GUI thread (else the target window).
    Focus,
    /// The deepest visible child of the target window under this global point.
    Under(Point),
}

/// How the sink fills `lParam`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lparam {
    Value(isize),
    /// This global point in the receiving window's client coordinates (physical pixels).
    Client(Point),
    /// This global point in screen coordinates (physical pixels).
    Screen(Point),
}

/// One message to post.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PostedMessage {
    pub to: MsgTarget,
    pub msg: u32,
    pub wparam: usize,
    pub lparam: Lparam,
}

/// The `…DOWN` message for a `…DBLCLK` one (for window classes without `CS_DBLCLKS`); other
/// messages unchanged.
pub const fn dblclk_to_down(msg: u32) -> u32 {
    match msg {
        wm::LBUTTONDBLCLK | wm::RBUTTONDBLCLK | wm::MBUTTONDBLCLK | wm::XBUTTONDBLCLK => msg - 2,
        _ => msg,
    }
}

/// Pack two signed 16-bit values into an `LPARAM` (`MAKELPARAM`).
pub const fn make_lparam(lo: i32, hi: i32) -> isize {
    (((hi as u16 as u32) << 16) | (lo as u16 as u32)) as i32 as isize
}

/// The `lParam` of a keyboard message: repeat count 1, scan code, extended bit, context (Alt)
/// bit, previous-state bit and transition bit, as the system builds them.
pub const fn key_lparam(key: WinKey, up: bool, repeat: bool, alt: bool) -> isize {
    let mut v: u32 = 1 | ((key.scan as u32 & 0xFF) << 16);
    if key.extended() || keys::is_extended_vk(key.vk) {
        v |= 1 << 24;
    }
    if alt {
        v |= 1 << 29;
    }
    if up || repeat {
        v |= 1 << 30;
    }
    if up {
        v |= 1 << 31;
    }
    v as i32 as isize
}

/// Plans background messages, tracking held modifier roles and buttons so `wParam` state and
/// `WM_SYSKEY*` choices match what the system would produce. One per sink.
#[derive(Debug, Clone, Default)]
pub struct PostPlanner {
    held: [u8; 4],
    /// `MK_*` bits of held buttons.
    buttons: usize,
    wheel: WheelAccumulator,
    pub options: TranslateOptions,
}

impl PostPlanner {
    pub fn new(options: TranslateOptions) -> Self {
        Self { options, ..Self::default() }
    }

    fn holds(&self, r: Role) -> bool {
        self.held[r as usize] > 0
    }

    /// Forget held state.
    pub fn reset(&mut self) {
        let options = self.options;
        *self = Self::new(options);
    }

    /// Append the messages for `event`. `location` is where a scroll without its own location
    /// goes (the virtual cursor or the window centre; see [`crate::background::plan`]).
    ///
    /// Errors: [`Error::Unsupported`] for presses with no message equivalent (media keys,
    /// buttons above X2, keys Windows lacks). Releases never fail.
    pub fn plan(
        &mut self,
        event: &SynthEvent,
        location: Option<Point>,
        env: &dyn WinEnv,
        out: &mut Vec<PostedMessage>,
    ) -> Result<()> {
        match event {
            SynthEvent::Mouse(m) => self.mouse(m, out),
            SynthEvent::Scroll(s) => {
                self.scroll(s, location, out);
                Ok(())
            }
            SynthEvent::Key(k) => self.key(k, env, out),
            SynthEvent::Media(m) if m.down => {
                Err(Error::Unsupported("media keys cannot be delivered to a background window".into()))
            }
            SynthEvent::Media(_) => Ok(()),
        }
    }

    fn mk_state(&self, flags: Flags) -> usize {
        let roles = keys::roles_for_flags(flags);
        let mut v = self.buttons;
        if roles & Role::Ctrl.bit() != 0 || self.holds(Role::Ctrl) {
            v |= mk::CONTROL;
        }
        if roles & Role::Shift.bit() != 0 || self.holds(Role::Shift) {
            v |= mk::SHIFT;
        }
        v
    }

    fn mouse(&mut self, m: &MouseEvent, out: &mut Vec<PostedMessage>) -> Result<()> {
        let to = MsgTarget::Under(m.at);
        let lparam = Lparam::Client(m.at);
        let (down, up) = match m.kind {
            EventType::MouseMoved
            | EventType::LeftMouseDragged
            | EventType::RightMouseDragged
            | EventType::OtherMouseDragged => {
                out.push(PostedMessage { to, msg: wm::MOUSEMOVE, wparam: self.mk_state(m.flags), lparam });
                return Ok(());
            }
            EventType::LeftMouseDown | EventType::RightMouseDown | EventType::OtherMouseDown => (true, false),
            EventType::LeftMouseUp | EventType::RightMouseUp | EventType::OtherMouseUp => (false, true),
            other => return Err(Error::InvalidArgument(format!("{other:?} is not a mouse event"))),
        };
        let (msg_down, msg_up, msg_dbl, bit, xhigh) = match m.button {
            0 => (wm::LBUTTONDOWN, wm::LBUTTONUP, wm::LBUTTONDBLCLK, mk::LBUTTON, 0),
            1 => (wm::RBUTTONDOWN, wm::RBUTTONUP, wm::RBUTTONDBLCLK, mk::RBUTTON, 0),
            2 => (wm::MBUTTONDOWN, wm::MBUTTONUP, wm::MBUTTONDBLCLK, mk::MBUTTON, 0),
            3 => (wm::XBUTTONDOWN, wm::XBUTTONUP, wm::XBUTTONDBLCLK, mk::XBUTTON1, XBUTTON1 as usize),
            4 => (wm::XBUTTONDOWN, wm::XBUTTONUP, wm::XBUTTONDBLCLK, mk::XBUTTON2, XBUTTON2 as usize),
            b if down => {
                return Err(Error::Unsupported(format!(
                    "mouse button {b} (Windows has buttons 0-4: left, right, middle, X1, X2)"
                )))
            }
            _ => return Ok(()),
        };
        if down {
            self.buttons |= bit;
        } else if up {
            self.buttons &= !bit;
        }
        let msg = if up {
            msg_up
        } else if m.click_state >= 2 && m.click_state % 2 == 0 {
            msg_dbl
        } else {
            msg_down
        };
        let wparam = self.mk_state(m.flags) | (xhigh << 16);
        out.push(PostedMessage { to, msg, wparam, lparam });
        Ok(())
    }

    fn scroll(&mut self, s: &ScrollEvent, location: Option<Point>, out: &mut Vec<PostedMessage>) {
        let (y, x) = self.wheel.take(s.wheel_y, s.wheel_x, &self.options);
        let at = s.at.or(location);
        let (to, lparam) = match at {
            Some(p) => (MsgTarget::Under(p), Lparam::Screen(p)),
            None => (MsgTarget::Focus, Lparam::Value(0)),
        };
        let state = self.mk_state(s.flags);
        for (delta, msg) in [(y, wm::MOUSEWHEEL), (x, wm::MOUSEHWHEEL)] {
            // A wheel message carries one i16 delta; split anything larger.
            let mut left = delta;
            while left != 0 {
                let part = left.clamp(i32::from(i16::MIN) + 1, i32::from(i16::MAX));
                left -= part;
                let wparam = ((part as i16 as u16 as usize) << 16) | state;
                out.push(PostedMessage { to, msg, wparam, lparam });
            }
        }
    }

    fn key(&mut self, k: &KeyEvent, env: &dyn WinEnv, out: &mut Vec<PostedMessage>) -> Result<()> {
        let alt_menu = self.holds(Role::Alt) && !self.holds(Role::Ctrl);
        if k.kind == EventType::FlagsChanged {
            let wk = if k.keycode == kvk::CAPS_LOCK { keys::from_keycode(kvk::CAPS_LOCK) } else { None };
            let (wk, role) = match (wk, keys::role_of_keycode(k.keycode)) {
                (Some(wk), _) => (wk, None),
                (None, Some(role)) => match keys::from_keycode(k.keycode) {
                    Some(wk) => (wk, Some(role)),
                    None => return Ok(()),
                },
                (None, None) => return Ok(()),
            };
            if let Some(role) = role {
                let i = role as usize;
                if k.down {
                    self.held[i] = self.held[i].saturating_add(1);
                    if self.held[i] > 1 {
                        return Ok(());
                    }
                } else {
                    self.held[i] = self.held[i].saturating_sub(1);
                    if self.held[i] > 0 {
                        return Ok(());
                    }
                }
            }
            // Alt itself is a "system" key; so is everything while it is held without Ctrl.
            let sys = (role == Some(Role::Alt) && !self.holds(Role::Ctrl)) || alt_menu;
            let alt_bit = self.holds(Role::Alt) || (role == Some(Role::Alt) && !k.down && sys);
            out.push(key_msg(wk, !k.down, false, sys, alt_bit));
            return Ok(());
        }
        if let (Some(text), true) = (k.unicode, k.keycode == UNICODE_KEYCODE) {
            if k.down {
                for &unit in text.units() {
                    out.push(PostedMessage {
                        to: MsgTarget::Focus,
                        msg: wm::CHAR,
                        wparam: usize::from(unit),
                        lparam: Lparam::Value(1),
                    });
                }
            }
            return Ok(());
        }
        let mut wk = match keys::from_keycode(k.keycode) {
            Some(wk) => wk,
            None if !k.down || k.keycode == kvk::FUNCTION => return Ok(()),
            None => {
                return Err(Error::Unsupported(format!("keycode {:#x} has no Windows equivalent", k.keycode)))
            }
        };
        if keys::native_vk(k.keycode).is_some() {
            if let Some(scan) = env.scan_for_vk(wk.vk).filter(|s| *s != 0) {
                wk.scan = scan;
            }
        } else if wk.positional {
            if let Some(v) = env.vk_for_scan(wk.scan).filter(|v| *v != 0) {
                wk.vk = v;
            }
        }
        // F10 is a system key on its own, like Alt.
        let sys = alt_menu || wk.vk == keys::vk::F1 + 9;
        let repeat = k.down && k.flags.contains(Flags::AUTOREPEAT);
        out.push(key_msg(wk, !k.down, repeat, sys, self.holds(Role::Alt)));
        Ok(())
    }
}

fn key_msg(wk: WinKey, up: bool, repeat: bool, sys: bool, alt: bool) -> PostedMessage {
    let msg = match (sys, up) {
        (false, false) => wm::KEYDOWN,
        (false, true) => wm::KEYUP,
        (true, false) => wm::SYSKEYDOWN,
        (true, true) => wm::SYSKEYUP,
    };
    PostedMessage {
        to: MsgTarget::Focus,
        msg,
        wparam: usize::from(wk.vk),
        lparam: Lparam::Value(key_lparam(wk, up, repeat, alt && sys)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{UnicodeChunk, MAX_UNICODE_UNITS};
    use crate::win::translate::FixedEnv;

    fn plan(p: &mut PostPlanner, e: SynthEvent) -> Vec<PostedMessage> {
        let mut out = Vec::new();
        p.plan(&e, None, &FixedEnv::default(), &mut out).unwrap();
        out
    }

    fn mouse(kind: EventType, button: u32, click_state: i64, flags: Flags) -> SynthEvent {
        SynthEvent::Mouse(MouseEvent {
            kind,
            at: Point::new(10.0, 20.0),
            button,
            click_state,
            flags,
            delta: (0.0, 0.0),
        })
    }

    fn key(kind: EventType, keycode: u16, down: bool) -> SynthEvent {
        SynthEvent::Key(KeyEvent { kind, keycode, down, flags: Flags::NONE, unicode: None })
    }

    #[test]
    fn lparam_packing() {
        assert_eq!(make_lparam(10, 20), (20 << 16) | 10);
        assert_eq!(make_lparam(-1, 0), 0xFFFF);
        assert_eq!(make_lparam(0, -1), 0xFFFF_0000u32 as i32 as isize);
        let a = keys::from_keycode(kvk::ANSI_A).unwrap();
        assert_eq!(key_lparam(a, false, false, false), 0x001E_0001);
        assert_eq!(key_lparam(a, true, false, false) as u32, 0xC01E_0001);
        assert_eq!(key_lparam(a, false, true, false) as u32, 0x401E_0001);
        let left = keys::from_keycode(kvk::LEFT_ARROW).unwrap();
        assert_eq!(key_lparam(left, false, false, true) as u32, 0x214B_0001);
    }

    #[test]
    fn clicks_and_double_clicks() {
        let mut p = PostPlanner::default();
        let msgs: Vec<_> = [
            mouse(EventType::LeftMouseDown, 0, 1, Flags::NONE),
            mouse(EventType::LeftMouseUp, 0, 1, Flags::NONE),
            mouse(EventType::LeftMouseDown, 0, 2, Flags::NONE),
            mouse(EventType::LeftMouseUp, 0, 2, Flags::NONE),
            mouse(EventType::LeftMouseDown, 0, 3, Flags::NONE),
        ]
        .into_iter()
        .flat_map(|e| plan(&mut p, e))
        .collect();
        let ids: Vec<(u32, usize)> = msgs.iter().map(|m| (m.msg, m.wparam)).collect();
        assert_eq!(
            ids,
            [
                (wm::LBUTTONDOWN, mk::LBUTTON),
                (wm::LBUTTONUP, 0),
                (wm::LBUTTONDBLCLK, mk::LBUTTON),
                (wm::LBUTTONUP, 0),
                (wm::LBUTTONDOWN, mk::LBUTTON)
            ]
        );
        assert!(msgs.iter().all(|m| m.to == MsgTarget::Under(Point::new(10.0, 20.0))));
        assert!(msgs.iter().all(|m| m.lparam == Lparam::Client(Point::new(10.0, 20.0))));
        assert_eq!(dblclk_to_down(wm::LBUTTONDBLCLK), wm::LBUTTONDOWN);
        assert_eq!(dblclk_to_down(wm::XBUTTONDBLCLK), wm::XBUTTONDOWN);
        assert_eq!(dblclk_to_down(wm::MOUSEMOVE), wm::MOUSEMOVE);
    }

    #[test]
    fn drags_carry_button_and_modifier_state() {
        let mut p = PostPlanner::default();
        plan(&mut p, mouse(EventType::RightMouseDown, 1, 1, Flags::NONE));
        let m = plan(&mut p, mouse(EventType::RightMouseDragged, 1, 1, Flags::SHIFT | Flags::COMMAND));
        assert_eq!((m[0].msg, m[0].wparam), (wm::MOUSEMOVE, mk::RBUTTON | mk::SHIFT | mk::CONTROL));
        let x = plan(&mut p, mouse(EventType::OtherMouseDown, 4, 1, Flags::NONE));
        assert_eq!((x[0].msg, x[0].wparam), (wm::XBUTTONDOWN, mk::RBUTTON | mk::XBUTTON2 | (2 << 16)));
        assert!(p
            .plan(
                &mouse(EventType::OtherMouseDown, 7, 1, Flags::NONE),
                None,
                &FixedEnv::default(),
                &mut Vec::new()
            )
            .is_err());
        assert!(plan(&mut p, mouse(EventType::OtherMouseUp, 7, 1, Flags::NONE)).is_empty());
    }

    #[test]
    fn keys_and_text() {
        let mut p = PostPlanner::default();
        let m = plan(&mut p, key(EventType::KeyDown, kvk::RETURN, true));
        assert_eq!((m[0].msg, m[0].wparam, m[0].to), (wm::KEYDOWN, 0x0D, MsgTarget::Focus));
        let m = plan(&mut p, key(EventType::KeyUp, kvk::RETURN, false));
        assert_eq!(m[0].msg, wm::KEYUP);
        let mut chunk = UnicodeChunk::EMPTY;
        assert!(chunk.push_str("a😀"));
        assert!(chunk.len() <= MAX_UNICODE_UNITS);
        let e = SynthEvent::Key(KeyEvent {
            kind: EventType::KeyDown,
            keycode: UNICODE_KEYCODE,
            down: true,
            flags: Flags::NONE,
            unicode: Some(chunk),
        });
        let m = plan(&mut p, e);
        let chars: Vec<usize> = m.iter().map(|m| m.wparam).collect();
        assert_eq!(chars, [0x61, 0xD83D, 0xDE00]);
        assert!(m.iter().all(|m| m.msg == wm::CHAR));
        assert!(plan(
            &mut p,
            SynthEvent::Key(KeyEvent {
                down: false,
                kind: EventType::KeyUp,
                ..match e {
                    SynthEvent::Key(k) => k,
                    _ => unreachable!(),
                }
            })
        )
        .is_empty());
    }

    #[test]
    fn alt_makes_system_keys_and_modifiers_are_counted() {
        let mut p = PostPlanner::default();
        let m = plan(&mut p, key(EventType::FlagsChanged, kvk::OPTION, true));
        assert_eq!((m[0].msg, m[0].wparam), (wm::SYSKEYDOWN, 0x12));
        let m = plan(&mut p, key(EventType::KeyDown, kvk::F4, true));
        assert_eq!(m[0].msg, wm::SYSKEYDOWN);
        assert_ne!(
            m[0].lparam,
            Lparam::Value(key_lparam(keys::from_keycode(kvk::F4).unwrap(), false, false, false))
        );
        plan(&mut p, key(EventType::KeyUp, kvk::F4, false));
        let m = plan(&mut p, key(EventType::FlagsChanged, kvk::OPTION, false));
        assert_eq!(m[0].msg, wm::SYSKEYUP);
        // cmd and ctrl share Ctrl.
        assert_eq!(plan(&mut p, key(EventType::FlagsChanged, kvk::COMMAND, true)).len(), 1);
        assert!(plan(&mut p, key(EventType::FlagsChanged, kvk::CONTROL, true)).is_empty());
        assert!(plan(&mut p, key(EventType::FlagsChanged, kvk::CONTROL, false)).is_empty());
        let m = plan(&mut p, key(EventType::FlagsChanged, kvk::COMMAND, false));
        assert_eq!((m[0].msg, m[0].wparam), (wm::KEYUP, 0x11));
        assert!(plan(&mut p, key(EventType::FlagsChanged, kvk::FUNCTION, true)).is_empty());
        // F10 alone is a system key.
        assert_eq!(plan(&mut p, key(EventType::KeyDown, kvk::F10, true))[0].msg, wm::SYSKEYDOWN);
    }

    #[test]
    fn wheel_messages() {
        let mut p = PostPlanner::default();
        let s = SynthEvent::Scroll(ScrollEvent { at: None, wheel_y: -100, wheel_x: 50, flags: Flags::NONE });
        let mut out = Vec::new();
        p.plan(&s, Some(Point::new(5.0, 6.0)), &FixedEnv::default(), &mut out).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].msg, wm::MOUSEWHEEL);
        assert_eq!((out[0].wparam >> 16) as u16 as i16, -120);
        assert_eq!(out[0].lparam, Lparam::Screen(Point::new(5.0, 6.0)));
        assert_eq!(out[1].msg, wm::MOUSEHWHEEL);
        assert_eq!((out[1].wparam >> 16) as u16 as i16, -60);
        // Huge deltas are split into i16-sized messages that sum exactly.
        let big =
            SynthEvent::Scroll(ScrollEvent { at: None, wheel_y: 100_000, wheel_x: 0, flags: Flags::NONE });
        out.clear();
        p.plan(&big, None, &FixedEnv::default(), &mut out).unwrap();
        let sum: i32 = out.iter().map(|m| i32::from((m.wparam >> 16) as u16 as i16)).sum();
        assert_eq!(sum, 120_000);
        assert!(out.iter().all(|m| m.to == MsgTarget::Focus));
    }

    #[test]
    fn media_is_refused_but_its_release_is_not() {
        let mut p = PostPlanner::default();
        let env = FixedEnv::default();
        let down = SynthEvent::Media(crate::event::MediaEvent { key: 0, down: true });
        assert!(matches!(p.plan(&down, None, &env, &mut Vec::new()), Err(Error::Unsupported(_))));
        let up = SynthEvent::Media(crate::event::MediaEvent { key: 0, down: false });
        assert!(p.plan(&up, None, &env, &mut Vec::new()).is_ok());
    }
}
