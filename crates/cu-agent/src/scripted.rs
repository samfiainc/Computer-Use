//! An offline harness for the agent loop: a [`Transport`] that answers from a script (whole
//! bodies or server-sent events delivered chunk by chunk), builders for the Anthropic response
//! shapes, and a synthetic desktop whose screen repaints whenever input arrives.
//!
//! Everything a run needs is in-process, so loop overhead can be measured and behaviour tested
//! with no network and no real input. `benches/loop_overhead.rs` and `tests/loop_overhead.rs`
//! are built on it.
//!
//! ```
//! use cu_agent::anthropic::{AnthropicClient, AnthropicConfig};
//! use cu_agent::scripted::{self, ScriptedTransport};
//! use cu_agent::{Agent, Executor, ExecutorConfig, Settle};
//! use cu_core::mock::MockComputer;
//! use serde_json::json;
//!
//! let transport = ScriptedTransport::new();
//! transport.push_json(&scripted::message("m1", json!([scripted::computer_call("c1", "left_click", json!({"coordinate": [40, 40]}))]), "tool_use"));
//! transport.push_json(&scripted::message("m2", json!([{"type": "text", "text": "Done."}]), "end_turn"));
//! let client = AnthropicClient::new(AnthropicConfig::new("no-key", "claude-opus-5-5"), transport.clone());
//! let mock = MockComputer::new();
//! let executor = Executor::new(mock.backend(), ExecutorConfig { settle: Settle::None, ..Default::default() });
//! let outcome = Agent::new(client, executor).run("Click the button").unwrap();
//! assert_eq!(outcome.final_text, "Done.");
//! assert_eq!(transport.log().len(), 2);
//! ```

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cu_core::mock::MockComputer;
use cu_core::{
    Backend, CaptureOptions, DisplayId, DisplayInfo, Frame, InputDriver, Key, Modifiers, MouseButton,
    PixelFormat, Point, Rect, Result, ScreenCapture,
};
use serde_json::{json, Value};

use crate::transport::{AgentError, ChunkSink, Headers, HttpRequest, HttpResponse, Transport, WireRequest};

/// One scripted answer.
#[derive(Debug, Clone)]
enum Reply {
    /// A complete body with a status.
    Body { status: u16, body: String, headers: Headers },
    /// A `text/event-stream` body, delivered to streaming callers one chunk at a time.
    Stream { chunks: Vec<String>, fail_after: Option<usize> },
}

/// What the transport saw of one request.
#[derive(Debug, Clone)]
pub struct RequestRecord {
    /// When the request reached the transport.
    pub at: Instant,
    /// Size of the JSON body as sent.
    pub bytes: usize,
    /// Time the transport itself spent turning the request into bytes (zero when the client
    /// handed it bytes).
    pub serialize: Duration,
    /// Entries in the body's `messages` array (zero for pre-serialized bodies unless
    /// [`ScriptedTransport::keep_bodies`] is on, since counting them means parsing the body).
    pub messages: usize,
    /// Whether the client asked for the response as a stream of chunks.
    pub streamed: bool,
    /// The request headers.
    pub headers: Vec<(String, String)>,
    /// The body, when [`ScriptedTransport::keep_bodies`] is on.
    pub body: Option<Value>,
}

type ChunkHook = Arc<dyn Fn(usize, usize) + Send + Sync>;

#[derive(Default)]
struct Inner {
    replies: VecDeque<Reply>,
    log: Vec<RequestRecord>,
    keep_bodies: bool,
    chunk_delay: Duration,
    on_chunk: Option<ChunkHook>,
}

/// A [`Transport`] that answers requests from a queue, in order, and records what it was sent.
/// Clones share the queue and the log.
#[derive(Clone, Default)]
pub struct ScriptedTransport {
    inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for ScriptedTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.lock();
        f.debug_struct("ScriptedTransport")
            .field("pending", &inner.replies.len())
            .field("requests", &inner.log.len())
            .finish()
    }
}

impl ScriptedTransport {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Queue a 200 response with this JSON body.
    pub fn push_json(&self, body: &Value) {
        self.push_status(200, body.to_string());
    }

    /// Queue a response with any status and body.
    pub fn push_status(&self, status: u16, body: impl Into<String>) {
        self.lock().replies.push_back(Reply::Body { status, body: body.into(), headers: Vec::new() });
    }

