//! Every defaulted backend-trait method must reach the wrapped backend through the recorder,
//! rather than being answered by the trait's default (`None`, a no-op, `Unsupported`).

mod common;

use std::sync::Arc;

use cu_core::CaptureOptions;
use cu_record::{RecordingBackend, ReplayBackend, ReplayOptions, Sink};
use cu_wait::testing::forwarding::{unforwarded, ForwardingProbe};

#[test]
fn the_recorder_forwards_every_defaulted_method() {
    let probe = ForwardingProbe::new();
    let (backend, recorder) = RecordingBackend::wrap(probe.backend(), Sink::Memory, common::plain()).unwrap();
    assert_eq!(unforwarded(&probe, &backend), Vec::<&str>::new());
    recorder.finish().unwrap();
    // The kill-switch path keeps forwarding after the recording is finished.
    assert_eq!(unforwarded(&probe, &backend), Vec::<&str>::new());
}

#[test]
fn replay_answers_has_permission_from_the_recorded_captures() {
    let record = |capture: bool| {
        let probe = ForwardingProbe::new();
        let (backend, recorder) =
            RecordingBackend::wrap(probe.backend(), Sink::Memory, common::plain()).unwrap();
        if capture {
            backend.screen.capture(&CaptureOptions::default()).unwrap();
        }
        Arc::new(recorder.finish().unwrap().trajectory.unwrap())
    };
    let (with, _) = ReplayBackend::serve(record(true), ReplayOptions::strict());
    assert_eq!(with.screen.has_permission(), Some(true));
    let (without, _) = ReplayBackend::serve(record(false), ReplayOptions::strict());
    assert_eq!(without.screen.has_permission(), None);
}
