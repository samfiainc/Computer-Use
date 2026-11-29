//! Platform-neutral descriptions of Quartz events.
//!
//! A [`SynthEvent`] carries everything needed to build one `CGEvent` — type, location, button
//! number, click state, flags, keycode, Unicode payload, scroll deltas — but is plain data, so the
//! planning logic in [`Driver`](crate::Driver) can be tested by recording these values instead of
//! posting anything. The numeric values deliberately match the CoreGraphics constants.

use std::fmt;
use std::ops::{BitAnd, BitOr, BitOrAssign, Not};

use cu_core::Point;

/// A Quartz event type. Discriminants equal the `CGEventType` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum EventType {
    LeftMouseDown = 1,
    LeftMouseUp = 2,
    RightMouseDown = 3,
    RightMouseUp = 4,
    MouseMoved = 5,
    LeftMouseDragged = 6,
    RightMouseDragged = 7,
    KeyDown = 10,
    KeyUp = 11,
    FlagsChanged = 12,
    /// `NSEventTypeSystemDefined` / `NX_SYSDEFINED`, used for media keys.
    SystemDefined = 14,
    ScrollWheel = 22,
    OtherMouseDown = 25,
    OtherMouseUp = 26,
    OtherMouseDragged = 27,
}

impl EventType {
    /// The raw `CGEventType` value.
    #[inline]
    pub const fn raw(self) -> u32 {
        self as u32
    }

    /// The press type for a CG button number (0 = left, 1 = right, 2.. = other).
    #[inline]
    pub const fn mouse_down(button: u32) -> Self {
        match button {
            0 => EventType::LeftMouseDown,
            1 => EventType::RightMouseDown,
            _ => EventType::OtherMouseDown,
        }
    }

    /// The release type for a CG button number.
    #[inline]
    pub const fn mouse_up(button: u32) -> Self {
        match button {
            0 => EventType::LeftMouseUp,
            1 => EventType::RightMouseUp,
            _ => EventType::OtherMouseUp,
        }
    }

    /// The drag (move-while-held) type for a CG button number.
    #[inline]
    pub const fn mouse_dragged(button: u32) -> Self {
        match button {
            0 => EventType::LeftMouseDragged,
            1 => EventType::RightMouseDragged,
            _ => EventType::OtherMouseDragged,
        }
    }
}

/// `CGEventFlags`: device-independent modifier bits plus the device-dependent (left/right) bits
/// real hardware events carry.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Flags(pub u64);

impl Flags {
    pub const NONE: Flags = Flags(0);
    /// Caps Lock (`kCGEventFlagMaskAlphaShift`).
    pub const ALPHA_SHIFT: Flags = Flags(0x0001_0000);
    pub const SHIFT: Flags = Flags(0x0002_0000);
    pub const CONTROL: Flags = Flags(0x0004_0000);
    /// Option (`kCGEventFlagMaskAlternate`).
    pub const ALTERNATE: Flags = Flags(0x0008_0000);
    pub const COMMAND: Flags = Flags(0x0010_0000);
    /// Set by the system on arrow and keypad keys.
    pub const NUMERIC_PAD: Flags = Flags(0x0020_0000);
    pub const HELP: Flags = Flags(0x0040_0000);
    /// Fn (`kCGEventFlagMaskSecondaryFn`); also set by the system on arrows, F-keys and the
    /// navigation block.
    pub const SECONDARY_FN: Flags = Flags(0x0080_0000);
    pub const NON_COALESCED: Flags = Flags(0x0000_0100);
    /// **Not a CoreGraphics flag.** A marker on a [`KeyEvent`] saying "this key-down is an
    /// auto-repeat": the system sink sets `kCGKeyboardEventAutorepeat = 1` and never writes this
    /// bit into the event's flags (it lies outside every bit CoreGraphics defines).
    pub const AUTOREPEAT: Flags = Flags(1 << 63);

