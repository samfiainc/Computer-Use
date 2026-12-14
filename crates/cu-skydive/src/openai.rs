//! OpenAI Realtime GA websocket provider.
//!
//! Audio on the wire is mono signed 16-bit little-endian PCM at 24 kHz. The network worker owns
//! its Tokio runtime; callers only interact with a bounded, non-blocking command queue.

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use futures_util::{Sink, SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{error::Error as WebSocketError, Message};

use crate::provider::ProviderCallback;
use crate::{
    Error, ProposedAction, ProviderCommand, ProviderEvent, RealtimeConfig, RealtimeConnection,
    RealtimeProvider, Result, AUDIO_SAMPLE_RATE,
};

const DEFAULT_ENDPOINT: &str = "wss://api.openai.com/v1/realtime";
const COMMAND_CAPACITY: usize = 256;
const MAX_FUNCTION_CALLS: usize = 64;
const MAX_HANDLED_CALLS: usize = 1_024;
const MAX_DONE_RESPONSES: usize = 256;
const MAX_ARGUMENT_BYTES: usize = 1024 * 1024;
const MAX_EVENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_IMAGE_BASE64_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESPONSE_AUDIO_BYTES: usize = AUDIO_SAMPLE_RATE as usize * 2 * 2;
const COMPUTER_ACTION_TOOL: &str = "computer_action";

/// An OpenAI Realtime provider using the GA websocket protocol.
///
/// The API key is never included in this type's [`Debug`] output. Model and voice are selected by
/// [`RealtimeConfig`] for each connection.
pub struct OpenAiProvider {
    api_key: String,
    endpoint: String,
}

impl OpenAiProvider {
    /// Create a provider using `wss://api.openai.com/v1/realtime`.
    pub fn new(api_key: impl Into<String>) -> Self {
        Self { api_key: api_key.into(), endpoint: DEFAULT_ENDPOINT.into() }
    }

    /// Create a provider from the `OPENAI_API_KEY` environment variable.
    pub fn from_env() -> Result<Self> {
        let api_key = std::env::var("OPENAI_API_KEY")
            .map_err(|_| Error::InvalidConfig("OPENAI_API_KEY is not set or is not valid Unicode".into()))?;
        if api_key.trim().is_empty() {
            return Err(Error::InvalidConfig("OPENAI_API_KEY may not be empty".into()));
        }
        Ok(Self::new(api_key))
    }

    /// Override the websocket endpoint, for example with a loopback test server.
    ///
    /// The `model` query parameter is appended to this endpoint during [`RealtimeProvider::connect`].
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = endpoint.into();
        self
    }
}

impl fmt::Debug for OpenAiProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Queries can themselves contain credentials on custom endpoints, so omit them as well.
        let endpoint = self.endpoint.split(['?', '#']).next().unwrap_or("");
        formatter
            .debug_struct("OpenAiProvider")
            .field("api_key", &"<redacted>")
            .field("endpoint", &endpoint)
            .finish()
    }
}

impl RealtimeProvider for OpenAiProvider {
    fn connect(
        &self,
        config: &RealtimeConfig,
        callback: ProviderCallback,
    ) -> Result<Arc<dyn RealtimeConnection>> {
        config.validate()?;
        if self.api_key.trim().is_empty() {
            return Err(Error::InvalidConfig("OpenAI API key may not be empty".into()));
        }

        let url = endpoint_url(&self.endpoint, &config.model)?;
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|error| Error::InvalidConfig(format!("invalid OpenAI websocket endpoint: {error}")))?;
        let authorization = HeaderValue::from_str(&format!("Bearer {}", self.api_key))
            .map_err(|_| Error::InvalidConfig("OpenAI API key contains invalid header characters".into()))?;
        request.headers_mut().insert("Authorization", authorization);

        let shared = Arc::new(Shared::default());
        let worker_shared = Arc::clone(&shared);
        let worker_callback = Arc::clone(&callback);
        let config = config.clone();
        std::thread::Builder::new().name("cu-skydive-openai".into()).spawn(move || {
            let runtime =
                match tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build() {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        worker_shared.closed.store(true, Ordering::Release);
                        worker_callback(ProviderEvent::Error(format!("OpenAI runtime failed: {error}")));
                        worker_callback(ProviderEvent::Closed);
                        return;
                    }
                };
            runtime.block_on(run_worker(request, config, worker_shared, worker_callback));
        })?;

        Ok(Arc::new(OpenAiConnection { shared }))
    }
}

struct OpenAiConnection {
    shared: Arc<Shared>,
}

impl RealtimeConnection for OpenAiConnection {
    fn send(&self, command: ProviderCommand) -> Result<()> {
        if matches!(command, ProviderCommand::Close) {
            return self.close();
        }
        if let ProviderCommand::Audio(chunk) = &command {
            if chunk.sample_rate != AUDIO_SAMPLE_RATE {
                return Err(Error::InvalidConfig(format!(
                    "OpenAI realtime audio must be {} Hz mono PCM16",
                    AUDIO_SAMPLE_RATE
                )));
            }
        }
        self.shared.enqueue(command)
    }

    fn close(&self) -> Result<()> {
        if self.shared.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        lock(&self.shared.queue).commands.clear();
        self.shared.queue_notify.notify_one();
        self.shared.close_notify.notify_one();
        Ok(())
    }
}

