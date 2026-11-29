//! Coordinate mapping at display edges, on secondary displays with negative origins and for
//! zoom regions; scroll unit conversion per provider; Gemini legacy function aliases; and the
//! macOS shortcut table applied to real tool calls.

mod common;

use common::*;
use cu_agent::anthropic::ToolUse;
use cu_agent::gemini::{FunctionCall, LEGACY_FUNCTIONS};
use cu_agent::openai::ComputerCall;
use cu_agent::{ExecutorConfig, ImageSize, KeyOptions, ScalePolicy, ToolCall};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Key, Modifiers, MouseButton, Point, Rect};
use serde_json::{json, Value};

fn member(name: &str, input: Value) -> ToolUse {
    serde_json::from_value(
        json!({"type": "tool_use", "id": "t", "name": name, "toolset_name": "computer", "input": input}),
    )
    .unwrap()
}

fn gemini(name: &str, arguments: Value) -> FunctionCall {
    serde_json::from_value(json!({"type": "function_call", "id": "g", "name": name, "arguments": arguments}))
        .unwrap()
}

fn first_move(events: &[InputEvent]) -> Point {
    events
        .iter()
        .find_map(|e| match e {
            InputEvent::MouseMove(p) => Some(*p),
            _ => None,
        })
        .expect("a mouse move")
}

#[test]
fn edges_of_the_screenshot_map_inside_the_display() {
    let (mock, mut executor, _) = rig(quiet_config());
    // The far edge (x == width) is tolerated and pulled into the last pixel.
    for (x, y, expected) in [
        (0.0, 0.0, Point::new(0.5, 0.5)),
        (1279.0, 799.0, Point::new(1279.5, 799.5)),
        (1280.0, 800.0, Point::new(1279.5, 799.5)),
        (639.5, 399.25, Point::new(639.5, 399.25)),
    ] {
        assert!(!executor.execute_anthropic(&member("mouse_move", json!({"coordinate": [x, y]}))).is_error());
        let p = first_move(&mock.take_events());
        assert_eq!(p, expected, "({x}, {y})");
        assert!(MockComputer::DISPLAY.contains(p));
    }
    // Beyond the edge or negative is the model's mistake, reported back, never clamped silently.
    for bad in [json!([1281, 10]), json!([-1, 10]), json!([10, 801])] {
        let out = executor.execute_anthropic(&member("left_click", json!({"coordinate": bad})));
        assert!(out.is_error(), "{bad}");
    }
    assert!(mock.events().is_empty());
}

#[test]
fn negative_origin_retina_display_zoom_and_grid() {
    // A 1440x900-point display above and left of the main one, captured at 2x.
    let bounds = Rect::new(-1440.0, -900.0, 1440.0, 900.0);
    let config = ExecutorConfig { screenshot_after_actions: false, ..quiet_config() }
        .on_display(cu_core::DisplayId(1));
    let (mock, mut executor, _) = rig(config);
    mock.set_frame(MockComputer::test_pattern(2880, 1800, bounds));
    let shot = executor.observe().unwrap();
    // Sent at point size; one model pixel is one point.
    assert_eq!(shot.image.size, ImageSize::new(1440, 900));
    executor.execute_anthropic(&member("left_click", json!({"coordinate": [0, 0]})));
    assert_eq!(first_move(&mock.take_events()), Point::new(-1439.5, -899.5));
    executor.execute_anthropic(&member("left_click", json!({"coordinate": [1439, 899]})));
    assert_eq!(first_move(&mock.take_events()), Point::new(-0.5, -0.5));

    // Zoom on a region touching the display's right edge: native resolution, clamped to it.
    let zoom = executor.execute_anthropic(&member("zoom", json!({"region": [1340, 800, 1440, 900]})));
    assert!(!zoom.is_error());
    let content = zoom.to_json()["content"].clone();
    assert_eq!(content[0]["type"], "image");
    // 100x100 points is 200x200 native pixels: returned at full resolution.
    let png = base64_png_size(content[0]["source"]["data"].as_str().unwrap());
    assert_eq!(png, (200, 200));
    // After a zoom the model still speaks full-screenshot pixels.
    executor.execute_anthropic(&member("left_click", json!({"coordinate": [1390, 850]})));
    assert_eq!(first_move(&mock.take_events()), Point::new(-49.5, -49.5));

    // Gemini's 0-999 grid covers the same display.
    let out = executor.execute(&ToolCall::Gemini(gemini("click", json!({"x": 999, "y": 0}))), false);
    assert!(!out.is_error());
    let p = first_move(&mock.take_events());
    assert!(bounds.contains(p) && p.x > -2.0 && p.y < -898.0, "{p:?}");
}

