//! Protocol additions after the first release (release_all, element_pid, hide / unhide,
//! act_and_observe), their capability gating against older daemons, push notifications,
//! shared captures, and isolation from slow or greedy clients.

mod common;

use std::io::Read;
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Daemon;
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{
    Accessibility, Action, AppControl, AppInfo, CaptureOptions, DisplayInfo, Element, ElementId, Error,
    Frame, InputDriver, Key, Modifiers, MouseButton, Pid, PixelFormat, Point, Rect, ScreenCapture, Tree,
    TreeOptions, WindowId, WindowInfo,
};
#[cfg(unix)]
use cu_daemon::codec::{decode, encode, Encoding};
#[cfg(unix)]
use cu_daemon::framing::{write_frame, FrameReader, Limits};
use cu_daemon::server::Change;
use cu_daemon::{
    capability, ActAndObserve, Client, Condition, Event, FrameData, StepStatus, Subscribe, TcpConfig, Topic,
    Transport,
};
#[cfg(unix)]
use cu_daemon::{Call, ClientMessage, HelloOk, Reply, ServerMessage};

fn solid(value: u8, sequence: u64) -> Frame {
    let mut f = Frame::new(
        32,
        32,
        128,
        PixelFormat::Bgra8,
        Rect::new(0.0, 0.0, 32.0, 32.0),
        vec![value; 32 * 32 * 4],
    );
    f.sequence = sequence;
    f
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Wraps the mock to observe the trait methods it leaves at their defaults, and to count
/// captures.
struct Spy {
    mock: MockComputer,
    released: AtomicUsize,
    captures: AtomicUsize,
    visibility: Mutex<Vec<(Pid, bool)>>,
}

impl Spy {
    fn new(mock: MockComputer) -> Arc<Spy> {
        Arc::new(Spy {
            mock,
            released: AtomicUsize::new(0),
            captures: AtomicUsize::new(0),
            visibility: Mutex::new(Vec::new()),
        })
    }

    fn backend(self: &Arc<Self>) -> cu_core::Backend {
        let mut backend = self.mock.backend();
        backend.input = self.clone();
        backend.accessibility = self.clone();
        backend.apps = self.clone();
        backend.screen = self.clone();
        backend
    }
}

impl ScreenCapture for Spy {
    fn displays(&self) -> cu_core::Result<Vec<DisplayInfo>> {
        self.mock.displays()
    }
    fn capture(&self, options: &CaptureOptions) -> cu_core::Result<Frame> {
        self.captures.fetch_add(1, Ordering::SeqCst);
        self.mock.capture(options)
    }
}

impl InputDriver for Spy {
    fn cursor_position(&self) -> cu_core::Result<Point> {
        self.mock.cursor_position()
    }
    fn mouse_move(&self, to: Point) -> cu_core::Result<()> {
        self.mock.mouse_move(to)
    }
    fn mouse_down(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> cu_core::Result<()> {
        self.mock.mouse_down(at, b, n, m)
    }
    fn mouse_up(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> cu_core::Result<()> {
        self.mock.mouse_up(at, b, n, m)
    }
    fn mouse_drag_to(&self, to: Point, b: MouseButton) -> cu_core::Result<()> {
        self.mock.mouse_drag_to(to, b)
    }
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> cu_core::Result<()> {
        self.mock.scroll(at, dx, dy)
    }
    fn key_down(&self, key: Key, m: Modifiers) -> cu_core::Result<()> {
        self.mock.key_down(key, m)
    }
    fn key_up(&self, key: Key, m: Modifiers) -> cu_core::Result<()> {
        self.mock.key_up(key, m)
    }
    fn type_text(&self, text: &str) -> cu_core::Result<()> {
        self.mock.type_text(text)
    }
    fn release_all(&self) -> cu_core::Result<()> {
        self.released.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

impl Accessibility for Spy {
    fn is_trusted(&self) -> bool {
        self.mock.is_trusted()
    }
    fn tree(&self, o: &TreeOptions) -> cu_core::Result<Tree> {
        self.mock.tree(o)
    }
    fn element_at(&self, p: Point) -> cu_core::Result<Element> {
        self.mock.element_at(p)
    }
    fn focused_element(&self) -> cu_core::Result<Element> {
        self.mock.focused_element()
    }
    fn element(&self, id: &ElementId) -> cu_core::Result<Element> {
        self.mock.element(id)
    }
    fn perform_action(&self, id: &ElementId, a: &str) -> cu_core::Result<()> {
        self.mock.perform_action(id, a)
    }
    fn set_value(&self, id: &ElementId, v: &str) -> cu_core::Result<()> {
        self.mock.set_value(id, v)
    }
    fn focus(&self, id: &ElementId) -> cu_core::Result<()> {
        self.mock.focus(id)
    }
    fn element_pid(&self, id: &ElementId) -> cu_core::Result<Option<Pid>> {
        self.mock.element(id)?;
        Ok(id.as_str().starts_with("mock:").then_some(MockComputer::PID))
    }
}

impl AppControl for Spy {
    fn running_apps(&self) -> cu_core::Result<Vec<AppInfo>> {
        self.mock.running_apps()
    }
    fn frontmost_app(&self) -> cu_core::Result<AppInfo> {
        self.mock.frontmost_app()
    }
    fn windows(&self) -> cu_core::Result<Vec<WindowInfo>> {
        self.mock.windows()
    }
    fn launch(&self, app: &str) -> cu_core::Result<Pid> {
        self.mock.launch(app)
    }
    fn activate(&self, pid: Pid) -> cu_core::Result<()> {
        self.mock.activate(pid)
    }
    fn quit(&self, pid: Pid) -> cu_core::Result<()> {
        self.mock.quit(pid)
    }
    fn focus_window(&self, id: WindowId) -> cu_core::Result<()> {
        self.mock.focus_window(id)
    }
    fn open(&self, target: &str) -> cu_core::Result<()> {
        self.mock.open(target)
    }
    fn hide(&self, pid: Pid) -> cu_core::Result<()> {
        self.visibility.lock().unwrap().push((pid, false));
        Ok(())
    }
    fn unhide(&self, pid: Pid) -> cu_core::Result<()> {
        self.visibility.lock().unwrap().push((pid, true));
        Ok(())
    }
}

fn spy_daemon(
    configure: impl FnOnce(&mut cu_daemon::ServerConfig),
) -> (Arc<Spy>, cu_daemon::RunningServer, std::path::PathBuf) {
    let spy = Spy::new(MockComputer::new());
    let dir = common::temp_dir();
    let path = dir.join("d.sock");
    let mut config = cu_daemon::ServerConfig::at(&path);
    config.shm.slot_capacity = 17 << 20;
    configure(&mut config);
    let server = cu_daemon::Server::bind(spy.backend(), config).unwrap().spawn();
    (spy, server, path)
}

#[test]
fn new_methods_reach_the_backend() {
    let (spy, server, path) = spy_daemon(|_| {});
    let client = Client::connect(&path).unwrap();
    for cap in [
        capability::RELEASE_ALL,
        capability::ELEMENT_PID,
        capability::APP_VISIBILITY,
        capability::ACT_AND_OBSERVE,
    ] {
        assert!(client.has_capability(cap), "{cap} not granted");
    }
    assert!(client.version().unwrap().methods.iter().any(|m| m == "act_and_observe"));

    client.release_all().unwrap();
    assert_eq!(spy.released.load(Ordering::SeqCst), 1);
    assert_eq!(client.element_pid(&ElementId::new("mock:ok")).unwrap(), Some(MockComputer::PID));
    assert!(matches!(client.element_pid(&ElementId::new("gone")), Err(Error::StaleElement(_))));
    client.hide(4242).unwrap();
    client.unhide(4242).unwrap();
    assert_eq!(*spy.visibility.lock().unwrap(), vec![(4242, false), (4242, true)]);

    // The kill switch blocks hide but not release_all, and engaging it releases everything.
    server.handle().set_kill_switch(true, Some("test"));
    assert_eq!(spy.released.load(Ordering::SeqCst), 2, "engaging the kill switch releases held input");
    assert!(matches!(client.hide(1), Err(Error::Cancelled(_))));
    client.release_all().unwrap();
    assert_eq!(spy.released.load(Ordering::SeqCst), 3);
    server.handle().set_kill_switch(false, None);

    // Shutting down releases too.
    drop(client);
    server.stop().unwrap();
    assert_eq!(spy.released.load(Ordering::SeqCst), 4);
}

#[test]
fn act_and_observe_acts_waits_and_captures_in_one_round_trip() {
    let daemon = Daemon::start();
    let client = daemon.arc_client();
    daemon.mock.set_frame(solid(1, 0));

    // Act, wait for the screen to change (a background "app" repaints after 60 ms), capture.
    let mock = daemon.mock.clone();
    let painter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        mock.set_frame(solid(2, 0));
    });
    let step = ActAndObserve::new(vec![Action::click(Point::new(5.0, 5.0)), Action::type_text("hi")])
        .until(Condition::FrameChanged { capture: CaptureOptions::default() }, 5000);
    let (observation, view) = client.act_and_observe(step).unwrap();
    painter.join().unwrap();
    assert_eq!(observation.batch.completed, 2);
    let wait = observation.wait.unwrap();
    assert!(wait.met && wait.checks >= 1, "{wait:?}");
    assert!(wait.waited_us >= 30_000, "{wait:?}");
    let view = view.expect("a frame");
    assert!(matches!(view.info.data, FrameData::Shm(_)));
    assert_eq!(view.with_bytes(|b| b[0]), Some(2), "the capture shows the repainted screen");
    let events = daemon.mock.take_events();
    assert!(events.contains(&InputEvent::TypeText("hi".into())), "{events:?}");

    // A condition that never holds runs out without failing the request.
    let step =
        ActAndObserve::new(vec![]).until(Condition::FrameChanged { capture: CaptureOptions::default() }, 60);
    let (observation, _) = client.act_and_observe(step).unwrap();
    let wait = observation.wait.unwrap();
    assert!(!wait.met && wait.checks >= 2, "{wait:?}");

    // A stable screen satisfies frame_stable after the quiet period.
    let step = ActAndObserve {
        capture: None,
        ..ActAndObserve::new(vec![])
            .until(Condition::FrameStable { quiet_ms: 30, capture: CaptureOptions::default() }, 2000)
    };
    let (observation, view) = client.act_and_observe(step).unwrap();
    assert!(observation.wait.unwrap().met && view.is_none() && observation.frame.is_none());

    // focus_changed sees another app come to the front.
    let mut apps = daemon.mock.running_apps().unwrap();
    apps.push(AppInfo {
        pid: 7,
        name: "Other".into(),
        bundle_id: None,
        path: None,
        active: false,
        hidden: false,
    });
    daemon.mock.set_apps(apps);
    let mock = daemon.mock.clone();
    let switcher = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        mock.activate(7).unwrap();
    });
    let step = ActAndObserve::new(vec![]).until(Condition::FocusChanged, 5000);
    let (observation, _) = client.act_and_observe(ActAndObserve { capture: None, ..step }).unwrap();
    switcher.join().unwrap();
    assert!(observation.wait.unwrap().met);

    // A failing action skips the wait but still captures, so the agent sees what happened.
    let step = ActAndObserve::new(vec![Action::Press { element: ElementId::new("gone"), action: None }])
        .until(Condition::Delay { ms: 10_000 }, 10_000);
    let started = Instant::now();
    let (observation, view) = client.act_and_observe(step).unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(observation.batch.steps[0].status, StepStatus::Error);
    assert!(observation.wait.is_none() && view.is_some());

    // Delay waits, inline transport carries pixels in the reply.
    let step = ActAndObserve { transport: Transport::Inline, ..ActAndObserve::new(vec![]) }
        .until(Condition::Delay { ms: 20 }, 0);
    let started = Instant::now();
    let (observation, view) = client.act_and_observe(step).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(20));
    assert!(observation.wait.unwrap().met);
    assert!(!view.unwrap().is_shared());

    // The kill switch blocks acting but not observing.
    daemon.handle().set_kill_switch(true, None);
    assert!(matches!(
        client.act_and_observe(ActAndObserve::new(vec![Action::click(Point::new(1.0, 1.0))])),
        Err(Error::Cancelled(_))
    ));
    client.act_and_observe(ActAndObserve::new(vec![])).unwrap();
    daemon.handle().set_kill_switch(false, None);

    // A long wait can be cancelled from another thread.
    let waiter = {
        let client = client.clone();
        std::thread::spawn(move || {
            let step = ActAndObserve::new(vec![]).until(Condition::Delay { ms: 30_000 }, 30_000);
            client.act_and_observe(step)
        })
    };
    wait_until("the wait to be in flight", || client.cancel_in_flight());
    let started = Instant::now();
    assert!(matches!(waiter.join().unwrap(), Err(Error::Cancelled(_))));
    assert!(started.elapsed() < Duration::from_secs(5));
    client.ping().unwrap();
}

