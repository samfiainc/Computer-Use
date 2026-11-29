//! The agent loop over a scripted model, and the real provider clients over a scripted
//! transport. Nothing here opens a socket.

mod common;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use cu_agent::anthropic::{
    self, AnthropicClient, AnthropicConfig, HistoryPolicy, ToolDefinition, HALT_TEXT, PRUNED_TEXT,
};
use cu_agent::gemini::{GeminiClient, GeminiConfig};
use cu_agent::openai::{OpenAiClient, OpenAiConfig};
use cu_agent::{
    Agent, AgentError, CustomResult, Decision, ExecutorConfig, HttpRequest, HttpResponse, ImageSize, Limits,
    ModelClient, ModelTurn, OutputPayload, ScalePolicy, StopReason, ToolCall, Transport, TurnInput, TurnStop,
    Usage,
};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Key, Modifiers, MouseButton};
use serde_json::{json, Value};

/// A model that replays scripted turns and records what it was sent.
#[derive(Default)]
struct Script {
    turns: VecDeque<Result<ModelTurn, AgentError>>,
    /// When the script runs out, keep answering with this turn.
    forever: Option<ModelTurn>,
    inputs: Rc<RefCell<Vec<TurnInput>>>,
    prepared: Rc<RefCell<Option<ImageSize>>>,
}

impl ModelClient for Script {
    fn prepare(&mut self, screen: ImageSize) {
        *self.prepared.borrow_mut() = Some(screen);
    }

    fn send(&mut self, input: TurnInput) -> Result<ModelTurn, AgentError> {
        self.inputs.borrow_mut().push(input);
        match self.turns.pop_front() {
            Some(turn) => turn,
            None => Ok(self.forever.clone().expect("script exhausted")),
        }
    }
}

fn usage(tokens: u64) -> Usage {
    Usage { input_tokens: tokens, ..Usage::default() }
}

fn turn(text: &str, calls: Vec<ToolCall>) -> ModelTurn {
    let stop = if calls.is_empty() { TurnStop::EndTurn } else { TurnStop::ToolUse };
    ModelTurn { text: text.into(), calls, usage: usage(100), stop, raw: Value::Null }
}

fn member(id: &str, name: &str, input: Value) -> ToolCall {
    ToolCall::Anthropic(
        serde_json::from_value(
            json!({"type": "tool_use", "id": id, "name": name, "toolset_name": "computer", "input": input}),
        )
        .unwrap(),
    )
}

fn click_call(id: &str) -> ToolCall {
    member(id, "left_click", json!({"coordinate": [10, 20]}))
}

fn config() -> ExecutorConfig {
    ExecutorConfig { screenshot_after_actions: true, ..quiet_config() }
}

fn agent(script: Script) -> (MockComputer, Agent<Script>) {
    let (mock, executor, _) = rig(config());
    (mock, Agent::new(script, executor).with_sleeper(|_| {}))
}

fn scripted(turns: Vec<ModelTurn>) -> Script {
    Script { turns: turns.into_iter().map(Ok).collect(), ..Script::default() }
}

#[test]
fn runs_tool_calls_until_the_model_finishes() {
    let script = scripted(vec![
        turn("Clicking.", vec![click_call("a"), member("b", "type", json!({"text": "hello"}))]),
        turn("All done.", vec![]),
    ]);
    let (inputs, prepared) = (script.inputs.clone(), script.prepared.clone());
    let steps = Rc::new(RefCell::new(Vec::new()));
    let log = steps.clone();
    let (mock, agent) = agent(script);
    let mut agent = agent.on_step(move |event| {
        log.borrow_mut().push((event.step, event.turn.calls.len(), event.outputs.len(), event.usage.total()))
    });
    let outcome = agent.run("Say hello").unwrap();

    assert_eq!(outcome.stop, StopReason::Completed);
    assert_eq!((outcome.final_text.as_str(), outcome.steps, outcome.usage.total()), ("All done.", 2, 200));
    assert_eq!(*steps.borrow(), [(1, 2, 2, 100), (2, 0, 0, 200)]);
    assert_eq!(
        mock.events(),
        [
            click(px(10, 20), MouseButton::Left, 1, Modifiers::NONE),
            vec![InputEvent::TypeText("hello".into())]
        ]
        .concat()
    );
    // The client learned the screenshot size before the first request.
    assert_eq!(*prepared.borrow(), Some(ImageSize::new(1280, 800)));

    let inputs = inputs.borrow();
    let TurnInput::User { text, screenshot } = &inputs[0] else { panic!("first input must be the task") };
    assert_eq!(text, "Say hello");
    assert_eq!(screenshot.as_ref().unwrap().image.size, ImageSize::new(1280, 800));
    let TurnInput::ToolOutputs(outputs) = &inputs[1] else { panic!("second input must be tool results") };
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0].to_json()["content"], json!([{"type": "text", "text": "OK"}]));
    // The turn did not end with a screenshot, so one was attached to its last result.
    assert_eq!(outputs[1].to_json()["content"][1]["type"], "image");
}

