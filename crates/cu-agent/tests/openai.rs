//! Fixture-driven tests for every OpenAI computer action: parse, translate, execute over the
//! mock, and check the `computer_call_output` shape.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::*;
use cu_agent::openai::{ComputerAction, ComputerCall, ToolDefinition};
use cu_agent::{ExecutorConfig, ImageSize, ScalePolicy, ToolCall};
use cu_core::mock::InputEvent;
use cu_core::{Key, Modifiers, MouseButton};
use serde_json::{json, Value};

fn config() -> ExecutorConfig {
    ExecutorConfig { policy: ScalePolicy::openai(), ..quiet_config() }
}

fn expected(case: &str) -> (Vec<InputEvent>, Vec<Duration>) {
    let none = Modifiers::NONE;
    let left = MouseButton::Left;
    let scroll = |dx, dy| vec![InputEvent::Scroll { at: Some(px(500, 400)), dx, dy }];
    let events = match case {
        "screenshot_only" | "wait" => vec![],
        "click_then_type" => {
            [click(px(405, 157), left, 1, none), vec![InputEvent::TypeText("penguin".into())]].concat()
        }
        "shift_click" => click(px(405, 157), left, 1, Modifiers::SHIFT),
        "keypress_type_keypress" => [
            key(Key::Char('a'), Modifiers::CTRL),
            vec![InputEvent::TypeText("note".into())],
            key(Key::Char('s'), Modifiers::CTRL),
        ]
        .concat(),
        "double_click" => click(px(300, 200), left, 2, none),
        "drag" => drag(&[px(100, 200), px(200, 300)]),
        "drag_pairs_ctrl" => held(&[Key::Control], drag(&[px(100, 200), px(200, 300), px(300, 300)])),
        "move" => vec![InputEvent::MouseMove(px(640, 60))],
        "scroll" => scroll(0.0, 240.0),
        "scroll_left_alt" => held(&[Key::Alt], scroll(-120.0, 0.0)),
        "right_and_wheel_click" => {
            [MouseButton::Right, MouseButton::Middle, MouseButton::Other(3), MouseButton::Other(4)]
                .into_iter()
                .flat_map(|button| click(px(10, 20), button, 1, none))
                .collect()
        }
        "keypress_named" => [
            key(Key::Return, none),
            key(Key::Left, Modifiers { cmd: true, shift: true, ..none }),
            key(Key::Escape, none),
        ]
        .concat(),
        "preview_single_action" => click(px(100, 200), left, 1, none),
        "pending_safety_check" => click(px(50, 60), left, 1, none),
        other => panic!("fixture case `{other}` has no expectation; add one"),
    };
    (events, if case == "wait" { vec![secs(2.0)] } else { vec![] })
}

#[test]
fn every_action_in_the_documented_shapes() {
    let (mock, _, _) = rig(config());
    let mut seen = BTreeSet::new();
    for (case, item) in cases("openai/computer_calls.json", "item") {
        let call: ComputerCall = serde_json::from_value(item.clone()).unwrap();
        // Lossless apart from `pending_safety_checks`, which is always written out.
        let mut round_trip = serde_json::to_value(&call).unwrap();
        if item.get("pending_safety_checks").is_none() {
            round_trip.as_object_mut().unwrap().remove("pending_safety_checks");
        }
        assert_eq!(round_trip, item, "{case}");
        for action in call.parsed_actions().unwrap() {
            let kind = serde_json::to_value(&action).unwrap()["type"].as_str().unwrap().to_string();
            seen.insert(kind);
        }

        reset(&mock);
        let (mut executor, sleeps) = executor_on(&mock, config());
        // Safety checks were approved by a (simulated) human for this run.
        let output = executor.execute_openai(&call, true);
        assert!(!output.is_error(), "{case}: {:?}", output.error);
        let (events, slept) = expected(&case);
        assert_eq!(mock.events(), events, "{case}");
        assert_eq!(*sleeps.lock().unwrap(), slept, "{case}");

        let json = output.to_json();
        assert_eq!(json["type"], "computer_call_output", "{case}");
        assert_eq!(json["call_id"], item["call_id"], "{case}");
        assert_eq!(json["output"]["type"], "computer_screenshot", "{case}");
        assert_eq!(json["output"]["detail"], "original", "{case}");
        assert!(
            json["output"]["image_url"].as_str().unwrap().starts_with("data:image/png;base64,iVBORw0KGgo"),
            "{case}"
        );
        assert_eq!(output.observation.as_ref().unwrap().image.size, ImageSize::new(1280, 800), "{case}");
        if case == "pending_safety_check" {
            assert_eq!(json["acknowledged_safety_checks"], item["pending_safety_checks"]);
        } else {
            assert!(json.get("acknowledged_safety_checks").is_none(), "{case}");
        }
    }
    let all: BTreeSet<String> =
        ["click", "double_click", "drag", "move", "scroll", "keypress", "type", "wait", "screenshot"]
            .into_iter()
            .map(String::from)
            .collect();
    assert_eq!(seen, all, "fixtures must cover every documented action");
}

