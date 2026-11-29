//! Stand-ins for non-macOS targets: everything compiles, nothing works.

use cu_core::{Error, Point, Result};

use crate::config::{PostOptions, PostTarget};
use crate::event::SynthEvent;
use crate::keycode::KeyStroke;
use crate::sink::EventSink;

fn unsupported() -> Error {
    Error::Unsupported("synthetic input is only implemented on macOS".into())
}

/// Always `false` off macOS.
pub fn has_post_access() -> bool {
    false
}

/// Always [`Error::Unsupported`] off macOS.
pub fn check_access() -> Result<()> {
    Err(unsupported())
}

/// Always `false` off macOS.
pub fn request_access() -> bool {
    false
}

/// Always 0 off macOS.
pub fn macos_major_version() -> u32 {
    0
}

/// See the macOS `CgSink`; on this platform it cannot be constructed.
#[derive(Debug)]
pub struct CgSink {
    _private: (),
}

impl CgSink {
    /// Always [`Error::Unsupported`] off macOS.
    pub fn new(_options: PostOptions) -> Result<Self> {
        Err(unsupported())
    }

    pub fn target(&self) -> PostTarget {
        PostTarget::Hid
    }

    pub fn set_target(&self, _target: PostTarget) {}

    pub fn invalidate_layout_cache(&self) {}

    pub fn set_window_target(&self, _target: Option<crate::background::WindowTarget>) {}

    pub fn window_target(&self) -> Option<crate::background::WindowTarget> {
        None
    }

    /// Always [`Error::Unsupported`] off macOS.
    pub fn set_pid_route(&self, _route: crate::background::PidRoute) -> Result<()> {
        Err(unsupported())
    }

    pub fn pid_route(&self) -> crate::background::PidRoute {
        crate::background::PidRoute::Public
    }

    pub fn last_route(&self) -> Option<crate::background::DeliveryRoute> {
        None
    }

    pub fn virtual_cursor(&self) -> Option<Point> {
        None
    }

    pub fn set_observer(&self, _observer: Option<std::sync::Arc<dyn crate::confirm::DeliveryObserver>>) {}

    pub fn last_ticket(&self) -> Option<crate::confirm::DeliveryTicket> {
        None
    }
}

impl EventSink for CgSink {
    fn post(&self, _event: &SynthEvent) -> Result<()> {
        Err(unsupported())
    }

    fn cursor_position(&self) -> Result<Point> {
        Err(unsupported())
    }

    fn layout_lookup(&self, _c: char) -> Option<KeyStroke> {
        None
    }

    fn check_access(&self) -> Result<()> {
        Err(unsupported())
    }
}

/// See the macOS `SystemPasteboard`; on this platform every operation is unsupported.
#[derive(Debug)]
pub struct SystemPasteboard {
    _private: (),
}

impl SystemPasteboard {
    pub fn general() -> Self {
        Self { _private: () }
    }

    pub fn unique() -> Self {
        Self { _private: () }
    }
}

impl crate::pasteboard::Pasteboard for SystemPasteboard {
    fn save(&self) -> Result<crate::pasteboard::PasteboardContents> {
        Err(unsupported())
    }
    fn write_text(&self, _text: &str) -> Result<i64> {
        Err(unsupported())
    }
    fn restore(&self, _contents: &crate::pasteboard::PasteboardContents) -> Result<i64> {
        Err(unsupported())
    }
    fn change_count(&self) -> i64 {
        0
    }
}