impl Drop for OpenAiConnection {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[derive(Default)]
struct Shared {
    queue: Mutex<CommandQueue>,
    queue_notify: Notify,
    close_notify: Notify,
    closed: AtomicBool,
}

#[derive(Default)]
struct CommandQueue {
    commands: VecDeque<ProviderCommand>,
}

impl Shared {
    fn enqueue(&self, command: ProviderCommand) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Disconnected);
        }
        {
            let mut queue = lock(&self.queue);
            if self.closed.load(Ordering::Acquire) {
                return Err(Error::Disconnected);
            }

            if matches!(command, ProviderCommand::Image { .. }) {
                // Remove the old pending frame and append the replacement, preserving its order
                // relative to intervening text, cancellation, and tool-result commands.
                if let Some(index) =
                    queue.commands.iter().rposition(|queued| matches!(queued, ProviderCommand::Image { .. }))
                {
                    queue.commands.remove(index);
                    queue.commands.push_back(command);
                    drop(queue);
                    self.queue_notify.notify_one();
                    return Ok(());
                }
            }

            if queue.commands.len() >= COMMAND_CAPACITY {
                return Err(Error::QueueFull);
            }
            queue.commands.push_back(command);
        }
        self.queue_notify.notify_one();
        Ok(())
    }

    fn finish(&self) {
        self.closed.store(true, Ordering::Release);
        lock(&self.queue).commands.clear();
        self.queue_notify.notify_one();
        self.close_notify.notify_one();
    }
}

async fn run_worker(
    request: tokio_tungstenite::tungstenite::handshake::client::Request,
    config: RealtimeConfig,
    shared: Arc<Shared>,
    callback: ProviderCallback,
) {
    let connected = tokio::select! {
        _ = shared.close_notify.notified() => return,
        result = tokio_tungstenite::connect_async(request) => result,
    };
    let (socket, _) = match connected {
        Ok(socket) => socket,
        Err(error) => {
            if !shared.closed.load(Ordering::Acquire) {
                callback(ProviderEvent::Error(format!("OpenAI websocket connection failed: {error}")));
            }
            shared.finish();
            callback(ProviderEvent::Closed);
            return;
        }
    };
    let (mut sink, mut stream) = socket.split();

    let update = Message::Text(session_update(&config).to_string().into());
    match send_ws(&mut sink, update, &shared).await {
        Ok(true) => {}
        Ok(false) => {
            shared.finish();
            callback(ProviderEvent::Closed);
            return;
        }
        Err(error) => {
            transport_failure(&shared, &callback, error);
            return;
        }
    }

    let mut parser = EventParser::default();
    let mut last_frame_item: Option<String> = None;
    'connection: loop {
        tokio::select! {
            command = next_command(&shared) => {
                let Some(command) = command else { break; };
                if matches!(command, ProviderCommand::Close) {
                    break;
                }
                let frame_item = match &command {
                    ProviderCommand::Image { sequence, .. } => Some(format!("skydive-frame-{sequence}")),
                    _ => None,
                };
                let mut messages = match command_messages(command) {
                    Ok(messages) => messages,
                    Err(error) => {
                        callback(ProviderEvent::Error(error.to_string()));
                        continue;
                    }
                };
                if let Some(item_id) = frame_item {
                    if let Some(previous) = last_frame_item.replace(item_id) {
                        messages.insert(0, json!({
                            "type": "conversation.item.delete",
                            "item_id": previous,
                        }));
                    }
                }
                for value in messages {
                    match send_ws(&mut sink, Message::Text(value.to_string().into()), &shared).await {
                        Ok(true) => {}
                        Ok(false) => break 'connection,
                        Err(error) => {
                            transport_failure(&shared, &callback, error);
                            return;
                        }
                    }
                }
            }
            incoming = stream.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        for event in parser.parse(text.as_str()) {
                            callback(event);
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {
                        callback(ProviderEvent::Error("OpenAI realtime sent an unexpected binary message".into()));
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        transport_failure(&shared, &callback, error);
                        return;
                    }
                }
            }
        }
    }

    shared.finish();
    callback(ProviderEvent::Closed);
}

fn transport_failure(shared: &Shared, callback: &ProviderCallback, error: WebSocketError) {
    if !shared.closed.load(Ordering::Acquire) {
        callback(ProviderEvent::Error(format!("OpenAI websocket failed: {error}")));
    }
    shared.finish();
    callback(ProviderEvent::Closed);
}

async fn send_ws<S>(
    sink: &mut S,
    message: Message,
    shared: &Shared,
) -> std::result::Result<bool, WebSocketError>
where
    S: Sink<Message, Error = WebSocketError> + Unpin,
{
    if shared.closed.load(Ordering::Acquire) {
        return Ok(false);
    }
    tokio::select! {
        _ = shared.close_notify.notified() => Ok(false),
        result = sink.send(message) => result.map(|()| true),
    }
}

async fn next_command(shared: &Shared) -> Option<ProviderCommand> {
    loop {
        if shared.closed.load(Ordering::Acquire) {
            return None;
        }
        {
            let mut queue = lock(&shared.queue);
            if let Some(command) = queue.commands.pop_front() {
                return Some(command);
            }
            if shared.closed.load(Ordering::Acquire) {
                return None;
            }
        }
        shared.queue_notify.notified().await;
    }
}

fn session_update(config: &RealtimeConfig) -> Value {
    let pcm = json!({"type": "audio/pcm", "rate": AUDIO_SAMPLE_RATE});
    json!({
        "type": "session.update",
        "session": {
            "type": "realtime",
            "model": config.model,
            "instructions": config.instructions,
            "output_modalities": ["audio"],
            "audio": {
                "input": {
                    "format": pcm,
                    "transcription": {"model": "gpt-4o-mini-transcribe"},
                    "turn_detection": {
                        "type": "server_vad",
                        "create_response": true,
                        "interrupt_response": true
                    }
                },
                "output": {
                    "format": pcm,
                    "voice": config.voice
                }
            },
            "tools": [computer_action_tool()],
            "tool_choice": "auto"
        }
    })
}

