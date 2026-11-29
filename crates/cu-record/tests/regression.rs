//! Trajectories as regression tests: replay checks, diffs between runs, fixture helpers.

mod common;

use std::path::PathBuf;

use common::{record, small_frames_mock};
use cu_core::{mock::MockComputer, Action, Point, Rect};
use cu_record::check::{Reference, TextMatch};
use cu_record::{
    testing, Assertions, At, Check, DiffOptions, ElementMatcher, RecordOptions, RecordingBackend, Sink,
    Trajectory, Verdict,
};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v1_0.cutraj")
}

fn bracketed() -> RecordOptions {
    RecordOptions { frames_after_actions: true, ..common::plain() }
}

/// The standard session, but with the screen repainted before the second step.
fn changed_run() -> Trajectory {
    let mock = small_frames_mock();
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, bracketed()).unwrap();
    let s0 = rec.step_begin(Some("fill the form"));
    b.screenshot().unwrap();
    b.perform(&Action::click(Point::new(400.0, 352.0))).unwrap();
    rec.step_end(s0, Some(true), None);
    // The lower-right quarter of the screen turns white.
    let base = MockComputer::test_pattern(320, 200, MockComputer::DISPLAY);
    let mut data = base.data.to_vec();
    for y in 100..200 {
        data[(y * 320 + 160) * 4..(y + 1) * 320 * 4].fill(255);
    }
    mock.set_frame(cu_core::Frame::new(320, 200, 1280, base.format, base.bounds, data));
    let s1 = rec.step_begin(Some("confirm"));
    b.screenshot().unwrap();
    rec.step_end(s1, Some(true), None);
    rec.finish().unwrap().trajectory.unwrap()
}

#[test]
fn the_three_line_fixture_test() {
    let (frame, report) = testing::replay_fixture(fixture(), |b| b.screenshot());
    assert_eq!(frame.unwrap().width, 32);
    assert!(report.divergences.is_empty());
}

#[test]
fn a_fixture_replays_the_session_that_recorded_it() {
    testing::assert_replays_exactly(fixture(), |b| {
        let opts = RecordOptions { context_at_start: false, ..RecordOptions::default() };
        let (b, rec) = RecordingBackend::wrap(b.clone(), Sink::Memory, opts).unwrap();
        common::session(&b, &rec);
    });
    // And assertions hold on the fixture itself.
    let checks = Assertions::parse(
        r#"
        after step 0: exists AXButton[title="OK"]
        after step 0: count AXTextField == 1
        after step 0: no errors
        after action 4: text "OK"
        "#,
    )
    .unwrap();
    checks.evaluate(&testing::open_fixture(fixture()), None).assert_ok();
}

#[test]
fn assertions_pass_fail_and_refuse_to_guess() {
    let t = record(Sink::Memory, bracketed()).1.unwrap();
    let checks = Assertions::parse(
        r#"
        # After the first step the form is filled in and the button is still there.
        after step 0: exists AXButton[title="OK"]
        after step 0: exists AXTextField[value="Sam"]
        after step 0: absent AXSheet
        after step 0: count [role~="AX"] == 4
        after step 0: no errors
        after action 4: text "OK"
        after action 0: screen matches baseline within 0
        at end: region 200,200,600,400 matches baseline within 0.01
        "#,
    )
    .unwrap();
    let report = checks.evaluate(&t, Some(&t));
    report.assert_ok();
    assert!(report.to_string().ends_with("8 of 8 checks passed"), "{report}");

    let failing = Assertions::parse(
        r#"
        after step 0: exists AXButton[title="Cancel"]
        after step 0: absent AXButton
        after step 0: count AXButton == 2
        after action 4: text "Nope"
        at end: no errors
        "#,
    )
    .unwrap();
    let report = failing.evaluate(&t, Some(&t));
    assert_eq!(report.failures().count(), 5, "{report}");
    assert!(report.results.iter().all(|r| matches!(r.verdict, Verdict::Fail(_))), "{report}");
    assert!(
        report.to_string().contains("press_action failed") || report.to_string().contains("failed at seq")
    );
    assert!(std::panic::catch_unwind(|| report.assert_ok()).is_err());

    // Nothing observed there, or no such place: inconclusive, which is not a pass.
    let blind = Assertions::new()
        .after_action(3) // followed directly by the next action
        .exists(ElementMatcher::role("AXButton"))
        .text("OK")
        .after_step(7)
        .no_errors()
        .after_action(99)
        .absent(ElementMatcher::role("AXSheet"))
        .after_step(0)
        .screen_matches_baseline(0.0); // evaluated without a baseline below
    let report = blind.evaluate(&t, None);
    assert_eq!(report.results.len(), 5);
    assert!(report.results.iter().all(|r| matches!(r.verdict, Verdict::Inconclusive(_))), "{report}");
    assert!(!report.is_ok());
    // Without stored trees, element checks cannot look either.
    let opts = RecordOptions { trees: cu_record::TreeCapture::HashOnly, ..common::plain() };
    let hashed = record(Sink::Memory, opts).1.unwrap();
    let report = Assertions::new().after_step(0).exists(ElementMatcher::any()).evaluate(&hashed, None);
    assert!(matches!(report.results[0].verdict, Verdict::Inconclusive(_)));
}