    /// Left Control (`NX_DEVICELCTLKEYMASK`).
    pub const DEVICE_LCTL: Flags = Flags(0x0000_0001);
    pub const DEVICE_LSHIFT: Flags = Flags(0x0000_0002);
    pub const DEVICE_RSHIFT: Flags = Flags(0x0000_0004);
    pub const DEVICE_LCMD: Flags = Flags(0x0000_0008);
    pub const DEVICE_RCMD: Flags = Flags(0x0000_0010);
    pub const DEVICE_LALT: Flags = Flags(0x0000_0020);
    pub const DEVICE_RALT: Flags = Flags(0x0000_0040);
    pub const DEVICE_RCTL: Flags = Flags(0x0000_2000);

    /// Every bit this crate computes itself. When building a real `CGEvent`, these bits are
    /// replaced by ours and all other bits CoreGraphics set (including Caps Lock state) are kept.
    pub const MANAGED: Flags = Flags(0x00FE_0000 | 0x0000_20FF);

    #[inline]
    pub const fn bits(self) -> u64 {
        self.0
    }

    #[inline]
    pub const fn contains(self, other: Flags) -> bool {
        self.0 & other.0 == other.0
    }

    #[inline]
    pub const fn union(self, other: Flags) -> Flags {
        Flags(self.0 | other.0)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl BitOr for Flags {
    type Output = Flags;
    #[inline]
    fn bitor(self, rhs: Flags) -> Flags {
        Flags(self.0 | rhs.0)
    }
}

impl BitOrAssign for Flags {
    #[inline]
    fn bitor_assign(&mut self, rhs: Flags) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for Flags {
    type Output = Flags;
    #[inline]
    fn bitand(self, rhs: Flags) -> Flags {
        Flags(self.0 & rhs.0)
    }
}

impl Not for Flags {
    type Output = Flags;
    #[inline]
    fn not(self) -> Flags {
        Flags(!self.0)
    }
}

impl fmt::Debug for Flags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const NAMES: [(Flags, &str); 10] = [
            (Flags::AUTOREPEAT, "autorepeat"),
            (Flags::ALPHA_SHIFT, "caps"),
            (Flags::SHIFT, "shift"),
            (Flags::CONTROL, "ctrl"),
            (Flags::ALTERNATE, "alt"),
            (Flags::COMMAND, "cmd"),
            (Flags::NUMERIC_PAD, "numpad"),
            (Flags::HELP, "help"),
            (Flags::SECONDARY_FN, "fn"),
            (Flags::NON_COALESCED, "noncoalesced"),
        ];
        write!(f, "Flags({:#x}", self.0)?;
        for (flag, name) in NAMES {
            if self.contains(flag) {
                write!(f, " {name}")?;
            }
        }
        f.write_str(")")
    }
}

/// The most UTF-16 code units one keyboard event can carry. CoreGraphics stores keyboard
/// Unicode payloads in a fixed 20-unit buffer for posted events; longer strings are truncated.
pub const MAX_UNICODE_UNITS: usize = 20;

/// An inline, allocation-free UTF-16 payload for a keyboard event (at most
/// [`MAX_UNICODE_UNITS`] units).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct UnicodeChunk {
    len: u8,
    buf: [u16; MAX_UNICODE_UNITS],
}

impl UnicodeChunk {
    pub const EMPTY: UnicodeChunk = UnicodeChunk { len: 0, buf: [0; MAX_UNICODE_UNITS] };

    /// Encode `s` as UTF-16. Returns `None` if it needs more than [`MAX_UNICODE_UNITS`] units.
    pub fn new(s: &str) -> Option<Self> {
        let mut chunk = Self::EMPTY;
        chunk.push_str(s).then_some(chunk)
    }

    /// Encode one character.
    pub fn from_char(c: char) -> Self {
        let mut chunk = Self::EMPTY;
        let n = c.encode_utf16(&mut chunk.buf).len();
        chunk.len = n as u8;
        chunk
    }

