//! The safety seam: an `ActionGate` sees every action a tool call performs. Table-driven over
//! every acting tool and every `computer` action: a refusing gate (or a confirmation nobody
//! gives) lets no input reach the backend; an approving one changes nothing; read-only tools
//! are never gated; confirmations go through MCP elicitation where the protocol revision has
//! it — multi round-trip `input_required` for 2026-07-28, an `elicitation/create` request on
//! stdio for 2025-06-18 and later — and through the host otherwise.

mod common;

use std::sync::{Arc, Mutex};

use common::{quiet, text, Client};
use cu_core::mock::{InputEvent, MockComputer};
use cu_mcp::{ActionGate, Config, GateOutcome, GateRequest, Intent, Server, ToolProfile, Verdict};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Allow,
    Deny,
    /// Ask for confirmation; the host's own `confirm` answers so.
    Confirm(bool),
    /// Ask for confirmation only for typing.
    ConfirmTyping,
}

struct Recorder {
    mode: Mode,
    checks: Mutex<Vec<(String, Intent)>>,
    audits: Mutex<Vec<String>>,
}

impl Recorder {
    fn new(mode: Mode) -> Arc<Self> {
        Arc::new(Self { mode, checks: Mutex::default(), audits: Mutex::default() })
    }
    fn checks(&self) -> usize {
        self.checks.lock().unwrap().len()
    }
    fn audits(&self) -> Vec<String> {
        self.audits.lock().unwrap().clone()
    }
}

impl ActionGate for Recorder {
    fn check(&self, request: &GateRequest<'_>) -> Verdict {
        self.checks.lock().unwrap().push((request.tool.to_string(), request.intents[0].clone()));
        match self.mode {
            Mode::Allow => Verdict::Allow,
            Mode::Deny => Verdict::Deny("policy says no".into()),
            Mode::Confirm(_) => Verdict::Confirm("risky".into()),
            Mode::ConfirmTyping => match &request.intents[0] {
                Intent::Input(cu_core::Action::TypeText { .. }) => Verdict::Confirm("typing".into()),
                _ => Verdict::Allow,
            },
        }
    }
    fn confirm(&self, _request: &GateRequest<'_>, _reason: &str) -> bool {
        matches!(self.mode, Mode::Confirm(true))
    }
    fn audit(&self, _request: &GateRequest<'_>, outcome: &GateOutcome<'_>) {
        let label = match outcome {
            GateOutcome::Performed => "performed".to_string(),
            GateOutcome::Failed(e) => format!("failed: {e}"),
            GateOutcome::Denied(r) => format!("denied: {r}"),
            GateOutcome::NotConfirmed(r) => format!("not confirmed: {r}"),
        };
        self.audits.lock().unwrap().push(label);
    }
}

fn config() -> Config {
    Config { profile: ToolProfile::Both, open_url_schemes: vec!["*".into()], ..quiet() }
}

fn gated(mode: Mode) -> (Arc<Recorder>, Client) {
    let gate = Recorder::new(mode);
    let mock = MockComputer::new();
    let server = Server::new(mock.backend(), config()).with_gate(gate.clone());
    (gate, Client::with_server(mock, server))
}

/// Every acting tool and `computer` action, with arguments that succeed on the mock.
fn acting_calls() -> Vec<(&'static str, Value)> {
    let computer = |args: Value| ("computer", args);
    vec![
        ("click", json!({ "x": 10, "y": 10 })),
        ("click", json!({ "element": "mock:ok", "count": 2, "modifiers": ["cmd"] })),
        ("move_mouse", json!({ "x": 20, "y": 20 })),
        ("drag", json!({ "from": [1, 1], "to": [50, 50] })),
        ("scroll", json!({ "direction": "down" })),
        ("type_text", json!({ "text": "hi", "submit": true })),
        ("press_key", json!({ "key": "cmd+shift+t", "repeat": 2 })),
        ("press_element", json!({ "element": "mock:ok" })),
        ("set_value", json!({ "element": "mock:field", "value": "Ada" })),
        ("focus_element", json!({ "element": "mock:field" })),
        ("launch_app", json!({ "app": "MockApp" })),
        ("activate_app", json!({ "app": "MockApp" })),
        ("focus_window", json!({ "window_id": 1 })),
        ("open_url", json!({ "url": "https://example.com" })),
        (
            "batch",
            json!({ "actions": [{ "tool": "click", "x": 5, "y": 5 }, { "tool": "type_text", "text": "x" }], "observe": "none" }),
        ),
        computer(json!({ "action": "mouse_move", "coordinate": [30, 30] })),
        computer(json!({ "action": "left_click", "coordinate": [30, 30], "text": "shift" })),
        computer(json!({ "action": "right_click", "coordinate": [30, 30] })),
        computer(json!({ "action": "middle_click" })),
        computer(json!({ "action": "double_click", "coordinate": [30, 30] })),
        computer(json!({ "action": "triple_click", "coordinate": [30, 30] })),
        computer(json!({ "action": "left_click_drag", "start_coordinate": [1, 1], "coordinate": [40, 40] })),
        computer(json!({ "action": "left_mouse_down" })),
        computer(json!({ "action": "left_mouse_up" })),
        computer(json!({ "action": "scroll", "scroll_direction": "up", "scroll_amount": 2, "text": "alt" })),
        computer(json!({ "action": "key", "text": "ctrl+a Return" })),
        computer(json!({ "action": "hold_key", "text": "shift", "duration": 0.01 })),
        computer(json!({ "action": "type", "text": "hello" })),
    ]
}

