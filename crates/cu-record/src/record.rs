//! [`RecordingBackend`]: a transparent [`Backend`] wrapper that records every call.
//!
//! The hot path only timestamps the call, clones its arguments and result (frames are
//! reference-counted, so this is cheap), and pushes a message onto a bounded channel. Hashing,
//! deduplication, encoding, serialization, and I/O all happen on a background writer thread.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cu_core::{
    Accessibility, Action, AppControl, AppInfo, Backend, CaptureOptions, DisplayInfo, Element, ElementId,
    Frame, InputDriver, Key, KeyChord, Modifiers, MouseButton, Pid, Point, ScreenCapture, TextRecognizer,
    TextRegion, Tree, TreeOptions, WindowId, WindowInfo,
};

use crate::codec::{FrameEncoder, QoiEncoder};
use crate::delta::DeltaOptions;
use crate::error::{RecordError, Result};
use crate::event::{
    Call, CallRecord, ContextSnapshot, ErrorInfo, EventKind, FrameObservation, FrameReason, Header, Outcome,
    Ret,
};
use crate::redact::{Redaction, Redactor};
use crate::store::Sink;
use crate::trajectory::Trajectory;
use crate::writer::{frame_ref, tree_ref, TrajectoryWriter, WriteStats, WriterOptions};

/// How much of each accessibility tree to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TreeCapture {
    /// Store every distinct tree (deduplicated by hash).
    #[default]
    Full,
    /// Record only the hash and node count, enough to detect UI changes.
    HashOnly,
    /// Record only the node count (no hashing or cloning cost beyond the count).
    Off,
}

/// What to do when the writer thread falls behind and the channel is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overflow {
    /// Drop frame pixels (calls and annotations are always kept) and note the count in a
    /// [`EventKind::Dropped`] event. Keeps the hot path non-blocking.
    #[default]
    DropFrames,
    /// Block the caller until there is room. Lossless.
    Block,
}

/// Recording configuration. `RecordOptions::default()` records every call and every captured
/// frame, plus full trees, without taking extra screenshots.
#[derive(Clone)]
pub struct RecordOptions {
    /// Store the pixels of frames returned by `capture` calls.
    pub capture_frames: bool,
    /// Take and store a screenshot right before each action.
    pub frames_before_actions: bool,
    /// Take and store a screenshot right after each action (after `after_action_delay`).
    pub frames_after_actions: bool,
    /// Pause before the after-action screenshot so the UI can react. Runs on the caller's thread.
    pub after_action_delay: Duration,
    /// Capture options for before/after screenshots. A non-zero `max_age_ms` lets backends with
    /// a frame cache answer without a fresh capture.
    pub bracket_capture: CaptureOptions,
    /// Sampling limit: frames closer together than this are not stored (and before/after
    /// screenshots are not taken). Calls are still recorded.
    pub min_frame_interval: Duration,
    /// Stop storing frame pixels after this many frames.
    pub max_stored_frames: Option<u64>,
    /// How much of each accessibility tree to keep. Secure fields are recognised from the trees
    /// and element results that pass through the recorder, so with [`TreeCapture::Off`] only
    /// element results can mark a field as secure.
    pub trees: TreeCapture,
    /// Record observation calls (capture, tree, windows...). When false only actions are
    /// recorded, plus any before/after frames.
    pub record_queries: bool,
    /// Write a context snapshot (frontmost app, windows, cursor, displays) at the start.
    pub context_at_start: bool,
    /// Bounded channel capacity between the hot path and the writer thread, in messages.
    pub channel_capacity: usize,
    pub overflow: Overflow,
    pub encoder: Arc<dyn FrameEncoder>,
    /// Title stored in the header.
    pub title: Option<String>,
    /// Free-form header metadata.
    pub meta: serde_json::Map<String, serde_json::Value>,
    /// What to keep out of the recording. The default stores typed text and set values as
    /// salted hashes and never stores secure-field values; see [`Redaction`]. Recordings that
    /// must be re-executable (scripts, synthetic fixtures) want [`Redaction::keep_text`].
    pub redaction: Redaction,
    /// Store frames as deltas against the previous stored frame (on by default; `None` stores
    /// every frame whole, readable by format-1.0 readers).
    pub delta: Option<DeltaOptions>,
    /// Worker threads for frame encoding, behind the writer thread. 0 encodes on the writer
    /// thread itself. The default is a small pool: up to 3 threads, never more than half the
    /// machine.
    pub encode_threads: usize,
    /// How many bytes of frame pixels may wait for the writer before [`overflow`](Self::overflow)
    /// applies (frames are dropped, or the caller blocks). The channel capacity counts messages;
    /// this is what keeps a slow disk or encoder from queueing gigabytes of screenshots. A
    /// single frame larger than the budget is still accepted when nothing else is waiting.
    pub max_queued_frame_bytes: u64,
}

