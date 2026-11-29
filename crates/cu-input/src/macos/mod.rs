//! The real sink: builds `CGEvent`s from [`SynthEvent`]s and posts them.

mod ffi;
mod layout;
mod pasteboard;
#[cfg(feature = "skylight")]
pub mod skylight;

pub use pasteboard::SystemPasteboard;

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

use cu_core::{Error, Permission, Point, Result};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGMouseButton, CGScrollEventUnit,
};
use objc2_foundation::NSPoint;

use crate::background::{self, DeliveryRoute, PidDelivery, PidRoute, WindowTarget};
use crate::config::{PostOptions, PostTarget, SourceState};
use crate::confirm::{DeliveryObserver, DeliveryTicket};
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
    // SAFETY: plain C call with no arguments; never prompts.
    objc2_core_graphics::CGPreflightPostEventAccess() || unsafe { ffi::AXIsProcessTrusted() } != 0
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
///
/// With a [`PostTarget::Pid`] target, events go to that process in the background (see
/// [`crate::background`]): optionally to one window ([`CgSink::set_window_target`]), through
/// the public or SkyLight route ([`CgSink::set_pid_route`]), with a virtual cursor.
pub struct CgSink {
    source: Source,
    /// Encoded [`PostTarget`]: `-1` HID, `-2` session, `-3` annotated session, `>= 0` a pid.
    target: AtomicI64,
    layout: layout::SystemLayout,
    access_ok_at: Mutex<Option<Instant>>,
    bg: Mutex<Background>,
    /// Encoded [`DeliveryRoute`] of the last post (0 = none yet).
    last_route: AtomicU8,
    seq: AtomicU64,
    last_ticket: Mutex<Option<DeliveryTicket>>,
    observer: RwLock<Option<Arc<dyn DeliveryObserver>>>,
    /// Fast check so posting without an observer never touches the lock.
    has_observer: AtomicBool,
}

/// Background-delivery state.
#[derive(Debug, Default)]
struct Background {
    window: Option<WindowTarget>,
    route: PidRoute,
    /// Where the last per-process mouse event went.
    cursor: Option<Point>,
}

fn encode_route(r: DeliveryRoute) -> u8 {
    match r {
        DeliveryRoute::Hid => 1,
        DeliveryRoute::Session => 2,
        DeliveryRoute::AnnotatedSession => 3,
        DeliveryRoute::PublicPid => 4,
        DeliveryRoute::SkyLightPid => 5,
    }
}

fn decode_route(v: u8) -> Option<DeliveryRoute> {
    Some(match v {
        1 => DeliveryRoute::Hid,
        2 => DeliveryRoute::Session,
        3 => DeliveryRoute::AnnotatedSession,
        4 => DeliveryRoute::PublicPid,
        5 => DeliveryRoute::SkyLightPid,
        _ => return None,
    })
}

/// Undocumented `CGEventField` index AppKit's CGEvent→NSEvent bridge reads as
/// `NSEvent.windowNumber`. Set through the public `CGEventSetIntegerValueField`.
pub const FIELD_WINDOW_NUMBER: u32 = 51;