/// Width and height of an image written by the tests' header-only encoder (PNG signature,
/// then width and height as big-endian u32).
fn base64_png_size(data: &str) -> (u32, u32) {
    let value = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' => 62,
            _ => 63,
        }
    };
    let mut bytes = Vec::new();
    for quad in data.as_bytes().chunks(4) {
        let pad = quad.iter().filter(|c| **c == b'=').count();
        let n = quad.iter().filter(|c| **c != b'=').fold(0u32, |acc, c| acc << 6 | value(*c)) << (6 * pad);
        bytes.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
    }
    (
        u32::from_be_bytes(bytes[8..12].try_into().unwrap()),
        u32::from_be_bytes(bytes[12..16].try_into().unwrap()),
    )
}

#[test]
fn scroll_units_per_provider() {
    let (mock, mut executor, _) = rig(quiet_config());
    // Anthropic: wheel clicks x 100 points.
    executor.execute_anthropic(&member(
        "scroll",
        json!({"coordinate": [100, 100], "scroll_direction": "up", "scroll_amount": 3}),
    ));
    assert_eq!(mock.take_events(), [InputEvent::Scroll { at: Some(px(100, 100)), dx: 0.0, dy: -300.0 }]);
    // OpenAI: screenshot pixels (here one pixel is one point).
    let call: ComputerCall =
        serde_json::from_value(json!({"type": "computer_call", "call_id": "c", "pending_safety_checks": [],
        "actions": [{"type": "scroll", "x": 10, "y": 10, "scroll_x": -40, "scroll_y": 0}]}))
        .unwrap();
    executor.execute_openai(&call, false);
    assert_eq!(mock.take_events(), [InputEvent::Scroll { at: Some(px(10, 10)), dx: -40.0, dy: 0.0 }]);
    // Gemini: magnitude in grid units along the axis, as Google's reference implementation
    // denormalizes it (300 of 1000 on an 800-point-high display = 240 points).
    executor.execute(
        &ToolCall::Gemini(gemini("scroll", json!({"x": 500, "y": 500, "direction": "down"}))),
        false,
    );
    let scroll = mock.take_events().into_iter().find(|e| matches!(e, InputEvent::Scroll { .. })).unwrap();
    assert!(matches!(scroll, InputEvent::Scroll { dx, dy, .. } if dx == 0.0 && (dy - 240.0).abs() < 1e-9));
    // The reference implementation's `magnitude` spelling is accepted too.
    executor.execute(
        &ToolCall::Gemini(gemini(
            "scroll",
            json!({"x": 500, "y": 500, "direction": "right", "magnitude": 500}),
        )),
        false,
    );
    let scroll = mock.take_events().into_iter().find(|e| matches!(e, InputEvent::Scroll { .. })).unwrap();
    assert!(matches!(scroll, InputEvent::Scroll { dx, dy, .. } if dy == 0.0 && (dx - 640.0).abs() < 1e-9));
}

