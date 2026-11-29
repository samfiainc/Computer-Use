//! Golden tests for the pure request builders and tests for response and stream parsing, using
//! payloads taken from the providers' documentation.

mod common;

use common::fixture;
use cu_agent::anthropic::{self, AnthropicConfig, ToolDefinition};
use cu_agent::gemini::{self, GeminiConfig};
use cu_agent::openai::{self, OpenAiConfig};
use cu_agent::{AgentError, EncodedImage, HttpRequest, ImageSize, SseParser, ToolCall, Usage};
use serde_json::{json, Value};

fn tiny_image() -> EncodedImage {
    EncodedImage { media_type: "image/png", base64: "iVBORw0KGgo=".into(), size: ImageSize::new(1, 1) }
}

/// Compare a built request with a golden entry: method, URL, the exact header set, the body.
fn assert_golden(request: &HttpRequest, name: &str) {
    let golden = &fixture("golden/requests.json")[name];
    assert!(golden.is_object(), "no golden named {name}");
    assert_eq!(request.method, golden["method"], "{name}: method");
    assert_eq!(request.url, golden["url"], "{name}: url");
    let headers: Value =
        request.headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<serde_json::Map<_, _>>().into();
    assert_eq!(headers, golden["headers"], "{name}: headers");
    assert_eq!(request.body, golden["body"], "{name}: body\n{:#}", request.body);
}

fn golden_messages(name: &str) -> Vec<Value> {
    let mut messages = fixture("golden/requests.json")[name]["body"]["messages"].as_array().unwrap().clone();
    // The builder adds cache breakpoints itself; start from the conversation without them.
    fn strip(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.remove("cache_control");
                map.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    messages.iter_mut().for_each(strip);
    messages
}

#[test]
fn anthropic_request_goldens() {
    let mut config = AnthropicConfig::new("test-key", "claude-opus-5-5");
    config.system = Some("You control a Mac.".into());
    config.extra_tools = vec![ToolDefinition::text_editor(None), ToolDefinition::bash()];
    let messages = golden_messages("anthropic_toolset");
    let request = anthropic::build_request(&config, &messages);
    assert_golden(&request, "anthropic_toolset");
    assert!(request.header("anthropic-beta").is_none(), "the toolset needs no beta header");
    // Building is pure: the caller's history gains no cache markers.
    assert_eq!(messages, golden_messages("anthropic_toolset"));

    let mut legacy = AnthropicConfig::new("test-key", "claude-sonnet-4-6");
    legacy.display = ImageSize::new(1024, 768);
    assert_golden(
        &anthropic::build_request(&legacy, &golden_messages("anthropic_computer_20251124")),
        "anthropic_computer_20251124",
    );
}

#[test]
fn anthropic_request_options() {
    let mut config = AnthropicConfig::new("k", "claude-haiku-4-5");
    config.base_url = "https://proxy.example/".into();
    config.api_version = "2023-06-01".into();
    config.cache = false;
    config.zoom = false;
    config.system = Some("sys".into());
    config.betas = vec!["compact-2026-01-12".into(), "computer-use-2025-01-24".into()];
    config.effort = Some("high".into());
    config.thinking_display = Some("summarized".into());
    config.stream = true;
    config.disable_parallel_tool_use = true;
    config.max_tokens = 64000;
    config.extra_body.insert("fallbacks".into(), json!("default"));
    let request = anthropic::build_request(&config, &[json!({"role": "user", "content": "hi"})]);
    assert_eq!(request.url, "https://proxy.example/v1/messages");
    assert_eq!(request.header("anthropic-version"), Some("2023-06-01"));
    // The tool version's own beta comes first and is not duplicated.
    assert_eq!(request.header("anthropic-beta"), Some("computer-use-2025-01-24,compact-2026-01-12"));
    assert_eq!(
        request.body,
        json!({
            "model": "claude-haiku-4-5",
            "max_tokens": 64000,
            "system": "sys",
            "tools": [{"type": "computer_20250124", "name": "computer", "display_width_px": 1280, "display_height_px": 800}],
            "tool_choice": {"type": "auto", "disable_parallel_tool_use": true},
            "thinking": {"type": "adaptive", "display": "summarized"},
            "output_config": {"effort": "high"},
            "stream": true,
            "messages": [{"role": "user", "content": "hi"}],
            "fallbacks": "default"
        })
    );
}

#[test]
fn anthropic_cache_breakpoints_never_exceed_four() {
    let mut config = AnthropicConfig::new("k", "claude-opus-5-5");
    config.system = Some("sys".into());
    let mut messages = vec![json!({"role": "user", "content": [{"type": "text", "text": "go"}]})];
    for turn in 0..6 {
        messages.push(json!({"role": "assistant", "content": [
            {"type": "tool_use", "id": format!("a{turn}"), "name": "left_click", "toolset_name": "computer", "input": {}},
            {"type": "tool_use", "id": format!("b{turn}"), "name": "screenshot", "toolset_name": "computer", "input": {}}]}));
        messages.push(json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": format!("a{turn}"), "toolset_name": "computer", "content": "OK"},
            {"type": "tool_result", "tool_use_id": format!("b{turn}"), "toolset_name": "computer", "content": "OK"}]}));
    }
    let body = anthropic::build_request(&config, &messages).body;
    fn count(value: &Value) -> usize {
        match value {
            Value::Object(map) => {
                usize::from(map.contains_key("cache_control")) + map.values().map(count).sum::<usize>()
            }
            Value::Array(items) => items.iter().map(count).sum(),
            _ => 0,
        }
    }
    assert_eq!(count(&body), 4);
    // One on the system prompt, the rest on the last result of each of the three newest turns.
    let marked: Vec<&str> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["content"].as_array().unwrap())
        .filter(|b| b.get("cache_control").is_some())
        .map(|b| b["tool_use_id"].as_str().unwrap())
        .collect();
    assert_eq!(marked, ["b3", "b4", "b5"]);
    // Without a system prompt the breakpoint moves to the last tool definition.
    config.system = None;
    let body = anthropic::build_request(&config, &messages[..1]).body;
    assert_eq!(
        body["tools"][0],
        json!({"type": "computer_toolset_20260801", "cache_control": {"type": "ephemeral"}})
    );
}

