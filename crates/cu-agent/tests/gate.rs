//! The safety seam: an `ActionGate` on the executor sees every model-chosen action before it
//! runs. Table-driven over every fixture case of every provider and every fast-tool verb: a
//! refusing gate (or an unconfirmed confirmation) lets no input reach the backend, an approving
//! one changes nothing, reads are never gated, and every outcome is audited.

mod common;

use std::sync::{Arc, Mutex};

use common::*;
use cu_agent::fast::FastTools;
use cu_agent::{
    anthropic, gemini, openai, ActionGate, Executor, GateOutcome, GateRequest, Intent, ToolCall, Verdict,
};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Action, Point};
use serde_json::json;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Allow,
    Deny,
    /// Ask for confirmation, and answer it so.
    Confirm(bool),
}

/// Records what it is asked and told.
struct Recorder {
    mode: Mode,
    checks: Mutex<Vec<(String, Vec<Intent>)>>,
    audits: Mutex<Vec<String>>,
}

impl Recorder {
    fn new(mode: Mode) -> Arc<Self> {
        Arc::new(Self { mode, checks: Mutex::default(), audits: Mutex::default() })
    }
    fn checks(&self) -> usize {
        self.checks.lock().unwrap().len()
    }
}

impl ActionGate for Recorder {
    fn check(&self, request: &GateRequest<'_>) -> Verdict {
        self.checks.lock().unwrap().push((request.tool.to_string(), request.intents.to_vec()));
        match self.mode {
            Mode::Allow => Verdict::Allow,
            Mode::Deny => Verdict::Deny("policy says no".into()),
            Mode::Confirm(_) => Verdict::Confirm("risky".into()),
        }
    }
    fn confirm(&self, _request: &GateRequest<'_>, reason: &str) -> bool {
        assert_eq!(reason, "risky");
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

/// Every provider call in the fixtures, as `(label, call)`.
fn all_calls() -> Vec<(String, ToolCall)> {
    let mut calls = Vec::new();
    for path in [
        "anthropic/toolset_20260801.json",
        "anthropic/computer_20251124.json",
        "anthropic/computer_20250124.json",
    ] {
        for (case, block) in cases(path, "block") {
            let call: anthropic::ToolUse = serde_json::from_value(block).unwrap();
            calls.push((format!("{path}:{case}"), ToolCall::Anthropic(call)));
        }
    }
    for (case, item) in cases("openai/computer_calls.json", "item") {
        let call: openai::ComputerCall = serde_json::from_value(item).unwrap();
        calls.push((format!("openai:{case}"), ToolCall::OpenAi(call)));
    }
    for (case, step) in cases("gemini/function_calls.json", "step") {
        let call: gemini::FunctionCall = serde_json::from_value(step).unwrap();
        calls.push((format!("gemini:{case}"), ToolCall::Gemini(call)));
    }
    calls
}

fn executor(mock: &MockComputer, gate: Arc<Recorder>) -> Executor {
    executor_on(mock, quiet_config()).0.with_gate(gate)
}

#[test]
fn a_refusing_gate_lets_no_provider_action_through() {
    let mock = MockComputer::new();
    mock.set_frame(MockComputer::test_pattern(1280, 800, MockComputer::DISPLAY));
    let mut gated = 0;
    for (label, call) in all_calls() {
        // What the call does when allowed: the reference for every other mode.
        reset(&mock);
        let allow = Recorder::new(Mode::Allow);
        let out = executor(&mock, allow.clone()).execute(&call, true);
        let events = mock.take_events();
        let mutates = !events.is_empty();
        assert_eq!(allow.checks() > 0, mutates, "{label}: gated iff it sends input ({events:?})");
        if mutates {
            gated += 1;
            assert!(!out.is_error(), "{label}: {:?}", out.error);
            assert!(allow.audits.lock().unwrap().iter().all(|a| a == "performed"), "{label}");
        }

        for mode in [Mode::Deny, Mode::Confirm(false)] {
            reset(&mock);
            let gate = Recorder::new(mode);
            let out = executor(&mock, gate.clone()).execute(&call, true);
            assert_eq!(mock.take_events(), [], "{label} {mode:?}: input reached the backend");
            if mutates {
                assert!(out.is_error(), "{label} {mode:?}");
                assert!(out.error.as_deref().unwrap().contains("not executed"), "{label}: {:?}", out.error);
                let audits = gate.audits.lock().unwrap();
                let expected =
                    if mode == Mode::Deny { "denied: policy says no" } else { "not confirmed: risky" };
                assert_eq!(audits[0], expected, "{label}");
            } else {
                assert_eq!(gate.checks(), 0, "{label}: reads are not gated");
            }
        }

        // Confirmed: exactly what an allowed call does.
        reset(&mock);
        executor(&mock, Recorder::new(Mode::Confirm(true))).execute(&call, true);
        assert_eq!(mock.take_events(), events, "{label}: confirmed");
    }
    assert!(gated >= 50, "only {gated} fixture cases send input");
}

#[test]
fn intents_are_what_will_be_performed() {
    let mock = MockComputer::new();
    mock.set_frame(MockComputer::test_pattern(1280, 800, MockComputer::DISPLAY));
    let gate = Recorder::new(Mode::Deny);
    let mut exec = executor(&mock, gate.clone());
    let call: anthropic::ToolUse =
        serde_json::from_value(json!({"type": "tool_use", "id": "t", "name": "left_click",
        "toolset_name": "computer", "input": {"coordinate": [100, 200], "text": "shift"}}))
        .unwrap();
    exec.execute_anthropic(&call);
    let checks = gate.checks.lock().unwrap();
    let (tool, intents) = &checks[0];
    assert_eq!(tool, "left_click");
    assert_eq!(
        intents,
        &[Intent::Input(Action::Click {
            at: Some(Point::new(100.5, 200.5)),
            button: cu_core::MouseButton::Left,
            count: 1,
            modifiers: cu_core::Modifiers::SHIFT
        })]
    );
    // Keys held around other input show up as the key-down / key-up pair they are.
    drop(checks);
    let hold: anthropic::ToolUse =
        serde_json::from_value(json!({"type": "tool_use", "id": "h", "name": "hold_key",
        "toolset_name": "computer", "input": {"text": "shift", "duration": 1}}))
        .unwrap();
    exec.execute_anthropic(&hold);
    let checks = gate.checks.lock().unwrap();
    let shift = cu_core::Key::Shift;
    assert_eq!(
        checks[1].1,
        [Intent::Input(Action::KeyDown { key: shift }), Intent::Input(Action::KeyUp { key: shift })]
    );
}

#[test]
fn fast_tool_actions_are_gated_too() {
    let mock = MockComputer::new();
    let verbs = |field: u32, ok: u32| {
        vec![
            json!({"click": ok}),
            json!({"double_click": ok}),
            json!({"right_click": ok}),
            json!({"focus": field}),
            json!({"set": field, "value": "x"}),
            json!({"type": "hi", "into": field}),
            json!({"key": "cmd+s"}),
            json!({"scroll": field, "dy": 2}),
            json!({"open": "https://example.com"}),
            json!({"open": "MockApp"}),
        ]
    };
    for mode in [Mode::Deny, Mode::Confirm(false)] {
        let gate = Recorder::new(mode);
        let mut tools = FastTools::new(executor(&mock, gate.clone()));
        tools.handle("observe", &json!({})).unwrap();
        let mark =
            |label: &str| tools.marks().iter().find(|m| m.label.as_deref() == Some(label)).map(|m| m.index);
        let (field, ok) = (mark("Name").unwrap_or(1), mark("OK").unwrap_or(2));
        mock.take_events();
        for verb in verbs(field, ok) {
            let r = tools.handle("act", &json!({"actions": [verb], "observe": "none"})).unwrap();
            assert!(r.is_error && r.text.contains("not executed"), "{verb}: {}", r.text);
            assert_eq!(mock.take_events(), [], "{verb} {mode:?}: input reached the backend");
        }
        assert!(gate.checks.lock().unwrap().iter().all(|(tool, _)| tool == "act"));
        // Reads are not gated.
        let before = gate.checks();
        tools.handle("wait_for", &json!({"app": "MockApp"})).unwrap();
        tools.handle("act", &json!({"actions": [{"wait_ms": 1}], "observe": "none"})).unwrap();
        assert_eq!(gate.checks(), before);
    }
}

#[test]
fn a_failure_after_approval_is_audited_as_failed() {
    let mock = MockComputer::new();
    let gate = Recorder::new(Mode::Allow);
    let mut exec = executor(&mock, gate.clone());
    let press = cu_agent::Op::Act(Action::Press { element: cu_core::ElementId::new("gone"), action: None });
    assert!(exec.run(&[press]).is_err());
    assert!(gate.audits.lock().unwrap()[0].starts_with("failed: "));
    // A closure is a gate too.
    let mut exec = executor_on(&mock, quiet_config()).0.with_gate(Arc::new(|r: &GateRequest<'_>| {
        if r.intents.len() > 1 {
            Verdict::Deny("one at a time".into())
        } else {
            Verdict::Allow
        }
    }));
    mock.take_events();
    assert!(exec.run(&[cu_agent::Op::Act(Action::type_text("a"))]).is_ok());
    let two = [cu_agent::Op::Act(Action::type_text("a")), cu_agent::Op::Act(Action::type_text("b"))];
    assert!(matches!(exec.run(&two), Err(cu_core::Error::Blocked(_))));
    assert_eq!(mock.take_events(), [InputEvent::TypeText("a".into())]);
}
