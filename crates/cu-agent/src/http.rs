//! A blocking HTTPS [`Transport`] and one-line agent constructors (feature `http`).
//!
//! ```no_run
//! # fn main() -> Result<(), cu_agent::AgentError> {
//! # let backend: cu_core::Backend = unimplemented!();
//! let key = std::env::var("ANTHROPIC_API_KEY").expect("set ANTHROPIC_API_KEY");
//! let mut agent = cu_agent::http::anthropic_agent(backend, key, cu_agent::anthropic::DEFAULT_MODEL)
//!     .on_step(|step| println!("step {}: {}", step.step, step.turn.text));
//! let outcome = agent.run("Open TextEdit and write a haiku about the sea.")?;
//! println!("{:?}: {}", outcome.stop, outcome.final_text);
//! # Ok(())
//! # }
//! ```

use std::time::Duration;

use cu_core::Backend;

use crate::agent::Agent;
use crate::anthropic::{self, AnthropicClient, AnthropicConfig};
use crate::exec::{Executor, ExecutorConfig};
use crate::gemini::{GeminiClient, GeminiConfig};
use crate::openai::{OpenAiClient, OpenAiConfig};
use crate::scale::ScalePolicy;
use crate::transport::{AgentError, ChunkSink, Headers, HttpRequest, HttpResponse, Transport, WireRequest};

/// A blocking transport over `ureq` (rustls, HTTP/1.1). Connections are kept alive and reused
/// across turns; [`Transport::prewarm`] opens one ahead of the first request. Streaming
/// requests ([`Transport::send_wire`] with a sink) are delivered as the bytes arrive; the
/// `Value`-bodied methods read the whole response.
#[derive(Debug, Clone)]
pub struct UreqTransport {
    agent: ureq::Agent,
}

impl UreqTransport {
    /// A transport whose requests may take up to `timeout` end to end. Model turns can run
    /// for minutes; the default constructor allows ten.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            agent: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(20))
                .timeout(timeout)
                .build(),
        }
    }
}

impl Default for UreqTransport {
    fn default() -> Self {
        Self::with_timeout(Duration::from_secs(600))
    }
}

impl Transport for UreqTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, AgentError> {
        self.send_with_headers(request).map(|(response, _)| response)
    }

    fn send_with_headers(&self, request: &HttpRequest) -> Result<(HttpResponse, Headers), AgentError> {
        let body = request.body.to_string();
        let wire =
            WireRequest { method: request.method, url: &request.url, headers: &request.headers, body: &body };
        self.send_wire(&wire, None)
    }

    fn send_wire(
        &self,
        request: &WireRequest<'_>,
        sink: Option<ChunkSink<'_>>,
    ) -> Result<(HttpResponse, Headers), AgentError> {
        let mut call = self.agent.request(request.method, request.url);
        for (name, value) in request.headers {
            call = call.set(name, value);
        }
        let response = match call.send_string(request.body) {
            Ok(response) => response,
            // Error statuses are data for the caller, not transport failures.
            Err(ureq::Error::Status(_, response)) => response,
            Err(ureq::Error::Transport(e)) => return Err(AgentError::Transport(e.to_string())),
        };
        let status = response.status();
        let headers: Headers = response
            .headers_names()
            .into_iter()
            .filter_map(|name| {
                let value = response.header(&name)?.to_string();
                Some((name.to_ascii_lowercase(), value))
            })
            .collect();
        let Some(sink) = sink.filter(|_| (200..300).contains(&status)) else {
            let body = response.into_string().map_err(|e| AgentError::Transport(e.to_string()))?;
            return Ok((HttpResponse { status, body }, headers));
        };
        // Hand over each read as it arrives. A read can end inside a UTF-8 sequence; the
        // incomplete tail waits for the next one.
        let mut reader = response.into_reader();
        let mut buffer = vec![0u8; 16 * 1024];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let n = std::io::Read::read(&mut reader, &mut buffer)
                .map_err(|e| AgentError::Transport(e.to_string()))?;
            if n == 0 {
                break;
            }
            pending.extend_from_slice(&buffer[..n]);
            let valid = match std::str::from_utf8(&pending) {
                Ok(text) => text.len(),
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                Err(e) => return Err(AgentError::Transport(format!("response is not UTF-8: {e}"))),
            };
            if valid > 0 {
                let text = std::str::from_utf8(&pending[..valid])
                    .map_err(|e| AgentError::Transport(e.to_string()))?;
                sink(text)?;
                pending.drain(..valid);
            }
        }
        if !pending.is_empty() {
            return Err(AgentError::Transport("response ended inside a UTF-8 sequence".into()));
        }
        Ok((HttpResponse { status, body: String::new() }, headers))
    }

    fn prewarm(&self, url: &str) {
        // Any request to the host leaves a pooled keep-alive connection behind; the answer
        // (most likely 404 or 405 for the bare origin) does not matter.
        let Some(origin) = origin_of(url) else { return };
        let agent = self.agent.clone();
        std::thread::spawn(move || {
            let _ = agent.head(&origin).timeout(Duration::from_secs(10)).call();
        });
    }
}

/// `scheme://host[:port]/` of a URL.
fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next().filter(|h| !h.is_empty())?;
    Some(format!("{scheme}://{host}/"))
}

/// An agent on Anthropic's Messages API with the tool version, image limits and history policy
/// the documentation lists for `model`.
pub fn anthropic_agent(
    backend: Backend,
    api_key: impl Into<String>,
    model: &str,
) -> Agent<AnthropicClient<UreqTransport>> {
    let client = AnthropicClient::new(AnthropicConfig::new(api_key, model), UreqTransport::default());
    Agent::new(
        client,
        Executor::new(backend, ExecutorConfig::with_policy(anthropic::scale_policy_for_model(model))),
    )
}

/// [`anthropic_agent`] set up for the shortest wall-clock time: a streamed reply whose tool
/// calls run as they arrive, the accessibility-first [`crate::fast`] tools next to the
/// computer tool so one turn can carry a whole scripted flow, and a system prompt that asks
/// for few, large turns ([`AnthropicConfig::fast`], [`crate::fast::anthropic_agent`]).
/// Message threads and fast mode cost or commit more and stay opt-in: set
/// `agent.client_mut().config.threads` / `.speed` before running.
pub fn fast_anthropic_agent(
    backend: Backend,
    api_key: impl Into<String>,
    model: &str,
) -> Agent<AnthropicClient<UreqTransport>> {
    let executor =
        Executor::new(backend, ExecutorConfig::with_policy(anthropic::scale_policy_for_model(model)));
    crate::fast::anthropic_agent(AnthropicConfig::fast(api_key, model), UreqTransport::default(), executor)
}

/// An agent on OpenAI's Responses API using the GA `computer` tool.
pub fn openai_agent(
    backend: Backend,
    api_key: impl Into<String>,
    model: &str,
) -> Agent<OpenAiClient<UreqTransport>> {
    let client = OpenAiClient::new(OpenAiConfig::new(api_key, model), UreqTransport::default());
    Agent::new(client, Executor::new(backend, ExecutorConfig::with_policy(ScalePolicy::openai())))
}

/// An agent on Gemini's Interactions API using the `computer_use` tool in the desktop
/// environment.
pub fn gemini_agent(
    backend: Backend,
    api_key: impl Into<String>,
    model: &str,
) -> Agent<GeminiClient<UreqTransport>> {
    let client = GeminiClient::new(GeminiConfig::new(api_key, model), UreqTransport::default());
    Agent::new(client, Executor::new(backend, ExecutorConfig::with_policy(ScalePolicy::gemini())))
}
