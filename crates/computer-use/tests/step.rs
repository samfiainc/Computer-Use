//! `Computer::step`: act, settle, observe — over the mock, with a UI that reacts to input.

#[cfg(all(feature = "daemon", any(unix, windows)))]
mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use computer_use::core::mock::{InputEvent, MockComputer};
use computer_use::core::{
    Action, Element, ElementId, InputDriver, Key, Modifiers, MouseButton, PixelFormat, Rect, Tree,
};
use computer_use::{Backend, Computer, Error, Frame, ObserveMode, Point, Result, SettleOptions, StepEffect};

const OK_CENTER: Point = Point::new(340.0, 415.0);

fn solid(shade: u8) -> Frame {
    let (width, height) = (64u32, 40u32);
    Frame::new(
        width,
        height,
        width as usize * 4,
        PixelFormat::Bgra8,
        MockComputer::DISPLAY,
        vec![shade; (width * height * 4) as usize],
    )
}

fn button(title: &str, y: f64) -> Element {
    let mut button = Element::new("AXButton");
    button.title = Some(title.into());
    button.frame = Some(Rect::new(300.0, y, 80.0, 30.0));
    button.actions = vec!["AXPress".into()];
    button.id = Some(ElementId(format!("button-{title}")));
    button
}

fn tree(titles: &[&str]) -> Tree {
    let mut window = Element::new("AXWindow");
    window.title = Some("Mock Window".into());
    window.frame = Some(Rect::new(200.0, 300.0, 400.0, 300.0));
    window.children =
        titles.iter().enumerate().map(|(i, title)| button(title, 320.0 + 60.0 * i as f64)).collect();
    let mut root = Element::new("AXApplication");
    root.children = vec![window];
    Tree { pid: MockComputer::PID, app_name: "MockApp".into(), root, truncated: false }
}

/// An input driver that lets the test's "application" react to a click.
struct Reacting {
    inner: Arc<dyn InputDriver>,
    on_click: Box<dyn Fn() + Send + Sync>,
}

impl InputDriver for Reacting {
    fn cursor_position(&self) -> Result<Point> {
        self.inner.cursor_position()
    }
    fn mouse_move(&self, to: Point) -> Result<()> {
        self.inner.mouse_move(to)
    }
    fn mouse_down(&self, at: Point, button: MouseButton, n: u8, modifiers: Modifiers) -> Result<()> {
        self.inner.mouse_down(at, button, n, modifiers)
    }
    fn mouse_up(&self, at: Point, button: MouseButton, n: u8, modifiers: Modifiers) -> Result<()> {
        self.inner.mouse_up(at, button, n, modifiers)?;
        (self.on_click)();
        Ok(())
    }
    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()> {
        self.inner.mouse_drag_to(to, button)
    }
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        self.inner.scroll(at, dx, dy)
    }
    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.inner.key_down(key, modifiers)
    }
    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.inner.key_up(key, modifiers)
    }
    fn type_text(&self, text: &str) -> Result<()> {
        self.inner.type_text(text)
    }
}

/// A mock whose UI gains a "Details" button (and repaints) when `armed` and clicked.
fn reacting() -> (Backend, MockComputer, Arc<AtomicBool>) {
    let mock = MockComputer::new();
    mock.set_frame(solid(10));
    mock.set_tree(tree(&["OK"]));
    let armed = Arc::new(AtomicBool::new(false));
    let (app, on) = (mock.clone(), armed.clone());
    let base = mock.backend();
    let input = Reacting {
        inner: base.input.clone(),
        on_click: Box::new(move || {
            if on.load(Ordering::SeqCst) {
                app.set_frame(solid(200));
                app.set_tree(tree(&["OK", "Details"]));
            }
        }),
    };
    (Backend { input: Arc::new(input), ..base }, mock, armed)
}

fn quick(backend: Backend) -> Computer {
    Computer::builder().backend(backend).settle(SettleOptions::quick()).build().unwrap()
}

fn click() -> Action {
    Action::click(OK_CENTER)
}

