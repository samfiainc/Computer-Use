//! Platform-independent capture routing: which request is served from a cached stream frame,
//! which waits for a fresh one, which is cropped, and which needs a one-shot.
//!
//! Everything that touches the operating system sits behind [`Platform`], so this logic is
//! exercised by unit tests against a fake.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
use cu_core::{
    CaptureOptions, CaptureTarget, DisplayInfo, Error, Frame, PixelFormat, Rect, Result, WindowId,
};

use crate::change::{ChangeHub, ChangeSignal, ChangeSubscription, Event, FrameChange, FrameSource, Pin};
use crate::config::{CaptureConfig, CopyMode};
use crate::layout::PixelRect;
use crate::slot::{FrameMeta, FrameSlot, FrameView, PixelSource};
use crate::stats::{bump, CaptureStats, Counters};
use crate::{layout, pixels};

/// How long a display list (and a fast-path entry built from it) is trusted before re-querying.
const TOPOLOGY_TTL: Duration = Duration::from_secs(1);
/// Pause between attempts to start a stream after one failed; doubles with every further
/// failure up to [`STREAM_RETRY_BACKOFF_MAX`].
const STREAM_RETRY_BACKOFF: Duration = Duration::from_secs(1);
const STREAM_RETRY_BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Shortest wait for a new stream's first frame before serving the capture another way (see
/// [`first_frame_wait`]). Measured on macOS 26: the first frame arrives 5–8 ms after the start
/// completes; a one-shot costs about 50 ms, so waiting much longer than this only loses time. A
/// stream that stays silent is kept: it becomes usable as soon as it does deliver.
const FIRST_FRAME_WAIT_MIN: Duration = Duration::from_millis(100);
/// A stream silent since its start for this many [`CaptureConfig::timeout`]s is retired.
const STALLED_START_TIMEOUTS: u32 = 4;
/// Delivery latency assumed for a stream that has not delivered a sample yet.
const DEFAULT_DELIVERY_LATENCY: Duration = Duration::from_millis(10);
/// Bounds on the slack added to the quiet window for delivery latency (see
/// [`StreamShared::quiet_deadline`]).
const LATENCY_SLACK_MIN: Duration = Duration::from_millis(3);
const LATENCY_SLACK_MAX: Duration = Duration::from_millis(25);
/// Fresh waits a stream may time out, without ever having confirmed an unchanged screen, before
/// the engine stops expecting such confirmations from it and only waits two frame intervals.
const SILENT_WAITS_TOLERATED: u32 = 2;
/// One-shot results (and region crops) remembered for reuse.
const SHOT_CACHE_CAPACITY: usize = 8;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The operating-system side of capturing.
pub(crate) trait Platform: Send + Sync + 'static {
    /// Owns a running stream; dropping it stops the stream.
    type Stream: Send + Sync;

    /// `Ok` when capturing is allowed. Must not prompt the user.
    fn ensure_permission(&self) -> Result<()>;

    /// A counter that changes when the display configuration changes (best effort).
    fn display_generation(&self) -> u64;

    fn displays(&self) -> Result<Vec<DisplayInfo>>;

    /// The display list changed; drop anything cached about the old one.
    fn displays_changed(&self);

    /// Call `listener` (from any thread, for as long as it is alive) as soon as the platform
    /// learns that the display layout changed. Platforms that cannot tell do nothing; the
    /// engine also re-reads the display list on a timer.
    fn on_reconfiguration(&self, _listener: Weak<dyn Fn() + Send + Sync>) {}

    /// Time between two refreshes of a display, when the platform can tell. Bounds how soon a
    /// stream that has been silent delivers a change.
    fn refresh_interval(&self, _display: u32) -> Option<Duration> {
        None
    }

    /// Start delivering frames of `shared.key.source` through `shared` at `shared.key`'s size,
    /// and return once the stream is running (not necessarily once a frame has arrived).
    fn start_stream(&self, shared: &Arc<StreamShared>, config: &CaptureConfig) -> Result<Self::Stream>;

    /// Capture `display` once at `size` pixels.
    fn display_shot(
        &self,
        display: &DisplayInfo,
        size: (u32, u32),
        show_cursor: bool,
        config: &CaptureConfig,
        sequence: u64,
    ) -> Result<Frame>;

    /// Current bounds of a window in global points, or `None` if it does not exist.
    fn window_bounds(&self, window: u32) -> Option<Rect>;

    /// Pixels per point the window is rendered at, when the platform can tell.
    fn window_scale(&self, window: u32, config: &CaptureConfig) -> Option<f64>;

    /// Capture one window on its own at `size` pixels; the frame covers `bounds`.
    fn window_shot(
        &self,
        window: u32,
        bounds: Rect,
        size: (u32, u32),
        show_cursor: bool,
        config: &CaptureConfig,
        sequence: u64,
    ) -> Result<Frame>;
}

// ---------------------------------------------------------------------------------------------
// Streams
// ---------------------------------------------------------------------------------------------

/// Nanoseconds since a process-wide reference instant, so access times of different streams
/// are comparable.
fn since_epoch(at: Instant) -> u64 {
    at.saturating_duration_since(epoch()).as_nanos() as u64
}

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// How long to wait for a new stream's first frame: a few frame intervals, at least
/// [`FIRST_FRAME_WAIT_MIN`], never more than the configured timeout.
fn first_frame_wait(config: &CaptureConfig) -> Duration {
    (config.frame_interval() * 6).max(FIRST_FRAME_WAIT_MIN).min(config.timeout)
}

const STATE_RUNNING: u8 = 1;
const STATE_STOPPED: u8 = 2;
const STATE_FAILED: u8 = 3;

/// What identifies a stream: one display or window at one output size with or without the
/// cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct StreamKey {
    pub source: FrameSource,
    pub width: u32,
    pub height: u32,
    pub show_cursor: bool,
}

