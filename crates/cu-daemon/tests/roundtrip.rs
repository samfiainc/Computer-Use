//! Every protocol message survives both encodings, and no byte sequence can make the decoders
//! panic.

use std::collections::HashSet;
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{
    Accessibility, Action, AppControl, CaptureOptions, CaptureTarget, DisplayId, ElementId, Error, Key,
    KeyChord, Modifiers, MouseButton, Permission, PixelFormat, Point, Rect, ScreenCapture, TextRegion,
    TreeOptions, TreeTarget, WindowId,
};
use cu_daemon::codec::{decode, encode, request_id_hint, Encoding, Message};
use cu_daemon::{
    ActAndObserve, BatchReport, Call, ClientMessage, Condition, Event, FrameData, FrameInfo, Hello, HelloOk,
    Observation, OcrSource, Reply, ServerMessage, ShmRef, Stats, StepResult, StepStatus, Subscribe, Topic,
    Transport, VersionInfo, WaitOutcome, WireError,
};

const ENCODINGS: [Encoding; 2] = [Encoding::Json, Encoding::Binary];

fn round_trip<M: Message + PartialEq + std::fmt::Debug>(msg: &M) {
    for encoding in ENCODINGS {
        let mut bytes = Vec::new();
        encode(encoding, msg, &mut bytes);
        let back: M =
            decode(encoding, &bytes).unwrap_or_else(|e| panic!("{encoding:?} decode of {msg:?} failed: {e}"));
        assert_eq!(&back, msg, "{encoding:?}");
    }
}

fn p(x: f64, y: f64) -> Point {
    Point::new(x, y)
}

fn mods() -> Modifiers {
    Modifiers { cmd: true, shift: true, alt: false, ctrl: true, function: true }
}

fn frame_info(data: FrameData) -> FrameInfo {
    FrameInfo {
        frame_id: 9,
        width: 2560,
        height: 1600,
        stride: 10240,
        format: PixelFormat::Bgra8,
        bounds: Rect::new(-1280.0, 0.5, 1280.0, 800.0),
        captured_at_us: 1_800_000_000_123_456,
        sequence: u64::MAX,
        data,
    }
}

fn every_action() -> Vec<Action> {
    let el = ElementId::new("ax:42/7");
    vec![
        Action::MouseMove { to: p(1.5, -2.0) },
        Action::Click { at: Some(p(10.0, 20.0)), button: MouseButton::Other(4), count: 3, modifiers: mods() },
        Action::Click { at: None, button: MouseButton::Left, count: 1, modifiers: Modifiers::NONE },
        Action::MouseDown { at: Some(p(0.0, 0.0)), button: MouseButton::Right },
        Action::MouseUp { at: None, button: MouseButton::Middle },
        Action::Drag {
            path: vec![p(0.0, 0.0), p(5.0, 5.0), p(9.0, 1.0)],
            button: MouseButton::Left,
            duration_ms: 250,
        },
        Action::Scroll { at: Some(p(3.0, 4.0)), dx: -12.5, dy: 300.0 },
        Action::TypeText { text: "héllo, wörld 👋\n".into() },
        Action::Key { chord: "ctrl+alt+shift+cmd+fn+f5".parse().unwrap() },
        Action::Key { chord: KeyChord::new(Key::Char('+'), Modifiers::CMD) },
        Action::KeyDown { key: Key::Raw(300) },
        Action::KeyUp { key: Key::PageDown },
        Action::Wait { ms: 16 },
        Action::Press { element: el.clone(), action: Some("AXShowMenu".into()) },
        Action::Press { element: el.clone(), action: None },
        Action::SetValue { element: el.clone(), value: String::new() },
        Action::Focus { element: el },
    ]
}

