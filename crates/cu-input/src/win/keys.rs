//! Windows virtual-key codes, PS/2 set-1 scan codes, and the mapping from this crate's keycodes
//! (macOS virtual keycodes, see [`crate::keycode::kvk`]) to what `SendInput` needs.
//!
//! The driver plans every key as a macOS keycode so that planning is identical on both systems.
//! The Windows sink translates each one here:
//!
//! * **Named keys** (Return, arrows, F-keys, keypad, ...) map to a fixed virtual key plus its
//!   scan code. Arrows, Home/End, Insert/Delete, Page Up/Down, right Ctrl/Alt, keypad Enter and
//!   keypad `/` carry the extended-key flag, as the hardware sends them.
//! * **Main-block character keys** (`kvk::ANSI_*`) are *positional*: they name a physical key,
//!   so the sink asks the current keyboard layout which virtual key sits at that scan code
//!   (`MapVirtualKeyEx`). On AZERTY, `kvk::ANSI_Q` therefore produces `a`, as on a Mac.
//! * **Native virtual keys**: a keycode of `WIN_VK_BASE | vk` passes a Windows virtual key
//!   straight through (scan code from the layout). [`win_vk_key`] builds such a `Key::Raw`; the
//!   Windows layout lookup returns these for `Key::Char`.
//!
//! # Modifiers
//!
//! | `cu_core` modifier / key | Windows key |
//! |---|---|
//! | `cmd` (`command`, `super`, `meta`, `win` all parse to it) | **Ctrl**, so `cmd+s` saves and `cmd+c` copies on both systems |
//! | `ctrl` | Ctrl |
//! | `alt` / `option` | Alt |
//! | `shift` | Shift |
//! | `fn` | nothing (no Windows equivalent; ignored) |
//! | [`windows_key`] (`win_key`, `windows_key`, `lwin` via [`crate::keycode::parse_key`]) | the Windows key |
//!
//! `cmd` and `ctrl` both mean Ctrl; holding both presses Ctrl once and releases it when the
//! last of them is released. `cu_core` parses `super` / `meta` / `win` as `cmd`, so the Windows
//! key itself is reached through [`windows_key`] (macOS: the right Command key), a keycode the
//! driver tracks as a modifier, e.g. `key_down(windows_key())`, `key_chord("r")`, `key_up(...)`.

use cu_core::Key;

use crate::event::Flags;
use crate::keycode::{kvk, nx, KeyStroke, ModMask};

/// Windows virtual-key codes (`VK_*` from `WinUser.h`).
#[allow(missing_docs)]
pub mod vk {
    pub const LBUTTON: u16 = 0x01;
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const CLEAR: u16 = 0x0C;
    pub const RETURN: u16 = 0x0D;
    pub const SHIFT: u16 = 0x10;
    pub const CONTROL: u16 = 0x11;
    pub const MENU: u16 = 0x12;
    pub const PAUSE: u16 = 0x13;
    pub const CAPITAL: u16 = 0x14;
    pub const KANA: u16 = 0x15;
    pub const ESCAPE: u16 = 0x1B;
    pub const SPACE: u16 = 0x20;
    pub const PRIOR: u16 = 0x21;
    pub const NEXT: u16 = 0x22;
    pub const END: u16 = 0x23;
    pub const HOME: u16 = 0x24;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const SNAPSHOT: u16 = 0x2C;
    pub const INSERT: u16 = 0x2D;
    pub const DELETE: u16 = 0x2E;
    pub const LWIN: u16 = 0x5B;
    pub const RWIN: u16 = 0x5C;
    pub const APPS: u16 = 0x5D;
    pub const NUMPAD0: u16 = 0x60;
    pub const MULTIPLY: u16 = 0x6A;
    pub const ADD: u16 = 0x6B;
    pub const SEPARATOR: u16 = 0x6C;
    pub const SUBTRACT: u16 = 0x6D;
    pub const DECIMAL: u16 = 0x6E;
    pub const DIVIDE: u16 = 0x6F;
    pub const F1: u16 = 0x70;
    pub const F24: u16 = 0x87;
    pub const NUMLOCK: u16 = 0x90;
    pub const SCROLL: u16 = 0x91;
    pub const LSHIFT: u16 = 0xA0;
    pub const RSHIFT: u16 = 0xA1;
    pub const LCONTROL: u16 = 0xA2;
    pub const RCONTROL: u16 = 0xA3;
    pub const LMENU: u16 = 0xA4;
    pub const RMENU: u16 = 0xA5;
    pub const VOLUME_MUTE: u16 = 0xAD;
    pub const VOLUME_DOWN: u16 = 0xAE;
    pub const VOLUME_UP: u16 = 0xAF;
    pub const MEDIA_NEXT_TRACK: u16 = 0xB0;
    pub const MEDIA_PREV_TRACK: u16 = 0xB1;
    pub const MEDIA_STOP: u16 = 0xB2;
    pub const MEDIA_PLAY_PAUSE: u16 = 0xB3;
    pub const OEM_1: u16 = 0xBA;
    pub const OEM_PLUS: u16 = 0xBB;
    pub const OEM_COMMA: u16 = 0xBC;
    pub const OEM_MINUS: u16 = 0xBD;
    pub const OEM_PERIOD: u16 = 0xBE;
    pub const OEM_2: u16 = 0xBF;
    pub const OEM_3: u16 = 0xC0;
    pub const OEM_4: u16 = 0xDB;
    pub const OEM_5: u16 = 0xDC;
    pub const OEM_6: u16 = 0xDD;
    pub const OEM_7: u16 = 0xDE;
    pub const OEM_102: u16 = 0xE2;
    pub const PACKET: u16 = 0xE7;
}

