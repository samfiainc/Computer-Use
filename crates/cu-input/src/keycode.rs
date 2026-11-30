//! macOS virtual keycodes, media key codes, modifier bookkeeping, and the mapping from
//! [`cu_core::Key`] to what actually gets sent.

use cu_core::{Error, Key, Modifiers, Result};

use crate::event::Flags;

/// macOS virtual keycodes (`kVK_*` from `HIToolbox/Events.h`). Letter, digit and punctuation
/// codes name the key's position on an ANSI keyboard, not the character it produces.
#[allow(missing_docs)]
pub mod kvk {
    pub const ANSI_A: u16 = 0x00;
    pub const ANSI_S: u16 = 0x01;
    pub const ANSI_D: u16 = 0x02;
    pub const ANSI_F: u16 = 0x03;
    pub const ANSI_H: u16 = 0x04;
    pub const ANSI_G: u16 = 0x05;
    pub const ANSI_Z: u16 = 0x06;
    pub const ANSI_X: u16 = 0x07;
    pub const ANSI_C: u16 = 0x08;
    pub const ANSI_V: u16 = 0x09;
    pub const ISO_SECTION: u16 = 0x0A;
    pub const ANSI_B: u16 = 0x0B;
    pub const ANSI_Q: u16 = 0x0C;
    pub const ANSI_W: u16 = 0x0D;
    pub const ANSI_E: u16 = 0x0E;
    pub const ANSI_R: u16 = 0x0F;
    pub const ANSI_Y: u16 = 0x10;
    pub const ANSI_T: u16 = 0x11;
    pub const ANSI_1: u16 = 0x12;
    pub const ANSI_2: u16 = 0x13;
    pub const ANSI_3: u16 = 0x14;
    pub const ANSI_4: u16 = 0x15;
    pub const ANSI_6: u16 = 0x16;
    pub const ANSI_5: u16 = 0x17;
    pub const ANSI_EQUAL: u16 = 0x18;
    pub const ANSI_9: u16 = 0x19;
    pub const ANSI_7: u16 = 0x1A;
    pub const ANSI_MINUS: u16 = 0x1B;
    pub const ANSI_8: u16 = 0x1C;
    pub const ANSI_0: u16 = 0x1D;
    pub const ANSI_RIGHT_BRACKET: u16 = 0x1E;
    pub const ANSI_O: u16 = 0x1F;
    pub const ANSI_U: u16 = 0x20;
    pub const ANSI_LEFT_BRACKET: u16 = 0x21;
    pub const ANSI_I: u16 = 0x22;
    pub const ANSI_P: u16 = 0x23;
    pub const RETURN: u16 = 0x24;
    pub const ANSI_L: u16 = 0x25;
    pub const ANSI_J: u16 = 0x26;
    pub const ANSI_QUOTE: u16 = 0x27;
    pub const ANSI_K: u16 = 0x28;
    pub const ANSI_SEMICOLON: u16 = 0x29;
    pub const ANSI_BACKSLASH: u16 = 0x2A;
    pub const ANSI_COMMA: u16 = 0x2B;
    pub const ANSI_SLASH: u16 = 0x2C;
    pub const ANSI_N: u16 = 0x2D;
    pub const ANSI_M: u16 = 0x2E;
    pub const ANSI_PERIOD: u16 = 0x2F;
    pub const TAB: u16 = 0x30;
    pub const SPACE: u16 = 0x31;
    pub const ANSI_GRAVE: u16 = 0x32;
    /// Backspace.
    pub const DELETE: u16 = 0x33;
    pub const ESCAPE: u16 = 0x35;
    pub const RIGHT_COMMAND: u16 = 0x36;
    pub const COMMAND: u16 = 0x37;
    pub const SHIFT: u16 = 0x38;
    pub const CAPS_LOCK: u16 = 0x39;
    pub const OPTION: u16 = 0x3A;
    pub const CONTROL: u16 = 0x3B;
    pub const RIGHT_SHIFT: u16 = 0x3C;
    pub const RIGHT_OPTION: u16 = 0x3D;
    pub const RIGHT_CONTROL: u16 = 0x3E;
    pub const FUNCTION: u16 = 0x3F;
    pub const F17: u16 = 0x40;
    pub const KEYPAD_DECIMAL: u16 = 0x41;
    pub const KEYPAD_MULTIPLY: u16 = 0x43;
    pub const KEYPAD_PLUS: u16 = 0x45;
    pub const KEYPAD_CLEAR: u16 = 0x47;
    pub const VOLUME_UP: u16 = 0x48;
    pub const VOLUME_DOWN: u16 = 0x49;
    pub const MUTE: u16 = 0x4A;
    pub const KEYPAD_DIVIDE: u16 = 0x4B;
    pub const KEYPAD_ENTER: u16 = 0x4C;
    pub const KEYPAD_MINUS: u16 = 0x4E;
    pub const F18: u16 = 0x4F;
    pub const F19: u16 = 0x50;
    pub const KEYPAD_EQUALS: u16 = 0x51;
    pub const KEYPAD_0: u16 = 0x52;
    pub const KEYPAD_1: u16 = 0x53;
    pub const KEYPAD_2: u16 = 0x54;
    pub const KEYPAD_3: u16 = 0x55;
    pub const KEYPAD_4: u16 = 0x56;
    pub const KEYPAD_5: u16 = 0x57;
    pub const KEYPAD_6: u16 = 0x58;
    pub const KEYPAD_7: u16 = 0x59;
    pub const F20: u16 = 0x5A;
    pub const KEYPAD_8: u16 = 0x5B;
    pub const KEYPAD_9: u16 = 0x5C;
    pub const JIS_YEN: u16 = 0x5D;
    pub const JIS_UNDERSCORE: u16 = 0x5E;
    pub const JIS_KEYPAD_COMMA: u16 = 0x5F;
    pub const F5: u16 = 0x60;
    pub const F6: u16 = 0x61;
    pub const F7: u16 = 0x62;
    pub const F3: u16 = 0x63;
    pub const F8: u16 = 0x64;
    pub const F9: u16 = 0x65;
    pub const JIS_EISU: u16 = 0x66;
    pub const F11: u16 = 0x67;
    pub const JIS_KANA: u16 = 0x68;
    pub const F13: u16 = 0x69;
    pub const F16: u16 = 0x6A;
    pub const F14: u16 = 0x6B;
    pub const F10: u16 = 0x6D;
    pub const F12: u16 = 0x6F;
    pub const F15: u16 = 0x71;
    /// Help / Insert.
    pub const HELP: u16 = 0x72;
    pub const HOME: u16 = 0x73;
    pub const PAGE_UP: u16 = 0x74;
    pub const FORWARD_DELETE: u16 = 0x75;
    pub const F4: u16 = 0x76;
    pub const END: u16 = 0x77;
    pub const F2: u16 = 0x78;
    pub const PAGE_DOWN: u16 = 0x79;
    pub const F1: u16 = 0x7A;
    pub const LEFT_ARROW: u16 = 0x7B;
    pub const RIGHT_ARROW: u16 = 0x7C;
    pub const DOWN_ARROW: u16 = 0x7D;
    pub const UP_ARROW: u16 = 0x7E;
}

