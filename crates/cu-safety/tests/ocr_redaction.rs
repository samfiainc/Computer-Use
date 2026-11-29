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

/// A secure-field scan over a tree far deeper than `Element`'s recursive `Drop` survives.
#[test]
fn secure_field_redaction_survives_a_bottomless_tree() {
    use cu_core::{Accessibility, Element, Tree, TreeOptions};
    use std::sync::Arc;
    struct Abyss(MockComputer);
    impl Accessibility for Abyss {
        fn is_trusted(&self) -> bool {
            true
        }
        fn tree(&self, _: &TreeOptions) -> cu_core::Result<Tree> {
            let mut e = Element::new("AXSecureTextField");
            e.frame = Some(Rect::new(300.0, 300.0, 100.0, 20.0));
            for _ in 0..200_000 {
                let mut p = Element::new("AXGroup");
                p.children.push(e);
                e = p;
            }
            Ok(Tree { pid: MockComputer::PID, app_name: "MockApp".into(), root: e, truncated: false })
        }
        fn element_at(&self, p: cu_core::Point) -> cu_core::Result<Element> {
            self.0.element_at(p)
        }
        fn focused_element(&self) -> cu_core::Result<Element> {
            self.0.focused_element()
        }
        fn element(&self, id: &cu_core::ElementId) -> cu_core::Result<Element> {
            self.0.element(id)
        }
        fn perform_action(&self, id: &cu_core::ElementId, a: &str) -> cu_core::Result<()> {
            self.0.perform_action(id, a)
        }
        fn set_value(&self, id: &cu_core::ElementId, v: &str) -> cu_core::Result<()> {
            self.0.set_value(id, v)
        }
        fn focus(&self, id: &cu_core::ElementId) -> cu_core::Result<()> {
            self.0.focus(id)
        }
        fn element_pid(&self, id: &cu_core::ElementId) -> cu_core::Result<Option<cu_core::Pid>> {
            self.0.element_pid(id)
        }
    }
    let mock = MockComputer::new();
    let backend = cu_core::Backend { accessibility: Arc::new(Abyss(mock.clone())), ..mock.backend() };
    let mut policy = Policy::default();
    policy.screenshots.redact_secure_fields = true;
    let guard = GuardedBackend::new(backend, policy).unwrap();
    let frame = guard.backend().screenshot().unwrap();
    let (x, y) = frame.point_to_pixel(cu_core::Point::new(350.0, 310.0));
    assert_eq!(frame.rgba(x as u32, y as u32)[..3], [0, 0, 0]);
}