#[test]
fn step_token_and_time_limits() {
    let looping = || Script { forever: Some(turn("", vec![click_call("a")])), ..Script::default() };
    let (mock, agent) = agent(looping());
    let mut agent = agent.with_limits(Limits { max_steps: 3, ..Limits::default() });
    let outcome = agent.run("loop").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::MaxSteps, 3));
    assert_eq!(mock.events().len(), 9);

    let (_mock, agent) = agent_with(looping());
    let mut agent = agent.with_limits(Limits { max_total_tokens: Some(150), ..Limits::default() });
    let outcome = agent.run("loop").unwrap();
    assert_eq!((outcome.stop, outcome.steps, outcome.usage.total()), (StopReason::TokenBudget, 2, 200));

    let (mock, agent) = agent_with(looping());
    let mut agent = agent.with_limits(Limits { max_duration: Some(Duration::ZERO), ..Limits::default() });
    let outcome = agent.run("loop").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::TimeLimit, 0));
    assert!(mock.events().is_empty());
}

fn agent_with(script: Script) -> (MockComputer, Agent<Script>) {
    agent(script)
}

#[test]
fn interruption_between_and_within_turns() {
    // Set after the first step: the loop stops before asking the model again.
    let (_mock, agent) =
        agent(Script { forever: Some(turn("", vec![click_call("a")])), ..Script::default() });
    let flag = agent.interrupt_handle();
    let mut agent = agent.on_step(move |_| flag.store(true, Ordering::Relaxed));
    let outcome = agent.run("loop").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::Interrupted, 1));

    // Set while a batch is running: the remaining calls are answered, not run.
    let script = scripted(vec![turn("", vec![click_call("a"), click_call("b"), click_call("c")])]);
    let inputs = script.inputs.clone();
    let (mock, agent) = agent_with(script);
    let flag = agent.interrupt_handle();
    let outputs = Rc::new(RefCell::new(Vec::new()));
    let seen = outputs.clone();
    let mut agent = agent
        .approve_with(move |call| {
            if call.id() == "a" {
                flag.store(true, Ordering::Relaxed);
            }
            Decision::Allow
        })
        .on_step(move |event| seen.borrow_mut().extend(event.outputs.iter().map(|o| o.to_json())));
    let outcome = agent.run("go").unwrap();
    assert_eq!(outcome.stop, StopReason::Interrupted);
    assert_eq!(mock.events().len(), 3, "only the first click ran");
    let outputs = outputs.borrow();
    assert!(outputs[0].get("is_error").is_none());
    assert_eq!(outputs[1]["content"], "Not executed: the user interrupted the run.");
    assert_eq!(outputs[2]["content"], HALT_TEXT);
    assert_eq!(inputs.borrow().len(), 1, "nothing more is sent after an interrupt");
}