/// Keycodes at or above this value carry a Windows virtual key in their low byte instead of a
/// macOS keycode (see the module docs). macOS keycodes stay below `0x80`.
pub const WIN_VK_BASE: u16 = 0x8000;

/// A `Key::Raw` that sends Windows virtual key `vk` as is.
pub const fn win_vk_key(vk: u8) -> Key {
    Key::Raw(WIN_VK_BASE | vk as u16)
}

/// The Windows virtual key a keycode carries directly, if it is a native one.
#[inline]
pub const fn native_vk(code: u16) -> Option<u16> {
    if code & WIN_VK_BASE != 0 {
        Some(code & 0xFF)
    } else {
        None
    }
}

/// The Windows key (Start). On macOS this is the right Command key, the key in the same place.
/// The driver tracks it as a held modifier.
pub const fn windows_key() -> Key {
    Key::Raw(kvk::RIGHT_COMMAND)
}

/// One key as `SendInput` wants it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WinKey {
    /// Virtual key. For positional keys this is the US-layout default; the sink replaces it
    /// with whatever the current layout has at [`WinKey::scan`].
    pub vk: u16,
    /// Set-1 scan code; `0xE0xx` for extended keys.
    pub scan: u16,
    /// The key names a physical position, not a fixed virtual key.
    pub positional: bool,
}

impl WinKey {
    const fn fixed(vk: u16, scan: u16) -> Self {
        Self { vk, scan, positional: false }
    }

    const fn pos(vk: u16, scan: u16) -> Self {
        Self { vk, scan, positional: true }
    }

    /// Whether the key needs `KEYEVENTF_EXTENDEDKEY` (its scan code has the `E0` prefix).
    #[inline]
    pub const fn extended(&self) -> bool {
        self.scan >> 8 == 0xE0
    }
}

