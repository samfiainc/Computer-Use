//! Synthetic mouse and keyboard input for macOS via Quartz Event Services (`CGEvent`).
//!
//! [`SystemInput`] implements [`cu_core::InputDriver`]:
//!
//! ```no_run
//! use cu_core::{InputDriver, Point};
//! let input = cu_input::SystemInput::new()?; // fails cleanly off macOS
//! input.click(Point::new(200.0, 150.0), Default::default(), 2, Default::default())?;
//! input.key_chord("cmd+shift+t".parse()?)?;
//! input.type_text("hello 👋\n")?;
//! # Ok::<(), cu_core::Error>(())
//! ```
//!
//! # Design
//!
//! Planning and delivery are separate. [`Driver`] turns requests into plain-data
//! [`SynthEvent`]s — exact event types, click states, flags, keycodes, Unicode payloads and
//! pixel scroll deltas — and hands them to an [`EventSink`]. [`CgSink`] builds and posts real
//! `CGEvent`s; [`RecordingSink`] captures them, which is how this crate is tested without
//! ever touching the real machine.
//!
//! * **Coordinates** are global points, origin top-left of the main display, y down — the
//!   native Quartz event space, so no conversion happens.
//! * **Mouse**: correct down/up/drag event types for left, right, middle and extra buttons;
//!   `kCGMouseEventClickState` for double/triple clicks; moves while a button is held are sent
//!   as drags; modifiers ride on the event flags (optionally also as real key presses).
//! * **Scroll**: pixel-unit, momentum-free wheel events, sign convention per
//!   [`cu_core::Action::Scroll`] (see [`scroll`]), sub-pixel carry-over and optional chunking.
//! * **Keys**: complete [`cu_core::Key`] → virtual keycode table (see [`keycode`]), media keys
//!   as `NX_SYSDEFINED` events, chords as real modifier-key sequences with left/right device
//!   flags, `Key::Char` resolved against the *current* layout (cached, auto-invalidated) with a
//!   Unicode fallback.
//! * **Text**: Unicode payload events in grapheme-safe chunks of up to 20 UTF-16 units
//!   (see [`text`]).
//! * **Safety**: operations are transactional (release-on-error), held inputs are tracked
//!   ([`Driver::held`], [`Driver::release_all`]) and released on drop, and missing permission
//!   yields [`cu_core::Error::PermissionDenied`].
//! * **Speed**: zero delays by default except a 2 ms gap between text events; no allocation on
//!   the per-event path; a single reusable event source.

pub mod config;
mod driver;
pub mod event;
pub mod keycode;
pub mod layout;
pub mod motion;
pub mod pasteboard;
pub mod quirks;
pub mod scroll;
pub mod sink;
pub mod text;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(target_os = "macos"))]
mod unsupported;

pub use config::{
    InputConfig, KeyRepeat, PasteOptions, PasteRestore, PostOptions, PostTarget, SourceState, TextOptions,
    TextStrategy, Timing,
};
pub use driver::{Driver, HeldInputs};
pub use event::{EventType, Flags, SynthEvent};
pub use motion::{EasedMotion, Motion};
pub use sink::{EventSink, NullSink, RecordingSink, Step};
pub use text::{NewlineMode, TabMode};

#[cfg(target_os = "macos")]
pub use macos::{
    check_access, has_post_access, request_access, CgSink, SystemPasteboard, SYNTHETIC_USER_DATA,
};
#[cfg(not(target_os = "macos"))]
pub use unsupported::{check_access, has_post_access, request_access, CgSink, SystemPasteboard};
#[cfg(target_os = "macos")]
pub use {objc2_core_foundation, objc2_core_graphics};

/// The platform's real input driver.
pub type SystemInput = Driver<CgSink>;

impl Driver<CgSink> {
    /// Real input with default options: HID-level posting, HID system event source, default
    /// timing, instant motion. Returns [`cu_core::Error::Unsupported`] off macOS. Permission
    /// is checked per operation, not here.
    pub fn new() -> cu_core::Result<Self> {
        Self::with_options(PostOptions::default(), InputConfig::default())
    }

    /// Real input with explicit options. Paste-based typing uses the general pasteboard.
    pub fn with_options(options: PostOptions, config: InputConfig) -> cu_core::Result<Self> {
        let driver = Driver::with_sink(CgSink::new(options)?, config);
        driver.set_pasteboard(Some(std::sync::Arc::new(SystemPasteboard::general())));
        Ok(driver)
    }
}