#[cfg(unix)]
/// A daemon from before the protocol additions: grants only the original capabilities and
/// answers anything it does not know with `invalid_request`.
fn old_daemon(path: &std::path::Path) -> std::thread::JoinHandle<Vec<String>> {
    let listener = UnixListener::bind(path).unwrap();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = FrameReader::new();
        let limits = Limits::DEFAULT;
        let mut methods = Vec::new();
        let reply = |stream: &mut UnixStream, encoding: Encoding, msg: &ServerMessage| {
            let mut payload = Vec::new();
            encode(encoding, msg, &mut payload);
            write_frame(stream, encoding, &payload, None).unwrap();
        };
        while let Ok(Some(frame)) = reader.read_frame(&mut stream, &limits) {
            let encoding = frame.encoding;
            match decode::<ClientMessage>(encoding, frame.payload).unwrap() {
                ClientMessage::Hello(hello) => {
                    let old = ["shm", "events", "batch", "cancel", "ocr", "kill_switch"];
                    let granted =
                        hello.capabilities.into_iter().filter(|c| old.contains(&c.as_str())).collect();
                    let ok = HelloOk {
                        protocol: 1,
                        server: "cu-daemon/0.0.9".into(),
                        capabilities: granted,
                        session: 1,
                        pid: 1,
                        max_payload_len: 1 << 20,
                        max_blob_len: 1 << 20,
                    };
                    reply(&mut stream, encoding, &ServerMessage::HelloOk(ok));
                }
                ClientMessage::Request { id, call } => {
                    methods.push(call.method().to_string());
                    reply(&mut stream, encoding, &ServerMessage::Response { id, reply: Reply::Unit });
                }
                ClientMessage::Cancel { .. } => {}
            }
        }
        methods
    })
}