/// The Windows key for a (macOS) keycode, or `None` for keys Windows has no equivalent of
/// (Fn, JIS Eisu). Native codes (`WIN_VK_BASE | vk`) come back with a scan code from
/// [`default_scan`]; the real sink asks the layout instead.
pub const fn from_keycode(code: u16) -> Option<WinKey> {
    if let Some(v) = native_vk(code) {
        return Some(WinKey::fixed(v, default_scan(v)));
    }
    use WinKey as K;
    Some(match code {
        kvk::ANSI_A => K::pos(0x41, 0x1E),
        kvk::ANSI_S => K::pos(0x53, 0x1F),
        kvk::ANSI_D => K::pos(0x44, 0x20),
        kvk::ANSI_F => K::pos(0x46, 0x21),
        kvk::ANSI_H => K::pos(0x48, 0x23),
        kvk::ANSI_G => K::pos(0x47, 0x22),
        kvk::ANSI_Z => K::pos(0x5A, 0x2C),
        kvk::ANSI_X => K::pos(0x58, 0x2D),
        kvk::ANSI_C => K::pos(0x43, 0x2E),
        kvk::ANSI_V => K::pos(0x56, 0x2F),
        kvk::ISO_SECTION => K::pos(vk::OEM_102, 0x56),
        kvk::ANSI_B => K::pos(0x42, 0x30),
        kvk::ANSI_Q => K::pos(0x51, 0x10),
        kvk::ANSI_W => K::pos(0x57, 0x11),
        kvk::ANSI_E => K::pos(0x45, 0x12),
        kvk::ANSI_R => K::pos(0x52, 0x13),
        kvk::ANSI_Y => K::pos(0x59, 0x15),
        kvk::ANSI_T => K::pos(0x54, 0x14),
        kvk::ANSI_1 => K::pos(0x31, 0x02),
        kvk::ANSI_2 => K::pos(0x32, 0x03),
        kvk::ANSI_3 => K::pos(0x33, 0x04),
        kvk::ANSI_4 => K::pos(0x34, 0x05),
        kvk::ANSI_6 => K::pos(0x36, 0x07),
        kvk::ANSI_5 => K::pos(0x35, 0x06),
        kvk::ANSI_EQUAL => K::pos(vk::OEM_PLUS, 0x0D),
        kvk::ANSI_9 => K::pos(0x39, 0x0A),
        kvk::ANSI_7 => K::pos(0x37, 0x08),
        kvk::ANSI_MINUS => K::pos(vk::OEM_MINUS, 0x0C),
        kvk::ANSI_8 => K::pos(0x38, 0x09),
        kvk::ANSI_0 => K::pos(0x30, 0x0B),
        kvk::ANSI_RIGHT_BRACKET => K::pos(vk::OEM_6, 0x1B),
        kvk::ANSI_O => K::pos(0x4F, 0x18),
        kvk::ANSI_U => K::pos(0x55, 0x16),
        kvk::ANSI_LEFT_BRACKET => K::pos(vk::OEM_4, 0x1A),
        kvk::ANSI_I => K::pos(0x49, 0x17),
        kvk::ANSI_P => K::pos(0x50, 0x19),
        kvk::RETURN => K::fixed(vk::RETURN, 0x1C),
        kvk::ANSI_L => K::pos(0x4C, 0x26),
        kvk::ANSI_J => K::pos(0x4A, 0x24),
        kvk::ANSI_QUOTE => K::pos(vk::OEM_7, 0x28),
        kvk::ANSI_K => K::pos(0x4B, 0x25),
        kvk::ANSI_SEMICOLON => K::pos(vk::OEM_1, 0x27),
        kvk::ANSI_BACKSLASH => K::pos(vk::OEM_5, 0x2B),
        kvk::ANSI_COMMA => K::pos(vk::OEM_COMMA, 0x33),
        kvk::ANSI_SLASH => K::pos(vk::OEM_2, 0x35),
        kvk::ANSI_N => K::pos(0x4E, 0x31),
        kvk::ANSI_M => K::pos(0x4D, 0x32),
        kvk::ANSI_PERIOD => K::pos(vk::OEM_PERIOD, 0x34),
        kvk::TAB => K::fixed(vk::TAB, 0x0F),
        kvk::SPACE => K::fixed(vk::SPACE, 0x39),
        kvk::ANSI_GRAVE => K::pos(vk::OEM_3, 0x29),
        kvk::DELETE => K::fixed(vk::BACK, 0x0E),
        kvk::ESCAPE => K::fixed(vk::ESCAPE, 0x01),
        kvk::RIGHT_COMMAND => K::fixed(vk::LWIN, 0xE05B),
        kvk::COMMAND => K::fixed(vk::CONTROL, 0x1D),
        kvk::SHIFT => K::fixed(vk::SHIFT, 0x2A),
        kvk::CAPS_LOCK => K::fixed(vk::CAPITAL, 0x3A),
        kvk::OPTION => K::fixed(vk::MENU, 0x38),
        kvk::CONTROL => K::fixed(vk::CONTROL, 0x1D),
        kvk::RIGHT_SHIFT => K::fixed(vk::SHIFT, 0x36),
        kvk::RIGHT_OPTION => K::fixed(vk::MENU, 0xE038),
        kvk::RIGHT_CONTROL => K::fixed(vk::CONTROL, 0xE01D),
        kvk::F17 => K::fixed(vk::F1 + 16, 0x68),
        kvk::KEYPAD_DECIMAL => K::fixed(vk::DECIMAL, 0x53),
        kvk::KEYPAD_MULTIPLY => K::fixed(vk::MULTIPLY, 0x37),
        kvk::KEYPAD_PLUS => K::fixed(vk::ADD, 0x4E),
        kvk::KEYPAD_CLEAR => K::fixed(vk::CLEAR, 0x4C),
        kvk::VOLUME_UP => K::fixed(vk::VOLUME_UP, 0xE030),
        kvk::VOLUME_DOWN => K::fixed(vk::VOLUME_DOWN, 0xE02E),
        kvk::MUTE => K::fixed(vk::VOLUME_MUTE, 0xE020),
        kvk::KEYPAD_DIVIDE => K::fixed(vk::DIVIDE, 0xE035),
        kvk::KEYPAD_ENTER => K::fixed(vk::RETURN, 0xE01C),
        kvk::KEYPAD_MINUS => K::fixed(vk::SUBTRACT, 0x4A),
        kvk::F18 => K::fixed(vk::F1 + 17, 0x69),
        kvk::F19 => K::fixed(vk::F1 + 18, 0x6A),
        // PC keyboards have no keypad '='; the main-block '=' key types the same character.
        kvk::KEYPAD_EQUALS => K::pos(vk::OEM_PLUS, 0x0D),
        kvk::KEYPAD_0 => K::fixed(vk::NUMPAD0, 0x52),
        kvk::KEYPAD_1 => K::fixed(vk::NUMPAD0 + 1, 0x4F),
        kvk::KEYPAD_2 => K::fixed(vk::NUMPAD0 + 2, 0x50),
        kvk::KEYPAD_3 => K::fixed(vk::NUMPAD0 + 3, 0x51),
        kvk::KEYPAD_4 => K::fixed(vk::NUMPAD0 + 4, 0x4B),
        kvk::KEYPAD_5 => K::fixed(vk::NUMPAD0 + 5, 0x4C),
        kvk::KEYPAD_6 => K::fixed(vk::NUMPAD0 + 6, 0x4D),
        kvk::KEYPAD_7 => K::fixed(vk::NUMPAD0 + 7, 0x47),
        kvk::F20 => K::fixed(vk::F1 + 19, 0x6B),
        kvk::KEYPAD_8 => K::fixed(vk::NUMPAD0 + 8, 0x48),
        kvk::KEYPAD_9 => K::fixed(vk::NUMPAD0 + 9, 0x49),
        kvk::JIS_YEN => K::pos(vk::OEM_5, 0x7D),
        kvk::JIS_UNDERSCORE => K::pos(vk::OEM_102, 0x73),
        kvk::JIS_KEYPAD_COMMA => K::fixed(vk::SEPARATOR, 0x7E),
        kvk::JIS_KANA => K::fixed(vk::KANA, 0x70),
        kvk::F5 => K::fixed(vk::F1 + 4, 0x3F),
        kvk::F6 => K::fixed(vk::F1 + 5, 0x40),
        kvk::F7 => K::fixed(vk::F1 + 6, 0x41),
        kvk::F3 => K::fixed(vk::F1 + 2, 0x3D),
        kvk::F8 => K::fixed(vk::F1 + 7, 0x42),
        kvk::F9 => K::fixed(vk::F1 + 8, 0x43),
        kvk::F11 => K::fixed(vk::F1 + 10, 0x57),
        kvk::F13 => K::fixed(vk::F1 + 12, 0x64),
        kvk::F16 => K::fixed(vk::F1 + 15, 0x67),
        kvk::F14 => K::fixed(vk::F1 + 13, 0x65),
        kvk::F10 => K::fixed(vk::F1 + 9, 0x44),
        kvk::F12 => K::fixed(vk::F1 + 11, 0x58),
        kvk::F15 => K::fixed(vk::F1 + 14, 0x66),
        kvk::HELP => K::fixed(vk::INSERT, 0xE052),
        kvk::HOME => K::fixed(vk::HOME, 0xE047),
        kvk::PAGE_UP => K::fixed(vk::PRIOR, 0xE049),
        kvk::FORWARD_DELETE => K::fixed(vk::DELETE, 0xE053),
        kvk::F4 => K::fixed(vk::F1 + 3, 0x3E),
        kvk::END => K::fixed(vk::END, 0xE04F),
        kvk::F2 => K::fixed(vk::F1 + 1, 0x3C),
        kvk::PAGE_DOWN => K::fixed(vk::NEXT, 0xE051),
        kvk::F1 => K::fixed(vk::F1, 0x3B),
        kvk::LEFT_ARROW => K::fixed(vk::LEFT, 0xE04B),
        kvk::RIGHT_ARROW => K::fixed(vk::RIGHT, 0xE04D),
        kvk::DOWN_ARROW => K::fixed(vk::DOWN, 0xE050),
        kvk::UP_ARROW => K::fixed(vk::UP, 0xE048),
        _ => return None,
    })
}