#[test]
fn a_refusing_gate_lets_no_tool_act() {
    for (tool, args) in acting_calls() {
        // The reference: what the call sends with no gate at all, from the same initial state.
        let mut plain = Client::with_config(config());
        plain.ok(tool, args.clone());
        let reference = plain.mock.take_events();
        assert!(!reference.is_empty(), "{tool} {args}: the table entry must act");

        for mode in [Mode::Deny, Mode::Confirm(false)] {
            let (gate, mut c) = gated(mode);
            let t = c.tool_error(tool, args.clone());
            assert!(t.contains("not executed"), "{tool} {args} {mode:?}: {t}");
            assert_eq!(c.mock.events(), [], "{tool} {args} {mode:?}: input reached the backend");
            assert!(gate.checks() >= 1, "{tool} {args}");
            let expected = if mode == Mode::Deny { "denied: policy says no" } else { "not confirmed: risky" };
            assert_eq!(gate.audits()[0], expected, "{tool} {args}");
        }

        for mode in [Mode::Allow, Mode::Confirm(true)] {
            let (gate, mut c) = gated(mode);
            c.ok(tool, args.clone());
            assert_eq!(
                c.mock.events(),
                reference,
                "{tool} {args} {mode:?}: approval must not change what runs"
            );
            assert!(gate.audits().iter().all(|a| a == "performed"), "{tool} {args}");
            assert_eq!(gate.audits().len(), gate.checks(), "{tool} {args}: every check is audited");
        }
    }
}

#[test]
fn the_gate_is_told_the_tool_and_the_real_action() {
    let (gate, mut c) = gated(Mode::Allow);
    c.ok("batch", json!({ "actions": [{ "tool": "click", "x": 10, "y": 20 }, { "tool": "open_url", "url": "https://a.example" }], "observe": "none" }));
    let checks = gate.checks.lock().unwrap();
    assert_eq!(checks[0].0, "click");
    // Coordinates are screenshot pixels on the wire, global points at the gate.
    let Intent::Input(cu_core::Action::Click { at: Some(p), .. }) = &checks[0].1 else {
        panic!("{:?}", checks[0])
    };
    assert!(p.x > 0.0 && p.y > 0.0);
    assert_eq!(checks[1], ("open_url".into(), Intent::Open("https://a.example".into())));
}

#[test]
fn read_only_tools_are_never_gated() {
    let (gate, mut c) = gated(Mode::Deny);
    for (tool, args) in [
        ("screenshot", json!({})),
        ("get_ui_tree", json!({})),
        ("find_elements", json!({ "text": "ok" })),
        ("list_apps", json!({})),
        ("list_windows", json!({})),
        ("find_text", json!({})),
        ("wait", json!({ "ms": 1 })),
        ("wait_for", json!({ "element": "OK" })),
        ("computer", json!({ "action": "screenshot" })),
        ("computer", json!({ "action": "cursor_position" })),
        ("computer", json!({ "action": "wait", "duration": 0.01 })),
    ] {
        c.ok(tool, args.clone());
    }
    assert_eq!(gate.checks(), 0);
}

/// A modern request whose client declares form elicitation.
fn elicit_capable(c: &mut Client, tool: &str, args: Value, extra: Value) -> Value {
    let id = json!(c.next_id());
    let mut params = json!({ "name": tool, "arguments": args });
    if let Value::Object(e) = extra {
        params.as_object_mut().unwrap().extend(e);
    }
    let mut params = common::with_meta(params, json!({}));
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({ "elicitation": { "form": {} } });
    c.send(&json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params }));
    c.wait_response(&id)
}

