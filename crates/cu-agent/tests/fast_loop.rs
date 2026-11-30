//! The request-side and streaming machinery of the fast path, against a scripted transport:
//! incrementally assembled request bodies, tool calls run while the reply is still streaming,
//! broken streams, and server-side message threads.

mod common;

use std::sync::{Arc, Mutex};

use common::{click, px, quiet_config, rig};
use cu_agent::anthropic::{self, AnthropicClient, AnthropicConfig, ToolDefinition, THREADS_BETA};
use cu_agent::scripted::{self, ScriptedTransport};
use cu_agent::{Agent, ExecutorConfig, Limits, StopReason, TranscriptEvent};
use cu_core::{Modifiers, MouseButton};
use serde_json::{json, Value};

fn config() -> ExecutorConfig {
    ExecutorConfig { screenshot_after_actions: true, ..quiet_config() }
}

fn click_call(id: &str, x: u32, y: u32) -> Value {
    scripted::computer_call(id, "left_click", json!({"coordinate": [x, y]}))
}

fn done(id: &str) -> Value {
    scripted::message(id, json!([{"type": "text", "text": "Done."}]), "end_turn")
}

fn no_sleep(limits: Limits) -> Limits {
    Limits { retry_backoff: std::time::Duration::ZERO, ..limits }
}

/// The body the client assembles from its serialized history is, as JSON, exactly what the
/// reference builder produces for the same conversation — cache breakpoints included — for
/// every turn of a run, with and without a system prompt.
#[test]
fn assembled_bodies_match_the_reference_builder() {
    for (system, marked_tool) in [(None, false), (Some("You control a Mac."), false), (None, true)] {
        let transport = ScriptedTransport::new();
        transport.keep_bodies(true);
        for i in 0..6 {
            let calls =
                json!([click_call(&format!("a{i}"), 10 + i, 20), click_call(&format!("b{i}"), 30, 40 + i)]);
            transport.push_json(&scripted::message(&format!("m{i}"), calls, "tool_use"));
        }
        transport.push_json(&done("end"));
        let mut client_config = AnthropicConfig::new("k", anthropic::DEFAULT_MODEL);
        client_config.system = system.map(str::to_string);
        if marked_tool {
            client_config.extra_tools = vec![ToolDefinition::Other(json!({
                "name": "lookup", "description": "d", "input_schema": {"type": "object"},
                "cache_control": {"type": "ephemeral"}}))];
        }
        let (_mock, executor, _) = rig(config());
        let mut agent = Agent::new(AnthropicClient::new(client_config.clone(), transport.clone()), executor);
        assert_eq!(agent.run("go").unwrap().stop, StopReason::Completed);

        let log = transport.log();
        assert_eq!(log.len(), 7);
        let messages = agent.client().messages();
        for (i, record) in log.iter().enumerate() {
            // Request i was sent when the conversation held the task plus i full turns.
            let reference = anthropic::build_request(&agent.client().config, &messages[..2 * i + 1]);
            assert_eq!(record.body.as_ref().unwrap(), &reference.body, "request {i}, system {system:?}");
            assert_eq!(record.headers, reference.headers);
            // The client handed the transport bytes: nothing was serialized on the way out.
            assert!(record.serialize.is_zero());
        }
        // Breakpoints never exceed the API's four.
        let last = log.last().unwrap().body.as_ref().unwrap().to_string();
        assert!(last.matches("cache_control").count() <= 4, "{}", last.matches("cache_control").count());
    }
}

