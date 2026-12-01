//! Key normalization for chord matching.
//!
//! The same physical shortcut has many spellings: `cmd+Q` and `cmd+shift+q`, `cmd+#` and
//! `cmd+shift+3` (US layout), `cmd+raw:12` and `cmd+q`, `Key::Char('\u{1b}')` and
//! `Key::Escape`. Denied chords are matched against every spelling, so none of them is a way
//! around a rule.

use cu_core::{Key, KeyChord, Modifiers};

/// The named key a control character or space stands for (backends deliver `Key::Char('\n')`
/// as Return, `'\u{1b}'` as Escape, ...), and the key a US-ANSI raw keycode is.
pub(crate) fn canonical_key(key: Key) -> Key {
    match key {
        Key::Char(c) => match c {
            '\n' | '\r' => Key::Return,
            '\t' => Key::Tab,
            ' ' => Key::Space,
            '\u{8}' | '\u{7f}' => Key::Delete,
            '\u{1b}' => Key::Escape,
            c if c.is_ascii_uppercase() => Key::Char(c),
            c => Key::Char(fold(c)),
        },
        Key::Raw(code) => raw_key(code, cfg!(windows)).unwrap_or(key),
        other => other,
    }
}

/// True for the Windows key. The input driver presses it for `raw:54` (the right Command
/// keycode) and for native virtual keys `VK_LWIN` / `VK_RWIN`; the rules have no modifier for
/// it (`cmd` is Ctrl on Windows), so chords held with it cannot be matched.
pub(crate) fn is_windows_key(key: Key) -> bool {
    windows_key_on(key, cfg!(windows))
}

fn windows_key_on(key: Key, windows: bool) -> bool {
    windows && matches!(key, Key::Raw(54 | 0x805B | 0x805C))
}