#[test]
fn approvals_can_deny_or_stop() {
    let script = scripted(vec![
        turn("", vec![click_call("a"), click_call("b"), click_call("c")]),
        turn("Understood.", vec![]),
    ]);
    let inputs = script.inputs.clone();
    let (mock, agent) = agent(script);
    let mut agent = agent.approve_with(|call| {
        if call.id() == "b" {
            Decision::Deny("Not that button.".into())
        } else {
            Decision::Allow
        }
    });
    let outcome = agent.run("go").unwrap();
    assert_eq!((outcome.stop, outcome.final_text.as_str()), (StopReason::Completed, "Understood."));
    assert_eq!(mock.events().len(), 3);
    let TurnInput::ToolOutputs(outputs) = &inputs.borrow()[1] else { panic!() };
    let json: Vec<Value> = outputs.iter().map(|o| o.to_json()).collect();
    assert_eq!(json[1]["content"], "Not executed: the user declined this action. Not that button.");
    assert_eq!((&json[1]["is_error"], &json[1]["toolset_name"]), (&json!(true), &json!("computer")));
    assert_eq!(json[2]["content"], HALT_TEXT);
    // Nothing failed mechanically, but a denied batch gets no automatic screenshot.
    assert!(json
        .iter()
        .all(|r| r["content"].as_array().map_or(true, |b| b.iter().all(|b| b["type"] != "image"))));

    let (mock, agent) = agent_with(scripted(vec![turn("", vec![click_call("a")])]));
    let mut agent = agent.approve_with(|_| Decision::Stop);
    assert_eq!(agent.run("go").unwrap().stop, StopReason::ApprovalStopped);
    assert!(mock.events().is_empty());
}

#[test]
fn provider_safety_checks_need_a_human() {
    let call = || {
        ToolCall::OpenAi(
            serde_json::from_value(json!({
                "type": "computer_call", "call_id": "call_safe", "status": "completed",
                "pending_safety_checks": [{"id": "sc_1", "code": "malicious_instructions", "message": "Suspicious page."}],
                "actions": [{"type": "click", "button": "left", "x": 50, "y": 60}]
            }))
            .unwrap(),
        )
    };
    // No hook: the call is not run and the run ends.
    let (mock, mut agent) = agent(scripted(vec![turn("", vec![call()])]));
    assert_eq!(agent.run("go").unwrap().stop, StopReason::SafetyDeclined);
    assert!(mock.events().is_empty());

    // A human says yes: it runs, and the checks are acknowledged in the output.
    let script = scripted(vec![turn("", vec![call()]), turn("ok", vec![])]);
    let inputs = script.inputs.clone();
    let (mock, agent) = agent_with(script);
    let asked = Rc::new(RefCell::new(Vec::new()));
    let log = asked.clone();
    let mut agent = agent.confirm_safety_with(move |_, prompts| {
        log.borrow_mut().extend(prompts.iter().map(|p| p.message.clone()));
        true
    });
    assert_eq!(agent.run("go").unwrap().stop, StopReason::Completed);
    assert_eq!(*asked.borrow(), ["Suspicious page."]);
    assert_eq!(mock.events(), click(px(50, 60), MouseButton::Left, 1, Modifiers::NONE));
    let TurnInput::ToolOutputs(outputs) = &inputs.borrow()[1] else { panic!() };
    assert_eq!(outputs[0].to_json()["acknowledged_safety_checks"][0]["id"], "sc_1");

    // A human says no.
    let (mock, agent) = agent_with(scripted(vec![turn("", vec![call()])]));
    let mut agent = agent.confirm_safety_with(|_, _| false);
    assert_eq!(agent.run("go").unwrap().stop, StopReason::SafetyDeclined);
    assert!(mock.events().is_empty());
}

