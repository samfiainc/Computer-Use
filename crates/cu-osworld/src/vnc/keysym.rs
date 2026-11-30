//! [`cu_core::Key`] and characters as X11 keysyms for RFB KeyEvents.
//!
//! QEMU does not forward keysyms to the guest. It looks each one up in its own `en-us` keymap
//! and presses the matching key on an emulated USB keyboard; shift is not implied by the
//! keysym, the client must hold it. So only what a US keyboard has can be sent this way —
//! printable ASCII and the named keys below. Everything else (other scripts, accented
//! letters, media keys) returns `None` here and goes through the guest's HTTP helper instead.

use cu_core::{Key, Modifiers};

pub const SHIFT_L: u32 = 0xffe1;
pub const CONTROL_L: u32 = 0xffe3;
pub const ALT_L: u32 = 0xffe9;
pub const SUPER_L: u32 = 0xffeb;

/// A key press on a US keyboard: the keysym and whether shift must be held for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    pub keysym: u32,
    pub shift: bool,
}

const fn plain(keysym: u32) -> Option<Stroke> {
    Some(Stroke { keysym, shift: false })
}

/// The stroke that types `c` on a US layout, if there is one.
pub fn char_stroke(c: char) -> Option<Stroke> {
    match c {
        '\n' | '\r' => plain(0xff0d),
        '\t' => plain(0xff09),
        ' '..='~' => {
            let shift = c.is_ascii_uppercase() || "~!@#$%^&*()_+{}|:\"<>?".contains(c);
            Some(Stroke { keysym: c as u32, shift })
        }
        _ => None,
    }
}

/// The stroke for a key, if QEMU's keymap has it.
pub fn key_stroke(key: Key) -> Option<Stroke> {
    match key {
        Key::Char(c) => char_stroke(c),
        Key::F(n @ 1..=12) => plain(0xffbe + u32::from(n) - 1),
        Key::Return => plain(0xff0d),
        Key::Tab => plain(0xff09),
        Key::Space => plain(0x20),
        Key::Delete => plain(0xff08),
        Key::ForwardDelete => plain(0xffff),
        Key::Escape => plain(0xff1b),
        Key::Left => plain(0xff51),
        Key::Up => plain(0xff52),
        Key::Right => plain(0xff53),
        Key::Down => plain(0xff54),
        Key::Home => plain(0xff50),
        Key::End => plain(0xff57),
        Key::PageUp => plain(0xff55),
        Key::PageDown => plain(0xff56),
        Key::CapsLock => plain(0xffe5),
        Key::Help => plain(0xff63),
        Key::Command => plain(SUPER_L),
        Key::Shift => plain(SHIFT_L),
        Key::Alt => plain(ALT_L),
        Key::Control => plain(CONTROL_L),
        _ => None,
    }
}

/// Keysyms of the held modifiers in press order (ctrl, alt, shift, super). `fn` has no key
/// on a PC keyboard and is ignored, as on the HTTP path.
pub fn modifier_keysyms(m: Modifiers) -> impl Iterator<Item = u32> {
    [(m.ctrl, CONTROL_L), (m.alt, ALT_L), (m.shift, SHIFT_L), (m.cmd, SUPER_L)]
        .into_iter()
        .filter_map(|(on, keysym)| on.then_some(keysym))
}

/// How many scancodes QEMU's keyboard queues for one press or release of `keysym`: two for
/// the keys with an `e0` prefix (navigation block, Super, right-hand modifiers), else one.
pub fn scancodes(keysym: u32) -> u32 {
    match keysym {
        0xff50..=0xff57 | 0xff63 | 0xffff | 0xffe4 | 0xffea | 0xffeb | 0xffec => 2,
        _ => 1,
    }
}

/// QEMU keeps Ctrl+Alt+1..9 for itself (console switching); such a chord never reaches the
/// guest over VNC.
pub fn swallowed_by_qemu(key: Key, modifiers: Modifiers) -> bool {
    modifiers.ctrl && modifiers.alt && matches!(key, Key::Char('1'..='9'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_strokes() {
        assert_eq!(char_stroke('a'), Some(Stroke { keysym: 0x61, shift: false }));
        assert_eq!(char_stroke('A'), Some(Stroke { keysym: 0x41, shift: true }));
        assert_eq!(char_stroke('1'), Some(Stroke { keysym: 0x31, shift: false }));
        assert_eq!(char_stroke('!'), Some(Stroke { keysym: 0x21, shift: true }));
        assert_eq!(char_stroke('<'), Some(Stroke { keysym: 0x3c, shift: true }));
        for c in "`-=[]\\;',./ ".chars() {
            assert_eq!(char_stroke(c).map(|s| s.shift), Some(false), "{c:?}");
        }
        assert_eq!(char_stroke('\n').unwrap().keysym, 0xff0d);
        assert_eq!(char_stroke('\t').unwrap().keysym, 0xff09);
        for c in ['é', '€', '你', '\u{7f}', '\u{1}'] {
            assert_eq!(char_stroke(c), None, "{c:?}");
        }
    }

    #[test]
    fn named_keys() {
        for (spelling, keysym) in [
            ("Return", 0xff0d),
            ("backspace", 0xff08),
            ("forward_delete", 0xffff),
            ("Escape", 0xff1b),
            ("Page_Down", 0xff56),
            ("super", 0xffeb),
            ("F1", 0xffbe),
            ("F12", 0xffc9),
            ("insert", 0xff63),
            ("space", 0x20),
            ("up", 0xff52),
        ] {
            let key: Key = spelling.parse().unwrap();
            assert_eq!(key_stroke(key), Some(Stroke { keysym, shift: false }), "{spelling}");
        }
        for key in [Key::VolumeUp, Key::Function, Key::Raw(3), Key::F(13), Key::Char('ß')] {
            assert_eq!(key_stroke(key), None, "{key}");
        }
    }

    #[test]
    fn modifiers() {
        let m = Modifiers { cmd: true, shift: true, alt: true, ctrl: true, function: true };
        assert_eq!(modifier_keysyms(m).collect::<Vec<_>>(), [CONTROL_L, ALT_L, SHIFT_L, SUPER_L]);
        assert_eq!(modifier_keysyms(Modifiers::NONE).count(), 0);
        assert_eq!((scancodes(0x61), scancodes(SHIFT_L), scancodes(0xff0d)), (1, 1, 1));
        assert_eq!((scancodes(0xff51), scancodes(0xffff), scancodes(SUPER_L)), (2, 2, 2));
        assert!(swallowed_by_qemu(Key::Char('3'), Modifiers::CTRL.union(Modifiers::ALT)));
        assert!(!swallowed_by_qemu(Key::Char('3'), Modifiers::CTRL));
        assert!(!swallowed_by_qemu(Key::Char('t'), Modifiers::CTRL.union(Modifiers::ALT)));
    }
}
