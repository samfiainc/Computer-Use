//! Per-connection state and request execution, owned by the connection's thread.

use std::collections::HashSet;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cu_core::{Action, CaptureOptions, Error, Frame, Interrupt, Result};

use crate::codec::{cancel_id_hint, decode_client, encode, request_id_hint, Encoding};
use crate::framing::{begin_frame, finish_frame, FrameError, FrameReader, Limits};
use crate::net::{constant_time_eq, Stream};
use crate::proto::{
    capability, code, ActAndObserve, BatchReport, Call, ClientMessage, Condition, HelloOk, Observation,
    OcrSource, Reply, ServerMessage, StepResult, StepStatus, Subscribe, Transport, VersionInfo, WaitOutcome,
    WireError, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION,
};
use crate::sys::{self, PollFd};

use super::conn::Conn;
use super::watch::{topic_bit, Sub, SubState, TOPIC_APPS, TOPIC_FRAMES};
use super::{frame_from_parts, lock, now_us, Shared};

type Outcome = std::result::Result<(Reply, Option<Arc<[u8]>>), WireError>;

/// Why a long-running request stopped early.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Abort {
    Cancelled,
    KillSwitch,
    ShuttingDown,
}

impl Abort {
    fn name(self) -> &'static str {
        match self {
            Abort::Cancelled => "cancelled",
            Abort::KillSwitch => "kill_switch",
            Abort::ShuttingDown => "shutting_down",
        }
    }
}

/// How often the connection thread looks for a `cancel` (or a hang-up) while a long input call
/// runs on a helper thread.
const WATCH_INTERVAL: Duration = Duration::from_millis(2);

/// Whether performing `action` may take long enough to need stopping part way: a timed drag.
fn is_long(action: &Action) -> bool {
    matches!(action, Action::Drag { duration_ms, .. } if *duration_ms > 0)
}

/// Flush pipelined responses once this many bytes are pending.
const FLUSH_THRESHOLD: usize = 64 * 1024;

/// Per-connection state, owned by the connection's thread.
pub(super) struct Session {
    shared: Arc<Shared>,
    conn: Arc<Conn>,
    reader: FrameReader,
    limits: Limits,
    /// Ids named by `cancel` messages seen ahead of their turn.
    cancelled: HashSet<u64>,
    /// Responses not yet written.
    out: Vec<u8>,
    protocol: u32,
    /// Subscriptions created by the request being handled, switched on once its answer is out.
    activate: Vec<Arc<Sub>>,
    /// Live subscriptions of this connection.
    subscriptions: usize,
}

impl Session {
    pub(super) fn new(shared: Arc<Shared>, conn: Arc<Conn>) -> Session {
        let limits = shared.config.limits;
        Session {
            shared,
            conn,
            reader: FrameReader::for_untrusted_peer(),
            limits,
            cancelled: HashSet::new(),
            out: Vec::with_capacity(4096),
            protocol: PROTOCOL_VERSION,
            activate: Vec::new(),
            subscriptions: 0,
        }
    }

    pub(super) fn run(mut self) {
        if self.handshake() {
            self.serve();
        }
        let _ = self.flush();
        let shared = &self.shared;
        shared.drop_subscriptions(&self.conn, None);
        shared.retire(&self.conn);
        self.conn.close();
        shared.wake();
    }

    fn fatal(&mut self, encoding: Encoding, code: &str, message: impl Into<String>) {
        let _ = self.flush();
        let msg = ServerMessage::Fatal { error: WireError::new(code, message) };
        let _ = self.conn.send(encoding, &msg, None);
    }

