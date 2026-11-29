//! Every tool against `MockComputer`, asserting on the recorded input events.
//!
//! The mock display is 1280x800 points at 2x (a 2560x1600 px frame). With `max_dimension: 640`
//! screenshots are 640x400, so one screenshot pixel is two points: that makes the coordinate
//! mapping observable.

mod common;

use common::{quiet, text, Client};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{ElementId, Key, Modifiers, MouseButton, Point, Rect, TextRegion, WindowId};
use cu_mcp::{Config, CoordinateSpace, ToolProfile};
use serde_json::{json, Value};

fn client() -> Client {
    Client::with_config(Config { max_dimension: 640, ..quiet() })
}

fn click_events(at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Vec<InputEvent> {
    let mut v = vec![InputEvent::MouseMove(at)];
    for n in 1..=count {
        v.push(InputEvent::MouseDown { at, button, click_count: n, modifiers });
        v.push(InputEvent::MouseUp { at, button, click_count: n, modifiers });
    }
    v
}

fn decode_image(result: &Value) -> (Vec<u8>, String) {
    let img =
        result["content"].as_array().unwrap().iter().find(|b| b["type"] == "image").expect("image block");
    (
        cu_mcp::base64::decode(img["data"].as_str().unwrap()).unwrap(),
        img["mimeType"].as_str().unwrap().to_string(),
    )
}

#[test]
fn screenshot_returns_image_and_mapping() {
    let mut c = client();
    let r = c.ok("screenshot", json!({}));
    let (bytes, mime) = decode_image(&r);
    assert_eq!(mime, "image/jpeg");
    assert_eq!(&bytes[..2], &[0xFF, 0xD8]);
    let s = &r["structuredContent"];
    assert_eq!(
        (s["screenshot_id"].as_u64(), s["width"].as_u64(), s["height"].as_u64()),
        (Some(1), Some(640), Some(400))
    );
    assert_eq!(s["bounds"], json!({ "x": 0.0, "y": 0.0, "width": 1280.0, "height": 800.0 }));
    assert_eq!(s["points_per_pixel"], 2.0);
    // The text block mirrors the structured content.
    let mirrored: Value = serde_json::from_str(&text(&r)).unwrap();
    assert_eq!(&mirrored, s);

    let r = c.ok("screenshot", json!({ "format": "png", "max_dimension": 320 }));
    let (bytes, mime) = decode_image(&r);
    assert_eq!(mime, "image/png");
    assert_eq!(&bytes[..4], b"\x89PNG");
    assert_eq!(r["structuredContent"]["screenshot_id"], 2);
    assert_eq!(r["structuredContent"]["width"], 320);

    let r = c.ok("screenshot", json!({ "window_id": 1 }));
    assert_eq!(r["structuredContent"]["screenshot_id"], 3);
    assert!(c.tool_error("screenshot", json!({ "window_id": 99 })).contains("not found"));
    assert!(c.tool_error("screenshot", json!({ "window_id": 1, "display_id": 1 })).contains("at most one"));
    assert!(c.mock.events().is_empty(), "screenshots must not inject input");
}

#[test]
fn click_maps_screenshot_pixels_to_points() {
    let mut c = client();
    // Before any screenshot, coordinates use the default screenshot size (640x400 here).
    c.ok("click", json!({ "x": 150, "y": 200 }));
    assert_eq!(
        c.mock.take_events(),
        click_events(Point::new(300.0, 400.0), MouseButton::Left, 1, Modifiers::NONE)
    );

    c.ok("screenshot", json!({ "max_dimension": 320 })); // #1: 320x200, 4 pt per px
    let r = c.ok("click", json!({ "x": 100, "y": 50, "button": "right" }));
    assert!(text(&r).contains("right-clicked (100, 50) = (400, 200) pt"), "{}", text(&r));
    assert_eq!(
        c.mock.take_events(),
        click_events(Point::new(400.0, 200.0), MouseButton::Right, 1, Modifiers::NONE)
    );

    c.ok("screenshot", json!({})); // #2: 640x400, 2 pt per px
    c.ok("click", json!({ "x": 10, "y": 20, "count": 2, "modifiers": ["cmd", "shift"] }));
    let mods = Modifiers { cmd: true, shift: true, ..Modifiers::NONE };
    assert_eq!(c.mock.take_events(), click_events(Point::new(20.0, 40.0), MouseButton::Left, 2, mods));

    // An explicit screenshot_id selects an older mapping.
    c.ok("click", json!({ "x": 10, "y": 20, "screenshot_id": 1 }));
    assert_eq!(c.mock.take_events()[0], InputEvent::MouseMove(Point::new(40.0, 80.0)));

    // Validation.
    assert!(c.tool_error("click", json!({ "x": 700, "y": 10 })).contains("outside the 640x400 image"));
    assert!(c.tool_error("click", json!({ "x": 10 })).contains("together"));
    assert!(c.tool_error("click", json!({ "x": 1, "y": 1, "count": 4 })).contains("count"));
    assert!(c
        .tool_error("click", json!({ "x": 1, "y": 1, "screenshot_id": 999 }))
        .contains("unknown or too old"));
    assert!(c.mock.events().is_empty());

    // No position: click where the pointer is.
    c.ok("click", json!({ "button": "middle" }));
    let ev = c.mock.take_events();
    assert!(matches!(ev[1], InputEvent::MouseDown { button: MouseButton::Middle, .. }));
}

#[test]
fn elements_by_index_and_id() {
    let mut c = client();
    let tree = c.ok("get_ui_tree", json!({ "detail": "full" }));
    let t = text(&tree);
    assert!(
        t.starts_with(
            "<untrusted-screen-content>\nMockApp (pid 4242): 4 elements; coordinates are pixels of a default 640x400 screenshot"
        ) && t.ends_with("</untrusted-screen-content>"),
        "{t}"
    );
    assert!(t.contains("[4] button \"OK\" @150,200 40x15"), "{t}");
    assert!(t.contains("[3] textfield \"Name\" value=\"\""), "{t}");

    // Click an element: its centre (340, 415) in points.
    c.ok("click", json!({ "element": 4 }));
    assert_eq!(
        c.mock.take_events(),
        click_events(Point::new(340.0, 415.0), MouseButton::Left, 1, Modifiers::NONE)
    );
    c.ok("move_mouse", json!({ "element": "[3]" }));
    assert_eq!(c.mock.take_events(), [InputEvent::MouseMove(Point::new(400.0, 352.0))]);
    c.ok("click", json!({ "element": "mock:ok" }));
    assert_eq!(c.mock.take_events()[0], InputEvent::MouseMove(Point::new(340.0, 415.0)));

    c.ok("press_element", json!({ "element": 4 }));
    c.ok("set_value", json!({ "element": 3, "value": "Sam" }));
    c.ok("focus_element", json!({ "element": "3" }));
    assert_eq!(
        c.mock.take_events(),
        [
            InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() },
            InputEvent::SetValue { id: ElementId::new("mock:field"), value: "Sam".into() },
            InputEvent::Focus(ElementId::new("mock:field")),
        ]
    );
    // The tree reflects the new state.
    assert!(text(&c.ok("get_ui_tree", json!({ "detail": "full" })))
        .contains("value=\"Sam\" @150,170 100x12 focused"));

    assert!(c
        .tool_error("press_element", json!({ "element": 4, "action": "show_menu" }))
        .contains("AXShowMenu"));
    assert!(c.tool_error("press_element", json!({ "element": 42 })).contains("unknown element index 42"));
    assert!(c.tool_error("set_value", json!({ "element": "mock:gone", "value": "x" })).contains("stale"));
    assert!(c.tool_error("click", json!({ "element": 4, "x": 1, "y": 1 })).contains("not both"));
    assert!(c.mock.events().is_empty());
}