/// The response from the documentation's quick start, plus the usual envelope fields.
fn anthropic_doc_response() -> Value {
    json!({
        "id": "msg_01UZ3bXcQH8mTqNhVfL9eK2p",
        "type": "message",
        "role": "assistant",
        "model": "claude-opus-5-5",
        "content": [
            {"type": "text", "text": "I'll open the web browser to find a picture of a cat."},
            {"type": "tool_use", "id": "toolu_01WkoTUvSHDzTBu2xnGk8Ep8", "name": "left_click", "toolset_name": "computer", "input": {"coordinate": [512, 742]}},
            {"type": "tool_use", "id": "toolu_017nJn3RgSCkTMwuZDb4uUov", "name": "screenshot", "toolset_name": "computer", "input": {}}
        ],
        "stop_reason": "tool_use",
        "stop_sequence": null,
        "usage": {"input_tokens": 5000, "output_tokens": 80, "cache_read_input_tokens": 4500, "cache_creation_input_tokens": 120}
    })
}

#[test]
fn anthropic_response_parsing() {
    let doc = anthropic_doc_response();
    let message = anthropic::parse_response(&doc.to_string()).unwrap();
    assert_eq!(message.text(), "I'll open the web browser to find a picture of a cat.");
    let calls = message.tool_uses().unwrap();
    assert_eq!(calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["left_click", "screenshot"]);
    assert!(calls.iter().all(|c| c.is_computer()));
    assert_eq!(message.stop_reason.as_deref(), Some("tool_use"));
    assert_eq!(
        Usage::from(&message.usage),
        Usage { input_tokens: 5000, output_tokens: 80, cached_input_tokens: 4500, cache_write_tokens: 120 }
    );
    // Nothing is lost: unknown envelope fields and raw content survive re-serialization.
    assert_eq!(serde_json::to_value(&message).unwrap(), doc);

    let refusal = json!({"id": "m", "content": [], "stop_reason": "refusal", "stop_details": {"type": "refusal", "category": "cyber"}});
    assert_eq!(
        anthropic::parse_response(&refusal.to_string()).unwrap().refusal_category().as_deref(),
        Some("cyber")
    );
    let error = r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#;
    assert!(
        matches!(anthropic::parse_response(error), Err(AgentError::Api { message, .. }) if message == "overloaded_error: Overloaded")
    );
    assert!(matches!(anthropic::parse_response("not json"), Err(AgentError::Parse { .. })));
}

fn sse(events: &[(&str, Value)]) -> String {
    events.iter().map(|(name, data)| format!("event: {name}\ndata: {data}\n\n")).collect()
}