/// State shared between a stream's producer (the platform callback) and the engine.
pub(crate) struct StreamShared {
    pub key: StreamKey,
    /// Bounds of the display or window in global points when the stream was started.
    pub bounds: Rect,
    /// Pixels per point of the display or window when the stream was started.
    pub scale: f64,
    pub slot: FrameSlot,
    /// Byte order frames must be published in.
    pub format: PixelFormat,
    /// Whether the producer should copy every frame or park it (see [`CopyMode`]).
    pub copy_mode: CopyMode,
    pub frame_interval: Duration,
    pub counters: Arc<Counters>,
    hub: Arc<ChangeHub>,
    /// Change watchers keeping this stream from idling out.
    pins: AtomicUsize,
    /// Whether the producer ever confirmed an unchanged screen.
    idle_seen: AtomicBool,
    /// Nanoseconds since [`epoch`] at which the latest sample (frame or idle) arrived; 0 = none.
    last_sample: AtomicU64,
    /// Smoothed time from a sample being shown on screen to it arriving here, in nanoseconds
    /// plus one; 0 = no sample yet.
    delivery_latency: AtomicU64,
    /// The latest sample said the screen shows what the slot holds (complete, started or idle),
    /// rather than that capture is blank, suspended or stopped.
    current: AtomicBool,
    /// Display refresh interval in nanoseconds; 0 = unknown (a window, or the platform cannot
    /// tell).
    refresh: AtomicU64,
    /// When the stream was asked to start.
    started_at: Instant,
    /// Fresh waits that timed out since the last confirmation.
    silent_waits: AtomicU32,
    idle_stop: Option<Duration>,
    state: AtomicU8,
    /// Nanoseconds since [`epoch`] of the last capture served from this stream.
    last_access: AtomicU64,
    error: Mutex<Option<String>>,
}

impl StreamShared {
    /// A stream's shared state with nobody listening for its changes.
    #[cfg(test)]
    pub fn new(
        key: StreamKey,
        bounds: Rect,
        scale: f64,
        config: &CaptureConfig,
        counters: Arc<Counters>,
        sequence: Arc<AtomicU64>,
    ) -> Self {
        Self::with_hub(key, bounds, scale, config, counters, sequence, Arc::default())
    }

    fn with_hub(
        key: StreamKey,
        bounds: Rect,
        scale: f64,
        config: &CaptureConfig,
        counters: Arc<Counters>,
        sequence: Arc<AtomicU64>,
        hub: Arc<ChangeHub>,
    ) -> Self {
        Self {
            key,
            bounds,
            scale,
            slot: FrameSlot::with_counters(sequence, counters.on_demand_copies.clone()),
            format: config.pixel_format,
            copy_mode: config.copy_mode,
            frame_interval: config.frame_interval(),
            counters,
            hub,
            pins: AtomicUsize::new(0),
            idle_seen: AtomicBool::new(false),
            last_sample: AtomicU64::new(0),
            delivery_latency: AtomicU64::new(0),
            current: AtomicBool::new(false),
            refresh: AtomicU64::new(0),
            started_at: Instant::now(),
            silent_waits: AtomicU32::new(0),
            idle_stop: config.idle_stop,
            state: AtomicU8::new(STATE_RUNNING),
            last_access: AtomicU64::new(since_epoch(Instant::now())),
            error: Mutex::new(None),
        }
    }

    /// The change hub, for tests that subscribe without an engine.
    #[cfg(all(test, target_os = "macos"))]
    pub fn hub_for_tests(&self) -> &Arc<ChangeHub> {
        &self.hub
    }

    /// Whether this stream was started for `display` as it is laid out now.
    pub fn matches(&self, display: &DisplayInfo) -> bool {
        self.key.source == FrameSource::Display(display.id)
            && display.bounds == self.bounds
            && display.scale == self.scale
    }

    // -- producer side -------------------------------------------------------------------------

    /// Whether anybody wants to know which parts of a frame changed. Producers skip extracting
    /// dirty rectangles when not.
    #[inline]
    pub fn wants_dirty(&self) -> bool {
        self.hub.is_watched()
    }

    /// Producer hook: a frame with new pixels arrived; copy it in now. `dirty` are the changed
    /// rectangles in frame pixels, when known. Returns the frame's sequence number.
    pub fn publish(&self, meta: FrameMeta, dirty: Option<&[PixelRect]>, fill: impl FnOnce(&mut [u8])) -> u64 {
        let sequence = self.slot.publish(meta, fill);
        self.published(&meta, sequence, dirty);
        sequence
    }

    /// Producer hook: a frame with new pixels arrived; keep `source` and copy only on demand.
    pub fn publish_lazy(
        &self,
        meta: FrameMeta,
        dirty: Option<&[PixelRect]>,
        source: Box<dyn PixelSource>,
    ) -> u64 {
        let sequence = self.slot.publish_lazy(meta, source);
        self.published(&meta, sequence, dirty);
        sequence
    }

    fn published(&self, meta: &FrameMeta, sequence: u64, dirty: Option<&[PixelRect]>) {
        bump(&self.counters.frames_received);
        if !self.hub.is_watched() || meta.width == 0 || meta.height == 0 {
            return;
        }
        let (sx, sy) =
            (meta.bounds.width / f64::from(meta.width), meta.bounds.height / f64::from(meta.height));
        let to_points = |r: &PixelRect| {
            Rect::new(
                meta.bounds.x + f64::from(r.x) * sx,
                meta.bounds.y + f64::from(r.y) * sy,
                f64::from(r.width) * sx,
                f64::from(r.height) * sy,
            )
        };
        let change = FrameChange {
            source: self.key.source,
            sequence,
            displayed_at: meta.displayed_at,
            bounds: meta.bounds,
            dirty: dirty.map(|rects| rects.iter().map(to_points).collect()),
        };
        self.hub.emit(&Event::Changed(&change));
    }

    /// Producer hook: the screen was unchanged at `at`; the held frame is still current.
    pub fn confirm_idle(&self, at: Instant) {
        bump(&self.counters.idle_frames);
        if !self.idle_seen.swap(true, Ordering::Relaxed) {
            self.silent_waits.store(0, Ordering::Relaxed);
        }
        self.slot.confirm(at);
    }

    /// Producer hook, called for every sample before [`publish`](Self::publish) or
    /// [`confirm_idle`](Self::confirm_idle): when it arrived, when it was shown, and whether it
    /// vouches for the screen (`false` for blank, suspended or stopped samples, after which the
    /// held frame is no longer known to be what is on screen).
    pub fn note_sample(&self, arrival: Instant, displayed_at: Instant, current: bool) {
        self.last_sample.store(since_epoch(arrival).max(1), Ordering::Relaxed);
        let latency =
            u64::try_from(arrival.saturating_duration_since(displayed_at).as_nanos()).unwrap_or(u64::MAX / 2);
        let smoothed = match self.delivery_latency.load(Ordering::Relaxed) {
            0 => latency,
            old => ((old - 1) * 7 + latency) / 8,
        };
        self.delivery_latency.store(smoothed.saturating_add(1), Ordering::Relaxed);
        self.current.store(current, Ordering::Release);
    }