fn every_call() -> Vec<Call> {
    let mock = MockComputer::new();
    let _ = &mock;
    let el = ElementId::new("mock:ok");
    let capture = CaptureOptions {
        target: CaptureTarget::Region(Rect::new(1.0, 2.0, 3.0, 4.0)),
        max_dimension: Some(1024),
        show_cursor: true,
        max_age_ms: 16,
    };
    let mut calls = vec![
        Call::Ping,
        Call::Version,
        Call::Stats,
        Call::Subscribe(Subscribe {
            topics: vec![Topic::Frames, Topic::Focus, Topic::Apps, Topic::KillSwitch],
            interval_ms: 33,
            capture,
            transport: Transport::Shm,
        }),
        Call::Unsubscribe { subscription: 3 },
        Call::SetKillSwitch { engaged: true, reason: Some("user pressed escape".into()) },
        Call::SetKillSwitch { engaged: false, reason: None },
        Call::Shutdown,
        Call::Displays,
        Call::Capture { options: capture, transport: Transport::Inline },
        Call::Capture {
            options: CaptureOptions::target(CaptureTarget::Display(DisplayId(7))),
            transport: Transport::None,
        },
        Call::Capture {
            options: CaptureOptions::target(CaptureTarget::Window(WindowId(88))),
            transport: Transport::Auto,
        },
        Call::CursorPosition,
        Call::MouseMove { to: p(1.0, 2.0) },
        Call::MouseDown { at: p(1.0, 2.0), button: MouseButton::Left, click_count: 2, modifiers: mods() },
        Call::MouseUp {
            at: p(1.0, 2.0),
            button: MouseButton::Other(9),
            click_count: 1,
            modifiers: Modifiers::NONE,
        },
        Call::MouseDragTo { to: p(4.0, 4.0), button: MouseButton::Right },
        Call::Scroll { at: None, dx: 0.0, dy: -40.0 },
        Call::KeyDown { key: Key::Char('a'), modifiers: Modifiers::SHIFT },
        Call::KeyUp { key: Key::F(12), modifiers: Modifiers::NONE },
        Call::TypeText { text: "typed".into() },
        Call::Click { at: p(640.0, 400.0), button: MouseButton::Left, count: 2, modifiers: Modifiers::ALT },
        Call::KeyChord { chord: "cmd+shift+4".parse().unwrap() },
        Call::Drag { path: vec![p(0.0, 0.0), p(100.0, 100.0)], button: MouseButton::Left, duration_ms: 120 },
        Call::Batch { actions: every_action(), stop_on_error: false },
        Call::Batch { actions: vec![], stop_on_error: true },
        Call::IsTrusted,
        Call::Tree {
            options: TreeOptions {
                target: TreeTarget::App(-5),
                max_depth: Some(12),
                max_nodes: None,
                visible_only: false,
                timeout_ms: 250,
            },
        },
        Call::Tree { options: TreeOptions { target: TreeTarget::Window(WindowId(4)), ..Default::default() } },
        Call::ElementAt { point: p(315.0, 410.0) },
        Call::FocusedElement,
        Call::Element { id: el.clone() },
        Call::PerformAction { id: el.clone(), action: "AXPress".into() },
        Call::SetValue { id: el.clone(), value: "Sam".into() },
        Call::Focus { id: el },
        Call::RunningApps,
        Call::FrontmostApp,
        Call::Windows,
        Call::Launch { app: "com.apple.TextEdit".into() },
        Call::Activate { pid: 4242 },
        Call::Quit { pid: i32::MIN },
        Call::FocusWindow { id: WindowId(u32::MAX) },
        Call::Open { target: "https://example.com/?q=a b".into() },
        Call::Recognize { source: OcrSource::Capture(CaptureOptions::default()) },
        Call::Recognize { source: OcrSource::FrameId(12) },
        Call::Recognize { source: OcrSource::Inline(frame_info(FrameData::Inline { len: 16_384_000 })) },
        Call::ReleaseAll,
        Call::ScreenPermission,
        Call::Permissions,
        Call::ElementPid { id: ElementId::new("ax:1/2") },
        Call::Hide { pid: 77 },
        Call::Unhide { pid: -3 },
        Call::ActAndObserve(ActAndObserve::new(vec![Action::click(p(1.0, 2.0))])),
        Call::ActAndObserve(ActAndObserve {
            actions: vec![],
            stop_on_error: false,
            until: Some(Condition::FrameStable {
                quiet_ms: 250,
                capture: CaptureOptions::target(CaptureTarget::Window(WindowId(9))),
            }),
            timeout_ms: 1500,
            poll_ms: 20,
            capture: None,
            transport: Transport::Inline,
        }),
        Call::ActAndObserve(
            ActAndObserve::new(vec![])
                .until(Condition::FrameChanged { capture: CaptureOptions::default() }, 9),
        ),
        Call::ActAndObserve(ActAndObserve::new(vec![]).until(Condition::FocusChanged, 0)),
        Call::ActAndObserve(ActAndObserve::new(vec![]).until(Condition::Delay { ms: 40 }, 0)),
    ];
    calls.extend(every_action().into_iter().map(|action| Call::Perform { action }));
    calls
}

