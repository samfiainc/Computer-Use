//! Loop robustness: retries with `Retry-After`, retry-safe history, provider stop reasons,
//! continuation, context budgets, stuck detection, release of held input, interrupts, the
//! transcript recorder and the shared per-turn screenshot. Nothing here opens a socket.

mod common;

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use cu_agent::anthropic::{AnthropicClient, AnthropicConfig, HistoryPolicy, ToolDefinition, PRUNED_TEXT};
use cu_agent::gemini::{self, GeminiClient, GeminiConfig};
use cu_agent::openai::{OpenAiClient, OpenAiConfig};
use cu_agent::{
    Agent, AgentError, ExecutorConfig, Headers, HttpRequest, HttpResponse, Limits, ModelClient,
    OutputPayload, ScalePolicy, StopReason, StuckAction, StuckPolicy, ToolCall, TranscriptEvent, Transport,
    TurnInput, TurnStop,
};
use cu_core::mock::InputEvent;
use cu_core::{Key, Modifiers, MouseButton};
use serde_json::{json, Value};

/// A transport that answers from a queue (with headers) and records every request.
#[derive(Clone, Default)]
struct FakeTransport {
    responses: Arc<Mutex<VecDeque<(HttpResponse, Headers)>>>,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
}

impl FakeTransport {
    fn new(bodies: Vec<Value>) -> Self {
        let transport = Self::default();
        for body in bodies {
            transport.push(200, body, &[]);
        }
        transport
    }

