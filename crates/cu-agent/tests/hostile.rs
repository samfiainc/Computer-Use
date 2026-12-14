//! What a broken or hostile provider response, and careless logging, must not be able to do:
//! leak an API key through `Debug`, or crash the process with an absurd stream event.
//! Nothing here opens a socket.

use cu_agent::anthropic::{self, AnthropicConfig};
use cu_agent::gemini::{self, GeminiConfig};
use cu_agent::openai::{self, OpenAiConfig};
use cu_agent::{AgentError, SseEvent, WireRequest};
use serde_json::json;

const KEY: &str = "sk-very-secret-key-123";

#[test]
fn debug_output_never_contains_the_api_key() {
    let anthropic = AnthropicConfig::new(KEY, anthropic::DEFAULT_MODEL);
    let openai = OpenAiConfig::new(KEY, openai::DEFAULT_MODEL);
    let gemini = GeminiConfig::new(KEY, gemini::DEFAULT_MODEL);
    let messages = [json!({"role": "user", "content": "hi"})];
    let requests = [
        anthropic::build_request(&anthropic, &messages),
        openai::build_request(&openai, json!("hi"), None),
        gemini::build_request(&gemini, json!("hi"), None),
    ];
    let mut printed = vec![format!("{anthropic:?}"), format!("{openai:?}"), format!("{gemini:#?}")];
    for request in &requests {
        // The key really is on the request, in each provider's header...
        assert!(request.headers.iter().any(|(_, v)| v.contains(KEY)), "{:?}", request.url);
        printed.push(format!("{request:?}"));
        let body = request.body.to_string();
        let wire = WireRequest { method: "POST", url: &request.url, headers: &request.headers, body: &body };
        printed.push(format!("{wire:#?}"));
    }
    for text in &printed {
        // ...but never in what `Debug` prints.
        assert!(!text.contains(KEY), "{text}");
        assert!(text.contains("[redacted]"), "{text}");
    }
    // Everything else is still there to debug with.
    assert!(printed[0].contains(anthropic::DEFAULT_MODEL) && printed[0].contains("max_tokens"));
    assert!(printed[3].contains("anthropic-version") && printed[3].contains("\"model\""));
    assert!(cu_agent::transport::is_sensitive_header("X-Goog-Api-Key"));
    assert!(!cu_agent::transport::is_sensitive_header("content-type"));
}

fn event(data: serde_json::Value) -> SseEvent {
    SseEvent { event: String::new(), data: data.to_string() }
}

#[test]
fn absurd_stream_indices_are_protocol_errors_not_aborts() {
    for index in [u64::MAX, u64::from(u32::MAX), 1 << 40] {
        let mut acc = anthropic::StreamAccumulator::new();
        let start = event(json!({"type": "content_block_start", "index": index,
            "content_block": {"type": "text", "text": ""}}));
        assert!(matches!(acc.push(&start), Err(AgentError::Protocol(_))), "anthropic {index}");

        let mut acc = gemini::StreamAccumulator::new();
        let start = event(json!({"event_type": "step.start", "index": index, "step": {"type": "thought"}}));
        assert!(matches!(acc.push(&start), Err(AgentError::Protocol(_))), "gemini {index}");
    }
    // Ordinary indices still work.
    let mut acc = anthropic::StreamAccumulator::new();
    let start = event(
        json!({"type": "content_block_start", "index": 2, "content_block": {"type": "text", "text": "a"}}),
    );
    acc.push(&start).unwrap();
    assert_eq!(acc.block(2).unwrap()["text"], "a");
}