fn default_encode_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 3))
}

impl Default for RecordOptions {
    fn default() -> Self {
        RecordOptions {
            capture_frames: true,
            frames_before_actions: false,
            frames_after_actions: false,
            after_action_delay: Duration::ZERO,
            bracket_capture: CaptureOptions::default(),
            min_frame_interval: Duration::ZERO,
            max_stored_frames: None,
            trees: TreeCapture::Full,
            record_queries: true,
            context_at_start: true,
            channel_capacity: 4096,
            overflow: Overflow::DropFrames,
            encoder: Arc::new(QoiEncoder),
            title: None,
            meta: serde_json::Map::new(),
            redaction: Redaction::default(),
            delta: Some(DeltaOptions::default()),
            encode_threads: default_encode_threads(),
            max_queued_frame_bytes: 512 << 20,
        }
    }
}

impl std::fmt::Debug for RecordOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordOptions")
            .field("capture_frames", &self.capture_frames)
            .field("frames_before_actions", &self.frames_before_actions)
            .field("frames_after_actions", &self.frames_after_actions)
            .field("min_frame_interval", &self.min_frame_interval)
            .field("max_stored_frames", &self.max_stored_frames)
            .field("trees", &self.trees)
            .field("overflow", &self.overflow)
            .field("encoder", &self.encoder.name())
            .field("redaction", &self.redaction)
            .field("delta", &self.delta)
            .field("encode_threads", &self.encode_threads)
            .finish_non_exhaustive()
    }
}

/// What [`Recorder::finish`] returns.
#[derive(Debug)]
pub struct RecordSummary {
    pub stats: WriteStats,
    pub duration: Duration,
    /// The trajectory, for [`Sink::Memory`].
    pub trajectory: Option<Trajectory>,
}

enum PRet {
    Plain(Ret),
    Frame(Frame, bool),
    Tree(Tree),
}

enum PCall {
    Ready(Call),
    Recognize(Frame, bool),
}

enum Msg {
    Call { t_us: u64, id: u64, call: PCall, dur_us: u64, result: std::result::Result<PRet, ErrorInfo> },
    Frame { t_us: u64, frame: Frame, store: bool, reason: FrameReason, call: Option<u64> },
    Event { t_us: u64, kind: EventKind },
    Flush(SyncSender<std::result::Result<(), String>>),
    Finish(u64),
}

impl Msg {
    /// The same message with frame pixels removed, for when the channel is full.
    fn without_frames(self) -> Option<Msg> {
        match self {
            Msg::Call { t_us, id, call, dur_us, result } => {
                let call = match call {
                    PCall::Recognize(f, _) => {
                        PCall::Ready(Call::Recognize { frame: frame_ref(&f, None, false) })
                    }
                    c => c,
                };
                let result = result.map(|r| match r {
                    PRet::Frame(f, _) => PRet::Plain(Ret::Frame(frame_ref(&f, None, false))),
                    r => r,
                });
                Some(Msg::Call { t_us, id, call, dur_us, result })
            }
            Msg::Frame { .. } => None,
            other => Some(other),
        }
    }

    fn carries_frame(&self) -> bool {
        self.frame_bytes() > 0
    }

    /// Bytes of pixel data this message keeps alive while it waits in the channel.
    fn frame_bytes(&self) -> u64 {
        let size = |f: &Frame| (f.data.len() as u64).max(1);
        match self {
            Msg::Frame { frame, .. } => size(frame),
            Msg::Call { call, result, .. } => {
                let c = if let PCall::Recognize(f, _) = call { size(f) } else { 0 };
                let r = if let Ok(PRet::Frame(f, _)) = result { size(f) } else { 0 };
                c.max(r)
            }
            _ => 0,
        }
    }
}

type WorkerResult = Result<(WriteStats, Option<Trajectory>)>;

struct Shared {
    tx: SyncSender<Msg>,
    start: Instant,
    opts: RecordOptions,
    next_call: AtomicU64,
    next_step: AtomicU64,
    dropped: Arc<AtomicU64>,
    /// Frame bytes sent to the writer and not yet handled by it.
    queued_bytes: Arc<AtomicU64>,
    /// Set when the writer thread has exited, however it exited.
    writer_done: Arc<AtomicBool>,
    /// t_us of the last stored frame + 1 (0 = none yet).
    last_frame_us: AtomicU64,
    frames_taken: AtomicU64,
    closed: AtomicBool,
    worker: Mutex<Option<JoinHandle<WorkerResult>>>,
    error: Arc<Mutex<Option<String>>>,
    inner: Backend,
}

impl Shared {
    #[inline]
    fn now_us(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }

