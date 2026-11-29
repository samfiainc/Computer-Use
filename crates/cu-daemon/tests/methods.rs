//! Every method, through the Rust client, against the mock computer — in both encodings.
#![cfg(unix)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::Daemon;
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{
    Accessibility, Action, AppControl, AppInfo, CaptureOptions, CaptureTarget, DisplayId, ElementId, Error,
    InputDriver, Key, KeyChord, Modifiers, MouseButton, Point, Rect, ScreenCapture, TextRecognizer,
    TreeOptions, WindowId,
};
use cu_daemon::codec::Encoding;
use cu_daemon::{capability, Call, Client, Reply, StepStatus, Transport, PROTOCOL_VERSION};

fn p(x: f64, y: f64) -> Point {
    Point::new(x, y)
}

fn each_encoding(test: impl Fn(&Daemon, Client)) {
    for encoding in [Encoding::Binary, Encoding::Json] {
        let daemon = Daemon::start();
        let client = daemon.client_with(|o| o.encoding = encoding);
        test(&daemon, client);
    }
}

#[test]
fn meta_methods() {
    each_encoding(|daemon, client| {
        assert!(client.ping().unwrap() < Duration::from_secs(1));

        let version = client.version().unwrap();
        assert_eq!(version.server, "cu-daemon");
        assert_eq!(version.protocol, PROTOCOL_VERSION);
        assert_eq!(version.pid, std::process::id());
        assert_eq!(version.methods, Call::METHODS);
        for cap in capability::ALL {
            assert!(version.capabilities.iter().any(|c| c == cap), "{cap} not granted");
        }
        let hello = client.server();
        assert_eq!(hello.capabilities, version.capabilities);
        assert!(hello.server.starts_with("cu-daemon/"));

        client.mouse_move(p(1.0, 1.0)).unwrap();
        assert!(client.element(&ElementId::new("nope")).is_err());
        let stats = client.stats().unwrap();
        assert_eq!(stats.connections, 1);
        assert_eq!(stats.connections_total, 1);
        assert_eq!(stats.requests, 4, "ping, version, mouse_move, element");
        assert_eq!(stats.errors, 1);
        assert!(!stats.kill_switch);
        assert_eq!(daemon.handle().stats().requests, 5);
    });
}

#[test]
fn screen_methods() {
    each_encoding(|daemon, client| {
        assert_eq!(client.displays().unwrap(), daemon.mock.displays().unwrap());

        let frame = client.capture(&CaptureOptions::default()).unwrap();
        let local = daemon.mock.capture(&CaptureOptions::default()).unwrap();
        assert_eq!((frame.width, frame.height, frame.stride), (2560, 1600, 10240));
        assert_eq!((frame.format, frame.bounds), (local.format, local.bounds));
        assert_eq!(frame.sequence + 1, local.sequence);
        assert!(frame.data[..] == local.data[..]);
        assert!(frame.captured_at.elapsed().unwrap() < Duration::from_secs(5));

        for target in [
            CaptureTarget::Display(DisplayId(1)),
            CaptureTarget::Window(WindowId(1)),
            CaptureTarget::Region(Rect::new(0.0, 0.0, 10.0, 10.0)),
        ] {
            client.capture(&CaptureOptions::target(target)).unwrap();
        }
        assert!(matches!(
            client.capture(&CaptureOptions::target(CaptureTarget::Display(DisplayId(9)))),
            Err(Error::NotFound(m)) if m == "display 9"
        ));
        assert!(matches!(
            client.capture(&CaptureOptions::target(CaptureTarget::Region(Rect::default()))),
            Err(Error::InvalidArgument(_))
        ));
    });
}

