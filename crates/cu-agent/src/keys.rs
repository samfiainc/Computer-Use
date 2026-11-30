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
//!
//! # On Windows
//!
//! `cmd` / `command` stay [`Key::Command`], which the Windows input driver presses as **Ctrl**,
//! so `cmd+c` copies on both systems and `ctrl+c` means the same. The names models use for the
//! *platform* key — `super`, `Super_L`, `win`, `Meta`, `os` — mean the **Windows key** there
//! ([`WINDOWS_KEY`]): `super` opens Start, `super+r` holds the Windows key and taps R. And the
//! PC keys a Mac lacks (`Print`, `Pause`, `Scroll_Lock`, `Menu`, `Num_Lock`) are native
//! virtual keys there instead of errors. Safety policies refuse these raw keycodes unless they
//! allow raw keycodes.
//!
//! Models trained on Linux and Windows desktops also emit that platform's shortcuts
//! (`ctrl+c`, `ctrl+Left`, `ctrl+y`, `alt+Tab`). Two opt-in rewrites adapt them to macOS:
//! the blunt [`KeyOptions::ctrl_as_cmd`] and the per-chord table of
//! [`KeyOptions::mac_shortcuts`] (see [`mac_shortcut`]).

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
    /// macOS only — do not enable it when driving Windows, where these shortcuts already mean
    /// what they say.
    ///
    /// Translate common Linux/Windows editing and navigation shortcuts to their macOS
    /// equivalents chord by chord ([`mac_shortcut`]): `ctrl+c` → `cmd+c`, `ctrl+Left` →
    /// `alt+Left`, `ctrl+y` → `cmd+shift+z`, `ctrl+Home` → `cmd+Up`, `alt+Tab` → `cmd+Tab`, ...
    /// while leaving chords whose Control meaning is the same on macOS alone (`ctrl+Tab`,
    /// `ctrl+space`, `ctrl+h`). Modifier-only sets (the `text` of an Anthropic click) map
    /// Control to Command, so a Windows-style `ctrl`+click multi-selects instead of opening a
    /// context menu, and so do keys held across calls (Gemini `key_down`). Off by default; when
    /// on, it replaces [`ctrl_as_cmd`](Self::ctrl_as_cmd).
    pub mac_shortcuts: bool,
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

/// The Windows key (Start), as the Windows input driver names it: the keycode of the right
/// Command key (`raw:54`), the key in the same place on a Mac keyboard. The driver holds it as
/// a modifier while other keys are tapped.
pub const WINDOWS_KEY: Key = Key::Raw(54);

/// A Windows virtual key passed straight through by the Windows input driver.
const fn windows_vk(vk: u16) -> Key {
    Key::Raw(0x8000 | vk)
}

/// Key names that mean something else on Windows: the platform key is the Windows key, and
/// the PC keys a Mac lacks exist.
fn windows_named(lower: &str) -> Option<Key> {
    Some(match lower {
        "super" | "super_l" | "super_r" | "superl" | "superr" | "meta" | "meta_l" | "meta_r" | "metal"
        | "metar" | "win" | "windows" | "os" | "hyper" | "hyper_l" | "hyper_r" | "win_key"
        | "windows_key" | "lwin" | "rwin" | "start" => WINDOWS_KEY,
        "print" | "printscreen" | "print_screen" | "snapshot" | "sys_req" | "sysreq" => windows_vk(0x2C),
        "scroll_lock" | "scrolllock" => windows_vk(0x91),
        "pause" => windows_vk(0x13),
        "break" | "cancel" => windows_vk(0x03),
        "menu" | "contextmenu" | "apps" => windows_vk(0x5D),
        "num_lock" | "numlock" => windows_vk(0x90),
        _ => return None,
    })
}

/// Parse one key name in any supported dialect, for the platform this is built for (see the
/// module docs for what differs on Windows).
pub fn parse_key(name: &str) -> Result<Key> {
    parse_key_for(name, cfg!(windows))
}

