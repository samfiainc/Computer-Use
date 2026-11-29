//! Driver configuration: where events go, timing, motion, text and scroll behaviour.

use std::time::Duration;

use cu_core::Pid;

use crate::event::MAX_UNICODE_UNITS;
use crate::motion::Motion;
use crate::text::{NewlineMode, TabMode};

/// Where posted events enter the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PostTarget {
    /// `kCGHIDEventTap`: as if from the hardware. Goes through every event tap and reaches
    /// whatever is under the cursor / has focus. The most faithful choice.
    #[default]
    Hid,
    /// `kCGSessionEventTap`: enters at the login-session level, after HID-level taps.
    Session,
    /// `kCGAnnotatedSessionEventTap`: after session taps, already annotated with a target.
    AnnotatedSession,
    /// `CGEventPostToPid`: deliver straight to one process, even in the background and without
    /// moving focus. Keyboard input works well; many apps ignore mouse events delivered this
    /// way, and the real cursor does not move.
    Pid(Pid),
}

/// Which event-source state table synthetic events are attributed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SourceState {
    /// `kCGEventSourceStateHIDSystemState`: share state with the hardware, like a real device.
    #[default]
    HidSystem,
    /// `kCGEventSourceStateCombinedSessionState`.
    CombinedSession,
    /// `kCGEventSourceStatePrivate`: an isolated state table; held keys here do not leak into
    /// the user's modifier state.
    Private,
}

/// Delays inserted between events. Every default is zero except [`Timing::type_delay`]:
/// Quartz queues events in order and the events carry their own click state, location and
/// flags, so Cocoa apps need no gaps. Raise these only for apps that poll state or debounce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// Between moving to a click/drag target and pressing.
    pub settle: Duration,
    /// Between mouse-down and mouse-up of a click.
    pub click_hold: Duration,
    /// Between the clicks of a double/triple click (must stay under the system double-click
    /// interval, ~0.5 s by default, or they become separate single clicks).
    pub inter_click: Duration,
    /// Between key-down and key-up of a chord.
    pub key_hold: Duration,
    /// After each modifier press/release in a chord.
    pub modifier_delay: Duration,
    /// Between consecutive text events in `type_text`. Defaults to 2 ms: back-to-back Unicode
    /// events are accepted by Cocoa apps, but some (notably Chromium/Electron renderers and
    /// remote-desktop clients) can drop or reorder bursts with no gap at all.
    pub type_delay: Duration,
    /// Between chunks of a large scroll.
    pub scroll_delay: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            settle: Duration::ZERO,
            click_hold: Duration::ZERO,
            inter_click: Duration::ZERO,
            key_hold: Duration::ZERO,
            modifier_delay: Duration::ZERO,
            type_delay: Duration::from_millis(2),
            scroll_delay: Duration::ZERO,
        }
    }
}

impl Timing {
    /// No delays at all, including between text events.
    pub const ZERO: Timing = Timing {
        settle: Duration::ZERO,
        click_hold: Duration::ZERO,
        inter_click: Duration::ZERO,
        key_hold: Duration::ZERO,
        modifier_delay: Duration::ZERO,
        type_delay: Duration::ZERO,
        scroll_delay: Duration::ZERO,
    };

    /// Gentle human-ish pacing for picky apps: short holds and settles.
    pub const RELAXED: Timing = Timing {
        settle: Duration::from_millis(15),
        click_hold: Duration::from_millis(30),
        inter_click: Duration::from_millis(60),
        key_hold: Duration::from_millis(20),
        modifier_delay: Duration::from_millis(10),
        type_delay: Duration::from_millis(8),
        scroll_delay: Duration::from_millis(8),
    };
}

/// Auto-repeat schedule for [`Driver::hold_key`](crate::Driver::hold_key): the first repeat
/// after `initial_delay`, then one every `interval`. Match the user's System Settings >
/// Keyboard values if an app's behaviour depends on the exact rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyRepeat {
    pub initial_delay: Duration,
    /// Zero disables repeating.
    pub interval: Duration,
}

impl Default for KeyRepeat {
    /// 400 ms, then every 40 ms — within the range of macOS's keyboard repeat settings.
    fn default() -> Self {
        Self { initial_delay: Duration::from_millis(400), interval: Duration::from_millis(40) }
    }
}

/// How `type_text` turns text into events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextOptions {
    /// UTF-16 units per event, `1..=20`. Chunks only break between grapheme clusters.
    pub chunk_units: usize,
    pub newline: NewlineMode,
    pub tab: TabMode,
    /// Compatibility mode for apps that ignore Unicode payloads and translate keycodes
    /// themselves (some games, VMs, Java and remote-desktop apps): send one cluster per event,
    /// and when the current layout can produce it, use that key's real keycode and modifier
    /// flags. Slower; off by default.
    pub layout_keycodes: bool,
    /// Keys (default) or paste for long text.
    pub strategy: TextStrategy,
}

impl Default for TextOptions {
    fn default() -> Self {
        Self {
            chunk_units: MAX_UNICODE_UNITS,
            newline: NewlineMode::Return,
            tab: TabMode::Key,
            layout_keycodes: false,
            strategy: TextStrategy::Keys,
        }
    }
}

/// How `type_text` delivers text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextStrategy {
    /// Keyboard events: Unicode payloads, or layout keycodes per
    /// [`TextOptions::layout_keycodes`].
    #[default]
    Keys,
    /// Paste text of at least [`PasteOptions::min_chars`] characters through the pasteboard
    /// with Cmd+V, saving and restoring the user's clipboard (see [`crate::pasteboard`]).
    /// Shorter text, a driver without a pasteboard, and a restore that could prompt (with
    /// [`PasteRestore::IfSilent`]) all fall back to keys. Newlines and tabs are pasted as text,
    /// regardless of [`TextOptions::newline`] / [`TextOptions::tab`].
    Paste(PasteOptions),
}

/// Options for [`TextStrategy::Paste`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasteOptions {
    /// Paste only text with at least this many characters; type shorter text.
    pub min_chars: usize,
    pub restore: PasteRestore,
    /// How long to leave the text on the pasteboard after Cmd+V before restoring. The target
    /// reads it asynchronously; restore too early and it pastes the *old* clipboard. 250 ms by
    /// default; raise it for slow or busy apps.
    pub restore_delay: Duration,
}

impl Default for PasteOptions {
    fn default() -> Self {
        Self { min_chars: 64, restore: PasteRestore::IfSilent, restore_delay: Duration::from_millis(250) }
    }
}

/// Whether paste-based typing saves and restores the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PasteRestore {
    /// Save and restore, but only when reading the pasteboard cannot show a privacy prompt;
    /// otherwise type with keys instead.
    #[default]
    IfSilent,
    /// Always save and restore, even if reading may prompt the user.
    Always,
    /// Do not save or restore: the pasted text stays on the clipboard.
    Never,
}

/// Everything configurable about a [`Driver`](crate::Driver).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct InputConfig {
    pub timing: Timing,
    pub motion: Motion,
    pub text: TextOptions,
    /// Split scrolls into events of at most this many pixels per axis (`None` = one event).
    /// Deltas are always pixel-precise and momentum-free.
    pub scroll_chunk_px: Option<u32>,
    /// Also press and release real modifier keys around clicks with modifiers, for apps that
    /// read the global modifier state instead of the click event's flags.
    pub click_modifier_keys: bool,
}

/// How the system sink creates and delivers events (fixed at construction except the target,
/// which [`CgSink::set_target`](crate::CgSink::set_target) can change later).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PostOptions {
    pub target: PostTarget,
    pub source: SourceState,
}
