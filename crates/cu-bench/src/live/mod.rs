//! The live harness: scripted end-to-end scenarios that send **real input** to the fixture app
//! (`testapp/`), and the safety interlock that keeps that input inside the fixture's window.
//!
//! Three independent locks must all be open before any event is sent:
//!
//! 1. [`gate`]: the `--live` flag **and** `CU_LIVE_TESTS=1` in the environment;
//! 2. the fixture must already be running and answering on its socket (the harness never
//!    launches, activates or focuses any app — the owner starts the fixture with `--activate`);
//! 3. before every action, [`evaluate`] checks a fresh [`GuardSnapshot`]: the frontmost app is
//!    the fixture, its main window is visible and key, a pointer target lies inside the main
//!    window's content area *and* the topmost on-screen window under it belongs to the fixture,
//!    and an accessibility action targets an element owned by the fixture's pid.
//!
//! A refusal aborts the whole live run (the owner switching apps or moving a window over the
//! fixture is a stop signal, not something to work around).

pub mod fixture;
pub mod scenarios;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cu_core::{
    Error, InputDriver, Key, KeyChord, Modifiers, MouseButton, Pid, Point, Rect, Result, WindowInfo,
};

use crate::env::uptime_ns;

/// Environment variable that must equal `1` for the live harness to run.
pub const LIVE_ENV: &str = "CU_LIVE_TESTS";

/// The first lock: `--live` and `CU_LIVE_TESTS=1`. `env_value` is the variable's value.
pub fn gate(live_flag: bool, env_value: Option<&str>) -> std::result::Result<(), String> {
    match (live_flag, env_value) {
        (true, Some("1")) => Ok(()),
        (false, _) => Err("live scenarios send real input: pass --live (and set CU_LIVE_TESTS=1)".into()),
        (true, _) => Err(format!("refusing to send real input: {LIVE_ENV}=1 is not set")),
    }
}

/// The fixture's main window as last reported.
#[derive(Debug, Clone, PartialEq)]
pub struct FixtureWindowState {
    /// Content area in global points.
    pub content: Rect,
    pub visible: bool,
    pub key: bool,
    pub miniaturized: bool,
}

/// Everything the interlock looks at, gathered fresh before an action.
#[derive(Debug, Clone, PartialEq)]
pub struct GuardSnapshot {
    pub fixture_pid: Pid,
    pub frontmost_pid: Option<Pid>,
    pub frontmost_name: Option<String>,
    pub main_window: Option<FixtureWindowState>,
    /// Owner (pid, app name) of the topmost on-screen window containing the pointer target,
    /// front to back, any layer. `None` when the snapshot was taken for a non-pointer action
    /// or when no window contains the point.
    pub window_under_point: Option<(Pid, String)>,
}

/// What is about to be sent.
#[derive(Debug, Clone, PartialEq)]
pub enum GuardedEvent {
    /// A pointer event (move, click, drag, scroll) at a global point.
    Pointer(Point),
    /// A keyboard event (key, chord, text), delivered to the key window.
    Keyboard,
    /// An accessibility action on an element owned by `pid` (`None` = unknown owner).
    Element(Option<Pid>),
}

/// Inset applied to the content area so a click on the very edge is refused.
pub const EDGE_MARGIN: f64 = 4.0;

/// The interlock decision. Pure: unit-tested without any OS.
pub fn evaluate(s: &GuardSnapshot, event: &GuardedEvent) -> std::result::Result<(), String> {
    match s.frontmost_pid {
        Some(p) if p == s.fixture_pid => {}
        Some(p) => {
            return Err(format!(
                "frontmost app is {} (pid {p}), not the fixture (pid {})",
                s.frontmost_name.as_deref().unwrap_or("?"),
                s.fixture_pid
            ))
        }
        None => return Err("could not determine the frontmost app".into()),
    }
    let w = s.main_window.as_ref().ok_or("fixture main window not found")?;
    if !w.visible || w.miniaturized {
        return Err("fixture main window is not visible".into());
    }
    if !w.key {
        return Err("fixture main window is not the key window".into());
    }
    match event {
        GuardedEvent::Keyboard => Ok(()),
        GuardedEvent::Element(pid) => match pid {
            Some(p) if *p == s.fixture_pid => Ok(()),
            Some(p) => Err(format!("element belongs to pid {p}, not the fixture")),
            None => Err("element owner unknown".into()),
        },
        GuardedEvent::Pointer(p) => {
            if !p.x.is_finite() || !p.y.is_finite() {
                return Err("non-finite pointer target".into());
            }
            let inner = w.content.inset(EDGE_MARGIN);
            if !inner.contains(*p) {
                return Err(format!(
                    "({:.0}, {:.0}) is outside the fixture content area {:?}",
                    p.x, p.y, w.content
                ));
            }
            match &s.window_under_point {
                Some((pid, _)) if *pid == s.fixture_pid => Ok(()),
                Some((pid, name)) => {
                    Err(format!("({:.0}, {:.0}) is covered by a window of {name} (pid {pid})", p.x, p.y))
                }
                None => Err(format!("no window found under ({:.0}, {:.0})", p.x, p.y)),
            }
        }
    }
}

