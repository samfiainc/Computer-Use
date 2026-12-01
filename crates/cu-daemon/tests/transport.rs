//! Frame transfer (shared memory and inline), events, cancellation and the kill switch.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::Daemon;
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{
    Action, AppControl, AppInfo, CaptureOptions, CaptureTarget, DisplayId, Error, Frame, InputDriver,
    Modifiers, MouseButton, PixelFormat, Point, Rect, ScreenCapture,
};
use cu_daemon::shm::ShmReader;
use cu_daemon::{Call, Client, Event, FrameData, Reply, StepStatus, Subscribe, Topic, Transport};

fn opts() -> CaptureOptions {
    CaptureOptions::default()
}

fn solid(value: u8, sequence: u64) -> Frame {
    let mut f = Frame::new(
        64,
        64,
        256,
        PixelFormat::Bgra8,
        Rect::new(0.0, 0.0, 64.0, 64.0),
        vec![value; 64 * 64 * 4],
    );
    f.sequence = sequence;
    f
}

#[test]
fn frames_travel_through_shared_memory() {
    let daemon = Daemon::start();
    let client = daemon.client();
    let expected = daemon.mock.capture(&opts()).unwrap();

    let view = client.capture_view(&opts()).unwrap();
    assert!(view.is_shared() && view.is_current());
    let FrameData::Shm(shm) = &view.info.data else { panic!("expected shm, got {:?}", view.info.data) };
    #[cfg(unix)]
    assert!(shm.name.starts_with("/cu-") && shm.name.len() <= 31);
    // Windows: a named section in this logon session's namespace.
    #[cfg(windows)]
    assert!(shm.name.starts_with("Local\\cu-"), "{}", shm.name);
    assert_eq!(shm.len as usize, expected.data.len());
    // Zero-copy access sees exactly the captured pixels.
    assert!(view.with_bytes(|bytes| bytes == &expected.data[..]).unwrap());
    let frame = view.to_frame().unwrap().unwrap();
    assert_eq!((frame.width, frame.height, frame.stride), (2560, 1600, 10240));
    assert!(frame.data[..] == expected.data[..]);

    // An independent reader (what a client in another language would do) agrees.
    let reader = ShmReader::open(&shm.name).unwrap();
    assert!(reader.with_bytes(shm, |bytes| bytes == &expected.data[..]).unwrap());

    let stats = client.stats().unwrap();
    assert_eq!((stats.frames_shm, stats.frames_inline), (1, 0));

    // The object is private to the user and disappears with the daemon.
    let name = shm.name.clone();
    drop(daemon);
    assert!(ShmReader::open(&name).is_err());
    assert!(view.is_current(), "an existing mapping outlives the unlink");
}

#[test]
fn recycled_slots_are_detected_and_capture_recovers() {
    let daemon = Daemon::with(|c| c.shm.slots = 2);
    let client = daemon.client();
    daemon.mock.set_frame(solid(1, 0));
    let first = client.capture_view(&opts()).unwrap();
    assert_eq!(first.with_bytes(|b| b[0]), Some(1));
    for value in 2..=3 {
        daemon.mock.set_frame(solid(value, 0));
        client.capture_view(&opts()).unwrap();
    }
    assert!(!first.is_current());
    assert_eq!(first.with_bytes(|b| b[0]), None);
    assert!(first.to_frame().unwrap().is_none());
    // The trait-level capture never hands back a recycled frame.
    assert!(client.capture(&opts()).unwrap().data.iter().all(|&b| b == 3));
}