/// The Windows key for a media key (`NX_KEYTYPE_*`), or `None` where Windows has no virtual key
/// (brightness, eject, ...).
pub const fn from_media(nx_key: u8) -> Option<WinKey> {
    Some(match nx_key {
        nx::SOUND_UP => WinKey::fixed(vk::VOLUME_UP, 0xE030),
        nx::SOUND_DOWN => WinKey::fixed(vk::VOLUME_DOWN, 0xE02E),
        nx::MUTE => WinKey::fixed(vk::VOLUME_MUTE, 0xE020),
        nx::PLAY => WinKey::fixed(vk::MEDIA_PLAY_PAUSE, 0xE022),
        nx::NEXT | nx::FAST => WinKey::fixed(vk::MEDIA_NEXT_TRACK, 0xE019),
        nx::PREVIOUS | nx::REWIND => WinKey::fixed(vk::MEDIA_PREV_TRACK, 0xE010),
        _ => return None,
    })
}

/// US-layout set-1 scan code (with `E0` prefix for extended keys) of a virtual key; 0 when the
/// key has none. The real sink asks the current layout (`MapVirtualKeyEx`) and uses this only
/// as a fallback.
pub const fn default_scan(v: u16) -> u16 {
    match v {
        vk::BACK => 0x0E,
        vk::TAB => 0x0F,
        vk::CLEAR => 0x4C,
        vk::RETURN => 0x1C,
        vk::SHIFT | vk::LSHIFT => 0x2A,
        vk::RSHIFT => 0x36,
        vk::CONTROL | vk::LCONTROL => 0x1D,
        vk::RCONTROL => 0xE01D,
        vk::MENU | vk::LMENU => 0x38,
        vk::RMENU => 0xE038,
        vk::PAUSE => 0x45,
        vk::CAPITAL => 0x3A,
        vk::ESCAPE => 0x01,
        vk::SPACE => 0x39,
        vk::PRIOR => 0xE049,
        vk::NEXT => 0xE051,
        vk::END => 0xE04F,
        vk::HOME => 0xE047,
        vk::LEFT => 0xE04B,
        vk::UP => 0xE048,
        vk::RIGHT => 0xE04D,
        vk::DOWN => 0xE050,
        vk::SNAPSHOT => 0xE037,
        vk::INSERT => 0xE052,
        vk::DELETE => 0xE053,
        vk::LWIN => 0xE05B,
        vk::RWIN => 0xE05C,
        vk::APPS => 0xE05D,
        vk::MULTIPLY => 0x37,
        vk::ADD => 0x4E,
        vk::SUBTRACT => 0x4A,
        vk::DECIMAL => 0x53,
        vk::DIVIDE => 0xE035,
        vk::NUMLOCK => 0xE045,
        vk::SCROLL => 0x46,
        vk::VOLUME_MUTE => 0xE020,
        vk::VOLUME_DOWN => 0xE02E,
        vk::VOLUME_UP => 0xE030,
        vk::MEDIA_NEXT_TRACK => 0xE019,
        vk::MEDIA_PREV_TRACK => 0xE010,
        vk::MEDIA_STOP => 0xE024,
        vk::MEDIA_PLAY_PAUSE => 0xE022,
        vk::OEM_1 => 0x27,
        vk::OEM_PLUS => 0x0D,
        vk::OEM_COMMA => 0x33,
        vk::OEM_MINUS => 0x0C,
        vk::OEM_PERIOD => 0x34,
        vk::OEM_2 => 0x35,
        vk::OEM_3 => 0x29,
        vk::OEM_4 => 0x1A,
        vk::OEM_5 => 0x2B,
        vk::OEM_6 => 0x1B,
        vk::OEM_7 => 0x28,
        vk::OEM_102 => 0x56,
        0x30 => 0x0B,
        0x31..=0x39 => v - 0x31 + 0x02,
        0x41..=0x5A => {
            const LETTERS: [u16; 26] = [
                0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18,
                0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
            ];
            LETTERS[(v - 0x41) as usize]
        }
        0x60 => 0x52,
        0x61..=0x63 => 0x4F + (v - 0x61),
        0x64..=0x66 => 0x4B + (v - 0x64),
        0x67..=0x69 => 0x47 + (v - 0x67),
        0x70..=0x79 => 0x3B + (v - 0x70),
        0x7A => 0x57,
        0x7B => 0x58,
        0x7C..=0x86 => 0x64 + (v - 0x7C),
        0x87 => 0x76,
        _ => 0,
    }
}

