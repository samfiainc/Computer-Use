mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{record, small_frames_mock};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Action, Element, ElementId, Point, Rect, Tree, TreeOptions};
use cu_record::{
    OnMismatch, RecordOptions, RecordingBackend, Replayer, ReplayerOptions, Sink, StepStatus, Trajectory,
    Verify,
};

fn fast() -> ReplayerOptions {
    ReplayerOptions { speed: 0.0, ..Default::default() }
}

#[test]
fn replays_actions_onto_a_fresh_machine() {
    let (original_mock, t) = record(Sink::Memory, common::plain());
    let t = Arc::new(t.unwrap());
    let target = small_frames_mock();
    let mut r = Replayer::new(t.clone(), fast());
    assert_eq!(r.steps().len(), 7);
    let run = r.run(&target.backend());
    assert!(run.completed, "{run:#?}");
    // The recorded failing press is skipped by default, everything else succeeds.
    let statuses: Vec<_> = run.outcomes.iter().map(|o| matches!(o.status, StepStatus::Ok)).collect();
    assert_eq!(statuses, [true, true, true, true, true, false, true]);
    assert!(matches!(run.outcomes[5].status, StepStatus::Skipped(_)));
    // The target machine received exactly the input the original did (minus the failed press,
    // which never reached the original's event log either).
    assert_eq!(target.events(), original_mock.events());
    assert!(r.is_done());
}

#[test]
fn re_resolves_stale_element_ids() {
    let (_, t) = record(Sink::Memory, common::plain());
    let t = Arc::new(t.unwrap());
    // Same UI, but every element id is different (a fresh process mints new handles).
    let target = small_frames_mock();
    let mut tree = target.backend().accessibility.tree(&TreeOptions::default()).unwrap();
    fn rename(e: &mut Element) {
        if let Some(id) = &e.id {
            e.id = Some(ElementId::new(id.as_str().replace("mock:", "live:")));
        }
        e.children.iter_mut().for_each(rename);
    }
    rename(&mut tree.root);
    target.set_tree(tree);

    let mut r = Replayer::new(t.clone(), fast());
    let run = r.run(&target.backend());
    assert!(run.completed, "{run:#?}");
    let resolved: Vec<_> = run.outcomes.iter().filter_map(|o| o.re_resolved.clone()).collect();
    assert_eq!(
        resolved,
        [
            (ElementId::new("mock:field"), ElementId::new("live:field")),
            (ElementId::new("mock:ok"), ElementId::new("live:ok"))
        ]
    );
    assert!(target
        .events()
        .contains(&InputEvent::ElementAction { id: ElementId::new("live:ok"), action: "AXPress".into() }));

    // Without re-resolution the stale id fails and stops the run.
    let target2 = small_frames_mock();
    let mut t2 = target2.backend().accessibility.tree(&TreeOptions::default()).unwrap();
    rename(&mut t2.root);
    target2.set_tree(t2);
    let mut r = Replayer::new(t, ReplayerOptions { re_resolve: false, ..fast() });
    let run = r.run(&target2.backend());
    assert!(!run.completed);
    assert!(
        matches!(&run.outcomes.last().unwrap().status, StepStatus::Failed(e) if e.code == "stale_element")
    );
}

#[test]
fn retargets_points_when_elements_move() {
    // Record a click on the OK button's centre.
    let mock = small_frames_mock();
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, common::plain()).unwrap();
    b.accessibility.tree(&TreeOptions::default()).unwrap();
    b.perform(&Action::click(Point::new(340.0, 415.0))).unwrap();
    let t = Arc::new(rec.finish().unwrap().trajectory.unwrap());

    // On the target the window moved 100pt right and 50pt down.
    let target = small_frames_mock();
    let mut tree: Tree = target.backend().accessibility.tree(&TreeOptions::default()).unwrap();
    fn shift(e: &mut Element) {
        if let Some(f) = &mut e.frame {
            *f = Rect::new(f.x + 100.0, f.y + 50.0, f.width, f.height);
        }
        e.children.iter_mut().for_each(shift);
    }
    shift(&mut tree.root);
    target.set_tree(tree);

    let mut r = Replayer::new(t, ReplayerOptions { retarget_points: true, ..fast() });
    let run = r.run(&target.backend());
    assert_eq!(run.outcomes[0].retargeted, Some((Point::new(340.0, 415.0), Point::new(440.0, 465.0))));
    assert_eq!(target.events()[0], InputEvent::MouseMove(Point::new(440.0, 465.0)));
}

