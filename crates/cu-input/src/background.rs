//! Background (per-process, focus-free) delivery: planning that needs no OS.
//!
//! The leading computer-use stacks deliver input to one app or window *without moving the
//! user's cursor or activating the app*. On macOS that means posting events to a process
//! instead of into the HID stream:
//!
//! * **Public route** — `CGEventPostToPid`. The event goes straight to the target's event
//!   queue: no event tap, no window-server hit test, no cursor movement, no activation. The
//!   location stays in global coordinates (AppKit converts it into the window), and the event is
//!   stamped with the target window so AppKit routes it there:
//!   `kCGMouseEventWindowUnderMousePointer` (91) and
//!   `kCGMouseEventWindowUnderMousePointerThatCanHandleThisEvent` (92), both public fields,
//!   field 51 (undocumented; read as `NSEvent.windowNumber` by the AppKit bridge), and
//!   `kCGEventTargetUnixProcessID` (40). Keyboard events go to the app's key window / first
//!   responder whether or not the app is active.
//! * **SkyLight route** (cargo feature `skylight`, private API) — `SLEventPostToPid`, which
//!   also "tickles" the activity monitor the way real input does. Chromium and Mac Catalyst
//!   apps reportedly drop public per-pid events and need this route; keyboard events for them
//!   additionally carry an `SLSEventAuthenticationMessage` on macOS 14+. See
//!   `crate::skylight` (macOS + feature only) for the details and caveats.
//!
//! Nothing here can be verified without posting real events, which this crate's tests never
//! do. The planning (which window, which point, what is refused) is plain data and tested; the
//! delivery itself is one small function in the macOS sink.
//!
//! # Rules
//!
//! * **Refuse rather than misdeliver.** With a known window frame, a press, move, drag or
//!   scroll whose point lies outside it fails with [`Error::Blocked`] — it would otherwise land
//!   in whatever the app has there, or nowhere.
//! * **Never refuse a release.** Button and key releases always go out, so nothing sticks.
//! * **The cursor is virtual.** Background mouse events never move the real pointer; the sink
//!   tracks where its last event went and reports that as the cursor position.
//!
//! # Known limits
//!
//! * Some apps ignore per-pid mouse events entirely, or only act on the key window; some
//!   activate themselves on a click (that is app behaviour, not ours). Accessibility actions
//!   (`AXPress`, `AXSetValue`) remain the most reliable background route and should be tried
//!   first by callers.
//! * Keys go to the app's key window. If the target window is not key, they land in the key
//!   one; check focus through accessibility before typing if that matters.
//! * Chromium's user-activation gate (cua-driver posts an off-screen "primer" click first) and
//!   focus-without-raise (`SLPSPostEventRecordTo` focus records) are not implemented.

use cu_core::{Error, Pid, Point, Rect, Result, WindowId};

use crate::event::SynthEvent;

/// One app (and optionally one of its windows) to deliver events to in the background.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowTarget {
    pub pid: Pid,
    /// The window's `CGWindowID` (as in [`cu_core::WindowInfo::id`]). Stamped on mouse events
    /// so the app routes them to that window rather than guessing from the location.
    pub window: Option<WindowId>,
    /// The window's frame in global points. When set, located events outside it are refused,
    /// window-local points are derived from it, and its centre is the default scroll point.
    pub bounds: Option<Rect>,
}

impl WindowTarget {
    /// The whole app: no window stamp, no bounds check.
    pub const fn app(pid: Pid) -> Self {
        Self { pid, window: None, bounds: None }
    }

    /// One window of an app, with its global frame.
    pub const fn window(pid: Pid, window: WindowId, bounds: Rect) -> Self {
        Self { pid, window: Some(window), bounds: Some(bounds) }
    }

    /// From a window listing entry.
    pub fn from_info(info: &cu_core::WindowInfo) -> Self {
        Self::window(info.pid, info.id, info.bounds)
    }
}

/// The transport for per-process events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PidRoute {
    /// `CGEventPostToPid`. Public, stable, App Store compatible.
    #[default]
    Public,
    /// `SLEventPostToPid` (private SkyLight API) when available, else the public route.
    /// Requires the `skylight` cargo feature; see `crate::skylight`.
    SkyLight,
}

