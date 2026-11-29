#![allow(dead_code)]

use std::path::PathBuf;

use cu_core::{mock::MockComputer, Action, Backend, CaptureOptions, ElementId, KeyChord, Point, TreeOptions};
use cu_record::{RecordOptions, Recorder, RecordingBackend, Sink, Trajectory};

/// A fresh scratch directory under the crate's target dir.
pub fn scratch(name: &str) -> PathBuf {
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("cu-record-tests"));
    let dir = base.join("cu-record").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A representative agent session: observe, think, act through every trait.
pub fn session(b: &Backend, rec: &Recorder) {
    let s0 = rec.step_begin(Some("fill the form"));
    rec.reasoning("The name field is empty; fill it, then press OK.");
    b.screenshot().unwrap();
    b.accessibility.tree(&TreeOptions::default()).unwrap();
    b.perform(&Action::click(Point::new(400.0, 352.0))).unwrap();
    b.perform(&Action::type_text("Sam")).unwrap();
    b.perform(&Action::SetValue { element: ElementId::new("mock:field"), value: "Sam".into() }).unwrap();
    rec.step_end(s0, Some(true), None);

    let s1 = rec.step_begin(Some("confirm"));
    b.screenshot().unwrap();
    b.accessibility.tree(&TreeOptions::default()).unwrap();
    b.perform(&Action::Press { element: ElementId::new("mock:ok"), action: None }).unwrap();
    b.perform(&Action::key("cmd+s".parse::<KeyChord>().unwrap())).unwrap();
    let frame = b.screen.capture(&CaptureOptions::default()).unwrap();
    b.recognize_text(&frame).unwrap();
    b.apps.windows().unwrap();
    // A failing call is recorded with its error.
    assert!(b.perform(&Action::Press { element: ElementId::new("mock:gone"), action: None }).is_err());
    b.input.scroll(Some(Point::new(500.0, 500.0)), 0.0, 120.0).unwrap();
    rec.note("done");
    rec.step_end(s1, Some(true), Some("saved"));
}

/// Record [`session`] against a fresh mock into `sink`.
pub fn record(sink: Sink, opts: RecordOptions) -> (MockComputer, Option<Trajectory>) {
    let mock = small_frames_mock();
    let (b, rec) = RecordingBackend::wrap(mock.backend(), sink, opts).unwrap();
    session(&b, &rec);
    let summary = rec.finish().unwrap();
    (mock, summary.trajectory)
}

/// Default options, but keeping typed text: for sessions that are re-executed or exported.
pub fn plain() -> RecordOptions {
    RecordOptions { redaction: cu_record::Redaction::keep_text(), ..RecordOptions::default() }
}

pub fn small_frames_mock() -> MockComputer {
    let mock = MockComputer::new();
    mock.set_frame(MockComputer::test_pattern(320, 200, MockComputer::DISPLAY));
    mock
}
