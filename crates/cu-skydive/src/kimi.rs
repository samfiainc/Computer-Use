//! Daytona-hosted Kimi chat-completions action provider.
//!
//! Kimi receives complete local speech transcripts and the latest JPEG frame. It never receives
//! microphone audio. Latency strategy:
//!
//! - Common commands ("open chrome", "go to youtube") are resolved locally by [`crate::intent`]
//!   and never reach the network.
//! - Model reasoning is disabled (`chat_template_kwargs.thinking = false`); it roughly halves
//!   time-to-first-token for short computer-use turns.
//! - Responses are streamed: reply text reaches the UI token by token, and each tool call is
//!   dispatched as soon as the stream completes rather than after a second request.
//! - Tools are flat and specific (`open_app`, `click`, `type_text`, ...). Click coordinates are in
//!   screenshot pixels and are converted to global points locally, so the model never does math.
//! - Every action tool takes `done`; the model sets it when no follow-up look at the screen is
//!   needed, which skips the confirmation round trip.

use std::collections::VecDeque;
use std::fmt;
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cu_core::{Action, KeyChord, Modifiers, MouseButton, Point, Rect};
use reqwest::blocking::Client;
use reqwest::header::{HeaderMap, HeaderValue, CONTENT_TYPE};
use serde_json::{json, Value};

use crate::intent::{AppIndex, Intent};
use crate::provider::ProviderCallback;
use crate::{
    Error, ProposedAction, ProviderCommand, ProviderEvent, RealtimeConfig, RealtimeConnection,
    RealtimeProvider, Result,
};

const COMMAND_CAPACITY: usize = 64;
const MAX_ACTION_ROUNDS: usize = 12;
const MAX_HISTORY_TURNS: usize = 6;
const MAX_TOKENS: u32 = 400;
/// How long to wait for a frame captured after the last action before the next model round.
const FRESH_FRAME_TIMEOUT: Duration = Duration::from_millis(700);
/// Let the UI settle after an action before using a frame as its result.
const SETTLE: Duration = Duration::from_millis(120);

/// Recommended system instructions for [`KimiProvider`]. Pass as [`RealtimeConfig::instructions`].
pub const KIMI_INSTRUCTIONS: &str = "\
You are Skydive, a fast voice assistant that controls the user's Mac. The user speaks; you see \
their screen.

Rules:
- ALWAYS begin with a very short reply in plain text (2-8 words), e.g. \"Opening Chrome.\", \
\"Sure, searching now.\", \"Hey! What can I do?\". It is shown in a small bar, so no markdown.
- If the user is just chatting or asking a question, answer briefly in text and call no tools.
- To act, call tools immediately in the same message. Never ask for confirmation of an \
explicit request.
- Prefer open_app to launch or switch apps and open_url for websites; never click Dock or \
Launchpad icons to open apps. Use key shortcuts when they are reliable (cmd+t new tab, cmd+l \
address bar, cmd+w close tab, cmd+q quit, cmd+space Spotlight).
- click/scroll coordinates are pixels in the latest screenshot. Aim at the center of the target.
- Set done=true on your last tool call when the request will be complete without checking the \
screen again (e.g. open_app, open_url, a keyboard shortcut). Use done=false when you need to see \
the result to continue.
- After seeing the result of done=false actions, continue, or reply with a short final sentence \
and no tool calls when finished.
- Transcripts come from speech recognition and may contain mistakes; infer the most likely intent.";

/// An OpenAI-compatible Kimi endpoint protected by `x-daytona-preview-token`.
pub struct KimiProvider {
    base_url: String,
    token: String,
    callback: Mutex<Option<ProviderCallback>>,
    apps: Mutex<Option<Arc<AppIndex>>>,
}

impl KimiProvider {
    /// Construct an inactive provider. No request is made until a text turn is submitted.
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').into(),
            token: token.into(),
            callback: Mutex::new(None),
            apps: Mutex::new(None),
        }
    }

    /// Use a prebuilt app index instead of scanning `/Applications` at connect.
    pub fn with_app_index(self, apps: AppIndex) -> Self {
        *lock(&self.apps) = Some(Arc::new(apps));
        self
    }

    /// Publish a local speech-recognition transcript to session listeners.
    pub fn publish_transcript(&self, text: String, is_final: bool) {
        if let Some(callback) = lock(&self.callback).as_ref() {
            callback(ProviderEvent::Transcript { text, is_final });
        }
    }

    /// Notify listeners that local endpointing detected speech.
    pub fn publish_speech_started(&self) {
        if let Some(callback) = lock(&self.callback).as_ref() {
            callback(ProviderEvent::SpeechStarted);
        }
    }

    fn chat_url(&self) -> Result<String> {
        if !(self.base_url.starts_with("https://") || self.base_url.starts_with("http://127.0.0.1")) {
            return Err(Error::InvalidConfig("Kimi base URL must use HTTPS or loopback HTTP".into()));
        }
        if self.token.trim().is_empty() {
            return Err(Error::InvalidConfig("Daytona preview token may not be empty".into()));
        }
        Ok(format!("{}/chat/completions", self.base_url))
    }
}

