//! Fixture-driven tests for every Anthropic computer action in every tool version: parse,
//! translate, execute over the mock, and check the `tool_result` shape.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::*;
use cu_agent::anthropic::{
    self, BashInput, ComputerAction, ComputerToolVersion, TextEditorInput, ToolDefinition, ToolUse,
    HALT_TEXT, MEMBERS,
};
use cu_agent::{CoordMap, ExecutorConfig, ImageSize, InputTuning, KeyOptions, Op, ScalePolicy, ToolCall};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Key, Modifiers, MouseButton};
use serde_json::{json, Value};

const VERSIONS: [(&str, ComputerToolVersion); 3] = [
    ("anthropic/toolset_20260801.json", ComputerToolVersion::Toolset20260801),
    ("anthropic/computer_20251124.json", ComputerToolVersion::Computer20251124),
    ("anthropic/computer_20250124.json", ComputerToolVersion::Computer20250124),
];

/// What a fixture case must do: input events, sleeps, and the result content.
fn expected(case: &str, legacy: bool) -> (Vec<InputEvent>, Vec<Duration>, Value) {
    let ok = json!([{"type": "text", "text": "OK"}]);
    let none = Modifiers::NONE;
    let left = MouseButton::Left;
    let scroll = |at, dx, dy| vec![InputEvent::Scroll { at, dx, dy }];
    let (events, sleeps) = match case {
        "screenshot" | "zoom" | "cursor_position" => (vec![], vec![]),
        "left_click" => (click(px(512, 742), left, 1, none), vec![]),
        "left_click_shift" => (click(px(500, 300), left, 1, Modifiers::SHIFT), vec![]),
        "left_click_at_cursor" => (click(CURSOR, left, 1, none), vec![]),
        "right_click" => (click(px(100, 120), MouseButton::Right, 1, none), vec![]),
        "middle_click" => (click(px(100, 120), MouseButton::Middle, 1, none), vec![]),
        "double_click" => (click(px(100, 120), left, 2, none), vec![]),
        "triple_click" => {
            (click(px(100, 120), left, 3, Modifiers { ctrl: true, shift: true, ..none }), vec![])
        }
        "left_click_drag" => (drag(&[px(200, 300), px(600, 300)]), vec![]),
        "mouse_move" => (vec![InputEvent::MouseMove(px(640, 60))], vec![]),
        "left_mouse_down" => (
            vec![InputEvent::MouseDown { at: CURSOR, button: left, click_count: 1, modifiers: none }],
            vec![],
        ),
        "left_mouse_up" => {
            (vec![InputEvent::MouseUp { at: CURSOR, button: left, click_count: 1, modifiers: none }], vec![])
        }
        "scroll_down" => (scroll(Some(px(500, 400)), 0.0, 300.0), vec![]),
        "scroll_up_shift" => (held(&[Key::Shift], scroll(None, 0.0, -200.0)), vec![]),
        "scroll_left" => (scroll(Some(px(500, 400)), -100.0, 0.0), vec![]),
        "scroll_right" => (scroll(Some(px(500, 400)), 100.0, 0.0), vec![]),
        "type" => (vec![InputEvent::TypeText("pictures of cats".into())], vec![]),
        // `repeat` exists only on the toolset; the legacy fixture presses once.
        "key_repeat" => ((0..if legacy { 1 } else { 4 }).flat_map(|_| key(Key::Tab, none)).collect(), vec![]),
        "key_ctrl_s" => (key(Key::Char('s'), Modifiers::CTRL), vec![]),
        "key_alt_tab" => (key(Key::Tab, Modifiers::ALT), vec![]),
        "key_return" => (key(Key::Return, none), vec![]),
        "hold_key" => (held(&[Key::Shift], vec![]), vec![secs(2.0)]),
        "wait" => (vec![], vec![secs(1.5)]),
        other => panic!("fixture case `{other}` has no expectation; add one"),
    };
    let content = match case {
        "cursor_position" => json!([{"type": "text", "text": "X=640, Y=400"}]),
        "screenshot" | "zoom" => Value::Null, // checked separately: a single image block
        _ => ok,
    };
    (events, sleeps, content)
}

