//! `Computer::for_window`: window-scoped, non-disruptive input, over the mock. These tests
//! cover routing and refusal; they cannot show that a real application acts on the events.

use std::time::Duration;

use computer_use::core::mock::{InputEvent, MockComputer};
use computer_use::core::{Action, Modifiers, MouseButton, Rect, WindowId, WindowInfo};
use computer_use::{Computer, Delivery, Error, ObserveMode, Point, SettleOptions, Target, WindowRef};

const OK: &str = r#"button[title="OK"]"#;
const FIELD: &str = r#"textfield[description="Name"]"#;
const OK_CENTER: Point = Point::new(340.0, 415.0);
/// Inside the mock's window (200, 200, 600x400), on nothing in particular.
const INSIDE: Point = Point::new(700.0, 500.0);
const OUTSIDE: Point = Point::new(50.0, 50.0);

fn scoped() -> (Computer, MockComputer, computer_use::WindowScope) {
    let computer = Computer::builder().mock().settle(SettleOptions::quick()).build().unwrap();
    let mock = computer.mock_computer().unwrap().clone();
    let window = computer.for_window(WindowId(1)).unwrap();
    (computer, mock, window)
}

fn click_events(at: Point) -> Vec<InputEvent> {
    let (button, modifiers) = (MouseButton::Left, Modifiers::NONE);
    vec![
        InputEvent::MouseMove(at),
        InputEvent::MouseDown { at, button, click_count: 1, modifiers },
        InputEvent::MouseUp { at, button, click_count: 1, modifiers },
    ]
}

fn window_at(bounds: Rect) -> WindowInfo {
    WindowInfo {
        id: WindowId(1),
        pid: MockComputer::PID,
        app_name: "MockApp".into(),
        title: "Mock Window".into(),
        bounds,
        layer: 0,
        on_screen: true,
    }
}

#[test]
fn a_scope_needs_a_window_that_can_be_resolved() {
    let computer = Computer::mock();
    let listed = computer.windows().unwrap().remove(0);
    for window in [WindowRef::from(WindowId(1)), "mock window".into(), (&listed).into(), listed.into()] {
        let scope = computer.for_window(window).unwrap();
        assert_eq!(scope.window().id, WindowId(1));
        assert!(scope.delivers_events());
    }
    for missing in [WindowRef::from(WindowId(99)), "no such window".into()] {
        let err = computer.for_window(missing).unwrap_err();
        assert!(matches!(err, Error::NotFound(_)), "{err}");
    }
    assert!(computer.mock_computer().unwrap().events().is_empty());
}

#[test]
fn elements_are_pressed_and_everything_else_becomes_window_events() {
    let (_, mock, window) = scoped();

    // An element that supports AXPress: accessibility, and not one pointer event.
    assert_eq!(window.click(OK).unwrap(), Delivery::Accessibility);
    let events = mock.take_events();
    assert!(matches!(events.as_slice(), [InputEvent::ElementAction { action, .. }] if action == "AXPress"));

    // A point has no element behind it.
    assert_eq!(window.click(INSIDE).unwrap(), Delivery::WindowEvents);
    assert_eq!(mock.take_events(), click_events(INSIDE));
    assert_eq!(window.cursor().unwrap(), INSIDE);

    // So does text found by OCR in the window.
    assert_eq!(window.click(Target::text("OK")).unwrap(), Delivery::WindowEvents);
    assert_eq!(mock.take_events(), click_events(OK_CENTER));

    // An element that cannot be pressed is clicked where it is.
    assert_eq!(window.click(FIELD).unwrap(), Delivery::WindowEvents);
    assert_eq!(mock.take_events(), click_events(Point::new(400.0, 352.0)));

    // Text goes in by value when the element takes one...
    assert_eq!(window.type_into(FIELD, "Ada").unwrap(), Delivery::Accessibility);
    assert!(matches!(mock.take_events().as_slice(), [InputEvent::SetValue { value, .. }] if value == "Ada"));
    window.set_value(FIELD, "Grace").unwrap();
    window.press(OK, None).unwrap();
    assert_eq!(mock.take_events().len(), 2);

    // ...and as key events for the window's process otherwise.
    window.type_text("hello").unwrap();
    window.key("cmd+a").unwrap();
    window.scroll(INSIDE, 0.0, 40.0).unwrap();
    let events = mock.take_events();
    assert!(events.contains(&InputEvent::TypeText("hello".into())), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, InputEvent::Scroll { .. })), "{events:?}");

    // `perform` routes the same way.
    assert_eq!(window.perform(&Action::click(INSIDE)).unwrap(), Delivery::WindowEvents);
    let press = Action::Press { element: window.find(OK).unwrap().id().unwrap().clone(), action: None };
    assert_eq!(window.perform(&press).unwrap(), Delivery::Accessibility);
}

