//! Key-name mapping from what model tool schemas emit to [`cu_core::Key`].
//!
//! Three dialects show up in practice and all are accepted everywhere:
//!
//! * **xdotool keysyms** (Anthropic): `Return`, `BackSpace`, `Page_Down`, `super`, `ctrl+s`,
//!   `KP_Enter`, `bracketleft`, `XF86AudioMute`;
//! * **upper-case names** (OpenAI): `CTRL`, `ENTER`, `ARROWLEFT`, `CMD`, `PAGEDOWN`;
//! * **DOM / Playwright names** (Gemini samples): `Enter`, `Meta`, `ArrowUp`, `Control+A`.
//!
//! One deliberate difference from `cu_core`'s own parser: here `Delete` / `DEL` mean *forward*
//! delete (as on X11 and in the DOM) and only `BackSpace` means the Mac "delete" key.

use cu_core::{Error, Key, KeyChord, Modifiers, Result};

/// Knobs for [`parse_combo`] and friends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyOptions {
    /// Rewrite the Control modifier to Command. Models trained on Linux/Windows desktops emit
    /// `ctrl+c`, `ctrl+a`, `ctrl+s`; on macOS those are Command shortcuts. Off by default
    /// because it also rewrites genuine Control shortcuts (`ctrl+a` in a terminal).
    pub ctrl_as_cmd: bool,
    /// Lower-case single ASCII letters even without modifiers (OpenAI sends `"A"` for the A key).
    pub fold_case: bool,
}

/// A parsed key combination: held modifiers plus the non-modifier keys, in the order given.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Combo {
    pub modifiers: Modifiers,
    /// The modifier keys in the order they were named (press order for holds).
    pub modifier_keys: Vec<Key>,
    /// Non-modifier keys. Usually exactly one.
    pub keys: Vec<Key>,
}

impl Combo {
    /// The combination as a single press-and-release chord, when it is one: exactly one
    /// non-modifier key, or modifiers only (the last named modifier becomes the key, so `shift`
    /// taps Shift and `cmd+shift` taps Shift with Command held).
    pub fn chord(&self) -> Option<KeyChord> {
        match self.keys.as_slice() {
            [key] => Some(KeyChord::new(*key, self.modifiers)),
            [] => {
                let (&last, rest) = self.modifier_keys.split_last()?;
                Some(KeyChord::new(last, modifiers_of(rest)))
            }
            _ => None,
        }
    }

    /// Every key to hold down, modifiers first, in press order.
    pub fn held_keys(&self) -> Vec<Key> {
        self.modifier_keys.iter().chain(&self.keys).copied().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.modifier_keys.is_empty() && self.keys.is_empty()
    }
}

/// Fold a list of modifier keys into a [`Modifiers`] set; non-modifier keys are ignored.
pub fn modifiers_of(keys: &[Key]) -> Modifiers {
    let mut m = Modifiers::NONE;
    for key in keys {
        match key {
            Key::Command => m.cmd = true,
            Key::Shift => m.shift = true,
            Key::Alt => m.alt = true,
            Key::Control => m.ctrl = true,
            Key::Function => m.function = true,
            _ => {}
        }
    }
    m
}

