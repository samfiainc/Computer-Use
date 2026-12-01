//! Provider-neutral plumbing for the model clients: an HTTP request/response pair that pure
//! builder functions produce and parse, the [`Transport`] seam that actually sends it, token
//! usage, errors, and a server-sent-events parser.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A fully built HTTP request. Builders in the provider modules return this without doing any
/// I/O, so request shapes can be golden-tested and sent with any HTTP stack.
///
/// Its `Debug` output shows credential headers (`authorization`, `x-api-key`,
/// `x-goog-api-key`, ...) as `[redacted]`, so requests can be logged without leaking keys.
#[derive(Clone, PartialEq)]
pub struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    /// Header name/value pairs, lower-case names.
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

/// Shown in place of an API key or credential header by the crate's `Debug` impls.
pub(crate) const REDACTED: &str = "[redacted]";

/// Whether a header carries a credential and must never be printed.
pub fn is_sensitive_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(name.as_str(), "authorization" | "proxy-authorization" | "cookie")
        || name.contains("api-key")
        || name.contains("api_key")
        || name.contains("token")
        || name.contains("secret")
}

/// `Debug` for a header list with credential values replaced by [`REDACTED`].
struct RedactedHeaders<'a>(&'a [(String, String)]);

impl std::fmt::Debug for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(name, value)| {
                (name.as_str(), if is_sensitive_header(name) { REDACTED } else { value.as_str() })
            }))
            .finish()
    }
}

impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &RedactedHeaders(&self.headers))
            .field("body", &self.body)
            .finish()
    }
}

impl HttpRequest {
    /// The value of a header, by lower-case name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// A complete HTTP response. For streaming requests `body` is the whole event stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// A request whose JSON body is already serialized. Clients that keep their conversation as
/// text hand transports this, so a turn costs one copy of the new tail instead of a walk over
/// the whole history. Like [`HttpRequest`], its `Debug` output redacts credential headers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct WireRequest<'a> {
    pub method: &'static str,
    pub url: &'a str,
    /// Header name/value pairs, lower-case names.
    pub headers: &'a [(String, String)],
    /// The JSON body, exactly as it goes on the wire.
    pub body: &'a str,
}

impl std::fmt::Debug for WireRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WireRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &RedactedHeaders(self.headers))
            .field("body", &self.body)
            .finish()
    }
}

/// Receives a streamed response body piece by piece. Returning an error abandons the request.
pub type ChunkSink<'a> = &'a mut dyn FnMut(&str) -> Result<(), AgentError>;

/// Sends a request and returns the complete response body. Implementations must not treat a
/// non-2xx status as a transport error; return it and let the client turn it into
/// [`AgentError::Api`].
pub trait Transport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, AgentError>;

    /// Like [`send`](Self::send), also returning the response headers (lower-case names).
    /// The clients use them for `Retry-After` hints on 429/503 responses. The default returns
    /// no headers; transports that can see them should override it.
    fn send_with_headers(&self, request: &HttpRequest) -> Result<(HttpResponse, Headers), AgentError> {
        self.send(request).map(|response| (response, Vec::new()))
    }

    /// Send a pre-serialized request and, when `sink` is given, deliver a successful (2xx)
    /// response body to it in pieces as they arrive instead of returning it: the returned
    /// [`HttpResponse::body`] is then empty. Error responses are always returned whole.
    ///
    /// The default parses the body back into JSON, calls
    /// [`send_with_headers`](Self::send_with_headers) and hands the sink the whole body at
    /// once, so every transport works; ones that can write bytes and read incrementally should
    /// override it (the bundled `UreqTransport` does). Streaming is what lets the agent loop
    /// start a tool call while the model is still writing the next one.
    fn send_wire(
        &self,
        request: &WireRequest<'_>,
        sink: Option<ChunkSink<'_>>,
    ) -> Result<(HttpResponse, Headers), AgentError> {
        let body = serde_json::from_str(request.body).map_err(AgentError::parse("request body"))?;
        let request = HttpRequest {
            method: request.method,
            url: request.url.to_string(),
            headers: request.headers.to_vec(),
            body,
        };
        let (mut response, headers) = self.send_with_headers(&request)?;
        if let (Some(sink), true) = (sink, (200..300).contains(&response.status)) {
            sink(&std::mem::take(&mut response.body))?;
        }
        Ok((response, headers))
    }

    /// Open (and keep) a connection to `url`'s host ahead of the first request, without
    /// blocking: the agent loop calls this before it captures the first screenshot, so the
    /// TCP and TLS handshakes overlap with that work instead of delaying the first turn.
    /// The default does nothing.
    fn prewarm(&self, _url: &str) {}
}