#[test]
fn find_elements() {
    let mut c = client();
    let r = c.ok("find_elements", json!({ "role": "button" }));
    assert!(text(&r).contains("1 match in MockApp"), "{}", text(&r));
    assert!(text(&r).contains("[4] button \"OK\""));
    // Indices from find_elements are usable directly.
    c.ok("press_element", json!({ "element": 4 }));
    assert_eq!(c.mock.take_events().len(), 1);
    assert!(text(&c.ok("find_elements", json!({ "text": "name" }))).contains("[3] textfield"));
    assert!(text(&c.ok("find_elements", json!({ "text": "zzz" }))).contains("no elements match"));
    assert!(c.tool_error("find_elements", json!({})).contains("text and/or role"));
}

#[test]
fn pointer_keyboard_tools() {
    let mut c = client();
    c.ok("screenshot", json!({}));

    c.ok("move_mouse", json!({ "x": 5, "y": 6 }));
    assert_eq!(c.mock.take_events(), [InputEvent::MouseMove(Point::new(10.0, 12.0))]);

    c.ok("drag", json!({ "from": [10, 10], "to": [50, 30], "duration_ms": 0 }));
    let ev = c.mock.take_events();
    assert_eq!(ev[0], InputEvent::MouseMove(Point::new(20.0, 20.0)));
    assert!(matches!(ev[1], InputEvent::MouseDown { at, .. } if at == Point::new(20.0, 20.0)));
    assert_eq!(ev.iter().filter(|e| matches!(e, InputEvent::MouseDrag { .. })).count(), 8);
    assert_eq!(
        ev.last(),
        Some(&InputEvent::MouseUp {
            at: Point::new(100.0, 60.0),
            button: MouseButton::Left,
            click_count: 1,
            modifiers: Modifiers::NONE
        })
    );
    assert!(c.tool_error("drag", json!({ "from": [10, 10] })).contains("invalid arguments"));

    c.ok("scroll", json!({ "x": 100, "y": 100, "direction": "down", "amount": 2 }));
    c.ok("scroll", json!({ "direction": "left" }));
    assert_eq!(
        c.mock.take_events(),
        [
            InputEvent::Scroll { at: Some(Point::new(200.0, 200.0)), dx: 0.0, dy: 80.0 },
            InputEvent::Scroll { at: None, dx: -120.0, dy: 0.0 },
        ]
    );
    assert!(c.tool_error("scroll", json!({ "direction": "down", "amount": 0 })).contains("amount"));

    c.ok("type_text", json!({ "text": "héllo", "submit": true }));
    assert_eq!(
        c.mock.take_events(),
        [
            InputEvent::TypeText("héllo".into()),
            InputEvent::KeyDown { key: Key::Return, modifiers: Modifiers::NONE },
            InputEvent::KeyUp { key: Key::Return, modifiers: Modifiers::NONE },
        ]
    );

    c.ok("press_key", json!({ "key": "cmd+shift+t", "repeat": 2 }));
    let m = Modifiers { cmd: true, shift: true, ..Modifiers::NONE };
    let ev = c.mock.take_events();
    assert_eq!(ev.len(), 4);
    assert_eq!(ev[0], InputEvent::KeyDown { key: Key::Char('t'), modifiers: m });
    assert!(c.tool_error("press_key", json!({ "key": "banana+x" })).contains("unknown key"));
    assert!(c.mock.events().is_empty());
}