#[test]
fn input_methods() {
    each_encoding(|daemon, client| {
        let mock = &daemon.mock;
        assert_eq!(client.cursor_position().unwrap(), p(640.0, 400.0));

        client.mouse_move(p(10.0, 20.0)).unwrap();
        client.mouse_down(p(10.0, 20.0), MouseButton::Right, 2, Modifiers::CMD).unwrap();
        client.mouse_drag_to(p(30.0, 40.0), MouseButton::Right).unwrap();
        client.mouse_up(p(30.0, 40.0), MouseButton::Right, 2, Modifiers::CMD).unwrap();
        client.scroll(Some(p(5.0, 5.0)), 1.5, -3.0).unwrap();
        client.scroll(None, 0.0, 10.0).unwrap();
        client.key_down(Key::Char('a'), Modifiers::SHIFT).unwrap();
        client.key_up(Key::Char('a'), Modifiers::SHIFT).unwrap();
        client.type_text("héllo 👋").unwrap();
        assert_eq!(
            mock.take_events(),
            vec![
                InputEvent::MouseMove(p(10.0, 20.0)),
                InputEvent::MouseDown {
                    at: p(10.0, 20.0),
                    button: MouseButton::Right,
                    click_count: 2,
                    modifiers: Modifiers::CMD
                },
                InputEvent::MouseDrag { to: p(30.0, 40.0), button: MouseButton::Right },
                InputEvent::MouseUp {
                    at: p(30.0, 40.0),
                    button: MouseButton::Right,
                    click_count: 2,
                    modifiers: Modifiers::CMD
                },
                InputEvent::Scroll { at: Some(p(5.0, 5.0)), dx: 1.5, dy: -3.0 },
                InputEvent::Scroll { at: None, dx: 0.0, dy: 10.0 },
                InputEvent::KeyDown { key: Key::Char('a'), modifiers: Modifiers::SHIFT },
                InputEvent::KeyUp { key: Key::Char('a'), modifiers: Modifiers::SHIFT },
                InputEvent::TypeText("héllo 👋".into()),
            ]
        );
        assert_eq!(client.cursor_position().unwrap(), p(30.0, 40.0));

        // Composite operations produce exactly what the same call on the mock would.
        let reference = MockComputer::new();
        let chord: KeyChord = "cmd+shift+4".parse().unwrap();
        let path = [p(0.0, 0.0), p(5.0, 5.0), p(9.0, 9.0)];
        client.click(p(7.0, 8.0), MouseButton::Left, 3, Modifiers::ALT).unwrap();
        reference.click(p(7.0, 8.0), MouseButton::Left, 3, Modifiers::ALT).unwrap();
        client.key_chord(chord).unwrap();
        reference.key_chord(chord).unwrap();
        client.drag(&path, MouseButton::Left, Duration::from_millis(4)).unwrap();
        reference.drag(&path, MouseButton::Left, Duration::ZERO).unwrap();
        assert!(matches!(
            client.drag(&[], MouseButton::Left, Duration::ZERO),
            Err(Error::InvalidArgument(_))
        ));
        assert_eq!(mock.take_events(), reference.take_events());
    });
}

fn every_action() -> Vec<Action> {
    vec![
        Action::MouseMove { to: p(1.0, 2.0) },
        Action::double_click(p(3.0, 4.0)),
        Action::Click { at: None, button: MouseButton::Middle, count: 1, modifiers: Modifiers::CTRL },
        Action::MouseDown { at: Some(p(5.0, 6.0)), button: MouseButton::Left },
        Action::MouseUp { at: Some(p(7.0, 8.0)), button: MouseButton::Left },
        Action::Drag { path: vec![p(0.0, 0.0), p(4.0, 4.0)], button: MouseButton::Left, duration_ms: 0 },
        Action::Scroll { at: None, dx: 0.0, dy: 120.0 },
        Action::type_text("abc"),
        Action::key("cmd+a".parse::<KeyChord>().unwrap()),
        Action::KeyDown { key: Key::Shift },
        Action::KeyUp { key: Key::Shift },
        Action::Wait { ms: 1 },
        Action::Press { element: ElementId::new("mock:ok"), action: None },
        Action::SetValue { element: ElementId::new("mock:field"), value: "Sam".into() },
        Action::Focus { element: ElementId::new("mock:field") },
    ]
}

#[test]
fn perform_matches_local_execution_for_every_action() {
    each_encoding(|daemon, client| {
        let remote = Arc::new(client).backend();
        let reference = MockComputer::new();
        let local = reference.backend();
        for action in every_action() {
            remote.perform(&action).unwrap_or_else(|e| panic!("{}: {e}", action.kind()));
            local.perform(&action).unwrap();
        }
        assert_eq!(daemon.mock.take_events(), reference.take_events());
        assert!(matches!(
            remote.perform(&Action::Press { element: ElementId::new("gone"), action: None }),
            Err(Error::StaleElement(id)) if id == "gone"
        ));
        assert!(matches!(
            remote.perform(&Action::Press {
                element: ElementId::new("mock:field"),
                action: Some("AXPress".into())
            }),
            Err(Error::Unsupported(_))
        ));
    });
}