    #[inline]
    fn active(&self) -> bool {
        !self.closed.load(Ordering::Relaxed)
    }

    fn send(&self, mut msg: Msg) {
        if !self.active() {
            return;
        }
        let mut bytes = msg.frame_bytes();
        if bytes > 0 {
            let budget = self.opts.max_queued_frame_bytes;
            let over = |q: u64| q > 0 && q.saturating_add(bytes) > budget;
            if over(self.queued_bytes.load(Ordering::Relaxed)) {
                match self.opts.overflow {
                    Overflow::DropFrames => {
                        self.dropped.fetch_add(1, Ordering::Relaxed);
                        match msg.without_frames() {
                            Some(m) => msg = m,
                            None => return,
                        }
                        bytes = 0;
                    }
                    Overflow::Block => {
                        while over(self.queued_bytes.load(Ordering::Relaxed))
                            && !self.writer_done.load(Ordering::Relaxed)
                        {
                            std::thread::sleep(Duration::from_micros(200));
                        }
                    }
                }
            }
            self.queued_bytes.fetch_add(bytes, Ordering::Relaxed);
        }
        match self.opts.overflow {
            Overflow::Block => {
                let _ = self.tx.send(msg);
            }
            Overflow::DropFrames => match self.tx.try_send(msg) {
                Ok(()) => {}
                Err(TrySendError::Full(msg)) => {
                    if msg.carries_frame() {
                        self.dropped.fetch_add(1, Ordering::Relaxed);
                        self.queued_bytes.fetch_sub(bytes, Ordering::Relaxed);
                    }
                    if let Some(m) = msg.without_frames() {
                        let _ = self.tx.send(m);
                    }
                }
                Err(TrySendError::Disconnected(_)) => {}
            },
        }
    }

    /// Sampling decision for storing one more frame at `now`; reserves the slot when allowed.
    fn frame_allowed(&self, now: u64) -> bool {
        if let Some(max) = self.opts.max_stored_frames {
            if self.frames_taken.load(Ordering::Relaxed) >= max {
                return false;
            }
        }
        let interval = self.opts.min_frame_interval.as_micros() as u64;
        if interval > 0 {
            let last = self.last_frame_us.load(Ordering::Relaxed);
            if last != 0 && now + 1 < last + interval {
                return false;
            }
            if self
                .last_frame_us
                .compare_exchange(last, now + 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
            {
                return false;
            }
        }
        self.frames_taken.fetch_add(1, Ordering::Relaxed);
        true
    }

    fn push_event(&self, kind: EventKind) {
        self.send(Msg::Event { t_us: self.now_us(), kind });
    }

    fn context(&self) -> ContextSnapshot {
        let b = &self.inner;
        ContextSnapshot {
            frontmost: b.apps.frontmost_app().ok(),
            windows: b.apps.windows().ok(),
            cursor: b.input.cursor_position().ok(),
            displays: b.screen.displays().ok(),
        }
    }
}

impl Drop for Shared {
    /// The last handle (recorder or recording backend) is gone without `finish`: write the end
    /// marker and wait for the writer, so nothing recorded is lost when the process exits right
    /// after. This also runs when a panic unwinds through the owner.
    fn drop(&mut self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            let _ = self.tx.send(Msg::Finish(self.now_us()));
        }
        let worker = self.worker.get_mut().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = worker {
            // If the last handle was owned by something living on the writer thread itself (an
            // encoder or redaction callback that captured the backend), it cannot wait for itself.
            if handle.thread().id() != std::thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

/// Control handle for a recording: annotations, flushing, and finishing. Cheap to clone.
#[derive(Clone)]
pub struct Recorder {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recorder").field("active", &self.shared.active()).finish_non_exhaustive()
    }
}

impl Recorder {
    /// Time since the recording started.
    pub fn elapsed(&self) -> Duration {
        self.shared.start.elapsed()
    }

    /// Whether the recorder is still accepting events.
    pub fn is_active(&self) -> bool {
        self.shared.active()
    }