impl fmt::Debug for KimiProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KimiProvider")
            .field("base_url", &self.base_url)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl RealtimeProvider for KimiProvider {
    fn connect(
        &self,
        config: &RealtimeConfig,
        callback: ProviderCallback,
    ) -> Result<Arc<dyn RealtimeConnection>> {
        config.validate()?;
        let url = self.chat_url()?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            "x-daytona-preview-token",
            HeaderValue::from_str(&self.token).map_err(|_| {
                Error::InvalidConfig("Daytona preview token contains invalid header characters".into())
            })?,
        );
        let client = Client::builder()
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .pool_idle_timeout(Duration::from_secs(300))
            .tcp_nodelay(true)
            .build()
            .map_err(|error| Error::Provider(format!("Kimi HTTP client failed: {error}")))?;
        *lock(&self.callback) = Some(Arc::clone(&callback));

        // Warm TLS and the connection pool so the first spoken turn does not pay for a handshake.
        let warm_client = client.clone();
        let warm_url = format!("{}/models", self.base_url);
        let _ = std::thread::Builder::new().name("cu-skydive-kimi-warm".into()).spawn(move || {
            let _ = warm_client.get(warm_url).send();
        });

        let apps = lock(&self.apps).get_or_insert_with(|| Arc::new(AppIndex::scan())).clone();
        let shared = Arc::new(Shared::default());
        let worker_shared = Arc::clone(&shared);
        let worker = Worker {
            client,
            url,
            model: config.model.clone(),
            system: system_prompt(&config.instructions, &apps),
            apps,
            shared: worker_shared,
            callback,
            history: VecDeque::new(),
            local_calls: 0,
        };
        std::thread::Builder::new().name("cu-skydive-kimi".into()).spawn(move || worker.run())?;
        Ok(Arc::new(KimiConnection { shared }))
    }
}

fn system_prompt(instructions: &str, apps: &AppIndex) -> String {
    let base = if instructions.trim().is_empty() { KIMI_INSTRUCTIONS } else { instructions };
    if apps.is_empty() {
        return base.to_owned();
    }
    let names: Vec<&str> = apps.names().take(200).collect();
    format!("{base}\n\nInstalled apps (use these exact names with open_app): {}", names.join(", "))
}

struct KimiConnection {
    shared: Arc<Shared>,
}

impl RealtimeConnection for KimiConnection {
    fn send(&self, command: ProviderCommand) -> Result<()> {
        self.shared.enqueue(command)
    }

    fn close(&self) -> Result<()> {
        self.shared.close();
        Ok(())
    }
}

impl Drop for KimiConnection {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    ready: Condvar,
    closed: AtomicBool,
    generation: AtomicU64,
}

#[derive(Default)]
struct State {
    commands: VecDeque<ProviderCommand>,
    latest_image: Option<ImageContext>,
}

#[derive(Clone)]
struct ImageContext {
    jpeg_base64: Arc<str>,
    width: u32,
    height: u32,
    bounds: Rect,
    received: Instant,
}

impl ImageContext {
    /// Map a screenshot pixel to a global logical point, clamped to the captured area.
    fn to_global(&self, x: f64, y: f64) -> Point {
        let px = x.clamp(0.0, f64::from(self.width));
        let py = y.clamp(0.0, f64::from(self.height));
        Point::new(
            self.bounds.x + px * self.bounds.width / f64::from(self.width),
            self.bounds.y + py * self.bounds.height / f64::from(self.height),
        )
    }
}