/// Response headers as lower-case name / value pairs.
pub type Headers = Vec<(String, String)>;

impl<T: Transport + ?Sized> Transport for &T {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, AgentError> {
        (**self).send(request)
    }

    fn send_with_headers(&self, request: &HttpRequest) -> Result<(HttpResponse, Headers), AgentError> {
        (**self).send_with_headers(request)
    }

    fn send_wire(
        &self,
        request: &WireRequest<'_>,
        sink: Option<ChunkSink<'_>>,
    ) -> Result<(HttpResponse, Headers), AgentError> {
        (**self).send_wire(request, sink)
    }

    fn prewarm(&self, url: &str) {
        (**self).prewarm(url)
    }
}

impl<T: Transport + ?Sized> Transport for Box<T> {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, AgentError> {
        (**self).send(request)
    }

    fn send_with_headers(&self, request: &HttpRequest) -> Result<(HttpResponse, Headers), AgentError> {
        (**self).send_with_headers(request)
    }

    fn send_wire(
        &self,
        request: &WireRequest<'_>,
        sink: Option<ChunkSink<'_>>,
    ) -> Result<(HttpResponse, Headers), AgentError> {
        (**self).send_wire(request, sink)
    }

    fn prewarm(&self, url: &str) {
        (**self).prewarm(url)
    }
}

/// How long the server asked the client to wait before retrying, from (in order of
/// preference) a `retry-after-ms` header, a `retry-after` header in seconds, or a Google
/// `RetryInfo` detail (`"retryDelay": "1.5s"`) in the error body. HTTP-date `retry-after`
/// values are ignored (the backoff schedule applies instead).
pub fn retry_after(headers: &[(String, String)], body: &str) -> Option<Duration> {
    let header =
        |name: &str| headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim());
    let seconds = |s: &str| s.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0);
    if let Some(ms) = header("retry-after-ms").and_then(seconds) {
        return Some(Duration::from_secs_f64((ms / 1000.0).min(86_400.0)));
    }
    if let Some(secs) = header("retry-after").and_then(seconds) {
        return Some(Duration::from_secs_f64(secs.min(86_400.0)));
    }
    let value: Value = serde_json::from_str(body).ok()?;
    let details = value.get("error")?.get("details")?.as_array()?;
    details.iter().find_map(|d| {
        let delay = d.get("retryDelay")?.as_str()?;
        seconds(delay.strip_suffix('s')?).map(|s| Duration::from_secs_f64(s.min(86_400.0)))
    })
}

/// Send a request, record any retry hint of a failed response in `hint`, and turn a non-2xx
/// status into [`AgentError::Api`].
pub(crate) fn exchange<T: Transport + ?Sized>(
    transport: &T,
    request: &HttpRequest,
    hint: &mut Option<Duration>,
) -> Result<HttpResponse, AgentError> {
    *hint = None;
    let (response, headers) = transport.send_with_headers(request)?;
    if !(200..300).contains(&response.status) {
        *hint = retry_after(&headers, &response.body);
    }
    check_status(&response)?;
    Ok(response)
}