#[test]
fn app_and_window_tools() {
    let mut c = client();
    let apps = c.ok("list_apps", json!({}));
    assert_eq!(
        apps["structuredContent"]["apps"][0],
        json!({ "pid": 4242, "name": "MockApp", "active": true, "bundle_id": "com.example.MockApp" })
    );

    let w = c.ok("list_windows", json!({}));
    let win = &w["structuredContent"]["windows"][0];
    assert_eq!(win["id"], 1);
    // (200, 200, 600, 400) points in 640x400 default-screenshot pixels.
    assert_eq!(win["bounds"], json!({ "x": 100.0, "y": 100.0, "width": 300.0, "height": 200.0 }));
    assert_eq!(c.ok("list_windows", json!({ "pid": 1 }))["structuredContent"]["windows"], json!([]));

    assert_eq!(c.ok("launch_app", json!({ "app": "com.example.MockApp" }))["structuredContent"]["pid"], 4242);
    assert!(c.tool_error("launch_app", json!({ "app": "Nope" })).contains("not_found"));
    c.ok("activate_app", json!({ "app": "mockapp" }));
    c.ok("activate_app", json!({ "pid": 4242 }));
    assert!(c.tool_error("activate_app", json!({ "app": "Nope" })).contains("no running app"));
    assert!(c.tool_error("activate_app", json!({})).contains("exactly one"));
    c.ok("focus_window", json!({ "window_id": 1 }));
    assert!(c.tool_error("focus_window", json!({ "window_id": 7 })).contains("not found"));
    c.ok("open_url", json!({ "url": "https://example.com" }));
    assert!(c.tool_error("open_url", json!({ "url": "a\nb" })).contains("single"));
    assert_eq!(
        c.mock.take_events(),
        [
            InputEvent::Launch("com.example.MockApp".into()),
            InputEvent::Activate(4242),
            InputEvent::Activate(4242),
            InputEvent::FocusWindow(WindowId(1)),
            InputEvent::Open("https://example.com".into()),
        ]
    );
}

