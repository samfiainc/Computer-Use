//! OCR through the guard drops text where a screenshot would be blacked out, whatever frame
//! it is given: the frame may not have come through the guard's own capture.

use cu_core::mock::MockComputer;
use cu_core::{Rect, TextRegion};
use cu_safety::{GuardedBackend, Policy};

fn region(text: &str, bounds: Rect) -> TextRegion {
    TextRegion { text: text.into(), bounds, confidence: 1.0 }
}

#[test]
fn text_inside_denied_windows_is_dropped_from_ocr_results() {
    let mock = MockComputer::new();
    mock.set_text(vec![
        region("inside the denied window", Rect::new(300.0, 300.0, 100.0, 20.0)),
        region("NaN text", Rect::new(f64::NAN, 0.0, 10.0, 10.0)),
        region("menu bar", Rect::new(10.0, 2.0, 40.0, 14.0)),
    ]);
    let mut policy = Policy::default();
    policy.apps.deny = vec!["MockApp".into()];
    let guard = GuardedBackend::new(mock.backend(), policy).unwrap();
    // A frame that never went through the guard's capture (so it is not blacked out).
    let unguarded = mock.backend().screenshot().unwrap();
    let texts: Vec<_> =
        guard.backend().recognize_text(&unguarded).unwrap().into_iter().map(|r| r.text).collect();
    assert_eq!(texts, ["menu bar"]);
}

#[test]
fn ocr_is_untouched_without_redaction_rules() {
    let mock = MockComputer::new();
    let guard = GuardedBackend::new(mock.backend(), Policy::default()).unwrap();
    let frame = mock.backend().screenshot().unwrap();
    assert_eq!(guard.backend().recognize_text(&frame).unwrap().len(), 1);
}
