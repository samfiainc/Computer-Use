//! Fixture-driven tests for every Gemini predefined computer-use function: parse, translate
//! from the 0-999 grid, execute over the mock, and check the `function_result` shape.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::*;
use cu_agent::gemini::{ComputerUseTool, Environment, FunctionCall, GeminiOptions, PREDEFINED_FUNCTIONS};
use cu_agent::{ExecutorConfig, ImageSize, ScalePolicy, ToolCall};
use cu_core::mock::InputEvent;
use cu_core::{Key, Modifiers, MouseButton, Point};
use serde_json::{json, Value};

fn config() -> ExecutorConfig {
    ExecutorConfig { policy: ScalePolicy::gemini(), ..quiet_config() }
}

/// The centre of grid cell (x, y) on the mock's 1280x800-point display.
fn g(x: u32, y: u32) -> Point {
    Point::new((f64::from(x) + 0.5) * (1280.0 / 1000.0), (f64::from(y) + 0.5) * (800.0 / 1000.0))
}

fn expected(case: &str) -> (Vec<InputEvent>, Vec<Duration>) {
    let none = Modifiers::NONE;
    let left = MouseButton::Left;
    let down = |at| InputEvent::MouseDown { at, button: left, click_count: 1, modifiers: none };
    let up = |at| InputEvent::MouseUp { at, button: left, click_count: 1, modifiers: none };
    let events = match case {
        "click" => click(g(450, 120), left, 1, none),
        "double_click" => click(g(500, 500), left, 2, none),
        "triple_click" => click(g(500, 500), left, 3, none),
        "middle_click" => click(g(500, 500), MouseButton::Middle, 1, none),
        "right_click" => click(g(500, 500), MouseButton::Right, 1, none),
        "mouse_down" => vec![InputEvent::MouseMove(g(100, 200)), down(g(100, 200))],
        "mouse_up" => vec![InputEvent::MouseDrag { to: g(300, 200), button: left }, up(g(300, 200))],
        "move" => vec![InputEvent::MouseMove(g(999, 999))],
        "type" => vec![InputEvent::TypeText("hello".into())],
        "type_enter_at" => [
            click(g(500, 100), left, 1, none),
            vec![InputEvent::TypeText("pricing".into())],
            key(Key::Return, none),
        ]
        .concat(),
        "drag_and_drop" => drag(&[g(100, 100), g(900, 100)]),
        "wait" | "wait_seconds" | "take_screenshot" | "list_apps" => vec![],
        "press_key" => key(Key::Return, none),
        "key_down" => vec![InputEvent::KeyDown { key: Key::Shift, modifiers: none }],
        "key_up" => vec![InputEvent::KeyUp { key: Key::Shift, modifiers: none }],
        "hotkey" => key(Key::Char('c'), Modifiers::CTRL),
        // Magnitudes are grid units: 300 of 1000 over 800 points, 100 of 1000 over 1280.
        "scroll_default" => vec![InputEvent::Scroll { at: Some(g(500, 500)), dx: 0.0, dy: 240.0 }],
        "scroll_left" => vec![InputEvent::Scroll { at: Some(g(500, 500)), dx: -128.0, dy: 0.0 }],
        "go_back" => key(Key::Char('['), Modifiers::CMD),
        "go_forward" => key(Key::Char(']'), Modifiers::CMD),
        "navigate" => vec![InputEvent::Open("https://aistudio.google.com/docs".into())],
        "open_app" => vec![InputEvent::Launch("MockApp".into())],
        "long_press" => {
            vec![
                InputEvent::MouseMove(g(250, 250)),
                down(g(250, 250)),
                InputEvent::MouseDrag { to: g(250, 250), button: left },
                up(g(250, 250)),
            ]
        }
        "safety_require_confirmation" => click(g(60, 100), left, 1, none),
        other => panic!("fixture case `{other}` has no expectation; add one"),
    };
    let sleeps = match case {
        "wait" => vec![secs(1.0)],
        "wait_seconds" => vec![secs(3.0)],
        "long_press" => vec![secs(2.0)],
        _ => vec![],
    };
    (events, sleeps)
}