    fn push(&self, status: u16, body: Value, headers: &[(&str, &str)]) {
        let headers = headers.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
        self.responses.lock().unwrap().push_back((HttpResponse { status, body: body.to_string() }, headers));
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl Transport for FakeTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, AgentError> {
        self.send_with_headers(request).map(|(r, _)| r)
    }

    fn send_with_headers(&self, request: &HttpRequest) -> Result<(HttpResponse, Headers), AgentError> {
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

fn done(id: &str) -> Value {
    anthropic_turn(id, json!([{"type": "text", "text": "Done."}]), "end_turn")
}

fn loop_config() -> ExecutorConfig {
    ExecutorConfig { screenshot_after_actions: false, ..quiet_config() }
}

/// Every `tool_use` id in the conversation has exactly one `tool_result` in the next message.
fn assert_paired(messages: &[Value]) {
    for (i, message) in messages.iter().enumerate() {
        if message["role"] != "assistant" {
            continue;
        }
        let uses: Vec<&str> = message["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .map(|b| b["id"].as_str().unwrap())
            .collect();
        if uses.is_empty() {
            continue;
        }
        let results: Vec<&str> = messages[i + 1]["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["type"] == "tool_result")
            .map(|b| b["tool_use_id"].as_str().unwrap())
            .collect();
        assert_eq!(uses, results, "message {i}");
    }
}

#[test]
fn retries_honour_retry_after_and_leave_history_unchanged() {
    let transport = FakeTransport::default();
    transport.push(
        200,
        anthropic_turn("m1", json!([tool_use("a", "left_click", json!({"coordinate": [5, 5]}))]), "tool_use"),
        &[],
    );
    let overloaded = json!({"type": "error", "error": {"type": "rate_limit_error", "message": "slow down"}});
    transport.push(429, overloaded.clone(), &[("retry-after", "7")]);
    transport.push(529, overloaded.clone(), &[("retry-after", "600")]);
    transport.push(200, done("m2"), &[]);
    let client = AnthropicClient::new(AnthropicConfig::new("k", "claude-opus-5-5"), transport.clone());
    let (_mock, executor, _) = rig(loop_config());
    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let log = sleeps.clone();
    let mut agent = Agent::new(client, executor)
        .with_limits(Limits {
            retry_backoff: Duration::from_secs(1),
            max_retry_wait: Duration::from_secs(30),
            ..Limits::default()
        })
        .with_sleeper(move |d| log.lock().unwrap().push(d));
    let outcome = agent.run("click").unwrap();
    assert_eq!(outcome.stop, StopReason::Completed);
    // 7 s asked for (more than the 1 s schedule), then 600 s asked for but capped at 30 s.
    assert_eq!(*sleeps.lock().unwrap(), [Duration::from_secs(7), Duration::from_secs(30)]);
    // Every retry sent the same conversation: the failed attempts left no duplicate message.
    let requests = transport.requests();
    assert_eq!(requests.len(), 4);
    for retry in &requests[2..] {
        assert_eq!(retry.body["messages"], requests[1].body["messages"]);
    }
    assert_eq!(requests[1].body["messages"].as_array().unwrap().len(), 3);
    assert_paired(agent.client().messages());
}

#[test]
fn anthropic_pause_turn_is_continued_transparently() {
    let transport = FakeTransport::new(vec![
        anthropic_turn("m1", json!([{"type": "text", "text": "Searching."}]), "pause_turn"),
        anthropic_turn("m2", json!([{"type": "text", "text": " Found it."}]), "end_turn"),
    ]);
    let mut client = AnthropicClient::new(AnthropicConfig::new("k", "claude-opus-5-5"), transport.clone());
    let turn = client.send(TurnInput::User { text: "go".into(), screenshot: None }).unwrap();
    assert_eq!((turn.text.as_str(), turn.stop), ("Searching. Found it.", TurnStop::EndTurn));
    assert_eq!(turn.usage.output_tokens, 10);
    let requests = transport.requests();
    // The continuation re-sends the conversation with the paused assistant turn and nothing new.
    let second = requests[1].body["messages"].as_array().unwrap();
    assert_eq!(second.len(), 2);
    assert_eq!(second[1]["role"], "assistant");
    assert_eq!(client.messages().len(), 3);
}

#[test]
fn cache_breakpoints_never_exceed_four() {
    let mut config = AnthropicConfig::new("k", "claude-opus-5-5");
    config.system = Some("Be careful.".into());
    config.extra_tools.push(ToolDefinition::Other(json!({
        "name": "lookup", "input_schema": {"type": "object"}, "cache_control": {"type": "ephemeral"}
    })));
    let mut messages = Vec::new();
    for i in 0..5 {
        messages.push(
            json!({"role": "assistant", "content": [tool_use(&format!("t{i}"), "screenshot", json!({}))]}),
        );
        messages.push(json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": format!("t{i}"), "toolset_name": "computer", "content": "OK"}]}));
    }
    let request = cu_agent::anthropic::build_request(&config, &messages);
    let count = request.body.to_string().matches("cache_control").count();
    assert_eq!(count, 4, "system + caller's tool marker + two tool results");
}

#[test]
fn context_budget_prunes_when_allowed_and_stops_when_append_only() {
    let screenshot_turns = |n: usize| {
        let mut bodies = Vec::new();
        for i in 0..n {
            bodies.push(anthropic_turn(
                &format!("m{i}"),
                json!([tool_use(&format!("s{i}"), "screenshot", json!({}))]),
                "tool_use",
            ));
        }
        bodies.push(done("end"));
        bodies
    };
    // A model whose history may be edited: images are pruned to stay under the limit.
    let transport = FakeTransport::new(screenshot_turns(6));
    let mut config = AnthropicConfig::new("k", "claude-opus-4-7");
    config.max_images = 3;
    let mut client = AnthropicClient::new(config, transport.clone());
    client.history_policy = HistoryPolicy::Prune { keep_last: 2, every_turns: 100 };
    let (_mock, executor, _) = rig(loop_config());
    let mut agent = Agent::new(client, executor).with_sleeper(|_| {});
    let outcome = agent.run("look").unwrap();
    assert_eq!(outcome.stop, StopReason::Completed);
    for request in transport.requests() {
        assert!(request.body.to_string().matches("\"type\":\"image\"").count() <= 3);
    }
    let messages = agent.client().messages();
    assert!(messages.iter().any(|m| m.to_string().contains(PRUNED_TEXT)));
    assert_paired(messages);

    // An append-only model: the run ends cleanly instead of sending an invalid request.
    let transport = FakeTransport::new(screenshot_turns(6));
    let mut config = AnthropicConfig::new("k", "claude-opus-5-5");
    config.max_images = 3;
    let client = AnthropicClient::new(config, transport.clone());
    assert_eq!(client.history_policy, HistoryPolicy::AppendOnly);
    let (_mock, executor, _) = rig(loop_config());
    let mut agent = Agent::new(client, executor).with_sleeper(|_| {});
    let outcome = agent.run("look").unwrap();
    assert!(
        matches!(outcome.stop, StopReason::ContextBudget(ref why) if why.contains("images")),
        "{:?}",
        outcome.stop
    );
    // Nothing was pruned and the last (refused) input was not kept.
    assert!(!agent.client().messages().iter().any(|m| m.to_string().contains(PRUNED_TEXT)));
    assert_paired(&agent.client().messages()[..agent.client().messages().len() - 1]);

    // A token budget works the same way.
    let transport = FakeTransport::new(screenshot_turns(2));
    let mut config = AnthropicConfig::new("k", "claude-opus-5-5");
    config.max_context_tokens = Some(1_000);
    let client = AnthropicClient::new(config, transport);
    let (_mock, executor, _) = rig(loop_config());
    let mut agent = Agent::new(client, executor).with_sleeper(|_| {});
    assert!(matches!(agent.run("look").unwrap().stop, StopReason::ContextBudget(_)));
}

#[test]
fn openai_stop_reasons() {
    let transport = FakeTransport::new(vec![
        json!({"id": "r1", "status": "incomplete", "incomplete_details": {"reason": "content_filter"}, "output": []}),
        json!({"id": "r2", "status": "incomplete", "incomplete_details": {"reason": "max_output_tokens"}, "output": []}),
        json!({"id": "r3", "status": "completed", "output": [{"type": "message", "role": "assistant",
            "content": [{"type": "refusal", "refusal": "I can't help with that."}]}]}),
        json!({"id": "r4", "status": "failed", "error": {"code": "server_error", "message": "boom"}, "output": []}),
    ]);
    let mut client = OpenAiClient::new(OpenAiConfig::new("k", "gpt-6.2-sol"), transport);
    let mut next = || client.send(TurnInput::User { text: "x".into(), screenshot: None });
    assert_eq!(next().unwrap().stop, TurnStop::Refusal(Some("content_filter".into())));
    assert_eq!(next().unwrap().stop, TurnStop::MaxTokens);
    let refused = next().unwrap();
    assert_eq!((refused.stop, refused.text.as_str()), (TurnStop::Refusal(None), "I can't help with that."));
    assert!(matches!(next(), Err(AgentError::Api { message, .. }) if message == "server_error: boom"));
}

#[test]
fn gemini_continuation_status_and_retry_hints() {
    let transport = FakeTransport::new(vec![
        json!({"id": "i1", "status": "requires_continuation", "continuation_token": "tok-1",
               "steps": [{"type": "model_output", "content": [{"type": "text", "text": "Part one."}]}],
               "usage": {"total_input_tokens": 10, "total_output_tokens": 3}}),
        json!({"id": "i2", "status": "incomplete",
               "steps": [{"type": "model_output", "content": [{"type": "text", "text": "Part two."}]}],
               "usage": {"total_input_tokens": 4, "total_output_tokens": 2}}),
    ]);
    let mut client = GeminiClient::new(GeminiConfig::new("k", gemini::DEFAULT_MODEL), transport.clone());
    let turn = client.send(TurnInput::User { text: "go".into(), screenshot: None }).unwrap();
    assert_eq!((turn.text.as_str(), turn.stop), ("Part one. Part two.", TurnStop::MaxTokens));
    assert_eq!(turn.usage.output_tokens, 5);
    let second = &transport.requests()[1].body;
    assert_eq!(
        (&second["continuation_token"], &second["previous_interaction_id"]),
        (&json!("tok-1"), &json!("i1"))
    );
    assert!(second.get("input").is_none());
    assert_eq!(client.previous_interaction_id(), Some("i2"));

    // A 429 with Google's RetryInfo detail is surfaced as a retry hint.
    let transport = FakeTransport::default();
    transport.push(
        429,
        json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "message": "quota",
            "details": [{"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": "3s"}]}}),
        &[],
    );
    let mut client = GeminiClient::new(GeminiConfig::new("k", gemini::DEFAULT_MODEL), transport);
    let err = client.send(TurnInput::User { text: "go".into(), screenshot: None }).unwrap_err();
    assert!(err.is_retryable());
    assert_eq!(client.retry_after(), Some(Duration::from_secs(3)));
}

#[test]
fn gemini_turn_shares_one_screenshot_and_releases_held_keys_at_the_end() {
    let transport = FakeTransport::new(vec![
        json!({"id": "i1", "status": "requires_action", "steps": [
            {"type": "function_call", "id": "c1", "name": "key_down", "arguments": {"key": "Shift"}},
            {"type": "function_call", "id": "c2", "name": "click", "arguments": {"x": 100, "y": 100}},
            {"type": "function_call", "id": "c3", "name": "mouse_down", "arguments": {"x": 200, "y": 200}}]}),
        json!({"id": "i2", "status": "completed", "steps": [{"type": "model_output", "content": [{"type": "text", "text": "ok"}]}]}),
    ]);
    let client = GeminiClient::new(GeminiConfig::new("k", gemini::DEFAULT_MODEL), transport.clone());
    let (mock, executor, _) = rig(ExecutorConfig { policy: ScalePolicy::gemini(), ..loop_config() });
    let events = Arc::new(Mutex::new(Vec::new()));
    let log = events.clone();
    let mut agent = Agent::new(client, executor).with_recorder(move |event: &TranscriptEvent<'_>| {
        log.lock().unwrap().push(match event {
            TranscriptEvent::RunStarted { .. } => "start".to_string(),
            TranscriptEvent::Request { step, .. } => format!("request {step}"),
            TranscriptEvent::Response { step, .. } => format!("response {step}"),
            TranscriptEvent::ToolResult { call, .. } => format!("result {}", call.name()),
            TranscriptEvent::Released { held_keys, held_buttons } => {
                format!("released {held_keys}+{held_buttons}")
            }
            TranscriptEvent::Observed { step, .. } => format!("observed {step}"),
            TranscriptEvent::RunFinished { .. } => "finished".to_string(),
            _ => "other".to_string(),
        });
    });
    mock.take_events();
    let outcome = agent.run("shift-click").unwrap();
    assert_eq!(outcome.stop, StopReason::Completed);
    // One screenshot shared by all three results.
    let input = transport.requests()[1].body["input"].clone();
    let images: Vec<&Value> = input.as_array().unwrap().iter().map(|r| &r["result"][1]["data"]).collect();
    assert_eq!(images.len(), 3);
    assert!(images.iter().all(|d| *d == images[0] && d.is_string()));
    // The model never released Shift or the button; the run's end did, button first.
    let events_seen = mock.events();
    let tail = &events_seen[events_seen.len() - 2..];
    assert!(matches!(tail[0], InputEvent::MouseUp { button: MouseButton::Left, .. }));
    assert_eq!(tail[1], InputEvent::KeyUp { key: Key::Shift, modifiers: Modifiers::NONE });
    assert!(agent.executor().held_input().0.is_empty());
    assert_eq!(
        *events.lock().unwrap(),
        [
            "start",
            "request 1",
            "response 1",
            "result key_down",
            "result click",
            "result mouse_down",
            "observed 1",
            "request 2",
            "response 2",
            "released 1+1",
            "finished"
        ]
    );
}

#[test]
fn interrupt_during_a_long_wait_stops_without_leaving_keys_down() {
    let transport = FakeTransport::new(vec![anthropic_turn(
        "m1",
        json!([tool_use("h", "hold_key", json!({"text": "shift", "duration": 20}))]),
        "tool_use",
    )]);
    let client = AnthropicClient::new(AnthropicConfig::new("k", "claude-opus-5-5"), transport);
    let (mock, executor, sleeps) = rig(loop_config());
    let mut agent = Agent::new(client, executor).with_sleeper(|_| {});
    let flag = agent.interrupt_handle();
    // The executor's sleeper raises the interrupt after the first slice of the hold.
    let trip = flag.clone();
    let executor = agent.executor_mut().clone().with_sleeper(move |d| {
        sleeps.lock().unwrap().push(d);
        trip.store(true, Ordering::Relaxed);
    });
    *agent.executor_mut() = executor;
    let outcome = agent.run("hold").unwrap();
    assert_eq!(outcome.stop, StopReason::Interrupted);
    let events = mock.events();
    assert_eq!(events.first(), Some(&InputEvent::KeyDown { key: Key::Shift, modifiers: Modifiers::NONE }));
    assert_eq!(events.last(), Some(&InputEvent::KeyUp { key: Key::Shift, modifiers: Modifiers::NONE }));
}

#[test]
fn stuck_detection_warns_then_can_stop() {
    let same = || {
        anthropic_turn("m", json!([tool_use("t", "left_click", json!({"coordinate": [5, 5]}))]), "tool_use")
    };
    let transport = FakeTransport::new(vec![same(), same(), same(), done("end")]);
    let client = AnthropicClient::new(AnthropicConfig::new("k", "claude-opus-5-5"), transport.clone());
    let (_mock, executor, _) = rig(ExecutorConfig { screenshot_after_actions: true, ..quiet_config() });
    let mut agent = Agent::new(client, executor).with_sleeper(|_| {}).detect_stuck(StuckPolicy::default());
    assert_eq!(agent.run("click").unwrap().stop, StopReason::Completed);
    let requests = transport.requests();
    let note_in =
        |i: usize| requests[i].body["messages"].to_string().contains("not having the intended effect");
    assert!(!note_in(2), "two repeats are not yet stuck");
    assert!(note_in(3), "the third identical, ineffective turn gets the note");

    let transport = FakeTransport::new(vec![same(), same(), same(), done("end")]);
    let client = AnthropicClient::new(AnthropicConfig::new("k", "claude-opus-5-5"), transport);
    let (_mock, executor, _) = rig(ExecutorConfig { screenshot_after_actions: true, ..quiet_config() });
    let mut agent = Agent::new(client, executor)
        .with_sleeper(|_| {})
        .detect_stuck(StuckPolicy { repeats: 2, action: StuckAction::Stop });
    let outcome = agent.run("click").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::Stuck, 2));
}