/// [`parse_key`] for a chosen platform: `windows` selects the Windows meanings of the
/// platform-key and PC-key names. For driving a Windows machine from another OS.
pub fn parse_key_for(name: &str, windows: bool) -> Result<Key> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(if c == ' ' { Key::Space } else { Key::Char(c) });
    }
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return Err(Error::InvalidArgument("empty key name".into()));
    }
    if windows {
        if let Some(key) = windows_named(&lower) {
            return Ok(key);
        }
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

/// Build a [`Combo`] from individual key names (`["CTRL", "A"]`).
pub fn combo_from_keys<S: AsRef<str>>(names: &[S], options: KeyOptions) -> Result<Combo> {
    let mut combo = Combo::default();
    for name in names {
        let name = name.as_ref();
        // Preserve a lone space or plus; trim everything else.
        let token = if name.chars().count() == 1 { name } else { name.trim() };
        let mut key = parse_key(token)?;
        if options.ctrl_as_cmd && !options.mac_shortcuts && key == Key::Control {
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
    // The Windows key is held like a modifier: `super+R` names the R key.
    let fold = options.fold_case || !combo.modifier_keys.is_empty() || combo.keys.contains(&WINDOWS_KEY);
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
    if options.mac_shortcuts {
        combo = mac_combo(combo);
    }
    Ok(combo)
}

/// Apply [`mac_shortcut`] to a parsed combination: single chords go through the table,
/// modifier-only sets swap Control for Command, anything else is left as it is.
fn mac_combo(combo: Combo) -> Combo {
    let mapped = match combo.keys.as_slice() {
        [key] => mac_shortcut(KeyChord::new(*key, combo.modifiers)),
        [] if combo.modifiers.ctrl && !combo.modifiers.cmd => {
            let modifiers = Modifiers { ctrl: false, cmd: true, ..combo.modifiers };
            let modifier_keys = combo
                .modifier_keys
                .iter()
                .map(|k| if *k == Key::Control { Key::Command } else { *k })
                .collect();
            return Combo { modifiers, modifier_keys, keys: Vec::new() };
        }
        _ => return combo,
    };
    if mapped == KeyChord::new(combo.keys[0], combo.modifiers) {
        return combo;
    }
    Combo {
        modifiers: mapped.modifiers,
        modifier_keys: modifier_keys(mapped.modifiers),
        keys: vec![mapped.key],
    }
}

/// The macOS equivalent of a Linux/Windows shortcut, or the chord unchanged when it has none
/// or already means the same thing on macOS. The table behind [`KeyOptions::mac_shortcuts`]:
///
/// | Linux / Windows | macOS | Why |
/// | --- | --- | --- |
/// | `ctrl+<letter, digit or punctuation>` | `cmd+<same>` | copy, paste, save, find, select all, new tab, zoom, ... |
/// | `ctrl+y` | `cmd+shift+z` | redo |
/// | `ctrl+Left` / `ctrl+Right` (± shift) | `alt+Left` / `alt+Right` | move (select) by word |
/// | `ctrl+Up` / `ctrl+Down` (± shift) | `alt+Up` / `alt+Down` | move by paragraph (`ctrl+Up` is Mission Control on macOS) |
/// | `ctrl+BackSpace` / `ctrl+Delete` | `alt+BackSpace` / `alt+Delete` | delete a word |
/// | `ctrl+Home` / `ctrl+End` (± shift) | `cmd+Up` / `cmd+Down` | start / end of document |
/// | `ctrl+Page_Up` / `ctrl+Page_Down` | `cmd+alt+Left` / `cmd+alt+Right` | previous / next tab |
/// | `ctrl+Return` | `cmd+Return` | submit / send |
/// | `ctrl+F5` | `cmd+shift+r` | hard reload |
/// | `F5` | `cmd+r` | reload |
/// | `alt+Tab` (± shift) | `cmd+Tab` | switch application |
/// | `alt+F4` | `cmd+w` | close the window (not quit) |
///
/// Left alone: `ctrl+Tab` / `ctrl+shift+Tab` (tab switching works the same), `ctrl+space`
/// (input source), `ctrl+h` (`cmd+h` would hide the app), chords with function keys or that
/// already hold Command.
pub fn mac_shortcut(chord: KeyChord) -> KeyChord {
    let m = chord.modifiers;
    let with = |key: Key, modifiers: Modifiers| KeyChord::new(key, modifiers);
    if m.cmd {
        return chord;
    }
    if !m.ctrl {
        return match chord.key {
            Key::F(5) if m.is_empty() => with(Key::Char('r'), Modifiers::CMD),
            Key::Tab if m.alt => with(Key::Tab, Modifiers { alt: false, cmd: true, ..m }),
            Key::F(4) if m == Modifiers::ALT => with(Key::Char('w'), Modifiers::CMD),
            _ => chord,
        };
    }
    let swap = |to: Modifiers| Modifiers { ctrl: false, ..m }.union(to);
    match chord.key {
        Key::Left | Key::Right | Key::Up | Key::Down | Key::Delete | Key::ForwardDelete => {
            with(chord.key, swap(Modifiers::ALT))
        }
        Key::Home => with(Key::Up, swap(Modifiers::CMD)),
        Key::End => with(Key::Down, swap(Modifiers::CMD)),
        Key::PageUp => with(Key::Left, swap(Modifiers { cmd: true, alt: true, ..Modifiers::NONE })),
        Key::PageDown => with(Key::Right, swap(Modifiers { cmd: true, alt: true, ..Modifiers::NONE })),
        Key::Return => with(Key::Return, swap(Modifiers::CMD)),
        Key::F(5) => with(Key::Char('r'), Modifiers { shift: true, ..Modifiers::CMD }),
        Key::Char(c) if c.eq_ignore_ascii_case(&'y') && !m.shift && !m.alt => {
            with(Key::Char('z'), Modifiers { shift: true, ..Modifiers::CMD })
        }
        Key::Char(c) if c.eq_ignore_ascii_case(&'h') => chord,
        Key::Char(c) if c.is_ascii_graphic() => with(chord.key, swap(Modifiers::CMD)),
        _ => chord,
    }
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
        if !cfg!(windows) {
            assert_eq!(chord("Super_L").key, Key::Command);
        }
        let c = chord("ctrl+shift+Tab");
        assert_eq!(
            (c.key, c.modifiers),
            (Key::Tab, Modifiers { ctrl: true, shift: true, ..Modifiers::NONE })
        );
        let c = chord("alt+Tab");
        assert_eq!((c.key, c.modifiers), (Key::Tab, Modifiers::ALT));
        if !cfg!(windows) {
            let c = chord("super+space");
            assert_eq!((c.key, c.modifiers), (Key::Space, Modifiers::CMD));
        }
    }

    #[test]
    fn windows_names() {
        let win = |s: &str| parse_key_for(s, true).unwrap();
        for name in ["super", "Super_L", "win", "Meta", "os", "windows_key"] {
            assert_eq!(win(name), WINDOWS_KEY, "{name}");
        }
        assert_eq!(win("cmd"), Key::Command, "cmd stays the platform shortcut key (Ctrl)");
        assert_eq!(win("ctrl"), Key::Control);
        assert_eq!(win("Print"), Key::Raw(0x802C));
        assert_eq!(win("Menu"), Key::Raw(0x805D));
        assert_eq!(win("Return"), Key::Return);
        assert!(parse_key_for("Print", false).is_err());
        assert_eq!(parse_key_for("super", false).unwrap(), Key::Command);
    }

    #[test]
    #[cfg(windows)]
    fn windows_key_combos_hold_the_windows_key() {
        let combo = parse_combo("super+R", KeyOptions::default()).unwrap();
        assert_eq!(combo.keys, [WINDOWS_KEY, Key::Char('r')]);
        assert_eq!(combo.chord(), None, "pressed as a hold, not one chord");
        assert_eq!(chord("super").key, WINDOWS_KEY);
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
            assert_eq!(parse_key_for(name, false).unwrap(), key, "{name}");
        }
        assert_eq!(combo_from_keys(&["A"], opts).unwrap().chord().unwrap().key, Key::Char('a'));
        assert_eq!(chord("Control+Shift+P").key, Key::Char('p'));
    }

    #[test]
    fn delete_means_forward_delete_unlike_cu_core() {
        // cu-core reads `delete` as the Mac delete (backspace) key; model dialects mean forward.
        assert_eq!("delete".parse::<Key>().unwrap(), Key::Delete);
        assert_eq!(parse_key("delete").unwrap(), Key::ForwardDelete);
        assert_eq!(parse_key("Delete").unwrap(), Key::ForwardDelete);
        assert_eq!(parse_key("KP_Delete").unwrap(), Key::ForwardDelete);
        assert_eq!(parse_key("BackSpace").unwrap(), Key::Delete);
        assert_eq!(parse_key("Backspace").unwrap(), Key::Delete);
        assert_eq!(parse_key("Clear").unwrap(), Key::Raw(71));
        assert!(matches!(parse_key_for("Print", false), Err(Error::Unsupported(_))));
        assert!(matches!(parse_key_for("ContextMenu", false), Err(Error::Unsupported(_))));
        assert!(matches!(parse_key_for("Scroll_Lock", false), Err(Error::Unsupported(_))));
    }

    #[test]
    fn mac_shortcut_table() {
        let opts = KeyOptions { mac_shortcuts: true, ..Default::default() };
        let c = |text: &str| parse_combo(text, opts).unwrap().chord().unwrap();
        let m = |cmd, shift, alt, ctrl| Modifiers { cmd, shift, alt, ctrl, function: false };
        let cases: [(&str, Key, Modifiers); 24] = [
            ("ctrl+c", Key::Char('c'), Modifiers::CMD),
            ("ctrl+V", Key::Char('v'), Modifiers::CMD),
            ("ctrl+shift+t", Key::Char('t'), m(true, true, false, false)),
            ("ctrl+plus", Key::Char('+'), Modifiers::CMD),
            ("ctrl+0", Key::Char('0'), Modifiers::CMD),
            ("ctrl+y", Key::Char('z'), m(true, true, false, false)),
            ("ctrl+Left", Key::Left, Modifiers::ALT),
            ("ctrl+shift+Right", Key::Right, m(false, true, true, false)),
            ("ctrl+Up", Key::Up, Modifiers::ALT),
            ("ctrl+BackSpace", Key::Delete, Modifiers::ALT),
            ("ctrl+Delete", Key::ForwardDelete, Modifiers::ALT),
            ("ctrl+Home", Key::Up, Modifiers::CMD),
            ("ctrl+shift+End", Key::Down, m(true, true, false, false)),
            ("ctrl+Page_Down", Key::Right, m(true, false, true, false)),
            ("ctrl+Return", Key::Return, Modifiers::CMD),
            ("ctrl+F5", Key::Char('r'), m(true, true, false, false)),
            ("F5", Key::Char('r'), Modifiers::CMD),
            ("alt+Tab", Key::Tab, Modifiers::CMD),
            ("alt+F4", Key::Char('w'), Modifiers::CMD),
            ("ctrl+shift+Tab", Key::Tab, m(false, true, false, true)),
            // Unchanged: same meaning on macOS, or dangerous to translate.
            ("ctrl+Tab", Key::Tab, Modifiers::CTRL),
            ("ctrl+space", Key::Space, Modifiers::CTRL),
            ("ctrl+h", Key::Char('h'), Modifiers::CTRL),
            ("cmd+c", Key::Char('c'), Modifiers::CMD),
        ];
        for (text, key, modifiers) in cases {
            assert_eq!(c(text), KeyChord::new(key, modifiers), "{text}");
        }
        // Press order follows the rewritten modifiers.
        assert_eq!(
            parse_combo("ctrl+y", opts).unwrap().held_keys(),
            [Key::Shift, Key::Command, Key::Char('z')]
        );
        // Modifier-only sets (click modifiers) swap Control for Command.
        assert_eq!(parse_modifiers("ctrl+shift", opts).unwrap(), m(true, true, false, false));
        // OpenAI-style key lists go through the same table.
        let k = combo_from_keys(&["CTRL", "ARROWLEFT"], KeyOptions { fold_case: true, ..opts }).unwrap();
        assert_eq!(k.chord().unwrap(), KeyChord::new(Key::Left, Modifiers::ALT));
        // mac_shortcuts wins over ctrl_as_cmd.
        let both = KeyOptions { ctrl_as_cmd: true, ..opts };
        assert_eq!(parse_combo("ctrl+Left", both).unwrap().chord().unwrap().modifiers, Modifiers::ALT);
        // Off by default.
        assert_eq!(chord("ctrl+Left").modifiers, Modifiers::CTRL);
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