    /// The UTF-16 code units.
    #[inline]
    pub fn units(&self) -> &[u16] {
        &self.buf[..self.len as usize]
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Free units left.
    #[inline]
    pub fn remaining(&self) -> usize {
        MAX_UNICODE_UNITS - self.len as usize
    }

    /// Append `s` if it fits entirely; returns whether it was appended.
    pub fn push_str(&mut self, s: &str) -> bool {
        let need: usize = s.chars().map(char::len_utf16).sum();
        if need > self.remaining() {
            return false;
        }
        for c in s.chars() {
            let start = self.len as usize;
            let n = c.encode_utf16(&mut self.buf[start..]).len();
            self.len += n as u8;
        }
        true
    }

    /// Append ASCII bytes (each one UTF-16 unit) if they all fit; returns whether they were
    /// appended. Non-ASCII bytes are rejected.
    pub fn push_ascii(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > self.remaining() || !bytes.is_ascii() {
            return false;
        }
        let start = self.len as usize;
        for (dst, &b) in self.buf[start..start + bytes.len()].iter_mut().zip(bytes) {
            *dst = u16::from(b);
        }
        self.len += bytes.len() as u8;
        true
    }

    /// Append one character if it fits; returns whether it was appended.
    pub fn push_char(&mut self, c: char) -> bool {
        if c.len_utf16() > self.remaining() {
            return false;
        }
        let start = self.len as usize;
        let n = c.encode_utf16(&mut self.buf[start..]).len();
        self.len += n as u8;
        true
    }

    /// Decode back to a `String` (lossy only if constructed from invalid units, which the safe
    /// constructors never do).
    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(self.units())
    }
}

impl fmt::Debug for UnicodeChunk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UnicodeChunk({:?})", self.to_string_lossy())
    }
}

/// A mouse button, move or drag event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseEvent {
    pub kind: EventType,
    /// Global point (top-left origin, y down) — the same space `CGEventCreateMouseEvent` uses.
    pub at: Point,
    /// CG button number: 0 left, 1 right, 2 middle, 3+ extra buttons.
    pub button: u32,
    /// `kCGMouseEventClickState`: 1 single, 2 double, 3 triple. 0 for plain moves.
    pub click_state: i64,
    pub flags: Flags,
    /// Relative motion since the previous pointer position (`kCGMouseEventDeltaX/Y`), as a
    /// physical mouse reports it; read by pointer-lock apps and games. Zero for presses.
    pub delta: (f64, f64),
}

/// A key press, release, or modifier change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyEvent {
    /// `KeyDown`, `KeyUp`, or `FlagsChanged` (modifier keys).
    pub kind: EventType,
    /// macOS virtual keycode.
    pub keycode: u16,
    /// Pressed (`true`) or released.
    pub down: bool,
    pub flags: Flags,
    /// Text the event should insert, overriding the layout's translation of `keycode`.
    pub unicode: Option<UnicodeChunk>,
}

/// A momentum-free, pixel-unit scroll wheel event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollEvent {
    /// Where the event says the pointer is; `None` leaves CoreGraphics' default (the cursor).
    pub at: Option<Point>,
    /// `wheel1` in CG convention: positive scrolls content *up* (reveals what is above).
    pub wheel_y: i32,
    /// `wheel2` in CG convention: positive scrolls content *left* (reveals what is left).
    pub wheel_x: i32,
    pub flags: Flags,
}

/// A media / special key, delivered as an `NX_SYSDEFINED` event (subtype 8) the way the
/// hardware keyboard driver does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaEvent {
    /// `NX_KEYTYPE_*` code, see [`crate::keycode::nx`].
    pub key: u8,
    pub down: bool,
}

impl MediaEvent {
    /// The `data1` payload of the system-defined event: `(key << 16) | (state << 8)` where the
    /// state is `0xA` for down and `0xB` for up.
    #[inline]
    pub const fn data1(&self) -> i64 {
        ((self.key as i64) << 16) | ((if self.down { 0xA } else { 0xB }) << 8)
    }

    /// The modifier-flags word the system attaches (`0xA00` down, `0xB00` up).
    #[inline]
    pub const fn modifier_flags(&self) -> u64 {
        if self.down {
            0xA00
        } else {
            0xB00
        }
    }
}

