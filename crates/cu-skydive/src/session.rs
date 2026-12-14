use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use cu_core::{Action, Backend, Rect};

use crate::executor::{failure_message, perform};
use crate::provider::ProviderCallback;
use crate::{
    AudioChunk, CancellationToken, Error, OverlayCommand, ProposedAction, ProviderCommand, ProviderEvent,
    RealtimeConfig, RealtimeConnection, RealtimeProvider, Result, SessionEvent, SessionState,
    AUDIO_SAMPLE_RATE,
};

const ACTION_CAPACITY: usize = 64;
const EVENT_CAPACITY: usize = 1_024;
const MAX_CALL_IDS_PER_TURN: usize = 256;
const MAX_TEXT_BYTES: usize = 32 * 1024;
const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// A connected realtime session and its receiving event stream.
///
/// The session owns the action worker. Dropping it stops the provider, releases held input, and
/// joins that worker. Use [`Session::handle`] for cheap, cloneable control from UI threads.
pub struct Session {
    shared: Arc<Shared>,
    events: EventReceiver,
    worker: Option<JoinHandle<()>>,
}

/// A cloneable control handle for a [`Session`].
#[derive(Clone)]
pub struct SessionHandle {
    shared: Arc<Shared>,
}

struct Shared {
    backend: Backend,
    cancellation: CancellationToken,
    connection: OnceLock<Arc<dyn RealtimeConnection>>,
    actions: SyncSender<ActionRequest>,
    events: EventSender,
    state: AtomicU8,
    pending_actions: AtomicUsize,
    stopped: AtomicBool,
    turn: Mutex<Turn>,
}

#[derive(Default)]
struct Turn {
    open: bool,
    call_ids: HashSet<String>,
}

struct ActionRequest {
    generation: u64,
    call_id: String,
    action: ProposedAction,
}

impl Session {
    /// Connect a provider and start a serial action worker.
    ///
    /// This constructor performs no capture, microphone access, or backend action. The supplied
    /// backend is touched only after a complete model action arrives, or for held-input cleanup.
    pub fn connect<P>(provider: P, backend: Backend, config: RealtimeConfig) -> Result<Self>
    where
        P: RealtimeProvider + 'static,
    {
        config.validate()?;
        let (action_tx, action_rx) = std::sync::mpsc::sync_channel(ACTION_CAPACITY);
        let (event_tx, event_rx) = event_channel(EVENT_CAPACITY);
        let shared = Arc::new(Shared {
            backend,
            cancellation: CancellationToken::new(),
            connection: OnceLock::new(),
            actions: action_tx,
            events: event_tx,
            state: AtomicU8::new(state_code(SessionState::Idle)),
            pending_actions: AtomicUsize::new(0),
            stopped: AtomicBool::new(false),
            turn: Mutex::new(Turn::default()),
        });

        let callback = provider_callback(Arc::downgrade(&shared));
        let connection = Arc::new(provider).connect(&config, callback)?;
        shared
            .connection
            .set(connection)
            .map_err(|_| Error::Provider("provider connected more than once".into()))?;

        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name("skydive-actions".into())
            .spawn(move || action_worker(worker_shared, action_rx))?;
        Ok(Self { shared, events: event_rx, worker: Some(worker) })
    }

    /// Obtain a cheap handle suitable for a UI, audio callback, or stop button.
    pub fn handle(&self) -> SessionHandle {
        SessionHandle { shared: Arc::clone(&self.shared) }
    }

    /// Current lifecycle state, updated independently of event-queue backpressure.
    pub fn state(&self) -> SessionState {
        self.shared.state()
    }

    /// Receive the next UI event, or `None` after the stopped event stream is drained.
    pub fn recv(&self) -> Option<SessionEvent> {
        self.events.recv()
    }