fn every_error() -> Vec<Error> {
    vec![
        Error::PermissionDenied(Permission::ScreenRecording),
        Error::PermissionDenied(Permission::Accessibility),
        Error::PermissionDenied(Permission::InputMonitoring),
        Error::PermissionDenied(Permission::Automation),
        Error::NotFound("window 7".into()),
        Error::Timeout(Duration::from_millis(1500), "waiting for element".into()),
        Error::Unsupported("no text recognizer configured".into()),
        Error::InvalidArgument("drag path is empty".into()),
        Error::StaleElement("mock:gone".into()),
        Error::Blocked("kill switch engaged".into()),
        Error::Cancelled("kill switch".into()),
        Error::platform(-25204, "kAXErrorCannotComplete"),
        Error::Io(std::io::Error::other("broken pipe")),
        Error::other("something else"),
    ]
}

fn every_reply() -> Vec<Reply> {
    let mock = MockComputer::new();
    let tree = mock.tree(&TreeOptions::default()).unwrap();
    let step = |status, error| StepResult { status, error, elapsed_us: 17 };
    vec![
        Reply::Unit,
        Reply::Pong { time_us: 1_800_000_000_000_000 },
        Reply::Version(VersionInfo {
            server: "cu-daemon".into(),
            version: "0.1.0".into(),
            protocol: 1,
            capabilities: vec!["shm".into(), "events".into()],
            methods: Call::METHODS.iter().map(|m| m.to_string()).collect(),
            pid: 4000,
        }),
        Reply::Stats(Stats {
            uptime_ms: 1,
            connections: 2,
            connections_total: 3,
            requests: 4,
            errors: 5,
            events_sent: 6,
            busy_us: 7,
            frames_shm: 8,
            frames_shm_reused: 9,
            frames_inline: 10,
            subscriptions: 11,
            kill_switch: true,
            events_dropped: None,
        }),
        Reply::Stats(Stats { events_dropped: Some(12), ..Stats::default() }),
        Reply::Subscribed { subscription: 5 },
        Reply::Displays(mock.displays().unwrap()),
        Reply::Displays(vec![]),
        Reply::Frame(frame_info(FrameData::None)),
        Reply::Frame(frame_info(FrameData::Inline { len: 16_384_000 })),
        Reply::Frame(frame_info(FrameData::Shm(ShmRef {
            name: "/cu-4000-1a2b3c4d".into(),
            slot: 3,
            seq: 18,
            offset: 16384,
            len: 16_384_000,
        }))),
        Reply::Point(p(640.0, 400.25)),
        Reply::Bool(true),
        Reply::Bool(false),
        Reply::Element(mock.element(&ElementId::new("mock:field")).unwrap()),
        Reply::Element(tree.root.clone()),
        Reply::Tree(tree),
        Reply::Apps(mock.running_apps().unwrap()),
        Reply::App(mock.frontmost_app().unwrap()),
        Reply::Windows(mock.windows().unwrap()),
        Reply::Pid(-1),
        Reply::Text(vec![TextRegion {
            text: "OK".into(),
            bounds: Rect::new(1.0, 2.0, 3.0, 4.0),
            confidence: 0.5,
        }]),
        Reply::Batch(BatchReport {
            steps: vec![
                step(StepStatus::Ok, None),
                step(StepStatus::Error, Some(WireError::from(&Error::StaleElement("x".into())))),
                step(StepStatus::Skipped, None),
            ],
            completed: 1,
            aborted: Some("error".into()),
        }),
        Reply::Batch(BatchReport { steps: vec![], completed: 0, aborted: None }),
        Reply::MaybePid(Some(4242)),
        Reply::MaybePid(None),
        Reply::Observation(Observation {
            batch: BatchReport { steps: vec![step(StepStatus::Ok, None)], completed: 1, aborted: None },
            wait: Some(WaitOutcome { met: true, waited_us: 1234, checks: 3 }),
            frame: Some(frame_info(FrameData::Inline { len: 16_384_000 })),
        }),
        Reply::Observation(Observation {
            batch: BatchReport { steps: vec![], completed: 0, aborted: None },
            wait: None,
            frame: None,
        }),
        Reply::MaybeBool(None),
        Reply::MaybeBool(Some(false)),
        Reply::Permissions(cu_daemon::Permissions { screen_recording: None, accessibility: true }),
    ]
}