/// `NX_KEYTYPE_*` codes for media / special keys (`IOKit/hidsystem/ev_keymap.h`).
#[allow(missing_docs)]
pub mod nx {
    pub const SOUND_UP: u8 = 0;
    pub const SOUND_DOWN: u8 = 1;
    pub const BRIGHTNESS_UP: u8 = 2;
    pub const BRIGHTNESS_DOWN: u8 = 3;
    pub const CAPS_LOCK: u8 = 4;
    pub const HELP: u8 = 5;
    pub const POWER_KEY: u8 = 6;
    pub const MUTE: u8 = 7;
    pub const NUM_LOCK: u8 = 10;
    pub const CONTRAST_UP: u8 = 11;
    pub const CONTRAST_DOWN: u8 = 12;
    pub const LAUNCH_PANEL: u8 = 13;
    pub const EJECT: u8 = 14;
    pub const VIDMIRROR: u8 = 15;
    pub const PLAY: u8 = 16;
    pub const NEXT: u8 = 17;
    pub const PREVIOUS: u8 = 18;
    pub const FAST: u8 = 19;
    pub const REWIND: u8 = 20;
    pub const ILLUMINATION_UP: u8 = 21;
    pub const ILLUMINATION_DOWN: u8 = 22;
    pub const ILLUMINATION_TOGGLE: u8 = 23;
}

/// The keycode used for keyboard events whose text comes from a Unicode payload. The payload
/// overrides the layout's translation, so the specific key only matters to apps that ignore it.
pub const UNICODE_KEYCODE: u16 = kvk::ANSI_A;

/// Keycodes for `F1..=F20`. macOS defines no virtual keycodes for F21–F24.
const F_KEYS: [u16; 20] = [
    kvk::F1,
    kvk::F2,
    kvk::F3,
    kvk::F4,
    kvk::F5,
    kvk::F6,
    kvk::F7,
    kvk::F8,
    kvk::F9,
    kvk::F10,
    kvk::F11,
    kvk::F12,
    kvk::F13,
    kvk::F14,
    kvk::F15,
    kvk::F16,
    kvk::F17,
    kvk::F18,
    kvk::F19,
    kvk::F20,
];

/// One modifier, as a bit in [`ModMask`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Modifier {
    Control = 1,
    Alt = 2,
    Shift = 4,
    Command = 8,
    Function = 16,
}

impl Modifier {
    /// Press order for chords; release happens in reverse.
    pub const ORDER: [Modifier; 5] =
        [Modifier::Control, Modifier::Alt, Modifier::Shift, Modifier::Command, Modifier::Function];

    /// The left-hand key's virtual keycode.
    pub const fn keycode(self) -> u16 {
        match self {
            Modifier::Control => kvk::CONTROL,
            Modifier::Alt => kvk::OPTION,
            Modifier::Shift => kvk::SHIFT,
            Modifier::Command => kvk::COMMAND,
            Modifier::Function => kvk::FUNCTION,
        }
    }