/// Virtual keys that are extended even when the layout reports a scan code without the `E0`
/// prefix (Windows' own list for `KEYEVENTF_EXTENDEDKEY`).
pub const fn is_extended_vk(v: u16) -> bool {
    matches!(
        v,
        vk::PRIOR
            | vk::NEXT
            | vk::END
            | vk::HOME
            | vk::LEFT
            | vk::UP
            | vk::RIGHT
            | vk::DOWN
            | vk::SNAPSHOT
            | vk::INSERT
            | vk::DELETE
            | vk::LWIN
            | vk::RWIN
            | vk::APPS
            | vk::DIVIDE
            | vk::NUMLOCK
            | vk::RCONTROL
            | vk::RMENU
    ) || matches!(v, 0xA6..=0xB7)
}

/// A held-modifier role on Windows. Several macOS keycodes share one role (`cmd` and `ctrl`
/// are both Ctrl).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Role {
    Ctrl = 0,
    Alt = 1,
    Shift = 2,
    Win = 3,
}

impl Role {
    /// Press order (release is the reverse).
    pub const ORDER: [Role; 4] = [Role::Ctrl, Role::Alt, Role::Shift, Role::Win];

    /// The key pressed for this role when only a flag asks for it.
    pub const fn key(self) -> WinKey {
        match self {
            Role::Ctrl => WinKey::fixed(vk::CONTROL, 0x1D),
            Role::Alt => WinKey::fixed(vk::MENU, 0x38),
            Role::Shift => WinKey::fixed(vk::SHIFT, 0x2A),
            Role::Win => WinKey::fixed(vk::LWIN, 0xE05B),
        }
    }