fn result_body(result: &Value) -> Value {
    assert_eq!(result["result"][0]["type"], "text");
    serde_json::from_str(result["result"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn every_predefined_function() {
    let (mock, _, _) = rig(config());
    let mut seen = BTreeSet::new();
    for (case, step) in cases("gemini/function_calls.json", "step") {
        let call: FunctionCall = serde_json::from_value(step.clone()).unwrap();
        assert_eq!(serde_json::to_value(&call).unwrap(), step, "{case}: lossless round trip");
        assert!(call.is_predefined(), "{case}");
        call.parse().unwrap_or_else(|e| panic!("{case}: {e}"));
        seen.insert(call.name.clone());
        if case != "safety_require_confirmation" {
            assert!(call.intent().unwrap().starts_with("Fixture intent"), "{case}");
        }

        reset(&mock);
        let (mut executor, sleeps) = executor_on(&mock, config());
        let output = executor.execute_gemini(&call, true);
        assert!(!output.is_error(), "{case}: {:?}", output.error);
        let (events, slept) = expected(&case);
        assert_eq!(mock.events(), events, "{case}");
        assert_eq!(*sleeps.lock().unwrap(), slept, "{case}");

        let json = output.to_json();
        assert_eq!(json["type"], "function_result", "{case}");
        assert_eq!(json["name"], step["name"], "{case}");
        assert_eq!(json["call_id"], step["id"], "{case}");
        assert!(json.get("is_error").is_none(), "{case}");
        assert_eq!(json["result"][1]["type"], "image", "{case}");
        assert_eq!(json["result"][1]["mime_type"], "image/png", "{case}");
        assert!(json["result"][1]["data"].as_str().unwrap().starts_with("iVBORw0KGgo"), "{case}");
        let body = result_body(&json);
        match case.as_str() {
            "list_apps" => assert_eq!(
                body,
                json!({"apps": [{"name": "MockApp", "package_name": "com.example.MockApp"}]})
            ),
            "safety_require_confirmation" => assert_eq!(body, json!({"safety_acknowledgement": true})),
            _ => assert_eq!(body, json!({}), "{case}"),
        }
    }
    let all: BTreeSet<String> = PREDEFINED_FUNCTIONS.into_iter().map(String::from).collect();
    assert_eq!(seen, all, "fixtures must cover every predefined function");
}

fn call(name: &str, arguments: Value) -> FunctionCall {
    serde_json::from_value(
        json!({"type": "function_call", "id": "call_x", "name": name, "arguments": arguments}),
    )
    .unwrap()
}

#[test]
fn safety_decisions_gate_execution() {
    let (mock, mut executor, _) = rig(config());
    let step = cases("gemini/function_calls.json", "step")
        .into_iter()
        .find(|(c, _)| c == "safety_require_confirmation")
        .unwrap()
        .1;
    let confirm: FunctionCall = serde_json::from_value(step).unwrap();
    let tool_call = ToolCall::Gemini(confirm.clone());
    let prompts = tool_call.safety_prompts();
    assert_eq!(
        (prompts[0].code.as_deref(), prompts[0].message.as_str()),
        (Some("require_confirmation"), "Must check check-box")
    );
    for output in [executor.execute_gemini(&confirm, false), executor.execute(&tool_call, false)] {
        let json = output.to_json();
        assert_eq!(json["is_error"], true);
        assert!(result_body(&json)["error"].as_str().unwrap().contains("requires user confirmation"));
        assert!(result_body(&json).get("safety_acknowledgement").is_none());
    }
    // A blocked action never runs, even if someone says yes.
    let blocked = call(
        "click",
        json!({"x": 1, "y": 1, "safety_decision": {"decision": "blocked", "explanation": "no"}}),
    );
    assert!(executor.execute_gemini(&blocked, true).error.unwrap().contains("blocked by the safety system"));
    // An explicit allow needs no confirmation and is not echoed.
    let allowed = call("click", json!({"x": 1, "y": 1, "safety_decision": {"decision": "regular"}}));
    assert!(ToolCall::Gemini(allowed.clone()).safety_prompts().is_empty());
    assert!(mock.events().is_empty());
    let output = executor.execute_gemini(&allowed, false);
    assert_eq!(result_body(&output.to_json()), json!({}));
    assert_eq!(mock.events().len(), 3);
}

#[test]
fn errors_custom_functions_and_options() {
    let (mock, mut executor, _) = rig(config());
    for (name, arguments, needle) in [
        ("click", json!({"x": 1000.5, "y": 2}), "outside the 0-999 grid"),
        ("click", json!({"y": 2}), "requires numeric `x`"),
        ("press_key", json!({"key": "nosuchkey"}), "unknown key"),
        ("scroll", json!({"x": 1, "y": 1, "direction": "diagonal"}), "unknown scroll direction"),
        ("open_app", json!({"app_name": "NoSuchApp"}), "not found"),
    ] {
        let json = executor.execute_gemini(&call(name, arguments), false).to_json();
        assert_eq!(json["is_error"], true, "{name}");
        assert!(result_body(&json)["error"].as_str().unwrap().contains(needle), "{name}: {json}");
        // Even failed calls report the current screen.
        assert_eq!(json["result"][1]["type"], "image");
    }
    assert!(mock.events().is_empty());

    // A function the application defined is not the executor's to run.
    let custom = ToolCall::Gemini(call("yield_to_user", json!({"reason": "captcha"})));
    assert!(!custom.is_computer());
    assert_eq!(custom.custom().unwrap().input, json!({"reason": "captcha"}));
    let json = executor.execute(&custom, false).to_json();
    assert_eq!(json["result"].as_array().unwrap().len(), 1);
    assert!(result_body(&json)["error"].as_str().unwrap().contains("no handler"));

    // Opt-in "clear the field first", as the documentation's browser sample does.
    let typed = call("type", json!({"text": "x"}));
    assert!(!executor
        .execute_gemini_with(&typed, false, &GeminiOptions { clear_before_typing: true })
        .is_error());
    assert_eq!(
        mock.take_events(),
        [
            key(Key::Char('a'), Modifiers::CMD),
            key(Key::Delete, Modifiers::NONE),
            vec![InputEvent::TypeText("x".into())]
        ]
        .concat()
    );
    // The grid is independent of the screenshot size sent.
    let small = ExecutorConfig {
        policy: ScalePolicy { max_long_edge: 640, ..ScalePolicy::gemini() },
        ..quiet_config()
    };
    let (mock, mut executor, _) = rig_retina(small);
    let output = executor.execute_gemini(&call("click", json!({"x": 500, "y": 500})), false);
    assert_eq!(output.observation.unwrap().image.size, ImageSize::new(640, 400));
    assert_eq!(mock.events()[0], InputEvent::MouseMove(g(500, 500)));
}

#[test]
fn tool_definition_matches_the_documented_entries() {
    assert_eq!(
        serde_json::to_value(ComputerUseTool::new(Environment::Desktop)).unwrap(),
        json!({"type": "computer_use", "environment": "desktop"})
    );
    for entry in [
        json!({"type": "computer_use", "environment": "browser", "enable_prompt_injection_detection": true}),
        json!({"type": "computer_use", "environment": "mobile", "excluded_predefined_functions": ["click"]}),
        json!({"type": "computer_use", "environment": "desktop", "disabled_safety_policies": ["data_modification"]}),
    ] {
        let parsed: ComputerUseTool = serde_json::from_value(entry.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), entry);
    }
}