    /// The modifier a keycode belongs to (left or right variant), if any. Caps Lock is a toggle,
    /// not a held modifier, and is not included.
    pub const fn from_keycode(code: u16) -> Option<Modifier> {
        Some(match code {
            kvk::CONTROL | kvk::RIGHT_CONTROL => Modifier::Control,
            kvk::OPTION | kvk::RIGHT_OPTION => Modifier::Alt,
            kvk::SHIFT | kvk::RIGHT_SHIFT => Modifier::Shift,
            kvk::COMMAND | kvk::RIGHT_COMMAND => Modifier::Command,
            kvk::FUNCTION => Modifier::Function,
            _ => return None,
        })
    }

    /// Event flags a held key of this modifier contributes, including the device-dependent bit
    /// for the specific (left or right) key.
    pub const fn flags_for_keycode(code: u16) -> Flags {
        match code {
            kvk::CONTROL => Flags(Flags::CONTROL.0 | Flags::DEVICE_LCTL.0),
            kvk::RIGHT_CONTROL => Flags(Flags::CONTROL.0 | Flags::DEVICE_RCTL.0),
            kvk::OPTION => Flags(Flags::ALTERNATE.0 | Flags::DEVICE_LALT.0),
            kvk::RIGHT_OPTION => Flags(Flags::ALTERNATE.0 | Flags::DEVICE_RALT.0),
            kvk::SHIFT => Flags(Flags::SHIFT.0 | Flags::DEVICE_LSHIFT.0),
            kvk::RIGHT_SHIFT => Flags(Flags::SHIFT.0 | Flags::DEVICE_RSHIFT.0),
            kvk::COMMAND => Flags(Flags::COMMAND.0 | Flags::DEVICE_LCMD.0),
            kvk::RIGHT_COMMAND => Flags(Flags::COMMAND.0 | Flags::DEVICE_RCMD.0),
            kvk::FUNCTION => Flags::SECONDARY_FN,
            _ => Flags::NONE,
        }
    }
}

/// A small set of modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ModMask(pub u8);

impl ModMask {
    pub const NONE: ModMask = ModMask(0);
    pub const SHIFT: ModMask = ModMask(Modifier::Shift as u8);
    pub const ALT: ModMask = ModMask(Modifier::Alt as u8);
    pub const COMMAND: ModMask = ModMask(Modifier::Command as u8);
    pub const CONTROL: ModMask = ModMask(Modifier::Control as u8);
    pub const FUNCTION: ModMask = ModMask(Modifier::Function as u8);

    #[inline]
    pub const fn has(self, m: Modifier) -> bool {
        self.0 & m as u8 != 0
    }

    #[inline]
    pub const fn with(self, m: Modifier) -> ModMask {
        ModMask(self.0 | m as u8)
    }

    #[inline]
    pub const fn without(self, m: Modifier) -> ModMask {
        ModMask(self.0 & !(m as u8))
    }

    #[inline]
    pub const fn union(self, o: ModMask) -> ModMask {
        ModMask(self.0 | o.0)
    }

    #[inline]
    pub const fn minus(self, o: ModMask) -> ModMask {
        ModMask(self.0 & !o.0)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Members in press order.
    pub fn iter(self) -> impl DoubleEndedIterator<Item = Modifier> {
        Modifier::ORDER.into_iter().filter(move |m| self.has(*m))
    }

    /// Flags as if each member were held via its left-hand key.
    pub fn flags(self) -> Flags {
        self.iter().fold(Flags::NONE, |f, m| f | Modifier::flags_for_keycode(m.keycode()))
    }

    pub fn to_modifiers(self) -> Modifiers {
        Modifiers {
            cmd: self.has(Modifier::Command),
            shift: self.has(Modifier::Shift),
            alt: self.has(Modifier::Alt),
            ctrl: self.has(Modifier::Control),
            function: self.has(Modifier::Function),
        }
    }
}

impl From<Modifiers> for ModMask {
    fn from(m: Modifiers) -> Self {
        let mut mask = ModMask::NONE;
        for (on, bit) in [
            (m.ctrl, Modifier::Control),
            (m.alt, Modifier::Alt),
            (m.shift, Modifier::Shift),
            (m.cmd, Modifier::Command),
            (m.function, Modifier::Function),
        ] {
            if on {
                mask = mask.with(bit);
            }
        }
        mask
    }
}

/// A physical key plus the modifiers needed to produce a character with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyStroke {
    pub code: u16,
    pub mods: ModMask,
}

impl KeyStroke {
    pub const fn new(code: u16, mods: ModMask) -> Self {
        Self { code, mods }
    }
}

/// What a [`Key`] turns into before layout lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyTarget {
    /// A fixed virtual keycode (named keys, F-keys, raw codes, modifier keys).
    Code(u16),
    /// A media key sent as an `NX_SYSDEFINED` event.
    Media(u8),
    /// A character that must be resolved against the current keyboard layout.
    Char(char),
}

