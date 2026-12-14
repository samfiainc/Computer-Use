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

use std::collections::{HashMap, VecDeque};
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
use crate::{OverlayCommand, OverlayStyle};

const COMMAND_CAPACITY: usize = 64;
const MAX_ACTION_ROUNDS: usize = 8;
const MAX_HISTORY_TURNS: usize = 4;
const HISTORY_TTL: Duration = Duration::from_secs(120);
const MAX_TOKENS: u32 = 400;
/// Idle keep-alive interval for the pooled HTTPS connection.
const KEEPALIVE: Duration = Duration::from_secs(20);
/// Send a duplicate text-only request when nothing has streamed back after this long.
const HEDGE_AFTER: Duration = Duration::from_millis(1_200);
const AFTER_ACTIONS: &str = "Screen after your actions. Continue, or reply briefly if done.";
/// How long to wait for a frame captured after the last action before the next model round.
const FRESH_FRAME_TIMEOUT: Duration = Duration::from_millis(400);
/// Let the UI settle after an action before using a frame as its result.
const SETTLE: Duration = Duration::from_millis(80);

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
- SPEED IS CRITICAL. Emit ALL the steps you can already predict as several tool calls in ONE \
message (e.g. key cmd+l, then type_text with submit=true, done=true). Each extra message costs \
the user seconds. Do not add wait calls unless a page truly needs to load before the next \
step. For a web search, prefer open_url with a search URL \
(https://www.google.com/search?q=...) over typing into a browser.
- After a task is done, do not describe or summarize what is on screen unless the user asked a \
question about it.
- Prefer open_app to launch or switch apps and open_url for websites; never click Dock or \
Launchpad icons to open apps. Use key shortcuts when they are reliable (cmd+t new tab, cmd+l \
address bar, cmd+w close tab, cmd+q quit, cmd+space Spotlight).
- click/scroll coordinates are pixels in the latest screenshot. Aim at the center of the target.
- Set done=true on your last tool call when the request will be complete without checking the \
screen again (e.g. open_app, open_url, a keyboard shortcut). Use done=false when you need to see \
the result to continue.
- After seeing the result of done=false actions, continue, or reply with a short final sentence \
and no tool calls when finished.
- Transcripts come from speech recognition and may contain mistakes; infer the most likely intent.
- Respond ONLY to the latest user message. Earlier messages are context: never repeat an earlier \
answer or redo an earlier task unless asked again.
- The microphone is always on. If the latest message is clearly not addressed to you (the user \
talking to someone else, background audio, a fragment with no request), reply with exactly \
\"…\" and call no tools.
- Drawing: you can draw on the user's screen with draw_box, draw_circle, draw_arrow, draw_line \
(freehand: underline, check, star, any shape), write_note, and clear_drawings. Coordinates are \
screenshot pixels. Use several calls for several shapes.
- Windows: use move_window to move apps between displays or snap/maximize them; never call \
open_app repeatedly to move a window. To type into an app, open_app it, then type_into a \
labeled field (or click the field, then type_text).
- Use applescript for app automation no other tool covers (e.g. create a note, make a calendar \
event, set dark mode, empty trash). Use media for music and volume, set_clipboard / \
read_clipboard for the clipboard, pen to let the user draw.
- If an action fails, try a different approach once, then tell the user briefly.
- Sometimes no screenshot is attached. Then, if you must see the screen (clicking or reading \
something on it, describing it, drawing on it), call look before anything else; otherwise just \
answer or act. Never mention whether a screenshot was attached.
- Prefer press(name) for buttons, links, menu items and fields that show text; use click with \
coordinates only for unlabeled targets.";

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

        let apps = lock(&self.apps).get_or_insert_with(|| Arc::new(AppIndex::scan())).clone();
        let shared = Arc::new(Shared::default());
        // Warm TLS now, then keep the pooled connection alive while idle so a request after a
        // quiet minute does not pay for a new handshake through the proxy.
        let warm_client = client.clone();
        let warm_url = format!("{}/models", self.base_url);
        let warm_shared = Arc::clone(&shared);
        let _ = std::thread::Builder::new().name("cu-skydive-kimi-warm".into()).spawn(move || {
            let mut since = KEEPALIVE;
            while !warm_shared.closed.load(Ordering::Acquire) {
                if since >= KEEPALIVE {
                    let _ = warm_client.get(&warm_url).send().and_then(|r| r.bytes());
                    since = Duration::ZERO;
                }
                std::thread::sleep(Duration::from_millis(500));
                since += Duration::from_millis(500);
            }
        });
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
            last_turn: None,
            dictating: false,
            dictate_once: false,
            formatter: Default::default(),
            merge_prefix: None,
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
    /// Recent turns as complete chat messages (user, assistant tool calls, tool results),
    /// oldest first. Screenshots are removed. Keeping real tool calls matters: text summaries of
    /// actions teach the model to describe actions instead of calling tools.
    history: VecDeque<Vec<Value>>,
    last_turn: Option<Instant>,
    local_calls: u64,
    /// While true, every utterance is typed verbatim instead of interpreted.
    dictating: bool,
    /// Dictation ends after the next typed utterance.
    dictate_once: bool,
    /// Joins dictated chunks without stray periods.
    formatter: crate::dictation::DictationFormatter,
    /// A request interrupted before it did anything; the next request continues it.
    merge_prefix: Option<String>,
}

enum Outcome {
    /// The turn finished; record these messages in history.
    Done(Vec<Value>),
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
                        Outcome::Done(turn) => {
                            self.merge_prefix = None;
                            self.remember(turn);
                        }
                        Outcome::Superseded(next) => {
                            // "make a blue" … "circle": if the interrupted request had not acted
                            // yet, the new words continue it rather than replace it.
                            pending = Some(match self.merge_prefix.take() {
                                Some(prefix) => format!("{prefix} {next}"),
                                None => next,
                            });
                        }
                        Outcome::Stopped => self.merge_prefix = None,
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

    fn remember(&mut self, turn: Vec<Value>) {
        if turn.is_empty() {
            return;
        }
        self.history.push_back(turn);
        while self.history.len() > MAX_HISTORY_TURNS {
            self.history.pop_front();
        }
    }

