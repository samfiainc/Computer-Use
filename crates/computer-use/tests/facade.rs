//! Every facade method, exercised over the in-memory mock.

use std::time::{Duration, Instant};

use computer_use::core::mock::{InputEvent, MockComputer};
use computer_use::core::{
    Action, AppInfo, CaptureOptions, CaptureTarget, Element, ElementId, Key, Modifiers, MouseButton,
    Permission, Rect, TextRegion, Tree, TreeTarget, WindowId, WindowInfo,
};
use computer_use::{Computer, Error, Mode, PermissionScope, PermissionState, Point, SettleOptions, Target};

const OK: &str = r#"button[title="OK"]"#;
const FIELD: &str = r#"textfield[description="Name"]"#;
const OK_CENTER: Point = Point::new(340.0, 415.0);
const FIELD_CENTER: Point = Point::new(400.0, 352.0);

fn computer() -> (Computer, MockComputer) {
    let computer = Computer::mock();
    let mock = computer.mock_computer().expect("mock mode").clone();
    (computer, mock)
}

fn click_events(at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Vec<InputEvent> {
    let mut events = vec![InputEvent::MouseMove(at)];
    for n in 1..=count {
        events.push(InputEvent::MouseDown { at, button, click_count: n, modifiers });
        events.push(InputEvent::MouseUp { at, button, click_count: n, modifiers });
    }
    events
}

fn left_click(at: Point) -> Vec<InputEvent> {
    click_events(at, MouseButton::Left, 1, Modifiers::NONE)
}

#[test]
fn computer_is_send_sync_and_clones_share_state() {
    fn assert_send_sync<T: Send + Sync + Clone>() {}
    assert_send_sync::<Computer>();

    let (computer, _) = computer();
    let clone = computer.clone();
    computer.observe();
    assert!(clone.last_observation().is_some());
    assert_eq!(computer.mode(), Mode::Mock);
    assert!(computer.system().is_none());
    assert!(format!("{computer:?}").contains("Mock"));
}

#[test]
fn from_backend_wraps_any_backend() {
    let mock = MockComputer::new();
    let computer = Computer::from_backend(mock.backend());
    assert_eq!(computer.mode(), Mode::Custom);
    assert!(computer.mock_computer().is_none());
    computer.click((1.0, 2.0)).unwrap();
    assert_eq!(mock.events(), left_click(Point::new(1.0, 2.0)));
    assert_eq!(computer.permissions().scope, PermissionScope::Delegated);
    assert_eq!(computer.permissions().screen_recording, PermissionState::Unknown);
}

// --------------------------------------------------------------------- screen

#[test]
fn screenshot_returns_frame_and_encoded_bytes() {
    let (computer, _) = computer();
    let shot = computer.screenshot().unwrap();
    assert_eq!((shot.frame.width, shot.frame.height), (2560, 1600));
    assert_eq!((shot.width(), shot.height()), (2560, 1600));
    assert_eq!(shot.mime(), "image/png");
    assert_eq!(&shot.bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert!(shot.data_url().starts_with("data:image/png;base64,"));
    assert_eq!(computer_use::image::base64::decode(&shot.base64()).unwrap(), shot.bytes);

    // Encoded pixels map back to global points (the mock display is 1280x800 at 2x).
    assert_eq!(shot.to_point(1280.0, 800.0), Point::new(640.0, 400.0));
    assert_eq!(shot.from_point(Point::new(640.0, 400.0)), (1280.0, 800.0));

    // The encoded image decodes back to the captured pixels.
    let decoded = computer_use::image::decode::decode(&shot.bytes).unwrap();
    assert_eq!(decoded.rgba(17, 5), shot.frame.rgba(17, 5));
}

#[test]
fn screenshot_encode_options_shrink_for_models() {
    use computer_use::image::{EncodeOptions, Fit, Format};
    let computer = Computer::builder()
        .mock()
        .encode(EncodeOptions::jpeg(70).with_fit(Fit::max_dimension(640)))
        .build()
        .unwrap();
    let shot = computer.screenshot().unwrap();
    assert_eq!(shot.format(), Format::Jpeg);
    assert_eq!((shot.width(), shot.height()), (640, 400));
    assert_eq!(shot.frame.width, 2560, "the raw frame stays at native size");
    // A model's click on the shrunken image lands on the right global point.
    assert_eq!(shot.to_point(320.0, 200.0), Point::new(640.0, 400.0));
}

#[test]
fn screenshot_targets_and_save() {
    let (computer, _) = computer();
    assert_eq!(computer.displays().unwrap().len(), 1);
    let frame = computer.capture(&CaptureOptions::default()).unwrap();
    assert_eq!(frame.bounds, MockComputer::DISPLAY);

    // The mock serves its one frame for every target, but still validates the target.
    let region = computer.screenshot_region(Rect::new(100.0, 100.0, 50.0, 40.0)).unwrap();
    assert_eq!(region.mime(), "image/png");
    assert!(matches!(
        computer.screenshot_region(Rect::new(0.0, 0.0, 0.0, 0.0)),
        Err(Error::InvalidArgument(_))
    ));
    assert!(computer.screenshot_window(WindowId(1)).is_ok());
    assert!(matches!(computer.screenshot_window(WindowId(77)), Err(Error::NotFound(_))));
    let explicit = computer
        .screenshot_with(
            &CaptureOptions::target(CaptureTarget::MainDisplay),
            &computer_use::image::EncodeOptions::qoi(),
        )
        .unwrap();
    assert_eq!(&explicit.bytes[..4], b"qoif");

    let path = std::env::temp_dir().join(format!("computer-use-test-{}.png", std::process::id()));
    region.save(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), region.bytes);
    std::fs::remove_file(&path).unwrap();
}

// ---------------------------------------------------------------------- input

#[test]
fn click_accepts_points_selectors_elements_and_text() {
    let (computer, mock) = computer();

    computer.click((10.0, 20.0)).unwrap();
    assert_eq!(mock.take_events(), left_click(Point::new(10.0, 20.0)));
    computer.click(Point::new(1.5, 2.5)).unwrap();
    assert_eq!(mock.take_events(), left_click(Point::new(1.5, 2.5)));
    computer.click((30, 40)).unwrap();
    assert_eq!(mock.take_events(), left_click(Point::new(30.0, 40.0)));

    computer.click(OK).unwrap();
    assert_eq!(mock.take_events(), left_click(OK_CENTER));
    computer.click(String::from(FIELD)).unwrap();
    assert_eq!(mock.take_events(), left_click(FIELD_CENTER));

    computer.click(ElementId::new("mock:ok")).unwrap();
    assert_eq!(mock.take_events(), left_click(OK_CENTER));

    // The mock's OCR reports "OK" at (330, 408, 20x14).
    computer.click(Target::text("ok")).unwrap();
    assert_eq!(mock.take_events(), left_click(Point::new(340.0, 415.0)));
    computer.click_text("OK").unwrap();
    assert_eq!(mock.take_events().len(), 3);

    let found = computer.find(OK).unwrap();
    computer.click(found.target().unwrap()).unwrap();
    assert_eq!(mock.take_events(), left_click(OK_CENTER));
    computer.click(Rect::new(0.0, 0.0, 10.0, 10.0)).unwrap();
    assert_eq!(mock.take_events(), left_click(Point::new(5.0, 5.0)));
}

#[test]
fn click_variants() {
    let (computer, mock) = computer();
    computer.double_click(OK).unwrap();
    assert_eq!(mock.take_events(), click_events(OK_CENTER, MouseButton::Left, 2, Modifiers::NONE));
    computer.right_click(OK).unwrap();
    assert_eq!(mock.take_events(), click_events(OK_CENTER, MouseButton::Right, 1, Modifiers::NONE));
    computer.click_with(OK, MouseButton::Middle, 3, Modifiers::SHIFT).unwrap();
    assert_eq!(mock.take_events(), click_events(OK_CENTER, MouseButton::Middle, 3, Modifiers::SHIFT));
    // A count of zero still clicks once.
    computer.click_with((1.0, 1.0), MouseButton::Left, 0, Modifiers::NONE).unwrap();
    assert_eq!(mock.take_events(), left_click(Point::new(1.0, 1.0)));
}

#[test]
fn move_scroll_and_drag() {
    let (computer, mock) = computer();
    computer.move_to(OK).unwrap();
    assert_eq!(mock.take_events(), [InputEvent::MouseMove(OK_CENTER)]);
    assert_eq!(computer.cursor().unwrap(), OK_CENTER);

    computer.scroll(0.0, 120.0).unwrap();
    assert_eq!(mock.take_events(), [InputEvent::Scroll { at: None, dx: 0.0, dy: 120.0 }]);
    computer.scroll_at(FIELD, -5.0, 0.0).unwrap();
    assert_eq!(mock.take_events(), [InputEvent::Scroll { at: Some(FIELD_CENTER), dx: -5.0, dy: 0.0 }]);

    computer.drag(FIELD, (700.0, 500.0)).unwrap();
    let to = Point::new(700.0, 500.0);
    let left = MouseButton::Left;
    assert_eq!(
        mock.take_events(),
        [
            InputEvent::MouseMove(FIELD_CENTER),
            InputEvent::MouseDown {
                at: FIELD_CENTER,
                button: left,
                click_count: 1,
                modifiers: Modifiers::NONE
            },
            InputEvent::MouseDrag { to, button: left },
            InputEvent::MouseUp { at: to, button: left, click_count: 1, modifiers: Modifiers::NONE },
        ]
    );

    let path = [Point::new(0.0, 0.0), Point::new(5.0, 5.0), Point::new(9.0, 9.0)];
    computer.drag_path(&path, Duration::from_millis(4)).unwrap();
    let drags = mock.take_events().into_iter().filter(|e| matches!(e, InputEvent::MouseDrag { .. })).count();
    assert_eq!(drags, 2);
    assert!(matches!(computer.drag_path(&path[..1], Duration::ZERO), Err(Error::InvalidArgument(_))));
    assert!(mock.take_events().is_empty());
}

#[test]
fn typing_and_keys() {
    let (computer, mock) = computer();
    computer.type_text("héllo 👋").unwrap();
    assert_eq!(mock.take_events(), [InputEvent::TypeText("héllo 👋".into())]);

    computer.type_into(FIELD, "Ada").unwrap();
    let mut expected = left_click(FIELD_CENTER);
    expected.push(InputEvent::TypeText("Ada".into()));
    assert_eq!(mock.take_events(), expected);

    computer.key("cmd+shift+t").unwrap();
    let modifiers = Modifiers { cmd: true, shift: true, ..Modifiers::NONE };
    assert_eq!(
        mock.take_events(),
        [
            InputEvent::KeyDown { key: Key::Char('t'), modifiers },
            InputEvent::KeyUp { key: Key::Char('t'), modifiers }
        ]
    );
    computer.key(Key::Return).unwrap();
    computer.key(String::from("escape")).unwrap();
    computer.key("ctrl+c".parse::<computer_use::KeyChord>().unwrap()).unwrap();
    assert_eq!(mock.take_events().len(), 6);
    assert!(matches!(computer.key("hyper+x"), Err(Error::InvalidArgument(_))));

    computer.key_down(Key::Shift).unwrap();
    computer.key_up(Key::Shift).unwrap();
    assert_eq!(
        mock.take_events(),
        [
            InputEvent::KeyDown { key: Key::Shift, modifiers: Modifiers::NONE },
            InputEvent::KeyUp { key: Key::Shift, modifiers: Modifiers::NONE }
        ]
    );
    computer.release_all().unwrap();
}

#[test]
fn perform_runs_any_action() {
    let (computer, mock) = computer();
    computer.perform(&Action::click(Point::new(3.0, 4.0))).unwrap();
    computer.perform(&Action::Press { element: ElementId::new("mock:ok"), action: None }).unwrap();
    let events = mock.take_events();
    assert_eq!(events[..3], left_click(Point::new(3.0, 4.0))[..]);
    assert_eq!(
        events[3],
        InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() }
    );
}

