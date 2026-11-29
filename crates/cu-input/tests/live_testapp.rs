//! Live delivery tests against the fixture app in `testapp/`. **These post real input events.**
//!
//! Every test is `#[ignore]`d and also returns early unless `CU_LIVE_TESTS=1`, so `cargo test`
//! never runs them. Run them only on a machine you own, with the fixture app running — see the
//! crate README ("Validating live delivery") for the exact commands. They talk to the app over
//! its control socket (`CU_TESTAPP_SOCKET`) to find control frames and to read its event
//! journal, which is how each test checks that the app really received what was sent.

#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use cu_core::{InputDriver, Key, KeyChord, Modifiers, MouseButton, Point, Rect, WindowId};
use cu_input::{InputConfig, SystemInput, WindowTarget};
use serde_json::{json, Value};

fn live() -> bool {
    std::env::var("CU_LIVE_TESTS").as_deref() == Ok("1")
}

/// A connection to the fixture app's control socket.
struct App {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl App {
    fn connect() -> Option<App> {
        let path = std::env::var("CU_TESTAPP_SOCKET").ok()?;
        let stream = UnixStream::connect(&path).ok()?;
        stream.set_read_timeout(Some(Duration::from_secs(15))).ok()?;
        Some(App { reader: BufReader::new(stream.try_clone().ok()?), writer: stream })
    }

    fn call(&mut self, req: Value) -> Value {
        let mut line = req.to_string();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).expect("write to testapp");
        let mut resp = String::new();
        self.reader.read_line(&mut resp).expect("read from testapp");
        serde_json::from_str(&resp).expect("testapp JSON")
    }

    fn ok(&mut self, req: Value) -> Value {
        let r = self.call(req.clone());
        assert_eq!(r["ok"], json!(true), "{req} -> {r}");
        r
    }

    fn reset(&mut self) -> u64 {
        self.ok(json!({"cmd": "reset"}))["last_seq"].as_u64().unwrap()
    }

    fn pid(&mut self) -> i32 {
        self.ok(json!({"cmd": "ping"}))["pid"].as_i64().unwrap() as i32
    }

    fn main_window(&mut self) -> (WindowId, Rect, bool) {
        let info = self.ok(json!({"cmd": "window_info"}));
        let active = info["active"].as_bool().unwrap_or(false);
        let w =
            info["windows"].as_array().unwrap().iter().find(|w| w["name"] == "main").expect("main window");
        let frame: Rect = serde_json::from_value(w["frame"].clone()).unwrap();
        (WindowId(w["number"].as_u64().unwrap() as u32), frame, active)
    }

    fn center_of(&mut self, id: &str) -> Point {
        let q = self.ok(json!({"cmd": "query", "id": id}));
        let r: Rect = serde_json::from_value(q["screen_frame"].clone()).expect("control on screen");
        r.center()
    }

    fn wait(&mut self, since: u64, ty: &str, id: Option<&str>) -> Value {
        let mut req = json!({"cmd": "wait", "since": since, "type": ty, "timeout_ms": 3000});
        if let Some(id) = id {
            req["id"] = json!(id);
        }
        self.call(req)
    }

    fn value(&mut self, id: &str) -> Value {
        self.ok(json!({"cmd": "query", "id": id}))["value"].clone()
    }
}

/// The app plus a background driver aimed at its main window.
fn setup() -> Option<(App, SystemInput, u64)> {
    if !live() {
        return None;
    }
    let Some(mut app) = App::connect() else {
        eprintln!("skipping: set CU_TESTAPP_SOCKET to a running fixture app's socket");
        return None;
    };
    if let Err(e) = cu_input::check_access() {
        eprintln!("skipping: {e}");
        return None;
    }
    let seq = app.reset();
    let pid = app.pid();
    let (window, frame, _) = app.main_window();
    let input =
        SystemInput::for_window(WindowTarget::window(pid, window, frame), InputConfig::default()).unwrap();
    Some((app, input, seq))
}

fn real_cursor() -> Point {
    SystemInput::new().unwrap().cursor_position().unwrap()
}