// The hand-written old daemon listens with std's Unix listener.
#[cfg(unix)]
#[test]
fn new_methods_degrade_gracefully_against_an_older_daemon() {
    let dir = common::temp_dir();
    let path = dir.join("old.sock");
    let server = old_daemon(&path);
    let client = Client::connect(&path).unwrap();
    assert!(!client.has_capability(capability::ACT_AND_OBSERVE));
    // Nothing the old daemon cannot decode is ever sent.
    assert!(matches!(client.release_all(), Err(Error::Unsupported(_))));
    assert_eq!(client.element_pid(&ElementId::new("x")).unwrap(), None);
    assert_eq!(cu_core::ScreenCapture::has_permission(&client), None);
    assert!(matches!(client.hide(1), Err(Error::Unsupported(_))));
    assert!(matches!(client.act_and_observe(ActAndObserve::new(vec![])), Err(Error::Unsupported(_))));
    assert!(matches!(client.pipeline(vec![Call::Ping, Call::ReleaseAll]), Err(Error::Unsupported(_))));
    // Original methods still work.
    client.mouse_move(Point::new(1.0, 2.0)).unwrap();
    drop(client);
    assert_eq!(server.join().unwrap(), vec!["mouse_move"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn host_notifications_beat_the_poll_interval() {
    let daemon = Daemon::start();
    let client = daemon.client();
    // Polled once a minute: only a notification can explain a prompt event.
    let mut request = Subscribe::new([Topic::Frames, Topic::Focus]);
    request.interval_ms = 60_000;
    let mut sub = client.subscribe(request).unwrap();
    let mut initial = 0;
    while initial < 2 {
        let n = sub.recv_timeout(Duration::from_secs(5)).unwrap().expect("initial state");
        assert!(matches!(n.event, Event::Frame(_) | Event::FocusChanged { .. }));
        initial += 1;
    }

    daemon.mock.set_frame(solid(9, 0));
    let started = Instant::now();
    daemon.handle().notify(Change::Frame);
    let n = sub.recv_timeout(Duration::from_secs(5)).unwrap().expect("pushed frame event");
    assert!(matches!(&n.event, Event::Frame(info) if info.width == 32), "{:?}", n.event);
    assert!(started.elapsed() < Duration::from_secs(2));

    let mut apps = daemon.mock.running_apps().unwrap();
    apps.push(AppInfo {
        pid: 8,
        name: "Next".into(),
        bundle_id: None,
        path: None,
        active: false,
        hidden: false,
    });
    daemon.mock.set_apps(apps);
    daemon.mock.activate(8).unwrap();
    daemon.handle().notify(Change::Focus);
    let n = sub.recv_timeout(Duration::from_secs(5)).unwrap().expect("pushed focus event");
    assert!(matches!(&n.event, Event::FocusChanged { app } if app.pid == 8), "{:?}", n.event);
}

#[test]
fn subscribers_with_identical_options_share_one_capture() {
    let (spy, server, path) = spy_daemon(|_| {});
    let clients: Vec<Client> = (0..4).map(|_| Client::connect(&path).unwrap()).collect();
    let mut subs: Vec<_> = clients
        .iter()
        .map(|c| {
            let mut request = Subscribe::new([Topic::Frames]);
            request.interval_ms = 60_000;
            c.subscribe(request).unwrap()
        })
        .collect();
    for sub in &mut subs {
        sub.recv_timeout(Duration::from_secs(5)).unwrap().expect("initial frame");
    }
    let before = spy.captures.load(Ordering::SeqCst);
    let ring_before = clients[0].stats().unwrap();
    server.handle().notify(Change::Frame);
    for sub in &mut subs {
        sub.recv_timeout(Duration::from_secs(5)).unwrap().expect("frame after notify");
    }
    assert_eq!(spy.captures.load(Ordering::SeqCst) - before, 1, "one capture for four subscribers");
    let stats = clients[0].stats().unwrap();
    assert_eq!(stats.frames_shm - ring_before.frames_shm, 4);
    assert_eq!(stats.frames_shm_reused - ring_before.frames_shm_reused, 3, "and one copy into shared memory");
    drop(subs);
    server.stop().unwrap();
}

#[test]
fn a_client_that_stops_reading_does_not_hold_up_anyone_else() {
    let daemon = Daemon::with(|c| {
        c.write_timeout = Duration::from_millis(300);
        c.max_queued_blob_bytes = 40 << 20;
    });
    // A greedy subscriber: 16 MB of inline pixels every few milliseconds, never read.
    let mut hog = daemon.raw();
    hog.hello(&["events"]);
    let reply = hog.request(
        1,
        "subscribe",
        serde_json::json!({"topics": ["frames"], "interval_ms": 2, "transport": "inline"}),
    );
    assert_eq!(reply["kind"], "subscribed", "{reply}");

    // Meanwhile another client's events and requests flow normally.
    let client = daemon.client();
    let mut request = Subscribe::new([Topic::Focus]);
    request.interval_ms = 5;
    let mut sub = client.subscribe(request).unwrap();
    sub.recv_timeout(Duration::from_secs(5)).unwrap().expect("initial focus");
    let mut apps = daemon.mock.running_apps().unwrap();
    apps.push(AppInfo {
        pid: 9,
        name: "Nine".into(),
        bundle_id: None,
        path: None,
        active: false,
        hidden: false,
    });
    daemon.mock.set_apps(apps);
    for _ in 0..3 {
        for pid in [9, MockComputer::PID] {
            let started = Instant::now();
            daemon.mock.activate(pid).unwrap();
            let n = sub.recv_timeout(Duration::from_secs(5)).unwrap().expect("focus event");
            assert!(matches!(&n.event, Event::FocusChanged { app } if app.pid == pid));
            assert!(started.elapsed() < Duration::from_secs(2), "events delayed by the hog");
            client.ping().unwrap();
        }
    }
    // The hog is cut loose once it has not drained its socket for the write timeout.
    wait_until("the hog to be disconnected", || client.stats().unwrap().connections == 2);
    drop(hog);
}

#[test]
fn subscription_and_tcp_connection_limits() {
    let token = "a token that is long enough";
    let daemon = Daemon::with(|c| {
        c.max_subscriptions = 2;
        c.max_tcp_connections = 1;
        c.tcp = Some(TcpConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            token: token.into(),
            allow_non_loopback: false,
        });
    });
    let mut raw = daemon.raw();
    raw.hello(&["events"]);
    for id in 1..=2 {
        assert_eq!(
            raw.request(id, "subscribe", serde_json::json!({"topics": ["kill_switch"]}))["kind"],
            "subscribed"
        );
    }
    let refused = raw.request(3, "subscribe", serde_json::json!({"topics": ["kill_switch"]}));
    assert_eq!(refused["error"]["code"], "invalid_argument", "{refused}");
    assert_eq!(raw.request(4, "unsubscribe", serde_json::json!({"subscription": 1}))["kind"], "unit");
    assert_eq!(
        raw.request(5, "subscribe", serde_json::json!({"topics": ["kill_switch"]}))["kind"],
        "subscribed"
    );

    // One silent TCP connection takes the only TCP slot; the next is refused, but local
    // clients are unaffected.
    let addr = daemon.handle().tcp_addr().unwrap();
    let _squatter = TcpStream::connect(addr).unwrap();
    let client = daemon.client();
    wait_until("the squatter to be admitted", || client.stats().unwrap().connections == 3);
    let mut second = TcpStream::connect(addr).unwrap();
    second.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut reply = Vec::new();
    let _ = second.read_to_end(&mut reply);
    assert!(String::from_utf8_lossy(&reply).contains("too_many_connections"));
    client.ping().unwrap();
    daemon.client().ping().unwrap();
}

#[test]
fn a_long_batch_ends_when_its_client_hangs_up() {
    let daemon = Daemon::start();
    let mut raw = daemon.raw();
    raw.hello(&[]);
    raw.send(serde_json::json!({"type": "request", "id": 1, "method": "batch",
        "params": {"actions": [{"type": "wait", "ms": 60000}, {"type": "type_text", "text": "late"}]}}));
    // The batch holds the input lock while it waits...
    std::thread::sleep(Duration::from_millis(50));
    let blocked = {
        let path = daemon.path.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            Client::connect(&path).unwrap().mouse_move(Point::new(1.0, 1.0)).unwrap();
            started.elapsed()
        })
    };
    std::thread::sleep(Duration::from_millis(100));
    // ...until its client goes away, which stops it before the next step.
    drop(raw);
    let waited = blocked.join().unwrap();
    assert!(waited < Duration::from_secs(10), "input stayed locked for {waited:?}");
    assert!(!daemon.mock.take_events().contains(&InputEvent::TypeText("late".into())));

    // A half-closed client (done sending, still reading) is not mistaken for a gone one (Unix).
    let mut raw = daemon.raw();
    raw.hello(&[]);
    raw.send(serde_json::json!({"type": "request", "id": 2, "method": "batch",
        "params": {"actions": [{"type": "wait", "ms": 30}, {"type": "type_text", "text": "kept"}]}}));
    raw.stream.shutdown(std::net::Shutdown::Write).unwrap();
    let reply = raw.recv();
    // Windows `AF_UNIX` cannot tell a half-closed peer from a gone one, so there the batch
    // stops as for a hung-up client, and the client still reads why.
    if cfg!(windows) {
        let text = reply.to_string();
        assert!(text.contains("cancelled") || reply["result"]["completed"] == 2, "{reply}");
    } else {
        assert_eq!(reply["result"]["completed"], 2, "{reply}");
        assert!(daemon.mock.take_events().contains(&InputEvent::TypeText("kept".into())));
    }
}