/// One low-level input event, ready to be turned into a `CGEvent`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SynthEvent {
    Mouse(MouseEvent),
    Key(KeyEvent),
    Scroll(ScrollEvent),
    Media(MediaEvent),
}

impl SynthEvent {
    /// The Quartz event type this will become.
    pub fn event_type(&self) -> EventType {
        match self {
            SynthEvent::Mouse(m) => m.kind,
            SynthEvent::Key(k) => k.kind,
            SynthEvent::Scroll(_) => EventType::ScrollWheel,
            SynthEvent::Media(_) => EventType::SystemDefined,
        }
    }

    /// True for events that let go of something: mouse-up, key-up, a modifier or toggle
    /// release, a media-key release. Releases are never refused — not by cancellation, not by
    /// background-target checks — so held input can always be undone.
    pub fn is_release(&self) -> bool {
        match self {
            SynthEvent::Mouse(m) => {
                matches!(m.kind, EventType::LeftMouseUp | EventType::RightMouseUp | EventType::OtherMouseUp)
            }
            SynthEvent::Key(k) => !k.down,
            SynthEvent::Scroll(_) => false,
            SynthEvent::Media(m) => !m.down,
        }
    }

    /// The pointer location the event carries, if it is a mouse event or a located scroll.
    pub fn location(&self) -> Option<Point> {
        match self {
            SynthEvent::Mouse(m) => Some(m.at),
            SynthEvent::Scroll(s) => s.at,
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_types_match_cg_values() {
        assert_eq!(EventType::LeftMouseDown.raw(), 1);
        assert_eq!(EventType::MouseMoved.raw(), 5);
        assert_eq!(EventType::FlagsChanged.raw(), 12);
        assert_eq!(EventType::ScrollWheel.raw(), 22);
        assert_eq!(EventType::OtherMouseDragged.raw(), 27);
        assert_eq!(EventType::mouse_down(0), EventType::LeftMouseDown);
        assert_eq!(EventType::mouse_up(1), EventType::RightMouseUp);
        assert_eq!(EventType::mouse_dragged(2), EventType::OtherMouseDragged);
        assert_eq!(EventType::mouse_down(7), EventType::OtherMouseDown);
    }

    #[test]
    fn unicode_chunk_limits_and_surrogates() {
        let c = UnicodeChunk::new("héllo").unwrap();
        assert_eq!(c.len(), 5);
        assert_eq!(c.to_string_lossy(), "héllo");
        let emoji = UnicodeChunk::from_char('😀');
        assert_eq!(emoji.units().len(), 2);
        assert!(UnicodeChunk::new(&"a".repeat(20)).is_some());
        assert!(UnicodeChunk::new(&"a".repeat(21)).is_none());
        let mut c = UnicodeChunk::new(&"a".repeat(19)).unwrap();
        assert!(!c.push_char('😀'), "a surrogate pair must not be split");
        assert!(c.push_char('b'));
        assert_eq!(c.remaining(), 0);
    }

    #[test]
    fn media_payload() {
        let down = MediaEvent { key: 16, down: true };
        assert_eq!(down.data1(), (16 << 16) | (0xA << 8));
        assert_eq!(MediaEvent { key: 16, down: false }.data1() & 0xFF00, 0xB00);
        assert_eq!(down.modifier_flags(), 0xA00);
    }

    #[test]
    fn flags_ops() {
        let f = Flags::SHIFT | Flags::DEVICE_LSHIFT;
        assert!(f.contains(Flags::SHIFT));
        assert!(!f.contains(Flags::COMMAND));
        assert!(Flags::MANAGED.contains(Flags::SECONDARY_FN | Flags::DEVICE_RCTL | Flags::COMMAND));
        assert!(!Flags::MANAGED.contains(Flags::ALPHA_SHIFT));
        assert_eq!(format!("{f:?}"), "Flags(0x20002 shift)");
    }
}