#[test]
fn every_action_of_every_tool_version() {
    for (path, version) in VERSIONS {
        let legacy = version != ComputerToolVersion::Toolset20260801;
        let mut seen = BTreeSet::new();
        let (mock, _, _) = rig(quiet_config());
        for (case, block) in cases(path, "block") {
            let label = format!("{path}:{case}");
            // Lossless: the block survives a round trip through the typed model.
            let call: ToolUse = serde_json::from_value(block.clone()).unwrap();
            assert_eq!(serde_json::to_value(&call).unwrap(), block, "{label}");
            assert!(call.is_computer(), "{label}");
            let action = call.computer_action().unwrap().unwrap_or_else(|e| panic!("{label}: {e}"));
            assert_eq!(Some(action.name()), call.computer_action_name(), "{label}");
            seen.insert(action.name());
            // The typed action serializes back to the legacy input shape.
            let as_input = serde_json::to_value(&action).unwrap();
            assert_eq!(as_input["action"], action.name(), "{label}");

            reset(&mock);
            let (mut executor, sleeps) = executor_on(&mock, quiet_config());
            let output = executor.execute_anthropic(&call);
            assert!(!output.is_error(), "{label}: {:?}", output.error);
            let (events, slept, content) = expected(&case, legacy);
            assert_eq!(mock.events(), events, "{label}");
            assert_eq!(*sleeps.lock().unwrap(), slept, "{label}");

            let result = output.to_json();
            assert_eq!(result["type"], "tool_result", "{label}");
            assert_eq!(result["tool_use_id"], block["id"], "{label}");
            assert!(result.get("is_error").is_none(), "{label}");
            if legacy {
                assert!(
                    result.get("toolset_name").is_none(),
                    "{label}: legacy results must not carry toolset_name"
                );
            } else {
                assert_eq!(result["toolset_name"], "computer", "{label}");
            }
            if content.is_null() {
                let blocks = result["content"].as_array().unwrap();
                assert_eq!(blocks.len(), 1, "{label}");
                assert_eq!(blocks[0]["type"], "image", "{label}");
                assert_eq!(blocks[0]["source"]["type"], "base64", "{label}");
                assert_eq!(blocks[0]["source"]["media_type"], "image/png", "{label}");
                assert!(blocks[0]["source"]["data"].as_str().unwrap().starts_with("iVBORw0KGgo"), "{label}");
            } else {
                assert_eq!(result["content"], content, "{label}");
            }
            match case.as_str() {
                "screenshot" => assert_eq!(output.observation.unwrap().image.size, ImageSize::new(1280, 800)),
                "zoom" => assert!(output.observation.is_none()),
                _ => {}
            }
        }
        let all: BTreeSet<&str> = MEMBERS
            .into_iter()
            .filter(|m| version != ComputerToolVersion::Computer20250124 || *m != "zoom")
            .collect();
        assert_eq!(seen, all, "{path} must cover every action of its version");
    }
}

#[test]
fn toolset_and_legacy_fixtures_translate_identically() {
    let map = CoordMap::pixels(MockComputer::DISPLAY, ImageSize::new(1280, 800));
    let translate = |block: &Value| -> Vec<Op> {
        let call: ToolUse = serde_json::from_value(block.clone()).unwrap();
        call.computer_action()
            .unwrap()
            .unwrap()
            .translate(&map, &InputTuning::default(), KeyOptions::default())
            .unwrap()
    };
    let toolset = cases(VERSIONS[0].0, "block");
    for (path, _) in &VERSIONS[1..] {
        for (case, block) in cases(path, "block") {
            if case == "key_repeat" {
                continue;
            }
            let twin = &toolset.iter().find(|(c, _)| *c == case).unwrap().1;
            assert_eq!(translate(&block), translate(twin), "{path}:{case}");
        }
    }
}