/// How an event was actually handed to the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeliveryRoute {
    /// `CGEventPost` at the HID tap.
    Hid,
    /// `CGEventPost` at the session tap.
    Session,
    /// `CGEventPost` at the annotated-session tap.
    AnnotatedSession,
    /// `CGEventPostToPid`.
    PublicPid,
    /// `SLEventPostToPid`.
    SkyLightPid,
}

/// Everything the sink needs to deliver one event to a [`WindowTarget`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PidDelivery {
    pub pid: Pid,
    /// `CGWindowID` to stamp, if known.
    pub window: Option<u32>,
    /// The global location to give the event: the event's own, or for a scroll without one,
    /// the virtual cursor or the window's centre. `None` for keyboard and media events.
    pub location: Option<Point>,
    /// `location` relative to the window's top-left corner, when the frame is known.
    pub window_point: Option<Point>,
}

/// Plan delivery of `event` to `target`. `virtual_cursor` is where the last background mouse
/// event went (used for scrolls without a location).
///
/// Fails with [`Error::Blocked`] when a located, non-release event falls outside a known
/// window frame (or the frame is empty — minimised or hidden), and with
/// [`Error::InvalidArgument`] for a non-positive pid.
pub fn plan(event: &SynthEvent, target: &WindowTarget, virtual_cursor: Option<Point>) -> Result<PidDelivery> {
    if target.pid <= 0 {
        return Err(Error::InvalidArgument(format!("background target pid {} is not a process", target.pid)));
    }
    let location = match event {
        SynthEvent::Mouse(m) => Some(m.at),
        SynthEvent::Scroll(s) => s.at.or(virtual_cursor).or(target.bounds.map(|b| b.center())),
        SynthEvent::Key(_) | SynthEvent::Media(_) => None,
    };
    if let (Some(p), Some(b)) = (location, target.bounds) {
        if !event.is_release() && (b.is_empty() || !b.contains(p)) {
            return Err(Error::Blocked(format!(
                "({}, {}) is outside the target window {:?} ({}, {}, {}×{}); refusing to deliver \
                 it somewhere else",
                p.x,
                p.y,
                target.window.map(|w| w.0),
                b.x,
                b.y,
                b.width,
                b.height
            )));
        }
    }
    let window_point = match (location, target.bounds) {
        (Some(p), Some(b)) => Some(Point::new(p.x - b.x, p.y - b.y)),
        _ => None,
    };
    Ok(PidDelivery {
        pid: target.pid,
        window: if location.is_some() { target.window.map(|w| w.0) } else { None },
        location,
        window_point,
    })
}