// ------------------------------------------------------------- element actions

#[test]
fn element_actions_go_through_accessibility() {
    let (computer, mock) = computer();
    let ok = ElementId::new("mock:ok");
    let field = ElementId::new("mock:field");

    computer.press(OK).unwrap();
    computer.press(&ok).unwrap();
    computer.press(OK_CENTER).unwrap(); // the element under a point
    let press = InputEvent::ElementAction { id: ok.clone(), action: "AXPress".into() };
    assert_eq!(mock.take_events(), [press.clone(), press.clone(), press]);

    computer.press_action(OK, "AXPress").unwrap();
    assert_eq!(mock.take_events(), [InputEvent::ElementAction { id: ok, action: "AXPress".into() }]);
    assert!(matches!(computer.press_action(OK, "AXShowMenu"), Err(Error::Unsupported(_))));

    computer.set_value(FIELD, "Grace").unwrap();
    assert_eq!(mock.take_events(), [InputEvent::SetValue { id: field.clone(), value: "Grace".into() }]);
    assert_eq!(computer.find(FIELD).unwrap().element.value.as_deref(), Some("Grace"));

    computer.focus(FIELD).unwrap();
    assert_eq!(mock.take_events(), [InputEvent::Focus(field)]);
    assert_eq!(computer.focused_element().unwrap().role, "AXTextField");

    // Text on screen is not an element.
    let err = computer.press(Target::text("OK")).unwrap_err();
    assert!(matches!(&err, Error::InvalidArgument(m) if m.contains("not an accessibility element")), "{err}");
    assert!(matches!(computer.press(ElementId::new("gone")), Err(Error::StaleElement(_))));
}