#[test]
fn batch_reports_every_step() {
    each_encoding(|daemon, client| {
        let reference = MockComputer::new();
        let local = reference.backend();
        let report = client.batch(every_action(), true).unwrap();
        assert!(report.is_ok() && report.aborted.is_none());
        assert_eq!(report.steps.len(), every_action().len());
        assert!(report.steps.iter().all(|s| s.status == StepStatus::Ok && s.error.is_none()));
        assert!(report.steps[11].elapsed_us >= 1000, "the wait step waited");
        every_action().iter().for_each(|a| local.perform(a).unwrap());
        assert_eq!(daemon.mock.take_events(), reference.take_events());

        let failing = vec![
            Action::type_text("one"),
            Action::Press { element: ElementId::new("gone"), action: None },
            Action::type_text("three"),
        ];
        let report = client.batch(failing.clone(), true).unwrap();
        assert_eq!(
            report.steps.iter().map(|s| s.status).collect::<Vec<_>>(),
            [StepStatus::Ok, StepStatus::Error, StepStatus::Skipped]
        );
        assert_eq!((report.completed, report.aborted.as_deref()), (1, Some("error")));
        let (index, error) = report.first_error().unwrap();
        assert_eq!((index, error.code.as_str(), error.detail.as_deref()), (1, "stale_element", Some("gone")));
        assert_eq!(daemon.mock.take_events(), vec![InputEvent::TypeText("one".into())]);

        let report = client.batch(failing, false).unwrap();
        assert_eq!(
            report.steps.iter().map(|s| s.status).collect::<Vec<_>>(),
            [StepStatus::Ok, StepStatus::Error, StepStatus::Ok]
        );
        assert_eq!((report.completed, report.aborted.as_deref()), (2, None));
        assert!(!report.is_ok());
        assert_eq!(daemon.mock.take_events().len(), 2);

        assert!(client.batch(vec![], true).unwrap().is_ok());
    });
}

#[test]
fn accessibility_methods() {
    each_encoding(|daemon, client| {
        let mock = &daemon.mock;
        assert!(client.is_trusted());
        assert_eq!(
            client.tree(&TreeOptions::default()).unwrap(),
            mock.tree(&TreeOptions::default()).unwrap()
        );
        assert_eq!(client.element_at(p(310.0, 410.0)).unwrap().title.as_deref(), Some("OK"));
        assert!(matches!(client.element_at(p(-50.0, -50.0)), Err(Error::NotFound(_))));
        assert!(matches!(client.focused_element(), Err(Error::NotFound(_))));

        let field = ElementId::new("mock:field");
        client.focus(&field).unwrap();
        assert_eq!(client.focused_element().unwrap().id, Some(field.clone()));
        client.set_value(&field, "typed remotely").unwrap();
        assert_eq!(client.element(&field).unwrap().value.as_deref(), Some("typed remotely"));
        client.perform_action(&ElementId::new("mock:ok"), "AXPress").unwrap();
        assert!(matches!(client.perform_action(&field, "AXPress"), Err(Error::Unsupported(_))));
        assert_eq!(
            mock.take_events(),
            vec![
                InputEvent::Focus(field.clone()),
                InputEvent::SetValue { id: field, value: "typed remotely".into() },
                InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() },
            ]
        );

        mock.set_trusted(false);
        assert!(!client.is_trusted());
        assert!(matches!(
            client.tree(&TreeOptions::default()),
            Err(Error::PermissionDenied(cu_core::Permission::Accessibility))
        ));
    });
}

#[test]
fn app_methods() {
    each_encoding(|daemon, client| {
        let mock = &daemon.mock;
        assert_eq!(client.running_apps().unwrap(), mock.running_apps().unwrap());
        assert_eq!(client.frontmost_app().unwrap().pid, MockComputer::PID);
        assert_eq!(client.windows().unwrap(), mock.windows().unwrap());
        assert_eq!(client.launch("com.example.MockApp").unwrap(), MockComputer::PID);
        assert!(matches!(client.launch("Nope"), Err(Error::NotFound(_))));
        client.activate(MockComputer::PID).unwrap();
        assert!(matches!(client.activate(1), Err(Error::NotFound(m)) if m == "pid 1"));
        client.focus_window(WindowId(1)).unwrap();
        assert!(matches!(client.focus_window(WindowId(2)), Err(Error::NotFound(_))));
        client.open("https://example.com").unwrap();
        client.quit(MockComputer::PID).unwrap();
        assert!(client.running_apps().unwrap().is_empty());
        assert!(matches!(client.frontmost_app(), Err(Error::NotFound(_))));
        assert_eq!(
            mock.take_events(),
            vec![
                InputEvent::Launch("com.example.MockApp".into()),
                InputEvent::Activate(MockComputer::PID),
                InputEvent::FocusWindow(WindowId(1)),
                InputEvent::Open("https://example.com".into()),
                InputEvent::Quit(MockComputer::PID),
            ]
        );
    });
}