    /// Receive an event within `timeout`, returning `None` on expiry or after stream closure.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<SessionEvent> {
        self.events.recv_timeout(timeout)
    }

    /// Take an immediately available event without blocking.
    pub fn try_recv(&self) -> Option<SessionEvent> {
        self.events.try_recv()
    }

    /// Stop the session. This is equivalent to [`SessionHandle::stop`].
    pub fn stop(&self) -> Result<()> {
        self.handle().stop()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl SessionHandle {
    /// Current lifecycle state without waiting for the UI event stream.
    pub fn state(&self) -> SessionState {
        self.shared.state()
    }

    /// Start a complete typed turn, interrupting any earlier response or queued actions.
    pub fn send_text(&self, text: impl Into<String>) -> Result<()> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err(Error::InvalidConfig("text turn may not be empty".into()));
        }
        if text.len() > MAX_TEXT_BYTES {
            return Err(Error::InvalidConfig("text turn exceeds 32 KiB".into()));
        }
        self.ensure_active()?;
        self.begin_turn()?;
        self.shared.set_state(SessionState::Thinking);
        self.shared.send(ProviderCommand::Text(text))
    }

    /// Append microphone audio, resampling to the provider's 24 kHz mono wire format.
    pub fn push_audio(&self, chunk: AudioChunk) -> Result<()> {
        self.ensure_active()?;
        self.shared.ensure_turn_open();
        self.shared.set_state(SessionState::Listening);
        self.shared.events.emit(SessionEvent::MicrophoneLevel { level: chunk.level() });
        let wire = if chunk.sample_rate == AUDIO_SAMPLE_RATE {
            chunk
        } else {
            let mut samples = Vec::new();
            crate::pcm16_24khz(&chunk.samples, chunk.sample_rate, &mut samples)?;
            AudioChunk::wire(samples)?
        };
        self.shared.send(ProviderCommand::Audio(wire))
    }

    /// Offer one encoded JPEG frame whose coordinate rectangle starts at `(0, 0)` and has the
    /// encoded dimensions. Prefer [`push_image_with_bounds`](Self::push_image_with_bounds) for
    /// captured displays, especially Retina or downscaled frames. Producers should coalesce frames.
    pub fn push_image(&self, jpeg_base64: String, width: u32, height: u32, sequence: u64) -> Result<()> {
        self.push_image_with_bounds(
            jpeg_base64,
            width,
            height,
            sequence,
            Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
        )
    }

    /// Offer one encoded JPEG frame and its global logical coordinate rectangle.
    pub fn push_image_with_bounds(
        &self,
        jpeg_base64: String,
        width: u32,
        height: u32,
        sequence: u64,
        bounds: Rect,
    ) -> Result<()> {
        self.ensure_active()?;
        if width == 0 || height == 0 {
            return Err(Error::InvalidConfig("image dimensions must be non-zero".into()));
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
        if jpeg_base64.len() > MAX_IMAGE_BYTES {
            return Err(Error::InvalidConfig("encoded image exceeds 16 MiB".into()));
        }
        self.shared.send(ProviderCommand::Image { jpeg_base64, width, height, sequence, bounds })
    }

    /// Commit the current utterance when the provider uses manual endpointing.
    pub fn commit_audio(&self) -> Result<()> {
        self.ensure_active()?;
        self.shared.send(ProviderCommand::CommitAudio)
    }

    /// Interrupt the current turn and return to idle without closing the connection.
    ///
    /// Generation invalidation happens first, so queued actions become ineligible before cleanup.
    /// An OS action already executing cannot be recalled. Returns `false` when already stopped.
    pub fn interrupt(&self) -> bool {
        if self.shared.stopped.load(Ordering::Acquire) {
            return false;
        }
        self.shared.invalidate_turn();
        if let Some(connection) = self.shared.connection.get() {
            let _ = connection.send(ProviderCommand::CancelResponse);
        }
        self.shared.release_all();
        self.shared.events.emit(SessionEvent::PlaybackClear);
        self.shared.events.emit(SessionEvent::Overlay { command: OverlayCommand::Clear });
        self.shared.set_state(SessionState::Idle);
        true
    }

    /// Permanently stop the session and release held input. Cleanup is attempted exactly once.
    pub fn stop(&self) -> Result<()> {
        self.shared.stop(true)
    }

    fn ensure_active(&self) -> Result<()> {
        if self.shared.stopped.load(Ordering::Acquire) {
            Err(Error::Interrupted)
        } else {
            Ok(())
        }
    }

    fn begin_turn(&self) -> Result<()> {
        self.shared.replace_turn();
        if let Some(connection) = self.shared.connection.get() {
            let _ = connection.send(ProviderCommand::CancelResponse);
        }
        self.shared.release_all();
        self.shared.events.emit(SessionEvent::PlaybackClear);
        self.shared.open_replacement_turn();
        Ok(())
    }
}

