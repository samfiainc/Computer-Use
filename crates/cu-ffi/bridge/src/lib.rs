//! JSON-in / JSON-out glue shared by the C, Python and Node bindings.
//!
//! Each binding used to convert options and results by hand, three times. The operations the
//! toolkit gained after the bindings were first written — settle, act-and-settle, wait-for
//! conditions, the stateful observer, a one-call step, set-of-marks annotation, frame diffs,
//! canonical mock events and daemon events — are implemented here once, over
//! [`cu_core::Backend`], taking options as [`serde_json::Value`] and returning reports as
//! `Value`, so every language exposes the same vocabulary and the conformance vectors under
//! `crates/cu-ffi/conformance/` can be asserted byte for byte.
//!
//! Conventions:
//!
//! * Options are JSON objects; `null` means "all defaults". Unknown keys, wrong types and
//!   non-finite numbers are [`Error::InvalidArgument`] — a typo never silently does nothing.
//! * Durations are milliseconds (`*_ms`), rectangles are `{x, y, width, height}` in global
//!   points unless a key says pixels.
//! * A fired [`Cancel`] always surfaces as [`Error::Cancelled`], whatever was running.
//! * Nothing here panics on hostile input; sizes and nesting are bounded by the callers'
//!   JSON parsers and by explicit checks.

mod observer;
mod options;
mod pixels;
mod step;
mod wait;

#[cfg(any(unix, windows))]
mod events;

use cu_core::mock::InputEvent;
use cu_core::{Error, Result};
use serde_json::Value;

#[cfg(any(unix, windows))]
pub use events::{notification_json, subscribe_request, EventStream};
pub use observer::{render_options, Observer, Turn};
pub use options::merge_options;
pub use pixels::{annotate, annotate_observation, content_hash_hex, diff_frames, frames_equal};
pub use step::{step, StepOutput};
pub use wait::{act_and_settle, settle, wait_for, Settled};

/// Version of the JSON vocabulary in this crate and of the conformance vectors that pin it.
/// Bumped when an existing key or result changes meaning; additions keep the number.
pub const BRIDGE_VERSION: u32 = 1;

/// A cancellation token: create one, hand it to a blocking call, and fire it from another
/// thread (an `AbortSignal` listener, a Ctrl-C handler, a `cu_cancel_t`). Cloning shares the
/// flag. Firing is sticky and wakes the blocked call at once.
#[derive(Debug, Clone, Default)]
pub struct Cancel {
    signal: cu_wait::AbortSignal,
}

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancel every call running under this token. The first reason given wins and ends up in
    /// the error message.
    pub fn cancel(&self, reason: &str) {
        self.signal.abort_with(if reason.is_empty() { "cancelled" } else { reason });
    }

    pub fn is_cancelled(&self) -> bool {
        self.signal.is_aborted()
    }

    /// `Err(Error::Cancelled)` once fired.
    pub fn check(&self) -> Result<()> {
        self.signal.check()
    }

    pub(crate) fn signal(&self) -> cu_wait::AbortSignal {
        self.signal.clone()
    }
}

/// Mock input events in their canonical shape: exactly `serde_json::to_value` of
/// [`cu_core::mock::InputEvent`], e.g. `{"event":"mouse_move","data":{"x":1.0,"y":2.0}}`.
/// This is the shape the conformance vectors compare across languages; the older per-binding
/// event shapes stay as published.
pub fn canonical_events(events: &[InputEvent]) -> Value {
    serde_json::to_value(events).unwrap_or(Value::Array(Vec::new()))
}

pub(crate) fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidArgument(message.into())
}

pub(crate) fn to_value<T: serde::Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(|e| Error::other(format!("JSON encoding: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_core::{Action, Point};

    #[test]
    fn canonical_events_are_the_core_serde_shape() {
        let mock = MockComputer::new();
        mock.backend().perform(&Action::click(Point::new(3.0, 4.0))).unwrap();
        let events = canonical_events(&mock.events());
        let first = &events[0];
        assert_eq!(first["event"], "mouse_move");
        assert_eq!(first["data"]["x"], 3.0);
        assert!(events.as_array().unwrap().iter().all(|e| e.get("event").is_some()));
    }

    #[test]
    fn cancel_is_sticky_and_keeps_the_first_reason() {
        let cancel = Cancel::new();
        assert!(cancel.check().is_ok());
        cancel.cancel("user pressed stop");
        cancel.cancel("later");
        assert!(cancel.is_cancelled());
        let message = cancel.check().unwrap_err().to_string();
        assert!(message.contains("user pressed stop"), "{message}");
        assert!(cancel.clone().is_cancelled());
    }
}
