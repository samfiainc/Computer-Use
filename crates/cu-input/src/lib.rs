//! Synthetic mouse and keyboard input for macOS via Quartz Event Services (`CGEvent`), and for
//! Windows via `SendInput` / posted window messages (see [Windows](#windows)).
//!
//! [`SystemInput`] implements [`cu_core::InputDriver`]:
//!
//! ```no_run
//! use cu_core::{InputDriver, Point};
//! let input = cu_input::SystemInput::new()?; // fails cleanly off macOS and Windows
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
//! * **Keypad and held keys**: `kp_*` names via [`keycode::parse_key`] /
//!   [`keycode::parse_chord`]; [`Driver::hold_key`] with auto-repeat.
//! * **Text**: Unicode payload events in grapheme-safe chunks of up to 20 UTF-16 units with an
//!   ASCII fast path (see [`text`]); optional layout keycodes; optional paste strategy with
//!   clipboard save/restore ([`TextStrategy::Paste`], [`pasteboard`]); per-app quirks
//!   ([`quirks`]).
//! * **Background delivery** to one app window without moving the cursor or activating the app
//!   ([`SystemInput::for_window`], [`background`]); the private SkyLight route behind the
//!   `skylight` feature.
//! * **Delivery confirmation**: a ticket per posted event for an optional observer fed by the
//!   caller's own listen-only tap ([`confirm`]).
//! * **Safety**: operations are transactional (release-on-error and release-on-panic), held
//!   inputs are tracked ([`Driver::held`]), [`Driver::release_all`] cancels in-flight work from
//!   any thread, everything is released on drop, and missing permission yields
//!   [`cu_core::Error::PermissionDenied`].
//! * **Speed**: zero delays by default except a 2 ms gap between text events; no allocation on
//!   the per-event path; a single reusable event source.

//!
//! # Windows
//!
//! The same [`Driver`] plans the same events; on Windows the sink (still named [`CgSink`], so
//! `SystemInput` is one type everywhere) translates them with [`win::translate`]:
//!
//! * **Coordinates**: global logical points, converted per monitor DPI to physical pixels and
//!   then to `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` coordinates ([`win::coords`]).
//!   The process is made per-monitor DPI aware (V2) on first use.
//! * **Keys**: virtual key + scan code + extended flag ([`win::keys`]). **`cmd` is Ctrl**, so
//!   `"cmd+s"` saves on both systems; `alt`/`option` is Alt; `ctrl` is Ctrl; the Windows key
//!   is [`win::keys::windows_key`] (`keycode::parse_key("win_key")`). Native virtual keys pass
//!   through as [`win::keys::win_vk_key`].
//! * **Text**: `KEYEVENTF_UNICODE` records, one `SendInput` batch per chunk of up to 20 UTF-16
//!   units, CR/LF as Enter and Tab as Tab; paste uses the clipboard (`CF_UNICODETEXT`, saved
//!   and restored, hidden from clipboard history) with Ctrl+V.
//! * **Scroll**: `MOUSEEVENTF_WHEEL` / `HWHEEL`, 120 units per 100 points by default.
//! * **Background** delivery ([`SystemInput::for_window`], window id = `HWND`) posts window
//!   messages instead ([`win::post`]); the cursor and focus stay put.
//! * **Blocked input** is reported, not swallowed: a locked or secure desktop is
//!   [`cu_core::Error::Blocked`]; an elevated foreground app while this process is not
//!   (UIPI) is [`cu_core::Error::PermissionDenied`]. `user_input_state()` (Windows only) reads the user's
//!   real cursor, modifiers and buttons.

pub mod background;
pub mod config;
pub mod confirm;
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
pub mod win;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "macos", windows)))]
mod unsupported;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod winsys;

pub use background::{DeliveryRoute, PidRoute, WindowTarget};
pub use config::{
    InputConfig, KeyRepeat, PasteOptions, PasteRestore, PostOptions, PostTarget, SourceState, TextOptions,
    TextStrategy, Timing,
};
pub use confirm::{ConfirmationTracker, DeliveryObserver, DeliveryTicket};
pub use driver::{Driver, HeldInputs};
pub use event::{EventType, Flags, SynthEvent};
pub use motion::{EasedMotion, Motion};
pub use sink::{EventSink, NullSink, RecordingSink, Step};
pub use text::{NewlineMode, TabMode};

/// The private SkyLight route (macOS, cargo feature `skylight`). See the module docs before
/// enabling it.
#[cfg(all(target_os = "macos", feature = "skylight"))]
pub use macos::skylight;
#[cfg(target_os = "macos")]
pub use macos::{
    check_access, has_post_access, macos_major_version, request_access, CgSink, SystemPasteboard,
    FIELD_WINDOW_NUMBER, SYNTHETIC_USER_DATA,
};
#[cfg(not(any(target_os = "macos", windows)))]
pub use unsupported::{
    check_access, has_post_access, macos_major_version, request_access, CgSink, SystemPasteboard,
};
#[cfg(windows)]
pub use winsys::{
    check_access, ensure_dpi_awareness, has_post_access, input_desktop_is_default, logical_to_physical,
    macos_major_version, physical_to_logical, process_integrity, request_access, screen_map,
    user_input_state, CgSink, SystemPasteboard, UserInputState, SYNTHETIC_USER_DATA,
};
#[cfg(target_os = "macos")]
pub use {objc2_core_foundation, objc2_core_graphics};

/// The platform's real input driver.
pub type SystemInput = Driver<CgSink>;

impl Driver<CgSink> {
    /// Real input with default options: HID-level posting, HID system event source, default
    /// timing, instant motion. Returns [`cu_core::Error::Unsupported`] off macOS and Windows.
    /// Permission (macOS) / desktop and UIPI access (Windows) is checked per operation, not
    /// here.
    pub fn new() -> cu_core::Result<Self> {
        Self::with_options(PostOptions::default(), InputConfig::default())
    }

    /// Background input for one app window: per-process delivery (the user's cursor does not
    /// move and the app is not activated), a private event-source state table (held synthetic
    /// modifiers never mix with the user's), points outside the window refused. See
    /// [`background`] for what this can and cannot do; it is unverified on real apps by this
    /// crate's own tests, which never post events.
    pub fn for_window(target: WindowTarget, config: InputConfig) -> cu_core::Result<Self> {
        let options = PostOptions { target: PostTarget::Pid(target.pid), source: SourceState::Private };
        let driver = Self::with_options(options, config)?;
        driver.sink().set_window_target(Some(target));
        Ok(driver)
    }

    /// Release everything held, then switch to a new background target (or `None` to go back
    /// to HID-level posting). Releasing first matters: a release always goes to the *current*
    /// target, so switching with a key held would strand it in the old app.
    pub fn retarget(&self, target: Option<WindowTarget>) -> cu_core::Result<()> {
        let released = self.release_all();
        match target {
            Some(t) => self.sink().set_window_target(Some(t)),
            None => {
                self.sink().set_window_target(None);
                self.sink().set_target(PostTarget::Hid);
            }
        }
        released
    }

    /// Real input with explicit options. Paste-based typing uses the general pasteboard.
    pub fn with_options(options: PostOptions, config: InputConfig) -> cu_core::Result<Self> {
        let driver = Driver::with_sink(CgSink::new(options)?, config);
        driver.set_pasteboard(Some(std::sync::Arc::new(SystemPasteboard::general())));
        Ok(driver)
    }
}