/// Owner of the topmost on-screen window containing `p`, from a front-to-back window list.
pub fn window_owner_at(windows: &[WindowInfo], p: Point) -> Option<(Pid, String)> {
    windows.iter().find(|w| w.on_screen && w.bounds.contains(p)).map(|w| (w.pid, w.app_name.clone()))
}

/// Source of fresh [`GuardSnapshot`]s.
pub trait GuardProbe: Send {
    /// Take a snapshot; `at` is the pointer target, if any.
    fn snapshot(&mut self, at: Option<Point>) -> std::io::Result<GuardSnapshot>;
}

/// Input driver wrapper that runs the interlock before every action.
///
/// Composite actions (`click`, `key_chord`, `type_text`, `drag`) are checked once, immediately
/// before their low-level events are sent back to back; individually called low-level events
/// are each checked. After a refusal every later call fails too (the run is aborted). The
/// uptime of the moment the inner driver was called — after the check — is kept for latency
/// legs, so check cost never counts as input latency.
pub struct GuardedInput {
    inner: Arc<dyn InputDriver>,
    probe: Mutex<Box<dyn GuardProbe>>,
    aborted: AtomicBool,
    refusals: AtomicU64,
    reason: Mutex<Option<String>>,
    inject_start: AtomicU64,
    inject_end: AtomicU64,
}

impl GuardedInput {
    pub fn new(inner: Arc<dyn InputDriver>, probe: Box<dyn GuardProbe>) -> Self {
        Self {
            inner,
            probe: Mutex::new(probe),
            aborted: AtomicBool::new(false),
            refusals: AtomicU64::new(0),
            reason: Mutex::new(None),
            inject_start: AtomicU64::new(0),
            inject_end: AtomicU64::new(0),
        }
    }

    /// Run the interlock for `event`; on refusal, abort and release anything held.
    pub fn check(&self, event: &GuardedEvent) -> Result<()> {
        if self.aborted.load(Ordering::SeqCst) {
            return Err(Error::Blocked(format!(
                "live run aborted: {}",
                self.abort_reason().unwrap_or_default()
            )));
        }
        let at = match event {
            GuardedEvent::Pointer(p) => Some(*p),
            _ => None,
        };
        let verdict = self
            .probe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot(at)
            .map_err(|e| format!("interlock could not observe the screen: {e}"))
            .and_then(|s| evaluate(&s, event));
        match verdict {
            Ok(()) => Ok(()),
            Err(reason) => {
                self.refusals.fetch_add(1, Ordering::SeqCst);
                self.aborted.store(true, Ordering::SeqCst);
                *self.reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason.clone());
                let _ = self.inner.release_all();
                Err(Error::Blocked(format!("interlock refused input: {reason}")))
            }
        }
    }

    /// Whether a refusal has aborted the run.
    pub fn aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    /// Why the run was aborted.
    pub fn abort_reason(&self) -> Option<String> {
        self.reason.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Number of refused actions.
    pub fn refusals(&self) -> u64 {
        self.refusals.load(Ordering::SeqCst)
    }

    /// Uptime (ns) just before and just after the last inner call.
    pub fn last_injection(&self) -> (u64, u64) {
        (self.inject_start.load(Ordering::SeqCst), self.inject_end.load(Ordering::SeqCst))
    }

    fn timed<T>(&self, f: impl FnOnce(&dyn InputDriver) -> Result<T>) -> Result<T> {
        self.inject_start.store(uptime_ns(), Ordering::SeqCst);
        let r = f(&*self.inner);
        self.inject_end.store(uptime_ns(), Ordering::SeqCst);
        r
    }

    fn pointer<T>(&self, at: Point, f: impl FnOnce(&dyn InputDriver) -> Result<T>) -> Result<T> {
        self.check(&GuardedEvent::Pointer(at))?;
        self.timed(f)
    }

    fn keyboard<T>(&self, f: impl FnOnce(&dyn InputDriver) -> Result<T>) -> Result<T> {
        self.check(&GuardedEvent::Keyboard)?;
        self.timed(f)
    }
}