/// With a streamed reply, each call runs when its block closes: the first click has already
/// reached the machine while the transport is still delivering the second call's input.
#[test]
fn calls_run_while_the_reply_is_still_streaming() {
    let transport = ScriptedTransport::new();
    let turn = scripted::message(
        "m1",
        json!([{"type": "text", "text": "Two clicks."}, click_call("a", 100, 120), click_call("b", 300, 320)]),
        "tool_use",
    );
    transport.push_stream(scripted::sse_events(&turn));
    transport.push_stream(scripted::sse_events(&done("m2")));
    let (mock, executor, _) = rig(config());
    let seen: Arc<Mutex<Vec<(usize, usize)>>> = Arc::default();
    transport.on_chunk({
        let (seen, mock) = (seen.clone(), mock.clone());
        move |request, chunk| {
            if request == 0 {
                seen.lock().unwrap().push((chunk, mock.events().len()));
            }
        }
    });
    let mut client_config = AnthropicConfig::new("k", anthropic::DEFAULT_MODEL);
    client_config.stream = true;
    let order: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = order.clone();
    let mut agent = Agent::new(AnthropicClient::new(client_config, transport.clone()), executor)
        .with_recorder(move |event: &TranscriptEvent<'_>| {
            let name = match event {
                TranscriptEvent::Response { .. } => "response",
                TranscriptEvent::ToolResult { .. } => "result",
                TranscriptEvent::Observed { .. } => "observed",
                _ => return,
            };
            log.lock().unwrap().push(name.to_string());
        });
    let outcome = agent.run("go").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::Completed, 2));
    assert_eq!(
        mock.events(),
        [
            click(px(100, 120), MouseButton::Left, 1, Modifiers::NONE),
            click(px(300, 320), MouseButton::Left, 1, Modifiers::NONE)
        ]
        .concat()
    );
    // Events per click: move, down, up. The stream is: message_start, text (3 events), call a
    // (start, 2 deltas, stop), call b (start, 2 deltas, stop), message_delta, message_stop.
    let seen = seen.lock().unwrap().clone();
    let events_before = |chunk: usize| seen.iter().find(|(c, _)| *c == chunk).unwrap().1;
    assert_eq!(events_before(7), 0, "nothing runs before call a's block closes");
    assert_eq!(events_before(8), 3, "call a ran before call b began to arrive");
    assert_eq!(events_before(12), 6, "call b ran before the message ended");
    // The transcript still reads reply, results, observation.
    assert_eq!(*order.lock().unwrap(), ["response", "result", "result", "observed", "response"]);
    // Both results went back in one message, the screenshot on the last.
    assert!(transport.log().iter().all(|r| r.streamed));
    let results = agent.client().messages()[2]["content"].as_array().unwrap().clone();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["tool_use_id"], "a");
    assert_eq!(results[1]["content"].as_array().unwrap().last().unwrap()["type"], "image");

    // Turned off, the same stream runs nothing until the reply is complete.
    let transport = ScriptedTransport::new();
    transport.push_stream(scripted::sse_events(&turn));
    transport.push_stream(scripted::sse_events(&done("m2")));
    let (mock, executor, _) = rig(config());
    let late: Arc<Mutex<Vec<usize>>> = Arc::default();
    transport.on_chunk({
        let (late, mock) = (late.clone(), mock.clone());
        move |request, _| {
            if request == 0 {
                late.lock().unwrap().push(mock.events().len());
            }
        }
    });
    let mut client_config = AnthropicConfig::new("k", anthropic::DEFAULT_MODEL);
    client_config.stream = true;
    let mut agent = Agent::new(AnthropicClient::new(client_config, transport), executor)
        .with_execute_while_streaming(false);
    agent.run("go").unwrap();
    assert!(late.lock().unwrap().iter().all(|n| *n == 0));
    assert_eq!(mock.events().len(), 6);
}