    /// Whether the stream has been running for longer than `limit` without delivering a single
    /// sample: its start never really completed.
    fn stalled(&self, now: Instant, limit: Duration) -> bool {
        self.is_running()
            && self.last_sample.load(Ordering::Relaxed) == 0
            && now.saturating_duration_since(self.started_at) > limit
    }

    /// Record the refresh interval of the display this stream captures.
    pub fn set_refresh_interval(&self, interval: Option<Duration>) {
        let nanos = interval.map_or(0, |i| u64::try_from(i.as_nanos()).unwrap_or(0));
        self.refresh.store(nanos, Ordering::Relaxed);
    }

    // -- consumer side -------------------------------------------------------------------------

    /// When a fresh capture called at `called` may take this stream's silence as proof that
    /// the screen has not changed since its latest sample; `None` while that cannot be trusted
    /// (no sample yet, or the latest one reported blank / suspended / stopped capture).
    ///
    /// A change shown at or before `called` is captured at the next display refresh, but no
    /// sooner than one frame interval after the previous sample (`minimumFrameInterval`), and
    /// arrives here after the delivery latency. So once
    /// `max(called + refresh, last sample + frame interval) + latency slack` has passed with
    /// nothing newer, the held frame was still current at `called`. Measured on macOS 26 with
    /// a 60 fps cap: samples of a changing screen arrive 17 ms apart (p90 19 ms, max 28 ms),
    /// delivery latency is 1–5 ms, and a static screen sends nothing at all, which is why
    /// waiting for an explicit idle sample cost 100 ms plus a one-shot.
    fn quiet_deadline(&self, called: Instant) -> Option<Instant> {
        if !self.current.load(Ordering::Acquire) {
            return None;
        }
        let last = match self.last_sample.load(Ordering::Relaxed) {
            0 => return None,
            nanos => epoch() + Duration::from_nanos(nanos),
        };
        let refresh = match self.refresh.load(Ordering::Relaxed) {
            0 => self.frame_interval,
            nanos => Duration::from_nanos(nanos).min(self.frame_interval),
        };
        let latency = match self.delivery_latency.load(Ordering::Relaxed) {
            0 => DEFAULT_DELIVERY_LATENCY,
            nanos => Duration::from_nanos(nanos - 1),
        };
        let slack = (latency * 2).clamp(LATENCY_SLACK_MIN, LATENCY_SLACK_MAX);
        let earliest = (called + refresh).max(last + self.frame_interval);
        Some(earliest + slack)
    }

    /// How long a fresh capture should wait for this stream to vouch for its frame.
    ///
    /// Normally the configured wait. A stream that has never confirmed an unchanged screen and
    /// keeps letting waits time out evidently only speaks when pixels change, so waiting longer
    /// than it takes a changed frame to arrive is wasted time.
    fn fresh_wait(&self, configured: Duration) -> Duration {
        let silent = !self.idle_seen.load(Ordering::Relaxed)
            && self.silent_waits.load(Ordering::Relaxed) >= SILENT_WAITS_TOLERATED;
        if silent {
            configured.min(self.frame_interval * 2 + Duration::from_millis(2))
        } else {
            configured
        }
    }

    fn pin(self: &Arc<Self>) -> Pin {
        self.pins.fetch_add(1, Ordering::SeqCst);
        let shared = self.clone();
        Pin::new(move || {
            shared.pins.fetch_sub(1, Ordering::SeqCst);
            // The idle clock starts when the last watcher leaves.
            shared.touch(Instant::now());
        })
    }

    #[inline]
    pub fn is_running(&self) -> bool {
        self.state.load(Ordering::Acquire) == STATE_RUNNING
    }

    /// Note that a capture was just served, keeping the stream from idling out.
    #[inline]
    pub fn touch(&self, now: Instant) {
        self.last_access.store(since_epoch(now), Ordering::Relaxed);
    }

    fn last_access(&self) -> u64 {
        self.last_access.load(Ordering::Relaxed)
    }

    fn idle_for(&self, now: Instant) -> Duration {
        Duration::from_nanos(since_epoch(now).saturating_sub(self.last_access()))
    }

    /// Whether nobody has read from or watched the stream for longer than the idle limit.
    pub fn idle_expired(&self, now: Instant) -> bool {
        self.pins.load(Ordering::SeqCst) == 0
            && self.idle_stop.is_some_and(|limit| self.idle_for(now) > limit)
    }

    /// The reason the stream stopped, if it failed.
    pub fn error(&self) -> Option<String> {
        lock(&self.error).clone()
    }

    /// Leave the running state. Returns false if something else already ended the stream.
    fn finish(&self, state: u8) -> bool {
        let ended =
            self.state.compare_exchange(STATE_RUNNING, state, Ordering::AcqRel, Ordering::Acquire).is_ok();
        if ended {
            self.slot.clear();
            self.slot.notify();
            self.hub.emit(&Event::Stopped(self.key.source));
        }
        ended
    }

    /// Producer hook, called after each sample: true exactly once, when nobody has read from
    /// the stream for longer than the idle limit and the producer should now stop it.
    pub fn should_idle_stop(&self, now: Instant) -> bool {
        let stop = self.idle_expired(now) && self.finish(STATE_STOPPED);
        if stop {
            bump(&self.counters.streams_stopped);
        }
        stop
    }

    /// Owner hook: mark the stream stopped. True if the caller should stop the platform stream
    /// (false when it already ended by itself).
    pub fn stop(&self) -> bool {
        let stop = self.finish(STATE_STOPPED);
        if stop {
            bump(&self.counters.streams_stopped);
        }
        stop
    }

    /// Producer hook: the platform reported that the stream died.
    pub fn fail(&self, reason: String) {
        *lock(&self.error) = Some(reason);
        if self.finish(STATE_FAILED) {
            bump(&self.counters.stream_errors);
        }
    }
}

/// A started stream: the shared state plus the platform object keeping it running.
struct ActiveStream<P: Platform> {
    shared: Arc<StreamShared>,
    /// Dropped (stopping the stream) when the last reference to this entry goes away.
    _handle: P::Stream,
}