/// Parse one key name in any supported dialect.
pub fn parse_key(name: &str) -> Result<Key> {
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
        "fn" | "function" | "globe" => Key::Function,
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

/// Build a [`Combo`] from individual key names (`["CTRL", "A"]`).
pub fn combo_from_keys<S: AsRef<str>>(names: &[S], options: KeyOptions) -> Result<Combo> {
    let mut combo = Combo::default();
    for name in names {
        let name = name.as_ref();
        // Preserve a lone space or plus; trim everything else.
        let token = if name.chars().count() == 1 { name } else { name.trim() };
        let mut key = parse_key(token)?;
        if options.ctrl_as_cmd && key == Key::Control {
            key = Key::Command;
        }
        if key.is_modifier() {
            if !combo.modifier_keys.contains(&key) {
                combo.modifier_keys.push(key);
            }
        } else {
            combo.keys.push(key);
        }
    }
    combo.modifiers = modifiers_of(&combo.modifier_keys);
    let fold = options.fold_case || !combo.modifier_keys.is_empty();
    if fold {
        for key in &mut combo.keys {
            if let Key::Char(c) = key {
                *c = c.to_ascii_lowercase();
            }
        }
    }
    if combo.is_empty() {
        return Err(Error::InvalidArgument("empty key combination".into()));
    }
    Ok(combo)
}

/// Parse a `+`-joined combination such as `ctrl+shift+Tab`, `Return`, `super` or `cmd++`.
pub fn parse_combo(text: &str, options: KeyOptions) -> Result<Combo> {
    if text.trim().is_empty() && text != " " {
        return Err(Error::InvalidArgument("empty key combination".into()));
    }
    if text == " " {
        return combo_from_keys(&[" "], options);
    }
    combo_from_keys(&split_plus(text), options)
}

/// Parse xdotool-style input that may hold several whitespace-separated combinations
/// (`"ctrl+a BackSpace"`), pressed one after another.
pub fn parse_sequence(text: &str, options: KeyOptions) -> Result<Vec<Combo>> {
    if text == " " {
        return Ok(vec![parse_combo(text, options)?]);
    }
    let combos: Vec<Combo> =
        text.split_whitespace().map(|part| parse_combo(part, options)).collect::<Result<_>>()?;
    if combos.is_empty() {
        return Err(Error::InvalidArgument("empty key combination".into()));
    }
    Ok(combos)
}

/// Parse a modifiers-only string (`"shift"`, `"ctrl+shift"`), as used on click and scroll
/// actions. Rejects anything that is not a modifier.
pub fn parse_modifiers(text: &str, options: KeyOptions) -> Result<Modifiers> {
    let combo = parse_combo(text, options)?;
    if !combo.keys.is_empty() {
        return Err(Error::InvalidArgument(format!("{text:?} is not a modifier combination")));
    }
    Ok(combo.modifiers)
}

/// The keys to hold for a [`Modifiers`] set, in a stable press order.
pub fn modifier_keys(m: Modifiers) -> Vec<Key> {
    [
        (m.ctrl, Key::Control),
        (m.alt, Key::Alt),
        (m.shift, Key::Shift),
        (m.cmd, Key::Command),
        (m.function, Key::Function),
    ]
    .into_iter()
    .filter_map(|(on, key)| on.then_some(key))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> KeyChord {
        parse_combo(text, KeyOptions::default()).unwrap().chord().unwrap()
    }

    #[test]
    fn xdotool_names() {
        assert_eq!(chord("Return").key, Key::Return);
        assert_eq!(chord("KP_Enter").key, Key::Return);
        assert_eq!(chord("BackSpace").key, Key::Delete);
        assert_eq!(chord("Delete").key, Key::ForwardDelete);
        assert_eq!(chord("Page_Down").key, Key::PageDown);
        assert_eq!(chord("Prior").key, Key::PageUp);
        assert_eq!(chord("Escape").key, Key::Escape);
        assert_eq!(chord("space").key, Key::Space);
        assert_eq!(chord("F5").key, Key::F(5));
        assert_eq!(chord("bracketleft").key, Key::Char('['));
        assert_eq!(chord("KP_7").key, Key::Char('7'));
        assert_eq!(chord("XF86AudioMute").key, Key::Mute);
        assert_eq!(chord("Super_L").key, Key::Command);
        let c = chord("ctrl+shift+Tab");
        assert_eq!(
            (c.key, c.modifiers),
            (Key::Tab, Modifiers { ctrl: true, shift: true, ..Modifiers::NONE })
        );
        let c = chord("alt+Tab");
        assert_eq!((c.key, c.modifiers), (Key::Tab, Modifiers::ALT));
        let c = chord("super+space");
        assert_eq!((c.key, c.modifiers), (Key::Space, Modifiers::CMD));
    }

    #[test]
    fn literal_plus_and_case() {
        assert_eq!(chord("+").key, Key::Char('+'));
        let c = chord("ctrl++");
        assert_eq!((c.key, c.modifiers), (Key::Char('+'), Modifiers::CTRL));
        assert_eq!(chord("ctrl+plus").key, Key::Char('+'));
        // A bare capital stays a capital; with a modifier it names the physical key.
        assert_eq!(chord("A").key, Key::Char('A'));
        assert_eq!(chord("ctrl+A").key, Key::Char('a'));
        assert_eq!(chord(" ").key, Key::Space);
    }

    #[test]
    fn modifier_only_and_multi_key() {
        let c = chord("shift");
        assert_eq!((c.key, c.modifiers), (Key::Shift, Modifiers::NONE));
        let c = chord("cmd+shift");
        assert_eq!((c.key, c.modifiers), (Key::Shift, Modifiers::CMD));
        let combo = parse_combo("ctrl+a+b", KeyOptions::default()).unwrap();
        assert!(combo.chord().is_none());
        assert_eq!(combo.held_keys(), [Key::Control, Key::Char('a'), Key::Char('b')]);
    }

    #[test]
    fn openai_and_dom_names() {
        let opts = KeyOptions { fold_case: true, ..Default::default() };
        let c = combo_from_keys(&["CTRL", "A"], opts).unwrap().chord().unwrap();
        assert_eq!((c.key, c.modifiers), (Key::Char('a'), Modifiers::CTRL));
        for (name, key) in [
            ("ENTER", Key::Return),
            ("ESC", Key::Escape),
            ("ARROWLEFT", Key::Left),
            ("PAGEDOWN", Key::PageDown),
            ("BACKSPACE", Key::Delete),
            ("DEL", Key::ForwardDelete),
            ("CMD", Key::Command),
            ("META", Key::Command),
            ("OPTION", Key::Alt),
            ("SPACE", Key::Space),
            ("ArrowUp", Key::Up),
            ("Control", Key::Control),
            ("Meta", Key::Command),
        ] {
            assert_eq!(parse_key(name).unwrap(), key, "{name}");
        }
        assert_eq!(combo_from_keys(&["A"], opts).unwrap().chord().unwrap().key, Key::Char('a'));
        assert_eq!(chord("Control+Shift+P").key, Key::Char('p'));
    }

    #[test]
    fn ctrl_as_cmd_sequences_and_errors() {
        let opts = KeyOptions { ctrl_as_cmd: true, ..Default::default() };
        let c = parse_combo("ctrl+c", opts).unwrap().chord().unwrap();
        assert_eq!((c.key, c.modifiers), (Key::Char('c'), Modifiers::CMD));
        let seq = parse_sequence("ctrl+a BackSpace", KeyOptions::default()).unwrap();
        assert_eq!(seq.len(), 2);
        assert_eq!(seq[1].chord().unwrap().key, Key::Delete);
        assert_eq!(
            parse_modifiers("ctrl+shift", KeyOptions::default()).unwrap(),
            Modifiers { ctrl: true, shift: true, ..Modifiers::NONE }
        );
        assert!(parse_modifiers("ctrl+a", KeyOptions::default()).is_err());
        assert!(parse_combo("", KeyOptions::default()).is_err());
        assert!(parse_combo("ctrl+nosuchkey", KeyOptions::default()).is_err());
        assert_eq!(
            modifier_keys(Modifiers { cmd: true, shift: true, ..Modifiers::NONE }),
            [Key::Shift, Key::Command]
        );
    }
}
