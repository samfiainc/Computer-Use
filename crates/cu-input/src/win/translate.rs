//! [`SynthEvent`] → `SendInput` records, as plain data.
//!
//! The Windows sink hands every planned event to a [`Translator`], which appends the
//! `INPUT` records to send in one `SendInput` call. Everything here is platform-free and
//! unit-tested on every OS; the sink only copies [`WinInput`]s into `INPUT` structs.
//!
//! * **Mouse**: one absolute record per event (`MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`,
//!   [`super::coords`]), presses and releases carry the position too so they land exactly.
//!   Moves are `MOUSEEVENTF_MOVE_NOCOALESCE`, so drags arrive as every intermediate point.
//!   Buttons 0–4 (left, right, middle, X1, X2); the logical left/right buttons follow the
//!   user's swapped-buttons setting.
//! * **Clicks**: Windows decides double clicks itself from timing and distance, so the click
//!   state of a press is not sent. Presses with click state ≥ 2 follow the previous one
//!   immediately (well inside the double-click time). A click-state-1 press that would *join*
//!   the previous click into an unwanted double click (same button, inside the double-click
//!   rectangle, within the double-click time) waits until that window has passed — see
//!   [`TranslateOptions::separate_single_clicks`].
//! * **Keys**: virtual key + scan code (+ extended flag) per [`super::keys`]; positional keys
//!   resolve against the current layout. Unicode payloads become `KEYEVENTF_UNICODE` down/up
//!   pairs per UTF-16 unit (surrogate pairs as two units, which is what Windows expects).
//! * **Modifiers** are real key presses on Windows; the event flags macOS reads are not
//!   available. Modifier keys pressed by the driver are reference-counted per role (`cmd` and
//!   `ctrl` are both Ctrl). When an event's flags ask for a modifier nobody holds (a click with
//!   modifiers, flags-only layout typing), it is pressed just around that event.
//! * **Scroll**: pixel deltas become wheel units, `WHEEL_DELTA` (120) per
//!   [`TranslateOptions::wheel_points_per_notch`] points, fractions carried over.

use std::time::Duration;

use cu_core::{Error, Point, Result};

use super::keys::{self, Role, WinKey};
use crate::event::{EventType, KeyEvent, MouseEvent, ScrollEvent, SynthEvent};
use crate::keycode::{kvk, UNICODE_KEYCODE};

/// `KEYEVENTF_EXTENDEDKEY`.
pub const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
/// `KEYEVENTF_KEYUP`.
pub const KEYEVENTF_KEYUP: u32 = 0x0002;
/// `KEYEVENTF_UNICODE`.
pub const KEYEVENTF_UNICODE: u32 = 0x0004;
/// `MOUSEEVENTF_MOVE`.
pub const MOUSEEVENTF_MOVE: u32 = 0x0001;
pub const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
pub const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
pub const MOUSEEVENTF_RIGHTDOWN: u32 = 0x0008;
pub const MOUSEEVENTF_RIGHTUP: u32 = 0x0010;
pub const MOUSEEVENTF_MIDDLEDOWN: u32 = 0x0020;
pub const MOUSEEVENTF_MIDDLEUP: u32 = 0x0040;
pub const MOUSEEVENTF_XDOWN: u32 = 0x0080;
pub const MOUSEEVENTF_XUP: u32 = 0x0100;
pub const MOUSEEVENTF_WHEEL: u32 = 0x0800;
pub const MOUSEEVENTF_HWHEEL: u32 = 0x1000;
pub const MOUSEEVENTF_MOVE_NOCOALESCE: u32 = 0x2000;
pub const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
pub const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
/// `WHEEL_DELTA`: one notch of a classic wheel.
pub const WHEEL_DELTA: i32 = 120;
/// `XBUTTON1` / `XBUTTON2` in `mouseData`.
pub const XBUTTON1: i32 = 1;
pub const XBUTTON2: i32 = 2;

const ABS: u32 = MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;

/// Resolution of the millisecond tick clock Windows timestamps input with (`GetTickCount`).
pub const TICK_SLACK_MS: u64 = 16;