fn fold(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

/// The unshifted key and `true` when `c` is typed with shift on a US layout (`Q` → `q`,
/// `#` → `3`).
fn unshift(c: char) -> Option<char> {
    if c.is_ascii_uppercase() {
        return Some(c.to_ascii_lowercase());
    }
    const PAIRS: &[(char, char)] = &[
        ('!', '1'),
        ('@', '2'),
        ('#', '3'),
        ('$', '4'),
        ('%', '5'),
        ('^', '6'),
        ('&', '7'),
        ('*', '8'),
        ('(', '9'),
        (')', '0'),
        ('_', '-'),
        ('+', '='),
        ('{', '['),
        ('}', ']'),
        ('|', '\\'),
        (':', ';'),
        ('"', '\''),
        ('<', ','),
        ('>', '.'),
        ('?', '/'),
        ('~', '`'),
    ];
    PAIRS.iter().find(|(shifted, _)| *shifted == c).map(|&(_, base)| base)
}

/// Up to two spellings of a chord: canonical, and (for shifted characters) the base key with
/// shift held. The second slot repeats the first when there is no shifted form.
pub(crate) fn chord_forms(chord: KeyChord) -> [KeyChord; 2] {
    let key = canonical_key(chord.key);
    let modifiers = platform_modifiers(chord.modifiers);
    let canonical = KeyChord::new(lower(key), modifiers);
    let shifted = match key {
        Key::Char(c) => {
            unshift(c).map(|base| KeyChord::new(Key::Char(base), modifiers.union(Modifiers::SHIFT)))
        }
        _ => None,
    };
    [canonical, shifted.unwrap_or(canonical)]
}

/// The modifiers as the platform's input driver presses them. On Windows `cmd` *is* Ctrl
/// (`cmd+s` saves there too), so `cmd` folds into `ctrl` and `cmd+q`, `ctrl+q` and
/// `cmd+ctrl+q` are one chord to the rules.
pub(crate) fn platform_modifiers(m: Modifiers) -> Modifiers {
    fold_cmd_into_ctrl(m, cfg!(windows))
}

fn fold_cmd_into_ctrl(m: Modifiers, fold: bool) -> Modifiers {
    if fold && m.cmd {
        Modifiers { cmd: false, ctrl: true, ..m }
    } else {
        m
    }
}

/// Letters compare case-insensitively once the shifted form has been taken.
fn lower(key: Key) -> Key {
    match key {
        Key::Char(c) if c.is_ascii_uppercase() => Key::Char(c.to_ascii_lowercase()),
        other => other,
    }
}

pub(crate) fn holds_at_least(held: Modifiers, wanted: Modifiers) -> bool {
    held.union(wanted) == held
}

/// The modifier a key holds down, if it is a modifier key (named or raw).
pub(crate) fn modifier_of(key: Key) -> Option<Modifiers> {
    Some(match canonical_key(key) {
        Key::Command => Modifiers::CMD,
        Key::Shift => Modifiers::SHIFT,
        Key::Alt => Modifiers::ALT,
        Key::Control => Modifiers::CTRL,
        Key::Function => Modifiers { function: true, ..Modifiers::NONE },
        _ => return None,
    })
}

/// US-ANSI virtual keycodes (`kVK_*` from `HIToolbox/Events.h`) as keys. Keypad keys map to
/// the characters they type, which over- rather than under-matches. On Windows the driver also
/// takes native virtual keys (`0x8000 | VK_*`), and `raw:54` is the Windows key, not Command.
fn raw_key(code: u16, windows: bool) -> Option<Key> {
    if windows {
        if code & 0x8000 != 0 {
            return native_vk_key(code & 0xFF);
        }
        if code == 54 {
            return None;
        }
    }
    mac_raw_key(code)
}

/// Windows virtual-key codes (`VK_*` from `WinUser.h`) as keys, on a US layout.
fn native_vk_key(vk: u16) -> Option<Key> {
    let byte = u8::try_from(vk).ok()?;
    Some(match byte {
        b'A'..=b'Z' => Key::Char(char::from(byte).to_ascii_lowercase()),
        b'0'..=b'9' => Key::Char(char::from(byte)),
        0x60..=0x69 => Key::Char(char::from(b'0' + (byte - 0x60))),
        0x70..=0x87 => Key::F(byte - 0x6F),
        0x08 => Key::Delete,
        0x09 => Key::Tab,
        0x0D => Key::Return,
        0x10 | 0xA0 | 0xA1 => Key::Shift,
        0x11 | 0xA2 | 0xA3 => Key::Control,
        0x12 | 0xA4 | 0xA5 => Key::Alt,
        0x14 => Key::CapsLock,
        0x1B => Key::Escape,
        0x20 => Key::Space,
        0x21 => Key::PageUp,
        0x22 => Key::PageDown,
        0x23 => Key::End,
        0x24 => Key::Home,
        0x25 => Key::Left,
        0x26 => Key::Up,
        0x27 => Key::Right,
        0x28 => Key::Down,
        0x2D => Key::Help,
        0x2E => Key::ForwardDelete,
        0x6A => Key::Char('*'),
        0x6B => Key::Char('+'),
        0x6D => Key::Char('-'),
        0x6E => Key::Char('.'),
        0x6F => Key::Char('/'),
        0xAD => Key::Mute,
        0xAE => Key::VolumeDown,
        0xAF => Key::VolumeUp,
        0xB0 => Key::NextTrack,
        0xB1 => Key::PreviousTrack,
        0xB3 => Key::PlayPause,
        0xBA => Key::Char(';'),
        0xBB => Key::Char('='),
        0xBC => Key::Char(','),
        0xBD => Key::Char('-'),
        0xBE => Key::Char('.'),
        0xBF => Key::Char('/'),
        0xC0 => Key::Char('`'),
        0xDB => Key::Char('['),
        0xDC => Key::Char('\\'),
        0xDD => Key::Char(']'),
        0xDE => Key::Char('\''),
        _ => return None,
    })
}

fn mac_raw_key(code: u16) -> Option<Key> {
    const LETTERS: &[(u16, char)] = &[
        (0, 'a'),
        (1, 's'),
        (2, 'd'),
        (3, 'f'),
        (4, 'h'),
        (5, 'g'),
        (6, 'z'),
        (7, 'x'),
        (8, 'c'),
        (9, 'v'),
        (11, 'b'),
        (12, 'q'),
        (13, 'w'),
        (14, 'e'),
        (15, 'r'),
        (16, 'y'),
        (17, 't'),
        (18, '1'),
        (19, '2'),
        (20, '3'),
        (21, '4'),
        (22, '6'),
        (23, '5'),
        (24, '='),
        (25, '9'),
        (26, '7'),
        (27, '-'),
        (28, '8'),
        (29, '0'),
        (30, ']'),
        (31, 'o'),
        (32, 'u'),
        (33, '['),
        (34, 'i'),
        (35, 'p'),
        (37, 'l'),
        (38, 'j'),
        (39, '\''),
        (40, 'k'),
        (41, ';'),
        (42, '\\'),
        (43, ','),
        (44, '/'),
        (45, 'n'),
        (46, 'm'),
        (47, '.'),
        (50, '`'),
        (65, '.'),
        (67, '*'),
        (69, '+'),
        (75, '/'),
        (78, '-'),
        (81, '='),
        (82, '0'),
        (83, '1'),
        (84, '2'),
        (85, '3'),
        (86, '4'),
        (87, '5'),
        (88, '6'),
        (89, '7'),
        (91, '8'),
        (92, '9'),
    ];
    if let Some(&(_, c)) = LETTERS.iter().find(|(k, _)| *k == code) {
        return Some(Key::Char(c));
    }
    const F_KEYS: &[(u16, u8)] = &[
        (122, 1),
        (120, 2),
        (99, 3),
        (118, 4),
        (96, 5),
        (97, 6),
        (98, 7),
        (100, 8),
        (101, 9),
        (109, 10),
        (103, 11),
        (111, 12),
        (105, 13),
        (107, 14),
        (113, 15),
        (106, 16),
        (64, 17),
        (79, 18),
        (80, 19),
        (90, 20),
    ];
    if let Some(&(_, n)) = F_KEYS.iter().find(|(k, _)| *k == code) {
        return Some(Key::F(n));
    }
    Some(match code {
        36 | 76 => Key::Return,
        48 => Key::Tab,
        49 => Key::Space,
        51 => Key::Delete,
        53 => Key::Escape,
        54 | 55 => Key::Command,
        56 | 60 => Key::Shift,
        57 => Key::CapsLock,
        58 | 61 => Key::Alt,
        59 | 62 => Key::Control,
        63 => Key::Function,
        72 => Key::VolumeUp,
        73 => Key::VolumeDown,
        74 => Key::Mute,
        114 => Key::Help,
        115 => Key::Home,
        116 => Key::PageUp,
        117 => Key::ForwardDelete,
        119 => Key::End,
        121 => Key::PageDown,
        123 => Key::Left,
        124 => Key::Right,
        125 => Key::Down,
        126 => Key::Up,
        _ => return None,
    })
}

/// A denied chord, compiled: its spellings and what to call it in a refusal.
#[derive(Debug, Clone)]
pub(crate) struct DeniedChord {
    forms: [KeyChord; 2],
    /// `cmd+q`, or `cmd+space (Spotlight)` for built-in entries.
    pub(crate) label: String,
}

impl DeniedChord {
    pub(crate) fn new(chord: KeyChord, what: Option<&str>) -> Self {
        let label = match what {
            Some(what) => format!("{chord} ({what})"),
            None => chord.to_string(),
        };
        Self { forms: chord_forms(chord), label }
    }

    /// Whether `forms` (from [`chord_forms`]) hits this entry: same key, at least the
    /// modifiers.
    pub(crate) fn matches(&self, forms: &[KeyChord; 2]) -> bool {
        forms
            .iter()
            .any(|c| self.forms.iter().any(|d| d.key == c.key && holds_at_least(c.modifiers, d.modifiers)))
    }

    /// True when the entry is exactly this chord (for the shorter refusal message).
    pub(crate) fn is(&self, chord: KeyChord) -> bool {
        self.forms[0] == chord_forms(chord)[0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(s: &str) -> KeyChord {
        s.parse().unwrap()
    }

    fn denied(d: &str, c: &str) -> bool {
        DeniedChord::new(chord(d), None).matches(&chord_forms(chord(c)))
    }

    #[test]
    fn spellings_of_the_same_shortcut_match() {
        let cases = [
            ("cmd+q", "cmd+Q", true),
            ("cmd+shift+q", "cmd+Q", true),
            ("cmd+shift+q", "cmd+q", false),
            ("cmd+shift+3", "cmd+#", true),
            ("cmd+#", "cmd+shift+3", true),
            ("cmd+shift+3", "ctrl+cmd+#", true),
            ("cmd+q", "cmd+raw:12", true),
            ("raw:12", "q", true),
            ("cmd+alt+escape", "cmd+alt+\u{1b}", true),
            ("cmd+shift+delete", "cmd+shift+\u{7f}", true),
            ("cmd+alt+escape", "cmd+alt+raw:53", true),
            ("cmd+q", "cmd+w", false),
            // `cmd+?` is `cmd+shift+/`, which holds at least `cmd+/`.
            ("cmd+/", "cmd+?", true),
            ("cmd+shift+/", "cmd+?", true),
            ("cmd+é", "cmd+É", true),
        ];
        for (d, c, want) in cases {
            assert_eq!(denied(d, c), want, "{d} vs {c:?}");
        }
        // Whitespace characters as keys (the chord parser would trim them away).
        for (d, c) in [("cmd+space", ' '), ("cmd+tab", '\t'), ("cmd+return", '\n'), ("cmd+return", '\r')] {
            let typed = KeyChord::new(Key::Char(c), Modifiers::CMD);
            assert!(DeniedChord::new(chord(d), None).matches(&chord_forms(typed)), "{d} vs {c:?}");
        }
    }

    #[test]
    fn cmd_is_ctrl_on_windows() {
        let cmd_shift = Modifiers { cmd: true, shift: true, ..Modifiers::NONE };
        let ctrl_shift = Modifiers { ctrl: true, shift: true, ..Modifiers::NONE };
        assert_eq!(fold_cmd_into_ctrl(cmd_shift, true), ctrl_shift);
        assert_eq!(fold_cmd_into_ctrl(cmd_shift.union(Modifiers::CTRL), true), ctrl_shift);
        assert_eq!(fold_cmd_into_ctrl(cmd_shift, false), cmd_shift);
        // Through the matcher, on whichever platform this runs.
        assert_eq!(denied("cmd+q", "ctrl+q"), cfg!(windows));
        assert_eq!(denied("ctrl+q", "cmd+q"), cfg!(windows));
        assert!(denied("cmd+q", "cmd+ctrl+q"));
    }

    #[test]
    fn modifier_keys_in_any_spelling() {
        assert_eq!(modifier_of(Key::Command), Some(Modifiers::CMD));
        assert_eq!(modifier_of(Key::Raw(55)), Some(Modifiers::CMD));
        // On Windows raw:54 is the Windows key, refused outright rather than read as cmd.
        assert_eq!(modifier_of(Key::Raw(54)), (!cfg!(windows)).then_some(Modifiers::CMD));
        assert_eq!(modifier_of(Key::Raw(61)), Some(Modifiers::ALT));
        assert_eq!(modifier_of(Key::Raw(63)).map(|m| m.function), Some(true));
        assert_eq!(modifier_of(Key::Char('a')), None);
        assert_eq!(canonical_key(Key::Raw(200)), Key::Raw(200));
        assert_eq!(canonical_key(Key::Raw(36)), Key::Return);
        assert_eq!(canonical_key(Key::Raw(99)), Key::F(3));
    }

    #[test]
    fn windows_raw_keycodes() {
        // Native virtual keys are the keys they name; raw:54 is the Windows key, not cmd.
        for (code, key) in [
            (0x8051, Key::Char('q')),
            (0x8073, Key::F(4)),
            (0x8012, Key::Alt),
            (0x80A2, Key::Control),
            (0x801B, Key::Escape),
            (0x802E, Key::ForwardDelete),
            (0x8034, Key::Char('4')),
            (0x8063, Key::Char('3')),
            (0x80DC, Key::Char('\\')),
            (12, Key::Char('q')),
            (55, Key::Command),
        ] {
            assert_eq!(raw_key(code, true), Some(key), "{code:#x}");
        }
        assert_eq!(raw_key(54, true), None);
        assert_eq!(raw_key(0x80FF, true), None);
        assert_eq!(raw_key(54, false), Some(Key::Command));
        assert_eq!(raw_key(0x8051, false), None);
        for key in [Key::Raw(54), Key::Raw(0x805B), Key::Raw(0x805C)] {
            assert!(windows_key_on(key, true) && !windows_key_on(key, false), "{key:?}");
        }
        assert!(!windows_key_on(Key::Raw(55), true) && !windows_key_on(Key::Command, true));
    }
}