#[test]
fn an_unchanged_frame_is_not_copied_again() {
    /// A capture backend with a warm frame cache: the same frame until told otherwise.
    struct Cached(std::sync::Mutex<Frame>);
    impl ScreenCapture for Cached {
        fn displays(&self) -> cu_core::Result<Vec<cu_core::DisplayInfo>> {
            Ok(vec![])
        }
        fn capture(&self, _: &CaptureOptions) -> cu_core::Result<Frame> {
            Ok(self.0.lock().unwrap().clone())
        }
    }
    let cached = Arc::new(Cached(std::sync::Mutex::new(solid(9, 41))));
    let mut backend = MockComputer::new().backend();
    backend.screen = cached.clone();
    let dir = common::temp_dir();
    let server =
        cu_daemon::Server::bind(backend, cu_daemon::ServerConfig::at(dir.join("d.sock"))).unwrap().spawn();
    let client = cu_daemon::Client::connect(dir.join("d.sock")).unwrap();

    let a = client.capture_view(&opts()).unwrap();
    let b = client.capture_view(&opts()).unwrap();
    assert_eq!(a.info.data, b.info.data, "same slot, same sequence");
    assert_eq!(a.info.frame_id, b.info.frame_id);
    let stats = client.stats().unwrap();
    assert_eq!((stats.frames_shm, stats.frames_shm_reused), (2, 1));

    *cached.0.lock().unwrap() = solid(10, 42);
    let c = client.capture_view(&opts()).unwrap();
    assert_ne!(c.info.data, a.info.data);
    assert_eq!(c.with_bytes(|b| b[0]), Some(10));
    assert_eq!(a.with_bytes(|b| b[0]), Some(9), "the older frame is still in its slot");
    server.stop().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn inline_is_the_fallback_whenever_shared_memory_is_not_an_option() {
    let expected = MockComputer::new().capture(&opts()).unwrap();

    // Client did not ask for the capability.
    let daemon = Daemon::start();
    let client = daemon.client_with(|o| o.shm = false);
    let view = client.capture_view(&opts()).unwrap();
    assert!(!view.is_shared());
    assert_eq!(view.info.data, FrameData::Inline { len: expected.data.len() as u64 });
    assert!(view.with_bytes(|b| b == &expected.data[..]).unwrap());
    assert!(matches!(client.capture_with(&opts(), Transport::Shm), Err(Error::Unsupported(_))));
    assert!(client.capture(&opts()).unwrap().data[..] == expected.data[..]);

    // Daemon has shared memory switched off.
    let daemon = Daemon::with(|c| c.shm.enabled = false);
    let client = daemon.client();
    assert!(!client.has_capability("shm"));
    assert!(!client.capture_view(&opts()).unwrap().is_shared());

    // Frame larger than a slot.
    let daemon = Daemon::with(|c| c.shm.slot_capacity = 1 << 20);
    let client = daemon.client();
    let view = client.capture_view(&opts()).unwrap();
    assert!(!view.is_shared());
    assert!(view.to_frame().unwrap().unwrap().data[..] == expected.data[..]);
    assert!(matches!(client.capture_with(&opts(), Transport::Shm), Err(Error::Unsupported(_))));
    daemon.mock.set_frame(solid(5, 0));
    assert!(client.capture_view(&opts()).unwrap().is_shared(), "a small frame still uses the ring");

    // Explicit transports.
    let daemon = Daemon::start();
    let client = daemon.client();
    assert!(!client.capture_with(&opts(), Transport::Inline).unwrap().is_shared());
    let meta = client.capture_with(&opts(), Transport::None).unwrap();
    assert_eq!(meta.info.data, FrameData::None);
    assert_eq!((meta.info.width, meta.info.height), (2560, 1600));
    assert!(meta.with_bytes(|_| ()).is_none() && meta.to_frame().unwrap().is_none());
    let stats = client.stats().unwrap();
    assert_eq!((stats.frames_shm, stats.frames_inline), (0, 1));

    // A frame over the blob limit is refused cleanly rather than half-sent.
    let daemon = Daemon::with(|c| {
        c.shm.enabled = false;
        c.limits.max_blob = 1 << 20;
    });
    let client = daemon.client();
    let err = client.capture(&opts()).unwrap_err();
    assert!(err.to_string().starts_with("too_large"), "{err}");
    client.ping().unwrap();
}

#[test]
fn frame_events_carry_shared_memory_references() {
    let daemon = Daemon::start();
    let client = daemon.client();
    let mut request = Subscribe::new([Topic::Frames]);
    request.interval_ms = 5;
    let mut sub = client.subscribe(request).unwrap();
    daemon.mock.set_frame(solid(7, 0));
    let mut seqs = Vec::new();
    let mut seen_new_frame = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !(seen_new_frame && seqs.len() >= 3) {
        assert!(Instant::now() < deadline, "no frame events");
        let n = sub.recv_timeout(Duration::from_secs(5)).unwrap().expect("frame event");
        let Event::Frame(info) = &n.event else { panic!("unexpected {:?}", n.event) };
        assert!(matches!(info.data, FrameData::Shm(_)));
        let view = n.frame.expect("pixels");
        // Events race with the slot ring; only judge frames that are still there.
        if let Some(first) = view.with_bytes(|b| b[0]) {
            seen_new_frame |= first == 7 && info.width == 64;
        }
        seqs.push(n.seq);
    }
    assert!(seqs.windows(2).all(|w| w[1] == w[0] + 1), "gap in {seqs:?}");
    assert_eq!(seqs[0], 1);
    assert_eq!(client.stats().unwrap().subscriptions, 1);

    drop(sub);
    let deadline = Instant::now() + Duration::from_secs(5);
    while client.stats().unwrap().subscriptions != 0 {
        assert!(Instant::now() < deadline, "subscription outlived its connection");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn frame_events_without_shared_memory_are_metadata_or_inline_on_request() {
    let daemon = Daemon::start();
    daemon.mock.set_frame(solid(3, 0));
    let client = daemon.client_with(|o| o.shm = false);
    let mut request = Subscribe::new([Topic::Frames]);
    request.interval_ms = 5;
    let mut sub = client.subscribe(request.clone()).unwrap();
    let n = sub.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert!(matches!(&n.event, Event::Frame(info) if info.data == FrameData::None && info.width == 64));
    assert!(n.frame.is_none());

    request.transport = Transport::Inline;
    let mut sub = client.subscribe(request.clone()).unwrap();
    let n = sub.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert!(n.frame.unwrap().with_bytes(|b| b.len() == 64 * 64 * 4 && b[0] == 3).unwrap());

    request.transport = Transport::Shm;
    assert!(matches!(client.subscribe(request), Err(Error::Unsupported(_))));

    // A subscription that could never deliver fails at subscribe time, not silently.
    let mut bad = Subscribe::new([Topic::Frames]);
    bad.capture = CaptureOptions::target(CaptureTarget::Display(DisplayId(99)));
    assert!(matches!(client.subscribe(bad), Err(Error::NotFound(_))));
    assert!(matches!(client.subscribe(Subscribe::new([])), Err(Error::InvalidArgument(_))));
}

#[test]
fn focus_and_app_events() {
    let daemon = Daemon::start();
    let client = daemon.client();
    let mut request = Subscribe::new([Topic::Focus, Topic::Apps]);
    request.interval_ms = 5;
    let mut sub = client.subscribe(request).unwrap();
    let next = |sub: &mut cu_daemon::Subscription| {
        sub.recv_timeout(Duration::from_secs(5)).unwrap().expect("event").event
    };

    // The current frontmost app is reported once, as the starting state.
    assert!(matches!(next(&mut sub), Event::FocusChanged { app } if app.pid == MockComputer::PID));

    let other =
        AppInfo { pid: 7, name: "Other".into(), bundle_id: None, path: None, active: false, hidden: false };
    let mut apps = daemon.mock.running_apps().unwrap();
    apps.push(other);
    daemon.mock.set_apps(apps);
    assert!(matches!(next(&mut sub), Event::AppLaunched { app } if app.pid == 7));

    client.activate(7).unwrap();
    assert!(matches!(next(&mut sub), Event::FocusChanged { app } if app.name == "Other"));

    client.quit(MockComputer::PID).unwrap();
    assert!(matches!(next(&mut sub), Event::AppTerminated { app } if app.pid == MockComputer::PID));
    assert!(sub.recv_timeout(Duration::from_millis(50)).unwrap().is_none(), "nothing changed, nothing sent");
}

#[test]
fn unsubscribe_stops_delivery() {
    let daemon = Daemon::start();
    let mut raw = daemon.raw();
    raw.hello(&["events"]);
    let reply = raw.request(1, "subscribe", serde_json::json!({"topics": ["frames"], "interval_ms": 2}));
    assert_eq!(reply["kind"], "subscribed", "{reply}");
    let subscription = reply["result"]["subscription"].as_u64().unwrap();
    let event = raw.recv();
    assert_eq!((event["type"].as_str(), event["event"].as_str()), (Some("event"), Some("frame")));
    assert_eq!(event["subscription"], subscription);
    assert_eq!(event["data"]["data"], "none", "no shm negotiated, so metadata only");

    raw.send(serde_json::json!({"type": "request", "id": 2, "method": "unsubscribe", "params": {"subscription": subscription}}));
    // Events already on their way may precede the reply; none may follow it.
    loop {
        let message = raw.recv();
        if message["type"] == "response" {
            assert_eq!((message["id"].as_u64(), message["kind"].as_str()), (Some(2), Some("unit")));
            break;
        }
    }
    let reply = raw.request(3, "unsubscribe", serde_json::json!({"subscription": subscription}));
    assert_eq!(reply["error"]["code"], "not_found");
    std::thread::sleep(Duration::from_millis(30));
    assert_eq!(raw.request(4, "ping", serde_json::Value::Null)["kind"], "pong", "no stray events in between");
}

#[test]
fn kill_switch_blocks_input_and_notifies() {
    let daemon = Daemon::start();
    let client = daemon.client();
    let mut sub = client.subscribe(Subscribe::new([Topic::KillSwitch])).unwrap();
    client.mouse_move(Point::new(1.0, 1.0)).unwrap();

    daemon.handle().set_kill_switch(true, Some("panic hotkey"));
    assert!(daemon.handle().kill_switch_engaged());
    let n = sub.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!(n.event, Event::KillSwitch { engaged: true, reason: Some("panic hotkey".into()) });

    // Everything that changes the machine is refused; observation still works.
    // `blocked` on the wire, `Cancelled` in Rust: a kill switch is cancellation in cu-core.
    let blocked =
        |r: cu_core::Result<()>| matches!(r, Err(Error::Cancelled(m)) if m.contains("panic hotkey"));
    assert!(blocked(client.mouse_move(Point::new(2.0, 2.0))));
    assert!(blocked(client.type_text("x")));
    assert!(blocked(client.perform(&Action::click(Point::new(1.0, 1.0)))));
    assert!(blocked(client.launch("MockApp").map(|_| ())));
    assert!(blocked(client.batch(vec![Action::type_text("x")], true).map(|_| ())));
    client.capture(&opts()).unwrap();
    client.cursor_position().unwrap();
    assert!(client.stats().unwrap().kill_switch);
    assert_eq!(daemon.mock.take_events(), vec![InputEvent::MouseMove(Point::new(1.0, 1.0))]);

    // A client may engage it but, by default, not release it.
    assert!(matches!(client.set_kill_switch(false, None), Err(Error::Blocked(_))));
    daemon.handle().set_kill_switch(false, None);
    assert_eq!(
        sub.recv_timeout(Duration::from_secs(5)).unwrap().unwrap().event,
        Event::KillSwitch { engaged: false, reason: None }
    );
    client.type_text("back").unwrap();

    client.set_kill_switch(true, Some("agent gave up")).unwrap();
    assert!(daemon.handle().kill_switch_engaged());
    assert!(matches!(sub.recv().unwrap().event, Event::KillSwitch { engaged: true, .. }));

    let lenient = Daemon::with(|c| c.allow_client_kill_release = true);
    let client = lenient.client();
    client.set_kill_switch(true, None).unwrap();
    client.set_kill_switch(false, None).unwrap();
    client.type_text("ok").unwrap();
}

#[test]
fn kill_switch_stops_a_running_batch() {
    let daemon = Daemon::start();
    let client = daemon.client();
    let handle = daemon.handle().clone();
    let trigger = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        handle.set_kill_switch(true, None);
    });
    let started = Instant::now();
    let report = client
        .batch(vec![Action::type_text("a"), Action::Wait { ms: 30_000 }, Action::type_text("b")], true)
        .unwrap();
    trigger.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(report.aborted.as_deref(), Some("kill_switch"));
    assert_eq!(
        report.steps.iter().map(|s| s.status).collect::<Vec<_>>(),
        [StepStatus::Ok, StepStatus::Error, StepStatus::Skipped]
    );
    assert_eq!(report.steps[1].error.as_ref().unwrap().code, "blocked");
    assert_eq!(daemon.mock.take_events(), vec![InputEvent::TypeText("a".into())]);
}

#[test]
fn cancel_interrupts_a_running_request() {
    for json in [false, true] {
        let daemon = Daemon::start();
        let client = Arc::new(if json { daemon.json_client() } else { daemon.client() });
        assert!(!client.cancel_in_flight(), "nothing to cancel yet");

        let canceller = {
            let client = client.clone();
            std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                std::thread::sleep(Duration::from_millis(30));
                while !client.cancel_in_flight() {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
        };
        let started = Instant::now();
        let report = client
            .batch(vec![Action::type_text("a"), Action::Wait { ms: 30_000 }, Action::type_text("b")], true)
            .unwrap();
        canceller.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(10), "cancel did not interrupt the wait");
        assert_eq!(report.aborted.as_deref(), Some("cancelled"));
        assert_eq!(
            (report.completed, report.steps[1].error.as_ref().unwrap().code.as_str()),
            (1, "cancelled")
        );
        assert_eq!(report.steps[2].status, StepStatus::Skipped);
        assert_eq!(daemon.mock.take_events(), vec![InputEvent::TypeText("a".into())]);

        // A lone wait answers with a `cancelled` error; the connection stays usable.
        let canceller = {
            let client = client.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                while !client.cancel_in_flight() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            })
        };
        let raw = client.call_raw(Call::Perform { action: Action::Wait { ms: 30_000 } }).unwrap();
        canceller.join().unwrap();
        assert_eq!(raw.unwrap_err().code, "cancelled");
        assert!(matches!(client.call(Call::Ping), Ok(Reply::Pong { .. })));
    }
}