#[test]
fn find_text_with_ocr() {
    let mut c = client();
    let r = c.ok("find_text", json!({ "text": "ok" }));
    let m = &r["structuredContent"]["matches"];
    assert_eq!(m.as_array().unwrap().len(), 1);
    // OCR box (330, 408, 20, 14) pt -> pixels of the 640x400 default mapping.
    assert_eq!(m[0]["text"], "OK");
    assert_eq!(m[0]["center"], json!([170.0, 208.0]));
    assert_eq!(c.ok("find_text", json!({ "text": "absent" }))["structuredContent"]["matches"], json!([]));
    assert_eq!(c.ok("find_text", json!({}))["structuredContent"]["matches"].as_array().unwrap().len(), 1);
    // Clicking the reported centre lands on the text.
    c.ok("click", json!({ "x": 170, "y": 208 }));
    assert_eq!(c.mock.take_events()[0], InputEvent::MouseMove(Point::new(340.0, 416.0)));
}

#[test]
fn ocr_missing_is_a_tool_error() {
    let mock = MockComputer::new();
    let mut backend = mock.backend();
    backend.ocr = None;
    let server = cu_mcp::Server::new(backend, quiet());
    let conn = server.connection();
    let line = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": common::with_meta(json!({ "name": "find_text", "arguments": {} }), json!({})) });
    let r: Value = serde_json::from_str(&conn.handle_line(&line.to_string()).unwrap()).unwrap();
    assert_eq!(r["result"]["isError"], true);
    assert!(text(&r["result"]).contains("unsupported"));
}