    fn turn(&mut self, text: &str, generation: u64) -> Outcome {
        // A pause this long means a new topic; stale context makes the model repeat itself.
        if self.last_turn.is_some_and(|at| at.elapsed() > HISTORY_TTL) {
            self.history.clear();
        }
        self.last_turn = Some(Instant::now());
        let intent = self.apps.parse(text);
        if self.dictating {
            return match intent {
                Some(intent @ (Intent::Dictate { .. } | Intent::Stop | Intent::Key { .. })) => {
                    // Close the dictated text (held-back period) before leaving or pressing a key.
                    let tail = self.formatter.finish();
                    if let Some(outcome) = self.type_quietly(&tail, generation) {
                        return outcome;
                    }
                    self.local_turn(text, intent, generation)
                }
                _ => {
                    let mut typed = self.formatter.push(text, Instant::now());
                    if self.dictate_once {
                        typed.push_str(&self.formatter.finish());
                        self.dictating = false;
                        self.dictate_once = false;
                    }
                    self.local_turn(text, Intent::Type { text: typed }, generation)
                }
            };
        }
        if let Some(intent) = intent {
            return self.local_turn(text, intent, generation);
        }
        self.model_turn(text, generation)
    }

    /// Type `text` with no acknowledgement. Returns an outcome only when interrupted.
    fn type_quietly(&mut self, text: &str, generation: u64) -> Option<Outcome> {
        if text.is_empty() {
            return None;
        }
        self.local_calls += 1;
        let call_id = format!("local-{}", self.local_calls);
        self.emit(ProviderEvent::Action {
            call_id: call_id.clone(),
            action: ProposedAction::Computer { action: Action::TypeText { text: text.to_owned() } },
        });
        match self.wait_for_tool_result(&call_id, generation) {
            ToolWait::Result(_) => None,
            ToolWait::NewText(next) => Some(Outcome::Superseded(next)),
            ToolWait::Stopped => Some(Outcome::Stopped),
        }
    }

    /// Execute a locally resolved command with no network round trip.
    fn local_turn(&mut self, text: &str, intent: Intent, generation: u64) -> Outcome {
        let ack = intent.acknowledgement();
        self.emit(ProviderEvent::TextDelta(ack.clone()));
        let (tool, arguments, action) = match intent {
            Intent::OpenApp { name } => {
                ("open_app", json!({"name": name, "done": true}), ProposedAction::OpenApp { name })
            }
            Intent::OpenUrl { url } | Intent::Search { url, .. } => {
                ("open_url", json!({"url": url, "done": true}), ProposedAction::OpenUrl { url })
            }
            Intent::Key { chord, .. } => {
                let Ok(parsed) = chord.parse::<KeyChord>() else {
                    self.emit(ProviderEvent::ResponseDone);
                    return Outcome::Done(Vec::new());
                };
                (
                    "key",
                    json!({"keys": chord, "done": true}),
                    ProposedAction::Computer { action: Action::Key { chord: parsed } },
                )
            }
            Intent::Scroll { down, .. } => (
                "scroll",
                json!({"direction": if down { "down" } else { "up" }, "done": true}),
                ProposedAction::Computer {
                    action: Action::Scroll { at: None, dx: 0.0, dy: if down { 600.0 } else { -600.0 } },
                },
            ),
            Intent::Quit { name } => {
                ("quit_app", json!({"name": name, "done": true}), ProposedAction::QuitApp { name })
            }
            Intent::ClearDrawings => (
                "clear_drawings",
                json!({"done": true}),
                ProposedAction::Overlay { command: OverlayCommand::Clear },
            ),
            Intent::Stop => {
                // Submitting this turn already interrupted the previous one.
                self.dictating = false;
                self.emit(ProviderEvent::ResponseDone);
                return Outcome::Done(Vec::new());
            }
            Intent::Dictate { on, once } => {
                if on && !self.dictating {
                    self.formatter = Default::default();
                }
                self.dictating = on;
                self.dictate_once = on && once;
                self.emit(ProviderEvent::ResponseDone);
                return Outcome::Done(Vec::new());
            }
            Intent::Type { text } => (
                "type_text",
                json!({"text": text, "done": true}),
                ProposedAction::Computer { action: Action::TypeText { text } },
            ),
            Intent::Pen { on } => (
                "pen",
                json!({"enabled": on, "done": true}),
                ProposedAction::Overlay { command: OverlayCommand::Pen { enabled: on, color: None } },
            ),
            Intent::Media { command, .. } => {
                ("media", json!({"command": command, "done": true}), ProposedAction::Media { command })
            }
            Intent::MoveWindow { app, display, placement } => (
                "move_window",
                json!({"app": app, "display": display, "placement": placement, "done": true}),
                ProposedAction::MoveWindow { app, display, placement },
            ),
        };
        self.local_calls += 1;
        let call_id = format!("local-{}", self.local_calls);
        let call = StreamedCall { id: call_id.clone(), name: tool.into(), arguments: arguments.to_string() };
        self.emit(ProviderEvent::Action { call_id: call_id.clone(), action });
        match self.wait_for_tool_result(&call_id, generation) {
            ToolWait::Result(output) => {
                if tool_failed(&output) {
                    self.emit(ProviderEvent::TextDelta(format!(" — failed: {}", tool_error(&output))));
                }
                self.emit(ProviderEvent::ResponseDone);
                Outcome::Done(vec![
                    json!({"role": "user", "content": text}),
                    json!({"role": "assistant", "content": format!("{ack}."), "tool_calls": [call.to_json()]}),
                    tool_message(&call_id, &output),
                ])
            }
            ToolWait::NewText(text) => Outcome::Superseded(text),
            ToolWait::Stopped => Outcome::Stopped,
        }
    }