/// One `INPUT` record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinInput {
    /// `INPUT_KEYBOARD`: `wVk`, `wScan` (low byte; the `E0` prefix becomes the extended flag),
    /// `dwFlags`.
    Key { vk: u16, scan: u16, flags: u32 },
    /// `INPUT_MOUSE`: `dx`, `dy` (normalised absolute, or 0), `mouseData`, `dwFlags`.
    Mouse { dx: i32, dy: i32, data: i32, flags: u32 },
}

impl WinInput {
    fn key(k: WinKey, up: bool) -> Self {
        let mut flags = if up { KEYEVENTF_KEYUP } else { 0 };
        if k.extended() || keys::is_extended_vk(k.vk) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        WinInput::Key { vk: k.vk, scan: k.scan & 0xFF, flags }
    }

    fn unicode(unit: u16, up: bool) -> Self {
        WinInput::Key { vk: 0, scan: unit, flags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { 0 } }
    }
}

/// What the translator needs from the system (the Windows sink reads the real values; tests
/// use fixed ones).
pub trait WinEnv {
    /// Physical virtual-screen pixel of a logical point.
    fn to_physical(&self, p: Point) -> (i32, i32);
    /// `SendInput` absolute coordinates of a physical pixel.
    fn normalize(&self, physical: (i32, i32)) -> (i32, i32);
    /// The virtual key the current layout has at a scan code (`0xE0xx` for extended), if any.
    fn vk_for_scan(&self, scan: u16) -> Option<u16>;
    /// The scan code (`0xE0xx` for extended) of a virtual key on the current layout, if any.
    fn scan_for_vk(&self, vk: u16) -> Option<u16>;
    /// Whether the user swapped the primary and secondary buttons (`SM_SWAPBUTTON`).
    fn buttons_swapped(&self) -> bool {
        false
    }
    /// Double-click time and rectangle (physical pixels).
    fn double_click(&self) -> DoubleClick {
        DoubleClick::default()
    }
    /// A monotonic millisecond clock.
    fn now_ms(&self) -> u64;
}

/// The system's double-click parameters (`GetDoubleClickTime`, `SM_CXDOUBLECLK`,
/// `SM_CYDOUBLECLK`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoubleClick {
    pub time_ms: u32,
    pub width: i32,
    pub height: i32,
}

impl Default for DoubleClick {
    /// Windows' defaults: 500 ms, 4×4 pixels.
    fn default() -> Self {
        Self { time_ms: 500, width: 4, height: 4 }
    }
}

/// Tunables for [`Translator`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranslateOptions {
    /// How many points of scroll one wheel notch (`WHEEL_DELTA` = 120 units) stands for.
    /// Default 100: Windows scrolls 3 lines per notch by default and browsers render that as
    /// 100 px at 100 % scaling.
    pub wheel_points_per_notch: f64,
    /// Send only whole notches (multiples of 120), carrying the rest, for old apps that ignore
    /// partial wheel deltas. Off by default: modern apps scroll smoothly by any amount.
    pub whole_notches: bool,
    /// Delay a single-click press that Windows would otherwise merge with the previous click
    /// into a double click (see the module docs). On by default; turning it off makes two
    /// quick separate clicks on one spot behave like a double click.
    pub separate_single_clicks: bool,
}

impl Default for TranslateOptions {
    fn default() -> Self {
        Self { wheel_points_per_notch: 100.0, whole_notches: false, separate_single_clicks: true }
    }
}

/// Converts pixel scroll deltas to wheel units with carry-over.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WheelAccumulator {
    rem_y: f64,
    rem_x: f64,
}

impl WheelAccumulator {
    /// Wheel units `(vertical, horizontal)` for CG-convention pixel deltas (`wheel_y` > 0
    /// reveals content above, `wheel_x` > 0 reveals content to the left). Windows' vertical
    /// wheel is positive away from the user (scroll up) and its horizontal wheel positive to
    /// the right, so `wheel_x` is negated.
    pub fn take(&mut self, wheel_y: i32, wheel_x: i32, opts: &TranslateOptions) -> (i32, i32) {
        let per_point = f64::from(WHEEL_DELTA) / opts.wheel_points_per_notch.max(1e-3);
        let step = if opts.whole_notches { f64::from(WHEEL_DELTA) } else { 1.0 };
        let split = |rem: &mut f64, v: f64| -> i32 {
            let total = *rem + v * per_point;
            let whole = (total / step).trunc() * step;
            *rem = total - whole;
            whole.clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
        };
        let y = split(&mut self.rem_y, f64::from(wheel_y));
        let x = split(&mut self.rem_x, -f64::from(wheel_x));
        (y, x)
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Clone, Copy)]
struct LastPress {
    button: u32,
    at: (i32, i32),
    ms: u64,
}