#[test]
fn screen_regions_are_compared_against_a_baseline() {
    let baseline = record(Sink::Memory, bracketed()).1.unwrap();
    let new = changed_run();
    let checks = Assertions::new()
        .after_step(0)
        // Top-left quarter: untouched. (Regions are in points; the screen is 1280x800.)
        .region_matches_baseline(Rect::new(0.0, 0.0, 640.0, 400.0), 0.0)
        // Bottom-right quarter: repainted.
        .region_matches_baseline(Rect::new(640.0, 400.0, 640.0, 400.0), 0.05)
        .screen_matches_baseline(0.01)
        .screen_matches_baseline(0.5)
        // Before the change everything matches.
        .after_action(0)
        .screen_matches_baseline(0.0)
        // Entirely off screen.
        .region_matches_baseline(Rect::new(5000.0, 5000.0, 10.0, 10.0), 1.0);
    let report = checks.evaluate(&new, Some(&baseline));
    let verdicts: Vec<_> = report.results.iter().map(|r| &r.verdict).collect();
    assert!(matches!(verdicts[0], Verdict::Pass), "{report}");
    assert!(matches!(verdicts[1], Verdict::Fail(why) if why.contains("exceeds 0.05")), "{report}");
    assert!(matches!(verdicts[2], Verdict::Fail(_)), "{report}");
    assert!(matches!(verdicts[3], Verdict::Pass), "{report}");
    assert!(matches!(verdicts[4], Verdict::Pass), "{report}");
    assert!(matches!(verdicts[5], Verdict::Inconclusive(why) if why.contains("overlap")), "{report}");
    // An explicit reference frame instead of a baseline trajectory.
    let white = cu_core::Frame::new(
        4,
        4,
        16,
        cu_core::PixelFormat::Bgra8,
        Rect::new(640.0, 400.0, 640.0, 400.0),
        vec![255u8; 64],
    );
    let explicit = Assertions::new().after_step(0).screen_matches(
        Some(Rect::new(700.0, 450.0, 500.0, 300.0)),
        white.clone(),
        0.0,
    );
    explicit.evaluate(&new, None).assert_ok();
    assert_eq!(
        explicit.items[0].check,
        Check::Screen {
            region: Some(Rect::new(700.0, 450.0, 500.0, 300.0)),
            reference: Reference::Frame(white),
            tolerance: 0.0
        }
    );
}

#[test]
fn checks_run_against_a_live_backend_too() {
    let mock = small_frames_mock();
    let b = mock.backend();
    let exists = |m: ElementMatcher| Check::Exists(m).eval_live(&b, None);
    assert_eq!(exists(ElementMatcher::role("AXButton").title("OK")), Verdict::Pass);
    assert!(matches!(exists(ElementMatcher::role("AXSheet")), Verdict::Fail(_)));
    assert_eq!(Check::Count(ElementMatcher::any().label_contains("o"), 2).eval_live(&b, None), Verdict::Pass);
    assert_eq!(Check::Text("OK".into()).eval_live(&b, None), Verdict::Pass);
    let frame = b.screenshot().unwrap();
    let screen = Check::Screen { region: None, reference: Reference::Baseline, tolerance: 0.0 };
    assert_eq!(screen.eval_live(&b, Some(&frame)), Verdict::Pass);
    assert!(matches!(screen.eval_live(&b, None), Verdict::Inconclusive(_)));
    mock.set_trusted(false);
    assert!(matches!(exists(ElementMatcher::any()), Verdict::Inconclusive(_)));
    assert!(matches!(Check::NoErrors.eval_live(&b, None), Verdict::Inconclusive(_)));
    // The matcher's fields are plain data, for callers that build them from configuration.
    let m = ElementMatcher { title: Some(TextMatch::Contains("O".into())), ..ElementMatcher::default() };
    assert_eq!(m.to_string(), "[title~=\"O\"]");
    assert_eq!(At::Action(3).to_string(), "after action 3");
}

#[test]
fn two_runs_of_the_same_script_diff_clean_and_divergence_is_located() {
    let a = record(Sink::Memory, bracketed()).1.unwrap();
    let b = record(Sink::Memory, bracketed()).1.unwrap();
    let d = a.diff(&b, &DiffOptions::default());
    assert!(d.is_equivalent(), "{d}");
    assert_eq!((d.actions_a, d.matched), (7, 7));
    // Against the run whose screen changed and whose script stops early.
    let d = a.diff(&changed_run(), &DiffOptions::default());
    assert!(!d.is_equivalent());
    assert_eq!(d.matched, 1);
    assert_eq!(d.structural.len(), 6, "{d}");
    // Saved and reloaded trajectories diff the same as in-memory ones.
    let dir = common::scratch("diff");
    a.save(&Sink::Packed(dir.join("a.cutraj"))).unwrap();
    let reloaded = Trajectory::open(dir.join("a.cutraj")).unwrap();
    assert!(a.diff(&reloaded, &DiffOptions::default()).is_equivalent());
    assert!(reloaded.diff(&b, &DiffOptions::default()).is_equivalent());
}