impl Shared {
    fn enqueue(&self, command: ProviderCommand) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Disconnected);
        }
        if let ProviderCommand::Image { jpeg_base64, width, height, bounds, .. } = command {
            lock(&self.state).latest_image = Some(ImageContext {
                jpeg_base64: jpeg_base64.into(),
                width,
                height,
                bounds,
                received: Instant::now(),
            });
            self.ready.notify_all();
            return Ok(());
        }
        if matches!(command, ProviderCommand::Text(_) | ProviderCommand::CancelResponse) {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
        if matches!(command, ProviderCommand::Close) {
            self.close();
            return Ok(());
        }
        {
            let mut state = lock(&self.state);
            if self.closed.load(Ordering::Acquire) {
                return Err(Error::Disconnected);
            }
            if state.commands.len() >= COMMAND_CAPACITY {
                return Err(Error::QueueFull);
            }
            state.commands.push_back(command);
        }
        self.ready.notify_all();
        Ok(())
    }

    fn next(&self) -> Option<ProviderCommand> {
        let mut state = lock(&self.state);
        loop {
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            if let Some(command) = state.commands.pop_front() {
                return Some(command);
            }
            state = self.ready.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn latest_image(&self) -> Option<ImageContext> {
        lock(&self.state).latest_image.clone()
    }

    /// Wait until a frame received after `after` exists, or the timeout elapses.
    fn fresh_image(&self, after: Instant, generation: u64) -> Option<ImageContext> {
        let deadline = Instant::now() + FRESH_FRAME_TIMEOUT;
        let mut state = lock(&self.state);
        loop {
            if let Some(image) = &state.latest_image {
                if image.received > after {
                    return Some(image.clone());
                }
            }
            let now = Instant::now();
            if now >= deadline
                || self.closed.load(Ordering::Acquire)
                || generation != self.generation()
                || !state.commands.is_empty()
            {
                return state.latest_image.clone();
            }
            state = self
                .ready
                .wait_timeout(state, deadline - now)
                .map(|(state, _)| state)
                .unwrap_or_else(|poisoned| poisoned.into_inner().0);
        }
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        lock(&self.state).commands.clear();
        self.ready.notify_all();
    }
}

struct Worker {
    client: Client,
    url: String,
    model: String,
    system: String,
    apps: Arc<AppIndex>,
    shared: Arc<Shared>,
    callback: ProviderCallback,
    /// Recent `(user, assistant)` text exchanges, oldest first. Never contains images.
    history: VecDeque<(String, String)>,
    local_calls: u64,
}

enum Outcome {
    /// The turn finished; record this assistant summary in history.
    Done(String),
    /// A newer user turn arrived and must run next.
    Superseded(String),
    /// Interrupted or closed; drop the turn silently.
    Stopped,
}

enum ToolWait {
    Result(String),
    NewText(String),
    Stopped,
}

impl Worker {
    fn run(mut self) {
        let mut pending = None;
        loop {
            let command = match pending.take() {
                Some(text) => ProviderCommand::Text(text),
                None => match self.shared.next() {
                    Some(command) => command,
                    None => break,
                },
            };
            match command {
                ProviderCommand::Text(text) => {
                    let generation = self.shared.generation();
                    match self.turn(&text, generation) {
                        Outcome::Done(summary) => self.remember(text, summary),
                        Outcome::Superseded(next) => pending = Some(next),
                        Outcome::Stopped => {}
                    }
                }
                ProviderCommand::Audio(_) | ProviderCommand::CommitAudio => {
                    self.emit(ProviderEvent::Error(
                        "Kimi uses the local speech transcriber, not realtime audio".into(),
                    ));
                }
                _ => {}
            }
            if self.shared.closed.load(Ordering::Acquire) {
                break;
            }
        }
        self.shared.close();
        self.emit(ProviderEvent::Closed);
    }

    fn emit(&self, event: ProviderEvent) {
        (self.callback)(event);
    }

    fn current(&self, generation: u64) -> bool {
        generation == self.shared.generation() && !self.shared.closed.load(Ordering::Acquire)
    }

    fn remember(&mut self, user: String, assistant: String) {
        self.history.push_back((user, assistant));
        while self.history.len() > MAX_HISTORY_TURNS {
            self.history.pop_front();
        }
    }

    fn turn(&mut self, text: &str, generation: u64) -> Outcome {
        if let Some(intent) = self.apps.parse(text) {
            return self.local_turn(intent, generation);
        }
        self.model_turn(text, generation)
    }

    /// Execute a locally resolved command with no network round trip.
    fn local_turn(&mut self, intent: Intent, generation: u64) -> Outcome {
        let ack = intent.acknowledgement();
        self.emit(ProviderEvent::TextDelta(ack.clone()));
        self.local_calls += 1;
        let call_id = format!("local-{}", self.local_calls);
        let action = match intent {
            Intent::OpenApp { name } => ProposedAction::OpenApp { name },
            Intent::OpenUrl { url } => ProposedAction::OpenUrl { url },
        };
        self.emit(ProviderEvent::Action { call_id: call_id.clone(), action });
        match self.wait_for_tool_result(&call_id, generation) {
            ToolWait::Result(output) => {
                if tool_failed(&output) {
                    self.emit(ProviderEvent::TextDelta(format!(" — failed: {}", tool_error(&output))));
                }
                self.emit(ProviderEvent::ResponseDone);
                Outcome::Done(format!("{ack}. (result: {output})"))
            }
            ToolWait::NewText(text) => Outcome::Superseded(text),
            ToolWait::Stopped => Outcome::Stopped,
        }
    }

    fn model_turn(&mut self, text: &str, generation: u64) -> Outcome {
        let mut messages = vec![json!({"role": "system", "content": self.system})];
        for (user, assistant) in &self.history {
            messages.push(json!({"role": "user", "content": user}));
            messages.push(json!({"role": "assistant", "content": assistant}));
        }
        let mut image = self.shared.latest_image();
        messages.push(user_message(text, image.as_ref()));
        let mut transcript = String::new();

        for _ in 0..MAX_ACTION_ROUNDS {
            let reply = match self.stream(&messages, generation) {
                Ok(Some(reply)) => reply,
                Ok(None) => return self.stopped_or_superseded(),
                Err(message) => {
                    if self.current(generation) {
                        self.emit(ProviderEvent::Error(message));
                        self.emit(ProviderEvent::ResponseDone);
                    }
                    return Outcome::Done(transcript);
                }
            };
            if !reply.content.trim().is_empty() {
                append_sentence(&mut transcript, reply.content.trim());
            }
            if reply.calls.is_empty() {
                self.emit(ProviderEvent::ResponseDone);
                return Outcome::Done(transcript);
            }
            messages.push(json!({
                "role": "assistant",
                "content": if reply.content.is_empty() { Value::Null } else { Value::String(reply.content.clone()) },
                "tool_calls": reply.calls.iter().map(StreamedCall::to_json).collect::<Vec<_>>(),
            }));

            let mut finished = false;
            for call in &reply.calls {
                let (action, done) = map_tool(&call.name, &call.arguments, image.as_ref());
                finished |= done;
                match action {
                    Ok(Some(action)) => {
                        append_sentence(&mut transcript, &format!("[{}]", describe(&action)));
                        self.emit(ProviderEvent::Action { call_id: call.id.clone(), action });
                    }
                    Ok(None) => {
                        // `done` with no action: acknowledge locally, nothing to execute.
                        messages.push(tool_message(&call.id, r#"{"ok":true}"#));
                        continue;
                    }
                    Err(message) => {
                        self.emit(ProviderEvent::ActionRejected { call_id: call.id.clone(), message })
                    }
                }
                match self.wait_for_tool_result(&call.id, generation) {
                    ToolWait::Result(output) => {
                        if tool_failed(&output) {
                            finished = false;
                        }
                        messages.push(tool_message(&call.id, &output));
                    }
                    ToolWait::NewText(next) => return Outcome::Superseded(next),
                    ToolWait::Stopped => return Outcome::Stopped,
                }
            }
            if finished {
                self.emit(ProviderEvent::ResponseDone);
                return Outcome::Done(transcript);
            }

            // Show the model what its actions did, keeping only one screenshot in the request.
            let acted_at = Instant::now();
            std::thread::sleep(SETTLE);
            image = self.shared.fresh_image(acted_at, generation);
            if !self.current(generation) {
                return self.stopped_or_superseded();
            }
            strip_images(&mut messages);
            messages.push(user_message(
                "Screen after your actions. Continue or reply briefly if done.",
                image.as_ref(),
            ));
        }
        self.emit(ProviderEvent::Error("Kimi action round limit reached".into()));
        self.emit(ProviderEvent::ResponseDone);
        Outcome::Done(transcript)
    }

    /// After an invalidated generation, find whether a new text turn is queued.
    fn stopped_or_superseded(&self) -> Outcome {
        let mut state = lock(&self.shared.state);
        while let Some(command) = state.commands.pop_front() {
            if let ProviderCommand::Text(text) = command {
                return Outcome::Superseded(text);
            }
        }
        Outcome::Stopped
    }

    /// Stream one completion. Text deltas are forwarded immediately. Returns `Ok(None)` when the
    /// turn was invalidated mid-stream.
    fn stream(&self, messages: &[Value], generation: u64) -> std::result::Result<Option<Reply>, String> {
        let body = json!({
            "model": self.model,
            "messages": messages,
            "tools": tool_definitions(),
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "chat_template_kwargs": {"thinking": false},
            "max_tokens": MAX_TOKENS,
            "temperature": 0,
            "stream": true,
        });
        let response = self
            .client
            .post(&self.url)
            .json(&body)
            .send()
            .map_err(|error| format!("Kimi request failed: {error}"))?;
        if !self.current(generation) {
            return Ok(None);
        }
        let status = response.status();
        if !status.is_success() {
            let text = response.text().unwrap_or_default();
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| value.pointer("/error/message").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_else(|| text.chars().take(200).collect());
            return Err(format!("Kimi HTTP {status}: {message}"));
        }
        let mut accumulator = StreamAccumulator::default();
        for line in BufReader::new(response).lines() {
            if !self.current(generation) {
                return Ok(None);
            }
            let line = line.map_err(|error| format!("Kimi stream failed: {error}"))?;
            let Some(data) = line.strip_prefix("data:") else { continue };
            match accumulator.feed(data.trim()) {
                Ok(Some(delta)) => self.emit(ProviderEvent::TextDelta(delta)),
                Ok(None) => {}
                Err(StreamEnd) => break,
            }
        }
        if !self.current(generation) {
            return Ok(None);
        }
        Ok(Some(accumulator.finish()))
    }

    fn wait_for_tool_result(&self, call_id: &str, generation: u64) -> ToolWait {
        loop {
            let Some(command) = self.shared.next() else { return ToolWait::Stopped };
            match command {
                ProviderCommand::ToolResult { call_id: result_id, output } if result_id == call_id => {
                    return ToolWait::Result(output);
                }
                ProviderCommand::Text(text) => return ToolWait::NewText(text),
                ProviderCommand::CancelResponse | ProviderCommand::Close => return ToolWait::Stopped,
                _ if generation != self.shared.generation() => return ToolWait::Stopped,
                _ => {}
            }
        }
    }
}

fn append_sentence(target: &mut String, text: &str) {
    if !target.is_empty() {
        target.push(' ');
    }
    target.push_str(text);
}

fn tool_failed(output: &str) -> bool {
    serde_json::from_str::<Value>(output).ok().and_then(|v| v.get("ok").and_then(Value::as_bool))
        == Some(false)
}

fn tool_error(output: &str) -> String {
    serde_json::from_str::<Value>(output)
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| output.to_owned())
}

fn tool_message(call_id: &str, output: &str) -> Value {
    json!({"role": "tool", "tool_call_id": call_id, "content": output})
}

fn user_message(text: &str, image: Option<&ImageContext>) -> Value {
    let Some(image) = image else {
        return json!({"role": "user", "content": text});
    };
    json!({"role": "user", "content": [
        {"type": "text", "text": format!("{text}\n\n(Screenshot is {}x{} pixels.)", image.width, image.height)},
        {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{}", image.jpeg_base64)}},
    ]})
}

/// Replace earlier screenshots with a placeholder so each request carries one image.
fn strip_images(messages: &mut [Value]) {
    for message in messages {
        if let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) {
            for part in parts.iter_mut() {
                if part.get("type").and_then(Value::as_str) == Some("image_url") {
                    *part = json!({"type": "text", "text": "[earlier screenshot omitted]"});
                }
            }
        }
    }
}

fn describe(action: &ProposedAction) -> String {
    match action {
        ProposedAction::OpenApp { name } => format!("opened {name}"),
        ProposedAction::OpenUrl { url } => format!("opened {url}"),
        ProposedAction::Computer { action: Action::TypeText { text } } => format!("typed {text:?}"),
        ProposedAction::Computer { action: Action::Key { chord } } => format!("pressed {chord}"),
        ProposedAction::Computer { action } => action.kind().to_owned(),
        _ => "acted".into(),
    }
}

/// OpenAI-style function definitions for the flat Kimi tool set.
pub(crate) fn tool_definitions() -> Value {
    let done = json!({"type": "boolean", "description": "true if this is the last step and the request is complete without looking at the screen again"});
    let tool = |name: &str, description: &str, mut properties: Value, required: &[&str]| {
        properties["done"] = done.clone();
        json!({"type": "function", "function": {
            "name": name,
            "description": description,
            "parameters": {"type": "object", "properties": properties, "required": required},
        }})
    };
    json!([
        tool(
            "open_app",
            "Launch an app or switch to it if already running.",
            json!({"name": {"type": "string", "description": "Exact installed app name, e.g. Google Chrome"}}),
            &["name"]
        ),
        tool(
            "open_url",
            "Open a website in the default browser.",
            json!({"url": {"type": "string", "description": "Full URL, e.g. https://youtube.com"}}),
            &["url"]
        ),
        tool(
            "click",
            "Click at a point in the latest screenshot.",
            json!({
                "x": {"type": "number", "description": "screenshot pixel x"},
                "y": {"type": "number", "description": "screenshot pixel y"},
                "button": {"type": "string", "enum": ["left", "right"]},
                "clicks": {"type": "integer", "enum": [1, 2, 3]},
            }),
            &["x", "y"]
        ),
        tool(
            "type_text",
            "Type text into the focused field.",
            json!({
                "text": {"type": "string"},
                "submit": {"type": "boolean", "description": "press Return after typing"},
            }),
            &["text"]
        ),
        tool(
            "key",
            "Press a key or shortcut such as return, escape, tab, cmd+t, cmd+shift+n, down.",
            json!({"keys": {"type": "string"}}),
            &["keys"]
        ),
        tool(
            "scroll",
            "Scroll at a point in the latest screenshot.",
            json!({
                "x": {"type": "number"}, "y": {"type": "number"},
                "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                "amount": {"type": "integer", "description": "notches, default 5"},
            }),
            &["direction"]
        ),
        tool(
            "wait",
            "Wait for the screen to update.",
            json!({"ms": {"type": "integer", "description": "milliseconds, at most 3000"}}),
            &["ms"]
        ),
    ])
}

/// Map one tool call to a validated action. Returns `(action, done)`; `Ok(None)` means nothing
/// to execute. Errors are reported to the model as rejected calls.
fn map_tool(
    name: &str,
    arguments: &str,
    image: Option<&ImageContext>,
) -> (std::result::Result<Option<ProposedAction>, String>, bool) {
    let args: Value = match serde_json::from_str(if arguments.trim().is_empty() { "{}" } else { arguments }) {
        Ok(Value::Object(map)) => Value::Object(map),
        Ok(_) | Err(_) => return (Err(format!("{name}: arguments must be a JSON object")), false),
    };
    let done = args.get("done").and_then(Value::as_bool).unwrap_or(false);
    let string = |key: &str| args.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let number = |key: &str| args.get(key).and_then(Value::as_f64).filter(|n| n.is_finite());
    let point = || -> std::result::Result<Option<Point>, String> {
        match (number("x"), number("y")) {
            (Some(x), Some(y)) => match image {
                Some(image) => Ok(Some(image.to_global(x, y))),
                None => Err("no screenshot is available; use open_app, open_url, or key".into()),
            },
            _ => Ok(None),
        }
    };
    let computer = |action: Action| Ok(Some(ProposedAction::Computer { action }));
    let result = match name {
        "open_app" => match string("name") {
            Some(name) => Ok(Some(ProposedAction::OpenApp { name: name.to_owned() })),
            None => Err("open_app requires name".into()),
        },
        "open_url" => match string("url") {
            Some(url) if url.contains("://") => Ok(Some(ProposedAction::OpenUrl { url: url.to_owned() })),
            Some(url) => Ok(Some(ProposedAction::OpenUrl { url: format!("https://{url}") })),
            None => Err("open_url requires url".into()),
        },
        "click" => match point() {
            Ok(Some(at)) => {
                let button = match string("button") {
                    Some("right") => MouseButton::Right,
                    _ => MouseButton::Left,
                };
                let count = args.get("clicks").and_then(Value::as_u64).unwrap_or(1).clamp(1, 3) as u8;
                computer(Action::Click { at: Some(at), button, count, modifiers: Modifiers::NONE })
            }
            Ok(None) => Err("click requires x and y".into()),
            Err(error) => Err(error),
        },
        "type_text" => match args.get("text").and_then(Value::as_str) {
            Some(text) if !text.is_empty() => {
                let mut text = text.to_owned();
                if args.get("submit").and_then(Value::as_bool) == Some(true) {
                    text.push('\n');
                }
                computer(Action::TypeText { text })
            }
            _ => Err("type_text requires text".into()),
        },
        "key" => match string("keys").or_else(|| string("key")) {
            Some(keys) => match normalize_chord(keys).parse::<KeyChord>() {
                Ok(chord) => computer(Action::Key { chord }),
                Err(error) => Err(format!("invalid key {keys:?}: {error}")),
            },
            None => Err("key requires keys".into()),
        },
        "scroll" => {
            let notches = args.get("amount").and_then(Value::as_f64).unwrap_or(5.0).clamp(1.0, 50.0);
            let distance = notches * 60.0;
            let (dx, dy) = match string("direction") {
                Some("up") => (0.0, -distance),
                Some("left") => (-distance, 0.0),
                Some("right") => (distance, 0.0),
                _ => (0.0, distance),
            };
            match point() {
                Ok(at) => computer(Action::Scroll { at, dx, dy }),
                Err(error) => Err(error),
            }
        }
        "wait" => {
            let ms = args.get("ms").and_then(Value::as_u64).unwrap_or(500).min(3_000) as u32;
            computer(Action::Wait { ms })
        }
        "done" | "finish" => Ok(None),
        other => Err(format!("unknown tool {other:?}")),
    };
    (result, done || matches!(name, "done" | "finish"))
}

/// Accept common spoken/model spellings: "command+T", "Cmd + Shift + N", "enter".
fn normalize_chord(keys: &str) -> String {
    keys.split('+')
        .map(|part| {
            let part = part.trim().to_lowercase();
            match part.as_str() {
                "command" | "⌘" => "cmd".to_owned(),
                "option" | "opt" => "alt".to_owned(),
                "control" => "ctrl".to_owned(),
                "enter" => "return".to_owned(),
                "esc" => "escape".to_owned(),
                _ => part,
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// One assistant message assembled from a stream.
#[derive(Debug, Default)]
struct Reply {
    content: String,
    calls: Vec<StreamedCall>,
}

#[derive(Debug, Default, Clone, PartialEq)]
struct StreamedCall {
    id: String,
    name: String,
    arguments: String,
}

impl StreamedCall {
    fn to_json(&self) -> Value {
        json!({"id": self.id, "type": "function", "function": {"name": self.name, "arguments": self.arguments}})
    }
}

/// Marker for the `[DONE]` sentinel.
struct StreamEnd;

/// Incremental parser for OpenAI-compatible chat-completion SSE `data:` payloads.
#[derive(Debug, Default)]
struct StreamAccumulator {
    content: String,
    calls: Vec<StreamedCall>,
    anonymous_calls: u32,
}

impl StreamAccumulator {
    /// Feed one `data:` payload. Returns any new visible text.
    fn feed(&mut self, data: &str) -> std::result::Result<Option<String>, StreamEnd> {
        if data == "[DONE]" {
            return Err(StreamEnd);
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else { return Ok(None) };
        let Some(delta) = chunk.pointer("/choices/0/delta") else { return Ok(None) };
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                while self.calls.len() <= index {
                    self.calls.push(StreamedCall::default());
                }
                let slot = &mut self.calls[index];
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    slot.id = id.to_owned();
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    slot.name.push_str(name);
                }
                if let Some(arguments) = call.pointer("/function/arguments").and_then(Value::as_str) {
                    slot.arguments.push_str(arguments);
                }
            }
        }
        match delta.get("content").and_then(Value::as_str) {
            Some(text) if !text.is_empty() => {
                self.content.push_str(text);
                Ok(Some(text.to_owned()))
            }
            _ => Ok(None),
        }
    }

    fn finish(mut self) -> Reply {
        self.calls.retain(|call| !call.name.is_empty());
        for call in &mut self.calls {
            if call.id.is_empty() {
                self.anonymous_calls += 1;
                call.id = format!("call-{}", self.anonymous_calls);
            }
        }
        Reply { content: self.content, calls: self.calls }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> ImageContext {
        ImageContext {
            jpeg_base64: "anBlZw".into(),
            width: 1000,
            height: 500,
            bounds: Rect::new(-200.0, 0.0, 2000.0, 1000.0),
            received: Instant::now(),
        }
    }

    #[test]
    fn debug_does_not_expose_token() {
        let provider = KimiProvider::new("https://example.invalid/v1", "secret-token");
        let debug = format!("{provider:?}");
        assert!(!debug.contains("secret-token"));
        assert!(debug.contains("redacted"));
    }

    #[test]
    fn image_commands_replace_without_filling_action_queue() {
        let shared = Shared::default();
        for sequence in 0..100 {
            shared
                .enqueue(ProviderCommand::Image {
                    jpeg_base64: "anBlZw".into(),
                    width: 1,
                    height: sequence as u32 + 1,
                    sequence,
                    bounds: Rect::new(0.0, 0.0, 1.0, 1.0),
                })
                .unwrap();
        }
        assert_eq!(shared.latest_image().unwrap().height, 100);
        assert!(lock(&shared.state).commands.is_empty());
        shared.close();
    }

    #[test]
    fn stream_accumulates_text_and_fragmented_tool_calls() {
        let mut acc = StreamAccumulator::default();
        let chunks = [
            r#"{"choices":[{"delta":{"content":"Opening "}}]}"#,
            r#"{"choices":[{"delta":{"content":"Chrome."}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"open_app","arguments":"{\"na"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"me\":\"Google Chrome\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"reasoning":"ignored"}}]}"#,
            "not json",
        ];
        let mut text = String::new();
        for chunk in chunks {
            if let Ok(Some(delta)) = acc.feed(chunk) {
                text.push_str(&delta);
            }
        }
        assert!(acc.feed("[DONE]").is_err());
        let reply = acc.finish();
        assert_eq!(text, "Opening Chrome.");
        assert_eq!(reply.content, "Opening Chrome.");
        assert_eq!(
            reply.calls,
            vec![StreamedCall {
                id: "c1".into(),
                name: "open_app".into(),
                arguments: r#"{"name":"Google Chrome"}"#.into()
            }]
        );
    }

    #[test]
    fn clicks_convert_screenshot_pixels_to_global_points() {
        let (action, done) = map_tool("click", r#"{"x":500,"y":250,"clicks":2,"done":true}"#, Some(&image()));
        assert!(done);
        match action.unwrap().unwrap() {
            ProposedAction::Computer { action: Action::Click { at: Some(at), count, button, .. } } => {
                assert_eq!((at.x, at.y), (800.0, 500.0));
                assert_eq!(count, 2);
                assert_eq!(button, MouseButton::Left);
            }
            other => panic!("unexpected {other:?}"),
        }
        let (action, _) = map_tool("click", r#"{"x":5,"y":5}"#, None);
        assert!(action.is_err());
    }

    #[test]
    fn maps_app_url_text_and_keys() {
        let (action, done) = map_tool("open_app", r#"{"name":"Google Chrome","done":true}"#, None);
        assert_eq!(action.unwrap(), Some(ProposedAction::OpenApp { name: "Google Chrome".into() }));
        assert!(done);
        let (action, _) = map_tool("open_url", r#"{"url":"youtube.com"}"#, None);
        assert_eq!(action.unwrap(), Some(ProposedAction::OpenUrl { url: "https://youtube.com".into() }));
        let (action, _) = map_tool("type_text", r#"{"text":"cats","submit":true}"#, None);
        assert_eq!(
            action.unwrap(),
            Some(ProposedAction::Computer { action: Action::TypeText { text: "cats\n".into() } })
        );
        let (action, _) = map_tool("key", r#"{"keys":"Command + T"}"#, None);
        assert!(matches!(action.unwrap(), Some(ProposedAction::Computer { action: Action::Key { .. } })));
        let (action, done) = map_tool("finish", "", None);
        assert_eq!(action.unwrap(), None);
        assert!(done);
        assert!(map_tool("rm_rf", "{}", None).0.is_err());
        assert!(map_tool("click", "[1,2]", None).0.is_err());
    }

    #[test]
    fn scroll_direction_maps_to_signed_delta() {
        let (action, _) = map_tool("scroll", r#"{"direction":"up","amount":2}"#, None);
        assert_eq!(
            action.unwrap(),
            Some(ProposedAction::Computer { action: Action::Scroll { at: None, dx: 0.0, dy: -120.0 } })
        );
    }

    #[test]
    fn only_the_newest_screenshot_is_kept() {
        let mut messages = vec![
            user_message("first", Some(&image())),
            json!({"role": "assistant", "content": "ok"}),
            user_message("second", Some(&image())),
        ];
        strip_images(&mut messages[..2]);
        let serialized = serde_json::to_string(&messages).unwrap();
        assert_eq!(serialized.matches(r#""type":"image_url""#).count(), 1);
        assert!(serialized.contains("earlier screenshot omitted"));
    }

    #[test]
    fn tool_definitions_are_flat_functions_with_done() {
        let tools = tool_definitions();
        let tools = tools.as_array().unwrap();
        assert!(tools.len() >= 7);
        for tool in tools {
            assert_eq!(tool["type"], "function");
            assert!(tool.pointer("/function/parameters/properties/done").is_some());
        }
    }

    #[test]
    fn system_prompt_lists_installed_apps() {
        let prompt = system_prompt("", &AppIndex::from_names(["Google Chrome", "Notes"]));
        assert!(prompt.starts_with("You are Skydive"));
        assert!(prompt.contains("Google Chrome, Notes"));
    }
}