    #[inline]
    pub const fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// The role of a modifier keycode (macOS keycodes as [`crate::keycode::Modifier`] knows them;
/// `kvk::RIGHT_COMMAND` is the Windows key). `None` for Fn and non-modifiers.
pub const fn role_of_keycode(code: u16) -> Option<Role> {
    Some(match code {
        kvk::COMMAND | kvk::CONTROL | kvk::RIGHT_CONTROL => Role::Ctrl,
        kvk::RIGHT_COMMAND => Role::Win,
        kvk::OPTION | kvk::RIGHT_OPTION => Role::Alt,
        kvk::SHIFT | kvk::RIGHT_SHIFT => Role::Shift,
        _ => return None,
    })
}

/// The roles an event's flags ask to be held, as a bit set of [`Role::bit`]. `COMMAND` is Ctrl,
/// unless only the right-Command device bit is set (the Windows key).
pub const fn roles_for_flags(flags: Flags) -> u8 {
    let mut set = 0;
    if flags.contains(Flags::COMMAND) {
        let right_only = flags.contains(Flags::DEVICE_RCMD) && !flags.contains(Flags::DEVICE_LCMD);
        set |= if right_only { Role::Win.bit() } else { Role::Ctrl.bit() };
    }
    if flags.contains(Flags::CONTROL) {
        set |= Role::Ctrl.bit();
    }
    if flags.contains(Flags::ALTERNATE) {
        set |= Role::Alt.bit();
    }
    if flags.contains(Flags::SHIFT) {
        set |= Role::Shift.bit();
    }
    set
}

/// Turn a `VkKeyScanEx` result (virtual key in the low byte, shift state in the high byte;
/// `-1` for "no key") into a keystroke with a native keycode. Only plain, Shift, and AltGr
/// (Ctrl+Alt, optionally with Shift) combinations are accepted: Ctrl-only and Alt-only results
/// are control characters or menu accelerators, and the other bits (Hankaku, ...) need state
/// the driver cannot set, so those characters go out as Unicode instead.
pub const fn stroke_from_vk_scan(result: i16) -> Option<KeyStroke> {
    if result == -1 {
        return None;
    }
    let v = (result as u16) & 0xFF;
    let state = ((result as u16) >> 8) as u8;
    let mods = match state {
        0 => ModMask::NONE,
        1 => ModMask::SHIFT,
        6 => ModMask(ModMask::CONTROL.0 | ModMask::ALT.0),
        7 => ModMask(ModMask::CONTROL.0 | ModMask::ALT.0 | ModMask::SHIFT.0),
        _ => return None,
    };
    if v == 0 || v == 0xFF {
        return None;
    }
    Some(KeyStroke::new(WIN_VK_BASE | v, mods))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keycode::{key_target, KeyTarget, Modifier, KEYPAD, US_ANSI};

    fn code_of(key: Key) -> u16 {
        match key_target(key).unwrap() {
            KeyTarget::Code(c) => c,
            other => panic!("{key}: {other:?}"),
        }
    }

    #[test]
    fn named_keys_have_expected_vks_and_extended_flags() {
        let cases = [
            (Key::Return, vk::RETURN, false),
            (Key::Tab, vk::TAB, false),
            (Key::Space, vk::SPACE, false),
            (Key::Delete, vk::BACK, false),
            (Key::ForwardDelete, vk::DELETE, true),
            (Key::Escape, vk::ESCAPE, false),
            (Key::Left, vk::LEFT, true),
            (Key::Right, vk::RIGHT, true),
            (Key::Up, vk::UP, true),
            (Key::Down, vk::DOWN, true),
            (Key::Home, vk::HOME, true),
            (Key::End, vk::END, true),
            (Key::PageUp, vk::PRIOR, true),
            (Key::PageDown, vk::NEXT, true),
            (Key::Help, vk::INSERT, true),
            (Key::CapsLock, vk::CAPITAL, false),
            (Key::Command, vk::CONTROL, false),
            (Key::Control, vk::CONTROL, false),
            (Key::Alt, vk::MENU, false),
            (Key::Shift, vk::SHIFT, false),
        ];
        for (key, v, ext) in cases {
            let k = from_keycode(code_of(key)).unwrap_or_else(|| panic!("{key} unmapped"));
            assert_eq!((k.vk, k.extended(), k.positional), (v, ext, false), "{key}");
            assert_eq!(is_extended_vk(v), ext, "{key}");
        }
        assert_eq!(from_keycode(kvk::FUNCTION), None);
        assert_eq!(from_keycode(kvk::JIS_EISU), None);
    }

    #[test]
    fn function_keys_are_consecutive() {
        for n in 1..=20u8 {
            let k = from_keycode(code_of(Key::F(n))).unwrap();
            assert_eq!(k.vk, vk::F1 + u16::from(n) - 1, "F{n}");
            assert_eq!(k.scan, default_scan(k.vk), "F{n}");
            assert!(!k.extended());
        }
    }

    #[test]
    fn every_us_ansi_key_is_positional_and_round_trips_its_scan() {
        for &(c, code, _) in US_ANSI {
            let k = from_keycode(code).unwrap_or_else(|| panic!("{c:?} unmapped"));
            if c == ' ' {
                continue;
            }
            assert!(k.positional, "{c:?}");
            assert_eq!(default_scan(k.vk), k.scan, "{c:?} vk {:#x}", k.vk);
            if c.is_ascii_alphanumeric() {
                assert_eq!(k.vk, c.to_ascii_uppercase() as u16, "{c:?}");
            }
        }
    }

    #[test]
    fn keypad_keys_are_distinct_from_the_main_block() {
        for &(name, code, _) in KEYPAD {
            let k = from_keycode(code).unwrap_or_else(|| panic!("{name} unmapped"));
            if name == "kp_equals" {
                continue;
            }
            assert!(!k.positional, "{name}");
            if name.len() == 4 {
                assert_eq!(k.vk, vk::NUMPAD0 + u16::from(name.as_bytes()[3] - b'0'), "{name}");
                assert_eq!(default_scan(k.vk), k.scan, "{name}");
            }
        }
        let enter = from_keycode(kvk::KEYPAD_ENTER).unwrap();
        assert_eq!((enter.vk, enter.extended()), (vk::RETURN, true));
        assert!(from_keycode(kvk::KEYPAD_DIVIDE).unwrap().extended());
    }

    #[test]
    fn native_codes_pass_through() {
        let Key::Raw(code) = win_vk_key(vk::APPS as u8) else { unreachable!() };
        assert_eq!(native_vk(code), Some(vk::APPS));
        let k = from_keycode(code).unwrap();
        assert_eq!((k.vk, k.scan, k.extended()), (vk::APPS, 0xE05D, true));
        assert_eq!(native_vk(kvk::ANSI_A), None);
        assert_eq!(Modifier::from_keycode(code), None);
        assert_eq!(default_scan(0x87), 0x76, "F24");
        assert_eq!(default_scan(0x41), 0x1E);
        assert_eq!(default_scan(0x5A), 0x2C);
        assert_eq!(default_scan(0x63), 0x51, "numpad 3");
    }

    #[test]
    fn modifier_roles() {
        for m in Modifier::ORDER {
            let role = role_of_keycode(m.keycode());
            let expected = match m {
                Modifier::Control | Modifier::Command => Some(Role::Ctrl),
                Modifier::Alt => Some(Role::Alt),
                Modifier::Shift => Some(Role::Shift),
                Modifier::Function => None,
            };
            assert_eq!(role, expected, "{m:?}");
        }
        assert_eq!(role_of_keycode(kvk::RIGHT_COMMAND), Some(Role::Win));
        assert_eq!(code_of(windows_key()), kvk::RIGHT_COMMAND);
        assert_eq!(from_keycode(kvk::RIGHT_COMMAND).unwrap().vk, vk::LWIN);
        let ctrl_shift = ModMask::from(cu_core::Modifiers { cmd: true, shift: true, ..Default::default() });
        assert_eq!(roles_for_flags(ctrl_shift.flags()), Role::Ctrl.bit() | Role::Shift.bit());
        assert_eq!(roles_for_flags(Flags::COMMAND | Flags::DEVICE_RCMD), Role::Win.bit());
        assert_eq!(roles_for_flags(Flags::COMMAND | Flags::CONTROL), Role::Ctrl.bit());
        assert_eq!(roles_for_flags(Flags::SECONDARY_FN | Flags::NUMERIC_PAD), 0);
    }

    #[test]
    fn vk_key_scan_results() {
        assert_eq!(stroke_from_vk_scan(-1), None);
        assert_eq!(stroke_from_vk_scan(0x41), Some(KeyStroke::new(WIN_VK_BASE | 0x41, ModMask::NONE)));
        assert_eq!(stroke_from_vk_scan(0x141), Some(KeyStroke::new(WIN_VK_BASE | 0x41, ModMask::SHIFT)));
        let altgr = stroke_from_vk_scan(0x651).unwrap();
        assert_eq!(altgr.mods, ModMask(ModMask::CONTROL.0 | ModMask::ALT.0));
        assert_eq!(stroke_from_vk_scan(0x243), None, "ctrl-only is a control character");
        assert_eq!(stroke_from_vk_scan(0x443), None, "alt-only");
        assert_eq!(stroke_from_vk_scan(0x841), None, "hankaku");
    }

    #[test]
    fn media_keys() {
        assert_eq!(from_media(nx::SOUND_UP).unwrap().vk, vk::VOLUME_UP);
        assert_eq!(from_media(nx::PLAY).unwrap().vk, vk::MEDIA_PLAY_PAUSE);
        assert!(from_media(nx::PLAY).unwrap().extended());
        assert_eq!(from_media(nx::BRIGHTNESS_UP), None);
    }
}