#[test]
#[ignore = "posts real input to the fixture app; CU_LIVE_TESTS=1 and a running testapp required"]
fn live_background_click_presses_button_without_moving_cursor_or_activating() {
    let Some((mut app, input, seq)) = setup() else { return };
    let cursor_before = real_cursor();
    let at = app.center_of("push_button");
    input.click(at, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    let r = app.wait(seq, "action", Some("push_button"));
    assert_eq!(r["ok"], json!(true), "the button never saw the click: {r}");
    assert_eq!(app.value("push_button"), json!(1));
    let after = real_cursor();
    assert!(cursor_before.distance(after) < 1.0, "real cursor moved: {cursor_before:?} -> {after:?}");
    let (_, _, active) = app.main_window();
    assert!(!active, "the app was activated by a background click");
    eprintln!("delivered via {:?}", input.sink().last_route());
}

#[test]
#[ignore = "posts real input to the fixture app; CU_LIVE_TESTS=1 and a running testapp required"]
fn live_background_typing_reaches_the_text_field() {
    let Some((mut app, input, seq)) = setup() else { return };
    let at = app.center_of("text_field");
    input.click(at, MouseButton::Left, 1, Modifiers::NONE).unwrap();
    assert_eq!(app.wait(seq, "focus", None)["ok"], json!(true), "text field did not take focus");
    let text = "hello wörld 👋";
    input.type_text(text).unwrap();
    let mut value = Value::Null;
    for _ in 0..30 {
        value = app.value("text_field");
        if value == json!(text) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(value, json!(text));
}

#[test]
#[ignore = "posts real input to the fixture app; CU_LIVE_TESTS=1 and a running testapp required"]
fn live_background_chord_and_release_all() {
    let Some((mut app, input, seq)) = setup() else { return };
    input.click(app.center_of("text_field"), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    input.type_text("abc").unwrap();
    input.key_chord(KeyChord::new(Key::Char('a'), Modifiers::CMD)).unwrap(); // select all
    input.key_chord(KeyChord::new(Key::Delete, Modifiers::NONE)).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(app.value("text_field"), json!(""));
    // A held modifier is released by release_all, and the app sees the release.
    input.key_down(Key::Shift, Modifiers::NONE).unwrap();
    let since = app.ok(json!({"cmd": "ping"}))["last_seq"].as_u64().unwrap();
    input.release_all().unwrap();
    let r = app.wait(since, "flags_changed", None);
    assert_eq!(r["ok"], json!(true), "{r}");
    assert!(r["event"]["mods"].get("shift").is_none(), "shift still down: {r}");
    let _ = seq;
}

#[test]
#[ignore = "posts real input to the fixture app; CU_LIVE_TESTS=1 and a running testapp required"]
fn live_background_click_outside_window_is_refused() {
    let Some((mut app, input, _)) = setup() else { return };
    let (_, frame, _) = app.main_window();
    let outside = Point::new(frame.right() + 50.0, frame.y + 10.0);
    let r = input.click(outside, MouseButton::Left, 1, Modifiers::NONE);
    assert!(matches!(r, Err(cu_core::Error::Blocked(_))), "{r:?}");
}

#[test]
#[ignore = "posts real input to the fixture app; CU_LIVE_TESTS=1 and a running testapp required"]
fn live_paste_strategy_fills_the_text_view() {
    // IfSilent: pastes (saving and restoring your clipboard) when reading the clipboard cannot
    // prompt, otherwise types. Either way the text must arrive intact.
    let Some((mut app, input, seq)) = setup() else { return };
    input.click(app.center_of("text_view"), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    assert_eq!(app.wait(seq, "focus", None)["ok"], json!(true));
    input.update_config(|c| {
        c.text.strategy =
            cu_input::TextStrategy::Paste(cu_input::PasteOptions { min_chars: 1, ..Default::default() })
    });
    let text = "line one\nline two — ünïcödé ✓";
    input.type_text(text).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(app.value("text_view"), json!(text));
}

#[cfg(feature = "skylight")]
#[test]
#[ignore = "posts real input through private SkyLight API; CU_LIVE_TESTS=1 and a running testapp required"]
fn live_skylight_route_click() {
    let Some((mut app, input, seq)) = setup() else { return };
    input.sink().set_pid_route(cu_input::PidRoute::SkyLight).unwrap();
    input.click(app.center_of("checkbox"), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    let r = app.wait(seq, "action", Some("checkbox"));
    assert_eq!(r["ok"], json!(true), "{r}");
    eprintln!("delivered via {:?}", input.sink().last_route());
}

#[test]
#[ignore = "moves the REAL cursor and clicks; needs the fixture window visible and unobstructed"]
fn live_hid_click_foreground() {
    if !live() {
        return;
    }
    let Some(mut app) = App::connect() else { return };
    let seq = app.reset();
    let input = SystemInput::new().unwrap();
    input.click(app.center_of("push_button"), MouseButton::Left, 1, Modifiers::NONE).unwrap();
    assert_eq!(app.wait(seq, "action", Some("push_button"))["ok"], json!(true));
}