#[test]
fn stats_report_dropped_events_only_to_clients_that_asked() {
    use cu_daemon::codec::{decode, encode, Encoding};
    use cu_daemon::{Reply, ServerMessage, Stats};
    let dir = common::temp_dir();
    let path = dir.join("s.sock");
    let server = cu_daemon::Server::bind(MockComputer::new().backend(), cu_daemon::ServerConfig::at(&path))
        .unwrap()
        .spawn();
    let client = Client::connect(&path).unwrap();
    assert!(client.has_capability(capability::EVENT_DROPS));
    assert_eq!(client.stats().unwrap().events_dropped, Some(0));
    server.stop().unwrap();
    // Without the capability the binary layout is the original twelve fields, byte for byte.
    let old = Stats { uptime_ms: 5, kill_switch: true, ..Stats::default() };
    let mut bytes = Vec::new();
    encode(
        Encoding::Binary,
        &ServerMessage::Response { id: 1, reply: Reply::Stats(old.clone()) },
        &mut bytes,
    );
    let mut with = Vec::new();
    let new = Stats { events_dropped: Some(300), ..old.clone() };
    encode(Encoding::Binary, &ServerMessage::Response { id: 1, reply: Reply::Stats(new.clone()) }, &mut with);
    assert_eq!(&with[..bytes.len()], &bytes[..], "the new field is strictly trailing");
    assert_eq!(with.len(), bytes.len() + 2);
    for (b, want) in [(bytes, old), (with, new)] {
        assert_eq!(
            decode::<ServerMessage>(Encoding::Binary, &b).unwrap(),
            ServerMessage::Response { id: 1, reply: Reply::Stats(want) }
        );
    }
}