// ----------------------------------------------------------------------- tree

#[test]
fn tree_and_queries() {
    let (computer, _) = computer();
    let tree = computer.tree().unwrap();
    assert_eq!(tree.app_name, "MockApp");
    assert_eq!(computer.tree_of(TreeTarget::App(MockComputer::PID)).unwrap().pid, MockComputer::PID);
    assert_eq!(computer.element_at((310.0, 410.0)).unwrap().role, "AXButton");

    let ok = computer.find(OK).unwrap();
    assert_eq!(ok.label(), Some("OK"));
    assert_eq!(ok.id(), Some(&ElementId::new("mock:ok")));
    assert_eq!(ok.path.to_string(), "/0/1");
    assert_eq!(ok.pid, MockComputer::PID);
    assert_eq!(ok.center(), Some(OK_CENTER));
    assert_eq!(ok.frame(), Some(Rect::new(300.0, 400.0, 80.0, 30.0)));
    assert!(ok.describe().contains("OK"));

    assert_eq!(computer.find_all("window *").unwrap().len(), 2);
    assert!(computer.find_all("slider").unwrap().is_empty());
    assert!(computer.exists(OK).unwrap());
    assert!(!computer.exists("checkbox").unwrap());

    // `find` takes the first of several; `find_one` refuses to guess.
    assert_eq!(computer.find("window *").unwrap().element.role, "AXTextField");
    let err = computer.find_one("window *").unwrap_err();
    assert!(matches!(&err, Error::InvalidArgument(m) if m.contains("ambiguous")), "{err}");

    let best = computer.find_like("ok button").unwrap();
    assert_eq!(best[0].0.label(), Some("OK"));
    assert!(best[0].1 > 0.5);
}

