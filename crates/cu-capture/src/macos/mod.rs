//! The macOS capturer: routes each request to a cached stream frame, a crop of one, or a
//! one-shot capture.

mod cg;
mod clock;
mod display;
mod permission;
mod pixel_buffer;
mod sck;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;
use cu_core::{CaptureOptions, CaptureTarget, DisplayInfo, Error, Frame, Rect, Result, WindowId};

pub(crate) use permission::{has_permission, request_permission};

use crate::config::CaptureConfig;
use crate::stats::{bump, CaptureStats, Counters};
use crate::{layout, pixels};
use sck::{ContentCache, Stream, StreamKey};

/// How long a display list (and a fast-path entry built from it) is trusted before re-querying.
const TOPOLOGY_TTL: Duration = Duration::from_secs(1);
/// Minimum pause between attempts to start a stream after one failed.
const STREAM_RETRY_BACKOFF: Duration = Duration::from_secs(1);
/// One-shot results remembered for `max_age_ms` reuse.
const SHOT_CACHE_CAPACITY: usize = 8;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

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
struct FastEntry {
    target: CaptureTarget,
    max_dimension: Option<u32>,
    show_cursor: bool,
    stream: Arc<Stream>,
    /// When the display layout behind this entry was last verified.
    validated: Instant,
}

/// A one-shot result (or region derived from a stream frame) kept for reuse.
struct Shot {
    target: CaptureTarget,
    max_dimension: Option<u32>,
    show_cursor: bool,
    taken: Instant,
    frame: Frame,
}

pub(crate) struct Inner {
    config: CaptureConfig,
    counters: Arc<Counters>,
    sequence: Arc<AtomicU64>,
    fast: ArcSwapOption<FastEntry>,
    topology: ArcSwapOption<Topology>,
    streams: Mutex<Vec<Arc<Stream>>>,
    stream_failed_at: Mutex<Option<Instant>>,
    content: ContentCache,
    shots: Mutex<Vec<Shot>>,
}

