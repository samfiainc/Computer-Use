//! Keyboard and mouse vocabulary.
//!
//! [`Key`] and [`KeyChord`] serialize as plain strings (`"return"`, `"cmd+shift+a"`) so they are
//! pleasant in JSON and accept the spellings LLM tool schemas tend to produce (`"Return"`,
//! `"ctrl+c"`, `"super+space"`, `"Page_Down"`).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
    /// Extra buttons by index (3 = back, 4 = forward on most mice).
    Other(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Modifiers {
    #[serde(default, skip_serializing_if = "is_false")]
    pub cmd: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub shift: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub alt: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ctrl: bool,
    #[serde(default, rename = "fn", skip_serializing_if = "is_false")]
    pub function: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Modifiers {
    pub const NONE: Modifiers =
        Modifiers { cmd: false, shift: false, alt: false, ctrl: false, function: false };
    pub const CMD: Modifiers = Modifiers { cmd: true, ..Modifiers::NONE };
    pub const SHIFT: Modifiers = Modifiers { shift: true, ..Modifiers::NONE };
    pub const ALT: Modifiers = Modifiers { alt: true, ..Modifiers::NONE };
    pub const CTRL: Modifiers = Modifiers { ctrl: true, ..Modifiers::NONE };

    pub fn is_empty(&self) -> bool {
        *self == Modifiers::NONE
    }

    pub fn union(self, o: Modifiers) -> Modifiers {
        Modifiers {
            cmd: self.cmd || o.cmd,
            shift: self.shift || o.shift,
            alt: self.alt || o.alt,
            ctrl: self.ctrl || o.ctrl,
            function: self.function || o.function,
        }
    }

    fn apply_name(&mut self, name: &str) -> bool {
        match name {
            "cmd" | "command" | "super" | "meta" | "win" | "windows" => self.cmd = true,
            "shift" => self.shift = true,
            "alt" | "option" | "opt" => self.alt = true,
            "ctrl" | "control" => self.ctrl = true,
            "fn" | "function" | "globe" => self.function = true,
            _ => return false,
        }
        true
    }
}

impl FromStr for Modifiers {
    type Err = Error;

    /// Parses `"cmd+shift"`-style lists; the empty string is no modifiers.
    fn from_str(s: &str) -> Result<Self, Error> {
        let mut modifiers = Modifiers::NONE;
        for token in s.split('+').map(str::trim).filter(|t| !t.is_empty()) {
            if !modifiers.apply_name(&token.to_ascii_lowercase()) {
                return Err(Error::InvalidArgument(format!("unknown modifier {token:?}")));
            }
        }
        Ok(modifiers)
    }
}

macro_rules! named_keys {
    ($($variant:ident => $name:literal $(| $alias:literal)*),* $(,)?) => {
        /// A key, independent of keyboard layout where possible.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum Key {
            /// The key that produces this character on the current layout.
            Char(char),
            /// Function key `F1`..=`F24`.
            F(u8),
            /// A raw macOS virtual keycode.
            Raw(u16),
            $($variant,)*
        }

        impl Key {
            /// Canonical lowercase name; round-trips through [`FromStr`].
            pub fn name(&self) -> String {
                match self {
                    Key::Char('+') => "plus".to_string(),
                    Key::Char(c) => c.to_string(),
                    Key::F(n) => format!("f{n}"),
                    Key::Raw(code) => format!("raw:{code}"),
                    $(Key::$variant => $name.to_string(),)*
                }
            }

            fn from_name(name: &str) -> Option<Key> {
                match name {
                    $($name $(| $alias)* => Some(Key::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

named_keys! {
    Return => "return" | "enter" | "kp_enter",
    Tab => "tab",
    Space => "space" | "spacebar",
    Delete => "delete" | "backspace",
    ForwardDelete => "forward_delete" | "forwarddelete" | "del",
    Escape => "escape" | "esc",
    Left => "left" | "arrowleft" | "left_arrow",
    Right => "right" | "arrowright" | "right_arrow",
    Up => "up" | "arrowup" | "up_arrow",
    Down => "down" | "arrowdown" | "down_arrow",
    Home => "home",
    End => "end",
    PageUp => "page_up" | "pageup" | "prior",
    PageDown => "page_down" | "pagedown" | "next",
    CapsLock => "caps_lock" | "capslock",
    Help => "help" | "insert",
    Command => "cmd" | "command" | "super" | "meta" | "win" | "windows" | "super_l" | "super_r",
    Shift => "shift" | "shift_l" | "shift_r",
    Alt => "alt" | "option" | "opt" | "alt_l" | "alt_r",
    Control => "ctrl" | "control" | "control_l" | "control_r",
    Function => "fn" | "function" | "globe",
    VolumeUp => "volume_up" | "volumeup",
    VolumeDown => "volume_down" | "volumedown",
    Mute => "mute",
    BrightnessUp => "brightness_up",
    BrightnessDown => "brightness_down",
    PlayPause => "play_pause" | "playpause",
    NextTrack => "next_track",
    PreviousTrack => "previous_track" | "prev_track",
}

impl Key {
    /// True for keys that are themselves modifiers.
    pub fn is_modifier(&self) -> bool {
        matches!(self, Key::Command | Key::Shift | Key::Alt | Key::Control | Key::Function)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name())
    }
}

impl FromStr for Key {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        let mut chars = s.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Ok(if c == ' ' { Key::Space } else { Key::Char(c) });
        }
        let lower = s.trim().to_ascii_lowercase();
        if lower == "plus" {
            return Ok(Key::Char('+'));
        }
        if lower == "minus" {
            return Ok(Key::Char('-'));
        }
        if let Some(key) = Key::from_name(&lower) {
            return Ok(key);
        }
        if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
            if (1..=24).contains(&n) {
                return Ok(Key::F(n));
            }
        }
        if let Some(code) = lower.strip_prefix("raw:").and_then(|n| n.parse::<u16>().ok()) {
            return Ok(Key::Raw(code));
        }
        Err(Error::InvalidArgument(format!("unknown key {s:?}")))
    }
}

impl Serialize for Key {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.name())
    }
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// A key plus held modifiers, e.g. `cmd+shift+4`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub key: Key,
    pub modifiers: Modifiers,
}

impl KeyChord {
    pub const fn new(key: Key, modifiers: Modifiers) -> Self {
        Self { key, modifiers }
    }
}

impl From<Key> for KeyChord {
    fn from(key: Key) -> Self {
        Self::new(key, Modifiers::NONE)
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.modifiers;
        for (on, name) in
            [(m.ctrl, "ctrl"), (m.alt, "alt"), (m.shift, "shift"), (m.cmd, "cmd"), (m.function, "fn")]
        {
            if on {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(&self.key.name())
    }
}

impl FromStr for KeyChord {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        let s = s.trim();
        // A literal '+' as the key: "+" or "cmd++".
        let (mods_part, key_part) = if s == "+" {
            ("", "+")
        } else if let Some(rest) = s.strip_suffix("++") {
            (rest, "+")
        } else {
            match s.rfind('+') {
                Some(i) => (&s[..i], &s[i + 1..]),
                None => ("", s),
            }
        };
        let mut modifiers = Modifiers::NONE;
        for token in mods_part.split('+').map(str::trim).filter(|t| !t.is_empty()) {
            if !modifiers.apply_name(&token.to_ascii_lowercase()) {
                return Err(Error::InvalidArgument(format!("unknown modifier {token:?} in {s:?}")));
            }
        }
        let key_part = if key_part.chars().count() == 1 { key_part } else { key_part.trim() };
        if key_part.is_empty() {
            return Err(Error::InvalidArgument(format!("missing key in chord {s:?}")));
        }
        Ok(KeyChord { key: key_part.parse()?, modifiers })
    }
}

impl Serialize for KeyChord {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for KeyChord {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chords() {
        let c: KeyChord = "cmd+shift+a".parse().unwrap();
        assert_eq!(c.key, Key::Char('a'));
        assert!(c.modifiers.cmd && c.modifiers.shift && !c.modifiers.alt);
        assert_eq!("Return".parse::<KeyChord>().unwrap().key, Key::Return);
        assert_eq!("ctrl+Page_Down".parse::<KeyChord>().unwrap().key, Key::PageDown);
        assert_eq!("cmd++".parse::<KeyChord>().unwrap().key, Key::Char('+'));
        assert_eq!("+".parse::<KeyChord>().unwrap().key, Key::Char('+'));
        assert_eq!("F12".parse::<Key>().unwrap(), Key::F(12));
        assert_eq!("A".parse::<Key>().unwrap(), Key::Char('A'));
        assert_eq!("super".parse::<KeyChord>().unwrap().key, Key::Command);
        assert!("hyper+x".parse::<KeyChord>().is_err());
        assert!("cmd+".parse::<KeyChord>().is_err());
        assert_eq!("Cmd + shift".parse::<Modifiers>().unwrap(), Modifiers::CMD.union(Modifiers::SHIFT));
        assert!("".parse::<Modifiers>().unwrap().is_empty());
    }

    #[test]
    fn round_trips() {
        for s in ["ctrl+alt+shift+cmd+fn+f5", "cmd+plus", "escape", "shift+tab", "raw:42", "é"] {
            let c: KeyChord = s.parse().unwrap();
            assert_eq!(c.to_string(), s);
            let json = serde_json::to_string(&c).unwrap();
            assert_eq!(serde_json::from_str::<KeyChord>(&json).unwrap(), c);
        }
    }
}