    /// Frames dropped under backpressure and not yet reported in a `dropped` event.
    pub fn pending_dropped_frames(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// Record a free-form note.
    pub fn note(&self, text: impl Into<String>) {
        self.shared.push_event(EventKind::Note { text: text.into(), tag: None });
    }

    /// Record a note with a tag (e.g. `"plan"`, `"observation"`) for later filtering.
    pub fn note_tagged(&self, tag: impl Into<String>, text: impl Into<String>) {
        self.shared.push_event(EventKind::Note { text: text.into(), tag: Some(tag.into()) });
    }

    /// Record the agent's reasoning for its next action(s).
    pub fn reasoning(&self, text: impl Into<String>) {
        self.shared.push_event(EventKind::Reasoning { text: text.into() });
    }

    /// Mark the start of a step and return its number (0, 1, 2...).
    pub fn step_begin(&self, label: Option<&str>) -> u64 {
        let step = self.shared.next_step.fetch_add(1, Ordering::Relaxed);
        self.shared.push_event(EventKind::StepBegin { step, label: label.map(str::to_string) });
        step
    }

    /// Mark the end of `step`, optionally with its outcome and a closing note.
    pub fn step_end(&self, step: u64, success: Option<bool>, note: Option<&str>) {
        self.shared.push_event(EventKind::StepEnd { step, success, note: note.map(str::to_string) });
    }

    /// Record an error that happened outside a backend call.
    pub fn error(&self, source: impl Into<String>, error: &cu_core::Error) {
        self.shared.push_event(EventKind::Error { source: source.into(), error: ErrorInfo::from(error) });
    }

    /// Record the current app/window context, queried directly from the wrapped backend
    /// (these reads are not recorded as calls).
    pub fn snapshot_context(&self) {
        let ctx = self.shared.context();
        self.shared.push_event(EventKind::Context(ctx));
    }

    /// Add a frame observation (stored regardless of sampling limits).
    pub fn frame(&self, frame: &Frame) {
        let t_us = self.shared.now_us();
        self.shared.send(Msg::Frame {
            t_us,
            frame: frame.clone(),
            store: true,
            reason: FrameReason::Manual,
            call: None,
        });
    }

    /// Wait until everything sent so far is written and flushed to the OS.
    pub fn flush(&self) -> Result<()> {
        if !self.shared.active() {
            return Err(RecordError::Closed);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.shared.tx.send(Msg::Flush(tx)).map_err(|_| RecordError::Closed)?;
        rx.recv().map_err(|_| RecordError::Closed)?.map_err(|e| RecordError::Io(std::io::Error::other(e)))
    }

    /// Write the end marker, flush, and stop the writer thread. Later calls through the
    /// recording backend still work but are no longer recorded. Fails if the writer hit an I/O
    /// error at any point (the trajectory on disk is then incomplete but readable).
    pub fn finish(self) -> Result<RecordSummary> {
        let duration = self.shared.start.elapsed();
        if self.shared.closed.swap(true, Ordering::SeqCst) {
            return Err(RecordError::Closed);
        }
        let _ = self.shared.tx.send(Msg::Finish(duration.as_micros() as u64));
        let handle = self.shared.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        let (stats, trajectory) = handle
            .ok_or(RecordError::Closed)?
            .join()
            .map_err(|_| RecordError::Io(std::io::Error::other("recorder thread panicked")))??;
        if let Some(e) = self.shared.error.lock().unwrap_or_else(|e| e.into_inner()).take() {
            return Err(RecordError::Io(std::io::Error::other(e)));
        }
        Ok(RecordSummary { stats, duration, trajectory })
    }
}

fn writer_loop(
    mut w: TrajectoryWriter,
    rx: Receiver<Msg>,
    trees: TreeCapture,
    dropped: Arc<AtomicU64>,
    error: Arc<Mutex<Option<String>>>,
    mut redactor: Redactor,
    queued_bytes: Arc<AtomicU64>,
    writer_done: Arc<AtomicBool>,
) -> WorkerResult {
    /// Marks the writer as gone on every exit path, including a panic, so producers blocked
    /// on the frame budget wake up.
    struct Done(Arc<AtomicBool>);
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let _done = Done(writer_done);
    let mut failed = false;
    let mut last_t = 0u64;
    let fail = |e: RecordError, failed: &mut bool| {
        if !*failed {
            *error.lock().unwrap_or_else(|p| p.into_inner()) = Some(e.to_string());
            *failed = true;
        }
    };
    loop {
        // Caught up with the producers: push everything written so far to the OS before
        // sleeping, so a crash or abort (the release profile aborts on panic) loses at most
        // what is still in flight, not a buffer's worth of history.
        let msg = match rx.try_recv() {
            Ok(msg) => msg,
            Err(mpsc::TryRecvError::Disconnected) => break,
            Err(mpsc::TryRecvError::Empty) => {
                if !failed {
                    if let Err(e) = w.flush() {
                        fail(e, &mut failed);
                    }
                }
                match rx.recv() {
                    Ok(msg) => msg,
                    Err(_) => break,
                }
            }
        };
        if let Msg::Finish(t) = msg {
            last_t = t;
            break;
        }
        if let Msg::Flush(reply) = msg {
            let r = if failed {
                Err(error.lock().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or_default())
            } else {
                w.flush().map_err(|e| e.to_string())
            };
            let _ = reply.send(r);
            continue;
        }
        let bytes = msg.frame_bytes();
        // When failed, keep draining so producers never block on a dead writer.
        if !failed {
            if let Err(e) = handle(&mut w, msg, trees, &dropped, &mut last_t, &mut redactor) {
                fail(e, &mut failed);
            }
        }
        queued_bytes.fetch_sub(bytes, Ordering::Relaxed);
    }
    let n = dropped.swap(0, Ordering::Relaxed);
    if n > 0 && !failed {
        let _ = w.push(last_t, EventKind::Dropped { frames: n });
    }
    let stats = w.stats().clone();
    let traj = w.finish(last_t)?;
    Ok((stats, traj))
}

fn handle(
    w: &mut TrajectoryWriter,
    msg: Msg,
    trees: TreeCapture,
    dropped: &AtomicU64,
    last_t: &mut u64,
    redactor: &mut Redactor,
) -> Result<()> {
    let n = dropped.swap(0, Ordering::Relaxed);
    if n > 0 {
        w.push(*last_t, EventKind::Dropped { frames: n })?;
    }
    match msg {
        Msg::Call { t_us, id, call, dur_us, result } => {
            *last_t = (*last_t).max(t_us.saturating_add(dur_us));
            // Redaction sees the stream in call order: arguments first, then the result.
            let mut recognized = None;
            let call = match call {
                PCall::Ready(mut c) => {
                    redactor.call(&mut c);
                    c
                }
                PCall::Recognize(f, store) => {
                    let stored = redactor.frame(&f);
                    let frame = w.add_frame(stored.as_ref().unwrap_or(&f), store)?;
                    recognized = Some(f);
                    Call::Recognize { frame }
                }
            };
            let result = match result {
                Err(e) => Outcome::Err(e),
                Ok(PRet::Plain(Ret::Element(mut e))) => {
                    redactor.element(&mut e);
                    Outcome::Ok(Ret::Element(e))
                }
                Ok(PRet::Plain(Ret::Text(mut regions))) => {
                    if let Some(f) = &recognized {
                        redactor.text_regions(f, &mut regions);
                    }
                    Outcome::Ok(Ret::Text(regions))
                }
                Ok(PRet::Plain(r)) => Outcome::Ok(r),
                Ok(PRet::Frame(f, store)) => {
                    let stored = redactor.frame(&f);
                    Outcome::Ok(Ret::Frame(w.add_frame(stored.as_ref().unwrap_or(&f), store)?))
                }
                Ok(PRet::Tree(mut t)) => {
                    crate::depth::bound_tree(&mut t);
                    redactor.tree(&mut t);
                    Outcome::Ok(Ret::Tree(w.add_tree(&t, trees == TreeCapture::Full)?))
                }
            };
            w.push(t_us, EventKind::Call(CallRecord { id, call, dur_us, result }))?;
        }
        Msg::Frame { t_us, frame, store, reason, call } => {
            *last_t = (*last_t).max(t_us);
            let stored = redactor.frame(&frame);
            let frame = w.add_frame(stored.as_ref().unwrap_or(&frame), store)?;
            w.push(t_us, EventKind::Frame(FrameObservation { frame, reason, call }))?;
        }
        Msg::Event { t_us, kind } => {
            *last_t = (*last_t).max(t_us);
            w.push(t_us, kind)?;
        }
        Msg::Flush(_) | Msg::Finish(_) => {}
    }
    Ok(())
}

/// A [`Backend`] wrapper that records every trait call into a trajectory.
///
/// ```
/// use cu_core::{mock::MockComputer, Action, Point};
/// use cu_record::{RecordingBackend, RecordOptions, Sink};
///
/// let mock = MockComputer::new();
/// let (backend, recorder) =
///     RecordingBackend::wrap(mock.backend(), Sink::Memory, RecordOptions::default()).unwrap();
/// recorder.step_begin(Some("click OK"));
/// backend.screenshot().unwrap();
/// backend.perform(&Action::click(Point::new(340.0, 415.0))).unwrap();
/// let traj = recorder.finish().unwrap().trajectory.unwrap();
/// assert_eq!(traj.summary().actions, 1);
/// ```
pub struct RecordingBackend {
    inner: Backend,
    shared: Arc<Shared>,
}

impl RecordingBackend {
    /// Start recording `inner` into `sink`. Returns the recording [`Backend`] to use in place of
    /// `inner`, and the [`Recorder`] control handle.
    pub fn wrap(inner: Backend, sink: Sink, opts: RecordOptions) -> Result<(Backend, Recorder)> {
        let mut header = Header::new(opts.encoder.name());
        header.title = opts.title.clone();
        header.meta = opts.meta.clone();
        let redactor = Redactor::new(opts.redaction.clone());
        if !opts.redaction.is_noop() {
            redactor.describe(&mut header);
        }
        let writer = TrajectoryWriter::with_options(
            &sink,
            header,
            WriterOptions {
                encoder: opts.encoder.clone(),
                delta: opts.delta,
                encode_threads: opts.encode_threads,
            },
        )?;
        let (tx, rx) = mpsc::sync_channel(opts.channel_capacity.max(1));
        let dropped = Arc::new(AtomicU64::new(0));
        let queued_bytes = Arc::new(AtomicU64::new(0));
        let writer_done = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None));
        let trees = opts.trees;
        let worker = {
            let (dropped, error) = (dropped.clone(), error.clone());
            let (queued, done) = (queued_bytes.clone(), writer_done.clone());
            std::thread::Builder::new()
                .name("cu-record-writer".into())
                // Room to serialize a tree of MAX_TREE_DEPTH levels (serde recurses per level).
                .stack_size(8 << 20)
                .spawn(move || writer_loop(writer, rx, trees, dropped, error, redactor, queued, done))?
        };
        let shared = Arc::new(Shared {
            tx,
            start: Instant::now(),
            next_call: AtomicU64::new(0),
            next_step: AtomicU64::new(0),
            dropped,
            queued_bytes,
            writer_done,
            last_frame_us: AtomicU64::new(0),
            frames_taken: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            worker: Mutex::new(Some(worker)),
            error,
            inner: inner.clone(),
            opts,
        });
        let recorder = Recorder { shared: shared.clone() };
        if shared.opts.context_at_start {
            recorder.snapshot_context();
        }
        let me = Arc::new(RecordingBackend { inner: inner.clone(), shared });
        let backend = Backend {
            screen: me.clone(),
            input: me.clone(),
            accessibility: me.clone(),
            apps: me.clone(),
            ocr: inner.ocr.as_ref().map(|_| me as Arc<dyn TextRecognizer>),
        };
        Ok((backend, recorder))
    }