impl InputDriver for GuardedInput {
    fn cursor_position(&self) -> Result<Point> {
        self.inner.cursor_position()
    }
    fn mouse_move(&self, to: Point) -> Result<()> {
        self.pointer(to, |d| d.mouse_move(to))
    }
    fn mouse_down(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> Result<()> {
        self.pointer(at, |d| d.mouse_down(at, b, n, m))
    }
    fn mouse_up(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> Result<()> {
        self.pointer(at, |d| d.mouse_up(at, b, n, m))
    }
    fn mouse_drag_to(&self, to: Point, b: MouseButton) -> Result<()> {
        self.pointer(to, |d| d.mouse_drag_to(to, b))
    }
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        let p = match at {
            Some(p) => p,
            None => self.inner.cursor_position()?,
        };
        self.pointer(p, |d| d.scroll(Some(p), dx, dy))
    }
    fn key_down(&self, key: Key, m: Modifiers) -> Result<()> {
        self.keyboard(|d| d.key_down(key, m))
    }
    fn key_up(&self, key: Key, m: Modifiers) -> Result<()> {
        self.keyboard(|d| d.key_up(key, m))
    }
    fn type_text(&self, text: &str) -> Result<()> {
        self.keyboard(|d| d.type_text(text))
    }
    fn release_all(&self) -> Result<()> {
        self.inner.release_all()
    }
    fn click(&self, at: Point, b: MouseButton, count: u8, m: Modifiers) -> Result<()> {
        self.pointer(at, |d| d.click(at, b, count, m))
    }
    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        self.keyboard(|d| d.key_chord(chord))
    }
    fn drag(&self, path: &[Point], b: MouseButton, duration: std::time::Duration) -> Result<()> {
        for p in path {
            self.check(&GuardedEvent::Pointer(*p))?;
        }
        self.timed(|d| d.drag(path, b, duration))
    }
}

#[cfg(test)]
mod tests {
    use cu_core::mock::{InputEvent, MockComputer};
    use cu_core::WindowId;

    use super::*;

    const PID: Pid = 77;

    fn snap() -> GuardSnapshot {
        GuardSnapshot {
            fixture_pid: PID,
            frontmost_pid: Some(PID),
            frontmost_name: Some("CUTestApp".into()),
            main_window: Some(FixtureWindowState {
                content: Rect::new(40.0, 80.0, 1100.0, 760.0),
                visible: true,
                key: true,
                miniaturized: false,
            }),
            window_under_point: Some((PID, "CUTestApp".into())),
        }
    }

    #[test]
    fn gate_needs_flag_and_env() {
        assert!(gate(true, Some("1")).is_ok());
        assert!(gate(false, Some("1")).is_err());
        assert!(gate(true, None).is_err());
        assert!(gate(true, Some("true")).is_err(), "only the exact value 1");
        assert!(gate(false, None).is_err());
    }

    #[test]
    fn interlock_accepts_only_the_fixture() {
        let inside = GuardedEvent::Pointer(Point::new(100.0, 116.0));
        assert_eq!(evaluate(&snap(), &inside), Ok(()));
        assert_eq!(evaluate(&snap(), &GuardedEvent::Keyboard), Ok(()));
        assert_eq!(evaluate(&snap(), &GuardedEvent::Element(Some(PID))), Ok(()));

        let mut s = snap();
        s.frontmost_pid = Some(1);
        s.frontmost_name = Some("Mail".into());
        let e = evaluate(&s, &inside).unwrap_err();
        assert!(e.contains("Mail"), "{e}");
        assert!(evaluate(&s, &GuardedEvent::Keyboard).is_err(), "keys never go to another app");

        let mut s = snap();
        s.frontmost_pid = None;
        assert!(evaluate(&s, &GuardedEvent::Keyboard).is_err());

        let mut s = snap();
        s.main_window.as_mut().unwrap().key = false;
        assert!(evaluate(&s, &GuardedEvent::Keyboard).is_err());
        let mut s = snap();
        s.main_window.as_mut().unwrap().miniaturized = true;
        assert!(evaluate(&s, &inside).is_err());
        let mut s = snap();
        s.main_window = None;
        assert!(evaluate(&s, &inside).is_err());

        // Outside the content area, on the edge margin, and non-finite.
        for p in [
            Point::new(10.0, 10.0),
            Point::new(41.0, 100.0),
            Point::new(1139.0, 100.0),
            Point::new(f64::NAN, 1.0),
        ] {
            assert!(evaluate(&snap(), &GuardedEvent::Pointer(p)).is_err(), "{p:?}");
        }
        // Covered by another app's window.
        let mut s = snap();
        s.window_under_point = Some((5, "Notification Center".into()));
        assert!(evaluate(&s, &inside).unwrap_err().contains("Notification Center"));
        let mut s = snap();
        s.window_under_point = None;
        assert!(evaluate(&s, &inside).is_err());

        assert!(evaluate(&snap(), &GuardedEvent::Element(Some(9))).is_err());
        assert!(evaluate(&snap(), &GuardedEvent::Element(None)).is_err());
    }