#[test]
fn selector_errors_are_actionable() {
    let (computer, mock) = computer();
    let err = computer.find("checkbox").unwrap_err();
    assert!(matches!(&err, Error::NotFound(m) if m.contains("checkbox")), "{err}");
    let err = computer.click("button[title=").unwrap_err();
    assert!(matches!(&err, Error::InvalidArgument(m) if m.contains("invalid selector")), "{err}");
    // Acting on an ambiguous selector fails rather than clicking "one of several".
    assert!(matches!(computer.click("window *"), Err(Error::InvalidArgument(_))));
    assert!(mock.events().is_empty(), "nothing was clicked");

    mock.set_trusted(false);
    assert!(matches!(computer.find(OK), Err(Error::PermissionDenied(Permission::Accessibility))));
    let report = computer.permissions();
    assert_eq!(report.accessibility, PermissionState::Denied);
    assert_eq!(report.missing(), [Permission::Accessibility]);
    let help = report.help().unwrap();
    if cfg!(windows) {
        // Windows has nothing to grant; the help names what refuses access (UIPI) instead.
        assert!(help.contains("UIPI"), "{help}");
    } else {
        assert!(help.contains("Privacy & Security > Accessibility"), "{help}");
    }
}

// ---------------------------------------------------------------- observation

#[test]
fn observe_and_click_by_mark() {
    let (computer, mock) = computer();
    assert!(computer.last_observation().is_none());
    let err = computer.click_mark(1).unwrap_err();
    assert!(matches!(&err, Error::InvalidArgument(m) if m.contains("observe()")), "{err}");

    let seen = computer.observe();
    assert!(std::sync::Arc::ptr_eq(&seen, &computer.last_observation().unwrap()));
    let ok = seen.marks.iter().find(|m| m.label.as_deref() == Some("OK")).expect("an OK mark");
    assert_eq!(computer.mark(ok.index).unwrap().describe(), r#"button "OK""#);

    // The OK button supports AXPress, so "click" is a press: no pointer movement.
    computer.click_mark(ok.index).unwrap();
    computer.click(Target::mark(ok.index)).unwrap();
    let press = InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() };
    assert_eq!(mock.take_events(), [press.clone(), press]);

    // Forcing the mouse onto a mark uses its point.
    computer.double_click(Target::mark(ok.index)).unwrap();
    assert_eq!(mock.take_events(), click_events(OK_CENTER, MouseButton::Left, 2, Modifiers::NONE));

    let located = computer.locate(Target::mark(ok.index)).unwrap();
    assert!(located.pressable);
    assert_eq!(located.element, Some(ElementId::new("mock:ok")));

    let err = computer.click_mark(999).unwrap_err();
    assert!(matches!(&err, Error::NotFound(m) if m.contains("marks run from")), "{err}");
}