    #[inline]
    fn begin(&self) -> (u64, u64, Instant) {
        (self.shared.next_call.fetch_add(1, Ordering::Relaxed), self.shared.now_us(), Instant::now())
    }

    fn send_call(
        &self,
        id: u64,
        t_us: u64,
        t0: Instant,
        call: PCall,
        result: std::result::Result<PRet, ErrorInfo>,
    ) {
        let dur_us = t0.elapsed().as_micros() as u64;
        self.shared.send(Msg::Call { t_us, id, call, dur_us, result });
    }

    /// Record an observation call.
    #[inline]
    fn observe<T>(
        &self,
        call: impl FnOnce() -> PCall,
        f: impl FnOnce() -> cu_core::Result<T>,
        ret: impl FnOnce(&T) -> PRet,
    ) -> cu_core::Result<T> {
        if !self.shared.opts.record_queries || !self.shared.active() {
            return f();
        }
        let (id, t_us, t0) = self.begin();
        let r = f();
        let result = match &r {
            Ok(v) => Ok(ret(v)),
            Err(e) => Err(ErrorInfo::from(e)),
        };
        self.send_call(id, t_us, t0, call(), result);
        r
    }

    /// Record an action call, with optional before/after frames.
    #[inline]
    fn act<T>(
        &self,
        call: Call,
        f: impl FnOnce() -> cu_core::Result<T>,
        ret: impl FnOnce(&T) -> Ret,
    ) -> cu_core::Result<T> {
        if !self.shared.active() {
            return f();
        }
        let opts = &self.shared.opts;
        let id = self.shared.next_call.fetch_add(1, Ordering::Relaxed);
        if opts.frames_before_actions {
            self.bracket(FrameReason::Before, id);
        }
        let t_us = self.shared.now_us();
        let t0 = Instant::now();
        let r = f();
        let result = match &r {
            Ok(v) => Ok(PRet::Plain(ret(v))),
            Err(e) => Err(ErrorInfo::from(e)),
        };
        self.send_call(id, t_us, t0, PCall::Ready(call), result);
        if opts.frames_after_actions {
            if !opts.after_action_delay.is_zero() {
                std::thread::sleep(opts.after_action_delay);
            }
            self.bracket(FrameReason::After, id);
        }
        r
    }

