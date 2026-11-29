mod common;

use std::sync::Arc;

use common::{record, session, small_frames_mock};
use cu_core::{Action, Backend, ElementId, Error, Point, TreeOptions};
use cu_record::{
    Call, DivergenceKind, Outcome, RecordOptions, RecordingBackend, ReplayBackend, ReplayOptions, Sink,
    Trajectory,
};

fn recorded() -> Arc<Trajectory> {
    Arc::new(record(Sink::Memory, RecordOptions::default()).1.unwrap())
}

/// Calls with timing stripped, for comparing runs.
fn calls(t: &Trajectory) -> Vec<(Call, Outcome)> {
    t.calls().map(|(_, c)| (c.call.clone(), c.result.clone())).collect()
}

/// Run the scripted session against `b`, recording it again.
fn rerecord(b: Backend) -> Trajectory {
    let (rb, rec) = RecordingBackend::wrap(
        b,
        Sink::Memory,
        RecordOptions { context_at_start: false, ..Default::default() },
    )
    .unwrap();
    session(&rb, &rec);
    rec.finish().unwrap().trajectory.unwrap()
}

#[test]
fn strict_replay_reproduces_the_recording_exactly() {
    let original = recorded();
    let (b, handle) = ReplayBackend::serve(original.clone(), ReplayOptions::strict());
    let again = rerecord(b);
    let report = handle.report();
    assert!(report.is_exact(), "{:#?}", report);
    assert!(handle.is_complete());
    // Same calls, same arguments, same results — including frame hashes, tree hashes, and the
    // recorded stale-element error.
    assert_eq!(calls(&again), calls(&original));

    // Determinism: a second replay is identical too.
    handle.reset();
    let (b2, h2) = ReplayBackend::serve(original.clone(), ReplayOptions::strict());
    let third = rerecord(b2);
    assert_eq!(calls(&third), calls(&again));
    assert!(h2.report().is_exact());
}

#[test]
fn replay_needs_no_machine() {
    // Everything comes from the recording: frames decode to the recorded pixels.
    let original = recorded();
    let (b, _) = ReplayBackend::serve(original.clone(), ReplayOptions::strict());
    let f = b.screenshot().unwrap();
    assert_eq!((f.width, f.height), (320, 200));
    assert_eq!(f.to_rgba(), small_frames_mock().backend().screenshot().unwrap().to_rgba());
    let tree = b.accessibility.tree(&TreeOptions::default()).unwrap();
    assert_eq!(tree.app_name, "MockApp");
}

#[test]
fn strict_mismatch_errors_without_advancing() {
    let original = recorded();
    let (b, handle) = ReplayBackend::serve(original, ReplayOptions::strict());
    b.screenshot().unwrap();
    let err = b.perform(&Action::click(Point::new(401.0, 352.0))).unwrap_err();
    assert!(err.to_string().contains("replay divergence"), "{err}");
    let r = handle.report();
    assert_eq!((r.matched, r.divergences.len()), (0, 1));
    assert_eq!(r.divergences[0].kind, DivergenceKind::Mismatch);
    // The right action still matches afterwards.
    b.perform(&Action::click(Point::new(400.0, 352.0))).unwrap();
    assert_eq!(handle.report().matched, 1);
    // Recorded errors are replayed as errors.
    b.perform(&Action::type_text("Sam")).unwrap();
    b.perform(&Action::SetValue { element: ElementId::new("mock:field"), value: "Sam".into() }).unwrap();
    b.perform(&Action::Press { element: ElementId::new("mock:ok"), action: None }).unwrap();
    b.perform(&Action::key("cmd+s".parse::<cu_core::KeyChord>().unwrap())).unwrap();
    let e = b.perform(&Action::Press { element: ElementId::new("mock:gone"), action: None }).unwrap_err();
    assert!(matches!(e, Error::StaleElement(_)));
    b.input.scroll(Some(Point::new(500.0, 500.0)), 0.0, 120.0).unwrap();
    assert!(handle.is_complete());
    // Past the end: strict refuses.
    assert!(b.input.mouse_move(Point::ZERO).is_err());
    assert_eq!(handle.report().divergences.last().unwrap().kind, DivergenceKind::Extra);
}