#[test]
fn anthropic_stream_reassembles_the_message() {
    let stream = sse(&[
        (
            "message_start",
            json!({"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": "claude-opus-5-5", "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 472, "output_tokens": 2}}}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Open the "}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "browser."}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3hGgxBdjrkzLoky3dl1pkiMOYds"}}),
        ),
        ("content_block_stop", json!({"type": "content_block_stop", "index": 0})),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
        ),
        ("ping", json!({"type": "ping"})),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Okay"}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": ", clicking."}}),
        ),
        ("content_block_stop", json!({"type": "content_block_stop", "index": 1})),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "left_click", "toolset_name": "computer", "input": {}}}),
        ),
        // Toolset member inputs arrive as one complete delta; split deltas must work too.
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"coordinate\": [51"}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "2, 742]}"}}),
        ),
        ("content_block_stop", json!({"type": "content_block_stop", "index": 2})),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 3, "content_block": {"type": "tool_use", "id": "toolu_2", "name": "screenshot", "toolset_name": "computer", "input": {}}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 3, "delta": {"type": "some_future_delta", "x": 1}}),
        ),
        ("content_block_stop", json!({"type": "content_block_stop", "index": 3})),
        ("some_future_event", json!({"type": "some_future_event"})),
        (
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 89}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ]);
    let message = anthropic::parse_stream(&stream).unwrap();
    assert_eq!(
        message.content,
        [
            json!({"type": "thinking", "thinking": "Open the browser.", "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3hGgxBdjrkzLoky3dl1pkiMOYds"}),
            json!({"type": "text", "text": "Okay, clicking."}),
            json!({"type": "tool_use", "id": "toolu_1", "name": "left_click", "toolset_name": "computer", "input": {"coordinate": [512, 742]}}),
            json!({"type": "tool_use", "id": "toolu_2", "name": "screenshot", "toolset_name": "computer", "input": {}}),
        ]
    );
    assert_eq!((message.id.as_str(), message.stop_reason.as_deref()), ("msg_1", Some("tool_use")));
    assert_eq!((message.usage.input_tokens, message.usage.output_tokens), (472, 89));

    // A stream cut off before message_stop is an error, not a short message.
    let cut = &stream[..stream.find("event: message_delta").unwrap()];
    assert!(matches!(anthropic::parse_stream(cut), Err(AgentError::Protocol(_))));
    let failed = sse(&[(
        "error",
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}),
    )]);
    assert!(
        matches!(anthropic::parse_stream(&failed), Err(AgentError::Api { message, .. }) if message.contains("Overloaded"))
    );
    // Incremental use: events can be pushed as they arrive.
    let mut acc = anthropic::StreamAccumulator::new();
    let mut parser = SseParser::new();
    for chunk in stream.as_bytes().chunks(37) {
        for event in parser.push(std::str::from_utf8(chunk).unwrap()) {
            acc.push(&event).unwrap();
        }
    }
    assert_eq!(acc.finish().unwrap(), message);
}

#[test]
fn openai_request_goldens() {
    let config = OpenAiConfig::new("test-key", openai::DEFAULT_MODEL);
    let task = "Check whether the Filters panel is open.";
    assert_golden(&openai::build_request(&config, openai::user_input(task, None), None), "openai_first");
    let output = openai::ComputerCallOutput::new("call_abc123", &tiny_image(), Vec::new());
    let input = json!([serde_json::to_value(&output).unwrap()]);
    assert_golden(&openai::build_request(&config, input, Some("resp_abc123")), "openai_screenshot");
    let preview = OpenAiConfig::preview("test-key", 1024, 768);
    assert_golden(&openai::build_request(&preview, openai::user_input(task, None), None), "openai_preview");

    let mut config = config;
    config.instructions = Some("Be careful.".into());
    config.reasoning_effort = Some("low".into());
    config.prompt_cache_key = Some("agent-1".into());
    config.stream = true;
    config.extra_body.insert("store".into(), json!(true));
    let body = openai::build_request(&config, openai::user_input("hi", Some(&tiny_image())), None).body;
    assert_eq!(body["instructions"], "Be careful.");
    assert_eq!(body["reasoning"], json!({"effort": "low"}));
    assert_eq!(
        (&body["prompt_cache_key"], &body["stream"], &body["store"]),
        (&json!("agent-1"), &json!(true), &json!(true))
    );
    assert_eq!(
        body["input"][0]["content"][1],
        json!({"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgo=", "detail": "original"})
    );
}