    fn bracket(&self, reason: FrameReason, call: u64) {
        let now = self.shared.now_us();
        if !self.shared.frame_allowed(now) {
            return;
        }
        match self.inner.screen.capture(&self.shared.opts.bracket_capture) {
            Ok(frame) => {
                let t_us = self.shared.now_us();
                self.shared.send(Msg::Frame { t_us, frame, store: true, reason, call: Some(call) });
            }
            Err(e) => self.shared.push_event(EventKind::Error {
                source: format!(
                    "recorder.{}_frame",
                    if reason == FrameReason::Before { "before" } else { "after" }
                ),
                error: ErrorInfo::from(&e),
            }),
        }
    }
}

fn unit(_: &()) -> Ret {
    Ret::Unit
}

impl ScreenCapture for RecordingBackend {
    fn displays(&self) -> cu_core::Result<Vec<DisplayInfo>> {
        self.observe(
            || PCall::Ready(Call::Displays),
            || self.inner.screen.displays(),
            |v| PRet::Plain(Ret::Displays(v.clone())),
        )
    }

    fn capture(&self, options: &CaptureOptions) -> cu_core::Result<Frame> {
        self.observe(
            || PCall::Ready(Call::Capture { options: *options }),
            || self.inner.screen.capture(options),
            |f| {
                let store =
                    self.shared.opts.capture_frames && self.shared.frame_allowed(self.shared.now_us());
                PRet::Frame(f.clone(), store)
            },
        )
    }