#[test]
fn input_that_could_land_elsewhere_is_refused() {
    let (_, mock, window) = scoped();

    let err = window.click(OUTSIDE).unwrap_err();
    assert!(matches!(&err, Error::Blocked(m) if m.contains("outside window 1")), "{err}");
    assert!(matches!(window.scroll(OUTSIDE, 0.0, 10.0), Err(Error::Blocked(_))));
    // A drag that leaves the window is refused whole: no press without its release.
    let drag = Action::Drag { path: vec![INSIDE, OUTSIDE], button: MouseButton::Left, duration_ms: 0 };
    assert!(matches!(window.perform(&drag), Err(Error::Blocked(_))));
    assert!(mock.take_events().is_empty(), "nothing was delivered");

    // The window moved: the scope follows it, and the old spot is now outside.
    mock.set_windows(vec![window_at(Rect::new(1000.0, 200.0, 600.0, 400.0))]);
    assert!(matches!(window.click(INSIDE), Err(Error::Blocked(_))));
    assert_eq!(window.window().bounds.x, 1000.0);
    assert_eq!(window.click((1100.0, 300.0)).unwrap(), Delivery::WindowEvents);
    mock.take_events();

    // Minimised: no frame, no pointer events.
    mock.set_windows(vec![window_at(Rect::new(0.0, 0.0, 0.0, 0.0))]);
    let err = window.click((1100.0, 300.0)).unwrap_err();
    assert!(matches!(&err, Error::Blocked(m) if m.contains("no frame")), "{err}");

    // Closed: nothing at all, keyboard included — it would go to another window.
    mock.set_windows(Vec::new());
    for result in [window.click(INSIDE).map(|_| ()), window.type_text("lost"), window.key("return")] {
        let err = result.unwrap_err();
        assert!(matches!(&err, Error::NotFound(m) if m.contains("window 1 is gone")), "{err}");
    }
    assert!(matches!(window.refresh(), Err(Error::NotFound(_))));
    assert!(mock.take_events().is_empty());
    // Releasing is never refused.
    window.release_all().unwrap();
}

#[test]
fn a_step_in_a_window_keeps_its_own_marks() {
    let (computer, mock, window) = scoped();
    let first = window.step(&[], ObserveMode::Diff).unwrap();
    let seen = first.observation.unwrap();
    assert!(first.text.unwrap().full);
    let ok = seen.marks.iter().find(|m| m.label.as_deref() == Some("OK")).unwrap().index;
    assert!(computer.last_observation().is_none(), "the computer's own marks are untouched");

    // Marks go back through the scope, pressed through accessibility.
    assert_eq!(window.click(Target::mark(ok)).unwrap(), Delivery::Accessibility);
    assert!(matches!(window.click(Target::mark(999)), Err(Error::NotFound(_))));
    mock.take_events();

    // Actions in a step are routed like any other, and a refused one is reported.
    let press = Action::Press { element: seen.mark(ok).unwrap().id.clone().unwrap(), action: None };
    let step =
        window.step(&[Action::click(INSIDE), press, Action::click(OUTSIDE)], ObserveMode::Diff).unwrap();
    assert_eq!(step.performed, 2);
    let failure = step.failure.unwrap();
    assert!(failure.index == 2 && matches!(failure.error, Error::Blocked(_)));
    assert!(!step.event_driven, "a window is watched through its own capture");
    let events = mock.take_events();
    assert_eq!(&events[..3], click_events(INSIDE).as_slice());
    assert!(matches!(&events[3], InputEvent::ElementAction { .. }));
    assert_eq!(events.len(), 4);

    assert!(window.settle().unwrap().settled);
    assert!(window.screenshot().is_ok());
    let fresh = computer.for_window(WindowId(1)).unwrap();
    assert!(matches!(fresh.click(Target::mark(ok)), Err(Error::InvalidArgument(_))), "no step yet");
}