    /// Queue a response with a status, body and response headers.
    pub fn push_with_headers(&self, status: u16, body: impl Into<String>, headers: Headers) {
        self.lock().replies.push_back(Reply::Body { status, body: body.into(), headers });
    }

    /// Queue a 200 event stream. Streaming callers receive `chunks` one at a time; callers that
    /// read whole bodies receive them joined.
    pub fn push_stream(&self, chunks: Vec<String>) {
        self.lock().replies.push_back(Reply::Stream { chunks, fail_after: None });
    }

    /// Queue an event stream that breaks with a transport error after `delivered` chunks.
    pub fn push_broken_stream(&self, chunks: Vec<String>, delivered: usize) {
        self.lock().replies.push_back(Reply::Stream { chunks, fail_after: Some(delivered) });
    }

    /// Record request bodies in the log (off by default: histories with screenshots are large).
    pub fn keep_bodies(&self, keep: bool) {
        self.lock().keep_bodies = keep;
    }

    /// Model generation time: each chunk of a stream becomes available this long after the
    /// one before it, measured from the start of the stream. Time the receiver spends handling
    /// a chunk does not delay the ones after it, as it would not delay a real model.
    pub fn set_chunk_delay(&self, delay: Duration) {
        self.lock().chunk_delay = delay;
    }

    /// Call `hook(request index, chunk index)` just before each chunk of a stream is delivered.
    pub fn on_chunk(&self, hook: impl Fn(usize, usize) + Send + Sync + 'static) {
        self.lock().on_chunk = Some(Arc::new(hook));
    }

    /// Every request seen so far, oldest first.
    pub fn log(&self) -> Vec<RequestRecord> {
        self.lock().log.clone()
    }

    /// Responses still queued.
    pub fn pending(&self) -> usize {
        self.lock().replies.len()
    }

    fn record(&self, record: RequestRecord) -> (usize, Option<Reply>) {
        let mut inner = self.lock();
        inner.log.push(record);
        (inner.log.len() - 1, inner.replies.pop_front())
    }

    fn answer(
        &self,
        index: usize,
        reply: Option<Reply>,
        sink: Option<ChunkSink<'_>>,
    ) -> std::result::Result<(HttpResponse, Headers), AgentError> {
        match reply {
            None => Err(AgentError::Transport("no scripted response".into())),
            Some(Reply::Body { status, body, headers }) => {
                if let (Some(sink), true) = (sink, (200..300).contains(&status)) {
                    sink(&body)?;
                    return Ok((HttpResponse { status, body: String::new() }, headers));
                }
                Ok((HttpResponse { status, body }, headers))
            }
            Some(Reply::Stream { chunks, fail_after }) => {
                let Some(sink) = sink else {
                    if fail_after.is_some() {
                        return Err(AgentError::Transport("scripted stream failure".into()));
                    }
                    return Ok((HttpResponse { status: 200, body: chunks.concat() }, Vec::new()));
                };
                let (delay, hook) = {
                    let inner = self.lock();
                    (inner.chunk_delay, inner.on_chunk.clone())
                };
                // The model writes on its own clock: chunk i exists `(i + 1) * delay` after the
                // stream began, however long the receiver spent on the chunks before it.
                let began = Instant::now();
                for (i, chunk) in chunks.iter().enumerate() {
                    if fail_after == Some(i) {
                        return Err(AgentError::Transport("scripted stream failure".into()));
                    }
                    let due = delay.saturating_mul(i as u32 + 1);
                    if let Some(wait) = due.checked_sub(began.elapsed()).filter(|w| !w.is_zero()) {
                        std::thread::sleep(wait);
                    }
                    if let Some(hook) = &hook {
                        hook(index, i);
                    }
                    sink(chunk)?;
                }
                if fail_after.is_some_and(|n| n >= chunks.len()) {
                    return Err(AgentError::Transport("scripted stream failure".into()));
                }
                Ok((HttpResponse { status: 200, body: String::new() }, Vec::new()))
            }
        }
    }
}

fn message_count(body: &Value) -> usize {
    body.get("messages").and_then(Value::as_array).map_or(0, Vec::len)
}

impl Transport for ScriptedTransport {
    fn send(&self, request: &HttpRequest) -> std::result::Result<HttpResponse, AgentError> {
        self.send_with_headers(request).map(|(response, _)| response)
    }

