//! Frozen on-disk fixtures: files written by earlier format versions must load forever.
//!
//! `fixtures/v1_0.cutraj` and `fixtures/v1_0_dir/` were written by format 1.0 (the first release),
//! `fixtures/v1_1*` by format 1.1 (delta frames, redaction markers, newer calls). None of them
//! may ever be regenerated: they are the proof that old files still load. To add a fixture for a newer minor version, run
//! `CU_RECORD_WRITE_FIXTURES=<name> cargo test -p cu-record --test fixtures -- --ignored`.

mod common;

use std::path::PathBuf;

use cu_core::mock::MockComputer;
use cu_record::{RecordOptions, RecordingBackend, Sink};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

#[test]
#[ignore = "writes fixture files into the source tree"]
fn write_fixtures() {
    let Ok(name) = std::env::var("CU_RECORD_WRITE_FIXTURES") else { return };
    for sink in [
        Sink::Packed(fixtures().join(format!("{name}.cutraj"))),
        Sink::Dir(fixtures().join(format!("{name}_dir"))),
    ] {
        let mock = MockComputer::new();
        mock.set_frame(MockComputer::test_pattern(32, 20, MockComputer::DISPLAY));
        let opts = RecordOptions { title: Some(format!("fixture {name}")), ..RecordOptions::default() };
        let (b, rec) = RecordingBackend::wrap(mock.backend(), sink, opts).unwrap();
        common::session(&b, &rec);
        extras(&mock, &b);
        rec.finish().unwrap();
    }
}

/// The frame captured by step `i` of [`extras`]: a flat 160x96 screen (a 3x2 grid of delta
/// tiles) with one pixel that differs per step.
fn changed_frame(i: u8) -> cu_core::Frame {
    let mut data = vec![0x80u8; 160 * 96 * 4];
    let at = (40 * 160 + 100 + usize::from(i)) * 4;
    data[at..at + 4].copy_from_slice(&[i, 1, 2, 255]);
    cu_core::Frame::new(160, 96, 640, cu_core::PixelFormat::Bgra8, MockComputer::DISPLAY, data)
}

/// What format 1.1 added: delta frames and the newer calls.
fn extras(mock: &MockComputer, b: &cu_core::Backend) {
    for i in 1..=3 {
        mock.set_frame(changed_frame(i));
        b.screenshot().unwrap();
    }
    let at = cu_core::Point::new(1.0, 2.0);
    b.input.mouse_down(at, cu_core::MouseButton::Left, 2, cu_core::Modifiers::SHIFT).unwrap();
    b.input.release_all().unwrap();
    assert!(b.apps.hide(MockComputer::PID).is_err());
    b.accessibility.element_pid(&cu_core::ElementId::new("mock:ok")).unwrap();
}

/// Everything a 1.1 reader could do with the 1.1 fixtures must keep working.
fn check_v1_1(t: cu_record::Trajectory) {
    use cu_record::{Call, Outcome, Ret};
    assert!(t.recovery.is_clean() && t.recovery.clean_end, "{:?}", t.recovery);
    assert_eq!((t.header.version, t.header.minor), (1, 1));
    assert_eq!(t.header.meta["redaction"]["typed_text"], "hash");
    let s = t.summary();
    assert_eq!((s.actions, s.steps, s.errors), (10, 2, 2), "{s}");
    assert_eq!((s.unique_frames, s.stored_frames), (4, 4));
    // The last two captures are stored as deltas and decode to the exact pixels.
    let frames: Vec<_> = t.frames().map(|f| f.frame.unwrap()).collect();
    assert_eq!(frames.len(), 7);
    for (i, f) in (1..=3).zip(&frames[4..]) {
        assert_eq!(&f.data[..], &changed_frame(i).data[..]);
    }
    let ops: Vec<_> = t.calls().map(|(_, c)| c.call.op()).collect();
    assert_eq!(ops[ops.len() - 4..], ["mouse_down", "release_all", "hide", "element_pid"]);
    let (_, last) = t.calls().last().unwrap();
    assert_eq!(last.result, Outcome::Ok(Ret::MaybePid(None)));
    // Typed text was recorded as a hash marker, and the same session still replays exactly.
    assert!(t.calls().any(|(_, c)| matches!(&c.call,
        Call::Perform { action: cu_core::Action::TypeText { text } } if text.starts_with("[redacted:"))));
    let t = std::sync::Arc::new(t);
    let (b, handle) = cu_record::ReplayBackend::serve(t.clone(), cu_record::ReplayOptions::strict());
    let opts = RecordOptions { context_at_start: false, ..RecordOptions::default() };
    let (b, rec) = RecordingBackend::wrap(b, Sink::Memory, opts).unwrap();
    common::session(&b, &rec);
    for _ in 0..3 {
        b.screenshot().unwrap();
    }
    let at = cu_core::Point::new(1.0, 2.0);
    b.input.mouse_down(at, cu_core::MouseButton::Left, 2, cu_core::Modifiers::SHIFT).unwrap();
    b.input.release_all().unwrap();
    assert!(b.apps.hide(MockComputer::PID).is_err());
    assert_eq!(b.accessibility.element_pid(&cu_core::ElementId::new("mock:ok")).unwrap(), None);
    assert!(handle.report().is_exact(), "{:?}", handle.report());
}