#[test]
fn describe_and_annotated_screenshot() {
    let (computer, _) = computer();
    let text = computer.describe();
    assert!(text.contains("MockApp"), "{text}");
    assert!(text.contains(r#"button "OK""#), "{text}");
    assert!(computer.last_observation().is_some(), "describe observes");

    let (seen, shot) = computer.observe_with_screenshot().unwrap();
    assert!(!seen.marks.is_empty());
    assert_eq!(shot.mime(), "image/png");
    // The overlay drew on a copy: the annotated frame differs from a plain capture.
    let plain = computer.capture(&CaptureOptions::default()).unwrap();
    assert_eq!((shot.frame.width, shot.frame.height), (plain.width, plain.height));
    assert!(!computer_use::image::diff::frames_equal(&shot.frame, &plain));

    let options = computer_use::observe::ObserveOptions {
        ocr: computer_use::observe::OcrMode::Off,
        ..Default::default()
    };
    assert!(computer.observe_with(&options).notes.is_empty());
}

// ----------------------------------------------------------------------- text

#[test]
fn text_search() {
    let (computer, mock) = computer();
    mock.set_text(vec![
        TextRegion {
            text: "File  Edit  View".into(),
            bounds: Rect::new(0.0, 0.0, 160.0, 20.0),
            confidence: 0.9,
        },
        TextRegion {
            text: "Submit order".into(),
            bounds: Rect::new(100.0, 300.0, 120.0, 20.0),
            confidence: 0.8,
        },
        TextRegion { text: "Submit".into(), bounds: Rect::new(500.0, 300.0, 60.0, 20.0), confidence: 0.7 },
    ]);
    assert_eq!(computer.read_text().unwrap().len(), 3);

    let hits = computer.find_all_text("submit").unwrap();
    assert_eq!(hits.len(), 2);
    let best = computer.find_text("submit").unwrap().unwrap();
    assert_eq!(best, hits[0]);
    assert!(Rect::new(100.0, 300.0, 120.0, 20.0)
        .union(&Rect::new(500.0, 300.0, 60.0, 20.0))
        .contains(best.point));
    assert!(best.bounds.contains(best.point));
    assert!(best.text.eq_ignore_ascii_case("submit"), "the whole-line match ranks first");

    assert!(computer.find_text("checkout").unwrap().is_none());
    let err = computer.click_text("checkout").unwrap_err();
    assert!(matches!(&err, Error::NotFound(m) if m.contains("checkout")), "{err}");

    computer.click(Target::from(&best)).unwrap();
    assert_eq!(mock.take_events(), left_click(best.point));
}

#[cfg(feature = "ocr")]
#[test]
fn text_search_prefers_whole_lines_and_locates_words() {
    let (computer, mock) = computer();
    mock.set_text(vec![
        TextRegion {
            text: "Submit order".into(),
            bounds: Rect::new(100.0, 300.0, 120.0, 20.0),
            confidence: 0.9,
        },
        TextRegion { text: "Submit".into(), bounds: Rect::new(500.0, 300.0, 60.0, 20.0), confidence: 0.7 },
    ]);
    // A whole-line match outranks a partial one.
    let best = computer.find_text("Submit").unwrap().unwrap();
    assert_eq!(best.line, "Submit");
    // A match inside a line gets the bounds of just that part.
    let order = computer.find_text("order").unwrap().unwrap();
    assert_eq!(order.line, "Submit order");
    assert!(order.bounds.x > 100.0 && order.bounds.width < 120.0, "{:?}", order.bounds);
    // Small recognition slips are tolerated.
    assert!(computer.find_text("Subm1t").unwrap().is_some());
}

// ------------------------------------------------------------------- locating

#[test]
fn locate_reports_what_each_target_is() {
    let (computer, _) = computer();
    let point = computer.locate((5.0, 6.0)).unwrap();
    assert_eq!(
        (point.point, point.element.clone(), point.pressable),
        (Some(Point::new(5.0, 6.0)), None, false)
    );
    assert!(point.require_element().is_err());

    let ok = computer.locate(OK).unwrap();
    assert_eq!(ok.require_point().unwrap(), OK_CENTER);
    assert_eq!(ok.require_element().unwrap(), &ElementId::new("mock:ok"));
    assert!(ok.pressable);
    assert_eq!(ok.frame, Some(Rect::new(300.0, 400.0, 80.0, 30.0)));

    let field = computer.locate(ElementId::new("mock:field")).unwrap();
    assert!(!field.pressable);
    assert_eq!(field.point, Some(FIELD_CENTER));

    let text = computer.locate(Target::text("OK")).unwrap();
    assert_eq!(text.frame, Some(Rect::new(330.0, 408.0, 20.0, 14.0)));
    assert_eq!(text.description, "text \"OK\"");

    // An element without a frame has no position to click.
    let app = computer.locate(ElementId::new("mock:app")).unwrap();
    assert!(matches!(app.require_point(), Err(Error::NotFound(_))));
    assert!(matches!(computer.click(ElementId::new("mock:app")), Err(Error::NotFound(_))));
}

// -------------------------------------------------------------------- waiting

fn tree_with_button(title: &str) -> Tree {
    let mut button = Element::new("AXButton");
    button.id = Some(ElementId::new("late"));
    button.title = Some(title.into());
    button.frame = Some(Rect::new(10.0, 10.0, 20.0, 20.0));
    button.actions = vec!["AXPress".into()];
    let mut root = Element::new("AXApplication");
    root.children = vec![button];
    Tree { pid: MockComputer::PID, app_name: "MockApp".into(), root, truncated: false }
}

fn fast() -> Computer {
    Computer::builder().mock().poll_interval(Duration::from_millis(5)).build().unwrap()
}

#[test]
fn wait_for_returns_when_the_target_appears() {
    let computer = fast();
    let mock = computer.mock_computer().unwrap().clone();
    let selector = r#"button[title="Continue"]"#;
    assert!(!computer.exists(selector).unwrap());

    let changer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        mock.set_tree(tree_with_button("Continue"));
    });
    let located = computer.wait_for(selector, Duration::from_secs(5)).unwrap();
    assert_eq!(located.point, Some(Point::new(20.0, 20.0)));
    changer.join().unwrap();

    // And the reverse: wait for something to go away.
    let mock = computer.mock_computer().unwrap().clone();
    let changer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        mock.set_tree(tree_with_button("Done"));
    });
    computer.wait_gone(selector, Duration::from_secs(5)).unwrap();
    changer.join().unwrap();
}