#[test]
fn openai_response_and_stream_parsing() {
    // The batched computer_call from the guide, inside a response envelope.
    let response = json!({
        "id": "resp_1",
        "object": "response",
        "status": "completed",
        "output": [
            {"type": "reasoning", "id": "rs_1", "summary": []},
            {"type": "computer_call", "call_id": "call_002", "actions": [
                {"type": "click", "button": "left", "x": 405, "y": 157}, {"type": "type", "text": "penguin"}], "status": "completed"},
            {"type": "function_call", "id": "fc_1", "call_id": "call_fn", "name": "lookup", "arguments": "{\"q\": \"penguin\"}"},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Searching now."}]}
        ],
        "usage": {"input_tokens": 1000, "input_tokens_details": {"cached_tokens": 896}, "output_tokens": 40, "total_tokens": 1040}
    });
    let parsed = openai::parse_response(&response.to_string()).unwrap();
    assert_eq!(parsed.text(), "Searching now.");
    assert_eq!(
        parsed.usage(),
        Usage { input_tokens: 104, output_tokens: 40, cached_input_tokens: 896, cache_write_tokens: 0 }
    );
    let calls = parsed.tool_calls().unwrap();
    assert_eq!(calls.iter().map(ToolCall::name).collect::<Vec<_>>(), ["click+type", "lookup"]);
    assert_eq!(calls.iter().map(ToolCall::id).collect::<Vec<_>>(), ["call_002", "call_fn"]);
    assert_eq!(calls[1].custom().unwrap().input, json!({"q": "penguin"}));
    assert_eq!(serde_json::to_value(&parsed).unwrap(), response);

    let stream = sse(&[
        (
            "response.created",
            json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress", "output": []}}),
        ),
        ("response.output_text.delta", json!({"type": "response.output_text.delta", "delta": "Searching "})),
        ("response.output_text.delta", json!({"type": "response.output_text.delta", "delta": "now."})),
        (
            "response.output_item.done",
            json!({"type": "response.output_item.done", "output_index": 0, "item": response["output"][1]}),
        ),
        ("response.completed", json!({"type": "response.completed", "response": response})),
    ]);
    let mut acc = openai::StreamAccumulator::new();
    for event in SseParser::parse_all(&stream) {
        acc.push(&event).unwrap();
    }
    assert_eq!(acc.text, "Searching now.");
    assert_eq!(acc.finish().unwrap(), parsed);
    let cut = &stream[..stream.find("event: response.completed").unwrap()];
    assert!(matches!(openai::parse_stream(cut), Err(AgentError::Protocol(_))));
    let failed = sse(&[(
        "response.failed",
        json!({"type": "response.failed", "response": {"id": "r", "error": {"code": "server_error", "message": "boom"}}}),
    )]);
    assert!(
        matches!(openai::parse_stream(&failed), Err(AgentError::Api { message, .. }) if message == "server_error: boom")
    );
    let error = r#"{"error": {"message": "Invalid tool", "type": "invalid_request_error"}}"#;
    assert!(
        matches!(openai::parse_response(error), Err(AgentError::Api { message, .. }) if message == "invalid_request_error: Invalid tool")
    );
}

#[test]
fn gemini_request_goldens() {
    let config = GeminiConfig::new("test-key", gemini::DEFAULT_MODEL);
    let task = "Go to aistudio.google.com/docs and search for pricing.";
    assert_golden(
        &gemini::build_request(&config, gemini::user_input(task, Some(&tiny_image())), None),
        "gemini_first",
    );
    let result = json!([{
        "type": "function_result", "name": "click", "call_id": "call_1",
        "result": [{"type": "text", "text": "{}"}, {"type": "image", "data": "iVBORw0KGgo=", "mime_type": "image/png"}]
    }]);
    assert_golden(&gemini::build_request(&config, result, Some("v1_abc")), "gemini_function_result");

    let mut config = config;
    config.system_instruction = Some("Be careful.".into());
    config.stream = true;
    config.computer_tool.enable_prompt_injection_detection = Some(true);
    config
        .extra_tools
        .push(json!({"type": "function", "name": "yield_to_user", "parameters": {"type": "object"}}));
    config.extra_body.insert("generation_config".into(), json!({"thinking_level": "low"}));
    let body = gemini::build_request(&config, gemini::user_input("hi", None), None).body;
    assert_eq!(body["system_instruction"], "Be careful.");
    assert_eq!(
        body["tools"][0],
        json!({"type": "computer_use", "environment": "desktop", "enable_prompt_injection_detection": true})
    );
    assert_eq!(body["tools"][1]["name"], "yield_to_user");
    assert_eq!(
        (&body["stream"], &body["generation_config"]["thinking_level"]),
        (&json!(true), &json!("low"))
    );
    assert_eq!(body["input"], json!([{"type": "text", "text": "hi"}]));
}