/// The highest content-block / step index a streamed reply may name. Accumulators grow a
/// vector to the index an event carries, so an absurd one (a broken or hostile stream) would
/// otherwise abort the process on allocation or overflow; real replies stay far below it.
pub(crate) const MAX_STREAM_INDEX: usize = 1 << 16;

/// Refuse a streamed block index beyond [`MAX_STREAM_INDEX`] as a protocol error.
pub(crate) fn check_stream_index(index: usize) -> Result<(), AgentError> {
    if index > MAX_STREAM_INDEX {
        return Err(AgentError::Protocol(format!(
            "stream event names block {index}, beyond the limit of {MAX_STREAM_INDEX}"
        )));
    }
    Ok(())
}

/// Errors from talking to a model or running the agent loop.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AgentError {
    /// The request never produced an HTTP response (DNS, TLS, timeout, ...).
    #[error("transport error: {0}")]
    Transport(String),
    /// The API answered with an error status or an in-band error event.
    #[error("API error (HTTP {status}): {message}")]
    Api { status: u16, message: String },
    /// The response body was not the JSON shape the provider documents.
    #[error("could not parse {what}: {source}")]
    Parse {
        what: &'static str,
        #[source]
        source: serde_json::Error,
    },
    /// The response parsed but violates the protocol (truncated stream, missing id, ...).
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error(transparent)]
    Core(#[from] cu_core::Error),
    /// The conversation no longer fits the configured context or image budget and the history
    /// may not be edited (or editing it did not free enough). The agent loop ends the run with
    /// [`crate::StopReason::ContextBudget`].
    #[error("context budget exceeded: {0}")]
    ContextBudget(String),
}

impl AgentError {
    pub(crate) fn parse(what: &'static str) -> impl FnOnce(serde_json::Error) -> AgentError {
        move |source| AgentError::Parse { what, source }
    }

    /// True for failures worth retrying after a pause (429, 5xx, transport).
    pub fn is_retryable(&self) -> bool {
        match self {
            AgentError::Transport(_) => true,
            AgentError::Api { status, .. } => matches!(status, 408 | 409 | 429 | 500..=599),
            _ => false,
        }
    }
}

/// Turn a non-2xx response into [`AgentError::Api`], extracting the provider's error message
/// when the body is the usual `{"error": {"message": ...}}` envelope.
pub(crate) fn check_status(response: &HttpResponse) -> Result<(), AgentError> {
    if (200..300).contains(&response.status) {
        return Ok(());
    }
    let message = serde_json::from_str::<Value>(&response.body)
        .ok()
        .and_then(|v| error_message(&v))
        .unwrap_or_else(|| response.body.chars().take(500).collect());
    Err(AgentError::Api { status: response.status, message })
}

/// The human-readable message inside a provider error envelope.
pub(crate) fn error_message(value: &Value) -> Option<String> {
    let error = value.get("error").unwrap_or(value);
    let message = error.get("message").and_then(Value::as_str)?;
    Some(match error.get("type").or_else(|| error.get("code")).and_then(Value::as_str) {
        Some(kind) => format!("{kind}: {message}"),
        None => message.to_string(),
    })
}

/// Token accounting for one request, normalized across providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens billed at the normal rate (excludes cache reads and writes where the
    /// provider reports those separately).
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Input tokens served from the provider's prompt cache.
    pub cached_input_tokens: u64,
    /// Input tokens written to the prompt cache (Anthropic).
    pub cache_write_tokens: u64,
}

impl Usage {
    /// Everything the model read or wrote.
    pub fn total(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cached_input_tokens + self.cache_write_tokens
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
    }
}

/// One server-sent event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` field, empty when the stream does not name events.
    pub event: String,
    /// The `data:` lines joined with newlines.
    pub data: String,
}