#[test]
fn text_recognition_by_reference_upload_and_server_side_capture() {
    each_encoding(|daemon, client| {
        let expected =
            daemon.mock.recognize(&daemon.mock.capture(&CaptureOptions::default()).unwrap()).unwrap();
        assert_eq!(client.recognize_screen(&CaptureOptions::default()).unwrap(), expected);

        // A frame this client captured is recognized from the daemon's cached copy...
        let frame = client.capture(&CaptureOptions::default()).unwrap();
        assert_eq!(client.recognize(&frame).unwrap(), expected);
        // ...until it falls out of the two-frame cache, after which it is uploaded.
        for _ in 0..3 {
            client.capture_with(&CaptureOptions::default(), Transport::None).unwrap();
        }
        assert_eq!(client.recognize(&frame).unwrap(), expected);
        // A frame the daemon has never seen is uploaded.
        let foreign = MockComputer::test_pattern(64, 48, Rect::new(0.0, 0.0, 64.0, 48.0));
        assert_eq!(client.recognize(&foreign).unwrap(), expected);

        let backend = Arc::new(client).backend();
        assert!(backend.ocr.is_some());
        assert_eq!(backend.recognize_text(&foreign).unwrap(), expected);
    });
}

#[test]
fn recognize_validates_references_and_uploads() {
    let daemon = Daemon::start();
    let client = daemon.client();
    let raw = client.call_raw(Call::Recognize { source: cu_daemon::OcrSource::FrameId(999) }).unwrap();
    assert_eq!(raw.unwrap_err().code, "frame_expired");

    // Metadata that claims more pixels than were sent must be refused, not read out of bounds.
    let mut conn = daemon.raw();
    conn.hello(&[]);
    let info = serde_json::json!({
        "width": 100, "height": 100, "stride": 400, "format": "bgra8",
        "bounds": {"x": 0, "y": 0, "width": 100, "height": 100}, "data": {"inline": {"len": 16}}
    });
    conn.send_with_blob(
        serde_json::json!({"type": "request", "id": 1, "method": "recognize", "params": {"source": {"inline": info}}}),
        Some(&[0u8; 16]),
    );
    let reply = conn.recv();
    assert_eq!(
        (reply["type"].as_str(), reply["error"]["code"].as_str()),
        (Some("error"), Some("invalid_argument"))
    );
    let reply = conn.request(2, "recognize", serde_json::json!({"source": {"inline": info}}));
    assert_eq!(reply["error"]["code"], "invalid_argument", "upload without a blob");
    assert_eq!(conn.request(3, "ping", serde_json::Value::Null)["kind"], "pong");
}

#[test]
fn a_daemon_without_ocr_says_so() {
    let mock = MockComputer::new();
    let mut backend = mock.backend();
    backend.ocr = None;
    let dir = common::temp_dir();
    let server =
        cu_daemon::Server::bind(backend, cu_daemon::ServerConfig::at(dir.join("d.sock"))).unwrap().spawn();
    let client = Arc::new(Client::connect(dir.join("d.sock")).unwrap());
    assert!(!client.has_capability(capability::OCR));
    assert!(client.backend().ocr.is_none());
    assert!(matches!(client.recognize_screen(&CaptureOptions::default()), Err(Error::Unsupported(_))));
    server.stop().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pipeline_answers_in_order() {
    each_encoding(|daemon, client| {
        let mut calls = vec![Call::Ping, Call::CursorPosition, Call::Element { id: ElementId::new("nope") }];
        calls.extend((0..200).map(|i| Call::MouseMove { to: p(i as f64, 0.0) }));
        calls.push(Call::CursorPosition);
        let results = client.pipeline(calls).unwrap();
        assert_eq!(results.len(), 204);
        assert!(matches!(results[0], Ok(Reply::Pong { .. })));
        assert!(matches!(results[1], Ok(Reply::Point(at)) if at == p(640.0, 400.0)));
        assert!(matches!(results[2], Err(Error::StaleElement(_))));
        assert!(results[3..203].iter().all(|r| matches!(r, Ok(Reply::Unit))));
        assert!(matches!(results[203], Ok(Reply::Point(at)) if at == p(199.0, 0.0)));
        assert_eq!(daemon.mock.take_events().len(), 200);
        assert!(client.pipeline(vec![]).unwrap().is_empty());
        // The connection is still in step afterwards.
        client.ping().unwrap();
    });
}

#[test]
fn frontmost_app_follows_activation() {
    let daemon = Daemon::start();
    let client = daemon.client();
    let other =
        AppInfo { pid: 7, name: "Other".into(), bundle_id: None, path: None, active: false, hidden: false };
    let mut apps = daemon.mock.running_apps().unwrap();
    apps.push(other);
    daemon.mock.set_apps(apps);
    client.activate(7).unwrap();
    assert_eq!(client.frontmost_app().unwrap().name, "Other");
}