/// The point to pass to `CGEventSetWindowLocation` on the SkyLight route. macOS 27 and later
/// treat it as window-local (top-left origin); earlier releases expect the global point and
/// derive the local one themselves (behaviour recorded by cua-driver; unverified here).
pub fn window_location_stamp(delivery: &PidDelivery, macos_major: u32) -> Option<Point> {
    if macos_major >= 27 {
        delivery.window_point.or(delivery.location)
    } else {
        delivery.location
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{EventType, Flags, KeyEvent, MouseEvent, ScrollEvent};

    fn mouse(kind: EventType, x: f64, y: f64) -> SynthEvent {
        SynthEvent::Mouse(MouseEvent {
            kind,
            at: Point::new(x, y),
            button: 0,
            click_state: 1,
            flags: Flags::NONE,
            delta: (0.0, 0.0),
        })
    }

    const WIN: WindowTarget = WindowTarget::window(42, WindowId(7), Rect::new(100.0, 50.0, 400.0, 300.0));

    #[test]
    fn inside_points_get_window_stamp_and_local_point() {
        let d = plan(&mouse(EventType::LeftMouseDown, 150.0, 60.0), &WIN, None).unwrap();
        assert_eq!(d.pid, 42);
        assert_eq!(d.window, Some(7));
        assert_eq!(d.location, Some(Point::new(150.0, 60.0)));
        assert_eq!(d.window_point, Some(Point::new(50.0, 10.0)));
    }

    #[test]
    fn outside_presses_are_refused_but_releases_are_not() {
        for kind in [EventType::LeftMouseDown, EventType::MouseMoved, EventType::LeftMouseDragged] {
            let r = plan(&mouse(kind, 99.0, 60.0), &WIN, None);
            assert!(matches!(r, Err(Error::Blocked(_))), "{kind:?}: {r:?}");
        }
        // Right/bottom edges are outside (half-open).
        assert!(plan(&mouse(EventType::LeftMouseDown, 500.0, 60.0), &WIN, None).is_err());
        let up = plan(&mouse(EventType::LeftMouseUp, 9999.0, -5.0), &WIN, None).unwrap();
        assert_eq!(up.location, Some(Point::new(9999.0, -5.0)), "a release always goes out");
        // An empty frame (minimised) refuses everything but releases.
        let hidden = WindowTarget { bounds: Some(Rect::new(0.0, 0.0, 0.0, 0.0)), ..WIN };
        assert!(plan(&mouse(EventType::LeftMouseDown, 0.0, 0.0), &hidden, None).is_err());
        assert!(plan(&mouse(EventType::LeftMouseUp, 0.0, 0.0), &hidden, None).is_ok());
    }

    #[test]
    fn app_targets_check_nothing() {
        let d = plan(&mouse(EventType::LeftMouseDown, -5000.0, 1.0), &WindowTarget::app(9), None).unwrap();
        assert_eq!((d.window, d.window_point), (None, None));
        assert!(matches!(
            plan(&mouse(EventType::MouseMoved, 0.0, 0.0), &WindowTarget::app(0), None),
            Err(Error::InvalidArgument(_))
        ));
    }

    #[test]
    fn scroll_location_falls_back_to_virtual_cursor_then_centre() {
        let s = |at| SynthEvent::Scroll(ScrollEvent { at, wheel_y: -10, wheel_x: 0, flags: Flags::NONE });
        assert_eq!(plan(&s(None), &WIN, None).unwrap().location, Some(Point::new(300.0, 200.0)));
        let vc = Some(Point::new(120.0, 70.0));
        assert_eq!(plan(&s(None), &WIN, vc).unwrap().location, vc);
        assert_eq!(
            plan(&s(Some(Point::new(110.0, 55.0))), &WIN, vc).unwrap().window_point,
            Some(Point::new(10.0, 5.0))
        );
        assert!(plan(&s(Some(Point::new(0.0, 0.0))), &WIN, vc).is_err(), "scrolls are checked too");
        assert_eq!(plan(&s(None), &WindowTarget::app(3), None).unwrap().location, None);
    }

    #[test]
    fn keys_carry_no_location_or_window() {
        let k = SynthEvent::Key(KeyEvent {
            kind: EventType::KeyDown,
            keycode: 0,
            down: true,
            flags: Flags::NONE,
            unicode: None,
        });
        let d = plan(&k, &WIN, Some(Point::new(1.0, 1.0))).unwrap();
        assert_eq!((d.location, d.window, d.window_point), (None, None, None));
    }

    #[test]
    fn window_location_stamp_depends_on_os() {
        let d = plan(&mouse(EventType::LeftMouseDown, 150.0, 60.0), &WIN, None).unwrap();
        assert_eq!(window_location_stamp(&d, 26), Some(Point::new(150.0, 60.0)));
        assert_eq!(window_location_stamp(&d, 27), Some(Point::new(50.0, 10.0)));
        let app = plan(&mouse(EventType::LeftMouseDown, 150.0, 60.0), &WindowTarget::app(1), None).unwrap();
        assert_eq!(window_location_stamp(&app, 27), Some(Point::new(150.0, 60.0)));
    }

    #[test]
    fn from_window_info() {
        let info = cu_core::WindowInfo {
            id: WindowId(5),
            pid: 77,
            app_name: "X".into(),
            title: "t".into(),
            bounds: Rect::new(1.0, 2.0, 3.0, 4.0),
            layer: 0,
            on_screen: true,
        };
        assert_eq!(
            WindowTarget::from_info(&info),
            WindowTarget::window(77, WindowId(5), Rect::new(1.0, 2.0, 3.0, 4.0))
        );
    }
}