#[test]
fn waits_time_out_with_the_reason() {
    let computer = fast();
    let start = Instant::now();
    let err = computer.wait_for("checkbox", Duration::from_millis(30)).unwrap_err();
    assert!(start.elapsed() >= Duration::from_millis(30));
    match &err {
        Error::Timeout(timeout, what) => {
            assert_eq!(*timeout, Duration::from_millis(30));
            assert!(what.contains("selector `checkbox`") && what.contains("no element matches"), "{what}");
        }
        other => panic!("expected a timeout, got {other}"),
    }
    assert!(computer_use::explain(&err).contains("raise the timeout"));

    assert!(matches!(computer.wait_gone(OK, Duration::from_millis(20)), Err(Error::Timeout(..))));
    assert!(matches!(computer.wait_for_text("nope", Duration::from_millis(20)), Err(Error::Timeout(..))));
    assert!(matches!(computer.wait_for_window("nope", Duration::from_millis(20)), Err(Error::Timeout(..))));
    assert!(matches!(computer.wait_until(Duration::from_millis(20), |_| Ok(false)), Err(Error::Timeout(..))));

    // Things that waiting cannot fix fail immediately.
    let start = Instant::now();
    assert!(matches!(computer.wait_for("button[", Duration::from_secs(30)), Err(Error::InvalidArgument(_))));
    assert!(matches!(
        computer.wait_until(Duration::from_secs(30), |_| Err(Error::other("boom"))),
        Err(Error::Other(_))
    ));
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn waits_that_are_already_true_return_at_once() {
    let computer = fast();
    assert!(computer.wait_for(OK, Duration::ZERO).is_ok());
    assert!(computer.wait_for_text("OK", Duration::ZERO).is_ok());
    assert_eq!(computer.wait_for_window("mock", Duration::ZERO).unwrap().id, WindowId(1));
    computer.wait_gone("checkbox", Duration::ZERO).unwrap();
    let mut calls = 0;
    computer
        .wait_until(Duration::from_secs(5), |c| {
            calls += 1;
            Ok(calls >= 3 && c.exists(OK)?)
        })
        .unwrap();
    assert_eq!(calls, 3);
}

/// A small solid-colour screen: cheap to diff, and trivially different from another shade.
fn solid(shade: u8) -> computer_use::Frame {
    let (width, height) = (64u32, 40u32);
    computer_use::Frame::new(
        width,
        height,
        width as usize * 4,
        computer_use::core::PixelFormat::Bgra8,
        MockComputer::DISPLAY,
        vec![shade; (width * height * 4) as usize],
    )
}

#[test]
fn settle_on_a_still_screen() {
    let (computer, mock) = computer();
    mock.set_frame(solid(10));
    let settled = computer.settle().unwrap();
    assert!(settled.settled && !settled.changed);
    assert!(settled.frames >= 2);
    assert!(settled.frame.is_some());
    assert!(settled.elapsed >= SettleOptions::default().quiet);

    let slow = SettleOptions { min_wait: Duration::from_millis(150), ..SettleOptions::quick() };
    let settled = computer.settle_with(&slow).unwrap();
    assert!(settled.settled && settled.elapsed >= Duration::from_millis(150));

    // A plain settle does not wait out the reaction window.
    let patient = SettleOptions { reaction_window: Duration::from_secs(30), ..SettleOptions::quick() };
    assert!(computer.settle_with(&patient).unwrap().elapsed < Duration::from_secs(5));
}

#[test]
fn act_reports_whether_the_screen_changed() {
    let computer = Computer::builder().mock().settle(SettleOptions::quick()).build().unwrap();
    let mock = computer.mock_computer().unwrap().clone();
    mock.set_frame(solid(10));

    // An action with no visible effect.
    let (value, after) = computer.act(|c| c.click(OK).map(|()| 7)).unwrap();
    assert_eq!(value, 7);
    assert!(after.settled && !after.changed);
    assert_eq!(mock.take_events(), left_click(OK_CENTER));

    // An action that repaints the screen.
    let (_, after) = computer
        .act(|c| {
            c.mock_computer().unwrap().set_frame(solid(200));
            c.key("return")
        })
        .unwrap();
    assert!(after.settled && after.changed);
    assert_eq!(after.frame.unwrap().rgba(0, 0), [200, 200, 200, 200]);

    // The action's own error comes straight back.
    assert!(matches!(computer.act(|c| c.click("checkbox")), Err(Error::NotFound(_))));
}

#[test]
fn act_waits_out_the_reaction_window_when_nothing_happens() {
    let window = Duration::from_millis(120);
    let options = SettleOptions { reaction_window: window, ..SettleOptions::quick() };
    let computer = Computer::builder().mock().settle(options).build().unwrap();
    computer.mock_computer().unwrap().set_frame(solid(10));
    let (_, after) = computer.act(|c| c.click(OK)).unwrap();
    assert!(!after.changed);
    assert!(after.elapsed >= window, "a slow UI gets its chance to react: {:?}", after.elapsed);
}

#[test]
fn settle_gives_up_on_a_screen_that_never_stops() {
    use computer_use::core::{DisplayInfo, ScreenCapture};
    use std::sync::atomic::{AtomicU8, Ordering};

    /// A screen that shows a new shade at every capture. The change is driven by the captures
    /// themselves, not by a painter thread: on a loaded CI machine (Windows runners above
    /// all) a background thread can go unscheduled for longer than the quiet period, and
    /// the screen then really does look still.
    struct Flickering(AtomicU8);
    impl ScreenCapture for Flickering {
        fn displays(&self) -> computer_use::core::Result<Vec<DisplayInfo>> {
            MockComputer::new().displays()
        }
        fn capture(&self, _: &CaptureOptions) -> computer_use::core::Result<computer_use::Frame> {
            Ok(solid(self.0.fetch_add(1, Ordering::Relaxed)))
        }
    }

    let mut backend = MockComputer::new().backend();
    backend.screen = std::sync::Arc::new(Flickering(AtomicU8::new(0)));
    let computer = Computer::from_backend(backend);
    let options = SettleOptions {
        timeout: Duration::from_millis(150),
        quiet: Duration::from_millis(100),
        ..SettleOptions::default()
    };
    let result = computer.settle_with(&options).unwrap();
    assert!(!result.settled && result.changed, "{result:?}");
    assert!(result.elapsed >= Duration::from_millis(150));
}

#[test]
fn auto_settle_runs_after_actions() {
    let computer = Computer::builder()
        .mock()
        .auto_settle(true)
        .settle(SettleOptions { min_wait: Duration::from_millis(60), ..SettleOptions::quick() })
        .build()
        .unwrap();
    computer.mock_computer().unwrap().set_frame(solid(10));
    let start = Instant::now();
    computer.click(OK).unwrap();
    assert!(start.elapsed() >= Duration::from_millis(60), "the click waited for the screen");
    let start = Instant::now();
    computer.activate("MockApp").unwrap();
    assert!(start.elapsed() >= Duration::from_millis(60));
}

#[cfg(feature = "wait")]
#[test]
fn waiter_offers_the_richer_waits() {
    use computer_use::wait::{ElementMatcher, ElementState, WaitOptions};
    let (computer, _) = computer();
    let waited = computer
        .waiter()
        .wait_for_element(
            ElementMatcher::role_title("AXButton", "OK"),
            ElementState::Enabled,
            &WaitOptions::timeout(Duration::from_secs(2)),
        )
        .unwrap();
    assert_eq!(waited.polls, 1);
}

// ------------------------------------------------------------ apps and windows

#[test]
fn apps_and_windows() {
    let (computer, mock) = computer();
    let pid = MockComputer::PID;
    assert_eq!(computer.apps().unwrap().len(), 1);
    assert_eq!(computer.frontmost_app().unwrap().name, "MockApp");
    assert_eq!(computer.app("mockapp").unwrap().pid, pid);
    assert_eq!(computer.app("com.example.MockApp").unwrap().pid, pid);
    assert_eq!(computer.app("/Applications/MockApp.app").unwrap().pid, pid);
    let err = computer.app("Safari").unwrap_err();
    assert!(matches!(&err, Error::NotFound(m) if m.contains("Safari")), "{err}");

    assert_eq!(computer.windows().unwrap().len(), 1);
    assert_eq!(computer.window("mock win").unwrap().id, WindowId(1));
    assert_eq!(computer.window("MockApp").unwrap().id, WindowId(1));
    assert!(matches!(computer.window("Preferences"), Err(Error::NotFound(_))));

    assert_eq!(computer.launch("MockApp").unwrap(), pid);
    computer.activate("MockApp").unwrap();
    computer.activate(pid).unwrap();
    computer.activate(&computer.frontmost_app().unwrap()).unwrap();
    computer.focus_window(WindowId(1)).unwrap();
    computer.open("https://example.com").unwrap();
    assert_eq!(
        mock.take_events(),
        [
            InputEvent::Launch("MockApp".into()),
            InputEvent::Activate(pid),
            InputEvent::Activate(pid),
            InputEvent::Activate(pid),
            InputEvent::FocusWindow(WindowId(1)),
            InputEvent::Open("https://example.com".into()),
        ]
    );

    // The mock does not implement hide / unhide; the error passes through untouched.
    assert!(matches!(computer.hide("MockApp"), Err(Error::Unsupported(_))));
    assert!(matches!(computer.unhide(pid), Err(Error::Unsupported(_))));
    assert!(matches!(computer.activate("Safari"), Err(Error::NotFound(_))));

    computer.quit("MockApp").unwrap();
    assert_eq!(mock.take_events(), [InputEvent::Quit(pid)]);
    assert!(computer.apps().unwrap().is_empty());
}

#[test]
fn window_lookup_prefers_the_frontmost_on_screen_match() {
    let (computer, mock) = computer();
    let window = |id: u32, title: &str, on_screen: bool| WindowInfo {
        id: WindowId(id),
        pid: MockComputer::PID,
        app_name: "Editor".into(),
        title: title.into(),
        bounds: Rect::new(0.0, 0.0, 100.0, 100.0),
        layer: 0,
        on_screen,
    };
    mock.set_windows(vec![
        window(1, "notes.txt (hidden)", false),
        window(2, "notes.txt", true),
        window(3, "notes.txt - old", true),
    ]);
    assert_eq!(computer.window("NOTES").unwrap().id, WindowId(2));
    mock.set_apps(vec![AppInfo {
        pid: 9,
        name: "Editor".into(),
        bundle_id: None,
        path: None,
        active: true,
        hidden: false,
    }]);
    assert_eq!(computer.app("editor").unwrap().pid, 9);
}

// ---------------------------------------------------------------- permissions

#[test]
fn permissions_report() {
    let (computer, _) = computer();
    let report = computer.permissions();
    assert_eq!(report.scope, PermissionScope::Mock);
    assert!(report.all_granted() && report.can_capture() && report.can_control() && report.can_read_ui());
    assert!(report.to_string().contains("Screen Recording: granted"));
    // Outside system mode nothing is ever asked of the OS.
    assert_eq!(computer.request_permission(Permission::ScreenRecording), PermissionState::Granted);
    assert_eq!(computer.request_permission(Permission::Automation), PermissionState::Unknown);
    assert!(!computer.is_guarded());
    assert!(!computer.is_recording());
    assert!(!computer.abort("nothing to trip"));
}