    fn handshake(&mut self) -> bool {
        let shared = self.shared.clone();
        let conn = self.conn.clone();
        // The whole hello must arrive within the timeout, not each read: a peer dribbling a
        // byte at a time would otherwise hold its slot (for TCP, before presenting a token)
        // for as long as it likes.
        let mut source = Deadline::after(&conn.stream, shared.config.handshake_timeout);
        let (encoding, message) = match self.reader.read_frame(&mut source, &Limits::HANDSHAKE) {
            Ok(Some(frame)) => (frame.encoding, decode_client(frame.encoding, frame.payload)),
            Ok(None) | Err(FrameError::Io(_)) => return false,
            Err(FrameError::Protocol(m)) => {
                self.fatal(Encoding::Json, code::PROTOCOL, m);
                return false;
            }
        };
        let hello = match message {
            Ok(ClientMessage::Hello(hello)) => hello,
            Ok(_) => {
                self.fatal(encoding, code::PROTOCOL, "the first message must be hello");
                return false;
            }
            Err(e) => {
                self.fatal(encoding, code::PROTOCOL, format!("malformed hello: {e}"));
                return false;
            }
        };
        if let (false, Some(tcp)) = (conn.stream.is_unix(), &shared.config.tcp) {
            let given = hello.token.as_deref().unwrap_or("");
            if !constant_time_eq(given.as_bytes(), tcp.token.as_bytes()) {
                self.fatal(encoding, code::UNAUTHORIZED, "missing or wrong token");
                return false;
            }
        }
        let protocol = hello.protocol_max.min(PROTOCOL_VERSION);
        if protocol < hello.protocol_min || protocol < MIN_PROTOCOL_VERSION {
            self.fatal(
                encoding,
                code::UNSUPPORTED_VERSION,
                format!(
                    "client speaks protocol {}..={}, server speaks {MIN_PROTOCOL_VERSION}..={PROTOCOL_VERSION}",
                    hello.protocol_min, hello.protocol_max
                ),
            );
            return false;
        }
        self.protocol = protocol;

        let offered = |cap: &str| match cap {
            capability::SHM => conn.stream.is_unix() && shared.config.shm.enabled,
            capability::OCR => shared.backend.ocr.is_some(),
            capability::EVENTS
            | capability::BATCH
            | capability::CANCEL
            | capability::KILL_SWITCH
            | capability::RELEASE_ALL
            | capability::ELEMENT_PID
            | capability::APP_VISIBILITY
            | capability::ACT_AND_OBSERVE
            | capability::SCREEN_PERMISSION
            | capability::EVENT_DROPS
            | capability::PERMISSIONS => true,
            _ => false,
        };
        let mut granted: Vec<String> = Vec::new();
        for cap in &hello.capabilities {
            if offered(cap) && !granted.contains(cap) {
                granted.push(cap.clone());
            }
        }
        conn.encoding.store(encoding as u8, Ordering::Relaxed);
        conn.shm.store(granted.iter().any(|c| c == capability::SHM), Ordering::Relaxed);
        conn.events.store(granted.iter().any(|c| c == capability::EVENTS), Ordering::Relaxed);
        let _ = conn.capabilities.set(granted.clone());

        let ok = ServerMessage::HelloOk(HelloOk {
            protocol,
            server: format!("cu-daemon/{}", env!("CARGO_PKG_VERSION")),
            capabilities: granted,
            session: conn.id,
            pid: std::process::id(),
            max_payload_len: self.limits.max_payload,
            max_blob_len: self.limits.max_blob,
        });
        let _ = conn.stream.set_read_timeout(None);
        conn.send(encoding, &ok, None).is_ok()
    }

    /// Wait until the socket is readable, writing out events as they are queued meanwhile.
    /// Returns false when the connection should end.
    fn idle(&mut self) -> bool {
        loop {
            if self.flush().is_err() {
                return false;
            }
            // Without subscriptions there is nothing to wait for but the client.
            let Some(wake) = self.conn.wake.get() else { return true };
            let mut fds = [
                PollFd::new(Some(self.conn.stream.fd()), sys::POLLIN),
                PollFd::new(Some(wake.raw()), sys::POLLIN),
            ];
            if let Err(e) = sys::poll(&mut fds, -1) {
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return false;
            }
            if fds[1].ready() {
                self.conn.clear_wake();
            }
            if fds[0].ready() {
                return true;
            }
            if self.shared.shutdown.load(Ordering::SeqCst) {
                return false;
            }
        }
    }