    fn send_with_headers(
        &self,
        request: &HttpRequest,
    ) -> std::result::Result<(HttpResponse, Headers), AgentError> {
        let at = Instant::now();
        // What a real transport does with a `Value` body: turn it into bytes.
        let body = request.body.to_string();
        let record = RequestRecord {
            at,
            bytes: body.len(),
            serialize: at.elapsed(),
            messages: message_count(&request.body),
            streamed: false,
            headers: request.headers.clone(),
            body: self.lock().keep_bodies.then(|| request.body.clone()),
        };
        let (index, reply) = self.record(record);
        self.answer(index, reply, None)
    }

    fn send_wire(
        &self,
        request: &WireRequest<'_>,
        sink: Option<ChunkSink<'_>>,
    ) -> std::result::Result<(HttpResponse, Headers), AgentError> {
        let at = Instant::now();
        let keep = self.lock().keep_bodies;
        let parsed: Option<Value> = keep.then(|| serde_json::from_str(request.body).unwrap_or(Value::Null));
        let record = RequestRecord {
            at,
            bytes: request.body.len(),
            serialize: Duration::ZERO,
            messages: parsed.as_ref().map_or(0, message_count),
            streamed: sink.is_some(),
            headers: request.headers.to_vec(),
            body: parsed,
        };
        let (index, reply) = self.record(record);
        self.answer(index, reply, sink)
    }
}

/// A Messages API response body: `blocks` as `content`, with a small `usage`.
pub fn message(id: &str, blocks: Value, stop_reason: &str) -> Value {
    json!({"id": id, "type": "message", "role": "assistant", "model": "claude-opus-5-5",
           "content": blocks, "stop_reason": stop_reason,
           "usage": {"input_tokens": 10, "output_tokens": 5}})
}

/// A computer toolset `tool_use` block.
pub fn computer_call(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "toolset_name": "computer", "input": input})
}

