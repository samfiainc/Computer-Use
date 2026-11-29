//! The real sink: builds `CGEvent`s from [`SynthEvent`]s and posts them.

mod ffi;
mod layout;
mod pasteboard;

pub use pasteboard::SystemPasteboard;

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use cu_core::{Error, Permission, Point, Result};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGMouseButton, CGScrollEventUnit,
};
use objc2_foundation::NSPoint;

use crate::config::{PostOptions, PostTarget, SourceState};
use crate::event::{Flags, MediaEvent, SynthEvent};
use crate::keycode::KeyStroke;
use crate::sink::EventSink;

/// Value stamped into `kCGEventSourceUserData` on every event this crate creates, so event
/// taps (recorders, safety layers) can tell our synthetic input from the user's. ASCII
/// `"CU-INPUT"`.
pub const SYNTHETIC_USER_DATA: i64 = 0x4355_2D49_4E50_5554;

/// How long a positive permission check is trusted before asking the system again.
const ACCESS_TTL: Duration = Duration::from_secs(2);

/// An owned `CGEventSource`.
struct Source(CFRetained<CGEventSource>);

// SAFETY: CGEventSource is an immutable-after-setup CF object; we configure it once in
// `CgSink::new` and afterwards only pass it to CGEventCreate* functions, which are documented
// thread-safe (Quartz Event Services may be used from any thread).
unsafe impl Send for Source {}
// SAFETY: as above — shared access is read-only.
unsafe impl Sync for Source {}

/// Whether this process may post synthetic events (`CGPreflightPostEventAccess`, or the
/// Accessibility permission via `AXIsProcessTrusted`). Never prompts.
pub fn has_post_access() -> bool {
    // SAFETY: plain C calls with no arguments.
    objc2_core_graphics::CGPreflightPostEventAccess() || unsafe { ffi::AXIsProcessTrusted() }
}

/// `Ok` if events can be posted, else [`Error::PermissionDenied`]. Never prompts.
pub fn check_access() -> Result<()> {
    if has_post_access() {
        Ok(())
    } else {
        Err(Error::PermissionDenied(Permission::Accessibility))
    }
}

/// Ask macOS to grant event-posting access, showing the system prompt if needed. Returns
/// whether access is granted now. Call this only in response to a user action — never in a
/// loop or from tests.
pub fn request_access() -> bool {
    objc2_core_graphics::CGRequestPostEventAccess()
}

/// Builds `CGEvent`s from a reusable event source and posts them to the configured target.
pub struct CgSink {
    source: Source,
    /// Encoded [`PostTarget`]: `-1` HID, `-2` session, `-3` annotated session, `>= 0` a pid.
    target: AtomicI64,
    layout: layout::SystemLayout,
    access_ok_at: Mutex<Option<Instant>>,
}

impl std::fmt::Debug for CgSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CgSink").field("target", &self.target()).finish_non_exhaustive()
    }
}

fn encode_target(t: PostTarget) -> i64 {
    match t {
        PostTarget::Hid => -1,
        PostTarget::Session => -2,
        PostTarget::AnnotatedSession => -3,
        PostTarget::Pid(pid) => i64::from(pid.max(0)),
    }
}

fn decode_target(v: i64) -> PostTarget {
    match v {
        -2 => PostTarget::Session,
        -3 => PostTarget::AnnotatedSession,
        v if v >= 0 => PostTarget::Pid(v as i32),
        _ => PostTarget::Hid,
    }
}

impl CgSink {
    /// Create the event source. Does not check permissions and posts nothing.
    pub fn new(options: PostOptions) -> Result<Self> {
        let state = match options.source {
            SourceState::HidSystem => CGEventSourceStateID::HIDSystemState,
            SourceState::CombinedSession => CGEventSourceStateID::CombinedSessionState,
            SourceState::Private => CGEventSourceStateID::Private,
        };
        let source =
            CGEventSource::new(state).ok_or_else(|| Error::platform(0, "CGEventSourceCreate failed"))?;
        CGEventSource::set_user_data(Some(&source), SYNTHETIC_USER_DATA);
        // Don't freeze the user's real mouse/keyboard for 250 ms after each synthetic event.
        CGEventSource::set_local_events_suppression_interval(Some(&source), 0.0);
        Ok(Self {
            source: Source(source),
            target: AtomicI64::new(encode_target(options.target)),
            layout: layout::SystemLayout::default(),
            access_ok_at: Mutex::new(None),
        })
    }

    /// Where events are posted.
    pub fn target(&self) -> PostTarget {
        decode_target(self.target.load(Ordering::Relaxed))
    }

    /// Change where events are posted, e.g. to a background app's pid.
    pub fn set_target(&self, target: PostTarget) {
        self.target.store(encode_target(target), Ordering::Relaxed);
    }

    /// Forget the cached keyboard-layout map (it also refreshes itself on layout change).
    pub fn invalidate_layout_cache(&self) {
        self.layout.invalidate();
    }