/// Incremental parser for `text/event-stream`. Feed it chunks as they arrive; it returns the
/// events completed so far and buffers the rest.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: String,
    event: String,
    data: Vec<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    fn line(&mut self, line: &str, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            if !self.data.is_empty() || !self.event.is_empty() {
                out.push(SseEvent { event: std::mem::take(&mut self.event), data: self.data.join("\n") });
                self.data.clear();
            }
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = value.to_string(),
            "data" => self.data.push(value.to_string()),
            _ => {}
        }
    }

    /// Feed more of the stream.
    pub fn push(&mut self, chunk: &str) -> Vec<SseEvent> {
        self.buffer.push_str(chunk);
        let mut out = Vec::new();
        while let Some(end) = self.buffer.find('\n') {
            let line: String = self.buffer.drain(..=end).collect();
            self.line(line.trim_end_matches(['\n', '\r']), &mut out);
        }
        out
    }

    /// Signal end of stream, flushing an event that was not followed by a blank line.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        let rest = std::mem::take(&mut self.buffer);
        if !rest.is_empty() {
            self.line(rest.trim_end_matches('\r'), &mut out);
        }
        self.line("", &mut out);
        out
    }

    /// Parse a complete stream body.
    pub fn parse_all(body: &str) -> Vec<SseEvent> {
        let mut parser = Self::new();
        let mut events = parser.push(body);
        events.extend(parser.finish());
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_handles_chunking_comments_and_crlf() {
        let stream = "event: a\ndata: {\"x\":1}\n\n: keep-alive\n\ndata: one\r\ndata: two\r\n\r\nevent: tail\ndata: end";
        let whole = SseParser::parse_all(stream);
        assert_eq!(
            whole,
            [
                SseEvent { event: "a".into(), data: "{\"x\":1}".into() },
                SseEvent { event: String::new(), data: "one\ntwo".into() },
                SseEvent { event: "tail".into(), data: "end".into() },
            ]
        );
        // Byte-at-a-time delivery yields the same events.
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        for i in 0..stream.len() {
            events.extend(parser.push(&stream[i..i + 1]));
        }
        events.extend(parser.finish());
        assert_eq!(events, whole);
    }

    #[test]
    fn retry_after_hints() {
        let h = |pairs: &[(&str, &str)]| -> Headers {
            pairs.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
        };
        assert_eq!(retry_after(&h(&[("retry-after", "7")]), ""), Some(Duration::from_secs(7)));
        assert_eq!(retry_after(&h(&[("Retry-After", "0.5")]), ""), Some(Duration::from_millis(500)));
        assert_eq!(
            retry_after(&h(&[("retry-after", "9"), ("retry-after-ms", "1250")]), ""),
            Some(Duration::from_millis(1250))
        );
        assert_eq!(retry_after(&h(&[("retry-after", "Wed, 21 Oct 2026 07:28:00 GMT")]), ""), None);
        let google = r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"quota",
            "details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"12s"}]}}"#;
        assert_eq!(retry_after(&[], google), Some(Duration::from_secs(12)));
        assert_eq!(retry_after(&[], "not json"), None);
        // Absurd values are capped instead of panicking in `Duration::from_secs_f64`.
        let day = Some(Duration::from_secs(86_400));
        assert_eq!(retry_after(&h(&[("retry-after-ms", "1e300")]), ""), day);
        assert_eq!(retry_after(&h(&[("retry-after", "1e300")]), ""), day);
    }

    #[test]
    fn status_and_usage() {
        assert!(check_status(&HttpResponse { status: 200, body: String::new() }).is_ok());
        let err = check_status(&HttpResponse {
            status: 429,
            body: r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#.into(),
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "API error (HTTP 429): rate_limit_error: slow down");
        assert!(err.is_retryable());
        let err = check_status(&HttpResponse { status: 400, body: "<html>".into() }).unwrap_err();
        assert!(!err.is_retryable() && err.to_string().contains("<html>"));
        let mut total =
            Usage { input_tokens: 1, output_tokens: 2, cached_input_tokens: 3, cache_write_tokens: 4 };
        total.add(&Usage { input_tokens: 10, ..Default::default() });
        assert_eq!(total.total(), 20);
    }
}