#[test]
fn notes_reach_openai_as_a_message() {
    let (_mock, mut executor, _) = rig(quiet_config());
    let call: ToolCall = ToolCall::OpenAi(
        serde_json::from_value(json!({"type": "computer_call", "call_id": "c", "pending_safety_checks": [],
            "actions": [{"type": "screenshot"}]}))
        .unwrap(),
    );
    let mut output = executor.execute(&call, false);
    assert!(matches!(output.payload, OutputPayload::OpenAi(_)) && !output.is_error());
    output.add_note("Heads up.");
    let transport = FakeTransport::new(vec![json!({"id": "r", "status": "completed", "output": []})]);
    let mut client = OpenAiClient::new(OpenAiConfig::new("k", "gpt-6.2-sol"), transport.clone());
    client.send(TurnInput::ToolOutputs(vec![output])).unwrap();
    let input = &transport.requests()[0].body["input"];
    assert_eq!(input[1]["content"][0]["text"], "Heads up.");
}

#[test]
fn unchanged_screens_are_not_resent_where_the_provider_allows() {
    let config = ExecutorConfig { skip_unchanged: true, screenshot_after_actions: true, ..quiet_config() };
    let (_mock, mut executor, _) = rig(config);
    let shot = |id: &str| -> ToolCall {
        ToolCall::Anthropic(
            serde_json::from_value(json!({"type": "tool_use", "id": id, "name": "screenshot", "toolset_name": "computer", "input": {}}))
                .unwrap(),
        )
    };
    // The first screenshot is sent; the identical second one is replaced by a note.
    let first = executor.execute_batch(&[shot("a")]);
    assert_eq!(first[0].to_json()["content"][0]["type"], "image");
    let second = executor.execute_batch(&[shot("b")]);
    let content = second[0].to_json()["content"].clone();
    assert_eq!(content, json!([{"type": "text", "text": cu_agent::exec::UNCHANGED_TEXT}]));
    assert!(second[0].observation.as_ref().unwrap().change.is_unchanged());

    // Gemini says so in the JSON instead of attaching the image.
    let call = ToolCall::Gemini(
        serde_json::from_value(json!({"id": "g", "name": "take_screenshot", "arguments": {}})).unwrap(),
    );
    let out = executor.execute_batch(&[call]);
    let OutputPayload::Gemini(result) = &out[0].payload else { panic!() };
    assert!(!result.has_image());
    assert_eq!(out[0].to_json()["result"][0]["text"], r#"{"screen_unchanged":true}"#);

    // OpenAI always needs the image.
    let call = ToolCall::OpenAi(
        serde_json::from_value(json!({"type": "computer_call", "call_id": "c", "pending_safety_checks": [], "actions": [{"type": "screenshot"}]}))
            .unwrap(),
    );
    let out = executor.execute_batch(&[call]);
    assert!(out[0].to_json()["output"]["image_url"].as_str().unwrap().len() > "data:image/png;base64,".len());
}