#[test]
fn zoom_returns_native_resolution_and_scaled_screens_map_back() {
    let (_mock, mut executor, _) = rig_retina(quiet_config());
    let zoom: ToolUse = serde_json::from_value(
        cases(VERSIONS[0].0, "block").into_iter().find(|(c, _)| c == "zoom").unwrap().1,
    )
    .unwrap();
    let Some(Ok(ComputerAction::Zoom { region })) = zoom.computer_action() else { panic!() };
    assert_eq!(region, [100.0, 200.0, 400.0, 350.0]);
    let rect = executor.coord_map().unwrap().rect_to_points(100.0, 200.0, 400.0, 350.0);
    // 300x150 screenshot pixels are 600x300 native pixels on the 2x display.
    assert_eq!(executor.zoom(rect).unwrap().size, ImageSize::new(600, 300));

    // A model limited to 640 px sees a half-size screenshot; its coordinates double.
    let small = ExecutorConfig {
        policy: ScalePolicy { max_long_edge: 640, pad_to_patch: false, ..ScalePolicy::anthropic_standard() },
        ..quiet_config()
    };
    let (mock, mut executor, _) = rig(small);
    let shot: ToolUse = serde_json::from_value(
        json!({"id": "a", "name": "screenshot", "toolset_name": "computer", "input": {}}),
    )
    .unwrap();
    assert_eq!(executor.execute_anthropic(&shot).observation.unwrap().image.size, ImageSize::new(640, 400));
    let click: ToolUse =
        serde_json::from_value(json!({"id": "b", "name": "left_click", "toolset_name": "computer", "input": {"coordinate": [320, 200]}})).unwrap();
    assert!(!executor.execute_anthropic(&click).is_error());
    assert_eq!(mock.events()[0], InputEvent::MouseMove(cu_core::Point::new(641.0, 401.0)));
    // The far edge is tolerated; beyond it is an error the model can read.
    let edge: ToolUse =
        serde_json::from_value(json!({"id": "c", "name": "mouse_move", "toolset_name": "computer", "input": {"coordinate": [640, 400]}})).unwrap();
    assert!(!executor.execute_anthropic(&edge).is_error());
    let outside: ToolUse =
        serde_json::from_value(json!({"id": "d", "name": "left_click", "toolset_name": "computer", "input": {"coordinate": [1000, 200]}})).unwrap();
    let result = executor.execute_anthropic(&outside).to_json();
    assert_eq!(result["is_error"], true);
    assert_eq!(
        result["content"],
        "Error: invalid argument: coordinate (1000, 200) is outside the 640x400 screenshot"
    );
}

#[test]
fn coordinates_follow_the_captured_display() {
    // A 1920x1080 display placed to the left of and above the main one, captured at 2x and
    // sent within the standard tier's limits (1456x819).
    let bounds = cu_core::Rect::new(-1920.0, -200.0, 1920.0, 1080.0);
    let config = ExecutorConfig { policy: ScalePolicy::anthropic_standard(), ..quiet_config() }
        .on_display(cu_core::DisplayId(1));
    let (mock, mut executor, _) = rig(config);
    mock.set_frame(MockComputer::test_pattern(3840, 2160, bounds));
    let map = executor.coord_map().unwrap();
    assert_eq!((map.bounds, map.space), (bounds, ImageSize::new(1456, 819)));
    for (x, y) in [(0u32, 0u32), (1455, 818), (728, 409), (17, 801)] {
        let call = toolset_call("t", "left_click", json!({"coordinate": [x, y]}));
        assert!(!executor.execute_anthropic(&call).is_error());
        let InputEvent::MouseMove(point) = mock.take_events()[0].clone() else { panic!() };
        assert!(bounds.contains(point), "{point:?}");
        // The click lands inside the pixel the model named, on that display.
        assert_eq!(map.to_model(point), (x, y));
    }
    assert_eq!(
        map.to_point(0.0, 0.0),
        cu_core::Point::new(-1920.0 + 0.5 * 1920.0 / 1456.0, -200.0 + 0.5 * 1080.0 / 819.0)
    );
    // An unknown display is reported to the model as an error result.
    let (_mock, mut executor, _) = rig(quiet_config().on_display(cu_core::DisplayId(7)));
    let result =
        executor.execute_anthropic(&toolset_call("t", "left_click", json!({"coordinate": [1, 1]}))).to_json();
    assert_eq!(result["content"], "Error: not found: display 7");
}

fn toolset_call(id: &str, name: &str, input: Value) -> ToolUse {
    serde_json::from_value(
        json!({"type": "tool_use", "id": id, "name": name, "toolset_name": "computer", "input": input}),
    )
    .unwrap()
}