impl Shared {
    fn state(&self) -> SessionState {
        decode_state(self.state.load(Ordering::Acquire))
    }

    fn set_state(&self, state: SessionState) {
        if self.stopped.load(Ordering::Acquire) && state != SessionState::Stopped {
            return;
        }
        let code = state_code(state);
        if self.state.swap(code, Ordering::AcqRel) != code {
            self.events.emit(SessionEvent::State { state });
        }
    }

    fn send(&self, command: ProviderCommand) -> Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(Error::Interrupted);
        }
        self.connection.get().ok_or(Error::Disconnected)?.send(command)
    }

    fn ensure_turn_open(&self) {
        let mut turn = lock(&self.turn);
        if !turn.open && !self.stopped.load(Ordering::Acquire) {
            self.cancellation.begin_turn();
            turn.open = true;
            turn.call_ids.clear();
        }
    }

    fn replace_turn(&self) {
        let mut turn = lock(&self.turn);
        self.cancellation.begin_turn();
        turn.open = false;
        turn.call_ids.clear();
    }

    fn invalidate_turn(&self) {
        let mut turn = lock(&self.turn);
        self.cancellation.cancel();
        turn.open = false;
        turn.call_ids.clear();
    }

    fn open_replacement_turn(&self) {
        let mut turn = lock(&self.turn);
        if !self.stopped.load(Ordering::Acquire) {
            turn.open = true;
            turn.call_ids.clear();
        }
    }

    fn turn_is_open(&self) -> bool {
        lock(&self.turn).open
    }

    fn admit_call(&self, call_id: &str) -> Option<u64> {
        let mut turn = lock(&self.turn);
        if !turn.open || turn.call_ids.contains(call_id) || turn.call_ids.len() >= MAX_CALL_IDS_PER_TURN {
            return None;
        }
        turn.call_ids.insert(call_id.to_owned());
        Some(self.cancellation.generation())
    }

    fn send_tool_result(&self, generation: u64, call_id: String, output: String) -> Result<bool> {
        let _turn = lock(&self.turn);
        if !_turn.open || self.cancellation.checkpoint(generation).is_err() {
            return Ok(false);
        }
        self.send(ProviderCommand::ToolResult { call_id, output })?;
        self.set_state(SessionState::Responding);
        Ok(true)
    }

    fn release_all(&self) {
        if let Err(error) = self.backend.input.release_all() {
            self.events.emit(SessionEvent::Error { message: format!("held-input cleanup failed: {error}") });
        }
    }

    fn stop(&self, close_provider: bool) -> Result<()> {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.cancellation.stop();
        self.invalidate_turn();
        if close_provider {
            if let Some(connection) = self.connection.get() {
                let _ = connection.close();
            }
        }
        let cleanup = self.backend.input.release_all().map_err(Error::from);
        if let Err(error) = &cleanup {
            self.events.emit(SessionEvent::Error { message: format!("held-input cleanup failed: {error}") });
        }
        self.events.emit(SessionEvent::PlaybackClear);
        self.events.emit(SessionEvent::Overlay { command: OverlayCommand::Clear });
        self.set_state(SessionState::Stopped);
        self.events.close();
        cleanup
    }
}