#[test]
fn only_accessibility_is_available_without_a_window_driver() {
    // A custom backend (a daemon client is the same): no way to address events to a window.
    let mock = MockComputer::new();
    let computer = Computer::from_backend(mock.backend());
    let window = computer.for_window("Mock Window").unwrap();
    assert!(!window.delivers_events());

    assert_eq!(window.click(OK).unwrap(), Delivery::Accessibility);
    assert_eq!(window.type_into(FIELD, "Ada").unwrap(), Delivery::Accessibility);
    for result in [window.click(INSIDE).map(|_| ()), window.type_text("x"), window.key("return")] {
        let err = result.unwrap_err();
        assert!(matches!(&err, Error::Unsupported(m) if m.contains("accessibility")), "{err}");
    }
    assert!(matches!(window.cursor(), Err(Error::Unsupported(_))));
    window.release_all().unwrap();
    assert_eq!(mock.events().len(), 2, "the press and the set-value, nothing else");
}

#[cfg(feature = "safety")]
#[test]
fn the_policy_and_the_kill_switch_guard_both_routes() {
    use computer_use::safety::Policy;

    // A strip across the top of the window is off limits.
    let policy = Policy::from_toml_str(
        "[[regions.deny]]\nx = 200.0\ny = 200.0\nwidth = 600.0\nheight = 40.0\n\n[limits]\nmax_text_len = 5\n",
    )
    .unwrap();
    let computer = Computer::builder().mock().policy(policy).build().unwrap();
    let mock = computer.mock_computer().unwrap().clone();
    let window = computer.for_window(WindowId(1)).unwrap();

    assert!(matches!(window.click((300.0, 220.0)), Err(Error::Blocked(_))), "denied region");
    assert!(matches!(window.type_text("far too long"), Err(Error::Blocked(_))), "text limit");
    assert!(mock.take_events().is_empty());
    assert_eq!(window.click(INSIDE).unwrap(), Delivery::WindowEvents);
    assert_eq!(window.click(OK).unwrap(), Delivery::Accessibility);
    assert_eq!(mock.take_events().len(), 4);

    // One kill switch for the computer and every scope made from it.
    computer.abort("user took over");
    assert!(window.click(INSIDE).is_err());
    assert!(window.click(OK).is_err());
    assert!(window.type_text("x").is_err());
    assert!(matches!(window.step(&[], ObserveMode::None), Err(Error::Cancelled(_))));
    assert!(!mock
        .events()
        .iter()
        .any(|e| matches!(e, InputEvent::MouseDown { .. } | InputEvent::TypeText(_))));

    // Dry run performs neither route.
    let computer = Computer::builder().mock().dry_run(true).build().unwrap();
    let window = computer.for_window(WindowId(1)).unwrap();
    assert_eq!(window.click(INSIDE).unwrap(), Delivery::WindowEvents);
    assert_eq!(window.click(OK).unwrap(), Delivery::Accessibility);
    assert!(computer.mock_computer().unwrap().events().is_empty());
}

#[cfg(feature = "record")]
#[test]
fn a_recording_notes_window_events_without_their_text() {
    use computer_use::record::Sink;

    let computer = Computer::builder().mock().record_to(Sink::Memory).build().unwrap();
    let window = computer.for_window(WindowId(1)).unwrap();
    window.click(INSIDE).unwrap();
    window.type_text("a secret").unwrap();
    window.click(OK).unwrap();
    let summary = computer.finish_recording().unwrap().unwrap();
    let report = summary.trajectory.unwrap().to_markdown(&Default::default());
    assert!(report.contains("for_window: click delivered to window 1"), "{report}");
    assert!(report.contains("for_window: type_text delivered to window 1"), "{report}");
    assert!(!report.contains("a secret"), "{report}");
    // The accessibility press is an ordinary recorded call.
    assert!(report.to_lowercase().contains("press"), "{report}");
}

#[test]
fn a_window_settle_watches_the_window() {
    let (_, mock, window) = scoped();
    let frame = |shade: u8| {
        computer_use::Frame::new(
            64,
            40,
            64 * 4,
            computer_use::core::PixelFormat::Bgra8,
            MockComputer::DISPLAY,
            vec![shade; 64 * 40 * 4],
        )
    };
    mock.set_frame(frame(10));
    let options = SettleOptions { min_wait: Duration::from_millis(40), ..SettleOptions::quick() };
    let settled = window.settle_with(&options).unwrap();
    assert!(settled.settled && !settled.changed && settled.elapsed >= Duration::from_millis(40));
}
