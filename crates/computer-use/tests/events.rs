//! Event-driven waiting, with scripted change sources and a virtual clock: what the real
//! machine's capture stream, accessibility observer and app monitor do, minus the machine.
#![cfg(feature = "wait")]

use std::sync::Arc;
use std::time::Duration;

use computer_use::core::mock::MockComputer;
use computer_use::core::{Element, Rect, Tree};
use computer_use::wait::testing::{paint, solid, ScriptedScreen};
use computer_use::wait::{ChangeEvent, ChangeKind, ChangeKinds, Clock, ManualClock};
use computer_use::{Computer, Error, SettleOptions};

const SCREEN: Rect = Rect::new(0.0, 0.0, 200.0, 100.0);
const WHITE: [u8; 4] = [255, 255, 255, 255];
const GREY: [u8; 4] = [40, 40, 40, 255];

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A computer whose screen follows `script` on a virtual clock.
fn scripted(
    clock: &ManualClock,
    script: impl Fn(Duration) -> computer_use::Frame + Send + Sync + 'static,
) -> (Computer, Arc<ScriptedScreen>, MockComputer) {
    let screen = Arc::new(ScriptedScreen::new(clock, script));
    let mock = MockComputer::new();
    let computer = Computer::builder()
        .backend(ScriptedScreen::backend(&screen, &mock))
        .clock(Arc::new(clock.clone()))
        .event_fallback(Duration::from_secs(10))
        .build()
        .unwrap();
    (computer, screen, mock)
}

fn still() -> computer_use::Frame {
    solid(200, 100, SCREEN, GREY)
}

#[test]
fn a_still_screen_settles_on_two_captures_when_frames_are_announced() {
    // Polling: the screen is sampled again and again until the quiet period has passed.
    let clock = ManualClock::new();
    let (computer, screen, _) = scripted(&clock, |_| still());
    let polled = computer.settle().unwrap();
    assert!(polled.settled && !polled.changed);
    let polling_captures = screen.captures();
    assert!(polling_captures > 2, "polling samples repeatedly: {polling_captures}");

    // Event-driven: nothing is announced, so the wait sleeps through the quiet period and
    // samples once to confirm.
    let clock = ManualClock::new();
    let (computer, screen, _) = scripted(&clock, |_| still());
    assert!(!computer.event_status().screen);
    computer.change_feed().declare(ChangeKinds::SCREEN);
    assert!(computer.event_status().screen);
    let settled = computer.settle().unwrap();
    assert!(settled.settled && !settled.changed);
    assert_eq!(screen.captures(), 2, "the reference frame and one confirmation");
    assert_eq!(clock.now(), SettleOptions::default().quiet);
}

#[test]
fn act_returns_as_soon_as_the_announced_change_has_settled() {
    let clock = ManualClock::new();
    let button = Rect::new(20.0, 20.0, 40.0, 20.0);
    let (computer, screen, _) =
        scripted(&clock, move |now| if now >= ms(300) { paint(&still(), button, WHITE) } else { still() });
    let feed = computer.change_feed();
    feed.declare(ChangeKinds::SCREEN);
    let announce = feed.clone();
    clock.at(ms(300), move || announce.push(ChangeEvent::new(ChangeKind::Screen).with_rect(button)));

    // The reaction window is long; the event ends the wait for a reaction at once.
    let options = SettleOptions { reaction_window: Duration::from_secs(5), ..SettleOptions::default() };
    let (_, after) = computer.act_with(&options, |_| Ok(())).unwrap();
    assert!(after.settled && after.changed);
    let bounds = after.changed_bounds.expect("the settle says where the screen changed");
    assert!(bounds.intersects(&button), "{bounds:?}");
    // Changed at 300 ms, quiet for 100 ms: done well before the reaction window ends.
    assert!(after.elapsed >= ms(400) && after.elapsed < ms(600), "{:?}", after.elapsed);
    assert!(screen.captures() <= 5, "no polling while waiting for the change: {}", screen.captures());
    assert_eq!(computer.event_status().screen_events, 1);
}

fn tree_with_button(title: &str) -> Tree {
    let mut button = Element::new("AXButton");
    button.title = Some(title.into());
    button.frame = Some(Rect::new(10.0, 10.0, 20.0, 20.0));
    button.actions = vec!["AXPress".into()];
    let mut root = Element::new("AXApplication");
    root.children = vec![button];
    Tree { pid: MockComputer::PID, app_name: "MockApp".into(), root, truncated: false }
}