/// The last display request served from a stream, so an identical request can skip everything
/// but the slot read.
struct FastEntry<P: Platform> {
    target: CaptureTarget,
    max_dimension: Option<u32>,
    show_cursor: bool,
    stream: Arc<ActiveStream<P>>,
    /// When the display layout behind this entry was last verified, and its generation.
    validated: Instant,
    generation: u64,
}

/// The running streams, shared with the housekeeping thread and the reconfiguration listener.
struct Streams<P: Platform> {
    list: Mutex<Vec<Arc<ActiveStream<P>>>>,
    fast: ArcSwapOption<FastEntry<P>>,
    reaper_running: AtomicBool,
}

impl<P: Platform> Streams<P> {
    /// Drop every stream `keep` rejects, and the fast-path entry if it points at one of them.
    fn retain(&self, list: &mut Vec<Arc<ActiveStream<P>>>, keep: impl Fn(&StreamShared) -> bool) {
        let before = list.len();
        list.retain(|s| keep(&s.shared));
        let orphaned = self.fast.load().as_deref().is_some_and(|entry| !keep(&entry.stream.shared));
        if orphaned || list.len() != before {
            // The entry may be the last reference keeping a dropped stream running.
            self.fast.store(None);
        }
    }

    /// Stop streams that ended or that nobody has used for their idle limit. Returns how many
    /// are left.
    fn reap(&self, now: Instant) -> usize {
        let mut list = lock(&self.list);
        self.retain(&mut list, |shared| shared.is_running() && !shared.idle_expired(now));
        list.len()
    }