#[test]
fn custom_tools_stop_conditions_and_refusals() {
    let bash = ToolCall::Anthropic(
        serde_json::from_value(
            json!({"type": "tool_use", "id": "t1", "name": "bash", "input": {"command": "ls"}}),
        )
        .unwrap(),
    );
    let script = scripted(vec![
        turn("", vec![bash.clone(), click_call("c")]),
        turn("TASK COMPLETE", vec![click_call("d")]),
    ]);
    let inputs = script.inputs.clone();
    let (mock, agent) = agent(script);
    let mut agent = agent
        .handle_custom_tools_with(|call| {
            assert_eq!((call.name.as_str(), &call.input), ("bash", &json!({"command": "ls"})));
            CustomResult::ok("a.txt\nb.txt")
        })
        .stop_when(|turn| turn.text.contains("TASK COMPLETE"));
    let outcome = agent.run("list files").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::StopCondition, 2));
    let TurnInput::ToolOutputs(outputs) = &inputs.borrow()[1] else { panic!() };
    // A custom tool's result carries no toolset_name; the computer result after it gets the screenshot.
    assert_eq!(
        outputs[0].to_json(),
        json!({"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "a.txt\nb.txt"}]})
    );
    assert_eq!(outputs[1].to_json()["content"][1]["type"], "image");
    assert_eq!(mock.events().len(), 6);

    // Without a handler the model is told the tool is unavailable and the batch halts.
    let script = scripted(vec![turn("", vec![bash, click_call("c")]), turn("fine", vec![])]);
    let inputs = script.inputs.clone();
    let (mock, mut agent) = agent_with(script);
    agent.run("list files").unwrap();
    let TurnInput::ToolOutputs(outputs) = &inputs.borrow()[1] else { panic!() };
    assert!(outputs[0].to_json()["content"]
        .as_str()
        .unwrap()
        .contains("no handler is available for tool `bash`"));
    assert!(mock.events().is_empty());

    let refusal =
        ModelTurn { stop: TurnStop::Refusal(Some("cyber".into())), ..turn("", vec![click_call("a")]) };
    let (mock, mut agent) = agent_with(scripted(vec![refusal]));
    assert_eq!(agent.run("go").unwrap().stop, StopReason::Refused(Some("cyber".into())));
    assert!(mock.events().is_empty());
    let cut_off = ModelTurn { stop: TurnStop::MaxTokens, ..turn("partial", vec![]) };
    let (_mock, mut agent) = agent_with(scripted(vec![cut_off]));
    assert_eq!(agent.run("go").unwrap().stop, StopReason::MaxTokens);
}

#[test]
fn retryable_errors_are_retried_with_backoff() {
    let overloaded = || Err(AgentError::Api { status: 529, message: "overloaded".into() });
    let script = Script {
        turns: VecDeque::from([overloaded(), overloaded(), Ok(turn("done", vec![]))]),
        ..Script::default()
    };
    let inputs = script.inputs.clone();
    let (_mock, executor, _) = rig(config());
    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let log = sleeps.clone();
    let mut agent = Agent::new(script, executor)
        .with_limits(Limits { retry_backoff: Duration::from_secs(1), ..Limits::default() })
        .with_sleeper(move |d| log.lock().unwrap().push(d));
    let outcome = agent.run("go").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::Completed, 1));
    assert_eq!(*sleeps.lock().unwrap(), [Duration::from_secs(1), Duration::from_secs(2)]);
    assert_eq!(inputs.borrow().len(), 3);
    assert!(inputs.borrow().iter().all(|i| *i == inputs.borrow()[0]), "retries resend the same input");

    // Retries are bounded, and a client error is not retried at all.
    let script =
        Script { turns: VecDeque::from([overloaded(), overloaded(), overloaded()]), ..Script::default() };
    let (_mock, mut agent) = agent_with(script);
    assert!(matches!(agent.run("go"), Err(AgentError::Api { status: 529, .. })));
    let bad = Script {
        turns: VecDeque::from([Err(AgentError::Api { status: 400, message: "bad".into() })]),
        ..Script::default()
    };
    let inputs = bad.inputs.clone();
    let (_mock, mut agent) = agent_with(bad);
    assert!(matches!(agent.run("go"), Err(AgentError::Api { status: 400, .. })));
    assert_eq!(inputs.borrow().len(), 1);
}

/// A transport that answers from a queue and records every request.
#[derive(Clone, Default)]
struct FakeTransport {
    responses: Arc<Mutex<VecDeque<HttpResponse>>>,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
}

impl FakeTransport {
    fn new(bodies: Vec<Value>) -> Self {
        let transport = Self::default();
        for body in bodies {
            transport.push(200, body.to_string());
        }
        transport
    }

    fn push(&self, status: u16, body: String) {
        self.responses.lock().unwrap().push_back(HttpResponse { status, body });
    }

    fn request(&self, index: usize) -> HttpRequest {
        self.requests.lock().unwrap()[index].clone()
    }
}

impl Transport for FakeTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, AgentError> {
        self.requests.lock().unwrap().push(request.clone());
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| AgentError::Transport("no scripted response".into()))
    }
}