    fn serve(&mut self) {
        let conn = self.conn.clone();
        loop {
            if self.shared.shutdown.load(Ordering::SeqCst) {
                return;
            }
            // Responses to a pipeline are held back while more of it is already buffered, and
            // go out (with any queued events) in one write just before this thread would block.
            if !self.reader.has_buffered_frame(&self.limits) && !self.idle() {
                return;
            }
            let (encoding, message, blob, hint) =
                match self.reader.read_frame(&mut &conn.stream, &self.limits) {
                    Ok(Some(frame)) => {
                        let message = decode_client(frame.encoding, frame.payload);
                        let hint = match &message {
                            Err(_) => request_id_hint(frame.encoding, frame.payload),
                            Ok(_) => None,
                        };
                        (frame.encoding, message, frame.blob, hint)
                    }
                    Ok(None) | Err(FrameError::Io(_)) => return,
                    Err(FrameError::Protocol(m)) => {
                        self.fatal(conn.encoding(), code::PROTOCOL, m);
                        return;
                    }
                };
            match message {
                Ok(ClientMessage::Request { id, call }) => {
                    if !self.handle(encoding, id, call, blob) {
                        return;
                    }
                }
                Ok(ClientMessage::Cancel { id }) => {
                    // In order, a cancel always follows its request, which has answered by
                    // now; all that is left is to forget the id.
                    self.cancelled.remove(&id);
                }
                Ok(ClientMessage::Hello(_)) => {
                    self.fatal(encoding, code::PROTOCOL, "hello may only be sent once");
                    return;
                }
                Err(e) => match hint {
                    // The frame was intact, so the stream is still in sync: answer and go on.
                    Some(id) => {
                        self.shared.counters.requests.fetch_add(1, Ordering::Relaxed);
                        self.shared.counters.errors.fetch_add(1, Ordering::Relaxed);
                        let error = WireError::new(code::INVALID_REQUEST, e.to_string());
                        if !self.respond(encoding, &ServerMessage::Error { id, error }, None) {
                            return;
                        }
                    }
                    None => {
                        self.fatal(encoding, code::PROTOCOL, format!("malformed message: {e}"));
                        return;
                    }
                },
            }
        }
    }

    /// Write pending responses and queued events.
    fn flush(&mut self) -> std::io::Result<()> {
        self.conn.flush_with_events(&mut self.out)
    }

    /// Queue a response. The serve loop writes the queue out when no further request is
    /// already buffered, so a whole pipeline is answered with a single write.
    fn respond(&mut self, encoding: Encoding, msg: &ServerMessage, blob: Option<&[u8]>) -> bool {
        let start = begin_frame(&mut self.out);
        encode(encoding, msg, &mut self.out);
        finish_frame(&mut self.out, start, encoding, blob.map_or(0, <[u8]>::len));
        if blob.is_some() {
            let result = self.conn.write(&self.out, blob);
            self.out.clear();
            return result.is_ok();
        }
        self.out.len() < FLUSH_THRESHOLD || self.flush().is_ok()
    }

    /// Look for `cancel` messages queued behind the request being served.
    fn poll_cancels(&mut self, receive: bool) {
        let cancelled = &mut self.cancelled;
        let fd = if receive { Some(self.conn.stream.fd()) } else { None };
        self.reader.scan(fd, &self.limits, |encoding, payload| {
            if let Some(id) = cancel_id_hint(encoding, payload) {
                cancelled.insert(id);
            }
        });
    }

    /// Whether request `id` should stop now. Also keeps events flowing during long requests.
    fn aborted(&mut self, id: u64) -> Option<Abort> {
        if self.shared.shutdown.load(Ordering::SeqCst) {
            return Some(Abort::ShuttingDown);
        }
        if self.shared.kill.load(Ordering::SeqCst) {
            return Some(Abort::KillSwitch);
        }
        if self.conn.wake.get().is_some() {
            self.conn.clear_wake();
            let _ = self.flush();
        }
        self.poll_cancels(true);
        // A client that hung up will never read the answer: stop instead of holding the input
        // lock for the rest of a long batch on behalf of nobody.
        if self.reader.peer_finished_sending() && self.conn.stream.peer_gone() {
            return Some(Abort::Cancelled);
        }
        self.cancelled.contains(&id).then_some(Abort::Cancelled)
    }

    fn abort_error(&self, id: u64, why: Abort) -> WireError {
        match why {
            Abort::Cancelled => WireError::new(code::CANCELLED, format!("request {id} was cancelled")),
            Abort::KillSwitch => self.shared.blocked_by_kill_switch(),
            Abort::ShuttingDown => WireError::new(code::SHUTTING_DOWN, "the daemon is shutting down"),
        }
    }