/// Turns [`SynthEvent`]s into [`WinInput`]s, keeping the little state Windows needs: which
/// modifier roles are held (reference-counted), wheel fractions, and the last press for
/// double-click separation. One per sink, used under the sink's lock.
#[derive(Debug, Clone, Default)]
pub struct Translator {
    /// Holders per [`Role`].
    held: [u8; 4],
    /// The key that pressed each role (released with the same key).
    pressed_with: [Option<WinKey>; 4],
    wheel: WheelAccumulator,
    last_press: Option<LastPress>,
    pub options: TranslateOptions,
}

impl Translator {
    pub fn new(options: TranslateOptions) -> Self {
        Self { options, ..Self::default() }
    }

    /// Roles currently held, as a [`Role::bit`] set.
    pub fn held_roles(&self) -> u8 {
        Role::ORDER.iter().filter(|r| self.held[**r as usize] > 0).fold(0, |s, r| s | r.bit())
    }

    /// Forget all state (held roles, wheel fractions, last click).
    pub fn reset(&mut self) {
        let options = self.options;
        *self = Self::new(options);
    }

    /// Append the records for `event` to `out`. Returns how long to wait *before* sending them
    /// (non-zero only to keep a single click from becoming a double click).
    ///
    /// Errors: [`Error::Unsupported`] for presses Windows cannot express (mouse buttons above
    /// X2, keys without a Windows equivalent, media keys without a virtual key). Releases never
    /// fail: an inexpressible release appends nothing.
    pub fn translate(
        &mut self,
        event: &SynthEvent,
        env: &dyn WinEnv,
        out: &mut Vec<WinInput>,
    ) -> Result<Duration> {
        match event {
            SynthEvent::Mouse(m) => self.mouse(m, env, out),
            SynthEvent::Key(k) => self.key(k, env, out).map(|()| Duration::ZERO),
            SynthEvent::Scroll(s) => {
                self.scroll(s, out);
                Ok(Duration::ZERO)
            }
            SynthEvent::Media(m) => {
                match keys::from_media(m.key) {
                    Some(k) => out.push(WinInput::key(k, !m.down)),
                    None if m.down => {
                        return Err(Error::Unsupported(format!(
                            "media key NX_KEYTYPE {} has no Windows virtual key",
                            m.key
                        )))
                    }
                    None => {}
                }
                Ok(Duration::ZERO)
            }
        }
    }

    /// Press the roles in `want` nobody holds, run `body`, release them again.
    fn wrap(&self, want: u8, out: &mut Vec<WinInput>, body: impl FnOnce(&mut Vec<WinInput>)) {
        let missing = want & !self.held_roles();
        for r in Role::ORDER {
            if missing & r.bit() != 0 {
                out.push(WinInput::key(r.key(), false));
            }
        }
        body(out);
        for r in Role::ORDER.iter().rev() {
            if missing & r.bit() != 0 {
                out.push(WinInput::key(r.key(), true));
            }
        }
    }