#[test]
fn lenient_tolerates_jitter_skips_and_extras() {
    let original = recorded();
    let (b, handle) = ReplayBackend::serve(original, ReplayOptions::lenient());
    // Within tolerance, and expressed as a different call form (click vs perform(click)).
    b.input.click(Point::new(402.0, 353.0), cu_core::MouseButton::Left, 1, cu_core::Modifiers::NONE).unwrap();
    // Skip type_text + set_value; press matches via lookahead.
    b.accessibility.perform_action(&ElementId::new("mock:ok"), "AXPress").unwrap();
    let r = handle.report();
    assert_eq!(r.matched, 2);
    assert_eq!(r.divergences.iter().filter(|d| d.kind == DivergenceKind::Skipped).count(), 2);
    // A totally different action is reported but succeeds.
    b.perform(&Action::type_text("unexpected")).unwrap();
    assert_eq!(handle.report().divergences.last().unwrap().kind, DivergenceKind::Mismatch);
    assert_eq!(handle.next_expected().unwrap().op(), "perform");
}

#[test]
fn lenient_synthesizes_unrecorded_queries() {
    // Record only actions plus before-frames: no capture/tree/window calls in the log.
    let mock = small_frames_mock();
    let opts = RecordOptions { record_queries: false, frames_before_actions: true, ..Default::default() };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, opts).unwrap();
    b.accessibility.tree(&TreeOptions::default()).unwrap(); // not recorded
    b.perform(&Action::click(Point::new(340.0, 415.0))).unwrap();
    let t = Arc::new(rec.finish().unwrap().trajectory.unwrap());
    assert!(t.calls().all(|(_, c)| c.call.is_action()));

    let (strict, _) = ReplayBackend::serve(t.clone(), ReplayOptions::strict());
    assert!(matches!(strict.apps.windows(), Err(Error::NotFound(_))));
    assert!(strict.screenshot().is_err());

    let (lenient, handle) = ReplayBackend::serve(t.clone(), ReplayOptions::lenient());
    // From the start-of-recording context snapshot.
    assert_eq!(lenient.apps.windows().unwrap()[0].title, "Mock Window");
    assert_eq!(lenient.apps.frontmost_app().unwrap().name, "MockApp");
    assert_eq!(lenient.screen.displays().unwrap().len(), 1);
    // Before the click there is no frame yet in the timeline...
    lenient.perform(&Action::click(Point::new(340.0, 415.0))).unwrap();
    // ...after it, the before-frame is the latest one.
    assert_eq!(lenient.screenshot().unwrap().width, 320);
    assert_eq!(lenient.input.cursor_position().unwrap(), Point::new(340.0, 415.0));
    assert!(handle.report().divergences.iter().all(|d| d.kind != DivergenceKind::Unanswered));
}

#[test]
fn queries_follow_the_timeline() {
    // Two captures with different pixels around an action: replay serves each in its segment.
    let mock = small_frames_mock();
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, RecordOptions::default()).unwrap();
    let before = b.screenshot().unwrap();
    b.perform(&Action::click(Point::new(1.0, 1.0))).unwrap();
    mock.set_frame(cu_core::mock::MockComputer::test_pattern(16, 10, cu_core::mock::MockComputer::DISPLAY));
    let after = b.screenshot().unwrap();
    let t = Arc::new(rec.finish().unwrap().trajectory.unwrap());

    let (r, _) = ReplayBackend::serve(t, ReplayOptions::strict());
    assert_eq!(r.screenshot().unwrap().width, before.width);
    // Asking again in the same segment repeats the latest answer.
    assert_eq!(r.screenshot().unwrap().width, before.width);
    r.perform(&Action::click(Point::new(1.0, 1.0))).unwrap();
    assert_eq!(r.screenshot().unwrap().to_rgba(), after.to_rgba());
    // Nothing recorded for this query: strict mode says so.
    assert!(matches!(r.accessibility.element(&ElementId::new("x")), Err(Error::NotFound(_))));
}
