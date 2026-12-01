//! Interaction tests through a real stack built from the platform-independent crates:
//!
//! ```text
//! client (Rust, JSON or binary)  ── socket ──  daemon server
//!                                                 └ recording (cu-record)
//!                                                     └ guard (cu-safety)
//!                                                         └ ForwardingProbe (MockComputer)
//! ```
//!
//! with cu-wait settling, cu-observe observing and cu-query selecting over the client end.

mod common;

use std::sync::Arc;
use std::time::Duration;

use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{
    Accessibility, AppControl, AppInfo, Backend, CaptureOptions, Element, ElementId, Error, InputDriver,
    MouseButton, Point, Rect, ScreenCapture, Tree, TreeOptions, WindowId, WindowInfo,
};
use cu_daemon::codec::Encoding;
use cu_daemon::{Client, ClientOptions, RunningServer, Server, ServerConfig};
use cu_record::{
    Outcome, RecordOptions, Recorder, RecordingBackend, Redaction, ReplayBackend, ReplayOptions, Sink,
};
use cu_safety::{GuardedBackend, Policy};
use cu_wait::testing::forwarding::{unforwarded, ForwardingProbe};

const OK: Point = Point::new(340.0, 415.0);
/// A second app whose window the policy denies, so screenshots must black it out.
const SECRET_PID: i32 = 5151;
const SECRET_WINDOW: Rect = Rect::new(900.0, 100.0, 200.0, 200.0);

struct Stack {
    probe: Arc<ForwardingProbe>,
    guard: GuardedBackend,
    recorder: Option<Recorder>,
    server: Option<RunningServer>,
    path: std::path::PathBuf,
}

impl Stack {
    fn new(policy: Policy) -> Stack {
        let probe = ForwardingProbe::new();
        let mock = probe.mock();
        let mut apps = mock.running_apps().unwrap();
        apps.push(AppInfo {
            pid: SECRET_PID,
            name: "Secrets".into(),
            bundle_id: Some("com.example.Secrets".into()),
            path: None,
            active: false,
            hidden: false,
        });
        mock.set_apps(apps);
        let mut windows = mock.windows().unwrap();
        windows.push(WindowInfo {
            id: WindowId(2),
            pid: SECRET_PID,
            app_name: "Secrets".into(),
            title: "Vault".into(),
            bounds: SECRET_WINDOW,
            layer: 0,
            on_screen: true,
        });
        mock.set_windows(windows);
        mock.set_frame(MockComputer::test_pattern(1280, 800, MockComputer::DISPLAY));

        let guard = GuardedBackend::new(probe.backend(), policy).unwrap();
        let options = RecordOptions { redaction: Redaction::keep_text(), ..RecordOptions::default() };
        let (recorded, recorder) = RecordingBackend::wrap(guard.backend(), Sink::Memory, options).unwrap();
        let path = common::temp_dir().join("d.sock");
        let mut config = ServerConfig::at(&path);
        config.shm.slot_capacity = 5 << 20;
        let server = Server::bind(recorded, config).unwrap().spawn();
        Stack { probe, guard, recorder: Some(recorder), server: Some(server), path }
    }

    fn client(&self, encoding: Encoding) -> Client {
        let mut options = ClientOptions::unix(&self.path);
        options.encoding = encoding;
        Client::with_options(options).unwrap()
    }

    fn finish(&mut self) -> cu_record::Trajectory {
        self.server.take().unwrap().stop().unwrap();
        self.recorder.take().unwrap().finish().unwrap().trajectory.unwrap()
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        if let Some(server) = self.server.take() {
            let _ = server.stop();
        }
    }
}

fn deny_secrets() -> Policy {
    let mut policy = Policy::default();
    policy.apps.deny = vec!["Secrets".into()];
    policy
}

fn encodings() -> [Encoding; 2] {
    [Encoding::Json, Encoding::Binary]
}

#[test]
fn defaulted_methods_reach_the_innermost_backend_through_every_layer() {
    let stack = Stack::new(Policy::default());
    for encoding in encodings() {
        let backend = stack.client(encoding).into_backend();
        assert_eq!(unforwarded(&stack.probe, &backend), Vec::<&str>::new(), "{encoding:?}");
    }
}