#[test]
fn failures_become_error_results() {
    let (mock, mut executor, _) = rig(quiet_config());
    for (name, input, needle) in [
        ("teleport", json!({}), "unknown computer action `teleport`"),
        ("key", json!({"text": "ctrl+nosuchkey"}), "unknown key"),
        ("key", json!({}), "`key` requires `text`"),
        ("mouse_move", json!({}), "`mouse_move` requires `coordinate`"),
        ("left_click", json!({"coordinate": [1, 2, 3]}), "`coordinate` must be an array of 2 numbers"),
        ("left_click", json!({"coordinate": [10, 10], "text": "ctrl+a"}), "not a modifier combination"),
        ("zoom", json!({"region": [5, 5, 5, 90]}), "is empty"),
        ("scroll", json!({"scroll_direction": "sideways", "scroll_amount": 1}), "unknown scroll_direction"),
    ] {
        let result = executor.execute_anthropic(&toolset_call("toolu_x", name, input)).to_json();
        assert_eq!(result["is_error"], true, "{name}");
        assert_eq!(result["toolset_name"], "computer");
        let text = result["content"].as_str().unwrap();
        assert!(text.starts_with("Error: ") && text.contains(needle), "{name}: {text}");
    }
    assert!(mock.events().is_empty(), "nothing may be injected for a rejected call");

    // Tolerance: quoted numbers, float coordinates, unknown extra fields, clamped repeat.
    let call = toolset_call("t", "left_click", json!({"coordinate": ["10", 20.0], "future_field": {"a": 1}}));
    assert!(!executor.execute_anthropic(&call).is_error());
    assert_eq!(mock.take_events()[0], InputEvent::MouseMove(px(10, 20)));
    let call = toolset_call("t", "key", json!({"text": "a", "repeat": 5000}));
    assert!(!executor.execute_anthropic(&call).is_error());
    assert_eq!(mock.take_events().len(), 200);
}

#[test]
fn batch_stops_at_first_failure_with_the_prescribed_halt_text() {
    let (mock, mut executor, _) = rig(quiet_config());
    let calls = [
        ToolCall::Anthropic(toolset_call(
            "toolu_01HqCF3nJ4Vzr8sTkPZ2wxYA",
            "left_click",
            json!({"coordinate": [640, 60]}),
        )),
        ToolCall::Anthropic(toolset_call(
            "toolu_01Ppr3sZ3TnE9m6VUu4RyH2K",
            "key",
            json!({"text": "nosuchkey"}),
        )),
        ToolCall::Anthropic(toolset_call("toolu_01Xf5W1sD8Q9aBcJ7kLmN2pQ", "screenshot", json!({}))),
    ];
    let outputs = executor.execute_batch(&calls);
    assert_eq!(mock.events(), click(px(640, 60), MouseButton::Left, 1, Modifiers::NONE));
    assert_eq!(
        outputs[0].to_json(),
        json!({"type": "tool_result", "tool_use_id": "toolu_01HqCF3nJ4Vzr8sTkPZ2wxYA", "toolset_name": "computer",
               "content": [{"type": "text", "text": "OK"}]})
    );
    assert_eq!(outputs[1].to_json()["is_error"], true);
    // Exactly the block the documentation shows for skipped actions.
    assert_eq!(
        outputs[2].to_json(),
        json!({"type": "tool_result", "tool_use_id": "toolu_01Xf5W1sD8Q9aBcJ7kLmN2pQ", "toolset_name": "computer",
               "is_error": true, "content": "Not executed: an earlier computer action in this turn failed."})
    );
    assert_eq!(HALT_TEXT, "Not executed: an earlier computer action in this turn failed.");
}

#[test]
fn a_screenshot_is_attached_when_a_batch_does_not_end_with_one() {
    let config = ExecutorConfig { screenshot_after_actions: true, ..quiet_config() };
    let (_mock, mut executor, _) = rig(config.clone());
    let outputs = executor.execute_batch(&[
        ToolCall::Anthropic(toolset_call("a", "left_click", json!({"coordinate": [640, 60]}))),
        ToolCall::Anthropic(toolset_call("b", "type", json!({"text": "pictures of cats"}))),
    ]);
    assert_eq!(outputs[0].to_json()["content"], json!([{"type": "text", "text": "OK"}]));
    let last = outputs[1].to_json();
    assert_eq!(last["content"][0], json!({"type": "text", "text": "OK"}));
    assert_eq!(last["content"][1]["type"], "image");
    assert!(outputs[1].observation.is_some());

    // The documented three-action batch already ends with a screenshot: nothing extra.
    let (_mock, mut executor, _) = rig(config);
    let outputs = executor.execute_batch(&[
        ToolCall::Anthropic(toolset_call("a", "left_click", json!({"coordinate": [640, 60]}))),
        ToolCall::Anthropic(toolset_call("b", "type", json!({"text": "pictures of cats"}))),
        ToolCall::Anthropic(toolset_call("c", "screenshot", json!({}))),
    ]);
    let images = |v: &Value| v["content"].as_array().unwrap().iter().filter(|b| b["type"] == "image").count();
    assert_eq!(outputs.iter().map(|o| images(&o.to_json())).collect::<Vec<_>>(), [0, 0, 1]);
}