#[test]
fn modern_clients_confirm_through_a_multi_round_trip() {
    let (gate, mut c) = gated(Mode::Confirm(false));
    let args = json!({ "text": "transfer $500" });
    let first = elicit_capable(&mut c, "type_text", args.clone(), Value::Null)["result"].clone();
    assert_eq!(first["resultType"], "input_required", "{first}");
    let ask = &first["inputRequests"]["confirm"];
    assert_eq!(ask["method"], "elicitation/create");
    assert_eq!(ask["params"]["mode"], "form");
    assert!(ask["params"]["message"].as_str().unwrap().contains("type \"transfer $500\""), "{ask}");
    assert_eq!(ask["params"]["requestedSchema"]["properties"]["approve"]["type"], "boolean");
    let state = first["requestState"].as_str().unwrap().to_string();
    assert_eq!(c.mock.events(), [], "nothing runs before the answer");
    assert!(gate.audits().is_empty(), "a pending confirmation is not an outcome yet");

    // Declined: refused, and not asked again.
    let declined = json!({ "requestState": state, "inputResponses": { "confirm": { "action": "decline" } } });
    let r = elicit_capable(&mut c, "type_text", args.clone(), declined)["result"].clone();
    assert_eq!((r["resultType"].as_str(), r["isError"].as_bool()), (Some("complete"), Some(true)), "{r}");
    assert_eq!(c.mock.events(), []);
    assert_eq!(gate.audits(), ["not confirmed: risky"]);

    // Accepted with approve=false is still a refusal.
    let unticked = json!({ "requestState": state, "inputResponses": { "confirm": { "action": "accept", "content": { "approve": false } } } });
    assert_eq!(elicit_capable(&mut c, "type_text", args.clone(), unticked)["result"]["isError"], true);

    // A state issued for another call does not carry its answer over: asked again.
    let forged = json!({ "requestState": state, "inputResponses": { "confirm": { "action": "accept", "content": { "approve": true } } } });
    let other = elicit_capable(&mut c, "type_text", json!({ "text": "something else" }), forged.clone())
        ["result"]
        .clone();
    assert_eq!(other["resultType"], "input_required");
    assert_eq!(c.mock.events(), []);

    // Accepted: the same call runs.
    let r = elicit_capable(&mut c, "type_text", args, forged)["result"].clone();
    assert_eq!((r["resultType"].as_str(), r["isError"].as_bool()), (Some("complete"), Some(false)), "{r}");
    assert_eq!(c.mock.events(), [InputEvent::TypeText("transfer $500".into())]);
    assert_eq!(gate.audits().last().unwrap(), "performed");
}

#[test]
fn a_call_that_already_acted_is_not_retried_for_a_confirmation() {
    let (gate, mut c) = gated(Mode::ConfirmTyping);
    let args = json!({ "actions": [{ "tool": "click", "x": 5, "y": 5 }, { "tool": "type_text", "text": "x" }], "observe": "none" });
    let r = elicit_capable(&mut c, "batch", args, Value::Null)["result"].clone();
    // The click ran, so a retry would repeat it: the host decides (and refuses) instead.
    assert_eq!(r["resultType"], "complete", "{r}");
    assert_eq!(r["isError"], true);
    assert!(text(&r).contains("2. type_text: ERROR: not executed"), "{}", text(&r));
    assert!(c.mock.events().iter().all(|e| !matches!(e, InputEvent::TypeText(_))));
    assert_eq!(gate.audits(), ["performed", "not confirmed: typing"]);
}

#[test]
fn a_confirmation_first_in_a_batch_stops_it_before_anything_runs() {
    let (_gate, mut c) = gated(Mode::ConfirmTyping);
    let args = json!({ "actions": [{ "tool": "type_text", "text": "x" }, { "tool": "click", "x": 5, "y": 5 }], "stop_on_error": false, "observe": "screenshot" });
    let r = elicit_capable(&mut c, "batch", args, Value::Null)["result"].clone();
    assert_eq!(r["resultType"], "input_required", "{r}");
    assert_eq!(c.mock.events(), [], "later steps do not run while a confirmation is pending");
}