    #[test]
    fn window_owner_is_front_to_back() {
        let w = |pid, name: &str, r: Rect, on: bool| WindowInfo {
            id: WindowId(pid as u32),
            pid,
            app_name: name.into(),
            title: String::new(),
            bounds: r,
            layer: 0,
            on_screen: on,
        };
        let list = vec![
            w(1, "Hidden", Rect::new(0.0, 0.0, 2000.0, 2000.0), false),
            w(2, "Overlay", Rect::new(500.0, 500.0, 100.0, 100.0), true),
            w(PID, "CUTestApp", Rect::new(40.0, 52.0, 1100.0, 788.0), true),
        ];
        assert_eq!(window_owner_at(&list, Point::new(100.0, 100.0)).unwrap().0, PID);
        assert_eq!(window_owner_at(&list, Point::new(550.0, 550.0)).unwrap().0, 2);
        assert!(window_owner_at(&list, Point::new(3000.0, 3000.0)).is_none());
    }

    struct Scripted(Vec<GuardSnapshot>);

    impl GuardProbe for Scripted {
        fn snapshot(&mut self, _at: Option<Point>) -> std::io::Result<GuardSnapshot> {
            if self.0.len() > 1 {
                Ok(self.0.remove(0))
            } else {
                Ok(self.0[0].clone())
            }
        }
    }

    #[test]
    fn guarded_input_blocks_and_aborts() {
        let mock = MockComputer::new();
        let mut moved = snap();
        moved.frontmost_pid = Some(1);
        let g = GuardedInput::new(
            Arc::new(mock.clone()),
            Box::new(Scripted(vec![snap(), snap(), moved, snap()])),
        );
        g.click(Point::new(100.0, 116.0), MouseButton::Left, 1, Modifiers::NONE).unwrap();
        let (a, b) = g.last_injection();
        assert!(a > 0 && b >= a);
        g.type_text("hi").unwrap();
        // The third snapshot shows another app in front: refused, and the run stays aborted.
        assert!(matches!(g.key_chord("cmd+a".parse().unwrap()), Err(Error::Blocked(_))));
        assert!(g.aborted());
        assert!(g.abort_reason().unwrap().contains("not the fixture"));
        assert!(matches!(
            g.click(Point::new(100.0, 116.0), MouseButton::Left, 1, Modifiers::NONE),
            Err(Error::Blocked(_))
        ));
        assert_eq!(g.refusals(), 1);
        let events = mock.events();
        // Exactly one click (move, down, up) and one text event reached the driver.
        assert_eq!(events.len(), 4, "{events:?}");
        assert!(matches!(events[3], InputEvent::TypeText(_)));
    }

    #[test]
    fn guarded_input_refuses_points_outside() {
        let mock = MockComputer::new();
        let g = GuardedInput::new(Arc::new(mock.clone()), Box::new(Scripted(vec![snap()])));
        assert!(g.mouse_move(Point::new(5.0, 5.0)).is_err());
        assert!(mock.events().is_empty());
        let g = GuardedInput::new(Arc::new(mock.clone()), Box::new(Scripted(vec![snap()])));
        let path = [Point::new(100.0, 100.0), Point::new(2000.0, 100.0)];
        assert!(
            g.drag(&path, MouseButton::Left, std::time::Duration::ZERO).is_err(),
            "every drag point is checked"
        );
        assert!(mock.events().is_empty());
    }
}