/// A stream that dies before any call was delivered is retried from scratch; one that dies
/// after a call ran is not (the click must not happen twice): the turn continues with the
/// blocks that completed.
#[test]
fn broken_streams_are_retried_only_when_nothing_ran() {
    let turn =
        scripted::message("m1", json!([click_call("a", 100, 120), click_call("b", 300, 320)]), "tool_use");
    let events = scripted::sse_events(&turn);
    let mut client_config = AnthropicConfig::new("k", anthropic::DEFAULT_MODEL);
    client_config.stream = true;

    // Dies inside call a's input: nothing ran, so the request is sent again.
    let transport = ScriptedTransport::new();
    transport.push_broken_stream(events.clone(), 3);
    transport.push_stream(events.clone());
    transport.push_stream(scripted::sse_events(&done("m2")));
    let (mock, executor, _) = rig(config());
    let mut agent = Agent::new(AnthropicClient::new(client_config.clone(), transport.clone()), executor)
        .with_limits(no_sleep(Limits::default()))
        .with_sleeper(|_| {});
    let outcome = agent.run("go").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::Completed, 2));
    assert_eq!(transport.log().len(), 3);
    assert_eq!(mock.events().len(), 6, "each click exactly once");

    // Dies after call a's block closed (events 0..=4 delivered): a ran, b never arrived.
    let transport = ScriptedTransport::new();
    transport.keep_bodies(true);
    transport.push_broken_stream(events.clone(), 6);
    transport.push_stream(scripted::sse_events(&done("m2")));
    let (mock, executor, _) = rig(config());
    let mut agent =
        Agent::new(AnthropicClient::new(client_config, transport.clone()), executor).with_sleeper(|_| {});
    let outcome = agent.run("go").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::Completed, 2));
    assert_eq!(mock.events(), click(px(100, 120), MouseButton::Left, 1, Modifiers::NONE));
    let log = transport.log();
    assert_eq!(log.len(), 2, "the broken request was not repeated");
    let messages = log[1].body.as_ref().unwrap()["messages"].as_array().unwrap().clone();
    // The assistant turn holds only the call that completed, answered by one result.
    assert_eq!(messages[1]["content"].as_array().unwrap().len(), 1);
    assert_eq!(messages[1]["content"][0]["id"], "a");
    assert_eq!(messages[1]["content"][0]["input"], json!({"coordinate": [100, 120]}));
    assert_eq!(messages[2]["content"].as_array().unwrap().len(), 1);
    assert_eq!(messages[2]["content"][0]["tool_use_id"], "a");
}

fn thread_error(code: &str) -> String {
    json!({"type": "error", "error": {"type": "not_found_error", "message": "no such thread",
           "details": {"error_code": code}}})
    .to_string()
}