    fn mouse(&mut self, m: &MouseEvent, env: &dyn WinEnv, out: &mut Vec<WinInput>) -> Result<Duration> {
        let phys = env.to_physical(m.at);
        let (dx, dy) = env.normalize(phys);
        let want = keys::roles_for_flags(m.flags);
        let (flags, data, press) = match m.kind {
            EventType::MouseMoved
            | EventType::LeftMouseDragged
            | EventType::RightMouseDragged
            | EventType::OtherMouseDragged => (MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE, 0, false),
            EventType::LeftMouseDown | EventType::RightMouseDown | EventType::OtherMouseDown => {
                match button_flags(m.button, true, env.buttons_swapped()) {
                    Some((f, d)) => (MOUSEEVENTF_MOVE | f, d, true),
                    None => {
                        return Err(Error::Unsupported(format!(
                            "mouse button {} (Windows has buttons 0-4: left, right, middle, X1, X2)",
                            m.button
                        )))
                    }
                }
            }
            EventType::LeftMouseUp | EventType::RightMouseUp | EventType::OtherMouseUp => {
                match button_flags(m.button, false, env.buttons_swapped()) {
                    Some((f, d)) => (MOUSEEVENTF_MOVE | f, d, false),
                    None => return Ok(Duration::ZERO),
                }
            }
            other => return Err(Error::InvalidArgument(format!("{other:?} is not a mouse event"))),
        };
        let mut wait = Duration::ZERO;
        if press {
            let now = env.now_ms();
            if m.click_state <= 1 && self.options.separate_single_clicks {
                if let Some(last) = self.last_press {
                    let dc = env.double_click();
                    let elapsed = now.saturating_sub(last.ms);
                    let near = (phys.0 - last.at.0).abs() <= dc.width / 2
                        && (phys.1 - last.at.1).abs() <= dc.height / 2;
                    if last.button == m.button && near && elapsed <= u64::from(dc.time_ms) {
                        // The clock ticks every ~15.6 ms, so a measured gap can overstate the
                        // real one by a tick: wait one tick longer than the arithmetic says.
                        wait = Duration::from_millis(u64::from(dc.time_ms) - elapsed + 1 + TICK_SLACK_MS);
                    }
                }
            }
            self.last_press =
                Some(LastPress { button: m.button, at: phys, ms: now + wait.as_millis() as u64 });
        }
        self.wrap(want, out, |out| out.push(WinInput::Mouse { dx, dy, data, flags: flags | ABS }));
        Ok(wait)
    }

    fn scroll(&mut self, s: &ScrollEvent, out: &mut Vec<WinInput>) {
        let (y, x) = self.wheel.take(s.wheel_y, s.wheel_x, &self.options);
        if y == 0 && x == 0 {
            return;
        }
        self.wrap(keys::roles_for_flags(s.flags), out, |out| {
            if y != 0 {
                out.push(WinInput::Mouse { dx: 0, dy: 0, data: y, flags: MOUSEEVENTF_WHEEL });
            }
            if x != 0 {
                out.push(WinInput::Mouse { dx: 0, dy: 0, data: x, flags: MOUSEEVENTF_HWHEEL });
            }
        });
    }

    /// The Windows key for a keycode, resolving positional keys on the current layout and
    /// native ones' scan codes.
    fn resolve(code: u16, env: &dyn WinEnv) -> Option<WinKey> {
        let mut k = keys::from_keycode(code)?;
        if keys::native_vk(code).is_some() {
            if let Some(scan) = env.scan_for_vk(k.vk).filter(|s| *s != 0) {
                k.scan = scan;
            }
        } else if k.positional {
            if let Some(v) = env.vk_for_scan(k.scan).filter(|v| *v != 0) {
                k.vk = v;
            }
        }
        Some(k)
    }

    fn key(&mut self, k: &KeyEvent, env: &dyn WinEnv, out: &mut Vec<WinInput>) -> Result<()> {
        if k.kind == EventType::FlagsChanged {
            return self.flags_changed(k, out);
        }
        if let (Some(text), true) = (k.unicode, k.keycode == UNICODE_KEYCODE) {
            // Text rides on KEYEVENTF_UNICODE: each unit pressed and released on the key-down,
            // so a held "key" never leaves a half-typed character; the key-up sends nothing.
            if k.down {
                self.wrap(keys::roles_for_flags(k.flags), out, |out| {
                    for &unit in text.units() {
                        out.push(WinInput::unicode(unit, false));
                        out.push(WinInput::unicode(unit, true));
                    }
                });
            }
            return Ok(());
        }
        let Some(wk) = Self::resolve(k.keycode, env) else {
            if !k.down || k.keycode == kvk::FUNCTION {
                return Ok(());
            }
            return Err(Error::Unsupported(format!("keycode {:#x} has no Windows equivalent", k.keycode)));
        };
        self.wrap(keys::roles_for_flags(k.flags), out, |out| out.push(WinInput::key(wk, !k.down)));
        Ok(())
    }