#[test]
fn guard_kill_switch_is_cancelled_on_the_wire_in_the_recording_and_in_replay() {
    let mut stack = Stack::new(Policy::default());
    let client = stack.client(Encoding::Binary);
    client.click(OK, MouseButton::Left, 1, Default::default()).unwrap();
    stack.guard.abort_handle().abort("operator pressed stop");
    let err = client.click(OK, MouseButton::Left, 1, Default::default()).unwrap_err();
    assert!(matches!(&err, Error::Cancelled(m) if m.contains("operator pressed stop")), "{err:?}");
    assert_eq!(err.code(), "cancelled");
    // Letting go is never blocked, and reaches the innermost driver.
    let released = stack.probe.mock().release_all_count();
    client.release_all().unwrap();
    assert!(stack.probe.mock().release_all_count() > released);

    let trajectory = Arc::new(stack.finish());
    let clicks: Vec<_> = trajectory.calls().filter(|(_, c)| c.call.op() == "click").collect();
    assert_eq!(clicks.len(), 2);
    assert!(matches!(&clicks[0].1.result, Outcome::Ok(_)));
    assert!(
        matches!(&clicks[1].1.result, Outcome::Err(e) if e.code == "cancelled"),
        "{:?}",
        clicks[1].1.result
    );

    let (replay, handle) = ReplayBackend::serve(trajectory.clone(), ReplayOptions::strict());
    replay.input.click(OK, MouseButton::Left, 1, Default::default()).unwrap();
    let replayed = replay.input.click(OK, MouseButton::Left, 1, Default::default()).unwrap_err();
    assert!(matches!(replayed, Error::Cancelled(_)), "{replayed:?}");
    // The client's release_all, then the daemon's own on shutdown: both recorded, both replayed.
    let releases = trajectory.calls().filter(|(_, c)| c.call.op() == "release_all").count();
    assert_eq!(releases, 2);
    replay.input.release_all().unwrap();
    replay.input.release_all().unwrap();
    assert!(handle.report().is_exact(), "{:?}", handle.report());
}

#[test]
fn daemon_kill_switch_reaches_the_rust_client_as_cancelled() {
    let stack = Stack::new(Policy::default());
    stack.server.as_ref().unwrap().handle().set_kill_switch(true, Some("hotkey"));
    for encoding in encodings() {
        let client = stack.client(encoding);
        let err = client.click(OK, MouseButton::Left, 1, Default::default()).unwrap_err();
        assert!(matches!(&err, Error::Cancelled(m) if m.contains("hotkey")), "{encoding:?}: {err:?}");
        client.release_all().unwrap();
        client.capture(&CaptureOptions::default()).unwrap();
    }
}

#[test]
fn daemon_kill_switch_stops_a_guarded_recorded_drag_mid_path() {
    // The drag stays one call through every layer — the guard checked its whole path, the
    // recorder records one drag — yet the daemon's kill switch stops it part way.
    let mut stack = Stack::new(Policy::default());
    let client = Arc::new(stack.client(Encoding::Binary));
    let path = [OK, Point::new(360.0, 430.0), Point::new(380.0, 450.0)];
    let dragger = {
        let client = client.clone();
        std::thread::spawn(move || client.drag(&path, MouseButton::Left, Duration::from_secs(30)))
    };
    let mock = stack.probe.mock();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !mock.events().iter().any(|e| matches!(e, InputEvent::MouseDown { .. })) {
        assert!(std::time::Instant::now() < deadline, "the drag never started");
        std::thread::sleep(Duration::from_millis(1));
    }
    let tripped = std::time::Instant::now();
    stack.server.as_ref().unwrap().handle().set_kill_switch(true, Some("hotkey"));
    let err = dragger.join().unwrap().unwrap_err();
    assert!(tripped.elapsed() < Duration::from_secs(2), "{:?}", tripped.elapsed());
    assert!(matches!(&err, Error::Cancelled(m) if m.contains("hotkey")), "{err:?}");

    let events = mock.take_events();
    assert!(!events.iter().any(|e| matches!(e, InputEvent::MouseDrag { .. })), "{events:?}");
    assert_eq!(events.iter().filter(|e| matches!(e, InputEvent::MouseUp { .. })).count(), 1, "{events:?}");
    assert!(matches!(events.last(), Some(InputEvent::MouseUp { at, .. }) if *at == OK), "{events:?}");

    // The input lock is free again once the switch is released.
    stack.server.as_ref().unwrap().handle().set_kill_switch(false, None);
    client.mouse_move(OK).unwrap();

    let trajectory = stack.finish();
    let drags: Vec<_> = trajectory.calls().filter(|(_, c)| c.call.op() == "drag").collect();
    assert_eq!(drags.len(), 1, "recorded as one drag");
    assert!(
        matches!(&drags[0].1.result, Outcome::Err(e) if e.code == "cancelled"),
        "{:?}",
        drags[0].1.result
    );
}