/// The running macOS major version (`kern.osproductversion`), or 0 if unknown.
pub fn macos_major_version() -> u32 {
    static MAJOR: OnceLock<u32> = OnceLock::new();
    *MAJOR.get_or_init(|| {
        let mut buf = [0u8; 32];
        let mut len = buf.len();
        // SAFETY: the name is NUL-terminated; `buf`/`len` describe a valid output buffer and no
        // new value is written.
        let rc = unsafe {
            ffi::sysctlbyname(
                c"kern.osproductversion".as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return 0;
        }
        let text = std::str::from_utf8(&buf[..len.min(buf.len())]).unwrap_or("");
        text.trim_end_matches('\0').split('.').next().and_then(|m| m.parse().ok()).unwrap_or(0)
    })
}

/// Give the event the current `CLOCK_UPTIME_RAW` time, as hardware events have. CoreGraphics
/// leaves synthetic events at 0 until posted; stamping at build time makes the timestamp known
/// to [`DeliveryTicket`]s before posting (see [`crate::confirm`]).
fn stamp_time(cg: &CGEvent) {
    // SAFETY: plain libc call with a valid clock id.
    let now = unsafe { ffi::clock_gettime_nsec_np(ffi::CLOCK_UPTIME_RAW) };
    CGEvent::set_timestamp(Some(cg), now);
}

/// **The one place per-process events are handed to the system.** Everything before it
/// (planning, construction, field stamping) is unit-tested by reading events back; this call
/// cannot be, because it delivers real input. Unverified on this machine by design.
fn deliver_to_pid(cg: &CGEvent, plan: &PidDelivery, route: PidRoute, keyboard: bool) -> DeliveryRoute {
    #[cfg(feature = "skylight")]
    if route == PidRoute::SkyLight && skylight::post_to_pid(cg, plan, keyboard) {
        return DeliveryRoute::SkyLightPid;
    }
    let _ = (route, keyboard);
    CGEvent::post_to_pid(plan.pid, Some(cg));
    DeliveryRoute::PublicPid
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
            bg: Mutex::new(Background::default()),
            last_route: AtomicU8::new(0),
            seq: AtomicU64::new(0),
            last_ticket: Mutex::new(None),
            observer: RwLock::new(None),
            has_observer: AtomicBool::new(false),
        })
    }

    /// Install (or remove) a [`DeliveryObserver`] that receives a [`DeliveryTicket`] for every
    /// posted event — e.g. a [`ConfirmationTracker`](crate::confirm::ConfirmationTracker)
    /// fed by your own listen-only event tap. No tap is created by this crate.
    pub fn set_observer(&self, observer: Option<Arc<dyn DeliveryObserver>>) {
        let mut slot = self.observer.write().unwrap_or_else(|e| e.into_inner());
        self.has_observer.store(observer.is_some(), Ordering::Release);
        *slot = observer;
    }

    /// The ticket of the most recently posted event (`None` before the first post).
    pub fn last_ticket(&self) -> Option<DeliveryTicket> {
        *self.last_ticket.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Bookkeeping after a successful post: route, ticket, observer.
    fn record(&self, cg: &CGEvent, event: &SynthEvent, route: DeliveryRoute) {
        self.last_route.store(encode_route(route), Ordering::Relaxed);
        let ticket = DeliveryTicket {
            seq: self.seq.fetch_add(1, Ordering::Relaxed) + 1,
            event_type: event.event_type(),
            timestamp: CGEvent::timestamp(Some(cg)),
            route,
        };
        *self.last_ticket.lock().unwrap_or_else(|e| e.into_inner()) = Some(ticket);
        if self.has_observer.load(Ordering::Acquire) {
            if let Some(o) = self.observer.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
                o.posted(&ticket);
            }
        }
    }

    fn bg(&self) -> MutexGuard<'_, Background> {
        self.bg.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Deliver to one app window in the background: sets the target to that pid. `None`
    /// forgets the window (events still go to the pid, unchecked). Change targets only while
    /// nothing is held — a release goes to the *current* target (see
    /// [`Driver::retarget`](crate::Driver::retarget)).
    pub fn set_window_target(&self, target: Option<WindowTarget>) {
        let mut bg = self.bg();
        if let Some(t) = target {
            self.target.store(encode_target(PostTarget::Pid(t.pid)), Ordering::Relaxed);
            if !bg.window.is_some_and(|w| w.pid == t.pid && w.window == t.window) {
                bg.cursor = None;
            }
        }
        bg.window = target;
    }

    /// The window background events are delivered to, if any.
    pub fn window_target(&self) -> Option<WindowTarget> {
        self.bg().window
    }

    /// Choose the per-process transport. [`PidRoute::SkyLight`] needs the `skylight` cargo
    /// feature ([`Error::Unsupported`] otherwise); when its private symbols are missing at
    /// runtime, events fall back to the public route (see [`CgSink::last_route`]).
    pub fn set_pid_route(&self, route: PidRoute) -> Result<()> {
        if route == PidRoute::SkyLight && !cfg!(feature = "skylight") {
            return Err(Error::Unsupported("PidRoute::SkyLight needs cu-input's `skylight` feature".into()));
        }
        self.bg().route = route;
        Ok(())
    }

    /// The configured per-process transport.
    pub fn pid_route(&self) -> PidRoute {
        self.bg().route
    }

    /// How the most recent event was actually delivered (`None` before the first post).
    pub fn last_route(&self) -> Option<DeliveryRoute> {
        decode_route(self.last_route.load(Ordering::Relaxed))
    }

    /// Where the last background mouse event went (the virtual cursor), if any.
    pub fn virtual_cursor(&self) -> Option<Point> {
        self.bg().cursor
    }

    /// Build the `CGEvent` for delivering `event` to `target` in the background, without
    /// posting it: plans it (refusing points outside the window), then stamps the target pid,
    /// the window fields and, for scrolls, the location.
    pub fn construct_for_window(
        &self,
        event: &SynthEvent,
        target: &WindowTarget,
    ) -> Result<CFRetained<CGEvent>> {
        let cursor = self.bg().cursor;
        let plan = background::plan(event, target, cursor)?;
        self.construct_planned(event, &plan)
    }

    fn construct_planned(&self, event: &SynthEvent, plan: &PidDelivery) -> Result<CFRetained<CGEvent>> {
        let cg = self.construct(event)?;
        let e = Some(&*cg);
        CGEvent::set_integer_value_field(e, CGEventField::EventTargetUnixProcessID, i64::from(plan.pid));
        if let (SynthEvent::Scroll(_), Some(p)) = (event, plan.location) {
            CGEvent::set_location(e, CGPoint { x: p.x, y: p.y });
        }
        if let Some(w) = plan.window {
            let w = i64::from(w);
            CGEvent::set_integer_value_field(e, CGEventField::MouseEventWindowUnderMousePointer, w);
            CGEvent::set_integer_value_field(
                e,
                CGEventField::MouseEventWindowUnderMousePointerThatCanHandleThisEvent,
                w,
            );
            CGEvent::set_integer_value_field(e, CGEventField(FIELD_WINDOW_NUMBER), w);
        }
        Ok(cg)
    }

    fn post_to_process(&self, pid: cu_core::Pid, event: &SynthEvent) -> Result<DeliveryRoute> {
        let mut bg = self.bg();
        let target = bg.window.filter(|w| w.pid == pid).unwrap_or(WindowTarget::app(pid));
        let plan = background::plan(event, &target, bg.cursor)?;
        let cg = self.construct_planned(event, &plan)?;
        let route = deliver_to_pid(&cg, &plan, bg.route, matches!(event, SynthEvent::Key(_)));
        if let (SynthEvent::Mouse(_) | SynthEvent::Scroll(_), Some(p)) = (event, plan.location) {
            bg.cursor = Some(p);
        }
        drop(bg);
        self.record(&cg, event, route);
        Ok(route)
    }

    /// Where events are posted.
    pub fn target(&self) -> PostTarget {
        decode_target(self.target.load(Ordering::Relaxed))
    }

    /// Change where events are posted, e.g. to a background app's pid. A window target for a
    /// different pid is forgotten.
    pub fn set_target(&self, target: PostTarget) {
        let mut bg = self.bg();
        if bg.window.is_some_and(|w| target != PostTarget::Pid(w.pid)) {
            bg.window = None;
            bg.cursor = None;
        }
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
        stamp_time(&cg);
        Ok(cg)
    }

    /// Media keys are `NX_SYSDEFINED` events, which only AppKit can construct.
    fn media_event(&self, m: &MediaEvent) -> Result<CFRetained<CGEvent>> {
        // AppKit hands back about a dozen autoreleased temporaries here; drain them now rather
        // than let them pile up in a long-lived worker thread's implicit pool.
        let owned = objc2::rc::autoreleasepool(|_| {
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
            CGEvent::new_copy(Some(&cg)).ok_or_else(|| Error::platform(0, "CGEventCreateCopy returned NULL"))
        })?;
        CGEvent::set_source(Some(&owned), Some(&self.source.0));
        stamp_time(&owned);
        Ok(owned)
    }
}

impl EventSink for CgSink {
    fn post(&self, event: &SynthEvent) -> Result<()> {
        let tap = match self.target() {
            PostTarget::Pid(pid) => return self.post_to_process(pid, event).map(drop),
            PostTarget::Hid => (CGEventTapLocation::HIDEventTap, DeliveryRoute::Hid),
            PostTarget::Session => (CGEventTapLocation::SessionEventTap, DeliveryRoute::Session),
            PostTarget::AnnotatedSession => {
                (CGEventTapLocation::AnnotatedSessionEventTap, DeliveryRoute::AnnotatedSession)
            }
        };
        let cg = self.construct(event)?;
        CGEvent::post(tap.0, Some(&cg));
        self.record(&cg, event, tap.1);
        Ok(())
    }

    /// For background (pid) targets: the virtual cursor, else the target window's centre,
    /// else the real cursor. Otherwise the real cursor.
    fn cursor_position(&self) -> Result<Point> {
        if let PostTarget::Pid(_) = self.target() {
            let bg = self.bg();
            if let Some(p) = bg.cursor.or(bg.window.and_then(|w| w.bounds).map(|b| b.center())) {
                return Ok(p);
            }
        }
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