    fn flags_changed(&mut self, k: &KeyEvent, out: &mut Vec<WinInput>) -> Result<()> {
        if k.keycode == kvk::CAPS_LOCK {
            if let Some(wk) = keys::from_keycode(kvk::CAPS_LOCK) {
                out.push(WinInput::key(wk, !k.down));
            }
            return Ok(());
        }
        let Some(role) = keys::role_of_keycode(k.keycode) else {
            // Fn and other modifier keys Windows does not have: nothing to send.
            return Ok(());
        };
        let i = role as usize;
        let Some(wk) = keys::from_keycode(k.keycode) else { return Ok(()) };
        if k.down {
            if self.held[i] == 0 {
                out.push(WinInput::key(wk, false));
                self.pressed_with[i] = Some(wk);
            }
            self.held[i] = self.held[i].saturating_add(1);
        } else {
            self.held[i] = self.held[i].saturating_sub(1);
            if self.held[i] == 0 {
                // Release the key that pressed the role (an untracked release uses this one).
                let key = self.pressed_with[i].take().unwrap_or(wk);
                out.push(WinInput::key(key, true));
            }
        }
        Ok(())
    }
}

/// A fixed [`WinEnv`] for tests, benchmarks and dry runs: one monitor, the US layout, unswapped
/// buttons, Windows' default double-click parameters, and a clock that only moves when told.
#[derive(Debug, Clone)]
pub struct FixedEnv {
    pub screen: super::coords::ScreenMap,
    pub swapped: bool,
    pub double_click: DoubleClick,
    /// Overrides of the US layout: `(scan code, virtual key)`.
    pub layout: Vec<(u16, u16)>,
    now: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl Default for FixedEnv {
    fn default() -> Self {
        Self {
            screen: super::coords::ScreenMap::single(1920, 1080, 96),
            swapped: false,
            double_click: DoubleClick::default(),
            layout: Vec::new(),
            now: Default::default(),
        }
    }
}

impl FixedEnv {
    /// Advance the clock.
    pub fn advance(&self, ms: u64) {
        self.now.fetch_add(ms, std::sync::atomic::Ordering::Relaxed);
    }
}

impl WinEnv for FixedEnv {
    fn to_physical(&self, p: Point) -> (i32, i32) {
        self.screen.to_physical(p)
    }

    fn normalize(&self, (x, y): (i32, i32)) -> (i32, i32) {
        self.screen.normalize(x, y)
    }

    fn vk_for_scan(&self, scan: u16) -> Option<u16> {
        if let Some(&(_, v)) = self.layout.iter().find(|(s, _)| *s == scan) {
            return Some(v);
        }
        // The US layout: the lowest virtual key with this scan code, skipping the
        // left/right-specific modifier codes as MapVirtualKeyEx does.
        (1u16..0xFF).filter(|v| !(0xA0..=0xA5).contains(v)).find(|&v| keys::default_scan(v) == scan)
    }

    fn scan_for_vk(&self, vk: u16) -> Option<u16> {
        Some(keys::default_scan(vk)).filter(|s| *s != 0)
    }

    fn buttons_swapped(&self) -> bool {
        self.swapped
    }

    fn double_click(&self) -> DoubleClick {
        self.double_click
    }

    fn now_ms(&self) -> u64 {
        self.now.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// `dwFlags` and `mouseData` for pressing or releasing CG button `button`.
fn button_flags(button: u32, down: bool, swapped: bool) -> Option<(u32, i32)> {
    let button = match (button, swapped) {
        (0, true) => 1,
        (1, true) => 0,
        (b, _) => b,
    };
    Some(match (button, down) {
        (0, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (0, false) => (MOUSEEVENTF_LEFTUP, 0),
        (1, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (1, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (3, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
        (3, false) => (MOUSEEVENTF_XUP, XBUTTON1),
        (4, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
        (4, false) => (MOUSEEVENTF_XUP, XBUTTON2),
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