#[test]
fn dispatch_uses_toolset_name_and_name_together() {
    // A custom tool that happens to share a member's name is not a computer call.
    let custom: ToolUse =
        serde_json::from_value(json!({"type": "tool_use", "id": "x", "name": "screenshot", "input": {}}))
            .unwrap();
    assert!(!custom.is_computer() && custom.computer_action().is_none());
    // A member of another toolset is not either.
    let browser: ToolUse = serde_json::from_value(
        json!({"type": "tool_use", "id": "y", "name": "screenshot", "toolset_name": "browser", "input": {}}),
    )
    .unwrap();
    assert!(!browser.is_computer());
    let (mock, mut executor, _) = rig(quiet_config());
    let outputs = executor.execute_batch(&[ToolCall::Anthropic(custom), ToolCall::Anthropic(browser)]);
    let first = outputs[0].to_json();
    assert_eq!(first["is_error"], true);
    assert!(first.get("toolset_name").is_none());
    assert!(first["content"].as_str().unwrap().contains("no handler is available for tool `screenshot`"));
    // The browser result echoes its own toolset name, and is skipped after the first failure.
    assert_eq!(outputs[1].to_json()["toolset_name"], "browser");
    assert!(mock.events().is_empty());
}

#[test]
fn tool_definitions_match_the_documented_entries() {
    let size = ImageSize::new(1024, 768);
    let ser = |t: &ToolDefinition| serde_json::to_value(t).unwrap();
    assert_eq!(
        ser(&ToolDefinition::computer(ComputerToolVersion::Toolset20260801, size, true)),
        json!({"type": "computer_toolset_20260801"})
    );
    assert_eq!(
        ser(&ToolDefinition::computer(ComputerToolVersion::Toolset20260801, size, false)),
        json!({"type": "computer_toolset_20260801", "configs": {"zoom": {"enabled": false}}})
    );
    assert_eq!(
        ser(&ToolDefinition::computer(ComputerToolVersion::Computer20251124, size, true)),
        json!({"type": "computer_20251124", "name": "computer", "display_width_px": 1024, "display_height_px": 768, "enable_zoom": true})
    );
    assert_eq!(
        ser(&ToolDefinition::computer(ComputerToolVersion::Computer20250124, size, true)),
        json!({"type": "computer_20250124", "name": "computer", "display_width_px": 1024, "display_height_px": 768})
    );
    assert_eq!(ser(&ToolDefinition::bash()), json!({"type": "bash_20250124", "name": "bash"}));
    assert_eq!(
        ser(&ToolDefinition::text_editor(Some(10000))),
        json!({"type": "text_editor_20250728", "name": "str_replace_based_edit_tool", "max_characters": 10000})
    );
    // Entries copied from the docs round-trip, including ones this crate has no variant for.
    for entry in [
        json!({"type": "computer_toolset_20260801", "configs": {"zoom": {"enabled": false}}, "cache_control": {"type": "ephemeral"}}),
        json!({"type": "computer_20251124", "name": "computer", "display_width_px": 1024, "display_height_px": 768, "display_number": 1}),
        json!({"type": "text_editor_20250728", "name": "str_replace_based_edit_tool"}),
        json!({"type": "browser_toolset_20260801", "configs": {"javascript_exec": {"enabled": true}}}),
        json!({"name": "get_weather", "description": "Weather", "input_schema": {"type": "object"}}),
    ] {
        let parsed: ToolDefinition = serde_json::from_value(entry.clone()).unwrap();
        assert_eq!(ser(&parsed), entry);
    }
    assert!(matches!(
        serde_json::from_value::<ToolDefinition>(json!({"type": "browser_toolset_20260801"})).unwrap(),
        ToolDefinition::Other(_)
    ));
}