pub(crate) fn computer_action_tool() -> Value {
    json!({
        "type": "function",
        "name": COMPUTER_ACTION_TOOL,
        "description": "Perform exactly one validated computer, overlay, or finish action. Computer points are global logical coordinates; convert JPEG points using the latest frame metadata. Never guess an action the user did not request.",
        "parameters": {
            "type": "object",
            "oneOf": [
                tagged_schema("computer", json!({"action": computer_action_schema()}), &["action"]),
                tagged_schema("overlay", json!({"command": overlay_command_schema()}), &["command"]),
                tagged_schema(
                    "finish",
                    json!({"summary": {"type": "string", "maxLength": 4096}}),
                    &["summary"],
                ),
            ]
        }
    })
}

fn tagged_schema(tag: &str, mut properties: Value, required: &[&str]) -> Value {
    properties["type"] = json!({"const": tag});
    let mut required = required.to_vec();
    required.push("type");
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn point_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"x": {"type": "number"}, "y": {"type": "number"}},
        "required": ["x", "y"],
        "additionalProperties": false,
    })
}

fn optional_point_schema() -> Value {
    json!({"anyOf": [point_schema(), {"type": "null"}]})
}

fn rect_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "x": {"type": "number"}, "y": {"type": "number"},
            "width": {"type": "number", "exclusiveMinimum": 0},
            "height": {"type": "number", "exclusiveMinimum": 0}
        },
        "required": ["x", "y", "width", "height"],
        "additionalProperties": false,
    })
}

fn modifiers_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "cmd": {"type": "boolean"}, "shift": {"type": "boolean"},
            "alt": {"type": "boolean"}, "ctrl": {"type": "boolean"},
            "fn": {"type": "boolean"}
        },
        "additionalProperties": false,
    })
}

fn style_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "foreground": {"type": "string", "maxLength": 16},
            "background": {"type": "string", "maxLength": 16},
            "accent": {"type": "string", "maxLength": 16}
        },
        "additionalProperties": false,
    })
}

fn computer_action_schema() -> Value {
    json!({
        "type": "object",
        "oneOf": [
            tagged_schema("mouse_move", json!({"to": point_schema()}), &["to"]),
            tagged_schema("click", json!({
                "at": optional_point_schema(),
                "button": {"type": "string", "enum": ["left", "right", "middle"]},
                "count": {"type": "integer", "minimum": 1, "maximum": 3},
                "modifiers": modifiers_schema(),
            }), &[]),
            tagged_schema("scroll", json!({
                "at": optional_point_schema(),
                "dx": {"type": "number"}, "dy": {"type": "number"}
            }), &[]),
            tagged_schema(
                "type_text",
                json!({"text": {"type": "string", "maxLength": 4096}}),
                &["text"],
            ),
            tagged_schema(
                "key",
                json!({"chord": {"type": "string", "description": "For example cmd+c, return, or escape", "maxLength": 128}}),
                &["chord"],
            ),
            tagged_schema(
                "wait",
                json!({"ms": {"type": "integer", "minimum": 0, "maximum": 5000}}),
                &["ms"],
            ),
        ]
    })
}

fn overlay_command_schema() -> Value {
    json!({
        "type": "object",
        "oneOf": [
            tagged_schema("text", json!({
                "text": {"type": "string", "maxLength": 4096},
                "at": optional_point_schema(), "style": style_schema(),
                "ttl_ms": {"type": "integer", "minimum": 100, "maximum": 60000}
            }), &["text"]),
            tagged_schema("highlight", json!({
                "rect": rect_schema(), "label": {"type": "string", "maxLength": 256},
                "style": style_schema(),
                "ttl_ms": {"type": "integer", "minimum": 100, "maximum": 60000}
            }), &["rect"]),
            tagged_schema("arrow", json!({
                "from": point_schema(), "to": point_schema(), "style": style_schema(),
                "ttl_ms": {"type": "integer", "minimum": 100, "maximum": 60000}
            }), &["from", "to"]),
            tagged_schema(
                "status",
                json!({"text": {"type": "string", "maxLength": 256}}),
                &["text"],
            ),
            tagged_schema("clear", json!({}), &[]),
        ]
    })
}