    /// Idle-stop streams even when the platform stops calling back (a stream only checks its own
    /// idle limit when a sample arrives). One sleeping thread per capturer, alive only while
    /// streams are.
    fn ensure_reaper(self: &Arc<Self>, idle_stop: Option<Duration>) {
        let Some(limit) = idle_stop else {
            return;
        };
        if self.reaper_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let period = (limit / 4).clamp(Duration::from_millis(5), Duration::from_secs(2));
        let weak = Arc::downgrade(self);
        let spawned = std::thread::Builder::new().name("cu-capture-idle".into()).spawn(move || loop {
            std::thread::sleep(period);
            let Some(streams) = weak.upgrade() else {
                return;
            };
            if streams.reap(Instant::now()) == 0 {
                streams.reaper_running.store(false, Ordering::SeqCst);
                // A stream may have started between the count and the flag reset.
                if lock(&streams.list).is_empty() || streams.reaper_running.swap(true, Ordering::SeqCst) {
                    return;
                }
            }
        });
        if spawned.is_err() {
            self.reaper_running.store(false, Ordering::SeqCst);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------------------------

/// The display list as of `checked`.
struct Topology {
    displays: Vec<DisplayInfo>,
    checked: Instant,
    generation: u64,
}

impl Topology {
    fn resolve(&self, target: CaptureTarget) -> Result<&DisplayInfo> {
        match target {
            CaptureTarget::Display(id) => self
                .displays
                .iter()
                .find(|d| d.id == id)
                .ok_or_else(|| Error::NotFound(format!("display {}", id.0))),
            _ => self
                .displays
                .iter()
                .find(|d| d.is_main)
                .or(self.displays.first())
                .ok_or_else(|| Error::NotFound("no active display".into())),
        }
    }
}

/// A one-shot result, or a region derived from stream frames, kept for reuse.
struct Shot {
    target: CaptureTarget,
    max_dimension: Option<u32>,
    show_cursor: bool,
    taken: Instant,
    /// Sequence numbers of the frames a composited region was assembled from.
    sources: Vec<u64>,
    frame: Frame,
}

impl Shot {
    fn is_for(&self, target: CaptureTarget, options: &CaptureOptions) -> bool {
        self.target == target
            && self.max_dimension == options.max_dimension
            && self.show_cursor == options.show_cursor
    }
}

/// Stream start failures in a row and when the last one happened.
#[derive(Default)]
struct StartFailures {
    count: u32,
    last: Option<Instant>,
}

impl StartFailures {
    fn backing_off(&self) -> bool {
        let Some(last) = self.last else {
            return false;
        };
        let doublings = self.count.saturating_sub(1).min(16);
        let pause = STREAM_RETRY_BACKOFF.saturating_mul(1 << doublings).min(STREAM_RETRY_BACKOFF_MAX);
        last.elapsed() < pause
    }
}

pub(crate) struct Engine<P: Platform> {
    platform: Arc<P>,
    config: CaptureConfig,
    counters: Arc<Counters>,
    sequence: Arc<AtomicU64>,
    hub: Arc<ChangeHub>,
    topology: ArcSwapOption<Topology>,
    streams: Arc<Streams<P>>,
    /// Per display or window: one that cannot be streamed must not hold up the others.
    start_failures: Mutex<Vec<(FrameSource, StartFailures)>>,
    shots: Mutex<Vec<Shot>>,
    /// Kept alive here; the platform only holds it weakly.
    _reconfigured: Arc<dyn Fn() + Send + Sync>,
}

impl<P: Platform> Drop for Engine<P> {
    fn drop(&mut self) {
        // Stop streams now even if a helper thread momentarily holds the stream set.
        self.stop();
    }
}

impl<P: Platform> Engine<P> {
    pub fn new(platform: P, config: CaptureConfig) -> Self {
        let platform = Arc::new(platform);
        let streams = Arc::new(Streams {
            list: Mutex::new(Vec::new()),
            fast: ArcSwapOption::const_empty(),
            reaper_running: AtomicBool::new(false),
        });
        // Told about a display reconfiguration right away (where the platform can): stop
        // trusting the fast path and stop streams of displays that changed, without waiting for
        // the next capture. Runs on the platform's notification thread, so it never blocks.
        let reconfigured: Arc<dyn Fn() + Send + Sync> = {
            let (platform, streams) = (Arc::downgrade(&platform), Arc::downgrade(&streams));
            Arc::new(move || {
                let (Some(platform), Some(streams)) = (platform.upgrade(), streams.upgrade()) else {
                    return;
                };
                streams.fast.store(None);
                let (Ok(displays), Ok(mut list)) = (platform.displays(), streams.list.try_lock()) else {
                    return; // A capture is busy with the list; it will notice the new generation.
                };
                streams.retain(&mut list, |shared| displays.iter().any(|d| shared.matches(d)));
            })
        };
        platform.on_reconfiguration(Arc::downgrade(&reconfigured));
        Self {
            platform,
            config,
            counters: Arc::new(Counters::default()),
            sequence: Arc::new(AtomicU64::new(0)),
            hub: Arc::default(),
            topology: ArcSwapOption::const_empty(),
            streams,
            start_failures: Mutex::new(Vec::new()),
            shots: Mutex::new(Vec::new()),
            _reconfigured: reconfigured,
        }
    }

    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(self.refresh_topology(Instant::now())?.displays.clone())
    }

    pub fn stats(&self) -> CaptureStats {
        let active = lock(&self.streams.list).iter().filter(|s| s.shared.is_running()).count();
        self.counters.snapshot(active as u64)
    }

    pub fn stop(&self) {
        self.streams.fast.store(None);
        lock(&self.streams.list).clear();
        lock(&self.shots).clear();
    }

    pub fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        let called = Instant::now();
        if options.max_age_ms > 0 {
            if let Some(frame) = self.fast_path(options, called) {
                return Ok(frame);
            }
        }
        validate(options)?;
        self.platform.ensure_permission()?;
        match options.target {
            CaptureTarget::MainDisplay | CaptureTarget::Display(_) => self.capture_display(options, called),
            CaptureTarget::Region(region) => self.capture_region(options, region, called),
            CaptureTarget::Window(window) => self.capture_window(options, window, called),
        }
    }

    /// Like [`capture`](Self::capture), but lends the pixels to `visit` instead of returning an
    /// owned frame: a display served by an on-demand stream is read in place, without a copy.
    pub fn with_frame(&self, options: &CaptureOptions, visit: &mut dyn FnMut(FrameView<'_>)) -> Result<()> {
        let called = Instant::now();
        validate(options)?;
        self.platform.ensure_permission()?;
        if !matches!(options.target, CaptureTarget::MainDisplay | CaptureTarget::Display(_)) {
            let frame = self.capture(options)?;
            visit(FrameView::of(&frame));
            return Ok(());
        }
        let topology = self.topology(called)?;
        let display = topology.resolve(options.target)?;
        let (native_w, native_h) = layout::native_pixels(display);
        let size = layout::fit_within(native_w, native_h, options.max_dimension);
        let key = display_key(display, size, options);
        if let Some(stream) = self.ready_stream(key, display.bounds, display.scale, options, called)? {
            if stream.shared.slot.with_latest(&mut *visit).is_some() {
                bump(&self.counters.borrowed_views);
                return Ok(());
            }
        }
        let frame = self.display_shot(display, size, options, called)?;
        visit(FrameView::of(&frame));
        Ok(())
    }

    /// Serve a repeat of the last display request straight from its stream: a few atomic loads, a
    /// clock read and a reference-count bump.
    #[inline]
    fn fast_path(&self, options: &CaptureOptions, now: Instant) -> Option<Frame> {
        let guard = self.streams.fast.load();
        let entry = guard.as_deref()?;
        let shared = &entry.stream.shared;
        if entry.target != options.target
            || entry.max_dimension != options.max_dimension
            || entry.show_cursor != options.show_cursor
            || now.saturating_duration_since(entry.validated) > TOPOLOGY_TTL
            || entry.generation != self.platform.display_generation()
            || !shared.is_running()
        {
            return None;
        }
        let frame = shared.slot.latest()?;
        shared.touch(now);
        bump(&self.counters.cached_captures);
        Some(frame)
    }

    // -- change notification -------------------------------------------------------------------

    pub fn on_change(&self, callback: impl Fn(&FrameChange) + Send + Sync + 'static) -> ChangeSubscription {
        self.hub.subscribe(callback)
    }

    /// A signal for changes on every stream this engine runs; starts nothing.
    pub fn changes(&self) -> ChangeSignal {
        self.hub.signal(Vec::new(), None, None)
    }

    /// Start (or reuse) the stream(s) behind `options.target`, keep them running for as long as
    /// the returned signal lives, and report their changes through it.
    pub fn watch(&self, options: &CaptureOptions) -> Result<ChangeSignal> {
        let called = Instant::now();
        validate(options)?;
        self.platform.ensure_permission()?;
        if !self.config.streaming {
            return Err(Error::Unsupported("watching for changes needs CaptureConfig::streaming".into()));
        }
        let mut watched: Vec<Arc<StreamShared>> = Vec::new();
        let mut region = None;
        match options.target {
            CaptureTarget::MainDisplay | CaptureTarget::Display(_) => {
                let topology = self.topology(called)?;
                let display = topology.resolve(options.target)?;
                let (native_w, native_h) = layout::native_pixels(display);
                let size = layout::fit_within(native_w, native_h, options.max_dimension);
                let key = display_key(display, size, options);
                watched.push(self.stream_for(key, display.bounds, display.scale)?.shared.clone());
            }
            CaptureTarget::Region(wanted) => {
                let topology = self.topology(called)?;
                let parts = layout::displays_for_region(&topology.displays, wanted);
                if parts.is_empty() {
                    return Err(Error::NotFound(format!("region {wanted:?} is not on any display")));
                }
                for (index, _) in parts {
                    let display = &topology.displays[index];
                    let key = display_key(display, layout::native_pixels(display), options);
                    watched.push(self.stream_for(key, display.bounds, display.scale)?.shared.clone());
                }
                region = Some(wanted);
            }
            CaptureTarget::Window(window) => {
                let (bounds, scale, size) = self.window_geometry(window, options, called)?;
                let key = StreamKey {
                    source: FrameSource::Window(window),
                    width: size.0,
                    height: size.1,
                    show_cursor: options.show_cursor,
                };
                watched.push(self.stream_for(key, bounds, scale)?.shared.clone());
            }
        }
        let sources = watched.iter().map(|shared| shared.key.source).collect();
        let pins: Vec<Pin> = watched.iter().map(StreamShared::pin).collect();
        Ok(self.hub.signal(sources, region, Some(Pin::group(pins))))
    }

    // -- displays ------------------------------------------------------------------------------

    /// The display list, re-queried when older than [`TOPOLOGY_TTL`] or after a reconfiguration.
    fn topology(&self, now: Instant) -> Result<Arc<Topology>> {
        if let Some(current) = self.topology.load_full() {
            let fresh = now.saturating_duration_since(current.checked) <= TOPOLOGY_TTL;
            if fresh && current.generation == self.platform.display_generation() {
                return Ok(current);
            }
        }
        self.refresh_topology(now)
    }

    fn refresh_topology(&self, now: Instant) -> Result<Arc<Topology>> {
        let generation = self.platform.display_generation();
        let displays = self.platform.displays()?;
        if displays.is_empty() {
            // Never cache (or hand out) an empty desktop: every target would then look unknown.
            return Err(Error::NotFound("the platform reported no displays".into()));
        }
        let changed = self.topology.load().as_deref().is_some_and(|old| old.displays != displays);
        let topology = Arc::new(Topology { displays, checked: now, generation });
        if changed {
            // Streams and cached results describe displays that moved, resized or vanished.
            self.streams.fast.store(None);
            self.platform.displays_changed();
            lock(&self.shots).clear();
            let mut list = lock(&self.streams.list);
            self.streams.retain(&mut list, |shared| topology.displays.iter().any(|d| shared.matches(d)));
        }
        self.topology.store(Some(topology.clone()));
        Ok(topology)
    }

    fn capture_display(&self, options: &CaptureOptions, called: Instant) -> Result<Frame> {
        let topology = self.topology(called)?;
        let display = topology.resolve(options.target)?;
        let (native_w, native_h) = layout::native_pixels(display);
        let size = layout::fit_within(native_w, native_h, options.max_dimension);
        let (frame, stream) = self.display_frame(display, size, options, called)?;
        if let Some(stream) = stream {
            self.streams.fast.store(Some(Arc::new(FastEntry {
                target: options.target,
                max_dimension: options.max_dimension,
                show_cursor: options.show_cursor,
                stream,
                validated: topology.checked,
                generation: topology.generation,
            })));
        }
        Ok(frame)
    }

    /// A frame of `display` at `size` pixels: from its stream when possible, else a one-shot.
    /// Also returns the stream when the frame came from one.
    #[allow(clippy::type_complexity)]
    fn display_frame(
        &self,
        display: &DisplayInfo,
        size: (u32, u32),
        options: &CaptureOptions,
        called: Instant,
    ) -> Result<(Frame, Option<Arc<ActiveStream<P>>>)> {
        let key = display_key(display, size, options);
        if let Some(stream) = self.ready_stream(key, display.bounds, display.scale, options, called)? {
            // `None` only if the stream ended between the check and the read.
            if let Some(frame) = stream.shared.slot.latest() {
                return Ok((frame, Some(stream)));
            }
        }
        Ok((self.display_shot(display, size, options, called)?, None))
    }

    /// A one-shot of `display` at `size` pixels, reused within `max_age_ms`.
    fn display_shot(
        &self,
        display: &DisplayInfo,
        size: (u32, u32),
        options: &CaptureOptions,
        called: Instant,
    ) -> Result<Frame> {
        let target = CaptureTarget::Display(display.id);
        let shot_options = CaptureOptions { max_dimension: Some(size.0.max(size.1)), ..*options };
        if let Some(frame) = self.cached_shot(target, &shot_options, called) {
            return Ok(frame);
        }
        bump(&self.counters.one_shot_captures);
        let sequence = self.next_sequence();
        let frame = self.platform.display_shot(display, size, options.show_cursor, &self.config, sequence)?;
        self.remember_shot(target, &shot_options, &frame, Vec::new());
        Ok(frame)
    }

    fn next_sequence(&self) -> u64 {
        self.sequence.fetch_add(1, Ordering::Relaxed) + 1
    }

    // -- streams -------------------------------------------------------------------------------

    /// The stream for `key`, if streaming is on and it holds a frame that answers `options`
    /// right now: any frame for `max_age_ms > 0`, one confirmed current after `called`
    /// otherwise (waiting for that confirmation). `None` means "use a one-shot".
    fn ready_stream(
        &self,
        key: StreamKey,
        bounds: Rect,
        scale: f64,
        options: &CaptureOptions,
        called: Instant,
    ) -> Result<Option<Arc<ActiveStream<P>>>> {
        if !self.config.streaming {
            return Ok(None);
        }
        let stream = match self.stream_for(key, bounds, scale) {
            Ok(stream) => stream,
            Err(denied @ Error::PermissionDenied(_)) => return Err(denied),
            Err(_) => return Ok(None), // Streaming is unavailable right now; a one-shot may work.
        };
        let shared = &stream.shared;
        shared.touch(Instant::now());
        if !shared.slot.has_frame() {
            // Started but has not delivered anything yet: nothing to wait for.
            return Ok(None);
        }
        if options.max_age_ms > 0 {
            bump(&self.counters.cached_captures);
            return Ok(Some(stream));
        }
        // Answered by a sample shown at or after the call (a changed frame or an idle
        // confirmation), or by the stream staying quiet long enough that the held frame must
        // still be current (see `StreamShared::quiet_deadline`). Only a stream that says
        // neither within `fresh_wait` falls back to a one-shot.
        let limit = called + shared.fresh_wait(self.config.fresh_wait);
        loop {
            if shared.slot.is_confirmed(called) && shared.is_running() {
                bump(&self.counters.fresh_captures);
                return Ok(Some(stream));
            }
            if !shared.is_running() {
                break;
            }
            let now = Instant::now();
            let quiet = shared.quiet_deadline(called);
            if quiet.is_some_and(|quiet| now >= quiet) && shared.slot.has_frame() {
                bump(&self.counters.fresh_captures);
                bump(&self.counters.quiet_confirmations);
                return Ok(Some(stream));
            }
            if now >= limit {
                break;
            }
            let until = quiet.map_or(limit, |quiet| quiet.min(limit));
            shared.slot.wait_until(until.saturating_duration_since(now), || {
                shared.slot.is_confirmed(called)
                    || !shared.is_running()
                    || shared.quiet_deadline(called) != quiet
            });
        }
        if shared.is_running() {
            shared.silent_waits.fetch_add(1, Ordering::Relaxed);
        }
        bump(&self.counters.fresh_fallbacks);
        Ok(None)
    }

    /// The running stream for `key`, started if needed.
    fn stream_for(&self, key: StreamKey, bounds: Rect, scale: f64) -> Result<Arc<ActiveStream<P>>> {
        let is_window = matches!(key.source, FrameSource::Window(_));
        let mut streams = lock(&self.streams.list);
        // A stream that has delivered nothing at all for several timeouts never really started
        // (a still screen still gets its first frame within milliseconds): retire it, and
        // restart it only after the usual back-off.
        let now = Instant::now();
        let limit = self.config.timeout.saturating_mul(STALLED_START_TIMEOUTS);
        for stream in streams.iter().filter(|s| s.shared.stalled(now, limit)) {
            stream.shared.fail("stream delivered nothing after starting".into());
            self.note_start_failure(stream.shared.key.source);
        }
        self.streams.retain(&mut streams, |shared| {
            // A window that changed size needs a stream of the new size; the old one is useless.
            let resized = is_window
                && shared.key.source == key.source
                && (shared.bounds.width != bounds.width || shared.bounds.height != bounds.height);
            shared.is_running() && !resized
        });
        // Displays must be laid out as when the stream started; a window may have moved.
        let usable = |shared: &StreamShared| {
            shared.key == key && (is_window || (shared.bounds == bounds && shared.scale == scale))
        };
        if let Some(stream) = streams.iter().find(|s| usable(&s.shared)) {
            return Ok(stream.clone());
        }
        if lock(&self.start_failures).iter().any(|(source, f)| *source == key.source && f.backing_off()) {
            return Err(Error::other("stream start failed recently; not retrying yet"));
        }
        // Make room first so the new stream never pushes the total past the limit.
        while streams.len() >= self.config.max_streams {
            let oldest = (0..streams.len()).min_by_key(|&i| streams[i].shared.last_access()).unwrap_or(0);
            streams.swap_remove(oldest);
            // The fast path may still point at the evicted stream; do not let it keep it alive.
            self.streams.fast.store(None);
        }
        match self.start_stream(key, bounds, scale) {
            Ok(stream) => {
                lock(&self.start_failures).retain(|(source, _)| *source != key.source);
                streams.push(stream.clone());
                drop(streams);
                self.streams.ensure_reaper(self.config.idle_stop);
                Ok(stream)
            }
            Err(error) => {
                if !matches!(error, Error::PermissionDenied(_)) {
                    bump(&self.counters.stream_errors);
                    self.note_start_failure(key.source);
                }
                Err(error)
            }
        }
    }

    /// Count a failed start of `source`, pausing further attempts (see [`StartFailures`]).
    fn note_start_failure(&self, source: FrameSource) {
        let mut failures = lock(&self.start_failures);
        // Sources come and go (windows close); keep only pauses still in force.
        failures.retain(|(s, f)| *s == source || f.backing_off());
        let index = failures.iter().position(|(s, _)| *s == source).unwrap_or_else(|| {
            failures.push((source, StartFailures::default()));
            failures.len() - 1
        });
        failures[index].1.count += 1;
        failures[index].1.last = Some(Instant::now());
    }

    /// Start a stream and give it a moment to deliver its first frame.
    fn start_stream(&self, key: StreamKey, bounds: Rect, scale: f64) -> Result<Arc<ActiveStream<P>>> {
        let shared = Arc::new(StreamShared::with_hub(
            key,
            bounds,
            scale,
            &self.config,
            self.counters.clone(),
            self.sequence.clone(),
            self.hub.clone(),
        ));
        let display = match key.source {
            FrameSource::Display(id) => Some(id.0),
            // A window refreshes with the display showing most of it. (The topology already
            // loaded: refreshing it here could take the stream-list lock our caller holds.)
            FrameSource::Window(_) => self.topology.load_full().and_then(|topology| {
                layout::display_for_region(&topology.displays, bounds).map(|(i, _)| topology.displays[i].id.0)
            }),
        };
        shared.set_refresh_interval(display.and_then(|id| self.platform.refresh_interval(id)));
        let handle = self.platform.start_stream(&shared, &self.config)?;
        // From here on, returning early drops `handle`, which stops the stream.
        bump(&self.counters.streams_started);
        let wait = first_frame_wait(&self.config);
        shared.slot.wait_until(wait, || shared.slot.has_frame() || !shared.is_running());
        if !shared.is_running() {
            return Err(Error::other(
                shared.error().unwrap_or_else(|| "stream stopped while starting".into()),
            ));
        }
        // No frame yet is not an error: the platform reported the stream as running, and a
        // stream is only obliged to speak when pixels change. Captures use one-shots until it
        // does (see `ready_stream`).
        Ok(Arc::new(ActiveStream { shared, _handle: handle }))
    }

    // -- regions -------------------------------------------------------------------------------

    fn capture_region(&self, options: &CaptureOptions, region: Rect, called: Instant) -> Result<Frame> {
        let topology = self.topology(called)?;
        let parts = layout::displays_for_region(&topology.displays, region);
        match parts.as_slice() {
            [] => Err(Error::NotFound(format!("region {region:?} is not on any display"))),
            [(index, clipped)] => {
                self.region_on_display(options, &topology.displays[*index], *clipped, called)
            }
            _ => self.region_across_displays(options, &topology, &parts, called),
        }
    }

    /// The part `clipped` of `display`, cut from its native-resolution frame.
    fn display_part(
        &self,
        options: &CaptureOptions,
        display: &DisplayInfo,
        clipped: Rect,
        called: Instant,
    ) -> Result<(Frame, PixelRect, Rect)> {
        // Crop from the native-resolution frame, then scale only the crop.
        let source = CaptureOptions { max_dimension: None, ..*options };
        let (frame, _) = self.display_frame(display, layout::native_pixels(display), &source, called)?;
        let (rect, bounds) = layout::region_to_pixels(frame.bounds, frame.width, frame.height, clipped)
            .ok_or_else(|| {
                Error::NotFound(format!("region {clipped:?} is not on display {}", display.id.0))
            })?;
        Ok((frame, rect, bounds))
    }

    fn region_on_display(
        &self,
        options: &CaptureOptions,
        display: &DisplayInfo,
        clipped: Rect,
        called: Instant,
    ) -> Result<Frame> {
        let (frame, rect, bounds) = self.display_part(options, display, clipped, called)?;
        // Same source frame as last time: hand back the crop made then.
        let reuse = |s: &&Shot| {
            s.is_for(options.target, options) && s.sources.is_empty() && s.frame.sequence == frame.sequence
        };
        if let Some(hit) = lock(&self.shots).iter().find(reuse) {
            return Ok(hit.frame.clone());
        }
        let cropped = pixels::crop(&frame, rect, bounds);
        let (width, height) = layout::fit_within(rect.width, rect.height, options.max_dimension);
        let out = pixels::downscale(&cropped, width, height);
        self.remember_shot(options.target, options, &out, Vec::new());
        Ok(out)
    }

    /// A region lying on several displays: crop each display's part and assemble them at the
    /// highest pixel density involved, so nothing is lost.
    fn region_across_displays(
        &self,
        options: &CaptureOptions,
        topology: &Topology,
        parts: &[(usize, Rect)],
        called: Instant,
    ) -> Result<Frame> {
        let mut pieces = Vec::with_capacity(parts.len());
        for &(index, clipped) in parts {
            pieces.push(self.display_part(options, &topology.displays[index], clipped, called)?);
        }
        let sources: Vec<u64> = pieces.iter().map(|(frame, ..)| frame.sequence).collect();
        // Every source frame unchanged: hand back the composite made then.
        let reuse = |s: &&Shot| s.is_for(options.target, options) && s.sources == sources;
        if let Some(hit) = lock(&self.shots).iter().find(reuse) {
            return Ok(hit.frame.clone());
        }
        let scale =
            pieces.iter().map(|(frame, ..)| frame.scale_x()).fold(0.0, f64::max).max(f64::MIN_POSITIVE);
        let crops: Vec<Frame> =
            pieces.iter().map(|(frame, rect, bounds)| pixels::crop(frame, *rect, *bounds)).collect();
        let whole = pixels::composite(&crops, scale, self.next_sequence());
        let (width, height) = layout::fit_within(whole.width, whole.height, options.max_dimension);
        let out = pixels::downscale(&whole, width, height);
        bump(&self.counters.composited_regions);
        self.remember_shot(options.target, options, &out, sources);
        Ok(out)
    }

    // -- windows -------------------------------------------------------------------------------

    /// Current bounds, pixels per point and capture size of a window.
    fn window_geometry(
        &self,
        window: WindowId,
        options: &CaptureOptions,
        called: Instant,
    ) -> Result<(Rect, f64, (u32, u32))> {
        let bounds = self
            .platform
            .window_bounds(window.0)
            .filter(|b| !b.is_empty())
            .ok_or_else(|| Error::NotFound(format!("window {}", window.0)))?;
        let scale = match self.platform.window_scale(window.0, &self.config) {
            Some(scale) => scale,
            None => self.scale_at(bounds, called),
        };
        let pixels = |points: f64| (points * scale).round().max(1.0) as u32;
        let size = layout::fit_within(pixels(bounds.width), pixels(bounds.height), options.max_dimension);
        Ok((bounds, scale, size))
    }

    fn capture_window(&self, options: &CaptureOptions, window: WindowId, called: Instant) -> Result<Frame> {
        let streamed = self.config.streaming && self.config.window_streams;
        if !streamed {
            if let Some(frame) = self.cached_shot(options.target, options, called) {
                return Ok(frame);
            }
        }
        let (bounds, scale, size) = self.window_geometry(window, options, called)?;
        if streamed {
            // Loaded here, outside the stream-list lock, so a starting window stream can look
            // up the refresh interval of the display it is on.
            let _ = self.topology(called);
            let key = StreamKey {
                source: FrameSource::Window(window),
                width: size.0,
                height: size.1,
                show_cursor: options.show_cursor,
            };
            if let Some(stream) = self.ready_stream(key, bounds, scale, options, called)? {
                if let Some(frame) = stream.shared.slot.latest() {
                    // The stream knows the window's pixels, not where it is now.
                    return Ok(Frame { bounds, ..frame });
                }
            }
            if let Some(frame) = self.cached_shot(options.target, options, called) {
                return Ok(frame);
            }
        }
        bump(&self.counters.one_shot_captures);
        let sequence = self.next_sequence();
        let frame =
            self.platform.window_shot(window.0, bounds, size, options.show_cursor, &self.config, sequence)?;
        self.remember_shot(options.target, options, &frame, Vec::new());
        Ok(frame)
    }

    /// Scale factor of the display showing most of `bounds` (the main display's if none does).
    fn scale_at(&self, bounds: Rect, now: Instant) -> f64 {
        let Ok(topology) = self.topology(now) else {
            return 1.0;
        };
        layout::display_for_region(&topology.displays, bounds)
            .map(|(index, _)| topology.displays[index].scale)
            .or_else(|| topology.resolve(CaptureTarget::MainDisplay).ok().map(|d| d.scale))
            .unwrap_or(1.0)
    }

    // -- one-shot reuse ------------------------------------------------------------------------

    fn cached_shot(&self, target: CaptureTarget, options: &CaptureOptions, now: Instant) -> Option<Frame> {
        if options.max_age_ms == 0 {
            return None;
        }
        let max_age = Duration::from_millis(u64::from(options.max_age_ms));
        let shots = lock(&self.shots);
        let hit = shots
            .iter()
            .find(|s| s.is_for(target, options) && now.saturating_duration_since(s.taken) <= max_age)?;
        bump(&self.counters.cached_captures);
        Some(hit.frame.clone())
    }

    fn remember_shot(
        &self,
        target: CaptureTarget,
        options: &CaptureOptions,
        frame: &Frame,
        sources: Vec<u64>,
    ) {
        let mut shots = lock(&self.shots);
        shots.retain(|s| !s.is_for(target, options));
        if shots.len() >= SHOT_CACHE_CAPACITY {
            shots.remove(0);
        }
        shots.push(Shot {
            target,
            max_dimension: options.max_dimension,
            show_cursor: options.show_cursor,
            taken: Instant::now(),
            sources,
            frame: frame.clone(),
        });
    }
}

fn display_key(display: &DisplayInfo, size: (u32, u32), options: &CaptureOptions) -> StreamKey {
    StreamKey {
        source: FrameSource::Display(display.id),
        width: size.0,
        height: size.1,
        show_cursor: options.show_cursor,
    }
}

fn validate(options: &CaptureOptions) -> Result<()> {
    if options.max_dimension == Some(0) {
        return Err(Error::InvalidArgument("max_dimension must be at least 1".into()));
    }
    if let CaptureTarget::Region(r) = options.target {
        if ![r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) || r.is_empty() {
            return Err(Error::InvalidArgument(format!("capture region {r:?} is empty or not finite")));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