const CONTINUE: &str = r#"button[title="Continue"]"#;
const UI: ChangeKinds = ChangeKinds::ACCESSIBILITY
    .union(ChangeKinds::SCREEN)
    .union(ChangeKinds::WINDOWS)
    .union(ChangeKinds::FRONTMOST_APP);

#[test]
fn wait_for_wakes_on_the_event_and_not_before() {
    let clock = ManualClock::new();
    let (computer, _, mock) = scripted(&clock, |_| still());
    let feed = computer.change_feed();
    feed.declare(UI);

    // The button appears five seconds in, and the application says so.
    let (appear, announce) = (mock.clone(), feed.clone());
    clock.at(Duration::from_secs(5), move || {
        appear.set_tree(tree_with_button("Continue"));
        announce.push(ChangeEvent::new(ChangeKind::Accessibility).with_pid(MockComputer::PID));
    });
    let located = computer.wait_for(CONTINUE, Duration::from_secs(60)).unwrap();
    assert!(located.pressable);
    assert_eq!(clock.now(), Duration::from_secs(5), "returned at the instant of the event");
    assert_eq!(computer.event_status().accessibility_events, 1);
}

#[test]
fn an_unannounced_change_is_caught_by_the_fallback_look() {
    let clock = ManualClock::new();
    let (computer, _, mock) = scripted(&clock, |_| still());
    computer.change_feed().declare(UI);

    // The application changes without a word: nothing polls, so it is the fallback look
    // (every 10 s in this test) that finds the button.
    let appear = mock.clone();
    clock.at(Duration::from_secs(5), move || appear.set_tree(tree_with_button("Continue")));
    computer.wait_for(CONTINUE, Duration::from_secs(60)).unwrap();
    assert_eq!(clock.now(), Duration::from_secs(10));
}

#[test]
fn a_new_frame_also_wakes_a_wait_for_an_element() {
    let clock = ManualClock::new();
    let (computer, _, mock) = scripted(&clock, |_| still());
    let feed = computer.change_feed();
    feed.declare(UI);
    let (appear, announce) = (mock.clone(), feed.clone());
    clock.at(Duration::from_secs(3), move || {
        appear.set_tree(tree_with_button("Continue"));
        announce.push(ChangeKind::Screen);
    });
    computer.wait_for(CONTINUE, Duration::from_secs(60)).unwrap();
    assert_eq!(clock.now(), Duration::from_secs(3));
}

#[test]
fn without_announcements_waits_poll_with_back_off() {
    let clock = ManualClock::new();
    let (computer, _, mock) = scripted(&clock, |_| still());
    let appear = mock.clone();
    clock.at(Duration::from_secs(5), move || appear.set_tree(tree_with_button("Continue")));
    computer.wait_for(CONTINUE, Duration::from_secs(60)).unwrap();
    // Found at the first poll after it appeared: at most one back-off interval late.
    let late = clock.now() - Duration::from_secs(5);
    assert!(late <= ms(64), "{late:?}");

    // A fixed interval is honoured when asked for.
    let clock = ManualClock::new();
    let screen = Arc::new(ScriptedScreen::new(&clock, |_| still()));
    let mock = MockComputer::new();
    let computer = Computer::builder()
        .backend(ScriptedScreen::backend(&screen, &mock))
        .clock(Arc::new(clock.clone()))
        .poll_interval(Duration::from_secs(2))
        .build()
        .unwrap();
    let appear = mock.clone();
    clock.at(Duration::from_secs(5), move || appear.set_tree(tree_with_button("Continue")));
    computer.wait_for(CONTINUE, Duration::from_secs(60)).unwrap();
    assert_eq!(clock.now(), Duration::from_secs(6));
}

#[test]
fn waits_time_out_on_the_virtual_clock_with_the_asked_deadline() {
    let clock = ManualClock::new();
    let (computer, _, _) = scripted(&clock, |_| still());
    computer.change_feed().declare(UI);
    let err = computer.wait_for(CONTINUE, Duration::from_secs(25)).unwrap_err();
    match err {
        Error::Timeout(timeout, what) => {
            assert_eq!(timeout, Duration::from_secs(25));
            assert!(what.contains("selector") && what.contains("no element matches"), "{what}");
        }
        other => panic!("expected a timeout, got {other}"),
    }
    assert_eq!(clock.now(), Duration::from_secs(25));
}