    /// Forwarded, not recorded: a permission probe changes nothing and the replay side
    /// answers it from the recorded captures.
    fn has_permission(&self) -> Option<bool> {
        self.inner.screen.has_permission()
    }
}

impl InputDriver for RecordingBackend {
    fn cursor_position(&self) -> cu_core::Result<Point> {
        self.observe(
            || PCall::Ready(Call::CursorPosition),
            || self.inner.input.cursor_position(),
            |p| PRet::Plain(Ret::Point(*p)),
        )
    }

    fn mouse_move(&self, to: Point) -> cu_core::Result<()> {
        self.act(Call::MouseMove { to }, || self.inner.input.mouse_move(to), unit)
    }

    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> cu_core::Result<()> {
        self.act(
            Call::MouseDown { at, button, click_count, modifiers },
            || self.inner.input.mouse_down(at, button, click_count, modifiers),
            unit,
        )
    }

    fn mouse_up(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> cu_core::Result<()> {
        self.act(
            Call::MouseUp { at, button, click_count, modifiers },
            || self.inner.input.mouse_up(at, button, click_count, modifiers),
            unit,
        )
    }

    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> cu_core::Result<()> {
        self.act(Call::MouseDragTo { to, button }, || self.inner.input.mouse_drag_to(to, button), unit)
    }

    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> cu_core::Result<()> {
        self.act(Call::Scroll { at, dx, dy }, || self.inner.input.scroll(at, dx, dy), unit)
    }

    fn key_down(&self, key: Key, modifiers: Modifiers) -> cu_core::Result<()> {
        self.act(Call::KeyDown { key, modifiers }, || self.inner.input.key_down(key, modifiers), unit)
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> cu_core::Result<()> {
        self.act(Call::KeyUp { key, modifiers }, || self.inner.input.key_up(key, modifiers), unit)
    }

    fn type_text(&self, text: &str) -> cu_core::Result<()> {
        self.act(Call::TypeText { text: text.to_string() }, || self.inner.input.type_text(text), unit)
    }

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> cu_core::Result<()> {
        self.act(
            Call::Click { at, button, count, modifiers },
            || self.inner.input.click(at, button, count, modifiers),
            unit,
        )
    }

    fn key_chord(&self, chord: KeyChord) -> cu_core::Result<()> {
        self.act(Call::KeyChord { chord }, || self.inner.input.key_chord(chord), unit)
    }

    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> cu_core::Result<()> {
        self.act(
            Call::Drag { path: path.to_vec(), button, duration_ms: duration.as_millis() as u64 },
            || self.inner.input.drag(path, button, duration),
            unit,
        )
    }

    fn perform(&self, action: &Action) -> cu_core::Result<()> {
        self.act(Call::Perform { action: action.clone() }, || self.inner.input.perform(action), unit)
    }

    /// Always forwarded, even after the recorder has finished: this is the kill-switch path.
    fn release_all(&self) -> cu_core::Result<()> {
        self.act(Call::ReleaseAll, || self.inner.input.release_all(), unit)
    }
}

impl Accessibility for RecordingBackend {
    fn is_trusted(&self) -> bool {
        let r: cu_core::Result<bool> = self.observe(
            || PCall::Ready(Call::IsTrusted),
            || Ok(self.inner.accessibility.is_trusted()),
            |b| PRet::Plain(Ret::Bool(*b)),
        );
        r.unwrap_or(false)
    }

    fn tree(&self, options: &TreeOptions) -> cu_core::Result<Tree> {
        self.observe(
            || PCall::Ready(Call::Tree { options: *options }),
            || self.inner.accessibility.tree(options),
            |t| match self.shared.opts.trees {
                TreeCapture::Off => PRet::Plain(Ret::Tree(tree_ref(t, None, false))),
                // A tree deeper than is stored is copied only as deep as it is stored, which
                // also keeps the derived (recursive) Clone away from hostile depths.
                _ if crate::depth::depth_of(&t.root) > crate::MAX_TREE_DEPTH => {
                    PRet::Tree(crate::depth::bounded_copy(t))
                }
                _ => PRet::Tree(t.clone()),
            },
        )
    }

    fn element_at(&self, point: Point) -> cu_core::Result<Element> {
        self.observe(
            || PCall::Ready(Call::ElementAt { point }),
            || self.inner.accessibility.element_at(point),
            |e| PRet::Plain(Ret::Element(e.clone())),
        )
    }

    fn focused_element(&self) -> cu_core::Result<Element> {
        self.observe(
            || PCall::Ready(Call::FocusedElement),
            || self.inner.accessibility.focused_element(),
            |e| PRet::Plain(Ret::Element(e.clone())),
        )
    }

    fn element(&self, id: &ElementId) -> cu_core::Result<Element> {
        self.observe(
            || PCall::Ready(Call::Element { id: id.clone() }),
            || self.inner.accessibility.element(id),
            |e| PRet::Plain(Ret::Element(e.clone())),
        )
    }

    fn perform_action(&self, id: &ElementId, action: &str) -> cu_core::Result<()> {
        self.act(
            Call::PerformAction { id: id.clone(), action: action.to_string() },
            || self.inner.accessibility.perform_action(id, action),
            unit,
        )
    }

    fn set_value(&self, id: &ElementId, value: &str) -> cu_core::Result<()> {
        self.act(
            Call::SetValue { id: id.clone(), value: value.to_string() },
            || self.inner.accessibility.set_value(id, value),
            unit,
        )
    }

    fn focus(&self, id: &ElementId) -> cu_core::Result<()> {
        self.act(Call::Focus { id: id.clone() }, || self.inner.accessibility.focus(id), unit)
    }

    fn element_pid(&self, id: &ElementId) -> cu_core::Result<Option<Pid>> {
        self.observe(
            || PCall::Ready(Call::ElementPid { id: id.clone() }),
            || self.inner.accessibility.element_pid(id),
            |p| PRet::Plain(Ret::MaybePid(*p)),
        )
    }
}

impl AppControl for RecordingBackend {
    fn running_apps(&self) -> cu_core::Result<Vec<AppInfo>> {
        self.observe(
            || PCall::Ready(Call::RunningApps),
            || self.inner.apps.running_apps(),
            |v| PRet::Plain(Ret::Apps(v.clone())),
        )
    }

    fn frontmost_app(&self) -> cu_core::Result<AppInfo> {
        self.observe(
            || PCall::Ready(Call::FrontmostApp),
            || self.inner.apps.frontmost_app(),
            |a| PRet::Plain(Ret::App(a.clone())),
        )
    }

    fn windows(&self) -> cu_core::Result<Vec<WindowInfo>> {
        self.observe(
            || PCall::Ready(Call::Windows),
            || self.inner.apps.windows(),
            |v| PRet::Plain(Ret::Windows(v.clone())),
        )
    }

    fn launch(&self, app: &str) -> cu_core::Result<Pid> {
        self.act(Call::Launch { app: app.to_string() }, || self.inner.apps.launch(app), |p| Ret::Pid(*p))
    }

    fn activate(&self, pid: Pid) -> cu_core::Result<()> {
        self.act(Call::Activate { pid }, || self.inner.apps.activate(pid), unit)
    }

    fn quit(&self, pid: Pid) -> cu_core::Result<()> {
        self.act(Call::Quit { pid }, || self.inner.apps.quit(pid), unit)
    }

    fn focus_window(&self, id: WindowId) -> cu_core::Result<()> {
        self.act(Call::FocusWindow { id }, || self.inner.apps.focus_window(id), unit)
    }

    fn open(&self, target: &str) -> cu_core::Result<()> {
        self.act(Call::Open { target: target.to_string() }, || self.inner.apps.open(target), unit)
    }

    fn hide(&self, pid: Pid) -> cu_core::Result<()> {
        self.act(Call::Hide { pid }, || self.inner.apps.hide(pid), unit)
    }

    fn unhide(&self, pid: Pid) -> cu_core::Result<()> {
        self.act(Call::Unhide { pid }, || self.inner.apps.unhide(pid), unit)
    }
}

impl TextRecognizer for RecordingBackend {
    fn recognize(&self, frame: &Frame) -> cu_core::Result<Vec<TextRegion>> {
        let ocr = self
            .inner
            .ocr
            .as_ref()
            .ok_or_else(|| cu_core::Error::Unsupported("no text recognizer configured".into()))?;
        self.observe(
            || PCall::Recognize(frame.clone(), self.shared.frame_allowed(self.shared.now_us())),
            || ocr.recognize(frame),
            |v| PRet::Plain(Ret::Text(v.clone())),
        )
    }
}