/// A drag that would take 30 s if nothing stopped it.
const LONG_DRAG: [Point; 3] = [Point::new(10.0, 10.0), Point::new(200.0, 200.0), Point::new(400.0, 400.0)];

fn long_drag() -> Action {
    Action::Drag { path: LONG_DRAG.to_vec(), button: MouseButton::Left, duration_ms: 30_000 }
}

/// Block until the mock has seen the drag's button go down.
fn wait_for_press(mock: &MockComputer) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !mock.events().iter().any(|e| matches!(e, InputEvent::MouseDown { .. })) {
        assert!(Instant::now() < deadline, "the drag never started");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The drag was stopped before its first move: pressed, released where it went down, and
/// nothing else (no move toward the rest of the path).
#[track_caller]
fn assert_stopped_at_the_start(events: Vec<InputEvent>) {
    let start = LONG_DRAG[0];
    let expected = [
        InputEvent::MouseMove(start),
        InputEvent::MouseDown {
            at: start,
            button: MouseButton::Left,
            click_count: 1,
            modifiers: Modifiers::NONE,
        },
        InputEvent::MouseUp {
            at: start,
            button: MouseButton::Left,
            click_count: 1,
            modifiers: Modifiers::NONE,
        },
    ];
    assert_eq!(events, expected);
}

/// Each way a drag reaches the daemon, run on its own thread. Returns the outcome (the error,
/// or the batch's abort reason and step outcomes) and when the answer arrived.
fn spawn_drag(client: Arc<Client>, how: usize) -> std::thread::JoinHandle<(String, Instant)> {
    std::thread::spawn(move || {
        let code = |r: Result<(), Error>| r.map_or_else(|e| e.to_string(), |()| "ok".into());
        let outcome = match how {
            0 => code(client.drag(&LONG_DRAG, MouseButton::Left, Duration::from_secs(30))),
            1 => code(client.perform(&long_drag())),
            _ => {
                let report = client.batch(vec![long_drag(), Action::type_text("after")], true).unwrap();
                let codes: Vec<String> = report
                    .steps
                    .iter()
                    .map(|s| s.error.as_ref().map_or_else(|| format!("{:?}", s.status), |e| e.code.clone()))
                    .collect();
                format!("{} {}", report.aborted.unwrap_or_default(), codes.join(","))
            }
        };
        (outcome, Instant::now())
    })
}

#[test]
fn kill_switch_stops_a_drag_mid_path_and_frees_the_input_lock() {
    let daemon = Daemon::start();
    let client = daemon.arc_client();
    let other = daemon.client();
    for how in 0..3 {
        let releases = daemon.mock.release_all_count();
        let dragger = spawn_drag(client.clone(), how);
        wait_for_press(&daemon.mock);
        let tripped = Instant::now();
        daemon.handle().set_kill_switch(true, Some("hotkey"));
        let (outcome, answered) = dragger.join().unwrap();
        let took = answered.duration_since(tripped);
        assert!(took < Duration::from_secs(2), "how {how}: the drag ran on for {took:?}");
        let expected = ["cancelled: kill switch engaged: hotkey"; 2]
            .into_iter()
            .chain(["kill_switch blocked,Skipped"])
            .nth(how)
            .unwrap();
        assert_eq!(outcome, expected, "how {how}");
        assert_stopped_at_the_start(daemon.mock.take_events());
        assert_eq!(daemon.mock.release_all_count(), releases + 1, "the switch still releases everything");

        // The input lock was freed with the answer: another client acts at once.
        daemon.handle().set_kill_switch(false, None);
        let started = Instant::now();
        other.mouse_move(Point::new(5.0, 5.0)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(daemon.mock.take_events(), [InputEvent::MouseMove(Point::new(5.0, 5.0))]);
    }
}

#[test]
fn cancel_stops_a_drag_mid_path_and_frees_the_input_lock() {
    for json in [false, true] {
        let daemon = Daemon::start();
        let client = Arc::new(if json { daemon.json_client() } else { daemon.client() });
        let other = daemon.client();
        for how in 0..3 {
            let dragger = spawn_drag(client.clone(), how);
            wait_for_press(&daemon.mock);
            let cancelled = Instant::now();
            assert!(client.cancel_in_flight(), "the drag is in flight");
            let (outcome, answered) = dragger.join().unwrap();
            let took = answered.duration_since(cancelled);
            assert!(took < Duration::from_secs(2), "json {json} how {how}: the drag ran on for {took:?}");
            if how < 2 {
                assert!(outcome.ends_with(" was cancelled"), "json {json} how {how}: {outcome}");
            } else {
                assert_eq!(outcome, "cancelled cancelled,Skipped", "json {json}");
            }
            assert_stopped_at_the_start(daemon.mock.take_events());
            assert_eq!(daemon.mock.release_all_count(), 0, "a cancel lets go of the drag's button only");

            let started = Instant::now();
            other.mouse_move(Point::new(5.0, 5.0)).unwrap();
            assert!(started.elapsed() < Duration::from_secs(2));
            assert_eq!(daemon.mock.take_events(), [InputEvent::MouseMove(Point::new(5.0, 5.0))]);
            // The connection carries on.
            client.ping().unwrap();
        }
    }
}

#[test]
fn a_drag_nobody_stops_still_runs_its_whole_path() {
    let daemon = Daemon::start();
    let client = daemon.client();
    let path = [Point::new(1.0, 1.0), Point::new(2.0, 2.0), Point::new(3.0, 3.0)];
    client.drag(&path, MouseButton::Left, Duration::from_millis(20)).unwrap();
    let events = daemon.mock.take_events();
    assert_eq!(events.len(), 5, "{events:?}");
    assert!(matches!(events[4], InputEvent::MouseUp { at, .. } if at == path[2]));
    let report = client
        .batch(vec![Action::Drag { path: path.to_vec(), button: MouseButton::Left, duration_ms: 10 }], true)
        .unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(daemon.mock.take_events().len(), 5);
}

#[test]
fn cancel_reaches_requests_still_in_the_queue() {
    let daemon = Daemon::start();
    let mut raw = daemon.raw();
    raw.hello(&["cancel"]);
    // One write: a slow request, two queued ones, and a cancel for the first queued one.
    let messages = [
        serde_json::json!({"type": "request", "id": 1, "method": "perform", "params": {"action": {"type": "wait", "ms": 60}}}),
        serde_json::json!({"type": "request", "id": 2, "method": "type_text", "params": {"text": "cancelled"}}),
        serde_json::json!({"type": "request", "id": 3, "method": "type_text", "params": {"text": "kept"}}),
        serde_json::json!({"type": "cancel", "id": 2}),
        serde_json::json!({"type": "cancel", "id": 999}),
    ];
    let mut bytes = Vec::new();
    for m in &messages {
        cu_daemon::framing::write_frame(
            &mut bytes,
            cu_daemon::Encoding::Json,
            &serde_json::to_vec(m).unwrap(),
            None,
        )
        .unwrap();
    }
    std::io::Write::write_all(&mut raw.stream, &bytes).unwrap();

    let first = raw.recv();
    assert_eq!((first["id"].as_u64(), first["kind"].as_str()), (Some(1), Some("unit")));
    let second = raw.recv();
    assert_eq!((second["id"].as_u64(), second["error"]["code"].as_str()), (Some(2), Some("cancelled")));
    let third = raw.recv();
    assert_eq!((third["id"].as_u64(), third["kind"].as_str()), (Some(3), Some("unit")));
    assert_eq!(daemon.mock.take_events(), vec![InputEvent::TypeText("kept".into())]);
    // Cancelling something that already finished, or never existed, is harmless.
    raw.send(serde_json::json!({"type": "cancel", "id": 3}));
    assert_eq!(raw.request(4, "ping", serde_json::Value::Null)["kind"], "pong");
}
