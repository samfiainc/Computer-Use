//! The words tool descriptions and instructions use for the machine and its shortcuts, so a
//! model driving Windows is not told to press `cmd`. Fixed per build (the text sits in the
//! cached prompt prefix, so it must be byte-stable).

/// What the server drives, for instructions: "this Mac", "this Windows PC".
pub(crate) const MACHINE: &str = if cfg!(windows) {
    "this Windows PC"
} else if cfg!(target_os = "macos") {
    "this Mac"
} else if cfg!(target_os = "linux") {
    "this Linux desktop"
} else {
    "this computer"
};

/// The copy and save shortcuts, for examples.
pub(crate) const COPY: &str = if cfg!(any(windows, target_os = "linux")) { "ctrl+c" } else { "cmd+c" };
pub(crate) const SAVE: &str = if cfg!(any(windows, target_os = "linux")) { "ctrl+s" } else { "cmd+s" };
/// A shortcut with two modifiers, for examples.
pub(crate) const REOPEN_TAB: &str =
    if cfg!(any(windows, target_os = "linux")) { "ctrl+shift+t" } else { "cmd+shift+t" };
/// Modifiers to hold during a click, for examples.
pub(crate) const HELD: &str =
    if cfg!(any(windows, target_os = "linux")) { "ctrl+shift" } else { "cmd+shift" };

/// One sentence on the modifier names, for the key tools.
pub(crate) const MODIFIER_NOTE: &str = if cfg!(windows) {
    "Modifiers: ctrl, shift, alt (cmd is accepted and also means Ctrl); super or win is the Windows key \
     (\"super+r\")."
} else if cfg!(target_os = "linux") {
    "Modifiers: ctrl, shift, alt; super or cmd is the desktop Super key (use ctrl for copy/save)."
} else {
    "Modifiers: cmd, shift, alt, ctrl, fn."
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn examples_parse_as_chords() {
        for chord in [COPY, SAVE, REOPEN_TAB] {
            crate::keys::parse_chord(chord).unwrap();
        }
        crate::keys::parse_modifiers(HELD).unwrap();
        assert!(MACHINE.starts_with("this "));
        assert_eq!(MODIFIER_NOTE.contains("Windows key"), cfg!(windows));
    }
}