#[test]
fn versions_headers_and_model_tables() {
    use ComputerToolVersion::*;
    assert_eq!(Toolset20260801.beta_header(), None);
    assert_eq!(Computer20251124.beta_header(), Some("computer-use-2025-11-24"));
    assert_eq!(Computer20250124.beta_header(), Some("computer-use-2025-01-24"));
    for (model, version) in [
        ("claude-fable-5-2", Toolset20260801),
        ("claude-opus-5-5", Toolset20260801),
        ("claude-sonnet-5-5", Toolset20260801),
        ("claude-haiku-5-5", Toolset20260801),
        ("claude-opus-5", Toolset20260801),
        ("claude-opus-4-8", Toolset20260801),
        ("anthropic.claude-opus-5-5", Toolset20260801),
        ("claude-opus-4-7", Computer20251124),
        ("claude-sonnet-4-6", Computer20251124),
        ("claude-opus-4-5-20251101", Computer20251124),
        ("claude-sonnet-4-5-20250929", Computer20250124),
        ("claude-haiku-4-5-20251001", Computer20250124),
    ] {
        assert_eq!(ComputerToolVersion::for_model(model), version, "{model}");
    }
    assert_eq!(anthropic::scale_policy_for_model("claude-opus-4-7"), ScalePolicy::anthropic_high_res());
    assert_eq!(anthropic::scale_policy_for_model("claude-opus-5-5"), ScalePolicy::anthropic_high_res());
    assert_eq!(anthropic::scale_policy_for_model("claude-sonnet-4-6"), ScalePolicy::anthropic_standard());
    assert_eq!(
        anthropic::scale_policy_for_model("claude-haiku-4-5-20251001"),
        ScalePolicy::anthropic_standard()
    );
    for model in
        ["claude-fable-5-2", "claude-mythos-5-1", "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]
    {
        assert!(anthropic::requires_append_only_history(model), "{model}");
    }
    for model in ["claude-opus-5", "claude-sonnet-5", "claude-opus-4-8", "claude-fable-5"] {
        assert!(!anthropic::requires_append_only_history(model), "{model}");
    }
}

#[test]
fn companion_tool_inputs_parse_the_documented_examples() {
    let bash: BashInput = serde_json::from_value(json!({"command": "ls -la *.py"})).unwrap();
    assert_eq!(bash.command.as_deref(), Some("ls -la *.py"));
    let restart: BashInput = serde_json::from_value(json!({"restart": true})).unwrap();
    assert_eq!((restart.command, restart.restart), (None, Some(true)));
    for (input, expected) in [
        (
            json!({"command": "view", "path": "primes.py"}),
            TextEditorInput::View { path: "primes.py".into(), view_range: None },
        ),
        (
            json!({"command": "view", "path": "primes.py", "view_range": [1, -1]}),
            TextEditorInput::View { path: "primes.py".into(), view_range: Some([1, -1]) },
        ),
        (
            json!({"command": "str_replace", "path": "primes.py", "old_str": "for num in range(2, limit + 1)", "new_str": "for num in range(2, limit + 1):"}),
            TextEditorInput::StrReplace {
                path: "primes.py".into(),
                old_str: "for num in range(2, limit + 1)".into(),
                new_str: "for num in range(2, limit + 1):".into(),
            },
        ),
        (
            json!({"command": "create", "path": "test_primes.py", "file_text": "import unittest\n"}),
            TextEditorInput::Create { path: "test_primes.py".into(), file_text: "import unittest\n".into() },
        ),
        (
            json!({"command": "insert", "path": "primes.py", "insert_line": 0, "insert_text": "\"\"\"Module.\"\"\"\n"}),
            TextEditorInput::Insert {
                path: "primes.py".into(),
                insert_line: 0,
                insert_text: "\"\"\"Module.\"\"\"\n".into(),
            },
        ),
    ] {
        assert_eq!(serde_json::from_value::<TextEditorInput>(input.clone()).unwrap(), expected);
        assert_eq!(serde_json::to_value(&expected).unwrap(), input);
    }
}