/// Map a [`Key`] to a keycode, media key, or layout-dependent character.
///
/// Control characters in `Key::Char` map to their keys (`'\n'`/`'\r'` → Return, `'\t'` → Tab,
/// `'\u{8}'`/`'\u{7f}'` → Delete, `'\u{1b}'` → Escape, `' '` → Space). F21–F24 have no macOS
/// keycode and return [`Error::Unsupported`] there; on Windows they map to native virtual keys.
pub fn key_target(key: Key) -> Result<KeyTarget> {
    use KeyTarget::{Code, Media};
    Ok(match key {
        Key::Char(c) => match c {
            '\n' | '\r' => Code(kvk::RETURN),
            '\t' => Code(kvk::TAB),
            ' ' => Code(kvk::SPACE),
            '\u{8}' | '\u{7f}' => Code(kvk::DELETE),
            '\u{1b}' => Code(kvk::ESCAPE),
            c => KeyTarget::Char(c),
        },
        Key::F(n @ 1..=20) => Code(F_KEYS[n as usize - 1]),
        #[cfg(windows)]
        Key::F(n @ 21..=24) => {
            Code(crate::win::keys::WIN_VK_BASE | (crate::win::keys::vk::F1 + u16::from(n) - 1))
        }
        #[cfg(not(windows))]
        Key::F(n @ 21..=24) => return Err(Error::Unsupported(format!("F{n} has no macOS virtual keycode"))),
        Key::F(n) => return Err(Error::InvalidArgument(format!("no such function key F{n}"))),
        Key::Raw(code) => Code(code),
        Key::Return => Code(kvk::RETURN),
        Key::Tab => Code(kvk::TAB),
        Key::Space => Code(kvk::SPACE),
        Key::Delete => Code(kvk::DELETE),
        Key::ForwardDelete => Code(kvk::FORWARD_DELETE),
        Key::Escape => Code(kvk::ESCAPE),
        Key::Left => Code(kvk::LEFT_ARROW),
        Key::Right => Code(kvk::RIGHT_ARROW),
        Key::Up => Code(kvk::UP_ARROW),
        Key::Down => Code(kvk::DOWN_ARROW),
        Key::Home => Code(kvk::HOME),
        Key::End => Code(kvk::END),
        Key::PageUp => Code(kvk::PAGE_UP),
        Key::PageDown => Code(kvk::PAGE_DOWN),
        Key::CapsLock => Code(kvk::CAPS_LOCK),
        Key::Help => Code(kvk::HELP),
        Key::Command => Code(kvk::COMMAND),
        Key::Shift => Code(kvk::SHIFT),
        Key::Alt => Code(kvk::OPTION),
        Key::Control => Code(kvk::CONTROL),
        Key::Function => Code(kvk::FUNCTION),
        Key::VolumeUp => Media(nx::SOUND_UP),
        Key::VolumeDown => Media(nx::SOUND_DOWN),
        Key::Mute => Media(nx::MUTE),
        Key::BrightnessUp => Media(nx::BRIGHTNESS_UP),
        Key::BrightnessDown => Media(nx::BRIGHTNESS_DOWN),
        Key::PlayPause => Media(nx::PLAY),
        Key::NextTrack => Media(nx::NEXT),
        Key::PreviousTrack => Media(nx::PREVIOUS),
        other => return Err(Error::Unsupported(format!("key {other} is not mapped on macOS"))),
    })
}

/// Keypad keys: `(name, keycode, character it types)`. [`cu_core::Key`] has no keypad variants,
/// so these travel as `Key::Raw(code)`; the driver adds the `NumericPad` flag CoreGraphics puts
/// on them (see [`implicit_flags`]). Apps that care about the keypad (spreadsheets, games,
/// calculators, terminals in application-keypad mode) can tell them apart from the main block.
pub const KEYPAD: &[(&str, u16, char)] = &[
    ("kp_0", kvk::KEYPAD_0, '0'),
    ("kp_1", kvk::KEYPAD_1, '1'),
    ("kp_2", kvk::KEYPAD_2, '2'),
    ("kp_3", kvk::KEYPAD_3, '3'),
    ("kp_4", kvk::KEYPAD_4, '4'),
    ("kp_5", kvk::KEYPAD_5, '5'),
    ("kp_6", kvk::KEYPAD_6, '6'),
    ("kp_7", kvk::KEYPAD_7, '7'),
    ("kp_8", kvk::KEYPAD_8, '8'),
    ("kp_9", kvk::KEYPAD_9, '9'),
    ("kp_decimal", kvk::KEYPAD_DECIMAL, '.'),
    ("kp_multiply", kvk::KEYPAD_MULTIPLY, '*'),
    ("kp_plus", kvk::KEYPAD_PLUS, '+'),
    ("kp_minus", kvk::KEYPAD_MINUS, '-'),
    ("kp_divide", kvk::KEYPAD_DIVIDE, '/'),
    ("kp_equals", kvk::KEYPAD_EQUALS, '='),
    ("kp_enter", kvk::KEYPAD_ENTER, '\u{3}'),
    ("kp_clear", kvk::KEYPAD_CLEAR, '\u{1b}'),
];

/// The keypad key that types `c` (`'0'..='9'`, `.`, `*`, `+`, `-`, `/`, `=`), as `Key::Raw`.
pub fn keypad_key(c: char) -> Option<Key> {
    KEYPAD.iter().find(|&&(_, _, ch)| ch == c && !ch.is_control()).map(|&(_, code, _)| Key::Raw(code))
}