fn command_messages(command: ProviderCommand) -> Result<Vec<Value>> {
    match command {
        ProviderCommand::Audio(chunk) => {
            if chunk.sample_rate != AUDIO_SAMPLE_RATE {
                return Err(Error::InvalidConfig(format!(
                    "OpenAI realtime audio must be {} Hz mono PCM16",
                    AUDIO_SAMPLE_RATE
                )));
            }
            Ok(vec![json!({
                "type": "input_audio_buffer.append",
                "audio": encode_pcm16le(&chunk.samples)
            })])
        }
        ProviderCommand::Image { jpeg_base64, width, height, sequence, bounds } => {
            if width == 0 || height == 0 || jpeg_base64.len() > MAX_IMAGE_BASE64_BYTES {
                return Err(Error::InvalidConfig("invalid dimensions or oversized JPEG frame".into()));
            }
            if !bounds.x.is_finite()
                || !bounds.y.is_finite()
                || !bounds.width.is_finite()
                || !bounds.height.is_finite()
                || bounds.width <= 0.0
                || bounds.height <= 0.0
            {
                return Err(Error::InvalidConfig("image bounds must be finite and non-empty".into()));
            }
            let context = format!(
                "Screen frame {sequence}: JPEG size {width}x{height} pixels; global logical rectangle x={}, y={}, width={}, height={}. For computer actions, convert JPEG point (px,py) to global logical point (x,y) using x={}+px*{}/{width}, y={}+py*{}/{height}. Only the newest screen frame is current.",
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
                bounds.x,
                bounds.width,
                bounds.y,
                bounds.height,
            );
            Ok(vec![json!({
                "type": "conversation.item.create",
                "item": {
                    "id": format!("skydive-frame-{sequence}"),
                    "type": "message",
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": context},
                        {
                            "type": "input_image",
                            "image_url": format!("data:image/jpeg;base64,{jpeg_base64}")
                        }
                    ]
                }
            })])
        }
        ProviderCommand::Text(text) => Ok(vec![
            json!({
                "type": "conversation.item.create",
                "item": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": text}]
                }
            }),
            json!({"type": "response.create"}),
        ]),
        ProviderCommand::CommitAudio => Ok(vec![json!({"type": "input_audio_buffer.commit"})]),
        ProviderCommand::CancelResponse => Ok(vec![json!({"type": "response.cancel"})]),
        ProviderCommand::ToolResult { call_id, output } => Ok(vec![
            json!({
                "type": "conversation.item.create",
                "item": {"type": "function_call_output", "call_id": call_id, "output": output}
            }),
            json!({"type": "response.create"}),
        ]),
        ProviderCommand::Close => Ok(Vec::new()),
    }
}

fn encode_pcm16le(samples: &[i16]) -> String {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    BASE64_STANDARD.encode(bytes)
}

fn decode_pcm16le(encoded: &str) -> std::result::Result<Vec<i16>, String> {
    // Reject oversized input before base64 decoding can allocate an attacker-controlled buffer.
    if encoded.len() > (MAX_RESPONSE_AUDIO_BYTES / 3 + 1) * 4 {
        return Err("OpenAI response audio exceeds two seconds".into());
    }
    let bytes = BASE64_STANDARD
        .decode(encoded)
        .map_err(|_| "OpenAI response audio is not valid base64".to_string())?;
    if bytes.len() % 2 != 0 {
        return Err("OpenAI response PCM16 audio has an odd byte length".into());
    }
    let (pairs, _) = bytes.as_chunks::<2>();
    Ok(pairs.iter().map(|bytes| i16::from_le_bytes(*bytes)).collect())
}

#[derive(Default)]
struct EventParser {
    calls: Vec<FunctionCall>,
    handled_calls: HashSet<String>,
    handled_order: VecDeque<String>,
    done_responses: HashSet<String>,
    done_order: VecDeque<String>,
}

struct FunctionCall {
    call_id: String,
    item_id: Option<String>,
    name: Option<String>,
    arguments: String,
    complete: bool,
    invalid: bool,
}