    fn handle(&mut self, encoding: Encoding, id: u64, call: Call, blob: Option<Arc<[u8]>>) -> bool {
        let started = Instant::now();
        // A cancel may already be sitting in the buffer right behind this request.
        self.poll_cancels(false);
        let slow = matches!(
            call,
            Call::Batch { .. } | Call::Perform { .. } | Call::Drag { .. } | Call::ActAndObserve(_)
        );
        if slow && self.flush().is_err() {
            return false;
        }
        let shutdown_after = matches!(call, Call::Shutdown);
        let outcome = if self.cancelled.contains(&id) {
            Err(self.abort_error(id, Abort::Cancelled))
        } else {
            self.dispatch(id, call, blob)
        };
        let counters = &self.shared.counters;
        counters.requests.fetch_add(1, Ordering::Relaxed);
        counters.busy_us.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        let ok = outcome.is_ok();
        let mut alive = match outcome {
            Ok((reply, blob)) => {
                self.respond(encoding, &ServerMessage::Response { id, reply }, blob.as_deref())
            }
            Err(error) => {
                counters.errors.fetch_add(1, Ordering::Relaxed);
                self.respond(encoding, &ServerMessage::Error { id, error }, None)
            }
        };
        if shutdown_after && ok {
            let _ = self.flush();
            self.shared.request_shutdown("requested by a client");
        }
        if !self.activate.is_empty() {
            // Active before the `subscribed` answer leaves: a client holding the answer may
            // at once cause a one-shot event (a kill-switch transition), which an inactive
            // subscription would drop for good. No event can overtake the answer: only this
            // thread writes events, and `flush` writes the pending answer ahead of the queue.
            for sub in self.activate.drain(..) {
                sub.active.store(alive, Ordering::Release);
            }
            alive = alive && self.flush().is_ok();
            self.shared.subscriptions_changed();
        }
        alive
    }