/// The canonical `kp_*` name of a keypad keycode.
pub fn keypad_name(code: u16) -> Option<&'static str> {
    KEYPAD.iter().find(|&&(_, kc, _)| kc == code).map(|&(name, ..)| name)
}

fn keypad_from_name(name: &str) -> Option<Key> {
    let lower = name.trim().to_ascii_lowercase();
    let rest = ["kp_", "kp", "keypad_", "keypad", "numpad_", "numpad", "num_"]
        .iter()
        .find_map(|p| lower.strip_prefix(p).filter(|r| !r.is_empty()))?;
    let canonical = match rest {
        "." | "period" | "dot" | "decimal" => "decimal",
        "*" | "multiply" | "mul" | "times" | "asterisk" => "multiply",
        "+" | "plus" | "add" => "plus",
        "-" | "minus" | "subtract" | "sub" => "minus",
        "/" | "divide" | "div" | "slash" => "divide",
        "=" | "equals" | "equal" => "equals",
        "enter" | "return" => "enter",
        "clear" | "numlock" | "num_lock" => "clear",
        d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => d,
        _ => return None,
    };
    KEYPAD
        .iter()
        .find(|&&(n, ..)| n.strip_prefix("kp_") == Some(canonical))
        .map(|&(_, code, _)| Key::Raw(code))
}

/// [`Key`] parsing plus keypad names: `kp_0`..`kp_9`, `kp_decimal`, `kp_multiply`, `kp_plus`,
/// `kp_minus`, `kp_divide`, `kp_equals`, `kp_enter`, `kp_clear` (also spelled `keypad_*`,
/// `numpad_*`, and with symbols such as `kp_+`). Keypad keys come back as `Key::Raw`. Note that
/// `cu_core` alone parses `kp_enter` as the main Return key; this function keeps it on the
/// keypad.
///
/// Also accepts `win_key`, `windows_key`, `lwin` and `start` for the Windows key
/// ([`crate::win::keys::windows_key`]; the right Command key on macOS), which `cu_core` cannot
/// name because it parses `win` / `super` / `meta` as Command.
pub fn parse_key(s: &str) -> Result<Key> {
    if matches!(s.trim().to_ascii_lowercase().as_str(), "win_key" | "windows_key" | "lwin" | "start") {
        return Ok(crate::win::keys::windows_key());
    }
    match keypad_from_name(s) {
        Some(k) => Ok(k),
        None => s.parse(),
    }
}

/// [`KeyChord`](cu_core::KeyChord) parsing that also understands keypad keys (see
/// [`parse_key`]), e.g. `"cmd+kp_plus"`, `"shift+numpad_5"`.
pub fn parse_chord(s: &str) -> Result<cu_core::KeyChord> {
    let trimmed = s.trim();
    let (mods, key) = match trimmed.rsplit_once('+') {
        // "kp_+" / "cmd+kp_+": the '+' belongs to the key name.
        Some((head, "")) => {
            let (m, k) = head.rsplit_once('+').unwrap_or(("", head));
            let key = format!("{k}+");
            if keypad_from_name(&key).is_none() {
                return trimmed.parse();
            }
            (m, key)
        }
        Some((m, k)) => (m, k.to_string()),
        None => ("", trimmed.to_string()),
    };
    match keypad_from_name(&key) {
        Some(k) => {
            let modifiers = if mods.trim().is_empty() {
                Modifiers::NONE
            } else {
                format!("{mods}+a").parse::<cu_core::KeyChord>()?.modifiers
            };
            Ok(cu_core::KeyChord::new(k, modifiers))
        }
        None => trimmed.parse(),
    }
}

/// Flags the system itself attaches to events for `code` (exactly what
/// `CGEventCreateKeyboardEvent` sets, verified against CoreGraphics for every keycode): Fn +
/// NumericPad on arrows; Fn on F1–F19, the navigation block and keypad Clear; Help + Fn on
/// Help; NumericPad on the other keypad keys.
pub const fn implicit_flags(code: u16) -> Flags {
    match code {
        kvk::LEFT_ARROW | kvk::RIGHT_ARROW | kvk::UP_ARROW | kvk::DOWN_ARROW => {
            Flags(Flags::NUMERIC_PAD.0 | Flags::SECONDARY_FN.0)
        }
        kvk::HELP => Flags(Flags::HELP.0 | Flags::SECONDARY_FN.0),
        kvk::F1
        | kvk::F2
        | kvk::F3
        | kvk::F4
        | kvk::F5
        | kvk::F6
        | kvk::F7
        | kvk::F8
        | kvk::F9
        | kvk::F10
        | kvk::F11
        | kvk::F12
        | kvk::F13
        | kvk::F14
        | kvk::F15
        | kvk::F16
        | kvk::F17
        | kvk::F18
        | kvk::F19
        | kvk::HOME
        | kvk::END
        | kvk::PAGE_UP
        | kvk::PAGE_DOWN
        | kvk::FORWARD_DELETE
        | kvk::KEYPAD_CLEAR => Flags::SECONDARY_FN,
        kvk::KEYPAD_DECIMAL
        | kvk::KEYPAD_MULTIPLY
        | kvk::KEYPAD_PLUS
        | kvk::KEYPAD_DIVIDE
        | kvk::KEYPAD_ENTER
        | kvk::KEYPAD_MINUS
        | kvk::KEYPAD_EQUALS
        | kvk::KEYPAD_0
        | kvk::KEYPAD_1
        | kvk::KEYPAD_2
        | kvk::KEYPAD_3
        | kvk::KEYPAD_4
        | kvk::KEYPAD_5
        | kvk::KEYPAD_6
        | kvk::KEYPAD_7
        | kvk::KEYPAD_8
        | kvk::KEYPAD_9 => Flags::NUMERIC_PAD,
        _ => Flags::NONE,
    }
}