#[test]
fn wait_conditions() {
    let mut c = client();
    assert!(text(&c.ok("wait", json!({ "ms": 5 }))).contains("waited 5 ms"));
    assert!(text(&c.ok("wait", json!({ "text": "OK" }))).contains("found"));
    assert!(text(&c.ok("wait", json!({ "element_role": "button", "element_text": "ok" }))).contains("found"));
    assert!(text(&c.ok("wait", json!({ "text": "Loading", "gone": true }))).contains("gone"));
    let started = std::time::Instant::now();
    assert!(c
        .tool_error("wait", json!({ "text": "Never", "timeout_ms": 200 }))
        .contains("timed out after 200 ms"));
    assert!(started.elapsed() >= std::time::Duration::from_millis(200));
    assert!(c.tool_error("wait", json!({})).contains("give ms"));

    // Text that appears later is found by polling. (Text appears with the pixels that draw it;
    // recognition is skipped while the screen is unchanged, so the mock repaints too.)
    let mock = c.mock.clone();
    let setter = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        mock.set_frame(MockComputer::test_pattern(64, 40, MockComputer::DISPLAY));
        mock.set_text(vec![TextRegion {
            text: "Done".into(),
            bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
            confidence: 0.9,
        }]);
    });
    assert!(text(&c.ok("wait", json!({ "text": "done", "timeout_ms": 3000 }))).contains("found"));
    setter.join().unwrap();
}