#[test]
fn redaction_happens_before_recording_and_before_the_wire() {
    let mut stack = Stack::new(deny_secrets());
    let inside = Point::new(SECRET_WINDOW.x + 50.0, SECRET_WINDOW.y + 50.0);
    for encoding in encodings() {
        let frame = stack.client(encoding).capture(&CaptureOptions::default()).unwrap();
        let (px, py) = frame.point_to_pixel(inside);
        assert_eq!(
            frame.rgba(px as u32, py as u32)[..3],
            [0, 0, 0],
            "{encoding:?}: the client saw the window"
        );
        let (ox, oy) = frame.point_to_pixel(OK);
        assert_ne!(frame.rgba(ox as u32, oy as u32)[..3], [0, 0, 0], "allowed content stays");
    }
    let trajectory = stack.finish();
    let mut frames = 0;
    for item in trajectory.frames() {
        let frame = item.frame.unwrap();
        let (px, py) = frame.point_to_pixel(inside);
        assert_eq!(frame.rgba(px as u32, py as u32)[..3], [0, 0, 0], "the recording kept the window");
        frames += 1;
    }
    assert!(frames > 0);
}

#[test]
fn refusals_by_policy_stay_blocked_and_recorded() {
    let mut stack = Stack::new(deny_secrets());
    let client = stack.client(Encoding::Json);
    let inside = Point::new(SECRET_WINDOW.x + 10.0, SECRET_WINDOW.y + 10.0);
    let err = client.click(inside, MouseButton::Left, 1, Default::default()).unwrap_err();
    assert!(matches!(err, Error::Blocked(_)), "{err:?}");
    assert!(!stack
        .probe
        .mock()
        .events()
        .iter()
        .any(|e| matches!(e, cu_core::mock::InputEvent::MouseDown { .. })));
    let trajectory = stack.finish();
    assert!(trajectory
        .calls()
        .any(|(_, c)| c.call.op() == "click" && matches!(&c.result, Outcome::Err(e) if e.code == "blocked")));
}