    fn model_turn(&mut self, text: &str, generation: u64) -> Outcome {
        let mut messages = vec![json!({"role": "system", "content": self.system})];
        messages.extend(self.history.iter().flatten().cloned());
        let start = messages.len();
        let mut image = self.shared.latest_image();
        // The first round races a text-only request against one with the screenshot.
        let mut race = image.is_some() && std::env::var_os("SKYDIVE_NO_RACE").is_none();
        messages.push(user_message(text, image.as_ref()));
        // Identical calls repeated within one turn mean the model is stuck (e.g. re-opening an
        // app it cannot move). Refuse the third repetition and end the turn.
        let mut seen: HashMap<String, u32> = HashMap::new();
        let mut looping = false;

        for _ in 0..MAX_ACTION_ROUNDS {
            // Each tool call is executed the moment its arguments finish streaming, while the
            // model is still writing the next one.
            let mut dispatched: Vec<(String, bool)> = Vec::new();
            let mut finished = false;
            // Rounds that only draw never need to look at the screen again.
            let mut only_drawings = true;
            let mut round_image = image.clone();
            let (handle, replay, replay_shown, mute) = if std::mem::take(&mut race) {
                let mut fast_messages = messages.clone();
                if let Some(last) = fast_messages.last_mut() {
                    *last = user_message(text, None);
                }
                let fast = self.body(&fast_messages, fast_tool_definitions());
                let vision = self.body(&messages, tool_definitions());
                match self.race(fast, vision, generation) {
                    RaceResult::Fast(handle, peeked) => {
                        messages = fast_messages;
                        round_image = None;
                        (handle, peeked, true, false)
                    }
                    // Words already shown by the fast request are not repeated.
                    RaceResult::Vision(handle, peeked, spoke) => (handle, peeked, false, spoke),
                }
            } else {
                (
                    self.spawn_stream(self.body(&messages, tool_definitions()), generation),
                    Vec::new(),
                    false,
                    false,
                )
            };
            let reply = {
                let mut dispatch = |call: &StreamedCall| {
                    let signature = format!("{}:{}", call.name, call.arguments.replace(['"', ' '], ""));
                    let count = seen.entry(signature).or_insert(0);
                    *count += 1;
                    if *count > 2 {
                        looping = true;
                        (self.callback)(ProviderEvent::ActionRejected {
                            call_id: call.id.clone(),
                            message: "this exact action already ran twice; it is not working, so stop and tell the user briefly".into(),
                        });
                        dispatched.push((call.id.clone(), true));
                        return;
                    }
                    let (action, done) = map_tool(&call.name, &call.arguments, round_image.as_ref());
                    finished |= done;
                    match action {
                        Ok(Some(action)) => {
                            only_drawings &= matches!(action, ProposedAction::Overlay { .. });
                            (self.callback)(ProviderEvent::Action { call_id: call.id.clone(), action });
                            dispatched.push((call.id.clone(), true));
                        }
                        Ok(None) => dispatched.push((call.id.clone(), false)),
                        Err(message) => {
                            only_drawings = false;
                            (self.callback)(ProviderEvent::ActionRejected {
                                call_id: call.id.clone(),
                                message,
                            });
                            dispatched.push((call.id.clone(), true));
                        }
                    }
                };
                match self.consume(&handle, replay, replay_shown, mute, generation, &mut dispatch) {
                    Ok(Some(reply)) => reply,
                    Ok(None) => {
                        if dispatched.is_empty() && messages.len() == start + 1 && !self.dictating {
                            self.merge_prefix = Some(text.to_owned());
                        }
                        return self.stopped_or_superseded();
                    }
                    Err(message) => {
                        if self.current(generation) {
                            self.emit(ProviderEvent::Error(message));
                            self.emit(ProviderEvent::ResponseDone);
                        }
                        return Outcome::Done(compact(&messages[start..]));
                    }
                }
            };
            if reply.calls.is_empty() {
                if is_ignored(&reply.content) {
                    // Not addressed to the assistant: leave no trace in history.
                    self.emit(ProviderEvent::ResponseDone);
                    return Outcome::Done(Vec::new());
                }
                if !reply.content.trim().is_empty() {
                    messages.push(json!({"role": "assistant", "content": reply.content}));
                }
                self.emit(ProviderEvent::ResponseDone);
                return Outcome::Done(compact(&messages[start..]));
            }
            finished |= only_drawings;
            if looping {
                self.emit(ProviderEvent::Error("Stopped a repeating action".into()));
            }
            messages.push(json!({
                "role": "assistant",
                "content": if reply.content.is_empty() { Value::Null } else { Value::String(reply.content.clone()) },
                "tool_calls": reply.calls.iter().map(StreamedCall::to_json).collect::<Vec<_>>(),
            }));
            for (call_id, executes) in &dispatched {
                if !*executes {
                    // `done` with no action: acknowledge locally, nothing to execute.
                    messages.push(tool_message(call_id, r#"{"ok":true}"#));
                    continue;
                }
                match self.wait_for_tool_result(call_id, generation) {
                    ToolWait::Result(output) => {
                        if tool_failed(&output) {
                            finished = false;
                        }
                        messages.push(tool_message(call_id, &output));
                    }
                    ToolWait::NewText(next) => return Outcome::Superseded(next),
                    ToolWait::Stopped => return Outcome::Stopped,
                }
            }
            if finished || looping {
                self.emit(ProviderEvent::ResponseDone);
                return Outcome::Done(compact(&messages[start..]));
            }

            // Show the model what its actions did, keeping only one screenshot in the request.
            let acted_at = Instant::now();
            std::thread::sleep(SETTLE);
            image = self.shared.fresh_image(acted_at, generation);
            if !self.current(generation) {
                return self.stopped_or_superseded();
            }
            strip_images(&mut messages);
            messages.push(user_message(AFTER_ACTIONS, image.as_ref()));
        }
        self.emit(ProviderEvent::Error("Kimi action round limit reached".into()));
        self.emit(ProviderEvent::ResponseDone);
        Outcome::Done(compact(&messages[start..]))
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

    fn body(&self, messages: &[Value], tools: Value) -> Value {
        json!({
            "model": self.model,
            "messages": messages,
            "tools": tools,
            "tool_choice": "auto",
            "parallel_tool_calls": true,
            "chat_template_kwargs": {"thinking": false},
            "max_tokens": MAX_TOKENS,
            "temperature": 0,
            "stream": true,
        })
    }

    /// Start a streaming completion on a background thread. Its SSE payloads arrive on the
    /// returned channel, so several requests can be in flight and inspected independently.
    fn spawn_stream(&self, body: Value, generation: u64) -> StreamHandle {
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        let client = self.client.clone();
        let url = self.url.clone();
        let shared = Arc::clone(&self.shared);
        let alive = move || {
            !thread_cancel.load(Ordering::Acquire)
                && generation == shared.generation()
                && !shared.closed.load(Ordering::Acquire)
        };
        let spawned = std::thread::Builder::new().name("cu-skydive-kimi-stream".into()).spawn(move || {
            let response = match client.post(&url).json(&body).send() {
                Ok(response) => response,
                Err(error) => {
                    let _ = tx.send(Chunk::Failed(format!("Kimi request failed: {error}")));
                    return;
                }
            };
            let status = response.status();
            if !status.is_success() {
                let text = response.text().unwrap_or_default();
                let message = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|value| {
                        value.pointer("/error/message").and_then(Value::as_str).map(str::to_owned)
                    })
                    .unwrap_or_else(|| text.chars().take(200).collect());
                let _ = tx.send(Chunk::Failed(format!("Kimi HTTP {status}: {message}")));
                return;
            }
            for line in BufReader::new(response).lines() {
                if !alive() {
                    // Dropping the response closes this connection and frees the server.
                    return;
                }
                match line {
                    Ok(line) => {
                        if let Some(data) = line.strip_prefix("data:") {
                            if tx.send(Chunk::Data(data.trim().to_owned())).is_err() {
                                return;
                            }
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(Chunk::Failed(format!("Kimi stream failed: {error}")));
                        return;
                    }
                }
            }
            let _ = tx.send(Chunk::End);
        });
        if spawned.is_err() {
            cancel.store(true, Ordering::Release);
        }
        StreamHandle { rx, cancel }
    }

    /// Consume a stream: forward text deltas immediately and dispatch each tool call as soon as
    /// it completes. `replay` holds payloads already read while racing. Returns `Ok(None)` when
    /// the turn was invalidated mid-stream.
    fn consume(
        &self,
        handle: &StreamHandle,
        replay: Vec<String>,
        replay_shown: bool,
        mute: bool,
        generation: u64,
        dispatch: &mut dyn FnMut(&StreamedCall),
    ) -> std::result::Result<Option<Reply>, String> {
        let mut accumulator = StreamAccumulator::default();
        // Replayed payloads from the winning fast request were already shown while racing.
        let replayed = if replay_shown { replay.len() } else { 0 };
        let mut replay = replay.into_iter();
        let mut index = 0usize;
        loop {
            if !self.current(generation) {
                handle.cancel();
                return Ok(None);
            }
            let data = match replay.next() {
                Some(data) => data,
                None => match handle.rx.recv_timeout(Duration::from_millis(50)) {
                    Ok(Chunk::Data(data)) => data,
                    Ok(Chunk::End) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(Chunk::Failed(message)) => return Err(message),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                },
            };
            index += 1;
            let end = match accumulator.feed(&data) {
                Ok(Some(delta)) => {
                    if !mute && index > replayed {
                        self.emit(ProviderEvent::TextDelta(delta));
                    }
                    false
                }
                Ok(None) => false,
                Err(StreamEnd) => true,
            };
            for call in accumulator.take_completed() {
                dispatch(&call);
            }
            if end {
                break;
            }
        }
        if !self.current(generation) {
            return Ok(None);
        }
        let reply = accumulator.finish();
        for call in reply.calls.iter().skip(reply.dispatched) {
            dispatch(call);
        }
        Ok(Some(reply))
    }

    /// Race a text-only request against one with the screenshot, and hedge server stalls.
    ///
    /// - The text-only request (no image: about a second faster) wins unless its first tool
    ///   call is `look`. Its words are shown live while racing.
    /// - The screenshot request can answer anything, so it wins outright if it produces output
    ///   before the text-only request has said a word.
    /// - If nothing has arrived after [`HEDGE_AFTER`], a duplicate text-only request is sent and
    ///   whichever copy answers first is kept. The server occasionally stalls single requests
    ///   for seconds; the hedge hides that.
    fn race(&self, text_body: Value, image_body: Value, generation: u64) -> RaceResult {
        let mut fast = vec![self.spawn_stream(text_body.clone(), generation)];
        let vision = self.spawn_stream(image_body, generation);
        let mut fast_index: Option<usize> = None;
        let mut fast_peeked = Vec::new();
        let mut vision_peeked = Vec::new();
        let mut spoke = false;
        let started = Instant::now();
        let deadline = started + Duration::from_secs(30);
        let take_fast =
            |fast: Vec<StreamHandle>, index: usize| fast.into_iter().nth(index).expect("index valid");
        loop {
            if !self.current(generation) || Instant::now() > deadline {
                return RaceResult::Vision(vision, vision_peeked, false);
            }
            if fast.len() == 1
                && fast_index.is_none()
                && vision_peeked.is_empty()
                && started.elapsed() >= HEDGE_AFTER
            {
                fast.push(self.spawn_stream(text_body.clone(), generation));
            }
            let mut progressed = false;
            // Fast request(s): before one has produced data, poll every copy.
            for index in 0..fast.len() {
                if fast_index.is_some_and(|chosen| chosen != index) {
                    continue;
                }
                match fast[index].rx.try_recv() {
                    Ok(Chunk::Data(data)) => {
                        progressed = true;
                        if fast_index.is_none() {
                            fast_index = Some(index);
                            for (other, handle) in fast.iter().enumerate() {
                                if other != index {
                                    handle.cancel();
                                }
                            }
                        }
                        let decision = first_move(&data);
                        if let Some(text) = content_delta(&data) {
                            self.emit(ProviderEvent::TextDelta(text));
                            spoke = true;
                        }
                        fast_peeked.push(data);
                        match decision {
                            Some(FirstMove::Look) => {
                                fast[index].cancel();
                                return RaceResult::Vision(vision, vision_peeked, spoke);
                            }
                            Some(FirstMove::Act) => {
                                vision.cancel();
                                return RaceResult::Fast(take_fast(fast, index), fast_peeked);
                            }
                            None => {}
                        }
                    }
                    Ok(Chunk::End) | Err(std::sync::mpsc::TryRecvError::Disconnected)
                        if fast_index == Some(index) && spoke =>
                    {
                        // A plain answer with no tools: the fast request already said everything.
                        vision.cancel();
                        return RaceResult::Fast(take_fast(fast, index), fast_peeked);
                    }
                    Ok(Chunk::End | Chunk::Failed(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected)
                        if fast_index == Some(index) || fast.len() == 1 =>
                    {
                        return RaceResult::Vision(vision, vision_peeked, spoke);
                    }
                    Ok(Chunk::End | Chunk::Failed(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            }
            match vision.rx.try_recv() {
                Ok(Chunk::Data(data)) => {
                    progressed = true;
                    let meaningful = content_delta(&data).is_some_and(|t| !t.trim().is_empty())
                        || first_move(&data).is_some();
                    vision_peeked.push(data);
                    if meaningful && !spoke {
                        for handle in &fast {
                            handle.cancel();
                        }
                        return RaceResult::Vision(vision, vision_peeked, false);
                    }
                }
                Ok(Chunk::End | Chunk::Failed(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {}
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            if !progressed {
                std::thread::sleep(Duration::from_millis(3));
            }
        }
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

/// The model's "not for me" reply.
pub(crate) fn is_ignored(content: &str) -> bool {
    matches!(content.trim(), "…" | "..." | "")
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

/// History form of a turn: user messages become plain text and screenshots are dropped.
fn compact(messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .filter_map(|message| {
            let parts = message.get("content").and_then(Value::as_array);
            match (message.get("role").and_then(Value::as_str), parts) {
                (Some("user"), Some(parts)) => {
                    let text = parts
                        .iter()
                        .find(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                        .and_then(|part| part.get("text").and_then(Value::as_str))
                        .unwrap_or_default();
                    if text.starts_with(AFTER_ACTIONS) {
                        return None;
                    }
                    let text = text.split("\n\n(Screenshot").next().unwrap_or(text);
                    Some(json!({"role": "user", "content": text}))
                }
                _ => Some(message.clone()),
            }
        })
        .collect()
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
        tool(
            "press",
            "Press a button, link, menu item, tab, checkbox, or focus a text field in the frontmost app by its visible label. More reliable than click when the target has text.",
            json!({"name": {"type": "string", "description": "visible label, e.g. Sign in, Compose, Search"}}),
            &["name"]
        ),
        tool("quit_app", "Quit a running app.", json!({"name": {"type": "string"}}), &["name"]),
        tool(
            "drag",
            "Drag from one screenshot point to another.",
            json!({
                "from_x": {"type": "number"}, "from_y": {"type": "number"},
                "to_x": {"type": "number"}, "to_y": {"type": "number"},
            }),
            &["from_x", "from_y", "to_x", "to_y"]
        ),
        tool(
            "move_mouse",
            "Move the pointer to a screenshot point (hover).",
            json!({"x": {"type": "number"}, "y": {"type": "number"}}),
            &["x", "y"]
        ),
        tool(
            "draw_box",
            "Draw a rectangle on the user's screen (screenshot pixels) to highlight something. Drawings stay until they expire or are cleared.",
            json!({
                "x": {"type": "number"}, "y": {"type": "number"},
                "width": {"type": "number"}, "height": {"type": "number"},
                "label": {"type": "string"},
                "color": {"type": "string", "description": "red, green, blue, yellow, orange, purple, pink, white or #RRGGBB"},
                "seconds": {"type": "number", "description": "how long it stays, default 30"},
            }),
            &["x", "y", "width", "height"]
        ),
        tool(
            "draw_circle",
            "Draw a circle/ellipse on screen around something (center and radius in screenshot pixels).",
            json!({
                "x": {"type": "number"}, "y": {"type": "number"},
                "radius": {"type": "number"},
                "color": {"type": "string"}, "seconds": {"type": "number"},
            }),
            &["x", "y", "radius"]
        ),
        tool(
            "draw_arrow",
            "Draw an arrow on screen pointing from one point to another (screenshot pixels).",
            json!({
                "from_x": {"type": "number"}, "from_y": {"type": "number"},
                "to_x": {"type": "number"}, "to_y": {"type": "number"},
                "color": {"type": "string"}, "seconds": {"type": "number"},
            }),
            &["from_x", "from_y", "to_x", "to_y"]
        ),
        tool(
            "draw_line",
            "Draw a freehand line/shape through points (screenshot pixels): underline, check mark, star, smiley, etc.",
            json!({
                "points": {"type": "array", "items": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2}, "description": "[[x,y],[x,y],...]"},
                "color": {"type": "string"}, "seconds": {"type": "number"},
            }),
            &["points"]
        ),
        tool(
            "write_note",
            "Show a text note on screen, optionally at a screenshot point.",
            json!({
                "text": {"type": "string"},
                "x": {"type": "number"}, "y": {"type": "number"},
                "seconds": {"type": "number"},
            }),
            &["text"]
        ),
        tool("clear_drawings", "Remove everything drawn on screen.", json!({}), &[]),
        tool(
            "type_into",
            "Focus a text field by its visible label or placeholder (e.g. Search, Message, To, Subject) and type into it. Faster than click + type_text.",
            json!({
                "field": {"type": "string"},
                "text": {"type": "string"},
                "submit": {"type": "boolean", "description": "press Return after typing"},
            }),
            &["field", "text"]
        ),
        tool(
            "move_window",
            "Move/resize an app's front window: to another display and/or snap it. Use this for 'put X on my main monitor', 'maximize', 'left half'.",
            json!({
                "app": {"type": "string", "description": "app name; omit for the frontmost app"},
                "display": {"type": "string", "description": "main, other, left, right, same, or a display number"},
                "placement": {"type": "string", "enum": ["fill", "left", "right", "top", "bottom", "center", "keep"]},
            }),
            &["display"]
        ),
        tool(
            "media",
            "Control music (Spotify or Music) and system volume.",
            json!({"command": {"type": "string", "enum": ["play_pause", "play", "pause", "next", "previous", "volume_up", "volume_down", "mute", "unmute"]}}),
            &["command"]
        ),
        tool("set_clipboard", "Put text on the clipboard.", json!({"text": {"type": "string"}}), &["text"]),
        tool("read_clipboard", "Read the clipboard text (result is returned to you).", json!({}), &[]),
        tool(
            "applescript",
            "Run AppleScript to automate Mac apps when no other tool fits (Finder, Mail, Calendar, Notes, Messages, System Events, app menus, settings). No shell access. Returns the script result.",
            json!({"script": {"type": "string"}}),
            &["script"]
        ),
        tool(
            "pen",
            "Turn on a pen so the USER can draw on the screen with the mouse (enabled=true), or turn it off.",
            json!({"enabled": {"type": "boolean"}, "color": {"type": "string"}}),
            &["enabled"]
        ),
    ])
}

fn color_hex(name: &str) -> Option<&'static str> {
    Some(match name.trim().to_lowercase().as_str() {
        "red" => "#FF3B30",
        "green" => "#34C759",
        "blue" => "#0A84FF",
        "yellow" => "#FFD60A",
        "orange" => "#FF9F0A",
        "purple" => "#BF5AF2",
        "pink" => "#FF375F",
        "white" => "#FFFFFF",
        "black" => "#000000",
        _ => return None,
    })
}

fn drawing_style(args: &Value) -> OverlayStyle {
    let mut style = OverlayStyle::default();
    if let Some(color) = args.get("color").and_then(Value::as_str) {
        if let Some(hex) = color_hex(color) {
            style.accent = hex.into();
        } else if color.starts_with('#') && color.len() <= 9 {
            style.accent = color.into();
        }
    }
    style
}

fn drawing_ttl(args: &Value) -> u32 {
    let seconds = args.get("seconds").and_then(Value::as_f64).filter(|s| s.is_finite()).unwrap_or(30.0);
    (seconds.clamp(1.0, 60.0) * 1_000.0) as u32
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
    let overlay = |command: OverlayCommand| Ok(Some(ProposedAction::Overlay { command }));
    let pair = |kx: &str, ky: &str| -> std::result::Result<Point, String> {
        match (number(kx), number(ky), image) {
            (Some(x), Some(y), Some(image)) => Ok(image.to_global(x, y)),
            (Some(_), Some(_), None) => Err("no screenshot is available".into()),
            _ => Err(format!("{kx} and {ky} are required")),
        }
    };
    let result = match name {
        "open_app" => match string("name") {
            Some(name) => Ok(Some(ProposedAction::OpenApp { name: name.to_owned() })),
            None => Err("open_app requires name".into()),
        },
        "open_url" => match string("url") {
            Some(url) if url.contains("://") || url.starts_with('/') || url.starts_with('~') => {
                Ok(Some(ProposedAction::OpenUrl { url: url.to_owned() }))
            }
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
        "press" => match string("name") {
            Some(name) => Ok(Some(ProposedAction::Press { name: name.to_owned() })),
            None => Err("press requires name".into()),
        },
        "quit_app" => match string("name") {
            Some(name) => Ok(Some(ProposedAction::QuitApp { name: name.to_owned() })),
            None => Err("quit_app requires name".into()),
        },
        "move_mouse" => match point() {
            Ok(Some(to)) => computer(Action::MouseMove { to }),
            Ok(None) => Err("move_mouse requires x and y".into()),
            Err(error) => Err(error),
        },
        "drag" | "draw_arrow" => match (pair("from_x", "from_y"), pair("to_x", "to_y")) {
            (Ok(from), Ok(to)) if name == "drag" => {
                computer(Action::Drag { path: vec![from, to], button: MouseButton::Left, duration_ms: 250 })
            }
            (Ok(from), Ok(to)) => overlay(OverlayCommand::Arrow {
                from,
                to,
                style: drawing_style(&args),
                ttl_ms: drawing_ttl(&args),
            }),
            (Err(error), _) | (_, Err(error)) => Err(error),
        },
        "draw_box" => match (pair("x", "y"), number("width"), number("height")) {
            (Ok(top_left), Some(width), Some(height)) => {
                let bottom_right = match (number("x"), number("y"), image) {
                    (Some(x), Some(y), Some(image)) => image.to_global(x + width, y + height),
                    _ => top_left,
                };
                overlay(OverlayCommand::Highlight {
                    rect: Rect::new(
                        top_left.x,
                        top_left.y,
                        bottom_right.x - top_left.x,
                        bottom_right.y - top_left.y,
                    ),
                    label: string("label").map(str::to_owned),
                    style: drawing_style(&args),
                    ttl_ms: drawing_ttl(&args),
                })
            }
            (Err(error), _, _) => Err(error),
            _ => Err("draw_box requires x, y, width, height".into()),
        },
        "draw_circle" => match (number("x"), number("y"), number("radius"), image) {
            (Some(x), Some(y), Some(radius), Some(image)) => {
                let radius = radius.abs().max(4.0);
                let a = image.to_global(x - radius, y - radius);
                let b = image.to_global(x + radius, y + radius);
                overlay(OverlayCommand::Ellipse {
                    rect: Rect::new(a.x, a.y, b.x - a.x, b.y - a.y),
                    style: drawing_style(&args),
                    ttl_ms: drawing_ttl(&args),
                })
            }
            (_, _, _, None) => Err("no screenshot is available for drawing".into()),
            _ => Err("draw_circle requires x, y, radius".into()),
        },
        "draw_line" => {
            let points: Option<Vec<Point>> = args.get("points").and_then(Value::as_array).map(|points| {
                points
                    .iter()
                    .filter_map(|point| {
                        let x = point
                            .get(0)
                            .and_then(Value::as_f64)
                            .or_else(|| point.get("x").and_then(Value::as_f64))?;
                        let y = point
                            .get(1)
                            .and_then(Value::as_f64)
                            .or_else(|| point.get("y").and_then(Value::as_f64))?;
                        Some(image?.to_global(x, y))
                    })
                    .take(512)
                    .collect()
            });
            match points {
                Some(points) if points.len() >= 2 => overlay(OverlayCommand::Path {
                    points,
                    style: drawing_style(&args),
                    ttl_ms: drawing_ttl(&args),
                }),
                _ => Err("draw_line requires at least two [x, y] points and a screenshot".into()),
            }
        }
        "write_note" => match args.get("text").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
            Some(text) => {
                let at: Option<Point> = point().unwrap_or_default();
                overlay(OverlayCommand::Text {
                    text: text.to_owned(),
                    at,
                    style: OverlayStyle::default(),
                    ttl_ms: drawing_ttl(&args),
                })
            }
            None => Err("write_note requires text".into()),
        },
        "clear_drawings" => overlay(OverlayCommand::Clear),
        "type_into" => match (string("field"), args.get("text").and_then(Value::as_str)) {
            (Some(field), Some(text)) if !text.is_empty() => Ok(Some(ProposedAction::TypeInto {
                field: field.to_owned(),
                text: text.to_owned(),
                submit: args.get("submit").and_then(Value::as_bool).unwrap_or(false),
            })),
            _ => Err("type_into requires field and text".into()),
        },
        "move_window" => Ok(Some(ProposedAction::MoveWindow {
            app: string("app").map(str::to_owned),
            display: string("display").unwrap_or("same").to_owned(),
            placement: string("placement").unwrap_or("keep").to_owned(),
        })),
        "media" => match string("command") {
            Some(command) => Ok(Some(ProposedAction::Media { command: command.to_owned() })),
            None => Err("media requires command".into()),
        },
        "set_clipboard" => match args.get("text").and_then(Value::as_str) {
            Some(text) => Ok(Some(ProposedAction::SetClipboard { text: text.to_owned() })),
            None => Err("set_clipboard requires text".into()),
        },
        "read_clipboard" => Ok(Some(ProposedAction::ReadClipboard)),
        "applescript" => match args.get("script").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
            Some(script) => match crate::automation::check_script(script) {
                Ok(()) => Ok(Some(ProposedAction::AppleScript { script: script.to_owned() })),
                Err(error) => Err(error.to_string()),
            },
            None => Err("applescript requires script".into()),
        },
        "pen" => overlay(OverlayCommand::Pen {
            enabled: args.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            color: string("color").map(|c| color_hex(c).map(str::to_owned).unwrap_or_else(|| c.to_owned())),
        }),
        // A late `look` from the text-only request: the next round attaches a fresh screenshot.
        "look" => return (Ok(None), false),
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

/// Tools that need screenshot coordinates; the text-only request offers `look` instead.
const VISION_TOOLS: &[&str] =
    &["click", "drag", "move_mouse", "draw_box", "draw_circle", "draw_arrow", "draw_line"];

/// The tool set for the text-only racing request.
fn fast_tool_definitions() -> Value {
    let mut tools: Vec<Value> = tool_definitions()
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|tool| {
            let name = tool.pointer("/function/name").and_then(Value::as_str).unwrap_or_default();
            !VISION_TOOLS.contains(&name)
        })
        .collect();
    tools.push(json!({"type": "function", "function": {
        "name": "look",
        "description": "See the user's screen. Call this first whenever the request depends on what is on screen.",
        "parameters": {"type": "object", "properties": {}},
    }}));
    Value::Array(tools)
}

/// One SSE payload from a background stream.
enum Chunk {
    Data(String),
    Failed(String),
    End,
}

/// A completion streaming on a background thread.
struct StreamHandle {
    rx: std::sync::mpsc::Receiver<Chunk>,
    cancel: Arc<AtomicBool>,
}

impl StreamHandle {
    fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

enum RaceResult {
    /// The text-only request acted first; replay these payloads, then keep consuming it.
    Fast(StreamHandle, Vec<String>),
    /// Use the screenshot request: replay its peeked payloads (not yet shown). `true` when the
    /// fast request already showed words, so the screenshot request's words are muted.
    Vision(StreamHandle, Vec<String>, bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FirstMove {
    Look,
    Act,
}

/// Visible text in one SSE payload.
fn content_delta(data: &str) -> Option<String> {
    let chunk: Value = serde_json::from_str(data).ok()?;
    let text = chunk.pointer("/choices/0/delta/content")?.as_str()?;
    (!text.is_empty()).then(|| text.to_owned())
}

/// Classify the first tool call of a racing text-only stream: `look` hands over to the
/// screenshot request, anything else keeps the fast one. Text alone decides nothing.
fn first_move(data: &str) -> Option<FirstMove> {
    let chunk: Value = serde_json::from_str(data).ok()?;
    let delta = chunk.pointer("/choices/0/delta")?;
    if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            match call.pointer("/function/name").and_then(Value::as_str) {
                Some("look") => return Some(FirstMove::Look),
                Some(name) if !name.is_empty() => return Some(FirstMove::Act),
                _ => {}
            }
        }
    }
    None
}

/// One assistant message assembled from a stream.
#[derive(Debug, Default)]
struct Reply {
    content: String,
    calls: Vec<StreamedCall>,
    /// Calls already handed out by [`StreamAccumulator::take_completed`].
    dispatched: usize,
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
    dispatched: usize,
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

    /// Calls whose arguments are complete because a later call has started streaming.
    fn take_completed(&mut self) -> Vec<StreamedCall> {
        let complete = self.calls.len().saturating_sub(1);
        let mut out = Vec::new();
        while self.dispatched < complete {
            self.name_call(self.dispatched);
            out.push(self.calls[self.dispatched].clone());
            self.dispatched += 1;
        }
        out
    }

    fn name_call(&mut self, index: usize) {
        if self.calls[index].id.is_empty() {
            self.anonymous_calls += 1;
            self.calls[index].id = format!("call-{}", self.anonymous_calls);
        }
    }

    fn finish(mut self) -> Reply {
        for index in self.dispatched..self.calls.len() {
            self.name_call(index);
        }
        // Nameless fragments can only be undispatched trailing garbage.
        let dispatched = self.dispatched;
        let mut index = 0;
        self.calls.retain(|call| {
            index += 1;
            index <= dispatched || !call.name.is_empty()
        });
        Reply { content: self.content, calls: self.calls, dispatched }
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
    fn completed_calls_dispatch_before_the_stream_ends() {
        let mut acc = StreamAccumulator::default();
        let call = |index: u32, id: &str, name: &str, args: &str| {
            format!(
                r#"{{"choices":[{{"delta":{{"tool_calls":[{{"index":{index},"id":"{id}","function":{{"name":"{name}","arguments":{args:?}}}}}]}}}}]}}"#
            )
        };
        acc.feed(&call(0, "a", "key", r#"{"keys":"cmd+l"}"#)).ok();
        assert!(acc.take_completed().is_empty(), "first call may still be streaming");
        acc.feed(&call(1, "b", "type_text", r#"{"text":"cats"}"#)).ok();
        let ready = acc.take_completed();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].id, "a");
        let reply = acc.finish();
        assert_eq!(reply.dispatched, 1);
        assert_eq!(reply.calls.len(), 2);
        assert_eq!(reply.calls[1].id, "b");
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
    fn drawing_tools_map_to_global_overlay_commands() {
        let image = image();
        let (action, _) =
            map_tool("draw_circle", r#"{"x":500,"y":250,"radius":50,"color":"red"}"#, Some(&image));
        match action.unwrap().unwrap() {
            ProposedAction::Overlay { command: OverlayCommand::Ellipse { rect, style, .. } } => {
                assert_eq!(rect, Rect::new(700.0, 400.0, 200.0, 200.0));
                assert_eq!(style.accent, "#FF3B30");
            }
            other => panic!("{other:?}"),
        }
        let (action, _) = map_tool(
            "draw_box",
            r#"{"x":0,"y":0,"width":100,"height":50,"label":"here","seconds":3}"#,
            Some(&image),
        );
        match action.unwrap().unwrap() {
            ProposedAction::Overlay { command: OverlayCommand::Highlight { rect, label, ttl_ms, .. } } => {
                assert_eq!(rect, Rect::new(-200.0, 0.0, 200.0, 100.0));
                assert_eq!(label.as_deref(), Some("here"));
                assert_eq!(ttl_ms, 3_000);
            }
            other => panic!("{other:?}"),
        }
        let (action, _) = map_tool("draw_line", r#"{"points":[[0,0],[10,10],{"x":20,"y":0}]}"#, Some(&image));
        assert!(matches!(
            action.unwrap().unwrap(),
            ProposedAction::Overlay { command: OverlayCommand::Path { points, .. } } if points.len() == 3
        ));
        let (action, _) =
            map_tool("draw_arrow", r#"{"from_x":0,"from_y":0,"to_x":10,"to_y":10}"#, Some(&image));
        assert!(matches!(
            action.unwrap().unwrap(),
            ProposedAction::Overlay { command: OverlayCommand::Arrow { .. } }
        ));
        let (action, _) = map_tool("clear_drawings", "{}", None);
        assert_eq!(action.unwrap(), Some(ProposedAction::Overlay { command: OverlayCommand::Clear }));
        assert!(map_tool("draw_line", r#"{"points":[[0,0]]}"#, Some(&image)).0.is_err());
        let (action, _) = map_tool("press", r#"{"name":"Sign in"}"#, None);
        assert_eq!(action.unwrap(), Some(ProposedAction::Press { name: "Sign in".into() }));
        let (action, _) = map_tool("quit_app", r#"{"name":"Spotify"}"#, None);
        assert_eq!(action.unwrap(), Some(ProposedAction::QuitApp { name: "Spotify".into() }));
        assert!(is_ignored(" … "));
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
    fn history_keeps_real_tool_calls_and_drops_screenshots() {
        let call = StreamedCall { id: "c1".into(), name: "key".into(), arguments: "{}".into() };
        let turn = compact(&[
            user_message("copy it", Some(&image())),
            json!({"role": "assistant", "content": null, "tool_calls": [call.to_json()]}),
            tool_message("c1", r#"{"ok":true}"#),
            user_message(AFTER_ACTIONS, Some(&image())),
            json!({"role": "assistant", "content": "Copied."}),
        ]);
        assert_eq!(turn.len(), 4);
        assert_eq!(turn[0], json!({"role": "user", "content": "copy it"}));
        assert!(turn[1].get("tool_calls").is_some());
        let serialized = serde_json::to_string(&turn).unwrap();
        assert!(!serialized.contains("image_url") && !serialized.contains("[pressed"));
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
    fn race_decides_on_the_first_meaningful_delta() {
        assert_eq!(first_move(r#"{"choices":[{"delta":{"role":"assistant"}}]}"#), None);
        assert_eq!(first_move(r#"{"choices":[{"delta":{"content":" "}}]}"#), None);
        assert_eq!(first_move(r#"{"choices":[{"delta":{"content":"Opening"}}]}"#), None);
        assert_eq!(
            content_delta(r#"{"choices":[{"delta":{"content":"Opening"}}]}"#).as_deref(),
            Some("Opening")
        );
        assert_eq!(
            first_move(r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"look"}}]}}]}"#),
            Some(FirstMove::Look)
        );
        assert_eq!(
            first_move(
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"press","arguments":""}}]}}]}"#
            ),
            Some(FirstMove::Act)
        );
        assert_eq!(first_move("garbage"), None);
        let fast = fast_tool_definitions();
        let names: Vec<&str> =
            fast.as_array().unwrap().iter().filter_map(|t| t.pointer("/function/name")?.as_str()).collect();
        assert!(names.contains(&"look") && names.contains(&"press") && !names.contains(&"click"));
        assert_eq!(map_tool("look", "{}", None).0.unwrap(), None);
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