/// True for keypad keycodes; layout reverse maps prefer main-block keys over these.
pub const fn is_keypad(code: u16) -> bool {
    implicit_flags(code).0 == Flags::NUMERIC_PAD.0 || code == kvk::KEYPAD_CLEAR
}

/// The US ANSI layout: `(char, keycode, needs_shift)`. Used by test sinks and as documentation;
/// the real driver reads the current layout from the system.
pub const US_ANSI: &[(char, u16, bool)] = &[
    ('a', kvk::ANSI_A, false),
    ('b', kvk::ANSI_B, false),
    ('c', kvk::ANSI_C, false),
    ('d', kvk::ANSI_D, false),
    ('e', kvk::ANSI_E, false),
    ('f', kvk::ANSI_F, false),
    ('g', kvk::ANSI_G, false),
    ('h', kvk::ANSI_H, false),
    ('i', kvk::ANSI_I, false),
    ('j', kvk::ANSI_J, false),
    ('k', kvk::ANSI_K, false),
    ('l', kvk::ANSI_L, false),
    ('m', kvk::ANSI_M, false),
    ('n', kvk::ANSI_N, false),
    ('o', kvk::ANSI_O, false),
    ('p', kvk::ANSI_P, false),
    ('q', kvk::ANSI_Q, false),
    ('r', kvk::ANSI_R, false),
    ('s', kvk::ANSI_S, false),
    ('t', kvk::ANSI_T, false),
    ('u', kvk::ANSI_U, false),
    ('v', kvk::ANSI_V, false),
    ('w', kvk::ANSI_W, false),
    ('x', kvk::ANSI_X, false),
    ('y', kvk::ANSI_Y, false),
    ('z', kvk::ANSI_Z, false),
    ('A', kvk::ANSI_A, true),
    ('B', kvk::ANSI_B, true),
    ('C', kvk::ANSI_C, true),
    ('D', kvk::ANSI_D, true),
    ('E', kvk::ANSI_E, true),
    ('F', kvk::ANSI_F, true),
    ('G', kvk::ANSI_G, true),
    ('H', kvk::ANSI_H, true),
    ('I', kvk::ANSI_I, true),
    ('J', kvk::ANSI_J, true),
    ('K', kvk::ANSI_K, true),
    ('L', kvk::ANSI_L, true),
    ('M', kvk::ANSI_M, true),
    ('N', kvk::ANSI_N, true),
    ('O', kvk::ANSI_O, true),
    ('P', kvk::ANSI_P, true),
    ('Q', kvk::ANSI_Q, true),
    ('R', kvk::ANSI_R, true),
    ('S', kvk::ANSI_S, true),
    ('T', kvk::ANSI_T, true),
    ('U', kvk::ANSI_U, true),
    ('V', kvk::ANSI_V, true),
    ('W', kvk::ANSI_W, true),
    ('X', kvk::ANSI_X, true),
    ('Y', kvk::ANSI_Y, true),
    ('Z', kvk::ANSI_Z, true),
    ('1', kvk::ANSI_1, false),
    ('2', kvk::ANSI_2, false),
    ('3', kvk::ANSI_3, false),
    ('4', kvk::ANSI_4, false),
    ('5', kvk::ANSI_5, false),
    ('6', kvk::ANSI_6, false),
    ('7', kvk::ANSI_7, false),
    ('8', kvk::ANSI_8, false),
    ('9', kvk::ANSI_9, false),
    ('0', kvk::ANSI_0, false),
    ('!', kvk::ANSI_1, true),
    ('@', kvk::ANSI_2, true),
    ('#', kvk::ANSI_3, true),
    ('$', kvk::ANSI_4, true),
    ('%', kvk::ANSI_5, true),
    ('^', kvk::ANSI_6, true),
    ('&', kvk::ANSI_7, true),
    ('*', kvk::ANSI_8, true),
    ('(', kvk::ANSI_9, true),
    (')', kvk::ANSI_0, true),
    ('-', kvk::ANSI_MINUS, false),
    ('_', kvk::ANSI_MINUS, true),
    ('=', kvk::ANSI_EQUAL, false),
    ('+', kvk::ANSI_EQUAL, true),
    ('[', kvk::ANSI_LEFT_BRACKET, false),
    ('{', kvk::ANSI_LEFT_BRACKET, true),
    (']', kvk::ANSI_RIGHT_BRACKET, false),
    ('}', kvk::ANSI_RIGHT_BRACKET, true),
    ('\\', kvk::ANSI_BACKSLASH, false),
    ('|', kvk::ANSI_BACKSLASH, true),
    (';', kvk::ANSI_SEMICOLON, false),
    (':', kvk::ANSI_SEMICOLON, true),
    ('\'', kvk::ANSI_QUOTE, false),
    ('"', kvk::ANSI_QUOTE, true),
    (',', kvk::ANSI_COMMA, false),
    ('<', kvk::ANSI_COMMA, true),
    ('.', kvk::ANSI_PERIOD, false),
    ('>', kvk::ANSI_PERIOD, true),
    ('/', kvk::ANSI_SLASH, false),
    ('?', kvk::ANSI_SLASH, true),
    ('`', kvk::ANSI_GRAVE, false),
    ('~', kvk::ANSI_GRAVE, true),
    (' ', kvk::SPACE, false),
];

