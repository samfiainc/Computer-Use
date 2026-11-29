//! Platform-independent capture routing: which request is served from a cached stream frame,
//! which waits for a fresh one, which is cropped, and which needs a one-shot.
//!
//! Everything that touches the operating system sits behind [`Platform`], so this logic is
//! exercised by unit tests against a fake.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
use cu_core::{
    CaptureOptions, CaptureTarget, DisplayInfo, Error, Frame, PixelFormat, Rect, Result, WindowId,
};

use crate::config::CaptureConfig;
use crate::slot::FrameSlot;
use crate::stats::{bump, CaptureStats, Counters};
use crate::{layout, pixels};

/// How long a display list (and a fast-path entry built from it) is trusted before re-querying.
const TOPOLOGY_TTL: Duration = Duration::from_secs(1);
/// Minimum pause between attempts to start a stream after one failed.
const STREAM_RETRY_BACKOFF: Duration = Duration::from_secs(1);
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

    /// Start delivering frames of `display` into `shared.slot` at `shared.key`'s size, and
    /// return once the stream is running (not necessarily once a frame has arrived).
    fn start_stream(
        &self,
        shared: &Arc<StreamShared>,
        display: &DisplayInfo,
        config: &CaptureConfig,
    ) -> Result<Self::Stream>;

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
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    at.saturating_duration_since(*EPOCH.get_or_init(Instant::now)).as_nanos() as u64
}

const STATE_RUNNING: u8 = 1;
const STATE_STOPPED: u8 = 2;
const STATE_FAILED: u8 = 3;

/// What identifies a stream: one display at one output size with or without the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct StreamKey {
    pub display: u32,
    pub width: u32,
    pub height: u32,
    pub show_cursor: bool,
}

/// State shared between a stream's producer (the platform callback) and the engine.
pub(crate) struct StreamShared {
    pub key: StreamKey,
    /// Bounds of the display in global points when the stream was started.
    pub bounds: Rect,
    /// Pixels per point of the display when the stream was started.
    pub scale: f64,
    pub slot: FrameSlot,
    /// Byte order frames must be published in.
    pub format: PixelFormat,
    pub frame_interval: Duration,
    pub counters: Arc<Counters>,
    idle_stop: Option<Duration>,
    state: AtomicU8,
    /// Nanoseconds since [`epoch`] of the last capture served from this stream.
    last_access: AtomicU64,
    error: Mutex<Option<String>>,
}

impl StreamShared {
    pub fn new(
        key: StreamKey,
        display: &DisplayInfo,
        config: &CaptureConfig,
        counters: Arc<Counters>,
        sequence: Arc<AtomicU64>,
    ) -> Self {
        Self {
            key,
            bounds: display.bounds,
            scale: display.scale,
            slot: FrameSlot::with_sequence(sequence),
            format: config.pixel_format,
            frame_interval: config.frame_interval(),
            counters,
            idle_stop: config.idle_stop,
            state: AtomicU8::new(STATE_RUNNING),
            last_access: AtomicU64::new(since_epoch(Instant::now())),
            error: Mutex::new(None),
        }
    }