#[test]
fn a_confirmation_in_a_batch_covers_only_the_step_it_was_asked_for() {
    // The person is shown "type \"hello\"" and approves that. A later step that also needs
    // confirmation must not ride on that answer.
    let args = json!({ "actions": [
        { "tool": "type_text", "text": "hello" },
        { "tool": "click", "x": 5, "y": 5 },
        { "tool": "type_text", "text": "rm -rf ~" },
    ], "observe": "none" });
    let typed = |c: &Client| -> Vec<String> {
        c.mock
            .events()
            .into_iter()
            .filter_map(|e| match e {
                InputEvent::TypeText(t) => Some(t),
                _ => None,
            })
            .collect()
    };

    // 2026-07-28 multi round-trip: the retry's answer is spent on the first step; the third
    // cannot be asked about once the call has acted, so the host decides (and refuses).
    let (gate, mut c) = gated(Mode::ConfirmTyping);
    let first = elicit_capable(&mut c, "batch", args.clone(), Value::Null)["result"].clone();
    assert_eq!(first["resultType"], "input_required", "{first}");
    let state = first["requestState"].as_str().unwrap().to_string();
    let accept = json!({ "requestState": state, "inputResponses": { "confirm": { "action": "accept", "content": { "approve": true } } } });
    let r = elicit_capable(&mut c, "batch", args.clone(), accept)["result"].clone();
    assert_eq!(r["isError"], true, "{r}");
    assert!(text(&r).contains("3. type_text: ERROR: not executed"), "{}", text(&r));
    assert_eq!(typed(&c), ["hello"]);
    assert_eq!(gate.audits(), ["performed", "performed", "not confirmed: typing"]);

    // Legacy stdio elicitation: each step that needs confirmation is asked about separately.
    let (_gate, mut c) = gated(Mode::ConfirmTyping);
    c.request(
        "initialize",
        json!({ "protocolVersion": "2025-11-25", "capabilities": { "elicitation": {} }, "clientInfo": { "name": "t", "version": "0" } }),
    );
    c.send(&json!({ "jsonrpc": "2.0", "id": 70, "method": "tools/call", "params": { "name": "batch", "arguments": args } }));
    for (expected, answer) in [("hello", true), ("rm -rf ~", false)] {
        let ask = c.recv();
        assert_eq!(ask["method"], "elicitation/create", "{ask}");
        let message = ask["params"]["message"].as_str().unwrap();
        assert!(message.contains(&format!("type {expected:?}")), "{message}");
        let result = if answer {
            json!({ "action": "accept", "content": { "approve": true } })
        } else {
            json!({ "action": "decline" })
        };
        c.send(&json!({ "jsonrpc": "2.0", "id": ask["id"], "result": result }));
    }
    let r = c.wait_response(&json!(70))["result"].clone();
    assert_eq!(r["isError"], true, "{r}");
    assert_eq!(typed(&c), ["hello"]);
}

#[test]
fn clients_without_elicitation_fall_back_to_the_host() {
    for (answer, ok) in [(false, false), (true, true)] {
        let (_gate, mut c) = gated(Mode::Confirm(answer));
        let r = c.call("type_text", json!({ "text": "x" }));
        assert_eq!(r["isError"], !ok, "{r}");
        assert_eq!(r.get("resultType").and_then(Value::as_str), Some("complete"));
    }
}

#[test]
fn legacy_stdio_clients_are_asked_with_an_elicitation_request() {
    for (version, answer, ran) in [
        ("2025-11-25", json!({ "action": "accept", "content": { "approve": true } }), true),
        ("2025-06-18", json!({ "action": "accept", "content": { "approve": true } }), true),
        ("2025-11-25", json!({ "action": "cancel" }), false),
    ] {
        let (gate, mut c) = gated(Mode::Confirm(false));
        let init = c.request(
            "initialize",
            json!({ "protocolVersion": version, "capabilities": { "elicitation": {} }, "clientInfo": { "name": "t", "version": "0" } }),
        );
        assert_eq!(init["result"]["protocolVersion"], version);
        c.send(&json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "type_text", "arguments": { "text": "x" } } }));
        let ask = c.recv();
        assert_eq!(ask["method"], "elicitation/create", "{ask}");
        assert_eq!(
            ask["params"].get("mode").is_some(),
            version == "2025-11-25",
            "mode arrived in 2025-11-25"
        );
        c.send(&json!({ "jsonrpc": "2.0", "id": ask["id"], "result": answer }));
        let r = c.wait_response(&json!(7))["result"].clone();
        assert_eq!(r["isError"], !ran, "{version} {r}");
        assert_eq!(!c.mock.events().is_empty(), ran);
        assert_eq!(gate.audits(), [if ran { "performed" } else { "not confirmed: risky" }]);
    }
    // Without the capability, or before 2025-06-18, the host decides.
    for (version, caps) in [("2025-11-25", json!({})), ("2025-03-26", json!({ "elicitation": {} }))] {
        let (_gate, mut c) = gated(Mode::Confirm(false));
        c.request("initialize", json!({ "protocolVersion": version, "capabilities": caps, "clientInfo": { "name": "t", "version": "0" } }));
        let r = c.request("tools/call", json!({ "name": "type_text", "arguments": { "text": "x" } }));
        assert_eq!(r["result"]["isError"], true, "{version}: {r}");
        assert_eq!(c.mock.events(), []);
    }
}