    /// Build the `CGEvent` for `event` without posting it.
    pub fn construct(&self, event: &SynthEvent) -> Result<CFRetained<CGEvent>> {
        let src = Some(&*self.source.0);
        let fail = |what: &str| Error::platform(0, format!("{what} returned NULL"));
        let (cg, flags) = match event {
            SynthEvent::Mouse(m) => {
                let e = CGEvent::new_mouse_event(
                    src,
                    CGEventType(m.kind.raw()),
                    CGPoint { x: m.at.x, y: m.at.y },
                    CGMouseButton(m.button),
                )
                .ok_or_else(|| fail("CGEventCreateMouseEvent"))?;
                CGEvent::set_integer_value_field(Some(&e), CGEventField::MouseEventClickState, m.click_state);
                CGEvent::set_integer_value_field(
                    Some(&e),
                    CGEventField::MouseEventButtonNumber,
                    i64::from(m.button),
                );
                if m.delta != (0.0, 0.0) {
                    CGEvent::set_double_value_field(Some(&e), CGEventField::MouseEventDeltaX, m.delta.0);
                    CGEvent::set_double_value_field(Some(&e), CGEventField::MouseEventDeltaY, m.delta.1);
                }
                (e, m.flags)
            }
            SynthEvent::Key(k) => {
                let e = CGEvent::new_keyboard_event(src, k.keycode, k.down)
                    .ok_or_else(|| fail("CGEventCreateKeyboardEvent"))?;
                if CGEvent::r#type(Some(&e)).0 != k.kind.raw() {
                    CGEvent::set_type(Some(&e), CGEventType(k.kind.raw()));
                }
                if k.flags.contains(Flags::AUTOREPEAT) {
                    CGEvent::set_integer_value_field(Some(&e), CGEventField::KeyboardEventAutorepeat, 1);
                }
                if let Some(text) = &k.unicode {
                    let units = text.units();
                    // SAFETY: `units` is a valid UTF-16 buffer of the given length.
                    unsafe {
                        CGEvent::keyboard_set_unicode_string(Some(&e), units.len() as _, units.as_ptr())
                    };
                }
                (e, k.flags)
            }
            SynthEvent::Scroll(s) => {
                let e = CGEvent::new_scroll_wheel_event2(
                    src,
                    CGScrollEventUnit::Pixel,
                    2,
                    s.wheel_y,
                    s.wheel_x,
                    0,
                )
                .ok_or_else(|| fail("CGEventCreateScrollWheelEvent2"))?;
                if let Some(p) = s.at {
                    CGEvent::set_location(Some(&e), CGPoint { x: p.x, y: p.y });
                }
                (e, s.flags)
            }
            SynthEvent::Media(m) => return self.media_event(m),
        };
        let current = CGEvent::flags(Some(&cg)).0;
        let ours = flags.0 & !Flags::AUTOREPEAT.0;
        CGEvent::set_flags(Some(&cg), CGEventFlags((current & !Flags::MANAGED.0) | ours));
        Ok(cg)
    }

    /// Media keys are `NX_SYSDEFINED` events, which only AppKit can construct.
    fn media_event(&self, m: &MediaEvent) -> Result<CFRetained<CGEvent>> {
        let ns = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
            NSEventType::SystemDefined,
            NSPoint::new(0.0, 0.0),
            NSEventModifierFlags(m.modifier_flags() as usize),
            0.0,
            0,
            None,
            8, // NX_SUBTYPE_AUX_CONTROL_BUTTONS
            m.data1() as isize,
            -1,
        )
        .ok_or_else(|| Error::platform(0, "NSEvent otherEventWithType returned nil"))?;
        let cg = ns.CGEvent().ok_or_else(|| Error::platform(0, "NSEvent.CGEvent returned nil"))?;
        let owned = CGEvent::new_copy(Some(&cg))
            .ok_or_else(|| Error::platform(0, "CGEventCreateCopy returned NULL"))?;
        CGEvent::set_source(Some(&owned), Some(&self.source.0));
        Ok(owned)
    }
}

impl EventSink for CgSink {
    fn post(&self, event: &SynthEvent) -> Result<()> {
        let cg = self.construct(event)?;
        match self.target() {
            PostTarget::Hid => CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&cg)),
            PostTarget::Session => CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&cg)),
            PostTarget::AnnotatedSession => {
                CGEvent::post(CGEventTapLocation::AnnotatedSessionEventTap, Some(&cg))
            }
            PostTarget::Pid(pid) => CGEvent::post_to_pid(pid, Some(&cg)),
        }
        Ok(())
    }

    fn cursor_position(&self) -> Result<Point> {
        let e = CGEvent::new(None).ok_or_else(|| Error::platform(0, "CGEventCreate returned NULL"))?;
        let p = CGEvent::location(Some(&e));
        Ok(Point::new(p.x, p.y))
    }

    fn layout_lookup(&self, c: char) -> Option<KeyStroke> {
        self.layout.lookup(c)
    }

    fn check_access(&self) -> Result<()> {
        let mut ok_at = self.access_ok_at.lock().unwrap_or_else(|e| e.into_inner());
        if ok_at.is_some_and(|t| t.elapsed() < ACCESS_TTL) {
            return Ok(());
        }
        let result = check_access();
        *ok_at = result.is_ok().then(Instant::now);
        result
    }
}

#[cfg(test)]
mod tests;
