//! Frozen on-disk fixtures: files written by earlier format versions must load forever.
//!
//! `fixtures/v1_0.cutraj` and `fixtures/v1_0_dir/` were written by format 1.0 (the first release)
//! and must never be regenerated. To add a fixture for a newer minor version, run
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
        rec.finish().unwrap();
    }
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