fn every_event() -> Vec<Event> {
    let app = MockComputer::new().frontmost_app().unwrap();
    vec![
        Event::Frame(frame_info(FrameData::None)),
        Event::FocusChanged { app: app.clone() },
        Event::AppLaunched { app: app.clone() },
        Event::AppTerminated { app },
        Event::KillSwitch { engaged: true, reason: Some("hotkey".into()) },
        Event::KillSwitch { engaged: false, reason: None },
        Event::Shutdown { reason: "idle timeout".into() },
    ]
}

#[test]
fn every_client_message_round_trips() {
    let calls = every_call();
    let covered: HashSet<&str> = calls.iter().map(Call::method).collect();
    for method in Call::METHODS {
        assert!(covered.contains(method), "no round-trip sample for {method}");
    }
    assert_eq!(covered.len(), Call::METHODS.len(), "Call::METHODS is missing a method");

    round_trip(&ClientMessage::Hello(Hello::new("test")));
    round_trip(&ClientMessage::Hello(Hello {
        protocol_min: 1,
        protocol_max: 9,
        client: String::new(),
        capabilities: vec![],
        token: Some("s3cr3t".into()),
    }));
    round_trip(&ClientMessage::Cancel { id: u64::MAX });
    for (i, call) in calls.into_iter().enumerate() {
        round_trip(&ClientMessage::Request { id: i as u64 * 1_000_003, call });
    }
}

#[test]
fn every_server_message_round_trips() {
    round_trip(&ServerMessage::HelloOk(HelloOk {
        protocol: 1,
        server: "cu-daemon/0.1.0".into(),
        capabilities: vec!["shm".into()],
        session: 77,
        pid: 12345,
        max_payload_len: 16 << 20,
        max_blob_len: 256 << 20,
    }));
    let replies = every_reply();
    let kinds: HashSet<&str> = replies.iter().map(Reply::kind).collect();
    assert_eq!(kinds.len(), 21, "a Reply variant has no round-trip sample");
    for (i, reply) in replies.into_iter().enumerate() {
        round_trip(&ServerMessage::Response { id: i as u64, reply });
    }
    for (i, event) in every_event().into_iter().enumerate() {
        round_trip(&ServerMessage::Event { subscription: i as u64, seq: 1 + i as u64, event });
    }
    for e in every_error() {
        round_trip(&ServerMessage::Error { id: 3, error: WireError::from(&e) });
        round_trip(&ServerMessage::Fatal { error: WireError::from(&e) });
    }
    round_trip(&ServerMessage::Fatal { error: WireError::new("unauthorized", "bad token") });
}

