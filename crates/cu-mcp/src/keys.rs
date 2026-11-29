//! Key names as models write them, to [`cu_core::Key`]s.
//!
//! The same dialects `cu-agent` accepts — and the same behaviour, pinned by the shared test
//! vectors in `crates/cu-agent/tests/fixtures/shared/vectors.json` — so a model gets the same
//! key from this server's `press_key` / `computer` tools as from the provider adapters:
//!
//! * **xdotool keysyms** (Anthropic): `Return`, `BackSpace`, `Page_Down`, `super`, `KP_Enter`,
//!   `bracketleft`, `XF86AudioMute`;
//! * **upper-case names** (OpenAI): `CTRL`, `ENTER`, `ARROWLEFT`, `PAGEDOWN`;
//! * **DOM / Playwright names**: `Enter`, `Meta`, `ArrowUp`.
//!
//! As in X11 and the DOM, `Delete` / `DEL` mean *forward* delete; `BackSpace` is the Mac
//! "delete" key. (Before this module the server used `cu_core`'s parser, where `delete` is
//! backspace.) Letters are lower-cased when modifiers are held, so `ctrl+A` is `ctrl+a`.
//! Copied from `cu-agent`'s `keys.rs` because neither crate may depend on the other.

use cu_core::{Error, Key, KeyChord, Modifiers, Result};

/// Parse one key name in any supported dialect.
pub(crate) fn parse_key(name: &str) -> Result<Key> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(if c == ' ' { Key::Space } else { Key::Char(c) });
    }
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Err(Error::InvalidArgument("empty key name".into()));
    }
    if let Some(key) = named(&lower) {
        return Ok(key);
    }
    if NO_MAC_EQUIVALENT.contains(&lower.as_str()) {
        return Err(Error::Unsupported(format!("key {name:?} has no macOS equivalent")));
    }
    // `Page_Down` / `page-down` / `PAGEDOWN` all collapse to the same spelling.
    let squashed: String = lower.chars().filter(|c| *c != '_' && *c != '-' && *c != ' ').collect();
    if squashed != lower {
        if let Some(key) = named(&squashed) {
            return Ok(key);
        }
    }
    lower
        .parse::<Key>()
        .or_else(|_| squashed.parse::<Key>())
        .map_err(|_| Error::InvalidArgument(format!("unknown key {name:?}")))
}

/// PC keys a Mac keyboard does not have; reported as unsupported rather than unknown.
const NO_MAC_EQUIVALENT: [&str; 13] = [
    "print",
    "printscreen",
    "print_screen",
    "sys_req",
    "sysreq",
    "scroll_lock",
    "scrolllock",
    "pause",
    "break",
    "menu",
    "contextmenu",
    "apps",
    "num_lock",
];