#[test]
fn a_region_settle_ignores_frames_that_redraw_elsewhere() {
    let region = Rect::new(0.0, 0.0, 80.0, 50.0);
    let video = Rect::new(120.0, 60.0, 60.0, 30.0);
    // A "video" in the corner: a different shade every 20 ms, forever.
    let script = move |now: Duration| {
        let shade = ((now.as_millis() / 20) % 200) as u8 + 50;
        paint(&still(), video, [shade, shade, shade, 255])
    };
    let announce_video = |clock: &ManualClock, computer: &Computer| {
        for tick in 1..200u64 {
            let feed = computer.change_feed();
            clock.at(ms(tick * 20), move || feed.push(ChangeEvent::new(ChangeKind::Screen).with_rect(video)));
        }
    };
    let options = SettleOptions { timeout: Duration::from_secs(1), ..SettleOptions::default() };

    // The whole screen never settles...
    let clock = ManualClock::new();
    let (computer, _, _) = scripted(&clock, script);
    computer.change_feed().declare(ChangeKinds::SCREEN);
    announce_video(&clock, &computer);
    let whole = computer.settle_with(&options).unwrap();
    assert!(!whole.settled && whole.changed);

    // ...but the region does, without once being woken by the video's frames.
    let clock = ManualClock::new();
    let (computer, screen, _) = scripted(&clock, script);
    computer.change_feed().declare(ChangeKinds::SCREEN);
    announce_video(&clock, &computer);
    let part = computer.settle_region(region, &options).unwrap();
    assert!(part.settled && !part.changed);
    assert_eq!(screen.captures(), 2, "the reference frame and one confirmation");
    assert_eq!(clock.now(), options.quiet);
    assert!(computer.event_status().screen_events >= 4, "the frames were announced all the while");

    // A frame that does touch the region restarts its quiet period.
    let clock = ManualClock::new();
    let inside = Rect::new(10.0, 10.0, 20.0, 20.0);
    let (computer, _, _) =
        scripted(&clock, move |now| if now >= ms(50) { paint(&still(), inside, WHITE) } else { still() });
    let feed = computer.change_feed();
    feed.declare(ChangeKinds::SCREEN);
    clock.at(ms(50), move || feed.push(ChangeEvent::new(ChangeKind::Screen).with_rect(inside)));
    let part = computer.settle_region(region, &options).unwrap();
    assert!(part.settled && part.changed);
    assert!(part.elapsed >= ms(150), "{:?}", part.elapsed);

    // A region off the screen is an error, not a silent full-screen settle.
    let off = Rect::new(5000.0, 5000.0, 10.0, 10.0);
    assert!(matches!(computer.settle_region(off, &options), Err(Error::InvalidArgument(_))));
}

#[test]
fn a_backend_that_reports_no_capture_permission_is_not_asked_to_capture() {
    use computer_use::core::{CaptureOptions, DisplayInfo, Frame, Permission, ScreenCapture};
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Forbidden(AtomicU32);
    impl ScreenCapture for Forbidden {
        fn displays(&self) -> computer_use::Result<Vec<DisplayInfo>> {
            Ok(Vec::new())
        }
        fn capture(&self, _: &CaptureOptions) -> computer_use::Result<Frame> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(Error::PermissionDenied(Permission::ScreenRecording))
        }
        fn has_permission(&self) -> Option<bool> {
            Some(false)
        }
    }

    let screen = Arc::new(Forbidden(AtomicU32::new(0)));
    let backend = computer_use::Backend { screen: screen.clone(), ..MockComputer::new().backend() };
    let computer = Computer::from_backend(backend);
    assert_eq!(computer.can_capture(), Some(false));
    let report = computer.permissions();
    assert_eq!(report.screen_recording, computer_use::PermissionState::Denied);
    assert_eq!(report.missing(), vec![Permission::ScreenRecording]);

    let blind = SettleOptions { blind_wait: ms(20), ..SettleOptions::default() };
    let settled = computer.settle_with(&blind).unwrap();
    assert!(!settled.settled && settled.frame.is_none());
    assert_eq!(screen.0.load(Ordering::SeqCst), 0, "the settle went straight to the blind pause");

    // A capturer that cannot tell (the default) is simply tried.
    let mock = Computer::mock();
    assert_eq!(mock.can_capture(), None);
    assert!(mock.permissions().all_granted());
}
