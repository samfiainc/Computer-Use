//! The trait methods and error `cu_core` gained after format 1.0: `release_all`, `element_pid`,
//! `hide`/`unhide`, and `Error::Cancelled`, recorded and replayed.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cu_core::{
    mock::MockComputer, Accessibility, Action, AppControl, AppInfo, Backend, Element, ElementId, Error,
    InputDriver, Key, Modifiers, MouseButton, Pid, Point, Tree, TreeOptions, WindowId, WindowInfo,
};
use cu_record::{
    Call, Outcome, RecordingBackend, ReplayBackend, ReplayOptions, Replayer, ReplayerOptions, Ret, ScriptOp,
    ScriptOptions, Sink, StepStatus, Trajectory,
};

/// A mock whose driver implements the new methods (the core mock only has the defaults) and
/// can be told to cancel.
struct Machine {
    mock: MockComputer,
    released: AtomicUsize,
    hidden: AtomicUsize,
    cancel_clicks: bool,
}

impl InputDriver for Machine {
    fn cursor_position(&self) -> cu_core::Result<Point> {
        self.mock.cursor_position()
    }
    fn mouse_move(&self, to: Point) -> cu_core::Result<()> {
        self.mock.mouse_move(to)
    }
    fn mouse_down(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> cu_core::Result<()> {
        if self.cancel_clicks {
            return Err(Error::Cancelled("kill switch".into()));
        }
        self.mock.mouse_down(at, b, n, m)
    }
    fn mouse_up(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> cu_core::Result<()> {
        self.mock.mouse_up(at, b, n, m)
    }
    fn mouse_drag_to(&self, to: Point, b: MouseButton) -> cu_core::Result<()> {
        self.mock.mouse_drag_to(to, b)
    }
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> cu_core::Result<()> {
        self.mock.scroll(at, dx, dy)
    }
    fn key_down(&self, key: Key, m: Modifiers) -> cu_core::Result<()> {
        self.mock.key_down(key, m)
    }
    fn key_up(&self, key: Key, m: Modifiers) -> cu_core::Result<()> {
        self.mock.key_up(key, m)
    }
    fn type_text(&self, text: &str) -> cu_core::Result<()> {
        self.mock.type_text(text)
    }
    fn release_all(&self) -> cu_core::Result<()> {
        self.released.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl Accessibility for Machine {
    fn is_trusted(&self) -> bool {
        self.mock.is_trusted()
    }
    fn tree(&self, o: &TreeOptions) -> cu_core::Result<Tree> {
        self.mock.tree(o)
    }
    fn element_at(&self, p: Point) -> cu_core::Result<Element> {
        self.mock.element_at(p)
    }
    fn focused_element(&self) -> cu_core::Result<Element> {
        self.mock.focused_element()
    }
    fn element(&self, id: &ElementId) -> cu_core::Result<Element> {
        self.mock.element(id)
    }
    fn perform_action(&self, id: &ElementId, a: &str) -> cu_core::Result<()> {
        self.mock.perform_action(id, a)
    }
    fn set_value(&self, id: &ElementId, v: &str) -> cu_core::Result<()> {
        self.mock.set_value(id, v)
    }
    fn focus(&self, id: &ElementId) -> cu_core::Result<()> {
        self.mock.focus(id)
    }
    fn element_pid(&self, id: &ElementId) -> cu_core::Result<Option<Pid>> {
        self.mock.element(id).map(|_| Some(MockComputer::PID))
    }
}

impl AppControl for Machine {
    fn running_apps(&self) -> cu_core::Result<Vec<AppInfo>> {
        self.mock.running_apps()
    }
    fn frontmost_app(&self) -> cu_core::Result<AppInfo> {
        self.mock.frontmost_app()
    }
    fn windows(&self) -> cu_core::Result<Vec<WindowInfo>> {
        self.mock.windows()
    }
    fn launch(&self, app: &str) -> cu_core::Result<Pid> {
        self.mock.launch(app)
    }
    fn activate(&self, pid: Pid) -> cu_core::Result<()> {
        self.mock.activate(pid)
    }
    fn quit(&self, pid: Pid) -> cu_core::Result<()> {
        self.mock.quit(pid)
    }
    fn focus_window(&self, id: WindowId) -> cu_core::Result<()> {
        self.mock.focus_window(id)
    }
    fn open(&self, target: &str) -> cu_core::Result<()> {
        self.mock.open(target)
    }
    fn hide(&self, _pid: Pid) -> cu_core::Result<()> {
        self.hidden.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn unhide(&self, _pid: Pid) -> cu_core::Result<()> {
        self.hidden.fetch_sub(1, Ordering::SeqCst);
        Ok(())
    }
}

fn machine(cancel_clicks: bool) -> (Arc<Machine>, Backend) {
    let mock = common::small_frames_mock();
    let m = Arc::new(Machine {
        mock: mock.clone(),
        released: AtomicUsize::new(0),
        hidden: AtomicUsize::new(0),
        cancel_clicks,
    });
    let b = Backend {
        screen: Arc::new(mock.clone()),
        input: m.clone(),
        accessibility: m.clone(),
        apps: m.clone(),
        ocr: None,
    };
    (m, b)
}

fn session(b: &Backend) {
    let ok = ElementId::new("mock:ok");
    assert_eq!(b.accessibility.element_pid(&ok).unwrap(), Some(MockComputer::PID));
    assert!(b.accessibility.element_pid(&ElementId::new("gone")).is_err());
    b.apps.hide(MockComputer::PID).unwrap();
    b.input.mouse_down(Point::new(5.0, 6.0), MouseButton::Right, 2, Modifiers::CMD).unwrap();
    b.input.release_all().unwrap();
    b.apps.unhide(MockComputer::PID).unwrap();
}

fn record() -> (Arc<Machine>, Trajectory) {
    let (m, inner) = machine(false);
    let (b, rec) = RecordingBackend::wrap(inner, Sink::Memory, common::plain()).unwrap();
    session(&b);
    let t = rec.finish().unwrap().trajectory.unwrap();
    // After finish the kill-switch path still reaches the real driver.
    b.input.release_all().unwrap();
    (m, t)
}

#[test]
fn new_methods_reach_the_wrapped_backend_and_are_recorded() {
    let (m, t) = record();
    assert_eq!(m.released.load(Ordering::SeqCst), 2, "release_all must be forwarded, not defaulted");
    assert_eq!(m.hidden.load(Ordering::SeqCst), 0, "hide then unhide both forwarded");
    let calls: Vec<_> = t.calls().map(|(_, c)| (c.call.clone(), c.result.clone())).collect();
    let ops: Vec<_> = calls.iter().map(|(c, _)| c.op()).collect();
    assert_eq!(ops, ["element_pid", "element_pid", "hide", "mouse_down", "release_all", "unhide"]);
    assert_eq!(calls[0].1, Outcome::Ok(Ret::MaybePid(Some(MockComputer::PID))));
    assert!(matches!(&calls[1].1, Outcome::Err(e) if e.code == "stale_element"));
    assert_eq!((t.summary().actions, t.summary().observations), (4, 2));
    // Survives a round trip through both layouts.
    let dir = common::scratch("core-additions");
    for sink in [Sink::Dir(dir.join("d")), Sink::Packed(dir.join("p.cutraj"))] {
        t.save(&sink).unwrap();
        let path = match &sink {
            Sink::Dir(p) | Sink::Packed(p) => p,
            Sink::Memory => unreachable!(),
        };
        assert_eq!(Trajectory::open(path).unwrap().events, t.events);
    }
}

#[test]
fn new_methods_replay() {
    let (_, t) = record();
    let t = Arc::new(t);
    let (b, handle) = ReplayBackend::serve(t.clone(), ReplayOptions::strict());
    session(&b);
    assert!(handle.report().is_exact(), "{:?}", handle.report());
    // A release_all the recording does not have (a frontend shutting down) is harmless.
    b.input.release_all().unwrap();
    assert!(handle.report().is_exact());
    // Low-level detail is part of the match now: a different click count or modifier diverges,
    // even leniently.
    let (b, handle) = ReplayBackend::serve(t.clone(), ReplayOptions::lenient());
    b.apps.hide(MockComputer::PID).unwrap();
    b.input.mouse_down(Point::new(5.0, 6.0), MouseButton::Right, 1, Modifiers::CMD).unwrap();
    assert_eq!(handle.report().divergences.len(), 1);
    b.input.mouse_down(Point::new(6.0, 6.0), MouseButton::Right, 2, Modifiers::CMD).unwrap();
    assert_eq!(handle.report().divergences.len(), 1);

    // Re-executed on a live machine, every new call lands, with its exact arguments.
    let (m, live) = machine(false);
    let mut replayer = Replayer::new(t.clone(), ReplayerOptions { speed: 0.0, ..Default::default() });
    let run = replayer.run(&live);
    assert!(run.completed && run.failures().count() == 0, "{run:?}");
    assert_eq!(m.released.load(Ordering::SeqCst), 1);
    assert!(m.mock.events().contains(&cu_core::mock::InputEvent::MouseDown {
        at: Point::new(5.0, 6.0),
        button: MouseButton::Right,
        click_count: 2,
        modifiers: Modifiers::CMD,
    }));
    // ...and through an exported script, as data and as generated code.
    let script = t.to_script(&ScriptOptions::default());
    assert!(matches!(script.steps[1].op, ScriptOp::Input(_)));
    let back = cu_record::Script::from_json(&script.to_json()).unwrap();
    assert_eq!(back, script);
    let (m, live) = machine(false);
    back.run(&live, 0.0).unwrap();
    assert_eq!(m.released.load(Ordering::SeqCst), 1);
    assert!(format!("{:?}", m.mock.events()).contains("click_count: 2"));
    let code = script.to_rust("replay");
    assert!(
        code.contains("backend.input.mouse_down(Point::new(5.0, 6.0), MouseButton::Right, 2, Modifiers {")
    );
    assert!(code.contains("backend.input.release_all()?;") && code.contains("backend.apps.hide(4242)?;"));
}

#[test]
fn cancelled_is_recorded_replayed_and_stops_a_run() {
    // Recording a cancelled action keeps the error's identity.
    let (_, inner) = machine(true);
    let (b, rec) = RecordingBackend::wrap(inner, Sink::Memory, common::plain()).unwrap();
    b.perform(&Action::key(Key::Tab)).unwrap();
    let err = b.perform(&Action::click(Point::new(1.0, 2.0))).unwrap_err();
    assert!(matches!(err, Error::Cancelled(_)));
    let t = Arc::new(rec.finish().unwrap().trajectory.unwrap());
    let (_, c) = t.calls().last().unwrap();
    assert!(matches!(&c.result, Outcome::Err(e) if e.code == "cancelled" && e.message == "kill switch"));
    assert!(matches!(&c.call, Call::Perform { .. }));
    // The replay backend hands back the same error.
    let (b, _) = ReplayBackend::serve(t.clone(), ReplayOptions::strict());
    b.perform(&Action::key(Key::Tab)).unwrap();
    match b.perform(&Action::click(Point::new(1.0, 2.0))) {
        Err(Error::Cancelled(m)) => assert_eq!(m, "kill switch"),
        other => panic!("expected Cancelled, got {other:?}"),
    }

    // A live run whose action is cancelled stops there, even with stop_on_error off, reports
    // itself cancelled, and releases whatever the driver holds.
    let (_, ok_machine) = machine(false);
    let (b, rec) = RecordingBackend::wrap(ok_machine, Sink::Memory, common::plain()).unwrap();
    for i in 0..4 {
        b.perform(&Action::click(Point::new(f64::from(i), 2.0))).unwrap();
    }
    let t = Arc::new(rec.finish().unwrap().trajectory.unwrap());
    let (m, cancelling) = machine(true);
    let opts = ReplayerOptions { speed: 0.0, stop_on_error: false, ..Default::default() };
    let mut replayer = Replayer::new(t.clone(), opts);
    let run = replayer.run(&cancelling);
    assert!(run.cancelled && !run.completed);
    assert_eq!(run.outcomes.len(), 1);
    assert!(matches!(&run.outcomes[0].status, StepStatus::Failed(e) if e.code == "cancelled"));
    assert_eq!(m.released.load(Ordering::SeqCst), 1);
    // Cancelling through the control handle releases too.
    let (m, live) = machine(false);
    let mut replayer = Replayer::new(t, ReplayerOptions { max_gap: Duration::ZERO, ..Default::default() });
    replayer.control().cancel();
    assert!(replayer.run(&live).cancelled);
    assert_eq!(m.released.load(Ordering::SeqCst), 1);
}