#[test]
fn errors_rebuild_the_original_variant() {
    for e in every_error() {
        let wire = WireError::from(&e);
        assert_eq!(wire.code, e.code());
        assert_eq!(wire.message, e.to_string());
        let back = wire.into_error();
        assert_eq!(back.code(), e.code());
        assert_eq!(back.to_string(), e.to_string());
    }
    // A `cancel` message's error (no detail) also becomes `Error::Cancelled`.
    // The daemon's kill-switch refusal is `blocked` on the wire and Cancelled in Rust; a
    // backend's own Blocked with the same words is not.
    let kill = WireError::kill_switch(Some("hotkey"));
    assert_eq!(kill.code, "blocked");
    assert!(matches!(kill.into_error(), Error::Cancelled(m) if m == "kill switch engaged: hotkey"));
    let policy = WireError::from(&Error::Blocked("kill switch engaged".into()));
    assert!(matches!(policy.into_error(), Error::Blocked(_)));
    let cancelled = WireError::new("cancelled", "request 4 was cancelled").into_error();
    assert!(matches!(&cancelled, Error::Cancelled(m) if m == "request 4 was cancelled"), "{cancelled:?}");
}

#[test]
fn json_shape_is_the_documented_one() {
    let json = |m: &ClientMessage| {
        let mut out = Vec::new();
        encode(Encoding::Json, m, &mut out);
        serde_json::from_slice::<serde_json::Value>(&out).unwrap()
    };
    assert_eq!(
        json(&ClientMessage::Request { id: 1, call: Call::Ping }),
        serde_json::json!({"type": "request", "id": 1, "method": "ping"})
    );
    assert_eq!(
        json(&ClientMessage::Request {
            id: 2,
            call: Call::Click {
                at: p(10.0, 20.0),
                button: MouseButton::Left,
                count: 1,
                modifiers: Modifiers::NONE
            },
        }),
        serde_json::json!({
            "type": "request", "id": 2, "method": "click",
            "params": {"at": {"x": 10.0, "y": 20.0}, "button": "left", "count": 1, "modifiers": {}}
        })
    );
    assert_eq!(json(&ClientMessage::Cancel { id: 2 }), serde_json::json!({"type": "cancel", "id": 2}));

    // Hand-written requests may leave out everything that has a default.
    let from = |text: &str| decode::<ClientMessage>(Encoding::Json, text.as_bytes()).unwrap();
    assert_eq!(
        from(r#"{"type":"hello"}"#),
        ClientMessage::Hello(Hello {
            protocol_min: 1,
            protocol_max: 1,
            client: String::new(),
            capabilities: vec![],
            token: None
        })
    );
    assert_eq!(
        from(r#"{"type":"request","id":5,"method":"click","params":{"at":{"x":10,"y":20}}}"#),
        ClientMessage::Request {
            id: 5,
            call: Call::Click {
                at: p(10.0, 20.0),
                button: MouseButton::Left,
                count: 1,
                modifiers: Modifiers::NONE
            },
        }
    );
    assert_eq!(
        from(r#"{"type":"request","id":6,"method":"capture","params":{}}"#),
        ClientMessage::Request {
            id: 6,
            call: Call::Capture { options: CaptureOptions::default(), transport: Transport::Auto },
        }
    );
    assert_eq!(
        from(
            r#"{"id":7,"params":{"action":{"type":"key","chord":"cmd+c"}},"method":"perform","type":"request","extra":1}"#
        ),
        ClientMessage::Request {
            id: 7,
            call: Call::Perform { action: Action::key("cmd+c".parse::<KeyChord>().unwrap()) },
        }
    );

    let server = |m: &ServerMessage| {
        let mut out = Vec::new();
        encode(Encoding::Json, m, &mut out);
        serde_json::from_slice::<serde_json::Value>(&out).unwrap()
    };
    assert_eq!(
        server(&ServerMessage::Response { id: 1, reply: Reply::Point(p(1.0, 2.0)) }),
        serde_json::json!({"type": "response", "id": 1, "kind": "point", "result": {"x": 1.0, "y": 2.0}})
    );
    assert_eq!(
        server(&ServerMessage::Response { id: 1, reply: Reply::Unit }),
        serde_json::json!({"type": "response", "id": 1, "kind": "unit"})
    );
    assert_eq!(
        server(&ServerMessage::Error { id: 4, error: WireError::from(&Error::NotFound("window 7".into())) }),
        serde_json::json!({
            "type": "error", "id": 4,
            "error": {"code": "not_found", "message": "not found: window 7", "detail": "window 7"}
        })
    );
    assert_eq!(
        server(&ServerMessage::Event {
            subscription: 2,
            seq: 9,
            event: Event::KillSwitch { engaged: true, reason: None }
        }),
        serde_json::json!({
            "type": "event", "subscription": 2, "seq": 9, "event": "kill_switch", "data": {"engaged": true}
        })
    );
}

#[test]
fn server_accepts_omitted_and_empty_params() {
    use cu_daemon::codec::decode_client;
    let from = |text: &str| decode_client(Encoding::Json, text.as_bytes());
    let request = |id, call| Ok(ClientMessage::Request { id, call });
    // No params at all for a method whose parameters all have defaults.
    assert_eq!(
        from(r#"{"type":"request","id":1,"method":"capture"}"#),
        request(1, Call::Capture { options: CaptureOptions::default(), transport: Transport::Auto })
    );
    assert_eq!(
        from(r#"{"type":"request","id":2,"method":"tree","params":null}"#),
        request(2, Call::Tree { options: TreeOptions::default() })
    );
    // Empty params for a method that takes none.
    assert_eq!(from(r#"{"type":"request","id":3,"method":"ping","params":{}}"#), request(3, Call::Ping));
    // Required parameters stay required, and the original error is the one reported.
    let err = from(r#"{"type":"request","id":4,"method":"click"}"#).unwrap_err();
    assert!(err.to_string().contains("params"), "{err}");
    let err = from(r#"{"type":"request","id":5,"method":"click","params":{}}"#).unwrap_err();
    assert!(err.to_string().contains("at"), "{err}");
    assert!(from(r#"{"type":"request","id":6,"method":"ping","params":{"x":1}}"#).is_err());
    assert!(from("[1,2,3]").is_err());
    // Strict messages and the binary encoding are untouched.
    assert_eq!(from(r#"{"type":"cancel","id":7}"#), Ok(ClientMessage::Cancel { id: 7 }));
    let mut bytes = Vec::new();
    encode(Encoding::Binary, &ClientMessage::Request { id: 8, call: Call::Ping }, &mut bytes);
    assert_eq!(decode_client(Encoding::Binary, &bytes), request(8, Call::Ping));
}

#[test]
fn binary_is_compact() {
    let size = |m: &ClientMessage| {
        let mut out = Vec::new();
        encode(Encoding::Binary, m, &mut out);
        out.len()
    };
    assert_eq!(size(&ClientMessage::Request { id: 1, call: Call::Ping }), 3);
    let click = ClientMessage::Request {
        id: 300,
        call: Call::Click {
            at: p(10.0, 20.0),
            button: MouseButton::Left,
            count: 1,
            modifiers: Modifiers::NONE,
        },
    };
    // tag + 2-byte id + method + two f64 + button + count + modifiers
    assert_eq!(size(&click), 1 + 2 + 1 + 16 + 3);
}

#[test]
fn request_id_survives_an_undecodable_request() {
    let unknown_method = br#"{"type":"request","id":41,"method":"teleport","params":{}}"#;
    assert!(decode::<ClientMessage>(Encoding::Json, unknown_method).is_err());
    assert_eq!(request_id_hint(Encoding::Json, unknown_method), Some(41));
    assert_eq!(request_id_hint(Encoding::Json, br#"{"type":"cancel","id":41}"#), None);
    assert_eq!(request_id_hint(Encoding::Json, b"not json"), None);

    let mut bytes = Vec::new();
    encode(Encoding::Binary, &ClientMessage::Request { id: 41, call: Call::Ping }, &mut bytes);
    *bytes.last_mut().unwrap() = 250; // no such method code
    assert!(decode::<ClientMessage>(Encoding::Binary, &bytes).is_err());
    assert_eq!(request_id_hint(Encoding::Binary, &bytes), Some(41));
}

#[test]
fn binary_decoder_rejects_trailing_bytes_and_truncation() {
    let mut bytes = Vec::new();
    for call in every_call() {
        bytes.clear();
        encode(Encoding::Binary, &ClientMessage::Request { id: 1, call }, &mut bytes);
        for cut in 0..bytes.len() {
            assert!(decode::<ClientMessage>(Encoding::Binary, &bytes[..cut]).is_err());
        }
        bytes.push(0);
        assert!(decode::<ClientMessage>(Encoding::Binary, &bytes).is_err());
    }
}

/// xorshift64*: deterministic, dependency-free noise.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
}

#[test]
fn decoders_never_panic_on_hostile_input() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut seeds: Vec<(Encoding, Vec<u8>)> = Vec::new();
    for encoding in ENCODINGS {
        for call in every_call() {
            let mut out = Vec::new();
            encode(encoding, &ClientMessage::Request { id: 77, call }, &mut out);
            seeds.push((encoding, out));
        }
        for reply in every_reply() {
            let mut out = Vec::new();
            encode(encoding, &ServerMessage::Response { id: 77, reply }, &mut out);
            seeds.push((encoding, out));
        }
    }
    // Mutate valid messages: flip bytes, truncate, splice.
    for round in 0..40 {
        for (encoding, seed) in &seeds {
            let mut bytes = seed.clone();
            for _ in 0..=(round % 4) {
                let i = (rng.next() as usize) % bytes.len();
                bytes[i] = rng.next() as u8;
            }
            if round % 5 == 0 {
                bytes.truncate((rng.next() as usize) % (bytes.len() + 1));
            }
            let _ = decode::<ClientMessage>(*encoding, &bytes);
            let _ = decode::<ServerMessage>(*encoding, &bytes);
            let _ = request_id_hint(*encoding, &bytes);
        }
    }
    // Pure noise.
    for len in 0..300 {
        let bytes: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
        for encoding in ENCODINGS {
            let _ = decode::<ClientMessage>(encoding, &bytes);
            let _ = decode::<ServerMessage>(encoding, &bytes);
        }
    }
    // Lengths that promise far more than the payload holds must fail fast, not allocate.
    let mut lying = vec![2u8, 1, 33]; // request, id 1, batch
    lying.extend_from_slice(&[0xff, 0xff, 0xff, 0xff, 0x0f]);
    assert!(decode::<ClientMessage>(Encoding::Binary, &lying).is_err());
}

#[test]
fn binary_decoder_bounds_element_nesting() {
    // A response holding a chain of elements, each the only child of the last.
    fn chain(depth: usize) -> Vec<u8> {
        let mut bytes = vec![2u8, 1, 10]; // response, id 1, element
        for _ in 0..depth {
            bytes.extend_from_slice(&[0x80, 0x10, 0, 1]); // flags = children, empty role, 1 child
        }
        bytes.extend_from_slice(&[0, 0]); // leaf: no flags, empty role
        bytes
    }
    let ok: ServerMessage = decode(Encoding::Binary, &chain(100)).unwrap();
    let ServerMessage::Response { reply: Reply::Element(root), .. } = ok else { panic!("not an element") };
    assert_eq!(root.count(), 101);
    assert!(decode::<ServerMessage>(Encoding::Binary, &chain(512)).is_ok());
    assert!(decode::<ServerMessage>(Encoding::Binary, &chain(513)).is_err());
    assert!(decode::<ServerMessage>(Encoding::Binary, &chain(100_000)).is_err());
}