fn named(lower: &str) -> Option<Key> {
    Some(match lower {
        "return" | "enter" | "kp_enter" | "kpenter" | "linefeed" | "numpadenter" => Key::Return,
        "backspace" => Key::Delete,
        "delete" | "del" | "kp_delete" | "kpdelete" | "forwarddelete" => Key::ForwardDelete,
        "escape" | "esc" => Key::Escape,
        "tab" | "iso_left_tab" | "isolefttab" | "kp_tab" => Key::Tab,
        "space" | "spacebar" | "kp_space" => Key::Space,
        "left" | "arrowleft" | "leftarrow" | "kp_left" | "kpleft" => Key::Left,
        "right" | "arrowright" | "rightarrow" | "kp_right" | "kpright" => Key::Right,
        "up" | "arrowup" | "uparrow" | "kp_up" | "kpup" => Key::Up,
        "down" | "arrowdown" | "downarrow" | "kp_down" | "kpdown" => Key::Down,
        "home" | "kp_home" | "kphome" => Key::Home,
        "end" | "kp_end" | "kpend" => Key::End,
        "page_up" | "pageup" | "prior" | "pgup" | "kp_page_up" | "kp_prior" | "kpprior" => Key::PageUp,
        "page_down" | "pagedown" | "next" | "pgdn" | "kp_page_down" | "kp_next" | "kpnext" => Key::PageDown,
        "caps_lock" | "capslock" => Key::CapsLock,
        "insert" | "help" | "kp_insert" => Key::Help,
        // The keypad Clear key (`kVK_ANSI_KeypadClear`); DOM calls it `Clear` too.
        "clear" | "kp_clear" | "kpclear" => Key::Raw(71),
        "ctrl" | "control" | "control_l" | "control_r" | "controll" | "controlr" | "ctrl_l" | "ctrl_r" => {
            Key::Control
        }
        "shift" | "shift_l" | "shift_r" | "shiftl" | "shiftr" => Key::Shift,
        "alt" | "alt_l" | "alt_r" | "altl" | "altr" | "option" | "opt" | "altgr" | "iso_level3_shift" => {
            Key::Alt
        }
        "super" | "super_l" | "super_r" | "superl" | "superr" | "cmd" | "command" | "meta" | "meta_l"
        | "meta_r" | "metal" | "metar" | "win" | "windows" | "os" | "hyper" | "hyper_l" | "hyper_r" => {
            Key::Command
        }
        "fn" | "function" | "globe" | "fnlock" => Key::Function,
        "xf86audioraisevolume" | "audiovolumeup" | "volumeup" | "volume_up" => Key::VolumeUp,
        "xf86audiolowervolume" | "audiovolumedown" | "volumedown" | "volume_down" => Key::VolumeDown,
        "xf86audiomute" | "audiovolumemute" | "mute" => Key::Mute,
        "xf86audioplay" | "xf86audiopause" | "mediaplaypause" | "playpause" | "play_pause" => Key::PlayPause,
        "xf86audionext" | "mediatracknext" | "next_track" | "nexttrack" => Key::NextTrack,
        "xf86audioprev" | "mediatrackprevious" | "previous_track" | "prev_track" | "previoustrack" => {
            Key::PreviousTrack
        }
        "xf86monbrightnessup" | "brightness_up" | "brightnessup" => Key::BrightnessUp,
        "xf86monbrightnessdown" | "brightness_down" | "brightnessdown" => Key::BrightnessDown,
        _ => return keysym_char(lower).map(Key::Char),
    })
}

/// X11 keysym names (and a few DOM `code` names) for printable characters.
fn keysym_char(lower: &str) -> Option<char> {
    if let Some(digit) = lower.strip_prefix("kp_").or_else(|| lower.strip_prefix("numpad")) {
        let mut cs = digit.chars();
        if let (Some(c), None) = (cs.next(), cs.next()) {
            if c.is_ascii_digit() {
                return Some(c);
            }
        }
        return Some(match digit {
            "add" => '+',
            "subtract" => '-',
            "multiply" => '*',
            "divide" => '/',
            "decimal" => '.',
            "equal" => '=',
            _ => return None,
        });
    }
    Some(match lower {
        "plus" => '+',
        "minus" | "hyphen" => '-',
        "equal" | "equals" => '=',
        "comma" => ',',
        "period" | "dot" => '.',
        "slash" => '/',
        "backslash" => '\\',
        "semicolon" => ';',
        "colon" => ':',
        "apostrophe" | "quoteright" | "quote" => '\'',
        "quotedbl" => '"',
        "grave" | "quoteleft" | "backquote" | "backtick" => '`',
        "asciitilde" | "tilde" => '~',
        "bracketleft" => '[',
        "bracketright" => ']',
        "braceleft" => '{',
        "braceright" => '}',
        "parenleft" => '(',
        "parenright" => ')',
        "less" => '<',
        "greater" => '>',
        "question" => '?',
        "exclam" => '!',
        "at" => '@',
        "numbersign" => '#',
        "dollar" => '$',
        "percent" => '%',
        "asciicircum" => '^',
        "ampersand" => '&',
        "asterisk" => '*',
        "underscore" => '_',
        "bar" => '|',
        _ => return None,
    })
}