fn call(actions: Value) -> ComputerCall {
    serde_json::from_value(
        json!({"type": "computer_call", "call_id": "call_x", "actions": actions, "status": "completed"}),
    )
    .unwrap()
}

#[test]
fn unacknowledged_safety_checks_block_the_call() {
    let (mock, mut executor, _) = rig(config());
    let item = cases("openai/computer_calls.json", "item")
        .into_iter()
        .find(|(c, _)| c == "pending_safety_check")
        .unwrap()
        .1;
    let call: ComputerCall = serde_json::from_value(item).unwrap();
    let tool_call = ToolCall::OpenAi(call.clone());
    assert_eq!(tool_call.safety_prompts()[0].code.as_deref(), Some("malicious_instructions"));
    for output in [executor.execute_openai(&call, false), executor.execute(&tool_call, false)] {
        assert!(output.error.as_deref().unwrap().contains("requires user confirmation"));
        // Still a well-formed output with a screenshot, and nothing acknowledged.
        let json = output.to_json();
        assert_eq!(json["output"]["type"], "computer_screenshot");
        assert!(json.get("acknowledged_safety_checks").is_none());
    }
    assert!(mock.events().is_empty());
}

#[test]
fn a_failing_action_stops_the_batch_but_still_returns_a_screenshot() {
    let (mock, mut executor, _) = rig(config());
    let batch = call(json!([
        {"type": "click", "button": "left", "x": 5, "y": 6},
        {"type": "keypress", "keys": ["NOSUCHKEY"]},
        {"type": "type", "text": "never typed"}
    ]));
    let output = executor.execute_openai(&batch, false);
    assert!(output.error.as_deref().unwrap().contains("unknown key"));
    assert!(output.observation.is_some());
    assert_eq!(mock.take_events(), click(px(5, 6), MouseButton::Left, 1, Modifiers::NONE));

    for (actions, needle) in [
        (json!([{"type": "teleport"}]), "unknown computer action `teleport`"),
        (json!([]), "did not contain an action"),
        (json!([{"type": "click", "x": 5000, "y": 5}]), "outside the 1280x800 screenshot"),
        (json!([{"type": "drag", "path": [{"x": 1, "y": 2}]}]), "at least two path points"),
        (
            json!([{"type": "click", "button": "left", "x": 1, "y": 2, "keys": ["A"]}]),
            "not all modifier keys",
        ),
        (json!([{"type": "click", "button": "thumb", "x": 1, "y": 2}]), "unknown mouse button"),
    ] {
        let output = executor.execute_openai(&call(actions), false);
        assert!(output.error.as_deref().unwrap().contains(needle), "{:?}", output.error);
    }
    assert!(mock.events().is_empty());
}

#[test]
fn downscaled_screenshots_scale_coordinates_and_scroll_distances() {
    // A 640-px budget halves the 1280x800 screen: model pixels and scroll pixels are 2 points.
    let small = ExecutorConfig {
        policy: ScalePolicy { max_long_edge: 640, ..ScalePolicy::openai() },
        ..quiet_config()
    };
    let (mock, mut executor, _) = rig_retina(small);
    let output = executor.execute_openai(
        &call(json!([{"type": "scroll", "x": 320, "y": 200, "scroll_x": 0, "scroll_y": 120}])),
        false,
    );
    assert_eq!(output.observation.unwrap().image.size, ImageSize::new(640, 400));
    assert_eq!(
        mock.events(),
        [InputEvent::Scroll { at: Some(cu_core::Point::new(641.0, 401.0)), dx: 0.0, dy: 240.0 }]
    );
}

#[test]
fn tool_definitions_and_typed_actions() {
    assert_eq!(serde_json::to_value(ToolDefinition::Computer {}).unwrap(), json!({"type": "computer"}));
    let preview = json!({"type": "computer_use_preview", "display_width": 1024, "display_height": 768, "environment": "browser"});
    let parsed: ToolDefinition = serde_json::from_value(preview.clone()).unwrap();
    assert!(matches!(parsed, ToolDefinition::ComputerUsePreview { display_width: 1024, .. }));
    assert_eq!(serde_json::to_value(&parsed).unwrap(), preview);
    let other = json!({"type": "web_search", "filters": null});
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<ToolDefinition>(other.clone()).unwrap()).unwrap(),
        other
    );
    // Drag paths accept both point shapes; typed actions serialize back to the wire shape.
    let drag = ComputerAction::parse(&json!({"type": "drag", "path": [[1, 2], {"x": 3, "y": 4}]})).unwrap();
    assert_eq!(
        serde_json::to_value(&drag).unwrap(),
        json!({"type": "drag", "path": [[1.0, 2.0], [3.0, 4.0]]})
    );
    assert_eq!(
        serde_json::to_value(ComputerAction::parse(&json!({"type": "wait"})).unwrap()).unwrap(),
        json!({"type": "wait"})
    );
}