    /// Sleep for `ms`, waking every few milliseconds to see whether to stop.
    fn wait(&mut self, id: u64, ms: u32) -> std::result::Result<(), Abort> {
        let deadline = Instant::now() + Duration::from_millis(u64::from(ms));
        loop {
            if let Some(why) = self.aborted(id) {
                return Err(why);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            thread::sleep(left.min(Duration::from_millis(5)));
        }
    }

    /// Run one backend input call that can take a while (a timed drag) so that it can be stopped
    /// part way. It runs on a helper thread inside a fresh [`Interrupt`], which the kill switch
    /// and shutdown trip directly (see `Shared::in_flight`) and this thread trips when it sees
    /// a `cancel` for `id` or the client hanging up. The backend still gets one call — a guard
    /// checks the whole path, a recorder records one drag — and stops at its next step with
    /// its button released. Returns the call's result and, if it was stopped, why.
    ///
    /// Must be called with the input lock held.
    fn interruptible(
        &mut self,
        id: u64,
        call: impl FnOnce() -> Result<()> + Send,
    ) -> (Result<()>, Option<Abort>) {
        let interrupt = Interrupt::new();
        *lock(&self.shared.in_flight) = Some(interrupt.clone());
        // Tripped before it was registered: the backend must not start.
        if let Some(why) = self.aborted(id) {
            *lock(&self.shared.in_flight) = None;
            return (Err(Interrupt::error()), Some(why));
        }
        let slot = Mutex::new(Some(call));
        let run = || lock(&slot).take().map_or(Ok(()), |call| interrupt.run(call));
        let done = AtomicBool::new(false);
        let me = thread::current();
        let work = || {
            let result = run();
            done.store(true, Ordering::Release);
            me.unpark();
            result
        };
        let outcome = thread::scope(|scope| {
            let worker = match thread::Builder::new().name("cu-daemon-input".into()).spawn_scoped(scope, work)
            {
                Ok(worker) => worker,
                // No thread to spare: run it here. The kill switch and shutdown still stop it;
                // a `cancel` is only seen once it returns.
                Err(_) => return (run(), None),
            };
            let mut why = None;
            while !done.load(Ordering::Acquire) {
                if why.is_none() {
                    why = self.aborted(id);
                    if why.is_some() {
                        interrupt.trip();
                    }
                }
                thread::park_timeout(WATCH_INTERVAL);
            }
            let result = match worker.join() {
                Ok(result) => result,
                Err(panic) => std::panic::resume_unwind(panic),
            };
            // The kill switch and shutdown trip the interrupt themselves, so the call can end
            // before this thread has looked: their flags are set first, so look once more.
            if result.is_err() && why.is_none() {
                why = self.aborted(id);
            }
            (result, why)
        });
        *lock(&self.shared.in_flight) = None;
        outcome
    }

    fn batch(&mut self, id: u64, actions: &[Action], stop_on_error: bool) -> BatchReport {
        let shared = self.shared.clone();
        let mut steps = Vec::with_capacity(actions.len());
        let mut completed = 0u32;
        let mut aborted: Option<&'static str> = None;
        for action in actions {
            if aborted.is_none() {
                aborted = self.aborted(id).map(Abort::name);
            }
            if aborted.is_some() {
                steps.push(StepResult { status: StepStatus::Skipped, error: None, elapsed_us: 0 });
                continue;
            }
            let started = Instant::now();
            let result = match action {
                Action::Wait { ms } => self.wait(id, *ms).map_err(|why| {
                    aborted = Some(why.name());
                    self.abort_error(id, why)
                }),
                long if is_long(long) => match self.interruptible(id, || shared.backend.perform(long)) {
                    (Err(_), Some(why)) => {
                        aborted = Some(why.name());
                        Err(self.abort_error(id, why))
                    }
                    (result, _) => result.map_err(WireError::from),
                },
                other => shared.backend.perform(other).map_err(WireError::from),
            };
            let elapsed_us = started.elapsed().as_micros() as u64;
            match result {
                Ok(()) => {
                    completed += 1;
                    steps.push(StepResult { status: StepStatus::Ok, error: None, elapsed_us });
                }
                Err(error) => {
                    steps.push(StepResult { status: StepStatus::Error, error: Some(error), elapsed_us });
                    if stop_on_error && aborted.is_none() {
                        aborted = Some("error");
                    }
                }
            }
        }
        BatchReport { steps, completed, aborted: aborted.map(str::to_owned) }
    }

    fn subscribe(&mut self, request: Subscribe) -> std::result::Result<Reply, WireError> {
        let shared = self.shared.clone();
        let topics = request.topics.iter().fold(0u8, |bits, t| bits | topic_bit(*t));
        if topics == 0 {
            return Err(Error::InvalidArgument("subscribe needs at least one topic".into()).into());
        }
        if self.subscriptions >= shared.config.max_subscriptions {
            return Err(Error::InvalidArgument(format!(
                "this connection already has {} subscriptions, the daemon's limit",
                self.subscriptions
            ))
            .into());
        }
        if topics & TOPIC_FRAMES != 0 {
            if request.transport == Transport::Shm && !self.conn.shm.load(Ordering::Relaxed) {
                return Err(
                    Error::Unsupported("shared memory was not negotiated on this connection".into()).into()
                );
            }
            // Fail now, loudly, rather than deliver silence forever.
            shared.backend.screen.capture(&request.capture)?;
        }
        // Events reach this connection through its wake pipe.
        self.conn.wake_fd().map_err(Error::from)?;
        let interval = match request.interval_ms {
            0 => shared.config.default_event_interval,
            ms => Duration::from_millis(u64::from(ms)),
        };
        let sub = Arc::new(Sub {
            id: shared.next_sub_id.fetch_add(1, Ordering::Relaxed) + 1,
            conn: self.conn.clone(),
            topics,
            interval: interval.max(shared.config.min_event_interval).max(Duration::from_millis(1)),
            capture: request.capture,
            transport: request.transport,
            seq: AtomicU64::new(0),
            // Activated by `handle` once the `subscribed` answer is queued for writing, so that
            // no event can overtake the answer that tells the client its subscription id.
            active: AtomicBool::new(false),
            state: Mutex::new(SubState {
                next_due: Instant::now(),
                last_frame: None,
                front: None,
                // The baseline is taken now, before the answer, so "launched" and "terminated"
                // mean "since the subscribe answer" rather than "since the watcher first got
                // round to this subscription".
                apps: if topics & TOPIC_APPS != 0 { shared.backend.apps.running_apps().ok() } else { None },
            }),
        });
        let id = sub.id;
        lock(&shared.subs).push(sub.clone());
        self.subscriptions += 1;
        self.activate.push(sub);
        Ok(Reply::Subscribed { subscription: id })
    }

    fn recognize(
        &mut self,
        source: OcrSource,
        blob: Option<Arc<[u8]>>,
    ) -> std::result::Result<Reply, WireError> {
        let shared = &self.shared;
        let frame = match source {
            OcrSource::Capture(options) => shared.backend.screen.capture(&options)?,
            OcrSource::FrameId(id) => lock(&shared.frames)
                .iter()
                .find(|(cached, _)| *cached == id)
                .map(|(_, frame)| frame.clone())
                .ok_or_else(|| {
                    WireError::new(code::FRAME_EXPIRED, format!("frame {id} is no longer cached"))
                })?,
            OcrSource::Inline(info) => {
                let data = blob.ok_or_else(|| {
                    WireError::from(&Error::InvalidArgument("inline frame without a blob".into()))
                })?;
                frame_from_parts(&info, data)?
            }
        };
        Ok(Reply::Text(shared.backend.recognize_text(&frame)?))
    }

    /// `act_and_observe`: actions under the input lock, then a wait without it, then a capture.
    fn act_and_observe(&mut self, id: u64, step: ActAndObserve) -> Outcome {
        let shared = self.shared.clone();
        let backend = &shared.backend;

        // What "changed" is measured against must be read before acting.
        let baseline = match &step.until {
            Some(Condition::FrameChanged { capture }) => {
                Baseline::Frame(fingerprint(&backend.screen.capture(capture)?))
            }
            Some(Condition::FocusChanged) => {
                Baseline::Front(backend.apps.frontmost_app().ok().map(|a| a.pid))
            }
            _ => Baseline::None,
        };
        let batch = if step.actions.is_empty() {
            BatchReport { steps: Vec::new(), completed: 0, aborted: None }
        } else {
            if shared.kill.load(Ordering::SeqCst) {
                return Err(shared.blocked_by_kill_switch());
            }
            let _input = lock(&shared.input);
            self.batch(id, &step.actions, step.stop_on_error)
        };
        let gave_up = match batch.aborted.as_deref() {
            None => None,
            Some("error") => Some(false),
            Some(_) => Some(true),
        };
        if gave_up == Some(true) {
            // Cancelled, kill switch or shutdown: report the batch and nothing else.
            return Ok((Reply::Observation(Observation { batch, wait: None, frame: None }), None));
        }
        let mut last: Option<(CaptureOptions, Frame)> = None;
        let wait = match (&step.until, gave_up) {
            (Some(condition), None) => Some(self.wait_for(id, condition, &step, baseline, &mut last)?),
            _ => None,
        };
        let mut blob = None;
        let frame = match step.capture {
            Some(options) => {
                let frame = match last {
                    Some((o, frame)) if o == options => frame,
                    _ => backend.screen.capture(&options)?,
                };
                let (info, pixels) = shared.deliver(&frame, step.transport, &self.conn)?;
                blob = pixels;
                Some(info)
            }
            None => None,
        };
        Ok((Reply::Observation(Observation { batch, wait, frame }), blob))
    }

    /// Poll `condition` until it holds, the deadline passes, or the request is aborted.
    fn wait_for(
        &mut self,
        id: u64,
        condition: &Condition,
        step: &ActAndObserve,
        baseline: Baseline,
        last: &mut Option<(CaptureOptions, Frame)>,
    ) -> std::result::Result<WaitOutcome, WireError> {
        let shared = self.shared.clone();
        let backend = &shared.backend;
        let started = Instant::now();
        let timeout =
            Duration::from_millis(u64::from(if step.timeout_ms == 0 { 5000 } else { step.timeout_ms }));
        let poll = Duration::from_millis(u64::from(if step.poll_ms == 0 { 10 } else { step.poll_ms }));
        let deadline = started + timeout;
        let mut checks = 0u32;
        let mut stable_since: Option<(u64, Instant)> = None;
        let met = loop {
            checks += 1;
            let met = match condition {
                Condition::Delay { ms } => {
                    let left = Duration::from_millis(u64::from(*ms)).saturating_sub(started.elapsed());
                    if left.is_zero() {
                        true
                    } else {
                        match self.wait(id, left.min(timeout).as_millis() as u32) {
                            Ok(()) => started.elapsed() >= Duration::from_millis(u64::from(*ms)),
                            Err(why) => return Err(self.abort_error(id, why)),
                        }
                    }
                }
                Condition::FrameChanged { capture } => {
                    let frame = backend.screen.capture(capture)?;
                    let changed = !matches!(baseline, Baseline::Frame(f) if f == fingerprint(&frame));
                    *last = Some((*capture, frame));
                    changed
                }
                Condition::FrameStable { quiet_ms, capture } => {
                    let frame = backend.screen.capture(capture)?;
                    let print = fingerprint(&frame);
                    *last = Some((*capture, frame));
                    let now = Instant::now();
                    match stable_since {
                        Some((p, since)) if p == print => {
                            now.duration_since(since) >= Duration::from_millis(u64::from(*quiet_ms))
                        }
                        _ => {
                            stable_since = Some((print, now));
                            *quiet_ms == 0
                        }
                    }
                }
                Condition::FocusChanged => {
                    let now = backend.apps.frontmost_app().ok().map(|a| a.pid);
                    !matches!(baseline, Baseline::Front(before) if before == now)
                }
            };
            if met {
                break true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break false;
            }
            if let Err(why) = self.wait(id, poll.min(left).as_millis().max(1) as u32) {
                return Err(self.abort_error(id, why));
            }
        };
        Ok(WaitOutcome { met, waited_us: started.elapsed().as_micros() as u64, checks })
    }

    fn dispatch(&mut self, id: u64, call: Call, blob: Option<Arc<[u8]>>) -> Outcome {
        let shared = self.shared.clone();
        let backend = &shared.backend;
        if let Call::ActAndObserve(step) = call {
            return self.act_and_observe(id, step);
        }
        let _input = if call.is_mutating() {
            // Releasing held keys is the safe direction, so the kill switch does not block it.
            if shared.kill.load(Ordering::SeqCst) && !matches!(call, Call::ReleaseAll) {
                return Err(shared.blocked_by_kill_switch());
            }
            // A lone wait touches nothing, so it need not keep other clients' input out.
            let idle = matches!(call, Call::Perform { action: Action::Wait { .. } });
            (!idle).then(|| lock(&shared.input))
        } else {
            None
        };
        let done = |r: Result<()>| r.map(|()| Reply::Unit);
        let reply = match call {
            Call::Ping => Reply::Pong { time_us: now_us() },
            Call::Version => Reply::Version(VersionInfo {
                server: "cu-daemon".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                protocol: self.protocol,
                capabilities: self.conn.capabilities.get().cloned().unwrap_or_default(),
                methods: Call::METHODS.iter().map(|m| m.to_string()).collect(),
                pid: std::process::id(),
            }),
            Call::Stats => {
                let mut stats = shared.stats();
                let granted = self.conn.capabilities.get();
                if granted.is_some_and(|c| c.iter().any(|c| c == capability::EVENT_DROPS)) {
                    stats.events_dropped = Some(shared.events_dropped());
                }
                Reply::Stats(stats)
            }
            Call::Subscribe(request) => self.subscribe(request)?,
            Call::Unsubscribe { subscription } => {
                if shared.drop_subscriptions(&self.conn, Some(subscription)) == 0 {
                    return Err(Error::NotFound(format!("subscription {subscription}")).into());
                }
                self.subscriptions = self.subscriptions.saturating_sub(1);
                Reply::Unit
            }
            Call::SetKillSwitch { engaged, reason } => {
                if !engaged && !shared.config.allow_client_kill_release {
                    return Err(
                        Error::Blocked("only the daemon's host may release the kill switch".into()).into()
                    );
                }
                shared.set_kill_switch(engaged, reason);
                Reply::Unit
            }
            Call::Shutdown => {
                if !shared.config.allow_client_shutdown || !self.conn.stream.is_unix() {
                    return Err(Error::Blocked("this daemon does not accept shutdown requests".into()).into());
                }
                Reply::Unit
            }

            Call::Displays => Reply::Displays(backend.screen.displays()?),
            Call::Capture { options, transport } => {
                let frame = backend.screen.capture(&options)?;
                let (info, blob) = shared.deliver(&frame, transport, &self.conn)?;
                return Ok((Reply::Frame(info), blob));
            }

            Call::CursorPosition => Reply::Point(backend.input.cursor_position()?),
            Call::MouseMove { to } => done(backend.input.mouse_move(to))?,
            Call::MouseDown { at, button, click_count, modifiers } => {
                done(backend.input.mouse_down(at, button, click_count, modifiers))?
            }
            Call::MouseUp { at, button, click_count, modifiers } => {
                done(backend.input.mouse_up(at, button, click_count, modifiers))?
            }
            Call::MouseDragTo { to, button } => done(backend.input.mouse_drag_to(to, button))?,
            Call::Scroll { at, dx, dy } => done(backend.input.scroll(at, dx, dy))?,
            Call::KeyDown { key, modifiers } => done(backend.input.key_down(key, modifiers))?,
            Call::KeyUp { key, modifiers } => done(backend.input.key_up(key, modifiers))?,
            Call::TypeText { text } => done(backend.input.type_text(&text))?,
            Call::Click { at, button, count, modifiers } => {
                done(backend.input.click(at, button, count, modifiers))?
            }
            Call::KeyChord { chord } => done(backend.input.key_chord(chord))?,
            Call::Drag { path, button, duration_ms } => {
                let duration = Duration::from_millis(u64::from(duration_ms));
                let result = if duration_ms > 0 {
                    match self.interruptible(id, || backend.input.drag(&path, button, duration)) {
                        (Err(_), Some(why)) => return Err(self.abort_error(id, why)),
                        (result, _) => result,
                    }
                } else {
                    backend.input.drag(&path, button, duration)
                };
                done(result)?
            }
            Call::Perform { action: Action::Wait { ms } } => {
                self.wait(id, ms).map_err(|why| self.abort_error(id, why))?;
                Reply::Unit
            }
            Call::Perform { action } if is_long(&action) => {
                match self.interruptible(id, || backend.perform(&action)) {
                    (Err(_), Some(why)) => return Err(self.abort_error(id, why)),
                    (result, _) => done(result)?,
                }
            }
            Call::Perform { action } => done(backend.perform(&action))?,
            Call::Batch { actions, stop_on_error } => Reply::Batch(self.batch(id, &actions, stop_on_error)),
            Call::ReleaseAll => done(backend.input.release_all())?,

            Call::IsTrusted => Reply::Bool(backend.accessibility.is_trusted()),
            Call::Tree { options } => {
                let mut tree = backend.accessibility.tree(&options)?;
                crate::tree::bound_tree(&mut tree);
                Reply::Tree(tree)
            }
            Call::ElementAt { point } => wire_element(backend.accessibility.element_at(point)?),
            Call::FocusedElement => wire_element(backend.accessibility.focused_element()?),
            Call::Element { id } => wire_element(backend.accessibility.element(&id)?),
            Call::PerformAction { id, action } => done(backend.accessibility.perform_action(&id, &action))?,
            Call::SetValue { id, value } => done(backend.accessibility.set_value(&id, &value))?,
            Call::Focus { id } => done(backend.accessibility.focus(&id))?,
            Call::ElementPid { id } => Reply::MaybePid(backend.accessibility.element_pid(&id)?),

            Call::RunningApps => Reply::Apps(backend.apps.running_apps()?),
            Call::FrontmostApp => Reply::App(backend.apps.frontmost_app()?),
            Call::Windows => Reply::Windows(backend.apps.windows()?),
            Call::Launch { app } => Reply::Pid(backend.apps.launch(&app)?),
            Call::Activate { pid } => done(backend.apps.activate(pid))?,
            Call::Quit { pid } => done(backend.apps.quit(pid))?,
            Call::FocusWindow { id } => done(backend.apps.focus_window(id))?,
            Call::Open { target } => done(backend.apps.open(&target))?,
            Call::Hide { pid } => done(backend.apps.hide(pid))?,
            Call::Unhide { pid } => done(backend.apps.unhide(pid))?,

            Call::Recognize { source } => self.recognize(source, blob)?,
            Call::ScreenPermission => Reply::MaybeBool(backend.screen.has_permission()),
            Call::Permissions => Reply::Permissions(crate::proto::Permissions {
                screen_recording: backend.screen.has_permission(),
                accessibility: backend.accessibility.is_trusted(),
            }),
            Call::ActAndObserve(_) => unreachable!("handled above"),
        };
        Ok((reply, None))
    }
}

/// Reads from a stream until a fixed instant: each read waits only for the time left, and
/// once it is gone every read fails with `TimedOut`.
struct Deadline<'a> {
    stream: &'a Stream,
    deadline: Instant,
}