fn provider_callback(shared: Weak<Shared>) -> ProviderCallback {
    Arc::new(move |event| {
        let Some(shared) = shared.upgrade() else { return };
        if shared.stopped.load(Ordering::Acquire) {
            return;
        }
        match event {
            ProviderEvent::SpeechStarted => {
                // Barge-in flushes playback immediately. Admitted actions retain their generation;
                // explicit interruption is required to cancel machine input.
                shared.ensure_turn_open();
                shared.events.emit(SessionEvent::PlaybackClear);
                shared.set_state(SessionState::Listening);
            }
            ProviderEvent::Transcript { text, is_final } => {
                shared.ensure_turn_open();
                shared.events.emit(SessionEvent::Transcript { text: bounded(text, 8 * 1024), is_final });
                if is_final {
                    shared.set_state(SessionState::Thinking);
                }
            }
            ProviderEvent::TextDelta(delta) => {
                if shared.turn_is_open() {
                    shared.set_state(SessionState::Responding);
                    shared.events.emit(SessionEvent::ResponseText { delta: bounded(delta, 4 * 1024) });
                }
            }
            ProviderEvent::AudioDelta(samples) => {
                if shared.turn_is_open() && samples.len() <= AUDIO_SAMPLE_RATE as usize * 2 {
                    shared.set_state(SessionState::Responding);
                    shared
                        .events
                        .emit(SessionEvent::ResponseAudio { samples, sample_rate: AUDIO_SAMPLE_RATE });
                }
            }
            ProviderEvent::Action { call_id, action } => {
                if call_id.is_empty() || call_id.len() > 1_024 {
                    return;
                }
                let Some(generation) = shared.admit_call(&call_id) else { return };
                let description = action_description(&action);
                shared.events.emit(SessionEvent::ActionStarted { call_id: call_id.clone(), description });
                shared.pending_actions.fetch_add(1, Ordering::AcqRel);
                let request = ActionRequest { generation, call_id: call_id.clone(), action };
                if let Err(error) = shared.actions.try_send(request) {
                    shared.pending_actions.fetch_sub(1, Ordering::AcqRel);
                    let message = match error {
                        TrySendError::Full(_) => "action queue is full",
                        TrySendError::Disconnected(_) => "action worker is unavailable",
                    };
                    shared.events.emit(SessionEvent::ActionFinished {
                        call_id: call_id.clone(),
                        ok: false,
                        message: message.into(),
                    });
                    let _ = shared.send_tool_result(
                        generation,
                        call_id,
                        format!(r#"{{"ok":false,"error":"{message}"}}"#),
                    );
                }
            }
            ProviderEvent::ActionRejected { call_id, message } => {
                if call_id.is_empty() || call_id.len() > 1_024 {
                    return;
                }
                let Some(generation) = shared.admit_call(&call_id) else { return };
                let message = bounded(message, 2 * 1024);
                let output = serde_json::json!({ "ok": false, "error": message }).to_string();
                if let Err(error) = shared.send_tool_result(generation, call_id.clone(), output) {
                    shared.events.emit(SessionEvent::Error { message: error.to_string() });
                }
                shared.events.emit(SessionEvent::ActionFinished { call_id, ok: false, message });
            }
            ProviderEvent::ResponseDone => {
                if shared.turn_is_open() {
                    let state = if shared.pending_actions.load(Ordering::Acquire) == 0 {
                        SessionState::Idle
                    } else {
                        SessionState::Acting
                    };
                    shared.set_state(state);
                }
            }
            ProviderEvent::Error(message) => {
                shared.events.emit(SessionEvent::Error { message: bounded(message, 2 * 1024) });
                if shared.turn_is_open() {
                    shared.set_state(SessionState::Idle);
                }
            }
            ProviderEvent::Closed => {
                let _ = shared.stop(false);
            }
        }
    })
}

fn action_worker(shared: Arc<Shared>, receiver: Receiver<ActionRequest>) {
    loop {
        if shared.stopped.load(Ordering::Acquire) {
            while let Ok(request) = receiver.try_recv() {
                finish_request(&shared, request);
            }
            break;
        }
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(request) => finish_request(&shared, request),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn finish_request(shared: &Shared, request: ActionRequest) {
    let ActionRequest { generation, call_id, action } = request;
    let result = execute(shared, generation, &action);
    let ok = result.is_ok();
    if result.is_err()
        && matches!(action, ProposedAction::Computer { .. })
        && shared.cancellation.checkpoint(generation).is_ok()
    {
        shared.release_all();
    }
    let message = match &result {
        Ok(Some(detail)) => detail.clone(),
        Ok(None) => match &action {
            ProposedAction::Finish { summary } => summary.clone(),
            _ => "ok".into(),
        },
        Err(error) => failure_message(error),
    };
    if let ProposedAction::Finish { summary } = &action {
        if ok && shared.cancellation.checkpoint(generation).is_ok() {
            shared.events.emit(SessionEvent::ResponseText { delta: bounded(summary.clone(), 4 * 1024) });
        }
    }
    shared.pending_actions.fetch_sub(1, Ordering::AcqRel);

    let output = if ok {
        serde_json::json!({ "ok": true, "result": message }).to_string()
    } else {
        serde_json::json!({ "ok": false, "error": message }).to_string()
    };
    if let Err(error) = shared.send_tool_result(generation, call_id.clone(), output) {
        shared.events.emit(SessionEvent::Error { message: error.to_string() });
    }
    shared.events.emit(SessionEvent::ActionFinished { call_id, ok, message: bounded(message, 2 * 1024) });
}

fn execute(shared: &Shared, generation: u64, action: &ProposedAction) -> Result<Option<String>> {
    shared.cancellation.checkpoint(generation)?;
    match action {
        ProposedAction::Computer { action } => {
            shared.set_state(SessionState::Acting);
            show_cursor(shared, action);
            perform(&shared.backend, action, &shared.cancellation, generation).map(|()| None)
        }
        ProposedAction::Overlay { command } => {
            shared.events.emit(SessionEvent::Overlay { command: command.clone().sanitized() });
            Ok(None)
        }
        ProposedAction::Finish { .. } => Ok(None),
        ProposedAction::OpenApp { name } => {
            shared.set_state(SessionState::Acting);
            shared.backend.apps.launch(name).map(|_| None).map_err(Error::from)
        }
        ProposedAction::OpenUrl { url } => {
            shared.set_state(SessionState::Acting);
            shared.backend.apps.open(url).map(|()| None).map_err(Error::from)
        }
        ProposedAction::Press { name } => {
            shared.set_state(SessionState::Acting);
            let (detail, at) = crate::ui_find::press_located(&shared.backend, name)?;
            if let Some(at) = at {
                cursor(shared, at, true);
            }
            Ok(Some(detail))
        }
        ProposedAction::QuitApp { name } => {
            shared.set_state(SessionState::Acting);
            crate::ui_find::quit(&shared.backend, name).map(Some).map_err(Error::from)
        }
        ProposedAction::TypeInto { field, text, submit } => {
            shared.set_state(SessionState::Acting);
            let (focused, at) = crate::ui_find::press_located(&shared.backend, field)?;
            if let Some(at) = at {
                cursor(shared, at, true);
            }
            shared.cancellation.checkpoint(generation)?;
            let mut text = text.clone();
            if *submit {
                text.push('\n');
            }
            perform(&shared.backend, &Action::TypeText { text }, &shared.cancellation, generation)?;
            Ok(Some(format!("{focused}, typed")))
        }
        ProposedAction::MoveWindow { app, display, placement } => {
            shared.set_state(SessionState::Acting);
            let placement = crate::automation::Placement::parse(placement)
                .ok_or_else(|| Error::InvalidConfig(format!("unknown placement {placement:?}")))?;
            crate::automation::move_window(&shared.backend, app.as_deref(), display, placement)
                .map(Some)
                .map_err(Error::from)
        }
        ProposedAction::Media { command } => {
            let media = crate::automation::Media::parse(command)
                .ok_or_else(|| Error::InvalidConfig(format!("unknown media command {command:?}")))?;
            crate::automation::media(media).map(Some).map_err(Error::from)
        }
        ProposedAction::SetClipboard { text } => crate::automation::set_clipboard(text)
            .map(|()| Some("copied to clipboard".into()))
            .map_err(Error::from),
        ProposedAction::ReadClipboard => {
            crate::automation::read_clipboard(4_000).map(Some).map_err(Error::from)
        }
        ProposedAction::AppleScript { script } => {
            shared.set_state(SessionState::Acting);
            crate::automation::run_applescript(script).map(Some).map_err(Error::from)
        }
    }
}

/// Show Skydive's own cursor where a pointer action lands, so the user can follow along.
fn show_cursor(shared: &Shared, action: &Action) {
    match action {
        Action::Click { at: Some(at), .. } | Action::MouseDown { at: Some(at), .. } => {
            cursor(shared, *at, true)
        }
        Action::MouseMove { to } => cursor(shared, *to, false),
        Action::Scroll { at: Some(at), .. } => cursor(shared, *at, false),
        Action::Drag { path, .. } => {
            if let Some(end) = path.last() {
                cursor(shared, *end, true);
            }
        }
        _ => {}
    }
}

fn cursor(shared: &Shared, at: cu_core::Point, click: bool) {
    shared.events.emit(SessionEvent::Overlay { command: OverlayCommand::Cursor { at, click } });
}

fn action_description(action: &ProposedAction) -> String {
    match action {
        ProposedAction::Computer { action: Action::TypeText { text } } => {
            format!("Type {} characters", text.chars().count())
        }
        ProposedAction::Computer { action: Action::SetValue { value, .. } } => {
            format!("Set a value containing {} characters", value.chars().count())
        }
        ProposedAction::Computer { action } => format!("Computer action: {}", action.kind()),
        ProposedAction::Overlay { .. } => "Update on-screen overlay".into(),
        ProposedAction::Finish { .. } => "Finish task".into(),
        ProposedAction::OpenApp { name } => format!("Open {name}"),
        ProposedAction::OpenUrl { url } => format!("Open {url}"),
        ProposedAction::Press { name } => format!("Press {name}"),
        ProposedAction::QuitApp { name } => format!("Quit {name}"),
        ProposedAction::TypeInto { field, text, .. } => {
            format!("Type {} characters into {field}", text.chars().count())
        }
        ProposedAction::MoveWindow { app, display, placement } => {
            format!("Move {} to {display} ({placement})", app.as_deref().unwrap_or("window"))
        }
        ProposedAction::Media { command } => format!("Media: {command}"),
        ProposedAction::SetClipboard { .. } => "Set clipboard".into(),
        ProposedAction::ReadClipboard => "Read clipboard".into(),
        ProposedAction::AppleScript { .. } => "Run AppleScript".into(),
    }
}

fn bounded(mut text: String, max_bytes: usize) -> String {
    if text.len() > max_bytes {
        let mut boundary = max_bytes;
        while !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        text.truncate(boundary);
    }
    text
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

const fn state_code(state: SessionState) -> u8 {
    match state {
        SessionState::Idle => 0,
        SessionState::Listening => 1,
        SessionState::Thinking => 2,
        SessionState::Responding => 3,
        SessionState::Acting => 4,
        SessionState::Stopped => 5,
    }
}

fn decode_state(code: u8) -> SessionState {
    match code {
        1 => SessionState::Listening,
        2 => SessionState::Thinking,
        3 => SessionState::Responding,
        4 => SessionState::Acting,
        5 => SessionState::Stopped,
        _ => SessionState::Idle,
    }
}

#[derive(Clone)]
struct EventSender {
    inner: Arc<EventInner>,
}

struct EventReceiver {
    inner: Arc<EventInner>,
}

struct EventInner {
    queue: Mutex<EventQueue>,
    ready: Condvar,
}

struct EventQueue {
    events: VecDeque<SessionEvent>,
    capacity: usize,
    closed: bool,
}

fn event_channel(capacity: usize) -> (EventSender, EventReceiver) {
    let inner = Arc::new(EventInner {
        queue: Mutex::new(EventQueue {
            events: VecDeque::with_capacity(capacity.min(128)),
            capacity,
            closed: false,
        }),
        ready: Condvar::new(),
    });
    (EventSender { inner: Arc::clone(&inner) }, EventReceiver { inner })
}

impl EventSender {
    fn emit(&self, event: SessionEvent) {
        let droppable = matches!(
            event,
            SessionEvent::Transcript { is_final: false, .. }
                | SessionEvent::ResponseText { .. }
                | SessionEvent::ResponseAudio { .. }
                | SessionEvent::MicrophoneLevel { .. }
        );
        let mut queue = lock(&self.inner.queue);
        if queue.closed {
            return;
        }
        if queue.events.len() == queue.capacity {
            let victim = queue.events.iter().position(|queued| {
                matches!(
                    queued,
                    SessionEvent::Transcript { is_final: false, .. }
                        | SessionEvent::ResponseText { .. }
                        | SessionEvent::ResponseAudio { .. }
                        | SessionEvent::MicrophoneLevel { .. }
                )
            });
            if let Some(index) = victim {
                queue.events.remove(index);
            } else if droppable {
                return;
            } else {
                // Reliable events never wait behind a stalled UI. State remains available through
                // `SessionHandle::state`; a saturated all-reliable queue drops the newest event.
                return;
            }
        }
        queue.events.push_back(event);
        self.inner.ready.notify_one();
    }

    fn close(&self) {
        let mut queue = lock(&self.inner.queue);
        queue.closed = true;
        self.inner.ready.notify_all();
    }
}

impl EventReceiver {
    fn recv(&self) -> Option<SessionEvent> {
        let mut queue = lock(&self.inner.queue);
        loop {
            if let Some(event) = queue.events.pop_front() {
                return Some(event);
            }
            if queue.closed {
                return None;
            }
            queue = self.inner.ready.wait(queue).unwrap_or_else(|error| error.into_inner());
        }
    }

    fn recv_timeout(&self, timeout: Duration) -> Option<SessionEvent> {
        let mut queue = lock(&self.inner.queue);
        if queue.events.is_empty() && !queue.closed {
            let (next, _) =
                self.inner.ready.wait_timeout(queue, timeout).unwrap_or_else(|error| error.into_inner());
            queue = next;
        }
        queue.events.pop_front()
    }

    fn try_recv(&self) -> Option<SessionEvent> {
        let mut queue = lock(&self.inner.queue);
        match queue.events.pop_front() {
            Some(event) => Some(event),
            None if queue.closed => None,
            None => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use cu_core::mock::{InputEvent, MockComputer};
    use cu_core::Point;

    use super::*;
    use crate::MockProvider;

    fn config() -> RealtimeConfig {
        RealtimeConfig { model: "mock".into(), voice: "mock".into(), instructions: String::new() }
    }

    fn wait_for(session: &Session, predicate: impl Fn(&SessionEvent) -> bool) -> SessionEvent {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let event = session.recv_timeout(Duration::from_millis(100));
            if let Some(event) = event {
                if predicate(&event) {
                    return event;
                }
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for event");
        }
    }

    #[test]
    fn executes_complete_action_and_returns_tool_result() {
        let provider = MockProvider::new();
        let computer = MockComputer::new();
        let session = Session::connect(provider.clone(), computer.backend(), config()).unwrap();
        let handle = session.handle();
        handle.send_text("click").unwrap();
        provider
            .emit(ProviderEvent::Action {
                call_id: "call-1".into(),
                action: ProposedAction::Computer { action: Action::click(Point::new(4.0, 8.0)) },
            })
            .unwrap();
        wait_for(
            &session,
            |event| matches!(event, SessionEvent::ActionFinished { call_id, ok: true, .. } if call_id == "call-1"),
        );
        assert!(computer.events().iter().any(|event| matches!(event, InputEvent::MouseDown { .. })));
        assert!(provider.commands().iter().any(|command| {
            matches!(command, ProviderCommand::ToolResult { call_id, output } if call_id == "call-1" && output.contains("\"ok\":true"))
        }));
    }

    #[test]
    fn duplicate_calls_execute_once() {
        let provider = MockProvider::new();
        let computer = MockComputer::new();
        let session = Session::connect(provider.clone(), computer.backend(), config()).unwrap();
        session.handle().send_text("move").unwrap();
        let event = ProviderEvent::Action {
            call_id: "same".into(),
            action: ProposedAction::Computer { action: Action::MouseMove { to: Point::new(1.0, 2.0) } },
        };
        provider.emit(event.clone()).unwrap();
        provider.emit(event).unwrap();
        wait_for(&session, |event| matches!(event, SessionEvent::ActionFinished { ok: true, .. }));
        assert_eq!(computer.events().len(), 1);
    }

    #[test]
    fn interruption_cancels_wait_and_releases_input() {
        let provider = MockProvider::new();
        let computer = MockComputer::new();
        let session = Session::connect(provider.clone(), computer.backend(), config()).unwrap();
        let handle = session.handle();
        handle.send_text("wait").unwrap();
        provider
            .emit(ProviderEvent::Action {
                call_id: "wait".into(),
                action: ProposedAction::Computer { action: Action::Wait { ms: 60_000 } },
            })
            .unwrap();
        wait_for(&session, |event| matches!(event, SessionEvent::State { state: SessionState::Acting }));
        assert!(handle.interrupt());
        wait_for(
            &session,
            |event| matches!(event, SessionEvent::ActionFinished { call_id, ok: false, .. } if call_id == "wait"),
        );
        assert!(computer.release_all_count() >= 1);
        assert!(!handle.interrupt() || handle.state() != SessionState::Stopped);
    }

    #[test]
    fn late_actions_after_interrupt_require_a_new_turn() {
        let provider = MockProvider::new();
        let computer = MockComputer::new();
        let session = Session::connect(provider.clone(), computer.backend(), config()).unwrap();
        let handle = session.handle();
        handle.send_text("first").unwrap();
        handle.interrupt();
        computer.clear_events();
        provider
            .emit(ProviderEvent::Action {
                call_id: "stale".into(),
                action: ProposedAction::Computer { action: Action::type_text("bad") },
            })
            .unwrap();
        assert!(computer.events().is_empty());
        handle.send_text("second").unwrap();
        provider
            .emit(ProviderEvent::Action {
                call_id: "fresh".into(),
                action: ProposedAction::Computer { action: Action::type_text("good") },
            })
            .unwrap();
        wait_for(&session, |event| matches!(event, SessionEvent::ActionFinished { ok: true, .. }));
        assert_eq!(computer.events(), vec![InputEvent::TypeText("good".into())]);
    }

    #[test]
    fn speech_start_only_clears_playback() {
        let provider = MockProvider::new();
        let computer = MockComputer::new();
        let session = Session::connect(provider.clone(), computer.backend(), config()).unwrap();
        provider.emit(ProviderEvent::SpeechStarted).unwrap();
        wait_for(&session, |event| matches!(event, SessionEvent::PlaybackClear));
        assert_eq!(computer.release_all_count(), 0);
    }

    #[test]
    fn stop_is_idempotent_and_releases_once() {
        let provider = MockProvider::new();
        let computer = MockComputer::new();
        let session = Session::connect(provider, computer.backend(), config()).unwrap();
        let handle = session.handle();
        handle.stop().unwrap();
        handle.stop().unwrap();
        assert_eq!(computer.release_all_count(), 1);
        assert_eq!(handle.state(), SessionState::Stopped);
        assert!(handle.send_text("no").is_err());
    }

    #[test]
    fn rejected_calls_return_errors_without_computer_input() {
        let provider = MockProvider::new();
        let computer = MockComputer::new();
        let session = Session::connect(provider.clone(), computer.backend(), config()).unwrap();
        session.handle().send_text("invalid").unwrap();
        provider
            .emit(ProviderEvent::ActionRejected {
                call_id: "invalid-call".into(),
                message: "invalid arguments".into(),
            })
            .unwrap();
        wait_for(
            &session,
            |event| matches!(event, SessionEvent::ActionFinished { call_id, ok: false, .. } if call_id == "invalid-call"),
        );
        assert!(computer.events().is_empty());
        assert!(provider.commands().iter().any(|command| {
            matches!(command, ProviderCommand::ToolResult { call_id, output }
                if call_id == "invalid-call" && output.contains("invalid arguments"))
        }));
    }

    #[test]
    fn text_does_not_leak_into_action_description() {
        let provider = MockProvider::new();
        let computer = MockComputer::new();
        let session = Session::connect(provider.clone(), computer.backend(), config()).unwrap();
        session.handle().send_text("type").unwrap();
        provider
            .emit(ProviderEvent::Action {
                call_id: "secret".into(),
                action: ProposedAction::Computer { action: Action::type_text("do-not-display") },
            })
            .unwrap();
        let event = wait_for(&session, |event| matches!(event, SessionEvent::ActionStarted { .. }));
        let SessionEvent::ActionStarted { description, .. } = event else { unreachable!() };
        assert!(!description.contains("do-not-display"));
    }
}