impl Inner {
    pub fn new(config: CaptureConfig) -> Self {
        Self {
            config,
            counters: Arc::new(Counters::default()),
            sequence: Arc::new(AtomicU64::new(0)),
            fast: ArcSwapOption::const_empty(),
            topology: ArcSwapOption::const_empty(),
            streams: Mutex::new(Vec::new()),
            stream_failed_at: Mutex::new(None),
            content: ContentCache::default(),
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
        permission::ensure()?;
        match options.target {
            CaptureTarget::MainDisplay | CaptureTarget::Display(_) => self.capture_display(options, called),
            CaptureTarget::Region(region) => self.capture_region(options, region, called),
            CaptureTarget::Window(window) => self.capture_window(options, window, called),
        }
    }

    /// Serve a repeat of the last display request straight from its stream: two atomic loads, a
    /// clock read and a reference-count bump.
    #[inline]
    fn fast_path(&self, options: &CaptureOptions, now: Instant) -> Option<Frame> {
        let guard = self.fast.load();
        let entry = guard.as_deref()?;
        if entry.target != options.target
            || entry.max_dimension != options.max_dimension
            || entry.show_cursor != options.show_cursor
            || now.saturating_duration_since(entry.validated) > TOPOLOGY_TTL
            || !entry.stream.shared.is_running()
        {
            return None;
        }
        let frame = entry.stream.shared.slot.latest()?;
        entry.stream.shared.touch(now);
        bump(&self.counters.cached_captures);
        Some(frame)
    }

    // -- displays ------------------------------------------------------------------------------

    /// The display list, re-queried when older than [`TOPOLOGY_TTL`] or after a reconfiguration.
    fn topology(&self, now: Instant) -> Result<Arc<Topology>> {
        if let Some(current) = self.topology.load_full() {
            let fresh = now.saturating_duration_since(current.checked) <= TOPOLOGY_TTL;
            if fresh && current.generation == display::generation() {
                return Ok(current);
            }
        }
        self.refresh_topology(now)
    }

    fn refresh_topology(&self, now: Instant) -> Result<Arc<Topology>> {
        let generation = display::generation();
        let displays = display::query()?;
        let changed = self.topology.load().as_deref().is_some_and(|old| old.displays != displays);
        let topology = Arc::new(Topology { displays, checked: now, generation });
        if changed {
            // Streams and cached content describe displays that moved, resized or vanished.
            self.fast.store(None);
            self.content.clear();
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
            })));
        }
        Ok(frame)
    }

    /// A frame of `display` at `size` pixels: from its stream when possible, else a one-shot.
    /// Also returns the stream when the frame came from one.
    fn display_frame(
        &self,
        display: &DisplayInfo,
        size: (u32, u32),
        options: &CaptureOptions,
        called: Instant,
    ) -> Result<(Frame, Option<Arc<Stream>>)> {
        let key = StreamKey { display: display.id.0, width: size.0, height: size.1, show_cursor: options.show_cursor };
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
                        let confirmed = shared
                            .slot
                            .wait_until(self.config.fresh_wait, || shared.slot.is_confirmed(called) || !shared.is_running());
                        if let Some(frame) = shared.slot.latest().filter(|_| confirmed && shared.is_running()) {
                            bump(&self.counters.fresh_captures);
                            return Ok((frame, Some(stream)));
                        }
                        bump(&self.counters.fresh_fallbacks);
                    }
                }
                Err(denied @ Error::PermissionDenied(_)) => return Err(denied),
                Err(_) => {} // Streaming is unavailable right now; a one-shot may still work.
            }
        }
        let target = CaptureTarget::Display(display.id);
        if let Some(frame) = self.cached_shot(target, options, called) {
            return Ok((frame, None));
        }
        let frame = self.display_one_shot(display, size, options.show_cursor)?;
        self.remember_shot(target, options, &frame);
        Ok((frame, None))
    }

    fn display_one_shot(&self, display: &DisplayInfo, size: (u32, u32), show_cursor: bool) -> Result<Frame> {
        bump(&self.counters.one_shot_captures);
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let via_sck = if sck::has_screenshot_manager() {
            sck::display_shot(&self.content, display.id.0, display.bounds, size, show_cursor, &self.config, sequence)
        } else {
            Err(Error::Unsupported("SCScreenshotManager needs macOS 14".into()))
        };
        match via_sck {
            Ok(frame) => Ok(frame),
            Err(denied @ Error::PermissionDenied(_)) => Err(denied),
            Err(sck_error) => {
                let image = cg::display_image(display.id.0).map_err(|_| sck_error)?;
                cg::image_to_frame(&image, size.0, size.1, display.bounds, self.config.pixel_format, sequence)
            }
        }
    }

    /// The running stream for `key`, started if needed.
    fn stream_for(&self, key: StreamKey, display: &DisplayInfo) -> Result<Arc<Stream>> {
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
        let started =
            Stream::start(key, display, &self.config, &self.content, self.counters.clone(), self.sequence.clone());
        match started {
            Ok(stream) => {
                let stream = Arc::new(stream);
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

    // -- regions -------------------------------------------------------------------------------

    fn capture_region(&self, options: &CaptureOptions, region: Rect, called: Instant) -> Result<Frame> {
        let topology = self.topology(called)?;
        let (index, clipped) = layout::display_for_region(&topology.displays, region)
            .ok_or_else(|| Error::NotFound(format!("region {region:?} is not on any display")))?;
        let display = &topology.displays[index];
        // Crop from the native-resolution stream, then scale only the crop.
        let source = CaptureOptions { max_dimension: None, ..*options };
        let (frame, _) = self.display_frame(display, layout::native_pixels(display), &source, called)?;

        if let Some(hit) = lock(&self.shots).iter().find(|s| {
            s.frame.sequence == frame.sequence
                && s.target == options.target
                && s.max_dimension == options.max_dimension
                && s.show_cursor == options.show_cursor
        }) {
            return Ok(hit.frame.clone());
        }
        let (rect, bounds) = layout::region_to_pixels(frame.bounds, frame.width, frame.height, clipped)
            .ok_or_else(|| Error::NotFound(format!("region {region:?} is not on any display")))?;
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
        let bounds = cg::window_bounds(window.0)
            .filter(|b| !b.is_empty())
            .ok_or_else(|| Error::NotFound(format!("window {}", window.0)))?;
        bump(&self.counters.one_shot_captures);
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let size = |scale: f64| {
            let px = |points: f64| (points * scale).round().max(1.0) as u32;
            layout::fit_within(px(bounds.width), px(bounds.height), options.max_dimension)
        };
        let via_sck = if sck::has_screenshot_manager() {
            sck::window_scale(&self.content, window.0, self.config.timeout).and_then(|scale| {
                let size = size(scale);
                sck::window_shot(&self.content, window.0, bounds, size, options.show_cursor, &self.config, sequence)
            })
        } else {
            Err(Error::Unsupported("SCScreenshotManager needs macOS 14".into()))
        };
        let frame = match via_sck {
            Ok(frame) => frame,
            Err(error @ (Error::PermissionDenied(_) | Error::NotFound(_))) => return Err(error),
            Err(sck_error) => {
                let image = cg::window_image(window.0).map_err(|_| sck_error)?;
                let scale = self.scale_at(bounds, called);
                let (width, height) = size(scale);
                cg::image_to_frame(&image, width, height, bounds, self.config.pixel_format, sequence)?
            }
        };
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
        let hit = shots.iter().find(|s| {
            s.target == target
                && s.max_dimension == options.max_dimension
                && s.show_cursor == options.show_cursor
                && now.saturating_duration_since(s.taken) <= max_age
        })?;
        bump(&self.counters.cached_captures);
        Some(hit.frame.clone())
    }

    fn remember_shot(&self, target: CaptureTarget, options: &CaptureOptions, frame: &Frame) {
        let mut shots = lock(&self.shots);
        shots.retain(|s| {
            !(s.target == target && s.max_dimension == options.max_dimension && s.show_cursor == options.show_cursor)
        });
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