impl<'a> Deadline<'a> {
    fn after(stream: &'a Stream, timeout: Duration) -> Self {
        Deadline { stream, deadline: Instant::now() + timeout }
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        (&mut &*self.stream).read(buf)
    }
}

/// An element reply, cut to what both encodings carry (see [`crate::tree`]).
fn wire_element(mut element: cu_core::Element) -> Reply {
    crate::tree::bound_lone(&mut element);
    Reply::Element(element)
}

/// What an `act_and_observe` condition compares against.
#[derive(Clone, Copy)]
enum Baseline {
    None,
    Frame(u64),
    Front(Option<cu_core::Pid>),
}

/// A content fingerprint of a frame: dimensions plus a fast hash of every pixel row. Hashing
/// 16 MB takes about a millisecond, small next to the capture itself.
pub(super) fn fingerprint(frame: &Frame) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut lanes = [K ^ u64::from(frame.width), K ^ u64::from(frame.height), K, K.rotate_left(17)];
    for y in 0..frame.height {
        let row = frame.row(y);
        let (chunks, rest) = row.as_chunks::<32>();
        for chunk in chunks {
            for (lane, word) in lanes.iter_mut().zip(chunk.as_chunks::<8>().0.iter()) {
                let w = u64::from_le_bytes([
                    word[0], word[1], word[2], word[3], word[4], word[5], word[6], word[7],
                ]);
                *lane = (*lane ^ w).wrapping_mul(K).rotate_left(29);
            }
        }
        for (i, &b) in rest.iter().enumerate() {
            lanes[i % 4] = (lanes[i % 4] ^ u64::from(b)).wrapping_mul(K);
        }
    }
    lanes.iter().fold(0u64, |acc, &l| (acc ^ l).wrapping_mul(K).rotate_left(23))
}