impl EventParser {
    fn parse(&mut self, text: &str) -> Vec<ProviderEvent> {
        if text.len() > MAX_EVENT_BYTES {
            return vec![ProviderEvent::Error("OpenAI realtime event exceeds 2 MiB".into())];
        }
        let value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(error) => {
                return vec![ProviderEvent::Error(format!("invalid OpenAI realtime JSON: {error}"))];
            }
        };
        let Some(kind) = value.get("type").and_then(Value::as_str) else {
            return vec![ProviderEvent::Error("OpenAI realtime event is missing a string type".into())];
        };
        match kind {
            "input_audio_buffer.speech_started" => vec![ProviderEvent::SpeechStarted],
            "conversation.item.input_audio_transcription.delta" => match string_field(&value, "delta") {
                Ok(text) => vec![ProviderEvent::Transcript { text: text.into(), is_final: false }],
                Err(error) => vec![ProviderEvent::Error(error)],
            },
            "conversation.item.input_audio_transcription.completed" => {
                match string_field(&value, "transcript") {
                    Ok(text) => vec![ProviderEvent::Transcript { text: text.into(), is_final: true }],
                    Err(error) => vec![ProviderEvent::Error(error)],
                }
            }
            "response.output_text.delta" => match string_field(&value, "delta") {
                Ok(text) => vec![ProviderEvent::TextDelta(text.into())],
                Err(error) => vec![ProviderEvent::Error(error)],
            },
            "response.output_audio.delta" => match string_field(&value, "delta") {
                Ok(encoded) => match decode_pcm16le(encoded) {
                    Ok(samples) => vec![ProviderEvent::AudioDelta(samples)],
                    Err(error) => vec![ProviderEvent::Error(error)],
                },
                Err(error) => vec![ProviderEvent::Error(error)],
            },
            "response.output_item.added" => self.output_item_added(&value),
            "response.function_call_arguments.delta" => self.function_delta(&value),
            "response.function_call_arguments.done" => self.function_done(&value),
            "response.done" => self.response_done(&value),
            "error" => vec![ProviderEvent::Error(
                value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("OpenAI realtime returned an unspecified error")
                    .to_string(),
            )],
            _ => Vec::new(),
        }
    }

    fn output_item_added(&mut self, value: &Value) -> Vec<ProviderEvent> {
        let Some(item) = value.get("item") else { return Vec::new() };
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            return Vec::new();
        }
        let Some(call_id) = item.get("call_id").and_then(Value::as_str).filter(|id| !id.is_empty()) else {
            return Vec::new();
        };
        let item_id = item.get("id").and_then(Value::as_str);
        let name = item.get("name").and_then(Value::as_str);
        match self.ensure_call(call_id, item_id, name) {
            Ok(_) => Vec::new(),
            Err(error) => vec![ProviderEvent::Error(error)],
        }
    }

    fn function_delta(&mut self, value: &Value) -> Vec<ProviderEvent> {
        let call_id = match string_field(value, "call_id") {
            Ok(call_id) if !call_id.is_empty() => call_id,
            Ok(_) => return vec![ProviderEvent::Error("OpenAI function call has an empty call_id".into())],
            Err(error) => return vec![ProviderEvent::Error(error)],
        };
        if self.handled_calls.contains(call_id) {
            return Vec::new();
        }
        let delta = match string_field(value, "delta") {
            Ok(delta) => delta,
            Err(error) => return vec![ProviderEvent::Error(error)],
        };
        let item_id = value.get("item_id").and_then(Value::as_str);
        let index = match self.ensure_call(call_id, item_id, None) {
            Ok(index) => index,
            Err(error) => return vec![ProviderEvent::Error(error)],
        };
        let call = &mut self.calls[index];
        if call.complete || call.invalid {
            return Vec::new();
        }
        if call.arguments.len().saturating_add(delta.len()) > MAX_ARGUMENT_BYTES {
            call.invalid = true;
            return vec![ProviderEvent::Error("OpenAI function call arguments exceed 1 MiB".into())];
        }
        call.arguments.push_str(delta);
        Vec::new()
    }

    fn function_done(&mut self, value: &Value) -> Vec<ProviderEvent> {
        let call_id = match string_field(value, "call_id") {
            Ok(call_id) if !call_id.is_empty() => call_id,
            Ok(_) => return vec![ProviderEvent::Error("OpenAI function call has an empty call_id".into())],
            Err(error) => return vec![ProviderEvent::Error(error)],
        };
        if self.handled_calls.contains(call_id) {
            return Vec::new();
        }
        let arguments = match string_field(value, "arguments") {
            Ok(arguments) => arguments,
            Err(error) => return vec![ProviderEvent::Error(error)],
        };
        let name = match string_field(value, "name") {
            Ok(name) => name,
            Err(error) => return vec![ProviderEvent::Error(error)],
        };
        let item_id = value.get("item_id").and_then(Value::as_str);
        let index = match self.ensure_call(call_id, item_id, Some(name)) {
            Ok(index) => index,
            Err(error) => return vec![ProviderEvent::Error(error)],
        };

        let mut events = Vec::new();
        {
            let call = &mut self.calls[index];
            if call.complete {
                return events;
            }
            call.complete = true;
            call.name = Some(name.into());
            if !call.invalid {
                if arguments.len() > MAX_ARGUMENT_BYTES {
                    call.invalid = true;
                    events.push(ProviderEvent::Error("OpenAI function call arguments exceed 1 MiB".into()));
                } else {
                    call.arguments.clear();
                    call.arguments.push_str(arguments);
                }
            }
        }
        events.extend(self.drain_complete_calls());
        events
    }

    fn ensure_call(
        &mut self,
        call_id: &str,
        item_id: Option<&str>,
        name: Option<&str>,
    ) -> std::result::Result<usize, String> {
        if call_id.len() > 1_024 {
            return Err("OpenAI function call_id exceeds 1 KiB".into());
        }
        if item_id.is_some_and(|id| id.len() > 1_024) || name.is_some_and(|name| name.len() > 256) {
            return Err("OpenAI function call metadata is too large".into());
        }
        if let Some(index) = self.calls.iter().position(|call| call.call_id == call_id) {
            let call = &mut self.calls[index];
            if call.item_id.is_none() {
                call.item_id = item_id.map(str::to_owned);
            }
            if call.name.is_none() {
                call.name = name.map(str::to_owned);
            }
            return Ok(index);
        }
        if self.calls.len() >= MAX_FUNCTION_CALLS {
            return Err("too many unresolved OpenAI function calls".into());
        }
        self.calls.push(FunctionCall {
            call_id: call_id.into(),
            item_id: item_id.map(str::to_owned),
            name: name.map(str::to_owned),
            arguments: String::new(),
            complete: false,
            invalid: false,
        });
        Ok(self.calls.len() - 1)
    }

    fn drain_complete_calls(&mut self) -> Vec<ProviderEvent> {
        let mut events = Vec::new();
        while self.calls.first().is_some_and(|call| call.complete) {
            let call = self.calls.remove(0);
            insert_bounded(
                &mut self.handled_calls,
                &mut self.handled_order,
                call.call_id.clone(),
                MAX_HANDLED_CALLS,
            );
            if call.invalid {
                events.push(ProviderEvent::ActionRejected {
                    call_id: call.call_id,
                    message: "OpenAI function call arguments exceed 1 MiB".into(),
                });
                continue;
            }
            if call.name.as_deref() != Some(COMPUTER_ACTION_TOOL) {
                events.push(ProviderEvent::ActionRejected {
                    call_id: call.call_id,
                    message: format!(
                        "unsupported OpenAI function call: {}",
                        call.name.as_deref().unwrap_or("<missing>")
                    ),
                });
                continue;
            }
            match serde_json::from_str::<ProposedAction>(&call.arguments) {
                Ok(action) => events.push(ProviderEvent::Action { call_id: call.call_id, action }),
                Err(error) => events.push(ProviderEvent::ActionRejected {
                    call_id: call.call_id,
                    message: format!("invalid computer_action arguments: {error}"),
                }),
            }
        }
        events
    }

    fn response_done(&mut self, value: &Value) -> Vec<ProviderEvent> {
        if let Some(response_id) = value.pointer("/response/id").and_then(Value::as_str) {
            if self.done_responses.contains(response_id) {
                return Vec::new();
            }
            insert_bounded(
                &mut self.done_responses,
                &mut self.done_order,
                response_id.into(),
                MAX_DONE_RESPONSES,
            );
        }
        vec![ProviderEvent::ResponseDone]
    }
}