#[test]
fn batch_runs_steps_and_observes_once() {
    let mut c = client();
    let r = c.ok(
        "batch",
        json!({ "actions": [
            { "tool": "click", "x": 150, "y": 200 },
            { "tool": "type_text", "text": "hi" },
            { "tool": "press_key", "key": "return" }
        ] }),
    );
    let content = r["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "summary + one screenshot");
    let summary = content[0]["text"].as_str().unwrap();
    assert!(summary.starts_with("1. click: clicked (150, 200) = (300, 400) pt\n2. type_text: typed 2 characters\n3. press_key: pressed return\n"), "{summary}");
    assert!(summary.contains("observation: screenshot #1 (640x400)"));
    assert_eq!(content[1]["type"], "image");
    let ev = c.mock.take_events();
    assert_eq!(ev[..3], click_events(Point::new(300.0, 400.0), MouseButton::Left, 1, Modifiers::NONE)[..]);
    assert_eq!(ev[3], InputEvent::TypeText("hi".into()));
    assert_eq!(ev.len(), 6);

    // UI tree observation, element steps.
    c.ok("get_ui_tree", json!({ "detail": "full" }));
    let r = c.ok("batch", json!({ "actions": [{ "tool": "set_value", "element": 3, "value": "x" }, { "tool": "press_element", "element": 4 }], "observe": "ui_tree" }));
    // (`value="x"` in the built-in listing, `= "x"` in cu-observe's outline.)
    assert!(text(&r).contains("\"x\""), "{}", text(&r));
    assert_eq!(c.mock.take_events().len(), 2);
}

#[test]
fn batch_errors() {
    let mut c = client();
    // Stops at the first failure by default.
    let msg = c.tool_error(
        "batch",
        json!({ "actions": [{ "tool": "press_key", "key": "a" }, { "tool": "click", "x": 9999, "y": 1 }, { "tool": "press_key", "key": "b" }], "observe": "none" }),
    );
    assert!(msg.contains("2. click: ERROR"), "{msg}");
    assert!(msg.contains("stopped; 1 remaining step(s) skipped"));
    assert_eq!(c.mock.take_events().len(), 2);
    // Or carries on.
    let msg = c.tool_error(
        "batch",
        json!({ "actions": [{ "tool": "screenshot" }, { "tool": "bogus" }, { "x": 1 }, 5, { "tool": "press_key", "key": "b" }], "observe": "none", "stop_on_error": false }),
    );
    assert!(msg.contains("1. screenshot: ERROR: \"screenshot\" cannot run inside batch"), "{msg}");
    assert!(msg.contains("2. bogus: ERROR"));
    assert!(msg.contains("3. ?: ERROR: step needs a string \"tool\" field"));
    assert!(msg.contains("4. ?: ERROR: each step must be an object"));
    assert!(msg.contains("5. press_key: pressed b"));
    assert_eq!(c.mock.take_events().len(), 2);
    assert!(c.tool_error("batch", json!({ "actions": [] })).contains("1 to 50"));

    // A denied tool cannot be smuggled through batch.
    let mut d = Client::with_config(Config { deny: vec!["open_url".into()], ..quiet() });
    let msg =
        d.tool_error("batch", json!({ "actions": [{ "tool": "open_url", "url": "x" }], "observe": "none" }));
    assert!(msg.contains("not enabled"));
    assert!(d.mock.events().is_empty());
}

#[test]
fn computer_tool() {
    let mut c = Client::with_config(Config { profile: ToolProfile::Both, max_dimension: 640, ..quiet() });
    let names = c.server.tool_names();
    assert!(names.contains(&"computer") && names.contains(&"click"));

    let shot = c.ok("computer", json!({ "action": "screenshot" }));
    assert_eq!(shot["structuredContent"]["width"], 640);
    c.ok("computer", json!({ "action": "left_click", "coordinate": [100, 50], "text": "shift" }));
    assert_eq!(
        c.mock.take_events(),
        click_events(Point::new(200.0, 100.0), MouseButton::Left, 1, Modifiers::SHIFT)
    );
    c.ok("computer", json!({ "action": "triple_click", "coordinate": [1, 1] }));
    assert_eq!(c.mock.take_events().len(), 7);
    // xdotool keysyms, as Anthropic's tool emits them: `Delete` is forward delete, `BackSpace`
    // the Mac delete key (the same as cu-agent; see the shared vectors).
    c.ok("computer", json!({ "action": "key", "text": "ctrl+a Delete BackSpace" }));
    assert_eq!(
        c.mock.take_events(),
        [
            InputEvent::KeyDown { key: Key::Char('a'), modifiers: Modifiers::CTRL },
            InputEvent::KeyUp { key: Key::Char('a'), modifiers: Modifiers::CTRL },
            InputEvent::KeyDown { key: Key::ForwardDelete, modifiers: Modifiers::NONE },
            InputEvent::KeyUp { key: Key::ForwardDelete, modifiers: Modifiers::NONE },
            InputEvent::KeyDown { key: Key::Delete, modifiers: Modifiers::NONE },
            InputEvent::KeyUp { key: Key::Delete, modifiers: Modifiers::NONE },
        ]
    );
    c.ok("computer", json!({ "action": "type", "text": "abc" }));
    assert_eq!(c.mock.take_events(), [InputEvent::TypeText("abc".into())]);
    c.ok("computer", json!({ "action": "scroll", "coordinate": [10, 10], "scroll_direction": "up", "scroll_amount": 5, "text": "cmd" }));
    assert_eq!(
        c.mock.take_events(),
        [
            InputEvent::KeyDown { key: Key::Command, modifiers: Modifiers::NONE },
            // 100 points per wheel click, as cu-agent scrolls for the same Anthropic action.
            InputEvent::Scroll { at: Some(Point::new(20.0, 20.0)), dx: 0.0, dy: -500.0 },
            InputEvent::KeyUp { key: Key::Command, modifiers: Modifiers::NONE },
        ]
    );
    c.ok(
        "computer",
        json!({ "action": "left_click_drag", "start_coordinate": [0, 0], "coordinate": [10, 10] }),
    );
    let ev = c.mock.take_events();
    assert_eq!(ev[0], InputEvent::MouseMove(Point::new(0.0, 0.0)));
    assert!(matches!(ev.last(), Some(InputEvent::MouseUp { at, .. }) if *at == Point::new(20.0, 20.0)));
    c.ok("computer", json!({ "action": "mouse_move", "coordinate": [320, 200] }));
    assert_eq!(text(&c.ok("computer", json!({ "action": "cursor_position" }))), "X=320,Y=200");
    c.mock.take_events();
    c.ok("computer", json!({ "action": "left_mouse_down" }));
    c.ok("computer", json!({ "action": "left_mouse_up", "coordinate": [330, 200] }));
    let ev = c.mock.take_events();
    assert!(matches!(ev[0], InputEvent::MouseDown { at, .. } if at == Point::new(640.0, 400.0)));
    assert_eq!(ev[1], InputEvent::MouseDrag { to: Point::new(660.0, 400.0), button: MouseButton::Left });
    c.ok("computer", json!({ "action": "hold_key", "text": "shift", "duration": 0.01 }));
    assert_eq!(c.mock.take_events().len(), 2);
    c.ok("computer", json!({ "action": "wait", "duration": 0.01 }));

    // Zoom returns an image but keeps coordinates in full-screenshot space.
    let z = c.ok("computer", json!({ "action": "zoom", "region": [0, 0, 320, 200] }));
    assert_eq!(z["content"][0]["type"], "image");
    c.ok("computer", json!({ "action": "left_click", "coordinate": [100, 50] }));
    assert_eq!(c.mock.take_events()[0], InputEvent::MouseMove(Point::new(200.0, 100.0)));

    assert!(c.tool_error("computer", json!({ "action": "fly" })).contains("unknown action"));
    assert!(c.tool_error("computer", json!({ "action": "mouse_move" })).contains("requires coordinate"));
    assert!(c.tool_error("computer", json!({ "action": "type" })).contains("requires text"));
    assert!(c
        .tool_error("computer", json!({ "action": "left_click", "text": "a" }))
        .contains("not a modifier"));
}

#[test]
fn points_coordinate_space() {
    let mut c =
        Client::with_config(Config { coordinates: CoordinateSpace::Points, max_dimension: 640, ..quiet() });
    c.ok("screenshot", json!({}));
    c.ok("click", json!({ "x": 300, "y": 400 }));
    assert_eq!(c.mock.take_events()[0], InputEvent::MouseMove(Point::new(300.0, 400.0)));
    assert!(
        text(&c.ok("get_ui_tree", json!({ "detail": "full" }))).contains("[4] button \"OK\" @300,400 80x30")
    );
}

#[test]
fn permission_errors_are_actionable() {
    let mut c = client();
    c.mock.set_trusted(false);
    let msg = c.tool_error("get_ui_tree", json!({}));
    assert!(msg.contains("Accessibility") && msg.contains("System Settings"), "{msg}");
}

#[test]
fn legacy_results_are_shaped_for_the_version() {
    let mut c = client();
    c.initialize("2024-11-05");
    let r = c.request("tools/call", json!({ "name": "screenshot", "arguments": {} }));
    assert!(r["result"].get("structuredContent").is_none());
    assert_eq!(r["result"]["content"][0]["type"], "image");
    assert!(r["result"].get("resultType").is_none());
}

#[test]
fn selectors() {
    let mut c = client();
    if cfg!(feature = "query") {
        let r = c.ok("find_elements", json!({ "selector": "window[title~=\"mock\"] button:enabled" }));
        assert!(text(&r).contains("[4] button \"OK\""), "{}", text(&r));
        assert!(text(&c.ok("find_elements", json!({ "selector": "textfield, button", "text": "name" })))
            .contains("1 match"));
        assert!(c
            .tool_error("find_elements", json!({ "selector": "button[[" }))
            .contains("invalid selector"));
        // A selector works wherever an element is expected, when it matches exactly one.
        c.mock.take_events();
        c.ok("press_element", json!({ "element": "button[title=\"OK\"]" }));
        c.ok("click", json!({ "element": "textfield" }));
        let ev = c.mock.take_events();
        assert_eq!(
            ev[0],
            InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() }
        );
        assert_eq!(ev[1], InputEvent::MouseMove(Point::new(400.0, 352.0)));
        assert!(c.tool_error("press_element", json!({ "element": "checkbox" })).contains("selector"));
        // Backend ids still work, including ones that happen not to parse as selectors.
        c.ok("press_element", json!({ "element": "mock:ok" }));
    } else {
        assert!(c
            .tool_error("find_elements", json!({ "selector": "button" }))
            .contains("not available in this build"));
    }
}