fn anthropic_turn(id: &str, blocks: Value, stop: &str) -> Value {
    json!({"id": id, "type": "message", "role": "assistant", "model": "claude-opus-5-5", "content": blocks,
           "stop_reason": stop, "usage": {"input_tokens": 10, "output_tokens": 5}})
}

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "toolset_name": "computer", "input": input})
}

#[test]
fn anthropic_client_end_to_end() {
    let thinking = json!({"type": "thinking", "thinking": "", "signature": "sig-abc"});
    let transport = FakeTransport::new(vec![
        anthropic_turn(
            "m1",
            json!([thinking, {"type": "text", "text": "Typing."}, tool_use("a", "left_click", json!({"coordinate": [100, 120]})), tool_use("b", "key", json!({"text": "cmd+a"}))]),
            "tool_use",
        ),
        anthropic_turn("m2", json!([{"type": "text", "text": "Finished."}]), "end_turn"),
    ]);
    let mut config = AnthropicConfig::new("test-key", anthropic::DEFAULT_MODEL);
    config.system = Some("You control a Mac.".into());
    config.extra_tools = vec![ToolDefinition::bash()];
    let client = AnthropicClient::new(config, transport.clone());
    assert_eq!(client.history_policy, HistoryPolicy::AppendOnly);
    let (mock, executor, _) = rig(config_for_loop());
    let mut agent = Agent::new(client, executor);
    let outcome = agent.run("Select everything").unwrap();

    assert_eq!(
        (outcome.stop, outcome.final_text.as_str(), outcome.steps),
        (StopReason::Completed, "Finished.", 2)
    );
    assert_eq!(outcome.usage, Usage { input_tokens: 20, output_tokens: 10, ..Usage::default() });
    assert_eq!(
        mock.events(),
        [click(px(100, 120), MouseButton::Left, 1, Modifiers::NONE), key(Key::Char('a'), Modifiers::CMD)]
            .concat()
    );

    let first = transport.request(0);
    assert_eq!(first.url, "https://api.anthropic.com/v1/messages");
    assert_eq!(first.header("x-api-key"), Some("test-key"));
    assert_eq!(
        first.body["tools"],
        json!([{"type": "computer_toolset_20260801"}, {"type": "bash_20250124", "name": "bash"}])
    );
    // Instruction text first, then the screenshot.
    let content = first.body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(content[0], json!({"type": "text", "text": "Select everything"}));
    assert_eq!(content[1]["type"], "image");

    let second = transport.request(1);
    let messages = second.body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    // The first user message is byte-identical (cacheable prefix); the assistant turn is replayed verbatim.
    assert_eq!(messages[0], first.body["messages"][0]);
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["content"][0], thinking);
    assert_eq!(messages[1]["content"][3], tool_use("b", "key", json!({"text": "cmd+a"})));
    let results = messages[2]["content"].as_array().unwrap();
    assert_eq!(
        results[0],
        json!({"type": "tool_result", "tool_use_id": "a", "toolset_name": "computer", "content": [{"type": "text", "text": "OK"}]})
    );
    assert_eq!((&results[1]["tool_use_id"], &results[1]["toolset_name"]), (&json!("b"), &json!("computer")));
    assert_eq!(results[1]["content"][1]["type"], "image");
    assert_eq!(results[1]["cache_control"], json!({"type": "ephemeral"}));
    // The stored history itself carries no cache markers.
    assert!(agent.client().messages()[2]["content"][1].get("cache_control").is_none());
}

fn config_for_loop() -> ExecutorConfig {
    config()
}