/// A `tool_use` block for a tool you defined.
pub fn custom_call(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn sse(event: &str, data: &Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

/// The server-sent events the Messages API would stream for `message` (as built by
/// [`message`]): `message_start`, each content block opened, filled by one or more deltas and
/// closed, then `message_delta` and `message_stop`. One string per event, so a
/// [`ScriptedTransport::push_stream`] of the result delivers the turn block by block.
pub fn sse_events(message: &Value) -> Vec<String> {
    let mut start = message.clone();
    let blocks = start.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
    if let Some(object) = start.as_object_mut() {
        object.insert("content".into(), json!([]));
        object.insert("stop_reason".into(), Value::Null);
    }
    let mut events = vec![sse("message_start", &json!({"type": "message_start", "message": start}))];
    for (index, block) in blocks.iter().enumerate() {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        let (opening, deltas): (Value, Vec<Value>) = match kind {
            "tool_use" => {
                let mut opening = block.clone();
                opening["input"] = json!({});
                let input = block.get("input").cloned().unwrap_or_else(|| json!({})).to_string();
                // Two fragments, split on a character boundary, as the API splits inputs.
                let mut mid = input.len() / 2;
                while !input.is_char_boundary(mid) {
                    mid += 1;
                }
                let deltas = [&input[..mid], &input[mid..]]
                    .into_iter()
                    .map(|piece| json!({"type": "input_json_delta", "partial_json": piece}))
                    .collect();
                (opening, deltas)
            }
            "text" => {
                let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                (json!({"type": "text", "text": ""}), vec![json!({"type": "text_delta", "text": text})])
            }
            "thinking" => {
                let mut deltas = Vec::new();
                if let Some(text) = block.get("thinking").and_then(Value::as_str).filter(|t| !t.is_empty()) {
                    deltas.push(json!({"type": "thinking_delta", "thinking": text}));
                }
                if let Some(signature) = block.get("signature") {
                    deltas.push(json!({"type": "signature_delta", "signature": signature}));
                }
                (json!({"type": "thinking", "thinking": "", "signature": ""}), deltas)
            }
            _ => (block.clone(), Vec::new()),
        };
        events.push(sse(
            "content_block_start",
            &json!({"type": "content_block_start", "index": index, "content_block": opening}),
        ));
        for delta in deltas {
            events.push(sse(
                "content_block_delta",
                &json!({"type": "content_block_delta", "index": index, "delta": delta}),
            ));
        }
        events.push(sse("content_block_stop", &json!({"type": "content_block_stop", "index": index})));
    }
    events.push(sse(
        "message_delta",
        &json!({"type": "message_delta",
                "delta": {"stop_reason": message.get("stop_reason").cloned().unwrap_or(Value::Null)},
                "usage": message.get("usage").cloned().unwrap_or_else(|| json!({}))}),
    ));
    events.push(sse("message_stop", &json!({"type": "message_stop"})));
    events
}

/// A deterministic 32-bit generator (xorshift), so synthetic screens are the same every run.
struct Rng(u32);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

/// A BGRA frame that compresses like a real desktop rather than like a gradient: a soft
/// wallpaper, flat window panels, and rows of dark "text" runs on light backgrounds. `variant`
/// repaints one panel (about a tenth of the screen), as an app reacting to input would.
pub fn desktop_frame(width: u32, height: u32, bounds: Rect, variant: u32) -> Frame {
    let (w, h) = (width as usize, height as usize);
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        let shade = 40 + (y * 60 / h.max(1)) as u8;
        for px in data[y * w * 4..(y + 1) * w * 4].as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[shade + 40, shade + 10, shade, 255]);
        }
    }
    let mut panel = |x0: usize, y0: usize, pw: usize, ph: usize, seed: u32| {
        let mut rng = Rng(seed | 1);
        let line = (h / 60).max(8);
        for y in y0..(y0 + ph).min(h) {
            let row = (y - y0) / line;
            let in_text_band = (y - y0) % line > line / 3 && row > 1;
            let mut run = 0usize;
            let mut dark = false;
            for x in x0..(x0 + pw).min(w) {
                let i = (y * w + x) * 4;
                let margin = x - x0 < pw / 20 || x0 + pw - x < pw / 20;
                let colour = if row <= 1 {
                    [225, 225, 228]
                } else if in_text_band && !margin {
                    if run == 0 {
                        dark = !dark;
                        run = 1 + (rng.next() % if dark { 4 } else { 9 }) as usize;
                    }
                    run -= 1;
                    if dark {
                        [40, 40, 44]
                    } else {
                        [250, 250, 250]
                    }
                } else {
                    [250, 250, 250]
                };
                data[i..i + 4].copy_from_slice(&[colour[0], colour[1], colour[2], 255]);
            }
        }
    };
    panel(w / 20, h / 12, w * 11 / 20, h * 3 / 4, 0x1234_5678);
    panel(w * 13 / 20, h / 8, w * 3 / 10, h / 2, 0x0BAD_CAFE);
    // The part that changes from one variant to the next.
    panel(w * 13 / 20, h * 11 / 16, w * 3 / 10, h / 5, 0x5EED_0000 ^ variant.wrapping_mul(0x9E37_79B9));
    Frame::new(width, height, w * 4, PixelFormat::Bgra8, bounds, data)
}

/// Nearest-neighbour shrink, for answering small capture requests the way a real capturer does.
fn shrink(frame: &Frame, max_dimension: u32) -> Frame {
    let long = frame.width.max(frame.height);
    if long <= max_dimension {
        return frame.clone();
    }
    let (w, h) = (
        (u64::from(frame.width) * u64::from(max_dimension) / u64::from(long)).max(1) as u32,
        (u64::from(frame.height) * u64::from(max_dimension) / u64::from(long)).max(1) as u32,
    );
    let mut data = vec![0u8; w as usize * h as usize * 4];
    for y in 0..h as usize {
        let sy = y * frame.height as usize / h as usize;
        for x in 0..w as usize {
            let sx = x * frame.width as usize / w as usize;
            let src = sy * frame.stride + sx * 4;
            data[(y * w as usize + x) * 4..][..4].copy_from_slice(&frame.data[src..src + 4]);
        }
    }
    Frame::new(w, h, w as usize * 4, frame.format, frame.bounds, data)
}

struct Screens {
    full: Vec<Frame>,
    current: AtomicUsize,
    captures: AtomicUsize,
    react_after: Mutex<(Duration, Option<Instant>)>,
}

/// A desktop whose screen shows the next of a fixed set of [`desktop_frame`]s every time input
/// arrives (immediately, or after a delay), over a [`MockComputer`] that records the input.
/// Capture requests with `max_dimension` get a small frame, as they do from a real capturer.
#[derive(Clone)]
pub struct SyntheticDesktop {
    mock: MockComputer,
    screens: Arc<Screens>,
}