/// Look up a character on the US ANSI layout.
pub fn us_ansi_lookup(c: char) -> Option<KeyStroke> {
    US_ANSI
        .iter()
        .find(|(ch, ..)| *ch == c)
        .map(|&(_, code, shift)| KeyStroke::new(code, if shift { ModMask::SHIFT } else { ModMask::NONE }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_map_to_expected_codes() {
        let cases = [
            (Key::Return, 0x24),
            (Key::Tab, 0x30),
            (Key::Space, 0x31),
            (Key::Delete, 0x33),
            (Key::Escape, 0x35),
            (Key::ForwardDelete, 0x75),
            (Key::Home, 0x73),
            (Key::End, 0x77),
            (Key::PageUp, 0x74),
            (Key::PageDown, 0x79),
            (Key::Left, 0x7B),
            (Key::Right, 0x7C),
            (Key::Down, 0x7D),
            (Key::Up, 0x7E),
            (Key::Help, 0x72),
            (Key::CapsLock, 0x39),
            (Key::Command, 0x37),
            (Key::Shift, 0x38),
            (Key::Alt, 0x3A),
            (Key::Control, 0x3B),
            (Key::Function, 0x3F),
            (Key::Raw(0x0A), 0x0A),
        ];
        for (key, code) in cases {
            assert_eq!(key_target(key).unwrap(), KeyTarget::Code(code), "{key}");
        }
    }

    #[test]
    fn function_keys() {
        let expected = [
            0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71, 0x6A,
            0x40, 0x4F, 0x50, 0x5A,
        ];
        for (i, code) in expected.into_iter().enumerate() {
            assert_eq!(key_target(Key::F(i as u8 + 1)).unwrap(), KeyTarget::Code(code));
            // CoreGraphics marks F1–F19 with Fn but not F20.
            let expected = if i < 19 { Flags::SECONDARY_FN } else { Flags::NONE };
            assert_eq!(implicit_flags(code), expected, "F{}", i + 1);
        }
        for n in 21..=24 {
            let r = key_target(Key::F(n));
            if cfg!(windows) {
                assert!(matches!(r, Ok(KeyTarget::Code(c)) if c & crate::win::keys::WIN_VK_BASE != 0));
            } else {
                assert!(matches!(r, Err(Error::Unsupported(_))));
            }
        }
        assert!(matches!(key_target(Key::F(0)), Err(Error::InvalidArgument(_))));
        assert!(matches!(key_target(Key::F(25)), Err(Error::InvalidArgument(_))));
    }

    #[test]
    fn media_keys_use_nx_codes() {
        assert_eq!(key_target(Key::VolumeUp).unwrap(), KeyTarget::Media(0));
        assert_eq!(key_target(Key::VolumeDown).unwrap(), KeyTarget::Media(1));
        assert_eq!(key_target(Key::Mute).unwrap(), KeyTarget::Media(7));
        assert_eq!(key_target(Key::BrightnessUp).unwrap(), KeyTarget::Media(2));
        assert_eq!(key_target(Key::BrightnessDown).unwrap(), KeyTarget::Media(3));
        assert_eq!(key_target(Key::PlayPause).unwrap(), KeyTarget::Media(16));
        assert_eq!(key_target(Key::NextTrack).unwrap(), KeyTarget::Media(17));
        assert_eq!(key_target(Key::PreviousTrack).unwrap(), KeyTarget::Media(18));
    }

    #[test]
    fn control_chars_map_to_keys() {
        assert_eq!(key_target(Key::Char('\n')).unwrap(), KeyTarget::Code(kvk::RETURN));
        assert_eq!(key_target(Key::Char('\t')).unwrap(), KeyTarget::Code(kvk::TAB));
        assert_eq!(key_target(Key::Char('\u{7f}')).unwrap(), KeyTarget::Code(kvk::DELETE));
        assert_eq!(key_target(Key::Char('\u{1b}')).unwrap(), KeyTarget::Code(kvk::ESCAPE));
        assert_eq!(key_target(Key::Char('q')).unwrap(), KeyTarget::Char('q'));
    }

    #[test]
    fn modifiers_and_flags() {
        let m: ModMask = Modifiers { cmd: true, shift: true, ..Modifiers::NONE }.into();
        assert_eq!(m.iter().collect::<Vec<_>>(), [Modifier::Shift, Modifier::Command]);
        assert_eq!(m.flags(), Flags::SHIFT | Flags::DEVICE_LSHIFT | Flags::COMMAND | Flags::DEVICE_LCMD);
        assert_eq!(m.to_modifiers(), Modifiers { cmd: true, shift: true, ..Modifiers::NONE });
        assert_eq!(ModMask::FUNCTION.flags(), Flags::SECONDARY_FN);
        for m in Modifier::ORDER {
            assert_eq!(Modifier::from_keycode(m.keycode()), Some(m));
        }
        assert_eq!(Modifier::from_keycode(kvk::RIGHT_COMMAND), Some(Modifier::Command));
        assert_eq!(Modifier::from_keycode(kvk::CAPS_LOCK), None);
        assert_eq!(Modifier::flags_for_keycode(kvk::RIGHT_OPTION), Flags::ALTERNATE | Flags::DEVICE_RALT);
    }

    #[test]
    fn implicit_flag_classes() {
        assert_eq!(implicit_flags(kvk::LEFT_ARROW), Flags::NUMERIC_PAD | Flags::SECONDARY_FN);
        assert_eq!(implicit_flags(kvk::HOME), Flags::SECONDARY_FN);
        assert_eq!(implicit_flags(kvk::KEYPAD_5), Flags::NUMERIC_PAD);
        assert_eq!(implicit_flags(kvk::ANSI_A), Flags::NONE);
        assert!(is_keypad(kvk::KEYPAD_ENTER));
        assert!(!is_keypad(kvk::UP_ARROW));
    }

    #[test]
    fn keypad_names_and_chars() {
        assert_eq!(parse_key("kp_5").unwrap(), Key::Raw(kvk::KEYPAD_5));
        assert_eq!(parse_key("NumPad_7").unwrap(), Key::Raw(kvk::KEYPAD_7));
        assert_eq!(parse_key("kp_enter").unwrap(), Key::Raw(kvk::KEYPAD_ENTER), "stays on the keypad");
        assert_eq!(parse_key("keypad_+").unwrap(), Key::Raw(kvk::KEYPAD_PLUS));
        assert_eq!(parse_key("kp_.").unwrap(), Key::Raw(kvk::KEYPAD_DECIMAL));
        assert_eq!(parse_key("kp_clear").unwrap(), Key::Raw(kvk::KEYPAD_CLEAR));
        assert_eq!(parse_key("return").unwrap(), Key::Return, "non-keypad names fall through");
        assert_eq!(parse_key("win_key").unwrap(), Key::Raw(kvk::RIGHT_COMMAND));
        assert_eq!(parse_key("Windows_Key").unwrap(), Key::Raw(kvk::RIGHT_COMMAND));
        assert_eq!(parse_key("win").unwrap(), Key::Command, "cu_core's spelling is unchanged");
        assert!(parse_key("kp_x").is_err());
        assert_eq!(keypad_key('9'), Some(Key::Raw(kvk::KEYPAD_9)));
        assert_eq!(keypad_key('/'), Some(Key::Raw(kvk::KEYPAD_DIVIDE)));
        assert_eq!(keypad_key('a'), None);
        assert_eq!(keypad_name(kvk::KEYPAD_EQUALS), Some("kp_equals"));
        for &(name, code, _) in KEYPAD {
            assert_eq!(parse_key(name).unwrap(), Key::Raw(code), "{name}");
            assert!(is_keypad(code), "{name}");
            assert_eq!(key_target(Key::Raw(code)).unwrap(), KeyTarget::Code(code));
        }
    }

    #[test]
    fn keypad_chords() {
        let c = parse_chord("cmd+kp_plus").unwrap();
        assert_eq!(c.key, Key::Raw(kvk::KEYPAD_PLUS));
        assert_eq!(c.modifiers, Modifiers::CMD);
        let c = parse_chord("ctrl+shift+kp_+").unwrap();
        assert_eq!(c.key, Key::Raw(kvk::KEYPAD_PLUS));
        assert!(c.modifiers.ctrl && c.modifiers.shift);
        assert_eq!(parse_chord("kp_+").unwrap().key, Key::Raw(kvk::KEYPAD_PLUS));
        assert_eq!(parse_chord("numpad_0").unwrap().modifiers, Modifiers::NONE);
        assert_eq!(parse_chord("cmd+shift+t").unwrap(), "cmd+shift+t".parse().unwrap());
        assert_eq!(parse_chord("cmd++").unwrap().key, Key::Char('+'));
        assert!(parse_chord("hyper+kp_1").is_err());
    }

    #[test]
    fn us_ansi_table_is_consistent() {
        let mut seen = std::collections::HashSet::new();
        for &(c, code, shift) in US_ANSI {
            assert!(seen.insert(c), "duplicate {c:?}");
            assert!(code < 0x40, "{c:?} maps outside the main block");
            if c.is_ascii_uppercase() {
                assert!(shift);
                assert_eq!(us_ansi_lookup(c.to_ascii_lowercase()).unwrap().code, code);
            }
        }
        // All printable ASCII is covered.
        for c in (0x20u8..0x7F).map(char::from) {
            assert!(us_ansi_lookup(c).is_some(), "missing {c:?}");
        }
        assert_eq!(us_ansi_lookup('?'), Some(KeyStroke::new(kvk::ANSI_SLASH, ModMask::SHIFT)));
        assert_eq!(us_ansi_lookup('é'), None);
    }
}