#[test]
fn verification_gates_steps() {
    let opts = RecordOptions { frames_before_actions: true, ..common::plain() };
    let (_, t) = record(Sink::Memory, opts);
    let t = Arc::new(t.unwrap());
    let verify =
        Verify { timeout: Duration::from_millis(50), poll: Duration::from_millis(10), ..Default::default() };

    // Matching screen and tree: passes on the first attempt.
    let target = small_frames_mock();
    let mut r = Replayer::new(t.clone(), ReplayerOptions { verify: Some(verify.clone()), ..fast() });
    let run = r.run(&target.backend());
    assert!(run.completed, "{run:#?}");
    let v = run.outcomes[0].verify.as_ref().unwrap();
    assert_eq!((v.passed, v.attempts, v.frame_diff), (true, 1, Some(0.0)));

    // A different screen: verification fails, nothing is executed.
    let other = MockComputer::new();
    other.set_frame(cu_core::Frame::new(
        320,
        200,
        1280,
        cu_core::PixelFormat::Bgra8,
        MockComputer::DISPLAY,
        vec![0u8; 320 * 200 * 4],
    ));
    let mut r = Replayer::new(t.clone(), ReplayerOptions { verify: Some(verify.clone()), ..fast() });
    let run = r.run(&other.backend());
    assert!(!run.completed);
    assert_eq!(run.outcomes.len(), 1);
    assert_eq!(run.outcomes[0].status, StepStatus::VerifyFailed);
    assert!(run.outcomes[0].verify.as_ref().unwrap().attempts > 1, "polled until timeout");
    assert!(other.events().is_empty());

    // Warn mode executes anyway.
    let mut r = Replayer::new(
        t,
        ReplayerOptions { verify: Some(Verify { on_mismatch: OnMismatch::Warn, ..verify }), ..fast() },
    );
    let run = r.run(&other.backend());
    assert!(run.completed);
    assert!(run
        .outcomes
        .iter()
        .all(|o| o.verify.as_ref().is_some_and(|v| !v.passed) || !matches!(o.status, StepStatus::Ok)));
}

#[test]
fn speed_step_pause_and_cancel() {
    // Three actions 100ms apart.
    let mock = MockComputer::new();
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, common::plain()).unwrap();
    for i in 0..3 {
        b.input.mouse_move(Point::new(f64::from(i), 0.0)).unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }
    let t: Arc<Trajectory> = Arc::new(rec.finish().unwrap().trajectory.unwrap());

    // Real time takes ~200ms; 10x takes ~20ms.
    // (MockComputer::new builds a large test pattern; keep it out of the timing.)
    let (m1, m2) = (MockComputer::new().backend(), MockComputer::new().backend());
    let start = Instant::now();
    Replayer::new(t.clone(), ReplayerOptions { speed: 1.0, ..Default::default() }).run(&m1);
    let real = start.elapsed();
    let start = Instant::now();
    Replayer::new(t.clone(), ReplayerOptions { speed: 10.0, ..Default::default() }).run(&m2);
    let fast = start.elapsed();
    assert!(real >= Duration::from_millis(190), "{real:?}");
    // Relative to the real-time run, not an absolute bound: a loaded hosted runner oversleeps
    // every wait (10 ms ones by up to ~80 ms on macOS CI), so the ratio is not 10. Running at
    // 10x must still save at least half of the ~200 ms of recorded gaps.
    assert!(real.saturating_sub(fast) >= Duration::from_millis(100), "{fast:?} at 10x vs {real:?} at 1x");

    // Manual stepping.
    let target = MockComputer::new();
    let mut r = Replayer::new(t.clone(), ReplayerOptions { speed: 0.0, ..Default::default() });
    r.step(&target.backend()).unwrap();
    assert_eq!(target.events().len(), 1);
    r.seek(2);
    r.step(&target.backend()).unwrap();
    assert_eq!(target.events()[1], InputEvent::MouseMove(Point::new(2.0, 0.0)));
    assert!(r.step(&target.backend()).is_none());

    // Pause from another thread, single-step, then cancel.
    let target = MockComputer::new();
    let mut r = Replayer::new(t, ReplayerOptions { speed: 0.0, ..Default::default() });
    let ctl = r.control();
    ctl.pause();
    let backend = target.backend();
    let worker = std::thread::spawn(move || r.run(&backend));
    std::thread::sleep(Duration::from_millis(50));
    assert!(target.events().is_empty(), "paused before the first step");
    ctl.step_once();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(target.events().len(), 1);
    ctl.cancel();
    let run = worker.join().unwrap();
    assert!(run.cancelled && !run.completed);
    assert_eq!(run.outcomes.len(), 1);
}