/// With threads on, the first request creates a thread and every later one sends only the new
/// messages, without `system` or `tools`; a lost thread is replayed in full; a thread lost
/// again right after a replay turns threads off for the conversation.
#[test]
fn message_threads_send_only_the_new_tail_and_recover() {
    let transport = ScriptedTransport::new();
    transport.keep_bodies(true);
    let turn = |i: u32| {
        scripted::message(&format!("m{i}"), json!([click_call(&format!("c{i}"), 50 + i, 60)]), "tool_use")
    };
    transport.push_json(&turn(1)); // create
    transport.push_json(&turn(2)); // continue from m1
    transport.push_status(404, thread_error("thread_not_found")); // continue from m2 fails
    transport.push_json(&turn(3)); // replay (create)
    transport.push_status(404, thread_error("thread_not_found")); // continue from m3 fails again
    transport.push_json(&turn(4)); // plain from now on
    transport.push_json(&done("end")); // plain
    let mut client_config = AnthropicConfig::new("k", anthropic::DEFAULT_MODEL);
    client_config.system = Some("You control a Mac.".into());
    client_config.threads = true;
    let (mock, executor, _) = rig(config());
    let mut agent = Agent::new(AnthropicClient::new(client_config, transport.clone()), executor);
    let outcome = agent.run("go").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::Completed, 5));
    assert_eq!(mock.events().len(), 12, "four clicks, none repeated by the recoveries");

    let log = transport.log();
    let body = |i: usize| log[i].body.clone().unwrap();
    let count = |i: usize| body(i)["messages"].as_array().unwrap().len();
    assert!(log
        .iter()
        .all(|r| r.headers.iter().any(|(n, v)| n == "anthropic-beta" && v.contains(THREADS_BETA))));
    // Create: everything, plus the automatic cache breakpoint.
    assert_eq!(body(0)["thread"], json!({"type": "create"}));
    assert_eq!(body(0)["cache_control"], json!({"type": "ephemeral"}));
    assert!(body(0).get("system").is_some() && body(0).get("tools").is_some());
    // Continue: only the tool results, no system or tools, no breakpoints on blocks.
    assert_eq!(body(1)["thread"], json!({"type": "continue", "previous_message_id": "m1"}));
    assert_eq!(count(1), 1);
    assert_eq!(body(1)["messages"][0]["content"][0]["type"], "tool_result");
    assert!(body(1).get("system").is_none() && body(1).get("tools").is_none());
    assert_eq!(body(1).to_string().matches("cache_control").count(), 1);
    assert!(log[1].bytes < log[0].bytes + 2048, "a continue request carries one turn, not the history");
    // Lost: the same turn again as a full replay.
    assert_eq!(body(2)["thread"]["previous_message_id"], "m2");
    assert_eq!(body(3)["thread"], json!({"type": "create"}));
    assert_eq!(count(3), 5);
    // Lost right after the replay: no thread from here on, breakpoints back on blocks.
    assert_eq!(body(4)["thread"]["previous_message_id"], "m3");
    assert!(body(5).get("thread").is_none() && body(5).get("cache_control").is_none());
    assert_eq!(count(5), 7);
    assert!(body(6).get("thread").is_none());
    assert_eq!(count(6), 9);
    assert_eq!(
        body(6),
        anthropic::build_request(&agent.client().config, &agent.client().messages()[..9]).body
    );
}

/// `thread_unsupported_request` on the create request means plain requests from the start.
#[test]
fn unsupported_threads_fall_back_at_once() {
    let transport = ScriptedTransport::new();
    transport.keep_bodies(true);
    transport.push_status(400, thread_error("thread_unsupported_request"));
    transport.push_json(&done("end"));
    let mut client_config = AnthropicConfig::new("k", anthropic::DEFAULT_MODEL);
    client_config.threads = true;
    let (_mock, executor, _) = rig(config());
    let mut agent = Agent::new(AnthropicClient::new(client_config, transport.clone()), executor);
    assert_eq!(agent.run("go").unwrap().steps, 1);
    let log = transport.log();
    assert_eq!(log.len(), 2);
    assert!(log[1].body.as_ref().unwrap().get("thread").is_none());
}

/// `speed` and the fast preset reach the wire.
#[test]
fn fast_preset_and_speed() {
    let mut fast = AnthropicConfig::fast("k", anthropic::DEFAULT_MODEL);
    assert!(fast.stream && fast.cache && !fast.disable_parallel_tool_use);
    fast.speed = Some("fast".into());
    let body = anthropic::build_request(&fast, &[]).body;
    assert_eq!(body["speed"], "fast");
    assert_eq!(body["stream"], true);
    assert!(body["system"][0]["text"].as_str().unwrap().contains("as few turns as you can"));
    assert_eq!(body["system"][0]["cache_control"], json!({"type": "ephemeral"}));
    assert!(body.get("tool_choice").is_none(), "parallel tool use stays on");
}