fn insert_bounded(set: &mut HashSet<String>, order: &mut VecDeque<String>, value: String, capacity: usize) {
    if !set.insert(value.clone()) {
        return;
    }
    order.push_back(value);
    if order.len() > capacity {
        if let Some(oldest) = order.pop_front() {
            set.remove(&oldest);
        }
    }
}

fn string_field<'a>(value: &'a Value, field: &str) -> std::result::Result<&'a str, String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("OpenAI realtime event is missing string field {field}"))
}

fn endpoint_url(endpoint: &str, model: &str) -> Result<String> {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() {
        return Err(Error::InvalidConfig("OpenAI websocket endpoint may not be empty".into()));
    }
    if !endpoint.starts_with("ws://") && !endpoint.starts_with("wss://") {
        return Err(Error::InvalidConfig("OpenAI websocket endpoint must use ws:// or wss://".into()));
    }
    if endpoint.contains('#') {
        return Err(Error::InvalidConfig("OpenAI websocket endpoint may not contain a fragment".into()));
    }
    let separator = if endpoint.ends_with('?') || endpoint.ends_with('&') {
        ""
    } else if endpoint.contains('?') {
        "&"
    } else {
        "?"
    };
    Ok(format!("{endpoint}{separator}model={}", percent_encode(model)))
}

fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    use super::*;

    async fn recv_json<S>(socket: &mut tokio_tungstenite::WebSocketStream<S>) -> Value
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let message = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("websocket receive timed out")
            .expect("websocket ended unexpectedly")
            .expect("websocket receive failed");
        match message {
            Message::Text(text) => serde_json::from_str(text.as_str()).expect("invalid test JSON"),
            other => panic!("unexpected websocket message: {other:?}"),
        }
    }

    async fn send_json<S>(socket: &mut tokio_tungstenite::WebSocketStream<S>, value: Value)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        tokio::time::timeout(Duration::from_secs(2), socket.send(Message::Text(value.to_string().into())))
            .await
            .expect("websocket send timed out")
            .expect("websocket send failed");
    }

    #[test]
    fn pcm_codec_is_little_endian_and_rejects_partial_samples() {
        let samples = [0, 1, -1, i16::MIN, i16::MAX];
        let encoded = encode_pcm16le(&samples);
        let bytes = BASE64_STANDARD.decode(&encoded).unwrap();
        assert_eq!(bytes, [0, 0, 1, 0, 255, 255, 0, 128, 255, 127]);
        assert_eq!(decode_pcm16le(&encoded).unwrap(), samples);
        assert!(decode_pcm16le("AQ").is_err());
        assert!(decode_pcm16le("not base64").is_err());
        assert!(decode_pcm16le(&"A".repeat((MAX_RESPONSE_AUDIO_BYTES / 3 + 1) * 4)).is_err());
    }

    #[test]
    fn commands_encode_ga_events_and_jpeg_data_urls() {
        let audio =
            command_messages(ProviderCommand::Audio(crate::AudioChunk::wire(vec![1, -1]).unwrap())).unwrap();
        assert_eq!(audio[0]["type"], "input_audio_buffer.append");
        assert_eq!(BASE64_STANDARD.decode(audio[0]["audio"].as_str().unwrap()).unwrap(), [1, 0, 255, 255]);

        let image = command_messages(ProviderCommand::Image {
            jpeg_base64: "anBlZw".into(),
            width: 10,
            height: 20,
            sequence: 1,
            bounds: cu_core::Rect::new(100.0, 200.0, 1_000.0, 2_000.0),
        })
        .unwrap();
        assert_eq!(image[0]["item"]["id"], "skydive-frame-1");
        assert_eq!(image[0]["item"]["content"][1]["image_url"], "data:image/jpeg;base64,anBlZw");
        let context = image[0]["item"]["content"][0]["text"].as_str().unwrap();
        assert!(context.contains("x=100+px*1000/10"));
        assert!(context.contains("y=200+py*2000/20"));

        let text = command_messages(ProviderCommand::Text("hello".into())).unwrap();
        assert_eq!(text[0]["item"]["content"][0], json!({"type": "input_text", "text": "hello"}));
        assert_eq!(text[1], json!({"type": "response.create"}));

        let tool =
            command_messages(ProviderCommand::ToolResult { call_id: "call-1".into(), output: "ok".into() })
                .unwrap();
        assert_eq!(
            tool[0]["item"],
            json!({"type": "function_call_output", "call_id": "call-1", "output": "ok"})
        );
        assert_eq!(tool[1], json!({"type": "response.create"}));
        assert_eq!(
            command_messages(ProviderCommand::CommitAudio).unwrap()[0]["type"],
            "input_audio_buffer.commit"
        );
        assert_eq!(command_messages(ProviderCommand::CancelResponse).unwrap()[0]["type"], "response.cancel");
    }

    #[test]
    fn session_update_uses_nested_ga_audio_configuration() {
        let config = RealtimeConfig {
            model: "gpt-realtime".into(),
            voice: "alloy".into(),
            instructions: "Be safe".into(),
        };
        let update = session_update(&config);
        assert_eq!(update["session"]["model"], "gpt-realtime");
        assert_eq!(
            update["session"]["audio"]["input"]["format"],
            json!({"type": "audio/pcm", "rate": 24_000})
        );
        assert_eq!(update["session"]["audio"]["output"]["voice"], "alloy");
        assert_eq!(update["session"]["tools"][0]["name"], "computer_action");
    }

    #[test]
    fn parser_emits_stream_events_and_transport_independent_errors() {
        let mut parser = EventParser::default();
        assert_eq!(
            parser.parse(r#"{"type":"input_audio_buffer.speech_started"}"#),
            vec![ProviderEvent::SpeechStarted]
        );
        assert_eq!(
            parser.parse(r#"{"type":"conversation.item.input_audio_transcription.delta","delta":"hel"}"#),
            vec![ProviderEvent::Transcript { text: "hel".into(), is_final: false }]
        );
        assert_eq!(
            parser.parse(
                r#"{"type":"conversation.item.input_audio_transcription.completed","transcript":"hello"}"#
            ),
            vec![ProviderEvent::Transcript { text: "hello".into(), is_final: true }]
        );
        assert_eq!(
            parser.parse(r#"{"type":"response.output_text.delta","delta":"Hi"}"#),
            vec![ProviderEvent::TextDelta("Hi".into())]
        );
        let audio = encode_pcm16le(&[1, -2]);
        let event = json!({"type": "response.output_audio.delta", "delta": audio}).to_string();
        assert_eq!(parser.parse(&event), vec![ProviderEvent::AudioDelta(vec![1, -2])]);
        assert_eq!(
            parser.parse(r#"{"type":"response.done","response":{"id":"response-1"}}"#),
            vec![ProviderEvent::ResponseDone]
        );
        assert!(parser.parse(r#"{"type":"response.done","response":{"id":"response-1"}}"#).is_empty());
        assert_eq!(
            parser.parse(r#"{"type":"error","error":{"message":"bad request"}}"#),
            vec![ProviderEvent::Error("bad request".into())]
        );
        assert!(matches!(parser.parse("not json").as_slice(), [ProviderEvent::Error(_)]));
    }

    #[test]
    fn actions_wait_for_done_follow_start_order_and_deduplicate() {
        let mut parser = EventParser::default();
        let first = json!({
            "type": "response.output_item.added",
            "item": {"type": "function_call", "id": "item-a", "call_id": "call-a", "name": "computer_action"}
        });
        let second = json!({
            "type": "response.output_item.added",
            "item": {"type": "function_call", "id": "item-b", "call_id": "call-b", "name": "computer_action"}
        });
        assert!(parser.parse(&first.to_string()).is_empty());
        assert!(parser.parse(&second.to_string()).is_empty());

        let delta = json!({
            "type": "response.function_call_arguments.delta",
            "call_id": "call-a",
            "delta": "{\"type\":\"finish\""
        });
        assert!(parser.parse(&delta.to_string()).is_empty());

        let done_b = json!({
            "type": "response.function_call_arguments.done",
            "call_id": "call-b",
            "name": "computer_action",
            "arguments": "{\"type\":\"finish\",\"summary\":\"b\"}"
        });
        assert!(parser.parse(&done_b.to_string()).is_empty());

        let done_a = json!({
            "type": "response.function_call_arguments.done",
            "call_id": "call-a",
            "name": "computer_action",
            "arguments": "{\"type\":\"finish\",\"summary\":\"a\"}"
        });
        let events = parser.parse(&done_a.to_string());
        assert_eq!(events.len(), 2);
        assert!(
            matches!(&events[0], ProviderEvent::Action { call_id, action: ProposedAction::Finish { summary } } if call_id == "call-a" && summary == "a")
        );
        assert!(
            matches!(&events[1], ProviderEvent::Action { call_id, action: ProposedAction::Finish { summary } } if call_id == "call-b" && summary == "b")
        );
        assert!(parser.parse(&done_a.to_string()).is_empty());
        assert!(parser.parse(&done_b.to_string()).is_empty());
    }

    #[test]
    fn malformed_calls_emit_errors_without_actions_and_do_not_block_later_calls() {
        let mut parser = EventParser::default();
        let bad = json!({
            "type": "response.function_call_arguments.done",
            "call_id": "bad",
            "name": "computer_action",
            "arguments": "{\"type\":\"computer\",\"action\":{}}"
        });
        let events = parser.parse(&bad.to_string());
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            ProviderEvent::ActionRejected { call_id, .. } if call_id == "bad"
        ));

        let good = json!({
            "type": "response.function_call_arguments.done",
            "call_id": "good",
            "name": "computer_action",
            "arguments": "{\"type\":\"finish\",\"summary\":\"done\"}"
        });
        let events = parser.parse(&good.to_string());
        assert!(matches!(&events.as_slice(), [ProviderEvent::Action { call_id, .. }] if call_id == "good"));
    }

    #[test]
    fn parser_bookkeeping_stays_bounded() {
        let mut set = HashSet::new();
        let mut order = VecDeque::new();
        for index in 0..(MAX_HANDLED_CALLS + 1) {
            insert_bounded(&mut set, &mut order, format!("call-{index}"), MAX_HANDLED_CALLS);
        }
        assert_eq!(set.len(), MAX_HANDLED_CALLS);
        assert_eq!(order.len(), MAX_HANDLED_CALLS);
        assert!(!set.contains("call-0"));
        assert!(set.contains(&format!("call-{MAX_HANDLED_CALLS}")));

        let mut parser = EventParser::default();
        let event = parser.parse(&"x".repeat(MAX_EVENT_BYTES + 1));
        assert!(matches!(event.as_slice(), [ProviderEvent::Error(_)]));
    }

    #[test]
    fn loopback_transport_grounds_frames_and_prunes_the_previous_item() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        assert!(address.ip().is_loopback());
        let (report_tx, report_rx) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let (stream, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
                    .await
                    .expect("accept timed out")
                    .unwrap();
                let mut authorized = false;
                let mut socket = tokio::time::timeout(
                    Duration::from_secs(2),
                    tokio_tungstenite::accept_hdr_async(stream, |request: &Request, response: Response| {
                        authorized = request
                            .headers()
                            .get("Authorization")
                            .and_then(|value| value.to_str().ok())
                            == Some("Bearer test-key");
                        Ok(response)
                    }),
                )
                .await
                .expect("websocket upgrade timed out")
                .unwrap();
                report_tx.send(json!({"authorized": authorized})).unwrap();

                report_tx.send(recv_json(&mut socket).await).unwrap(); // session.update
                report_tx.send(recv_json(&mut socket).await).unwrap(); // text item
                report_tx.send(recv_json(&mut socket).await).unwrap(); // response.create
                report_tx.send(recv_json(&mut socket).await).unwrap(); // first image
                report_tx.send(recv_json(&mut socket).await).unwrap(); // delete first image
                report_tx.send(recv_json(&mut socket).await).unwrap(); // second image

                send_json(&mut socket, json!({
                    "type": "response.function_call_arguments.done",
                    "call_id": "call-loopback",
                    "name": "computer_action",
                    "arguments": "{\"type\":\"computer\",\"action\":{\"type\":\"click\",\"at\":{\"x\":12,\"y\":34}}}"
                }))
                .await;
                report_tx.send(recv_json(&mut socket).await).unwrap(); // tool output
                report_tx.send(recv_json(&mut socket).await).unwrap(); // response.create
                tokio::time::timeout(Duration::from_secs(2), socket.close(None))
                    .await
                    .expect("websocket close timed out")
                    .unwrap();
            });
        });

        let provider = OpenAiProvider::new("test-key").with_endpoint(format!("ws://{address}/realtime"));
        let (event_tx, event_rx) = std::sync::mpsc::channel();
        let connection = provider
            .connect(
                &RealtimeConfig {
                    model: "test-model".into(),
                    voice: "marin".into(),
                    instructions: "test only".into(),
                },
                Arc::new(move |event| event_tx.send(event).unwrap()),
            )
            .unwrap();

        assert_eq!(report_rx.recv_timeout(Duration::from_secs(2)).unwrap(), json!({"authorized": true}));
        assert_eq!(report_rx.recv_timeout(Duration::from_secs(2)).unwrap()["type"], "session.update");

        connection.send(ProviderCommand::Text("hello".into())).unwrap();
        assert_eq!(
            report_rx.recv_timeout(Duration::from_secs(2)).unwrap()["type"],
            "conversation.item.create"
        );
        assert_eq!(report_rx.recv_timeout(Duration::from_secs(2)).unwrap()["type"], "response.create");

        for sequence in [1, 2] {
            connection
                .send(ProviderCommand::Image {
                    jpeg_base64: "anBlZw".into(),
                    width: 10,
                    height: 20,
                    sequence,
                    bounds: cu_core::Rect::new(100.0, 200.0, 1_000.0, 2_000.0),
                })
                .unwrap();
            if sequence == 2 {
                let delete = report_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                assert_eq!(delete["type"], "conversation.item.delete");
                assert_eq!(delete["item_id"], "skydive-frame-1");
            }
            let image = report_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(image["type"], "conversation.item.create");
            assert_eq!(image["item"]["id"], format!("skydive-frame-{sequence}"));
            assert!(image["item"]["content"][0]["text"].as_str().unwrap().contains("global logical"));
        }

        let action = event_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            action,
            ProviderEvent::Action { ref call_id, action: ProposedAction::Computer { .. } }
                if call_id == "call-loopback"
        ));
        connection
            .send(ProviderCommand::ToolResult {
                call_id: "call-loopback".into(),
                output: "{\"ok\":true}".into(),
            })
            .unwrap();
        let output = report_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(output["item"]["call_id"], "call-loopback");
        assert_eq!(report_rx.recv_timeout(Duration::from_secs(2)).unwrap()["type"], "response.create");

        loop {
            match event_rx.recv_timeout(Duration::from_secs(2)).unwrap() {
                ProviderEvent::Closed => break,
                ProviderEvent::Error(message) => panic!("unexpected provider error: {message}"),
                _ => {}
            }
        }
        connection.close().unwrap();
        server.join().unwrap();
    }

    #[test]
    fn endpoint_and_debug_output_do_not_expose_secrets() {
        assert_eq!(
            endpoint_url("ws://127.0.0.1:9000/realtime", "model /?").unwrap(),
            "ws://127.0.0.1:9000/realtime?model=model%20%2F%3F"
        );
        let provider =
            OpenAiProvider::new("super-secret-key").with_endpoint("ws://localhost:9000?token=also-secret");
        let debug = format!("{provider:?}");
        assert!(!debug.contains("super-secret-key"));
        assert!(!debug.contains("also-secret"));
        assert!(debug.contains("<redacted>"));
    }
}