#[test]
fn v1_1_packed_fixture_loads_forever() {
    check_v1_1(cu_record::Trajectory::open(fixtures().join("v1_1.cutraj")).unwrap());
}

#[test]
fn v1_1_dir_fixture_loads_forever() {
    let dir = fixtures().join("v1_1_dir");
    assert!(std::fs::read_dir(dir.join("frames"))
        .unwrap()
        .any(|f| f.unwrap().path().extension().unwrap() == "delta"));
    check_v1_1(cu_record::Trajectory::open(dir).unwrap());
}

/// Everything a 1.0 reader could do with these files must keep working.
fn check_v1_0(t: cu_record::Trajectory) {
    use cu_record::{Call, Outcome, Ret};
    assert!(t.recovery.is_clean() && t.recovery.clean_end, "{:?}", t.recovery);
    assert_eq!((t.header.version, t.header.minor), (1, 0));
    assert_eq!(t.header.title.as_deref(), Some("fixture v1_0"));
    let s = t.summary();
    assert_eq!((s.actions, s.steps, s.errors), (7, 2, 1), "{s}");
    assert_eq!((s.unique_frames, s.stored_frames, s.trees), (1, 1, 2));
    let mut frames = 0;
    let mut trees = 0;
    for (_, c) in t.calls() {
        match &c.result {
            Outcome::Ok(Ret::Frame(f)) => {
                let frame = t.frame(f).unwrap();
                let expect = MockComputer::test_pattern(32, 20, MockComputer::DISPLAY);
                assert_eq!(&frame.data[..], &expect.data[..]);
                frames += 1;
            }
            Outcome::Ok(Ret::Tree(r)) => {
                assert_eq!(t.tree(r).unwrap().app_name, "MockApp");
                trees += 1;
            }
            _ => {}
        }
    }
    assert_eq!((frames, trees), (3, 2));
    assert!(t.calls().any(|(_, c)| matches!(&c.call, Call::Perform { .. })));
    // The recording still replays: the same session against the replay backend is exact.
    let (b, handle) =
        cu_record::ReplayBackend::serve(std::sync::Arc::new(t), cu_record::ReplayOptions::strict());
    let opts = RecordOptions { context_at_start: false, ..RecordOptions::default() };
    let (b, rec) = RecordingBackend::wrap(b, Sink::Memory, opts).unwrap();
    common::session(&b, &rec);
    assert!(handle.report().is_exact(), "{:?}", handle.report());
}

#[test]
fn v1_0_packed_fixture_loads_forever() {
    check_v1_0(cu_record::Trajectory::open(fixtures().join("v1_0.cutraj")).unwrap());
}

#[test]
fn v1_0_dir_fixture_loads_forever() {
    check_v1_0(cu_record::Trajectory::open(fixtures().join("v1_0_dir")).unwrap());
}