#[test]
fn anthropic_client_streaming_legacy_tool_and_errors() {
    let stream = [
        ("message_start", json!({"type": "message_start", "message": {"id": "m1", "role": "assistant", "model": "claude-sonnet-4-6", "content": [], "usage": {"input_tokens": 7, "output_tokens": 1}}})),
        ("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "a", "name": "computer", "input": {}}})),
        ("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{\"action\": \"left_click\", \"coordinate\": [500, 300]}"}})),
        ("content_block_stop", json!({"type": "content_block_stop", "index": 0})),
        ("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 30}})),
        ("message_stop", json!({"type": "message_stop"})),
    ]
    .iter()
    .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
    .collect::<String>();
    let transport = FakeTransport::default();
    transport.push(200, stream);
    transport
        .push(200, anthropic_turn("m2", json!([{"type": "text", "text": "ok"}]), "end_turn").to_string());
    transport
        .push(529, r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#.into());
    let mut config = AnthropicConfig::new("k", "claude-sonnet-4-6");
    config.stream = true;
    let client = AnthropicClient::new(config, transport.clone());
    assert_eq!(client.history_policy, HistoryPolicy::Prune { keep_last: 3, every_turns: 25 });
    // The standard-tier model gets screenshots within 1568 px.
    let executor_config = ExecutorConfig {
        policy: anthropic::scale_policy_for_model("claude-sonnet-4-6"),
        ..config_for_loop()
    };
    let (mock, executor, _) = rig(executor_config);
    let mut agent = Agent::new(client, executor).with_limits(Limits { max_retries: 0, ..Limits::default() });
    agent.client_mut().config.stream = true;
    let first = {
        // Only the first response is a stream; switch streaming off after it via the hook-free API.
        let turn =
            agent.client_mut().send(TurnInput::User { text: "click".into(), screenshot: None }).unwrap();
        assert_eq!(turn.usage, Usage { input_tokens: 7, output_tokens: 30, ..Usage::default() });
        turn
    };
    let request = transport.request(0);
    assert_eq!(request.header("anthropic-beta"), Some("computer-use-2025-11-24"));
    assert_eq!(request.body["stream"], true);
    assert_eq!(request.body["tools"][0]["type"], "computer_20251124");
    let outputs = agent.executor_mut().execute_batch(&first.calls);
    assert_eq!(mock.events(), click(px(500, 300), MouseButton::Left, 1, Modifiers::NONE));
    // Legacy results carry no toolset_name.
    assert!(outputs[0].to_json().get("toolset_name").is_none());
    agent.client_mut().config.stream = false;
    assert_eq!(agent.client_mut().send(TurnInput::ToolOutputs(outputs)).unwrap().text, "ok");
    let error =
        agent.client_mut().send(TurnInput::User { text: "again".into(), screenshot: None }).unwrap_err();
    assert!(
        matches!(&error, AgentError::Api { status: 529, message } if message == "overloaded_error: Overloaded"),
        "{error}"
    );
    assert!(error.is_retryable());
}