/// The fast agent: one streamed model turn carries a whole scripted flow addressed by text,
/// with no observation turn before it and no verification turn after it.
#[test]
fn fast_agent_runs_a_scripted_flow_in_one_turn() {
    use cu_agent::fast;
    use cu_core::mock::InputEvent;
    use cu_core::ElementId;

    let transport = ScriptedTransport::new();
    transport.keep_bodies(true);
    let script = scripted::custom_call(
        "s1",
        fast::ACT,
        json!({"actions": [
            {"set": {"text": "Name", "role": "textfield"}, "value": "Ada"},
            {"click": "OK", "wait_for": {"label": "Name", "value": "ada"}}]}),
    );
    transport.push_stream(scripted::sse_events(&scripted::message("m1", json!([script]), "tool_use")));
    transport.push_stream(scripted::sse_events(&done("m2")));
    let (mock, executor, _) = rig(config());
    let mut agent = fast::anthropic_agent(
        AnthropicConfig::fast("k", anthropic::DEFAULT_MODEL),
        transport.clone(),
        executor,
    );
    let outcome = agent.run("Enter Ada as the name and confirm").unwrap();
    assert_eq!((outcome.stop, outcome.steps), (StopReason::Completed, 2));
    assert_eq!(
        mock.events(),
        [
            InputEvent::SetValue { id: ElementId::new("mock:field"), value: "Ada".into() },
            InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() }
        ]
    );
    let log = transport.log();
    let first = log[0].body.as_ref().unwrap();
    let names: Vec<&str> =
        first["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names, fast::NAMES);
    assert_eq!(first["tools"][0]["type"], "computer_toolset_20260801");
    // The task message already carries the UI as marks (and the screenshot).
    let task = first["messages"][0]["content"][0]["text"].as_str().unwrap();
    assert!(task.starts_with("Enter Ada as the name and confirm\n\nThe UI right now"), "{task}");
    assert!(task.contains("button \"OK\"") && task.contains("textfield \"Name\""), "{task}");
    let system = first["system"][0]["text"].as_str().unwrap();
    assert!(system.contains("`act`") && system.contains("computer tool"));
    // The script's result went back as text: what was done and what changed.
    let result = &log[1].body.as_ref().unwrap()["messages"][2]["content"][0];
    assert_eq!(result["tool_use_id"], "s1");
    assert!(result.get("is_error").is_none());
    assert!(result["content"][0]["text"].as_str().unwrap().starts_with("ok: 2 action(s) done"));

    // A caller's own system prompt is kept, and the fast tools are not declared twice.
    let mut own = AnthropicConfig::fast("k", anthropic::DEFAULT_MODEL);
    own.system = Some("House rules.".into());
    own.extra_tools = fast::anthropic_tools();
    own.include_computer_tool = false;
    let (_mock, executor, _) = rig(config());
    let agent = fast::anthropic_agent(own, ScriptedTransport::new(), executor);
    assert_eq!(agent.client().config.system.as_deref(), Some("House rules."));
    assert_eq!(agent.client().config.extra_tools.len(), 4);
}

/// A reply the provider's classifiers cut off: the run ends as refused. Calls that had already
/// streamed in whole have run (that is the documented trade of running calls early), and with
/// early execution off none has.
#[test]
fn a_refusal_ends_the_run_whatever_already_streamed() {
    let refused = scripted::message("m1", json!([click_call("a", 100, 120)]), "refusal");
    for (early, clicks) in [(true, 3), (false, 0)] {
        let transport = ScriptedTransport::new();
        transport.push_stream(scripted::sse_events(&refused));
        let mut client_config = AnthropicConfig::new("k", anthropic::DEFAULT_MODEL);
        client_config.stream = true;
        let (mock, executor, _) = rig(config());
        let seen: Arc<Mutex<Vec<usize>>> = Arc::default();
        let log = seen.clone();
        let mut agent = Agent::new(AnthropicClient::new(client_config, transport.clone()), executor)
            .with_execute_while_streaming(early)
            .on_step(move |step| log.lock().unwrap().push(step.outputs.len()));
        let outcome = agent.run("go").unwrap();
        assert_eq!(outcome.stop, StopReason::Refused(None));
        assert_eq!(mock.events().len(), clicks);
        assert_eq!(*seen.lock().unwrap(), [clicks / 3]);
        assert_eq!(transport.log().len(), 1);
    }
}