fn split_plus(text: &str) -> Vec<&str> {
    let text = text.trim();
    if text == "+" {
        return vec!["+"];
    }
    // A trailing literal plus: "ctrl++".
    if let Some(rest) = text.strip_suffix("++") {
        let mut parts: Vec<&str> = rest.split('+').collect();
        parts.push("+");
        return parts;
    }
    text.split('+').collect()
}

/// Parse one `+`-joined chord such as `cmd+shift+t`, `Return`, `super+c` or `cmd++`. A chord of
/// modifiers only taps the last one with the others held (`shift` taps Shift).
pub(crate) fn parse_chord(text: &str) -> Result<KeyChord> {
    if text.trim().is_empty() && text != " " {
        return Err(Error::InvalidArgument("empty key combination".into()));
    }
    let tokens = if text == " " { vec![" "] } else { split_plus(text) };
    let mut modifier_keys: Vec<Key> = Vec::new();
    let mut keys = Vec::new();
    for token in tokens {
        let token = if token.chars().count() == 1 { token } else { token.trim() };
        let key = parse_key(token)?;
        if key.is_modifier() {
            if !modifier_keys.contains(&key) {
                modifier_keys.push(key);
            }
        } else {
            keys.push(key);
        }
    }
    let modifiers = modifiers_of(&modifier_keys);
    match keys.as_slice() {
        [Key::Char(c)] if !modifiers.is_empty() => {
            Ok(KeyChord::new(Key::Char(c.to_ascii_lowercase()), modifiers))
        }
        [key] => Ok(KeyChord::new(*key, modifiers)),
        [] => match modifier_keys.split_last() {
            Some((&last, rest)) => Ok(KeyChord::new(last, modifiers_of(rest))),
            None => Err(Error::InvalidArgument("empty key combination".into())),
        },
        _ => Err(Error::InvalidArgument(format!(
            "{text:?} names several keys; give one key per chord (with modifiers), or press them in turn"
        ))),
    }
}

/// Parse a modifiers-only string (`"shift"`, `"cmd+shift"`), as held during clicks and scrolls.
pub(crate) fn parse_modifiers(text: &str) -> Result<Modifiers> {
    let chord = parse_chord(text)?;
    let key = match chord.key {
        Key::Command => Modifiers::CMD,
        Key::Shift => Modifiers::SHIFT,
        Key::Alt => Modifiers::ALT,
        Key::Control => Modifiers::CTRL,
        Key::Function => Modifiers { function: true, ..Modifiers::NONE },
        other => {
            return Err(Error::InvalidArgument(format!("{other} is not a modifier; name modifiers to hold")))
        }
    };
    Ok(chord.modifiers.union(key))
}

fn modifiers_of(keys: &[Key]) -> Modifiers {
    keys.iter().fold(Modifiers::NONE, |m, key| {
        m.union(match key {
            Key::Command => Modifiers::CMD,
            Key::Shift => Modifiers::SHIFT,
            Key::Alt => Modifiers::ALT,
            Key::Control => Modifiers::CTRL,
            Key::Function => Modifiers { function: true, ..Modifiers::NONE },
            _ => Modifiers::NONE,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialects() {
        let chord = |s: &str| parse_chord(s).unwrap().to_string();
        assert_eq!(chord("Return"), "return");
        assert_eq!(chord("BackSpace"), "delete");
        assert_eq!(chord("Delete"), "forward_delete");
        assert_eq!(chord("super+C"), "cmd+c");
        assert_eq!(chord("ctrl++"), "ctrl+plus");
        assert_eq!(chord("shift"), "shift");
        assert_eq!(chord("cmd+shift"), "cmd+shift");
        assert!(parse_chord("ctrl+a+b").is_err());
        assert!(matches!(parse_chord("Print"), Err(Error::Unsupported(_))));
        assert_eq!(
            parse_modifiers("ctrl+shift").unwrap(),
            Modifiers { ctrl: true, shift: true, ..Modifiers::NONE }
        );
        assert!(parse_modifiers("a").is_err());
    }
}