impl SyntheticDesktop {
    /// A 2x Retina desktop of [`MockComputer::DISPLAY`] points cycling through `variants`
    /// screens.
    pub fn retina(variants: u32) -> Self {
        Self::new(2560, 1600, variants)
    }

    /// A desktop of `width` x `height` pixels over [`MockComputer::DISPLAY`].
    pub fn new(width: u32, height: u32, variants: u32) -> Self {
        let full: Vec<Frame> =
            (0..variants.max(1)).map(|v| desktop_frame(width, height, MockComputer::DISPLAY, v)).collect();
        Self {
            mock: MockComputer::new(),
            screens: Arc::new(Screens {
                full,
                current: AtomicUsize::new(0),
                captures: AtomicUsize::new(0),
                react_after: Mutex::new((Duration::ZERO, None)),
            }),
        }
    }

    /// Repaint this long after input instead of at once.
    pub fn react_after(self, delay: Duration) -> Self {
        self.screens.react_after.lock().unwrap_or_else(|e| e.into_inner()).0 = delay;
        self
    }

    /// The mock underneath: recorded input events, the accessibility tree, apps and windows.
    pub fn mock(&self) -> &MockComputer {
        &self.mock
    }

    /// A backend that captures this desktop and sends input through it.
    pub fn backend(&self) -> Backend {
        let me = Arc::new(self.clone());
        Backend { screen: me.clone(), input: me, ..self.mock.backend() }
    }

    /// How many frames have been captured.
    pub fn captures(&self) -> usize {
        self.screens.captures.load(Ordering::Relaxed)
    }

    fn touched(&self) {
        let mut react = self.screens.react_after.lock().unwrap_or_else(|e| e.into_inner());
        if react.0.is_zero() {
            self.screens.current.fetch_add(1, Ordering::SeqCst);
        } else if react.1.is_none() {
            react.1 = Some(Instant::now() + react.0);
        }
    }

    fn index(&self) -> usize {
        let mut react = self.screens.react_after.lock().unwrap_or_else(|e| e.into_inner());
        if react.1.is_some_and(|at| Instant::now() >= at) {
            react.1 = None;
            self.screens.current.fetch_add(1, Ordering::SeqCst);
        }
        self.screens.current.load(Ordering::SeqCst) % self.screens.full.len()
    }
}

impl ScreenCapture for SyntheticDesktop {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        let frame = &self.screens.full[0];
        Ok(vec![DisplayInfo {
            id: DisplayId(1),
            bounds: frame.bounds,
            scale: f64::from(frame.width) / frame.bounds.width,
            is_main: true,
            name: Some("Synthetic".into()),
        }])
    }

    fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        self.screens.captures.fetch_add(1, Ordering::Relaxed);
        let frame = &self.screens.full[self.index()];
        Ok(match options.max_dimension {
            Some(max) => shrink(frame, max),
            None => frame.clone(),
        })
    }

    fn has_permission(&self) -> Option<bool> {
        Some(true)
    }
}

impl InputDriver for SyntheticDesktop {
    fn cursor_position(&self) -> Result<Point> {
        self.mock.cursor_position()
    }
    fn mouse_move(&self, to: Point) -> Result<()> {
        self.mock.mouse_move(to)
    }
    fn mouse_down(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> Result<()> {
        self.touched();
        self.mock.mouse_down(at, b, n, m)
    }
    fn mouse_up(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> Result<()> {
        self.mock.mouse_up(at, b, n, m)
    }
    fn mouse_drag_to(&self, to: Point, b: MouseButton) -> Result<()> {
        self.mock.mouse_drag_to(to, b)
    }
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        self.touched();
        self.mock.scroll(at, dx, dy)
    }
    fn key_down(&self, key: Key, m: Modifiers) -> Result<()> {
        self.touched();
        self.mock.key_down(key, m)
    }
    fn key_up(&self, key: Key, m: Modifiers) -> Result<()> {
        self.mock.key_up(key, m)
    }
    fn type_text(&self, text: &str) -> Result<()> {
        self.touched();
        self.mock.type_text(text)
    }
    fn release_all(&self) -> Result<()> {
        self.mock.release_all()
    }
}