#[test]
fn gemini_legacy_function_aliases() {
    let (mock, mut executor, _) = rig(ExecutorConfig { policy: ScalePolicy::gemini(), ..quiet_config() });
    let g = |x: f64, y: f64| Point::new((x + 0.5) * 1.28, (y + 0.5) * 0.8);
    let run = |executor: &mut cu_agent::Executor, name: &str, args: Value| {
        let call = gemini(name, args);
        assert!(call.is_predefined(), "{name}");
        let out = executor.execute_gemini(&call, false);
        assert!(!out.is_error(), "{name}: {:?}", out.error);
    };
    for name in LEGACY_FUNCTIONS {
        assert!(gemini(name, json!({})).is_predefined());
    }
    run(&mut executor, "click_at", json!({"x": 100, "y": 200}));
    assert_eq!(mock.take_events(), click(g(100.0, 200.0), MouseButton::Left, 1, Modifiers::NONE));
    run(&mut executor, "hover_at", json!({"x": 10, "y": 20}));
    assert_eq!(mock.take_events(), [InputEvent::MouseMove(g(10.0, 20.0))]);
    run(&mut executor, "type_text_at", json!({"x": 1, "y": 2, "text": "hi", "press_enter": true}));
    assert_eq!(
        mock.take_events(),
        [
            click(g(1.0, 2.0), MouseButton::Left, 1, Modifiers::NONE),
            key(Key::Char('a'), Modifiers::CMD),
            key(Key::Delete, Modifiers::NONE),
            vec![InputEvent::TypeText("hi".into())],
            key(Key::Return, Modifiers::NONE),
        ]
        .concat()
    );
    run(&mut executor, "type_text_at", json!({"x": 1, "y": 2, "text": "x", "clear_before_typing": false}));
    assert_eq!(mock.take_events().len(), 4, "click (3 events) + type");
    run(&mut executor, "key_combination", json!({"keys": "Control+A"}));
    assert_eq!(mock.take_events(), key(Key::Char('a'), Modifiers::CTRL));
    run(&mut executor, "scroll_document", json!({"direction": "down"}));
    assert_eq!(mock.take_events(), key(Key::PageDown, Modifiers::NONE));
    run(&mut executor, "drag_and_drop", json!({"x": 0, "y": 0, "destination_x": 999, "destination_y": 999}));
    assert_eq!(mock.take_events(), drag(&[g(0.0, 0.0), g(999.0, 999.0)]));
    run(&mut executor, "search", json!({}));
    assert_eq!(mock.take_events(), [InputEvent::Open(cu_agent::gemini::SEARCH_URL.into())]);
    run(&mut executor, "open_web_browser", json!({}));
    assert!(mock.take_events().is_empty());
}

#[test]
fn mac_shortcuts_apply_to_every_provider() {
    let config = ExecutorConfig {
        keys: KeyOptions { mac_shortcuts: true, ..KeyOptions::default() },
        ..quiet_config()
    };
    let (mock, mut executor, _) = rig(config);
    executor.execute_anthropic(&member("key", json!({"text": "ctrl+c"})));
    assert_eq!(mock.take_events(), key(Key::Char('c'), Modifiers::CMD));
    executor.execute_anthropic(&member("key", json!({"text": "ctrl+shift+Left"})));
    assert_eq!(mock.take_events(), key(Key::Left, Modifiers { shift: true, alt: true, ..Modifiers::NONE }));
    // A Windows-style ctrl+click multi-selects (cmd+click) instead of opening a context menu.
    executor.execute_anthropic(&member("left_click", json!({"coordinate": [5, 5], "text": "ctrl"})));
    assert_eq!(mock.take_events(), click(px(5, 5), MouseButton::Left, 1, Modifiers::CMD));
    let call: ComputerCall =
        serde_json::from_value(json!({"type": "computer_call", "call_id": "c", "pending_safety_checks": [],
        "actions": [{"type": "keypress", "keys": ["CTRL", "Y"]}]}))
        .unwrap();
    executor.execute_openai(&call, false);
    assert_eq!(mock.take_events(), key(Key::Char('z'), Modifiers { shift: true, ..Modifiers::CMD }));
    executor.execute_gemini(&gemini("hotkey", json!({"keys": ["control", "home"]})), false);
    assert_eq!(mock.take_events(), key(Key::Up, Modifiers::CMD));
    // Keys held across calls map Control to Command.
    executor.execute_gemini(&gemini("key_down", json!({"key": "Control"})), false);
    assert_eq!(mock.take_events(), [InputEvent::KeyDown { key: Key::Command, modifiers: Modifiers::NONE }]);
    executor.release_held().unwrap();
    assert_eq!(mock.take_events(), [InputEvent::KeyUp { key: Key::Command, modifiers: Modifiers::NONE }]);
}