#[test]
fn settle_and_wait_work_over_the_guarded_recorded_daemon() {
    let stack = Stack::new(Policy::default());
    let waiter = cu_wait::Waiter::new(stack.client(Encoding::Binary).into_backend());
    let options = cu_wait::SettleOptions {
        reaction_window: Duration::from_millis(30),
        ..cu_wait::SettleOptions::after_action()
    };
    let report = waiter.act_and_settle(&[cu_core::Action::click(OK)], &options).unwrap();
    assert_eq!(report.effect, cu_wait::ActEffect::NoChange);
    let found = waiter
        .wait_for_element(
            cu_wait::ElementMatcher::selector(r#"button[title="OK"]"#).unwrap(),
            cu_wait::ElementState::Enabled,
            &cu_wait::WaitOptions::timeout(Duration::from_secs(5)),
        )
        .unwrap();
    assert_eq!(found.polls, 1);
    // A tripped kill switch ends a wait promptly with Cancelled instead of polling to the deadline.
    stack.guard.abort_handle().abort("stop");
    let err = waiter.act_and_settle(&[cu_core::Action::click(OK)], &options).unwrap_err();
    assert!(matches!(err, Error::Cancelled(_)), "{err:?}");
}

#[test]
fn observation_of_a_denied_app_through_the_stack_leaks_nothing() {
    let mut policy = Policy::default();
    policy.apps.deny = vec!["MockApp".into()];
    policy.reads.hide_denied_titles = true;
    let stack = Stack::new(policy);
    for encoding in encodings() {
        let backend = stack.client(encoding).into_backend();
        let options = cu_observe::ObserveOptions { screenshot: true, ..Default::default() };
        let obs = cu_observe::observe(&backend, &options);
        let text = obs.render(&cu_observe::RenderOptions::new(cu_observe::Format::Outline)).text;
        assert!(!text.contains("OK") && !text.contains("Mock Window"), "{encoding:?}: {text}");
        assert!(obs.notes.iter().any(|n| n.contains("blocked")), "{encoding:?}: {:?}", obs.notes);
    }
}

// ---- element trees through both encodings ---------------------------------------------------

/// Every `Element` field set, with awkward but finite values.
fn full_element(i: usize) -> Element {
    let mut e = Element::new(format!("AXGroup{i}"));
    e.id = Some(ElementId::new(format!("id-{i}-\u{1F600}")));
    e.subrole = Some("AXSubrole".into());
    e.title = Some(format!("title \"{i}\"\n\t\\"));
    e.value = Some(String::new());
    e.description = Some("d\u{0}e\u{7f}".into());
    e.identifier = Some(format!("ident{i}"));
    e.frame = Some(Rect::new(i as f64 + 0.1, -0.0, 6.999999999999999e23, 1e-300));
    e.enabled = i.is_multiple_of(2);
    e.focused = i.is_multiple_of(3);
    e.selected = i.is_multiple_of(5);
    e.actions = vec!["AXPress".into(), "AXShowMenu".into()];
    e
}

/// A chain `depth` levels deep, each level with a leaf sibling, every field populated.
fn deep_tree(depth: usize) -> Tree {
    let mut node = full_element(depth);
    for level in (0..depth).rev() {
        let mut parent = full_element(level);
        parent.children = vec![node, full_element(10_000 + level)];
        node = parent;
    }
    Tree { pid: MockComputer::PID, app_name: "Deep".into(), root: node, truncated: false }
}

fn max_depth(e: &Element) -> usize {
    e.iter().map(|(_, d)| d).max().unwrap_or(0)
}

/// Drop a tree without recursion (cu-core's derived Drop recurses once per level).
fn dismantle(tree: Tree) {
    let mut stack = vec![tree.root];
    while let Some(mut e) = stack.pop() {
        stack.append(&mut e.children);
    }
}

#[test]
fn deep_trees_round_trip_exactly_in_both_encodings() {
    let stack = Stack::new(Policy::default());
    for depth in [1, 70, 300, cu_daemon::codec::MAX_ELEMENT_DEPTH as usize] {
        let tree = deep_tree(depth);
        stack.probe.mock().set_tree(tree.clone());
        for encoding in encodings() {
            let got = stack.client(encoding).tree(&TreeOptions::default());
            let got = got.unwrap_or_else(|e| panic!("depth {depth}, {encoding:?}: {e}"));
            assert!(!got.truncated, "depth {depth}, {encoding:?}");
            assert!(got == tree, "depth {depth}, {encoding:?}: the tree changed on the way");
            // The selector engine finds the deepest element at the same path either way.
            let deepest = format!("[identifier=\"ident{depth}\"]");
            let at = cu_query::select_one(&got, &deepest).unwrap().path.to_string();
            assert_eq!(at, cu_query::select_one(&tree, &deepest).unwrap().path.to_string());
            dismantle(got);
        }
        dismantle(tree);
    }
}

#[test]
fn trees_deeper_than_the_wire_allows_are_truncated_identically_not_refused() {
    let stack = Stack::new(Policy::default());
    let limit = cu_daemon::codec::MAX_ELEMENT_DEPTH as usize;
    let tree = deep_tree(limit + 200);
    stack.probe.mock().set_tree(tree);
    let mut answers = Vec::new();
    for encoding in encodings() {
        let got = stack.client(encoding).tree(&TreeOptions::default()).unwrap();
        assert!(got.truncated, "{encoding:?}");
        assert_eq!(max_depth(&got.root), limit, "{encoding:?}");
        answers.push(got);
    }
    assert!(answers[0] == answers[1], "JSON and binary clients see different trees");
    answers.into_iter().for_each(dismantle);
}

#[test]
fn non_finite_frames_do_not_break_json_clients() {
    let stack = Stack::new(Policy::default());
    let mut tree = deep_tree(3);
    tree.root.children[0].frame = Some(Rect::new(f64::NAN, 0.0, 1.0, f64::INFINITY));
    stack.probe.mock().set_tree(tree);
    let mut answers = Vec::new();
    for encoding in encodings() {
        let got = stack.client(encoding).tree(&TreeOptions::default()).unwrap();
        assert_eq!(got.root.children[0].frame, None, "{encoding:?}");
        answers.push(got);
    }
    assert!(answers[0] == answers[1]);
}

/// The client end is an ordinary Backend, so the frontends can be stacked on it too.
#[allow(dead_code)]
fn assert_backend(_: &Backend) {}
