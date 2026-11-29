//! [`cu_core::Key`] to the key names pyautogui understands on Linux/X11.

use cu_core::{Error, Key, Modifiers, MouseButton, Result};

/// The pyautogui name of a key.
///
/// With `chord` set (the key is pressed together with modifiers) letters are lowered, so
/// `ctrl+A` presses the `a` key rather than adding a shift of its own. The macOS-only keys
/// (`fn`, brightness) have no X11 equivalent on this guest and are refused.
pub fn key_name(key: Key, chord: bool) -> Result<String> {
    Ok(match key {
        Key::Char(c) if chord && c.is_ascii_uppercase() => c.to_ascii_lowercase().to_string(),
        Key::Char(' ') => "space".into(),
        Key::Char('\n') => "enter".into(),
        Key::Char('\t') => "tab".into(),
        Key::Char(c) => c.to_string(),
        Key::F(n) if (1..=24).contains(&n) => format!("f{n}"),
        Key::Return => "enter".into(),
        Key::Tab => "tab".into(),
        Key::Space => "space".into(),
        Key::Delete => "backspace".into(),
        Key::ForwardDelete => "delete".into(),
        Key::Escape => "esc".into(),
        Key::Left => "left".into(),
        Key::Right => "right".into(),
        Key::Up => "up".into(),
        Key::Down => "down".into(),
        Key::Home => "home".into(),
        Key::End => "end".into(),
        Key::PageUp => "pageup".into(),
        Key::PageDown => "pagedown".into(),
        Key::CapsLock => "capslock".into(),
        Key::Help => "insert".into(),
        Key::Command => "win".into(),
        Key::Shift => "shift".into(),
        Key::Alt => "alt".into(),
        Key::Control => "ctrl".into(),
        Key::VolumeUp => "volumeup".into(),
        Key::VolumeDown => "volumedown".into(),
        Key::Mute => "volumemute".into(),
        Key::PlayPause => "playpause".into(),
        Key::NextTrack => "nexttrack".into(),
        Key::PreviousTrack => "prevtrack".into(),
        other => return Err(Error::Unsupported(format!("key {other} has no equivalent on the Linux guest"))),
    })
}

/// Held modifiers as pyautogui key names, in press order. `cmd` is the Super key on Linux;
/// `fn` does not exist there and is ignored.
pub fn modifier_names(m: Modifiers) -> Vec<&'static str> {
    let mut out = Vec::with_capacity(4);
    for (on, name) in [(m.ctrl, "ctrl"), (m.alt, "alt"), (m.shift, "shift"), (m.cmd, "win")] {
        if on {
            out.push(name);
        }
    }
    out
}

/// pyautogui's button name.
pub fn button_name(button: MouseButton) -> Result<&'static str> {
    match button {
        MouseButton::Left => Ok("left"),
        MouseButton::Right => Ok("right"),
        MouseButton::Middle => Ok("middle"),
        MouseButton::Other(n) => Err(Error::Unsupported(format!("mouse button {n} on the Linux guest"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::KeyChord;

    #[test]
    fn named_keys() {
        for (spelling, expected) in [
            ("Return", "enter"),
            ("enter", "enter"),
            ("backspace", "backspace"),
            ("delete", "backspace"), // cu-core's `delete` is the backward delete key
            ("forward_delete", "delete"),
            ("Escape", "esc"),
            ("Page_Down", "pagedown"),
            ("pageup", "pageup"),
            ("super", "win"),
            ("cmd", "win"),
            ("F5", "f5"),
            ("space", "space"),
            ("up", "up"),
            ("insert", "insert"),
            ("a", "a"),
            ("/", "/"),
        ] {
            let chord: KeyChord = spelling.parse().unwrap();
            assert_eq!(key_name(chord.key, false).unwrap(), expected, "{spelling}");
        }
    }

    #[test]
    fn chords() {
        let c: KeyChord = "ctrl+shift+T".parse().unwrap();
        assert_eq!(modifier_names(c.modifiers), ["ctrl", "shift"]);
        assert_eq!(key_name(c.key, true).unwrap(), "t");
        // A bare capital keeps its case: pyautogui adds the shift itself.
        assert_eq!(key_name(Key::Char('T'), false).unwrap(), "T");
        let c: KeyChord = "cmd+alt+fn+left".parse().unwrap();
        assert_eq!(modifier_names(c.modifiers), ["alt", "win"]);
    }

    #[test]
    fn unsupported() {
        assert_eq!(key_name(Key::Function, false).unwrap_err().code(), "unsupported");
        assert_eq!(key_name(Key::Raw(12), false).unwrap_err().code(), "unsupported");
        assert_eq!(key_name(Key::BrightnessUp, false).unwrap_err().code(), "unsupported");
        assert_eq!(button_name(MouseButton::Other(4)).unwrap_err().code(), "unsupported");
        assert_eq!(button_name(MouseButton::Middle).unwrap(), "middle");
    }
}