#[test]
fn gemini_response_and_stream_parsing() {
    let response = json!({
        "id": "v1_abc",
        "object": "interaction",
        "status": "requires_action",
        "steps": [
            {"type": "thought", "signature": "thought_sig_abcd1234"},
            {"type": "function_call", "id": "call_1", "name": "click", "arguments": {"x": 450, "y": 120, "intent": "Click the search box to type the destination."}},
            {"type": "model_output", "content": [{"type": "text", "text": "Clicking the search box."}]}
        ],
        "usage": {"total_input_tokens": 700, "total_cached_tokens": 200, "total_output_tokens": 23, "total_thought_tokens": 49, "total_tokens": 772}
    });
    let parsed = gemini::parse_response(&response.to_string()).unwrap();
    assert_eq!(parsed.text(), "Clicking the search box.");
    let calls = parsed.function_calls().unwrap();
    assert_eq!((calls[0].name.as_str(), calls[0].id.as_deref()), ("click", Some("call_1")));
    assert_eq!(calls[0].intent(), Some("Click the search box to type the destination."));
    assert_eq!(
        parsed.usage(),
        Usage { input_tokens: 500, output_tokens: 72, cached_input_tokens: 200, cache_write_tokens: 0 }
    );
    assert_eq!(serde_json::to_value(&parsed).unwrap(), response);

    let data = |value: Value| format!("data: {value}\n\n");
    let stream = [
        data(json!({"event_type": "interaction.created", "interaction": {"id": "v1_abc", "status": "in_progress"}})),
        data(json!({"event_type": "step.start", "index": 0, "step": {"type": "function_call", "id": "call_1", "name": "click"}})),
        data(json!({"event_type": "step.delta", "index": 0, "delta": {"type": "arguments_delta", "arguments": "{\"x\": 450, "}})),
        data(json!({"event_type": "step.delta", "index": 0, "delta": {"type": "arguments_delta", "arguments": "\"y\": 120}"}})),
        data(json!({"event_type": "step.stop", "index": 0})),
        data(json!({"event_type": "step.start", "index": 1, "step": {"type": "model_output"}})),
        data(json!({"event_type": "step.delta", "index": 1, "delta": {"type": "text", "text": "Hello"}})),
        data(json!({"event_type": "step.delta", "index": 1, "delta": {"type": "text", "text": " there"}})),
        data(json!({"event_type": "step.delta", "index": 1, "delta": {"type": "thought_signature", "signature": "x"}})),
        data(json!({"event_type": "step.stop", "index": 1})),
        data(json!({"event_type": "interaction.status_update", "status": "requires_action"})),
        data(json!({"event_id": "evt_123", "event_type": "interaction.completed",
                    "interaction": {"id": "v1_abc", "status": "completed", "usage": {"total_input_tokens": 7, "total_output_tokens": 23}}})),
    ]
    .concat();
    let streamed = gemini::parse_stream(&stream).unwrap();
    assert_eq!(
        streamed.steps,
        [
            json!({"type": "function_call", "id": "call_1", "name": "click", "arguments": {"x": 450, "y": 120}}),
            json!({"type": "model_output", "content": [{"type": "text", "text": "Hello there"}]}),
        ]
    );
    assert_eq!(
        (streamed.id.as_str(), streamed.status.as_deref(), streamed.usage().output_tokens),
        ("v1_abc", Some("completed"), 23)
    );
    let cut = &stream[..stream.find("{\"event_id\"").unwrap() - 6];
    assert!(matches!(gemini::parse_stream(cut), Err(AgentError::Protocol(_))));
    let error = r#"{"error": {"code": 400, "message": "Invalid tool", "status": "INVALID_ARGUMENT"}}"#;
    assert!(
        matches!(gemini::parse_response(error), Err(AgentError::Api { message, .. }) if message == "Invalid tool")
    );
}