#[test]
fn a_step_acts_settles_and_observes_with_stable_marks() {
    let (backend, mock, armed) = reacting();
    let computer = quick(backend);

    // Nothing to compare with yet: the first step is the whole outline.
    let first = computer.step(&[], ObserveMode::Diff).unwrap();
    assert!(first.is_ok() && first.performed == 0);
    let text = first.text.as_ref().unwrap();
    assert!(text.full && text.text.contains(r#"button "OK""#), "{}", text.text);
    let seen = first.observation.clone().unwrap();
    let ok = seen.marks.iter().find(|m| m.label.as_deref() == Some("OK")).unwrap().index;
    assert!(first.screenshot.is_none());

    // A click the UI ignores: said in one line, without walking the tree again.
    let idle = computer.step(&[click()], ObserveMode::Diff).unwrap();
    assert_eq!(idle.effect, StepEffect::NoChange);
    assert!(idle.nothing_changed() && idle.performed == 1 && idle.failure.is_none());
    let text = idle.text.as_ref().unwrap();
    assert_eq!((text.full, text.text.as_str()), (false, "no changes\n"));
    assert!(Arc::ptr_eq(idle.observation.as_ref().unwrap(), &seen), "the observation is reused");
    assert!(mock.take_events().contains(&InputEvent::MouseMove(OK_CENTER)));

    // A click the UI reacts to: the delta names the new button, and old numbers still hold.
    armed.store(true, Ordering::SeqCst);
    let reacted = computer.step(&[click()], ObserveMode::DiffAndScreenshot).unwrap();
    assert_eq!(reacted.effect, StepEffect::Changed);
    assert!(!reacted.nothing_changed());
    let text = reacted.text.as_ref().unwrap();
    assert!(!text.full && text.text.contains("Details"), "{}", text.text);
    let now = reacted.observation.clone().unwrap();
    assert_eq!(now.mark(ok).unwrap().label.as_deref(), Some("OK"), "OK kept its number");
    let details = now.marks.iter().find(|m| m.label.as_deref() == Some("Details")).unwrap().index;
    assert!(details > ok, "a new element gets a new number");
    // Where it changed is something only the `cu-wait` engine reports.
    assert_eq!(reacted.changed_bounds.is_some(), cfg!(feature = "wait"));
    // The screenshot is the frame the settle ended on.
    let shot = reacted.screenshot.as_ref().unwrap();
    assert_eq!(shot.frame.rgba(0, 0), [200, 200, 200, 200]);
    assert!(!shot.bytes.is_empty());

    // The step's marks are what `click_mark` refers to.
    mock.take_events();
    computer.click_mark(details).unwrap();
    assert!(mock
        .take_events()
        .iter()
        .any(|e| matches!(e, InputEvent::ElementAction { id, .. } if id.0 == "button-Details")));
}

#[test]
fn a_change_between_steps_is_not_reported_as_no_changes() {
    let (backend, mock, _) = reacting();
    let computer = quick(backend);
    assert!(computer.step(&[], ObserveMode::Diff).unwrap().text.unwrap().full);

    // The UI moves on while the agent is not looking (not caused by any step).
    mock.set_frame(solid(200));
    mock.set_tree(tree(&["OK", "Details"]));

    // This step's (empty) batch changed nothing, and the screen holds still while it settles;
    // but the outline the agent has is out of date, so it is read again and the delta sent.
    let step = computer.step(&[], ObserveMode::Diff).unwrap();
    assert_eq!(step.effect, StepEffect::NoChange, "nothing happened during the step itself");
    let text = step.text.unwrap();
    assert!(!text.full && text.text.contains("Details"), "{}", text.text);

    // Now the screen is what the last observation saw: one line again.
    assert_eq!(computer.step(&[], ObserveMode::Diff).unwrap().text.unwrap().text, "no changes\n");
}

#[test]
fn modes_choose_what_comes_back() {
    let (backend, _, _) = reacting();
    let computer = quick(backend);

    let none = computer.step(&[click()], ObserveMode::None).unwrap();
    assert!(none.text.is_none() && none.observation.is_none() && none.screenshot.is_none());
    assert_eq!(none.effect, StepEffect::NoChange);
    assert_eq!(none.timings.observe, Duration::ZERO);

    // `Tree` is the whole outline every time, changed or not.
    for _ in 0..2 {
        let tree = computer.step(&[click()], ObserveMode::Tree).unwrap();
        let text = tree.text.unwrap();
        assert!(text.full && text.text.contains(r#"button "OK""#) && text.tokens > 0);
        assert!(tree.screenshot.is_none());
    }

    let shot = computer.step(&[], ObserveMode::Screenshot).unwrap();
    assert!(shot.text.is_none() && shot.observation.is_none());
    assert_eq!(shot.screenshot.unwrap().frame.rgba(0, 0), [10, 10, 10, 10]);

    let both = computer.step(&[], ObserveMode::TreeAndScreenshot).unwrap();
    assert!(both.text.unwrap().full && both.screenshot.is_some());

    // Forgetting the previous turn makes the next diff a full outline again.
    assert!(!computer.step(&[], ObserveMode::Diff).unwrap().text.unwrap().full);
    computer.reset_steps();
    assert!(computer.step(&[], ObserveMode::Diff).unwrap().text.unwrap().full);
}

#[test]
fn timings_cover_every_phase() {
    let (backend, _, armed) = reacting();
    let options = SettleOptions { quiet: Duration::from_millis(40), ..SettleOptions::quick() };
    let computer = Computer::builder().backend(backend).settle(options).build().unwrap();
    armed.store(true, Ordering::SeqCst);
    let step = computer.step(&[click(), Action::Wait { ms: 15 }], ObserveMode::TreeAndScreenshot).unwrap();
    let t = step.timings;
    assert!(t.act >= Duration::from_millis(15), "{t:?}");
    assert!(t.settle >= Duration::from_millis(40), "{t:?}");
    assert!(t.observe > Duration::ZERO && t.encode > Duration::ZERO, "{t:?}");
    assert_eq!(t.transport, Duration::ZERO);
    assert!(t.total >= t.prepare + t.act + t.settle + t.observe + t.encode, "{t:?}");
    assert!(step.frames >= 2 && !step.server_side && !step.event_driven);

    // Explicit settle options override the computer's.
    let slow = SettleOptions { min_wait: Duration::from_millis(120), ..SettleOptions::quick() };
    let step = computer.step_with(&[], ObserveMode::None, &slow).unwrap();
    assert!(step.timings.settle >= Duration::from_millis(120));
}

#[test]
fn a_failed_action_stops_the_batch_but_not_the_step() {
    let (backend, mock, _) = reacting();
    let computer = quick(backend);
    let actions = [
        click(),
        Action::Press { element: ElementId("gone".into()), action: None },
        Action::TypeText { text: "never typed".into() },
    ];
    let step = computer.step(&actions, ObserveMode::Diff).unwrap();
    assert!(!step.is_ok());
    assert_eq!(step.performed, 1);
    let failure = step.failure.as_ref().unwrap();
    assert_eq!(failure.index, 1);
    assert!(matches!(failure.error, Error::StaleElement(_) | Error::NotFound(_)), "{}", failure.error);
    assert!(step.text.is_some(), "the state the failure left behind is still observed");
    assert!(!mock.events().iter().any(|e| matches!(e, InputEvent::TypeText(_))));
}

#[cfg(feature = "wait")]
#[test]
fn dirty_rectangles_and_event_driven_settles_are_reported() {
    use computer_use::wait::{ChangeEvent, ChangeKind, ChangeKinds};

    let mock = MockComputer::new();
    mock.set_frame(solid(10));
    let redrawn = Rect::new(300.0, 400.0, 80.0, 30.0);
    let base = mock.backend();
    let feed_slot: Arc<std::sync::OnceLock<computer_use::ChangeFeed>> = Arc::default();
    let (app, slot) = (mock.clone(), feed_slot.clone());
    let input = Reacting {
        inner: base.input.clone(),
        on_click: Box::new(move || {
            app.set_frame(solid(200));
            if let Some(feed) = slot.get() {
                feed.push(ChangeEvent::new(ChangeKind::Screen).with_rect(redrawn));
            }
        }),
    };
    let computer = quick(Backend { input: Arc::new(input), ..base });
    let feed = computer.change_feed();
    feed.declare(ChangeKinds::SCREEN);
    feed_slot.set(feed).unwrap();

    let step = computer.step(&[click()], ObserveMode::None).unwrap();
    assert_eq!(step.effect, StepEffect::Changed);
    assert!(step.event_driven);
    assert_eq!(step.dirty_bounds, Some(redrawn));

    // Nothing announced, nothing drawn.
    let idle = computer.step(&[], ObserveMode::None).unwrap();
    assert_eq!((idle.effect, idle.dirty_bounds), (StepEffect::NoChange, None));
}

#[test]
fn without_a_watchable_screen_the_observation_says_whether_anything_changed() {
    use computer_use::core::{CaptureOptions, DisplayInfo, Permission, ScreenCapture};

    struct Forbidden;
    impl ScreenCapture for Forbidden {
        fn displays(&self) -> Result<Vec<DisplayInfo>> {
            MockComputer::new().backend().screen.displays()
        }
        fn capture(&self, _: &CaptureOptions) -> Result<Frame> {
            Err(Error::PermissionDenied(Permission::ScreenRecording))
        }
    }

    let (backend, _, armed) = reacting();
    let blind = SettleOptions { blind_wait: Duration::from_millis(10), ..SettleOptions::quick() };
    let computer = Computer::builder()
        .backend(Backend { screen: Arc::new(Forbidden), ..backend })
        .settle(blind)
        .build()
        .unwrap();

    // No text asked for, no screen to watch: honestly unknown.
    assert_eq!(computer.step(&[click()], ObserveMode::None).unwrap().effect, StepEffect::Unknown);

    assert!(computer.step(&[], ObserveMode::Diff).unwrap().text.unwrap().full);
    let idle = computer.step(&[click()], ObserveMode::Diff).unwrap();
    assert_eq!(idle.effect, StepEffect::NoChange);
    assert_eq!(idle.text.unwrap().text, "no changes\n");

    armed.store(true, Ordering::SeqCst);
    let reacted = computer.step(&[click()], ObserveMode::DiffAndScreenshot).unwrap();
    assert_eq!(reacted.effect, StepEffect::Changed);
    assert!(reacted.text.unwrap().text.contains("Details"));
    assert!(reacted.screenshot.is_none());
    assert!(reacted.notes.iter().any(|n| n.contains("no screenshot")), "{:?}", reacted.notes);
}

#[cfg(feature = "safety")]
#[test]
fn the_kill_switch_stops_a_step() {
    let computer = Computer::builder().mock().guarded().settle(SettleOptions::quick()).build().unwrap();
    let mock = computer.mock_computer().unwrap().clone();
    mock.set_frame(solid(10));

    // Tripped half way through a batch: what ran is reported, nothing is observed.
    let handle = computer.abort_handle().unwrap();
    let stopper = handle.clone();
    let stop = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        stopper.abort("user took over");
    });
    let actions = [click(), Action::Wait { ms: 120 }, Action::TypeText { text: "too late".into() }];
    let step = computer.step(&actions, ObserveMode::DiffAndScreenshot).unwrap();
    stop.join().unwrap();
    assert_eq!(step.effect, StepEffect::Cancelled);
    assert!(!step.is_ok() && step.performed >= 1 && step.performed < actions.len());
    assert!(step.text.is_none() && step.screenshot.is_none());
    assert!(!mock.events().iter().any(|e| matches!(e, InputEvent::TypeText(_))));

    // Tripped beforehand: the step does not start.
    assert!(matches!(computer.step(&[click()], ObserveMode::Diff), Err(Error::Cancelled(_))));
    handle.reset();
    assert!(computer.step(&[click()], ObserveMode::Diff).is_ok());
}

#[cfg(all(feature = "daemon", any(unix, windows)))]
#[test]
fn connected_to_a_daemon_the_step_is_one_round_trip() {
    use computer_use::daemon::ServerConfig;

    let socket_dir = common::PrivateSocketDir::new("step");
    let socket = socket_dir.socket();
    let (backend, mock, armed) = reacting();
    let host = Computer::from_backend(backend);
    let running = host.daemon_server(ServerConfig::at(&socket)).unwrap().spawn();
    let client = Computer::builder()
        .daemon_at(&socket)
        .settle(SettleOptions { quiet: Duration::from_millis(30), ..SettleOptions::default() })
        .build()
        .unwrap();

    let first = client.step(&[click()], ObserveMode::DiffAndScreenshot).unwrap();
    assert!(first.server_side && first.is_ok() && first.performed == 1);
    assert!(mock.take_events().contains(&InputEvent::MouseMove(OK_CENTER)), "the daemon clicked");
    assert!(first.text.as_ref().unwrap().full);
    assert_eq!(first.screenshot.as_ref().unwrap().frame.rgba(0, 0), [10, 10, 10, 10]);
    assert!(first.timings.settle >= Duration::from_millis(30), "{:?}", first.timings);
    assert!(first.timings.total >= first.timings.settle + first.timings.act);

    // "Stable" does not say "unchanged"; the observation does.
    let idle = client.step(&[click()], ObserveMode::Diff).unwrap();
    assert_eq!(idle.effect, StepEffect::NoChange);
    assert_eq!(idle.text.unwrap().text, "no changes\n");
    assert_eq!(client.step(&[click()], ObserveMode::Screenshot).unwrap().effect, StepEffect::Unknown);

    armed.store(true, Ordering::SeqCst);
    let reacted = client.step(&[click()], ObserveMode::DiffAndScreenshot).unwrap();
    assert_eq!(reacted.effect, StepEffect::Changed);
    assert!(reacted.text.unwrap().text.contains("Details"));
    assert_eq!(reacted.screenshot.unwrap().frame.rgba(0, 0), [200, 200, 200, 200]);

    // A failing action is reported the same way as locally.
    let actions = [Action::Press { element: ElementId("gone".into()), action: None }, click()];
    let failed = client.step(&actions, ObserveMode::None).unwrap();
    assert_eq!((failed.performed, failed.failure.as_ref().map(|f| f.index)), (0, Some(0)));

    // A guard on this side must see every action, so the step goes through it instead.
    #[cfg(feature = "safety")]
    {
        let guarded =
            Computer::builder().daemon_at(&socket).guarded().settle(SettleOptions::quick()).build().unwrap();
        let step = guarded.step(&[click()], ObserveMode::None).unwrap();
        assert!(!step.server_side && step.performed == 1);
        assert_eq!(guarded.guard().unwrap().stats().allowed, 1);
    }

    drop(client);
    running.stop().unwrap();
}