#[test]
fn anthropic_history_is_pruned_in_batches_or_left_alone() {
    let screenshot_turn = |i: usize| {
        anthropic_turn(
            &format!("m{i}"),
            json!([tool_use(&format!("t{i}"), "screenshot", json!({}))]),
            "tool_use",
        )
    };
    let run = |policy: Option<HistoryPolicy>, thumbnails: bool| -> (Vec<Value>, FakeTransport) {
        let mut turns: Vec<Value> = (0..5).map(screenshot_turn).collect();
        turns.push(anthropic_turn("end", json!([{"type": "text", "text": "done"}]), "end_turn"));
        let transport = FakeTransport::new(turns);
        let mut client = AnthropicClient::new(AnthropicConfig::new("k", "claude-opus-5"), transport.clone());
        if let Some(policy) = policy {
            client.history_policy = policy;
        }
        let executor_config =
            ExecutorConfig { thumbnail_long_edge: thumbnails.then_some(160), ..config_for_loop() };
        let (_mock, executor, _) = rig(executor_config);
        let mut agent = Agent::new(client, executor);
        agent.initial_screenshot = false;
        assert_eq!(agent.run("watch").unwrap().stop, StopReason::Completed);
        (agent.client().messages().to_vec(), transport)
    };
    let images = |messages: &[Value]| -> Vec<Value> {
        messages
            .iter()
            .filter(|m| m["role"] == "user")
            .flat_map(|m| m["content"].as_array().unwrap().clone())
            .filter(|b| b["type"] == "tool_result")
            .map(|b| b["content"][0].clone())
            .collect()
    };

    // Prune: after every second tool turn, all but the newest screenshot become a placeholder.
    let (messages, transport) = run(Some(HistoryPolicy::Prune { keep_last: 1, every_turns: 2 }), false);
    let kinds: Vec<String> =
        images(&messages).iter().map(|b| b["type"].as_str().unwrap().to_string()).collect();
    assert_eq!(kinds, ["text", "text", "text", "image", "image"]);
    assert_eq!(images(&messages)[0], json!({"type": "text", "text": PRUNED_TEXT}));
    // Between prune events the prefix is untouched: request 3 (sent after tool turn 2, which
    // pruned) and request 4 (after turn 3, which did not) agree on everything they share.
    let sent = |i: usize| -> Vec<Value> {
        let mut messages = transport.request(i).body["messages"].as_array().unwrap().clone();
        for message in &mut messages {
            for block in message["content"].as_array_mut().unwrap() {
                block.as_object_mut().unwrap().remove("cache_control");
            }
        }
        messages
    };
    let (third, fourth) = (sent(2), sent(3));
    assert_eq!(fourth[..third.len()], third[..]);

    // Downsize: old screenshots are swapped for the executor's thumbnails instead.
    let (messages, _) = run(Some(HistoryPolicy::Downsize { keep_last: 1, every_turns: 2 }), true);
    let all = images(&messages);
    assert!(all.iter().all(|b| b["type"] == "image"));
    // The thumbnails are real (compressed) PNGs of the 160-px images the executor kept.
    let data = |b: &Value| b["source"]["data"].as_str().unwrap().to_string();
    assert!(
        data(&all[0]).starts_with("iVBORw0KGgo") && (200..60_000).contains(&data(&all[0]).len()),
        "{}",
        data(&all[0]).len()
    );
    assert_eq!(data(&all[0]), data(&all[2]), "an already-downsized screenshot is not touched again");
    assert_ne!(all[0], all[4]);

    // The model's default policy (Opus 5 prunes every 25 turns) leaves a short run untouched,
    // and append-only never edits.
    for policy in [None, Some(HistoryPolicy::AppendOnly)] {
        let (messages, _) = run(policy, false);
        assert!(images(&messages).iter().all(|b| b["type"] == "image"));
    }
}

#[test]
fn openai_client_end_to_end() {
    let transport = FakeTransport::new(vec![
        json!({"id": "resp_1", "status": "completed", "output": [
            {"type": "computer_call", "call_id": "call_1", "status": "completed", "pending_safety_checks": [],
             "actions": [{"type": "click", "button": "left", "x": 405, "y": 157}, {"type": "keypress", "keys": ["BOGUS"]}]}],
            "usage": {"input_tokens": 100, "output_tokens": 10}}),
        json!({"id": "resp_2", "status": "completed", "output": [
            {"type": "function_call", "call_id": "call_2", "name": "lookup", "arguments": "{\"q\":\"x\"}"}]}),
        json!({"id": "resp_3", "status": "completed", "output": [
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "The panel is open."}]}]}),
    ]);
    let mut config = OpenAiConfig::new("test-key", cu_agent::openai::DEFAULT_MODEL);
    config.instructions = Some("Be careful.".into());
    let client = OpenAiClient::new(config, transport.clone());
    let (mock, executor, _) = rig(ExecutorConfig { policy: ScalePolicy::openai(), ..config_for_loop() });
    let mut agent = Agent::new(client, executor)
        .handle_custom_tools_with(|call| CustomResult::ok(format!("looked up {}", call.input["q"])));
    let outcome = agent.run("Check whether the Filters panel is open.").unwrap();
    assert_eq!(
        (outcome.stop, outcome.final_text.as_str(), outcome.steps),
        (StopReason::Completed, "The panel is open.", 3)
    );
    assert_eq!(mock.events(), click(px(405, 157), MouseButton::Left, 1, Modifiers::NONE));
    assert_eq!(agent.client().previous_response_id(), Some("resp_3"));

    let first = transport.request(0);
    assert_eq!(first.header("authorization"), Some("Bearer test-key"));
    assert!(first.body.get("previous_response_id").is_none());
    assert_eq!(first.body["input"][0]["content"][1]["type"], "input_image");
    // Follow-ups carry only the new items and chain by response id.
    let second = transport.request(1);
    assert_eq!(second.body["previous_response_id"], "resp_1");
    assert_eq!(second.body["instructions"], "Be careful.");
    let input = second.body["input"].as_array().unwrap();
    assert_eq!((&input[0]["type"], &input[0]["call_id"]), (&json!("computer_call_output"), &json!("call_1")));
    assert!(input[0]["output"]["image_url"].as_str().unwrap().starts_with("data:image/png;base64,"));
    // The failed keypress has no place in the output item, so it is reported in a message.
    assert_eq!(input[1]["role"], "user");
    assert!(input[1]["content"][0]["text"].as_str().unwrap().contains("unknown key"));
    let third = transport.request(2);
    assert_eq!(third.body["previous_response_id"], "resp_2");
    assert_eq!(
        third.body["input"],
        json!([{"type": "function_call_output", "call_id": "call_2", "output": "looked up \"x\""}])
    );
}