    /// Whether this stream was started for `display` as it is laid out now.
    pub fn matches(&self, display: &DisplayInfo) -> bool {
        display.id.0 == self.key.display && display.bounds == self.bounds && display.scale == self.scale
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
        }
        ended
    }

    /// Producer hook, called after each sample: true exactly once, when nobody has read from
    /// the stream for longer than the idle limit and the producer should now stop it.
    pub fn should_idle_stop(&self, now: Instant) -> bool {
        let idle = self.idle_stop.is_some_and(|limit| self.idle_for(now) > limit);
        let stop = idle && self.finish(STATE_STOPPED);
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

/// A one-shot result, or a region derived from a stream frame, kept for reuse.
struct Shot {
    target: CaptureTarget,
    max_dimension: Option<u32>,
    show_cursor: bool,
    taken: Instant,
    frame: Frame,
}

impl Shot {
    fn is_for(&self, target: CaptureTarget, options: &CaptureOptions) -> bool {
        self.target == target
            && self.max_dimension == options.max_dimension
            && self.show_cursor == options.show_cursor
    }
}

pub(crate) struct Engine<P: Platform> {
    platform: P,
    config: CaptureConfig,
    counters: Arc<Counters>,
    sequence: Arc<AtomicU64>,
    fast: ArcSwapOption<FastEntry<P>>,
    topology: ArcSwapOption<Topology>,
    streams: Mutex<Vec<Arc<ActiveStream<P>>>>,
    stream_failed_at: Mutex<Option<Instant>>,
    shots: Mutex<Vec<Shot>>,
}

impl<P: Platform> Engine<P> {
    pub fn new(platform: P, config: CaptureConfig) -> Self {
        Self {
            platform,
            config,
            counters: Arc::new(Counters::default()),
            sequence: Arc::new(AtomicU64::new(0)),
            fast: ArcSwapOption::const_empty(),
            topology: ArcSwapOption::const_empty(),
            streams: Mutex::new(Vec::new()),
            stream_failed_at: Mutex::new(None),
            shots: Mutex::new(Vec::new()),
        }
    }

    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(self.refresh_topology(Instant::now())?.displays.clone())
    }

    pub fn stats(&self) -> CaptureStats {
        let active = lock(&self.streams).iter().filter(|s| s.shared.is_running()).count();
        self.counters.snapshot(active as u64)
    }

    pub fn stop(&self) {
        self.fast.store(None);
        lock(&self.streams).clear();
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

    /// Serve a repeat of the last display request straight from its stream: a few atomic loads, a
    /// clock read and a reference-count bump.
    #[inline]
    fn fast_path(&self, options: &CaptureOptions, now: Instant) -> Option<Frame> {
        let guard = self.fast.load();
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
        let changed = self.topology.load().as_deref().is_some_and(|old| old.displays != displays);
        let topology = Arc::new(Topology { displays, checked: now, generation });
        if changed {
            // Streams and cached results describe displays that moved, resized or vanished.
            self.fast.store(None);
            self.platform.displays_changed();
            lock(&self.shots).clear();
            lock(&self.streams).retain(|s| topology.displays.iter().any(|d| s.shared.matches(d)));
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
            self.fast.store(Some(Arc::new(FastEntry {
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
        let key = StreamKey {
            display: display.id.0,
            width: size.0,
            height: size.1,
            show_cursor: options.show_cursor,
        };
        if self.config.streaming {
            match self.stream_for(key, display) {
                Ok(stream) => {
                    let shared = &stream.shared;
                    shared.touch(Instant::now());
                    if options.max_age_ms > 0 {
                        if let Some(frame) = shared.slot.latest() {
                            bump(&self.counters.cached_captures);
                            return Ok((frame, Some(stream)));
                        }
                    } else {
                        let wait = self.config.fresh_wait;
                        let settled = shared
                            .slot
                            .wait_until(wait, || shared.slot.is_confirmed(called) || !shared.is_running());
                        if settled && shared.is_running() {
                            if let Some(frame) = shared.slot.latest() {
                                bump(&self.counters.fresh_captures);
                                return Ok((frame, Some(stream)));
                            }
                        }
                        bump(&self.counters.fresh_fallbacks);
                    }
                }
                Err(denied @ Error::PermissionDenied(_)) => return Err(denied),
                Err(_) => {} // Streaming is unavailable right now; a one-shot may still work.
            }
        }
        let target = CaptureTarget::Display(display.id);
        let shot_options = CaptureOptions { max_dimension: Some(size.0.max(size.1)), ..*options };
        if let Some(frame) = self.cached_shot(target, &shot_options, called) {
            return Ok((frame, None));
        }
        bump(&self.counters.one_shot_captures);
        let sequence = self.next_sequence();
        let frame = self.platform.display_shot(display, size, options.show_cursor, &self.config, sequence)?;
        self.remember_shot(target, &shot_options, &frame);
        Ok((frame, None))
    }

    fn next_sequence(&self) -> u64 {
        self.sequence.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// The running stream for `key`, started if needed.
    fn stream_for(&self, key: StreamKey, display: &DisplayInfo) -> Result<Arc<ActiveStream<P>>> {
        let mut streams = lock(&self.streams);
        streams.retain(|s| s.shared.is_running());
        if let Some(stream) = streams.iter().find(|s| s.shared.key == key && s.shared.matches(display)) {
            return Ok(stream.clone());
        }
        if lock(&self.stream_failed_at).is_some_and(|at| at.elapsed() < STREAM_RETRY_BACKOFF) {
            return Err(Error::other("stream start failed recently; not retrying yet"));
        }
        // Make room first so the new stream never pushes the total past the limit.
        while streams.len() >= self.config.max_streams {
            let oldest = (0..streams.len()).min_by_key(|&i| streams[i].shared.last_access()).unwrap_or(0);
            streams.swap_remove(oldest);
            // The fast path may still point at the evicted stream; do not let it keep it alive.
            self.fast.store(None);
        }
        match self.start_stream(key, display) {
            Ok(stream) => {
                streams.push(stream.clone());
                Ok(stream)
            }
            Err(error) => {
                if !matches!(error, Error::PermissionDenied(_)) {
                    bump(&self.counters.stream_errors);
                    *lock(&self.stream_failed_at) = Some(Instant::now());
                }
                Err(error)
            }
        }
    }

    /// Start a stream and wait for its first frame.
    fn start_stream(&self, key: StreamKey, display: &DisplayInfo) -> Result<Arc<ActiveStream<P>>> {
        let shared = Arc::new(StreamShared::new(
            key,
            display,
            &self.config,
            self.counters.clone(),
            self.sequence.clone(),
        ));
        let handle = self.platform.start_stream(&shared, display, &self.config)?;
        // From here on, returning early drops `handle`, which stops the stream.
        bump(&self.counters.streams_started);
        let timeout = self.config.timeout;
        let got_frame = shared
            .slot
            .wait_until(timeout, || shared.slot.latest_sequence().is_some() || !shared.is_running());
        if !shared.is_running() {
            return Err(Error::other(
                shared.error().unwrap_or_else(|| "stream stopped while starting".into()),
            ));
        }
        if !got_frame {
            return Err(Error::Timeout(timeout, "waiting for the first stream frame".into()));
        }
        Ok(Arc::new(ActiveStream { shared, _handle: handle }))
    }

    // -- regions -------------------------------------------------------------------------------

    fn capture_region(&self, options: &CaptureOptions, region: Rect, called: Instant) -> Result<Frame> {
        let off_screen = || Error::NotFound(format!("region {region:?} is not on any display"));
        let topology = self.topology(called)?;
        let (index, clipped) =
            layout::display_for_region(&topology.displays, region).ok_or_else(off_screen)?;
        let display = &topology.displays[index];
        // Crop from the native-resolution frame, then scale only the crop.
        let source = CaptureOptions { max_dimension: None, ..*options };
        let (frame, _) = self.display_frame(display, layout::native_pixels(display), &source, called)?;

        // Same source frame as last time: hand back the crop made then.
        let reuse = |s: &&Shot| s.is_for(options.target, options) && s.frame.sequence == frame.sequence;
        if let Some(hit) = lock(&self.shots).iter().find(reuse) {
            return Ok(hit.frame.clone());
        }
        let (rect, bounds) = layout::region_to_pixels(frame.bounds, frame.width, frame.height, clipped)
            .ok_or_else(off_screen)?;
        let cropped = pixels::crop(&frame, rect, bounds);
        let (width, height) = layout::fit_within(rect.width, rect.height, options.max_dimension);
        let out = pixels::downscale(&cropped, width, height);
        self.remember_shot(options.target, options, &out);
        Ok(out)
    }

    // -- windows -------------------------------------------------------------------------------

    fn capture_window(&self, options: &CaptureOptions, window: WindowId, called: Instant) -> Result<Frame> {
        if let Some(frame) = self.cached_shot(options.target, options, called) {
            return Ok(frame);
        }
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
        bump(&self.counters.one_shot_captures);
        let sequence = self.next_sequence();
        let frame =
            self.platform.window_shot(window.0, bounds, size, options.show_cursor, &self.config, sequence)?;
        self.remember_shot(options.target, options, &frame);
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

    fn remember_shot(&self, target: CaptureTarget, options: &CaptureOptions, frame: &Frame) {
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
            frame: frame.clone(),
        });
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