#[test]
fn gemini_client_end_to_end() {
    let transport = FakeTransport::new(vec![
        json!({"id": "v1_a", "status": "requires_action", "steps": [
            {"type": "function_call", "id": "c1", "name": "click", "arguments": {"x": 450, "y": 120, "intent": "Focus the search box."}},
            {"type": "function_call", "id": "c2", "name": "type", "arguments": {"text": "pricing", "press_enter": true}}],
            "usage": {"total_input_tokens": 50, "total_output_tokens": 5}}),
        json!({"id": "v1_b", "status": "completed", "steps": [{"type": "model_output", "content": [{"type": "text", "text": "Found pricing."}]}]}),
    ]);
    let client =
        GeminiClient::new(GeminiConfig::new("test-key", cu_agent::gemini::DEFAULT_MODEL), transport.clone());
    let (mock, executor, _) = rig(ExecutorConfig { policy: ScalePolicy::gemini(), ..config_for_loop() });
    let mut agent = Agent::new(client, executor);
    let outcome = agent.run("Search for pricing.").unwrap();
    assert_eq!((outcome.stop, outcome.final_text.as_str()), (StopReason::Completed, "Found pricing."));
    let at = cu_core::Point::new(450.5 * 1.28, 120.5 * 0.8);
    assert_eq!(
        mock.events(),
        [
            click(at, MouseButton::Left, 1, Modifiers::NONE),
            vec![InputEvent::TypeText("pricing".into())],
            key(Key::Return, Modifiers::NONE)
        ]
        .concat()
    );
    let first = transport.request(0);
    assert_eq!(first.url, "https://generativelanguage.googleapis.com/v1/interactions");
    assert_eq!(first.header("x-goog-api-key"), Some("test-key"));
    assert_eq!(first.body["input"][1]["type"], "image");
    let second = transport.request(1);
    assert_eq!(second.body["previous_interaction_id"], "v1_a");
    let input = second.body["input"].as_array().unwrap();
    assert_eq!(input.len(), 2, "one function_result per call");
    for (item, (name, id)) in input.iter().zip([("click", "c1"), ("type", "c2")]) {
        assert_eq!(
            (&item["type"], &item["name"], &item["call_id"]),
            (&json!("function_result"), &json!(name), &json!(id))
        );
        assert_eq!(item["result"][0], json!({"type": "text", "text": "{}"}));
        assert_eq!(item["result"][1]["mime_type"], "image/png");
    }
    assert_eq!(agent.client().previous_interaction_id(), Some("v1_b"));
}

#[test]
fn clients_reject_outputs_from_another_provider() {
    let (_mock, mut executor, _) = rig(quiet_config());
    let output = executor.execute(&click_call("a"), false);
    assert!(matches!(output.payload, OutputPayload::Anthropic(_)));
    let mut openai = OpenAiClient::new(OpenAiConfig::new("k", "m"), FakeTransport::default());
    assert!(matches!(
        openai.send(TurnInput::ToolOutputs(vec![output.clone()])),
        Err(AgentError::Protocol(_))
    ));
    let mut gemini = GeminiClient::new(GeminiConfig::new("k", "m"), FakeTransport::default());
    assert!(matches!(gemini.send(TurnInput::ToolOutputs(vec![output])), Err(AgentError::Protocol(_))));
}
