//! Engine behaviour against a fake platform: no OS, no permission, deterministic frames.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

use cu_core::{DisplayId, Permission, Point};

use super::*;
use crate::change::Wake;
use crate::slot::FrameMeta;

const TAG_SHOT: u8 = 0xAA;

#[derive(Default)]
struct FakeState {
    denied: AtomicBool,
    fail_start: AtomicBool,
    /// Start streams without delivering a first frame.
    silent_start: AtomicBool,
    /// Report the stream as failed right after starting it.
    die_on_start: AtomicBool,
    generation: AtomicU64,
    displays: Mutex<Vec<DisplayInfo>>,
    windows: Mutex<HashMap<u32, Rect>>,
    window_scale: Mutex<Option<f64>>,
    started: Mutex<Vec<Arc<StreamShared>>>,
    start_attempts: AtomicU64,
    stops: AtomicU64,
    display_shots: AtomicU64,
    window_shots: AtomicU64,
    invalidations: AtomicU64,
    reconfiguration: Mutex<Option<Weak<dyn Fn() + Send + Sync>>>,
}

#[derive(Clone, Default)]
struct Fake(Arc<FakeState>);

struct FakeStream {
    shared: Arc<StreamShared>,
    state: Arc<FakeState>,
}

impl Drop for FakeStream {
    fn drop(&mut self) {
        if self.shared.stop() {
            self.state.stops.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// A frame whose pixel (x, y) is BGRA `[x, y, tag, 255]`.
fn fill(buffer: &mut [u8], stride: usize, tag: u8) {
    for (y, row) in buffer.chunks_mut(stride).enumerate() {
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px.copy_from_slice(&[x as u8, y as u8, tag, 255]);
        }
    }
}

/// A capture buffer that is only read when somebody asks, counting how often.
struct FakeBuffer {
    stride: usize,
    height: u32,
    tag: u8,
    reads: Arc<AtomicU64>,
}

impl PixelSource for FakeBuffer {
    fn fill(&self, out: &mut [u8]) -> bool {
        self.reads.fetch_add(1, Ordering::SeqCst);
        fill(out, self.stride, self.tag);
        true
    }

    fn lend(&self, visit: &mut dyn FnMut(&FrameMeta, &[u8])) -> bool {
        let mut pixels = vec![0u8; self.stride * self.height as usize];
        fill(&mut pixels, self.stride, self.tag);
        let native = FrameMeta {
            width: ((self.stride - 8) / 4) as u32,
            height: self.height,
            stride: self.stride,
            format: PixelFormat::Bgra8,
            bounds: Rect::default(),
            displayed_at: Instant::now(),
        };
        visit(&native, &pixels);
        true
    }
}

/// Copies made from on-demand fake buffers, across all tests' streams of one thread.
fn buffer_reads() -> Arc<AtomicU64> {
    thread_local!(static READS: Arc<AtomicU64> = Arc::new(AtomicU64::new(0)));
    READS.with(Arc::clone)
}

/// Publish a frame into a stream the way the platform callback would.
fn push(shared: &StreamShared, tag: u8) -> u64 {
    push_dirty(shared, tag, None)
}

fn push_dirty(shared: &StreamShared, tag: u8, dirty: Option<&[PixelRect]>) -> u64 {
    let (width, height) = (shared.key.width, shared.key.height);
    let stride = width as usize * 4 + 8; // padded, like real capture buffers
    let meta = FrameMeta {
        width,
        height,
        stride,
        format: shared.format,
        bounds: shared.bounds,
        displayed_at: Instant::now(),
    };
    shared.note_sample(Instant::now(), meta.displayed_at, true);
    match shared.copy_mode {
        CopyMode::Eager => shared.publish(meta, dirty, |buffer| fill(buffer, stride, tag)),
        CopyMode::OnDemand => {
            let buffer = FakeBuffer { stride, height, tag, reads: buffer_reads() };
            shared.publish_lazy(meta, dirty, Box::new(buffer))
        }
    }
}

fn shot(bounds: Rect, (width, height): (u32, u32), sequence: u64) -> Frame {
    let stride = width as usize * 4;
    let mut data = vec![0u8; stride * height as usize];
    fill(&mut data, stride, TAG_SHOT);
    let mut frame = Frame::new(width, height, stride, PixelFormat::Bgra8, bounds, data);
    frame.sequence = sequence;
    frame
}

impl Platform for Fake {
    type Stream = FakeStream;

    fn ensure_permission(&self) -> Result<()> {
        if self.0.denied.load(Ordering::SeqCst) {
            Err(Error::PermissionDenied(Permission::ScreenRecording))
        } else {
            Ok(())
        }
    }

    fn display_generation(&self) -> u64 {
        self.0.generation.load(Ordering::SeqCst)
    }

    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(lock(&self.0.displays).clone())
    }

    fn displays_changed(&self) {
        self.0.invalidations.fetch_add(1, Ordering::SeqCst);
    }

    fn on_reconfiguration(&self, listener: Weak<dyn Fn() + Send + Sync>) {
        *lock(&self.0.reconfiguration) = Some(listener);
    }

    fn start_stream(&self, shared: &Arc<StreamShared>, _: &CaptureConfig) -> Result<FakeStream> {
        self.0.start_attempts.fetch_add(1, Ordering::SeqCst);
        if self.0.fail_start.load(Ordering::SeqCst) {
            return Err(Error::platform(-3802, "fake start failure"));
        }
        lock(&self.0.started).push(shared.clone());
        if !self.0.silent_start.load(Ordering::SeqCst) {
            push(shared, 1);
        }
        if self.0.die_on_start.load(Ordering::SeqCst) {
            shared.fail("fake stream died".into());
        }
        Ok(FakeStream { shared: shared.clone(), state: self.0.clone() })
    }

    fn display_shot(
        &self,
        display: &DisplayInfo,
        size: (u32, u32),
        _: bool,
        _: &CaptureConfig,
        seq: u64,
    ) -> Result<Frame> {
        self.0.display_shots.fetch_add(1, Ordering::SeqCst);
        Ok(shot(display.bounds, size, seq))
    }

    fn window_bounds(&self, window: u32) -> Option<Rect> {
        lock(&self.0.windows).get(&window).copied()
    }

    fn window_scale(&self, _: u32, _: &CaptureConfig) -> Option<f64> {
        *lock(&self.0.window_scale)
    }

    fn window_shot(
        &self,
        _: u32,
        bounds: Rect,
        size: (u32, u32),
        _: bool,
        _: &CaptureConfig,
        seq: u64,
    ) -> Result<Frame> {
        self.0.window_shots.fetch_add(1, Ordering::SeqCst);
        Ok(shot(bounds, size, seq))
    }
}

fn display(id: u32, bounds: Rect, scale: f64, is_main: bool) -> DisplayInfo {
    DisplayInfo { id: DisplayId(id), bounds, scale, is_main, name: Some(format!("Fake {id}")) }
}

/// Main display 100x60 pt @2x at the origin; display 2 is 80x50 pt @1x to its left.
fn two_displays() -> Vec<DisplayInfo> {
    vec![
        display(1, Rect::new(0.0, 0.0, 100.0, 60.0), 2.0, true),
        display(2, Rect::new(-80.0, 0.0, 80.0, 50.0), 1.0, false),
    ]
}

fn engine_with(config: CaptureConfig) -> (Engine<Fake>, Arc<FakeState>) {
    let fake = Fake::default();
    *lock(&fake.0.displays) = two_displays();
    let state = fake.0.clone();
    (Engine::new(fake, config.normalized()), state)
}

/// A stream frame rate for tests whose producer thread pushes a frame ~15 ms into a fresh
/// capture. At the default 60 fps the stream's quiet deadline (one frame interval plus a few
/// ms of latency slack, see `StreamShared::quiet_deadline`) is ~20 ms, so a hosted runner that
/// oversleeps the producer by a few ms makes the capture take the held frame as current before
/// the new one exists. At 4 fps the deadline is 250 ms away.
const PATIENT_FPS: u32 = 4;

/// Generous `fresh_wait` so a slow test machine never turns a fresh capture into a fallback,
/// and a slow frame rate so it never turns one into a quiet confirmation (see [`PATIENT_FPS`]).
fn engine() -> (Engine<Fake>, Arc<FakeState>) {
    engine_with(CaptureConfig {
        fresh_wait: Duration::from_secs(10),
        max_fps: PATIENT_FPS,
        ..CaptureConfig::default()
    })
}

fn cached(target: CaptureTarget) -> CaptureOptions {
    CaptureOptions { target, max_age_ms: 100, ..CaptureOptions::default() }
}

fn fresh(target: CaptureTarget) -> CaptureOptions {
    CaptureOptions { target, max_age_ms: 0, ..CaptureOptions::default() }
}

fn only_stream(state: &FakeState) -> Arc<StreamShared> {
    let started = lock(&state.started);
    assert_eq!(started.len(), 1, "expected exactly one stream");
    started[0].clone()
}

fn attempts(state: &FakeState) -> u64 {
    state.start_attempts.load(Ordering::SeqCst)
}

// -- permission and validation -----------------------------------------------------------------

#[test]
fn without_permission_every_capture_is_denied_and_nothing_starts() {
    let (engine, state) = engine();
    state.denied.store(true, Ordering::SeqCst);
    lock(&state.windows).insert(7, Rect::new(0.0, 0.0, 10.0, 10.0));
    for target in [
        CaptureTarget::MainDisplay,
        CaptureTarget::Display(DisplayId(2)),
        CaptureTarget::Window(WindowId(7)),
        CaptureTarget::Region(Rect::new(0.0, 0.0, 10.0, 10.0)),
    ] {
        for options in [cached(target), fresh(target)] {
            let err = engine.capture(&options).unwrap_err();
            assert!(matches!(err, Error::PermissionDenied(Permission::ScreenRecording)), "{target:?}: {err}");
        }
    }
    assert_eq!(attempts(&state), 0);
    assert_eq!(state.display_shots.load(Ordering::SeqCst) + state.window_shots.load(Ordering::SeqCst), 0);
    // Listing displays needs no permission.
    assert_eq!(engine.displays().unwrap(), two_displays());
}

#[test]
fn invalid_requests_are_rejected_before_anything_else() {
    let (engine, state) = engine();
    state.denied.store(true, Ordering::SeqCst);
    let zero = CaptureOptions { max_dimension: Some(0), ..CaptureOptions::default() };
    assert!(matches!(engine.capture(&zero), Err(Error::InvalidArgument(_))));
    for region in [
        Rect::new(0.0, 0.0, 0.0, 10.0),
        Rect::new(0.0, 0.0, 10.0, -1.0),
        Rect::new(f64::NAN, 0.0, 10.0, 10.0),
        Rect::new(0.0, 0.0, f64::INFINITY, 10.0),
    ] {
        let err = engine.capture(&cached(CaptureTarget::Region(region))).unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)), "{region:?}: {err}");
    }
}

// -- display streams ---------------------------------------------------------------------------

#[test]
fn repeated_cached_captures_share_one_stream_and_one_buffer() {
    let (engine, state) = engine();
    let options = cached(CaptureTarget::MainDisplay);
    let first = engine.capture(&options).unwrap();
    assert_eq!((first.width, first.height), (200, 120), "native pixels of a 100x60 pt @2x display");
    assert_eq!(first.bounds, Rect::new(0.0, 0.0, 100.0, 60.0));
    assert_eq!(first.stride, 200 * 4 + 8, "stride is carried through from the capture buffer");
    assert_eq!(first.rgba(3, 5), [1, 5, 3, 255]);

    let second = engine.capture(&options).unwrap();
    let third = engine.capture(&options).unwrap();
    assert!(Arc::ptr_eq(&first.data, &second.data) && Arc::ptr_eq(&first.data, &third.data));
    assert_eq!((first.sequence, second.sequence, third.sequence), (1, 1, 1));
    assert_eq!(attempts(&state), 1);

    let stats = engine.stats();
    assert_eq!((stats.streams_started, stats.active_streams), (1, 1));
    assert_eq!((stats.cached_captures, stats.one_shot_captures, stats.fresh_captures), (3, 0, 0));
}

#[test]
fn cached_capture_follows_the_stream() {
    let (engine, state) = engine();
    let options = cached(CaptureTarget::MainDisplay);
    assert_eq!(engine.capture(&options).unwrap().sequence, 1);
    let stream = only_stream(&state);
    push(&stream, 9);
    let frame = engine.capture(&options).unwrap();
    assert_eq!(frame.sequence, 2);
    assert_eq!(frame.rgba(0, 0), [9, 0, 0, 255]);
    assert!(frame.captured_at <= std::time::SystemTime::now());
}

#[test]
fn main_display_and_its_id_use_the_same_stream() {
    let (engine, state) = engine();
    let by_default = engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    let by_id = engine.capture(&cached(CaptureTarget::Display(DisplayId(1)))).unwrap();
    assert!(Arc::ptr_eq(&by_default.data, &by_id.data));
    assert_eq!(attempts(&state), 1);
}

#[test]
fn an_empty_display_list_is_an_error_not_an_empty_ok() {
    let (engine, state) = engine();
    let before = engine.displays().unwrap();
    assert!(!before.is_empty());
    lock(&state.displays).clear();
    state.generation.fetch_add(1, Ordering::SeqCst);
    assert!(matches!(engine.displays(), Err(Error::NotFound(_))));
    let err = engine.capture(&CaptureOptions::default()).unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err}");
    // The displays come back: so does the list.
    *lock(&state.displays) = before.clone();
    state.generation.fetch_add(1, Ordering::SeqCst);
    assert_eq!(engine.displays().unwrap(), before);
}

#[test]
fn display_ids_select_displays() {
    let (engine, state) = engine();
    let frame = engine.capture(&cached(CaptureTarget::Display(DisplayId(2)))).unwrap();
    assert_eq!((frame.width, frame.height), (80, 50));
    assert_eq!(frame.bounds, Rect::new(-80.0, 0.0, 80.0, 50.0));
    assert_eq!(frame.pixel_to_point(40.0, 25.0), Point::new(-40.0, 25.0));
    assert_eq!(only_stream(&state).key.source, FrameSource::Display(DisplayId(2)));

    let err = engine.capture(&cached(CaptureTarget::Display(DisplayId(99)))).unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err}");
}

#[test]
fn max_dimension_is_applied_by_the_stream_not_in_software() {
    let (engine, state) = engine();
    let options = CaptureOptions { max_dimension: Some(100), ..cached(CaptureTarget::MainDisplay) };
    let frame = engine.capture(&options).unwrap();
    assert_eq!((frame.width, frame.height), (100, 60));
    assert_eq!(frame.bounds, Rect::new(0.0, 0.0, 100.0, 60.0), "a scaled frame still covers the display");
    assert_eq!(frame.scale_x(), 1.0);
    let key = only_stream(&state).key;
    assert_eq!((key.width, key.height), (100, 60));
    // A limit above the native size changes nothing.
    let big = CaptureOptions { max_dimension: Some(4000), ..cached(CaptureTarget::Display(DisplayId(2))) };
    let frame = engine.capture(&big).unwrap();
    assert_eq!((frame.width, frame.height), (80, 50));
}

#[test]
fn cursor_and_size_variants_get_their_own_streams_up_to_the_limit() {
    let config = CaptureConfig { max_streams: 2, ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    let plain = cached(CaptureTarget::MainDisplay);
    let with_cursor = CaptureOptions { show_cursor: true, ..plain };
    let small = CaptureOptions { max_dimension: Some(50), ..plain };

    engine.capture(&plain).unwrap();
    std::thread::sleep(Duration::from_millis(2));
    engine.capture(&with_cursor).unwrap();
    assert_eq!((attempts(&state), engine.stats().active_streams), (2, 2));
    assert!(lock(&state.started)[1].key.show_cursor);

    // Alternating between live streams starts nothing new.
    engine.capture(&plain).unwrap();
    engine.capture(&with_cursor).unwrap();
    assert_eq!(attempts(&state), 2);

    // A third variant evicts the least recently used stream (`plain`).
    std::thread::sleep(Duration::from_millis(2));
    engine.capture(&with_cursor).unwrap();
    engine.capture(&small).unwrap();
    assert_eq!((attempts(&state), engine.stats().active_streams), (3, 2));
    assert_eq!(state.stops.load(Ordering::SeqCst), 1);
    assert!(!lock(&state.started)[0].is_running(), "the plain stream was evicted");
    assert!(lock(&state.started)[1].is_running());
}

// -- fresh captures ----------------------------------------------------------------------------

#[test]
fn fresh_capture_waits_for_a_frame_shown_after_the_call() {
    let (engine, state) = engine();
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    let stream = only_stream(&state);
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        push(&stream, 2)
    });
    let started = Instant::now();
    let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(10), "returned before the new frame existed");
    assert_eq!(frame.sequence, producer.join().unwrap());
    assert_eq!(frame.rgba(0, 0)[0], 2);
    let stats = engine.stats();
    assert_eq!((stats.fresh_captures, stats.fresh_fallbacks, stats.one_shot_captures), (1, 0, 0));
}

#[test]
fn fresh_capture_accepts_an_idle_confirmation_of_the_current_frame() {
    let (engine, state) = engine();
    let before = engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    let stream = only_stream(&state);
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        stream.slot.confirm(Instant::now());
    });
    let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    producer.join().unwrap();
    assert_eq!(frame.sequence, before.sequence, "an unchanged screen yields the same frame");
    assert!(Arc::ptr_eq(&frame.data, &before.data));
    assert_eq!(engine.stats().fresh_fallbacks, 0);
    assert_eq!(state.display_shots.load(Ordering::SeqCst), 0);
}

#[test]
fn a_quiet_stream_answers_a_fresh_capture_within_a_frame_without_a_one_shot() {
    // A static screen: ScreenCaptureKit sends nothing at all, not even idle samples.
    let (engine, state) = engine();
    let before = engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    let stream = only_stream(&state);
    stream.set_refresh_interval(Some(Duration::from_micros(8_333)));
    std::thread::sleep(Duration::from_millis(40)); // the last sample is long gone
    let called = Instant::now();
    let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    let took = called.elapsed();
    assert_eq!(frame.sequence, before.sequence, "the held frame is still current");
    // One refresh plus the minimum latency slack, nowhere near `fresh_wait` (10 s here).
    assert!(took >= Duration::from_micros(8_333 + 3_000), "{took:?}");
    assert!(took < Duration::from_secs(1), "{took:?}");
    let stats = engine.stats();
    assert_eq!(
        (stats.fresh_captures, stats.quiet_confirmations, stats.fresh_fallbacks, stats.one_shot_captures),
        (1, 1, 0, 0)
    );
    assert_eq!(state.display_shots.load(Ordering::SeqCst), 0);
}

#[test]
fn quiet_waits_at_least_one_frame_interval_after_the_latest_sample() {
    // A sample just arrived: the next one cannot come before the stream's minimum frame
    // interval (1/60 s by default), so silence only proves something after that.
    let (engine, state) = engine();
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    let stream = only_stream(&state);
    let pushed = Instant::now(); // just before the sample is noted
    push(&stream, 3);
    let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!(frame.rgba(0, 0)[0], 3);
    assert!(pushed.elapsed() >= Duration::from_micros(16_666), "{:?}", pushed.elapsed());
    assert_eq!(engine.stats().quiet_confirmations, 1);
}

#[test]
fn a_late_sample_shown_before_the_call_extends_the_quiet_window() {
    let (engine, state) = engine();
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    let stream = only_stream(&state);
    std::thread::sleep(Duration::from_millis(40));
    let shown_before_the_call = Instant::now();
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5));
        // Arrives after the call but was shown before it: newer pixels, not a confirmation.
        let arrived = Instant::now();
        stream.note_sample(arrived, shown_before_the_call, true);
        let meta = FrameMeta {
            width: stream.key.width,
            height: stream.key.height,
            stride: stream.key.width as usize * 4,
            format: stream.format,
            bounds: stream.bounds,
            displayed_at: shown_before_the_call,
        };
        let stride = meta.stride;
        stream.publish(meta, None, |b| fill(b, stride, 9));
        arrived
    });
    let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    let arrived = producer.join().unwrap();
    assert_eq!(frame.rgba(0, 0)[0], 9, "the late frame is the answer");
    assert!(arrived.elapsed() >= Duration::from_micros(16_666), "waited a frame after it");
    assert_eq!(engine.stats().quiet_confirmations, 1);
}

#[test]
fn fresh_capture_falls_back_to_a_one_shot_when_the_stream_is_suspended() {
    let config = CaptureConfig { fresh_wait: Duration::from_millis(60), ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    // The latest sample said capture is suspended (or blank): the held frame is not what is on
    // screen, so silence proves nothing.
    let now = Instant::now();
    only_stream(&state).note_sample(now, now, false);
    let started = Instant::now();
    let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(60), "should have waited out fresh_wait");
    assert_eq!(frame.rgba(0, 0)[0], TAG_SHOT);
    assert_eq!((frame.width, frame.height), (200, 120));
    assert!(frame.sequence > 1, "one-shots draw from the same sequence counter");
    let stats = engine.stats();
    assert_eq!((stats.fresh_fallbacks, stats.one_shot_captures, stats.fresh_captures), (1, 1, 0));
    assert_eq!(stats.quiet_confirmations, 0);
    assert_eq!(state.display_shots.load(Ordering::SeqCst), 1);
    // The stream itself is untouched and still serves cached captures.
    assert_eq!(engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap().sequence, 1);
}

#[test]
fn first_capture_can_be_fresh() {
    let (engine, state) = engine();
    // The stream's first frame is shown after the call, so no fallback is needed.
    let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!(frame.sequence, 1);
    assert_eq!(state.display_shots.load(Ordering::SeqCst), 0);
    assert_eq!(engine.stats().fresh_captures, 1);
}

// -- stream lifecycle --------------------------------------------------------------------------

#[test]
fn a_failed_stream_is_restarted_on_the_next_capture() {
    let (engine, state) = engine();
    let options = cached(CaptureTarget::MainDisplay);
    engine.capture(&options).unwrap();
    only_stream(&state).fail("display went away".into());
    assert_eq!(engine.stats().active_streams, 0);

    let frame = engine.capture(&options).unwrap();
    assert_eq!(attempts(&state), 2);
    assert_eq!(frame.sequence, 2);
    let stats = engine.stats();
    assert_eq!((stats.stream_errors, stats.streams_started, stats.active_streams), (1, 2, 1));
}

#[test]
fn a_fresh_capture_does_not_hang_on_a_stream_that_dies_mid_wait() {
    let config = CaptureConfig {
        fresh_wait: Duration::from_secs(5),
        max_fps: PATIENT_FPS,
        ..CaptureConfig::default()
    };
    let (engine, state) = engine_with(config);
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    let stream = only_stream(&state);
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        stream.fail("killed".into());
    });
    let started = Instant::now();
    let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    killer.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(frame.rgba(0, 0)[0], TAG_SHOT);
}

#[test]
fn a_stream_that_cannot_start_falls_back_and_is_not_retried_immediately() {
    let (engine, state) = engine();
    state.fail_start.store(true, Ordering::SeqCst);
    let options = cached(CaptureTarget::MainDisplay);
    let frame = engine.capture(&options).unwrap();
    assert_eq!(frame.rgba(0, 0)[0], TAG_SHOT);
    assert_eq!(attempts(&state), 1);

    // Within max_age the one-shot is reused; a fresh request takes another one-shot. Neither
    // hammers the failing stream.
    let again = engine.capture(&options).unwrap();
    assert!(Arc::ptr_eq(&frame.data, &again.data));
    engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!(attempts(&state), 1);
    assert_eq!(state.display_shots.load(Ordering::SeqCst), 2);
    assert_eq!(engine.stats().stream_errors, 1);
}

#[test]
fn a_stream_that_has_not_delivered_yet_is_kept_and_used_once_it_does() {
    // A stream is only obliged to speak when pixels change: one that starts on a still screen
    // without a first frame must neither fail the capture nor be restarted over and over.
    let config = CaptureConfig { timeout: Duration::from_millis(60), ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    state.silent_start.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let frame = engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(60), "gave the first frame a chance");
    assert_eq!(frame.rgba(0, 0)[0], TAG_SHOT);
    assert_eq!((state.stops.load(Ordering::SeqCst), engine.stats().active_streams), (0, 1));

    // Later captures neither wait for it again nor start another stream.
    let started = Instant::now();
    assert_eq!(engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap().rgba(0, 0)[0], TAG_SHOT);
    assert!(started.elapsed() < Duration::from_millis(50), "{:?}", started.elapsed());
    assert_eq!(attempts(&state), 1);
    let stats = engine.stats();
    assert_eq!((stats.one_shot_captures, stats.fresh_fallbacks, stats.stream_errors), (2, 0, 0));

    // The screen changes, the stream speaks, and from then on it serves captures.
    push(&only_stream(&state), 4);
    let frame = engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!(frame.rgba(0, 0)[0], 4);
    assert_eq!(state.display_shots.load(Ordering::SeqCst), 2);
}

#[test]
fn a_stream_that_never_delivers_anything_is_retired_and_restarted_after_a_back_off() {
    let config = CaptureConfig { timeout: Duration::from_millis(50), ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    state.silent_start.store(true, Ordering::SeqCst);
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    let first = only_stream(&state);
    std::thread::sleep(Duration::from_millis(50 * 4 + 20));
    // Served by a one-shot; the silent stream is retired as a failed start, not restarted yet.
    assert_eq!(engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap().rgba(0, 0)[0], TAG_SHOT);
    assert!(!first.is_running());
    assert_eq!((attempts(&state), engine.stats().stream_errors), (1, 1));
    assert_eq!(engine.stats().active_streams, 0);
}

#[test]
fn a_stream_that_dies_while_starting_is_an_error_and_is_stopped() {
    let (engine, state) = engine();
    state.silent_start.store(true, Ordering::SeqCst);
    state.die_on_start.store(true, Ordering::SeqCst);
    let frame = engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!(frame.rgba(0, 0)[0], TAG_SHOT);
    let stats = engine.stats();
    assert_eq!((stats.active_streams, stats.stream_errors >= 1), (0, true));
}

#[test]
fn start_failures_back_off_longer_each_time() {
    let mut failures = StartFailures::default();
    assert!(!failures.backing_off());
    let ago = |d: Duration| Instant::now().checked_sub(d);
    failures = StartFailures { count: 1, last: ago(Duration::from_millis(900)) };
    assert!(failures.backing_off());
    failures = StartFailures { count: 1, last: ago(Duration::from_millis(1100)) };
    assert!(!failures.backing_off(), "one failure: retry after a second");
    failures = StartFailures { count: 3, last: ago(Duration::from_millis(3500)) };
    assert!(failures.backing_off(), "third failure in a row: four seconds");
    failures = StartFailures { count: 40, last: ago(STREAM_RETRY_BACKOFF_MAX + Duration::from_secs(1)) };
    assert!(!failures.backing_off(), "the pause is capped");

    // A success resets the count, and one source's failures do not hold up another's.
    let (engine, state) = engine();
    let main = FrameSource::Display(DisplayId(1));
    let count = |engine: &Engine<Fake>| {
        lock(&engine.start_failures).iter().find(|(source, _)| *source == main).map(|(_, f)| f.count)
    };
    state.fail_start.store(true, Ordering::SeqCst);
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!((count(&engine), attempts(&state)), (Some(1), 1));
    state.fail_start.store(false, Ordering::SeqCst);
    let side = engine.capture(&cached(CaptureTarget::Display(DisplayId(2)))).unwrap();
    assert_eq!((side.rgba(0, 0)[0], attempts(&state)), (1, 2), "display 2 streams right away");
    assert_eq!(engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap().rgba(0, 0)[0], TAG_SHOT);
    assert_eq!(attempts(&state), 2, "the main display is still pausing");
    lock(&engine.start_failures)[0].1.last = ago(Duration::from_secs(2));
    assert_eq!(engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap().rgba(0, 0)[0], 1);
    assert_eq!((count(&engine), attempts(&state)), (None, 3));
}

#[test]
fn a_stream_reports_its_own_idle_limit_once() {
    // What the platform callback checks after each sample.
    let config = CaptureConfig { idle_stop: Some(Duration::from_millis(20)), ..CaptureConfig::default() };
    let key =
        StreamKey { source: FrameSource::Display(DisplayId(1)), width: 2, height: 2, show_cursor: false };
    let bounds = Rect::new(0.0, 0.0, 2.0, 2.0);
    let stream = Arc::new(StreamShared::new(key, bounds, 1.0, &config, Arc::default(), Arc::default()));
    push(&stream, 1);
    assert!(!stream.should_idle_stop(Instant::now()), "just started");
    std::thread::sleep(Duration::from_millis(30));

    // A watcher keeps it alive however long nobody captures.
    let pin = stream.pin();
    assert!(!stream.idle_expired(Instant::now()) && !stream.should_idle_stop(Instant::now()));
    drop(pin);
    assert!(!stream.should_idle_stop(Instant::now()), "the idle clock restarts when the watcher leaves");
    std::thread::sleep(Duration::from_millis(30));

    assert!(stream.idle_expired(Instant::now()));
    assert!(stream.should_idle_stop(Instant::now()));
    assert!(!stream.should_idle_stop(Instant::now()), "reported once");
    assert!(!stream.slot.has_frame(), "an idle stream releases its frame memory");
    assert_eq!(stream.counters.snapshot(0).streams_stopped, 1);
}

#[test]
fn an_idle_stream_is_stopped_without_any_sample_arriving_and_restarts_on_demand() {
    // Nothing calls back on a still screen (in the worst case), so the engine checks idle
    // limits on its own clock.
    let config = CaptureConfig { idle_stop: Some(Duration::from_millis(40)), ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    let options = cached(CaptureTarget::MainDisplay);
    engine.capture(&options).unwrap();
    let stream = only_stream(&state);
    assert!(stream.is_running());

    let deadline = Instant::now() + Duration::from_secs(5);
    while state.stops.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(state.stops.load(Ordering::SeqCst), 1, "the platform stream was told to stop");
    assert!(!stream.is_running() && !stream.slot.has_frame());
    assert_eq!(engine.stats().active_streams, 0);

    let frame = engine.capture(&options).unwrap();
    assert_eq!((attempts(&state), frame.sequence), (2, 2));
    let stats = engine.stats();
    assert_eq!((stats.streams_stopped, stats.active_streams), (1, 1));
}

#[test]
fn captures_keep_a_stream_from_idling_out() {
    // Gaps of 30 ms against a 300 ms idle limit (hosted runners have stalled threads for over
    // 100 ms), and 450 ms in all, so without the captures the stream would have idled out.
    let config = CaptureConfig { idle_stop: Some(Duration::from_millis(300)), ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    let options = cached(CaptureTarget::MainDisplay);
    engine.capture(&options).unwrap();
    let stream = only_stream(&state);
    for _ in 0..15 {
        std::thread::sleep(Duration::from_millis(30));
        engine.capture(&options).unwrap(); // fast path
        assert!(!stream.idle_expired(Instant::now()));
    }
    assert!(stream.is_running());
    assert_eq!((attempts(&state), state.stops.load(Ordering::SeqCst)), (1, 0));
}

#[test]
fn stop_and_drop_stop_every_stream() {
    let (engine, state) = engine();
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    engine.capture(&cached(CaptureTarget::Display(DisplayId(2)))).unwrap();
    assert_eq!(engine.stats().active_streams, 2);
    engine.stop();
    assert_eq!(state.stops.load(Ordering::SeqCst), 2);
    assert_eq!(engine.stats().active_streams, 0);

    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!(attempts(&state), 3);
    drop(engine);
    assert_eq!(state.stops.load(Ordering::SeqCst), 3);
}

#[test]
fn a_display_reconfiguration_restarts_affected_streams() {
    let (engine, state) = engine();
    let main = cached(CaptureTarget::MainDisplay);
    let side = cached(CaptureTarget::Display(DisplayId(2)));
    engine.capture(&main).unwrap();
    engine.capture(&side).unwrap();

    // The main display switches to a non-Retina mode; display 2 is untouched.
    lock(&state.displays)[0] = display(1, Rect::new(0.0, 0.0, 100.0, 60.0), 1.0, true);
    state.generation.fetch_add(1, Ordering::SeqCst);

    let frame = engine.capture(&main).unwrap();
    assert_eq!((frame.width, frame.height), (100, 60));
    assert_eq!(attempts(&state), 3);
    assert_eq!(state.stops.load(Ordering::SeqCst), 1, "only the main display's stream is replaced");
    assert_eq!(state.invalidations.load(Ordering::SeqCst), 1);
    engine.capture(&side).unwrap();
    assert_eq!(attempts(&state), 3);

    // A display that disappears is reported as such.
    lock(&state.displays).truncate(1);
    state.generation.fetch_add(1, Ordering::SeqCst);
    assert!(matches!(engine.capture(&side), Err(Error::NotFound(_))));
    assert_eq!(engine.displays().unwrap().len(), 1);
}

#[test]
fn a_reconfiguration_is_noticed_without_a_generation_bump() {
    // Processes without a run loop never get the reconfiguration callback; the display list is
    // re-read once its TTL passes.
    let (engine, state) = engine();
    let main = cached(CaptureTarget::MainDisplay);
    engine.capture(&main).unwrap();
    lock(&state.displays)[0] = display(1, Rect::new(0.0, 0.0, 120.0, 60.0), 2.0, true);
    assert_eq!(engine.capture(&main).unwrap().width, 200, "within the TTL the old layout is served");
    std::thread::sleep(TOPOLOGY_TTL + Duration::from_millis(50));
    let frame = engine.capture(&main).unwrap();
    assert_eq!((frame.width, frame.bounds.width), (240, 120.0));
}

// -- regions -----------------------------------------------------------------------------------

#[test]
fn regions_are_cropped_from_the_right_display_at_native_resolution() {
    let (engine, state) = engine();
    // On the @2x main display: 10..30 x 5..15 pt → pixels 20..60 x 10..30.
    let region = Rect::new(10.0, 5.0, 20.0, 10.0);
    let frame = engine.capture(&cached(CaptureTarget::Region(region))).unwrap();
    assert_eq!((frame.width, frame.height, frame.stride), (40, 20, 160));
    assert_eq!(frame.bounds, region);
    assert_eq!(frame.rgba(0, 0), [1, 10, 20, 255]);
    assert_eq!(frame.rgba(39, 19), [1, 29, 59, 255]);
    assert_eq!(only_stream(&state).key.source, FrameSource::Display(DisplayId(1)));

    // On display 2 (@1x, origin -80): global x -50 → local pixel 30.
    let region = Rect::new(-50.0, 10.0, 20.0, 10.0);
    let frame = engine.capture(&cached(CaptureTarget::Region(region))).unwrap();
    assert_eq!((frame.width, frame.height), (20, 10));
    assert_eq!(frame.bounds, region);
    assert_eq!(frame.rgba(0, 0), [1, 10, 30, 255]);
    assert_eq!(frame.point_to_pixel(Point::new(-45.0, 12.0)), (5.0, 2.0));
}

#[test]
fn regions_partly_off_screen_are_clipped_to_what_exists() {
    let (engine, _) = engine();
    let frame = engine.capture(&cached(CaptureTarget::Region(Rect::new(90.0, 50.0, 500.0, 500.0)))).unwrap();
    assert_eq!(frame.bounds, Rect::new(90.0, 50.0, 10.0, 10.0));
    assert_eq!((frame.width, frame.height), (20, 20));

    let err =
        engine.capture(&cached(CaptureTarget::Region(Rect::new(500.0, 500.0, 10.0, 10.0)))).unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err}");
}

#[test]
fn regions_spanning_displays_are_composited_at_the_higher_density() {
    let (engine, state) = engine();
    // 30 pt on display 2 (@1x, x -80..0), 10 pt on the main display (@2x).
    let region = Rect::new(-30.0, 0.0, 40.0, 20.0);
    let frame = engine.capture(&cached(CaptureTarget::Region(region))).unwrap();
    assert_eq!(frame.bounds, region);
    assert_eq!((frame.width, frame.height, frame.stride), (80, 40, 320));
    assert_eq!(frame.scale_x(), 2.0);
    // Left of the seam: display 2's pixel (50 + x/2, y/2), each repeated 2x2.
    assert_eq!(frame.rgba(0, 0), [1, 0, 50, 255]);
    assert_eq!(frame.rgba(1, 1), [1, 0, 50, 255]);
    assert_eq!(frame.rgba(59, 39), [1, 19, 79, 255]);
    // Right of it: the main display's own pixels, one for one.
    assert_eq!(frame.rgba(60, 0), [1, 0, 0, 255]);
    assert_eq!(frame.rgba(79, 39), [1, 39, 19, 255]);
    assert_eq!(frame.point_to_pixel(Point::new(0.0, 0.0)), (60.0, 0.0));
    assert_eq!((attempts(&state), engine.stats().composited_regions), (2, 1));
    assert_eq!(frame.sequence, 3, "a composite is its own image");

    // Nothing changed on either display: the same composite comes back.
    let again = engine.capture(&cached(CaptureTarget::Region(region))).unwrap();
    assert!(Arc::ptr_eq(&frame.data, &again.data));
    assert_eq!(engine.stats().composited_regions, 1);

    // One display changes: a new composite, with the other half untouched.
    let side = lock(&state.started)
        .iter()
        .find(|s| s.key.source == FrameSource::Display(DisplayId(2)))
        .unwrap()
        .clone();
    push(&side, 9);
    let third = engine.capture(&cached(CaptureTarget::Region(region))).unwrap();
    assert_eq!((third.rgba(0, 0)[0], third.rgba(60, 0)[0]), (9, 1));
    assert!(third.sequence > frame.sequence);

    // The size limit applies to the assembled image.
    let small = CaptureOptions { max_dimension: Some(40), ..cached(CaptureTarget::Region(region)) };
    let frame = engine.capture(&small).unwrap();
    assert_eq!((frame.width, frame.height, frame.bounds), (40, 20, region));
}

#[test]
fn regions_spanning_displays_leave_uncovered_corners_transparent() {
    let (engine, _) = engine();
    // Display 2 is only 50 pt tall, the main one 60: below y = 50 only the right part exists.
    let region = Rect::new(-10.0, 40.0, 20.0, 20.0);
    let frame = engine.capture(&fresh(CaptureTarget::Region(region))).unwrap();
    assert_eq!((frame.bounds, frame.width, frame.height), (region, 40, 40));
    assert_eq!(frame.rgba(0, 0), [1, 40, 70, 255]);
    assert_eq!(frame.rgba(0, 39), [0, 0, 0, 0], "no display there");
    assert_eq!(frame.rgba(20, 39), [1, 119, 0, 255]);
}

#[test]
fn composited_regions_work_from_one_shots_too() {
    let config = CaptureConfig { streaming: false, ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    let frame = engine.capture(&fresh(CaptureTarget::Region(Rect::new(-30.0, 0.0, 40.0, 20.0)))).unwrap();
    assert_eq!((frame.width, frame.height), (80, 40));
    assert_eq!((frame.rgba(0, 0)[0], frame.rgba(60, 0)[0]), (TAG_SHOT, TAG_SHOT));
    assert_eq!((attempts(&state), state.display_shots.load(Ordering::SeqCst)), (0, 2));
}

#[test]
fn region_max_dimension_scales_only_the_crop() {
    let (engine, state) = engine();
    let options = CaptureOptions {
        max_dimension: Some(10),
        ..cached(CaptureTarget::Region(Rect::new(0.0, 0.0, 20.0, 10.0)))
    };
    let frame = engine.capture(&options).unwrap();
    assert_eq!((frame.width, frame.height), (10, 5));
    assert_eq!(frame.bounds, Rect::new(0.0, 0.0, 20.0, 10.0));
    let key = only_stream(&state).key;
    assert_eq!((key.width, key.height), (200, 120), "regions read the native-resolution stream");
    // Box filter over 4x4 blocks of the x gradient: mean of 0..4 = 1.5 → 2, of 4..8 = 5.5 → 6.
    assert_eq!((frame.rgba(0, 0)[2], frame.rgba(1, 0)[2]), (2, 6));
}

#[test]
fn an_unchanged_screen_reuses_the_previous_crop() {
    let (engine, state) = engine();
    let options = cached(CaptureTarget::Region(Rect::new(10.0, 10.0, 20.0, 20.0)));
    let first = engine.capture(&options).unwrap();
    let second = engine.capture(&options).unwrap();
    assert!(Arc::ptr_eq(&first.data, &second.data));
    assert_eq!(first.sequence, second.sequence);

    push(&only_stream(&state), 7);
    let third = engine.capture(&options).unwrap();
    assert!(!Arc::ptr_eq(&first.data, &third.data));
    assert_eq!(third.rgba(0, 0)[0], 7);
    assert!(third.sequence > first.sequence);
}

#[test]
fn fresh_regions_wait_for_the_stream_too() {
    let (engine, state) = engine();
    let region = CaptureTarget::Region(Rect::new(0.0, 0.0, 10.0, 10.0));
    engine.capture(&cached(region)).unwrap();
    let stream = only_stream(&state);
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        push(&stream, 3)
    });
    let frame = engine.capture(&fresh(region)).unwrap();
    assert_eq!(frame.sequence, producer.join().unwrap());
    assert_eq!(frame.rgba(0, 0)[0], 3);
}

// -- windows -----------------------------------------------------------------------------------

#[test]
fn windows_are_one_shots_sized_from_their_bounds() {
    let (engine, state) = engine();
    let bounds = Rect::new(20.0, 10.0, 40.0, 30.0);
    lock(&state.windows).insert(7, bounds);

    // No scale from the platform: use the display under the window (@2x).
    let frame = engine.capture(&fresh(CaptureTarget::Window(WindowId(7)))).unwrap();
    assert_eq!((frame.width, frame.height, frame.bounds), (80, 60, bounds));

    *lock(&state.window_scale) = Some(1.0);
    let frame = engine.capture(&fresh(CaptureTarget::Window(WindowId(7)))).unwrap();
    assert_eq!((frame.width, frame.height), (40, 30));

    let limited = CaptureOptions { max_dimension: Some(20), ..fresh(CaptureTarget::Window(WindowId(7))) };
    let frame = engine.capture(&limited).unwrap();
    assert_eq!((frame.width, frame.height), (20, 15));

    assert_eq!(attempts(&state), 0, "window captures never start a display stream");
    assert_eq!(engine.stats().one_shot_captures, 3);
    let err = engine.capture(&fresh(CaptureTarget::Window(WindowId(8)))).unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err}");
}

#[test]
fn window_on_a_secondary_display_uses_that_displays_scale() {
    let (engine, state) = engine();
    lock(&state.windows).insert(3, Rect::new(-70.0, 5.0, 30.0, 20.0));
    let frame = engine.capture(&fresh(CaptureTarget::Window(WindowId(3)))).unwrap();
    assert_eq!((frame.width, frame.height), (30, 20));
    // Entirely off screen: the main display's scale.
    lock(&state.windows).insert(4, Rect::new(5000.0, 5000.0, 30.0, 20.0));
    let frame = engine.capture(&fresh(CaptureTarget::Window(WindowId(4)))).unwrap();
    assert_eq!((frame.width, frame.height), (60, 40));
}

#[test]
fn one_shots_are_reused_only_within_max_age() {
    let (engine, state) = engine();
    lock(&state.windows).insert(7, Rect::new(0.0, 0.0, 10.0, 10.0));
    let options = CaptureOptions { max_age_ms: 40, ..fresh(CaptureTarget::Window(WindowId(7))) };
    let first = engine.capture(&options).unwrap();
    let second = engine.capture(&options).unwrap();
    assert!(Arc::ptr_eq(&first.data, &second.data));
    assert_eq!(state.window_shots.load(Ordering::SeqCst), 1);

    // Different options are a different image.
    engine.capture(&CaptureOptions { show_cursor: true, ..options }).unwrap();
    assert_eq!(state.window_shots.load(Ordering::SeqCst), 2);

    std::thread::sleep(Duration::from_millis(60));
    let third = engine.capture(&options).unwrap();
    assert!(third.sequence > first.sequence);
    assert_eq!(state.window_shots.load(Ordering::SeqCst), 3);

    // max_age 0 never reuses.
    engine.capture(&fresh(CaptureTarget::Window(WindowId(7)))).unwrap();
    assert_eq!(state.window_shots.load(Ordering::SeqCst), 4);
}

// -- streaming disabled ------------------------------------------------------------------------

#[test]
fn without_streaming_everything_is_a_one_shot() {
    let config = CaptureConfig { streaming: false, ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    let options = CaptureOptions { max_age_ms: 40, max_dimension: Some(50), ..CaptureOptions::default() };
    let first = engine.capture(&options).unwrap();
    assert_eq!((first.width, first.height), (50, 30));
    let second = engine.capture(&options).unwrap();
    assert!(Arc::ptr_eq(&first.data, &second.data));
    // A different size is not served from the cached shot.
    let native = engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!(native.width, 200);
    // Regions crop a one-shot of their display.
    let region = engine.capture(&fresh(CaptureTarget::Region(Rect::new(1.0, 1.0, 4.0, 4.0)))).unwrap();
    assert_eq!((region.width, region.rgba(0, 0)), (8, [TAG_SHOT, 2, 2, 255]));
    assert_eq!(attempts(&state), 0);
    assert_eq!(state.display_shots.load(Ordering::SeqCst), 3);
}

// -- sequence and timing -----------------------------------------------------------------------

#[test]
fn sequence_numbers_are_unique_across_streams_and_one_shots() {
    let (engine, state) = engine();
    lock(&state.windows).insert(7, Rect::new(0.0, 0.0, 10.0, 10.0));
    let mut seen = std::collections::BTreeSet::new();
    seen.insert(engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap().sequence);
    seen.insert(engine.capture(&cached(CaptureTarget::Display(DisplayId(2)))).unwrap().sequence);
    seen.insert(engine.capture(&fresh(CaptureTarget::Window(WindowId(7)))).unwrap().sequence);
    for stream in lock(&state.started).iter() {
        seen.insert(push(stream, 5));
    }
    seen.insert(engine.capture(&fresh(CaptureTarget::Window(WindowId(7)))).unwrap().sequence);
    assert_eq!(seen.len(), 6, "{seen:?}");
    assert_eq!(seen.iter().copied().collect::<Vec<_>>(), (1..=6).collect::<Vec<_>>());
}

#[test]
fn concurrent_captures_race_safely_with_a_60hz_producer() {
    let (engine, state) = engine();
    let engine = Arc::new(engine);
    let options = cached(CaptureTarget::MainDisplay);
    engine.capture(&options).unwrap();
    let stream = only_stream(&state);
    let done = Arc::new(AtomicBool::new(false));
    let producer = {
        let done = done.clone();
        std::thread::spawn(move || {
            let mut tag = 0u8;
            while !done.load(Ordering::Relaxed) {
                tag = tag.wrapping_add(1);
                push(&stream, tag);
                std::thread::sleep(Duration::from_micros(200));
            }
        })
    };
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let engine = engine.clone();
            std::thread::spawn(move || {
                let mut last = 0;
                for _ in 0..20_000 {
                    let frame = engine.capture(&options).unwrap();
                    assert!(frame.sequence >= last);
                    last = frame.sequence;
                    // Every pixel of a frame carries the same tag: no torn reads.
                    assert_eq!(frame.rgba(0, 0)[0], frame.rgba(199, 119)[0]);
                }
            })
        })
        .collect();
    readers.into_iter().for_each(|r| r.join().unwrap());
    done.store(true, Ordering::Relaxed);
    producer.join().unwrap();
    assert_eq!(attempts(&state), 1);
}

/// Not a benchmark, but a guard: the cached path must stay far below a millisecond even in an
/// unoptimised build. Run with `--release -- --nocapture` to see the real figure.
#[test]
fn cached_capture_is_far_below_a_millisecond() {
    let (engine, _) = engine();
    let options = cached(CaptureTarget::MainDisplay);
    engine.capture(&options).unwrap();
    const ROUNDS: u32 = 200_000;
    let started = Instant::now();
    for _ in 0..ROUNDS {
        std::hint::black_box(engine.capture(std::hint::black_box(&options)).unwrap());
    }
    let each = started.elapsed() / ROUNDS;
    eprintln!("cached capture through the engine: {each:?} per call");
    assert!(each < Duration::from_micros(100), "cached capture took {each:?}");
}

// -- fresh waits on streams that never confirm ---------------------------------------------------

#[test]
fn an_untrusted_stream_that_never_confirms_an_unchanged_screen_is_not_waited_on_for_long() {
    // If the platform only calls back when pixels change, waiting out `fresh_wait` on every
    // fresh capture of a still screen is wasted: a changed frame would have arrived within a
    // couple of frame intervals. At 10 fps that short wait is 202 ms: long enough that the
    // producer below wins it even on a runner that oversleeps, still well under `fresh_wait`.
    let config =
        CaptureConfig { fresh_wait: Duration::from_millis(400), max_fps: 10, ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    // Its silence cannot be trusted either (the latest sample did not vouch for the screen),
    // so the quiet rule does not apply.
    let now = Instant::now();
    only_stream(&state).note_sample(now, now, false);
    let timed = || {
        let started = Instant::now();
        let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
        (started.elapsed(), frame.rgba(0, 0)[0])
    };
    for _ in 0..SILENT_WAITS_TOLERATED {
        let (took, tag) = timed();
        assert!(took >= Duration::from_millis(400) && tag == TAG_SHOT, "{took:?}");
    }
    let (took, tag) = timed();
    assert!(took < Duration::from_millis(300) && took >= Duration::from_millis(20), "{took:?}");
    assert_eq!(tag, TAG_SHOT, "the truth still comes from a one-shot");

    // A changed frame arriving during the short wait is still picked up.
    let stream = only_stream(&state);
    let producer = {
        let stream = stream.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            push(&stream, 6)
        })
    };
    assert_eq!(timed().1, 6);
    producer.join().unwrap();

    // Once the stream does confirm an unchanged screen, it is trusted with the full wait again.
    stream.confirm_idle(Instant::now());
    assert_eq!(stream.fresh_wait(Duration::from_millis(400)), Duration::from_millis(400));
    assert_eq!(engine.stats().idle_frames, 1);
}

// -- copy on demand ----------------------------------------------------------------------------

fn on_demand() -> (Engine<Fake>, Arc<FakeState>) {
    engine_with(CaptureConfig {
        copy_mode: CopyMode::OnDemand,
        fresh_wait: Duration::from_secs(10),
        max_fps: PATIENT_FPS,
        ..CaptureConfig::default()
    })
}

#[test]
fn on_demand_streams_copy_only_frames_that_are_captured() {
    let (engine, state) = on_demand();
    let reads = buffer_reads();
    let options = cached(CaptureTarget::MainDisplay);
    let first = engine.capture(&options).unwrap();
    assert_eq!((first.sequence, first.rgba(3, 5)), (1, [1, 5, 3, 255]));
    let again = engine.capture(&options).unwrap();
    assert!(Arc::ptr_eq(&first.data, &again.data), "one copy serves every capture of a frame");
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    // A busy screen nobody looks at costs no copies.
    let stream = only_stream(&state);
    for tag in 2..=60 {
        push(&stream, tag);
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let frame = engine.capture(&options).unwrap();
    assert_eq!((frame.sequence, frame.rgba(0, 0)[0]), (60, 60));
    assert_eq!(first.rgba(0, 0)[0], 1, "frames handed out earlier are untouched");
    let stats = engine.stats();
    assert_eq!((reads.load(Ordering::SeqCst), stats.on_demand_copies, stats.frames_received), (2, 2, 60));

    // Fresh captures and regions work the same way.
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        push(&stream, 61)
    });
    let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!(frame.sequence, producer.join().unwrap());
    let region = engine.capture(&cached(CaptureTarget::Region(Rect::new(10.0, 5.0, 20.0, 10.0)))).unwrap();
    assert_eq!((region.width, region.rgba(0, 0)), (40, [61, 10, 20, 255]));
    assert_eq!(engine.stats().on_demand_copies, 3, "the region reused the frame already copied");
}

#[test]
fn views_read_on_demand_frames_in_place() {
    let (engine, state) = on_demand();
    let reads = buffer_reads();
    let options = cached(CaptureTarget::MainDisplay);
    let mut seen = Vec::new();
    for tag in [1u8, 2, 3] {
        if tag > 1 {
            push(&only_stream(&state), tag);
        }
        engine
            .with_frame(&options, &mut |view| {
                assert_eq!((view.width, view.height, view.stride), (200, 120, 808));
                assert_eq!(view.bounds, Rect::new(0.0, 0.0, 100.0, 60.0));
                assert_eq!(view.rgba(7, 9), [tag, 9, 7, 255]);
                seen.push(view.sequence);
            })
            .unwrap();
    }
    assert_eq!(seen, [1, 2, 3]);
    let stats = engine.stats();
    assert_eq!((reads.load(Ordering::SeqCst), stats.on_demand_copies, stats.borrowed_views), (0, 0, 3));
    assert_eq!((attempts(&state), stats.one_shot_captures), (1, 0));

    // A fresh view waits for the stream like a fresh capture.
    let stream = only_stream(&state);
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        push(&stream, 4)
    });
    let mut sequence = 0;
    engine.with_frame(&fresh(CaptureTarget::MainDisplay), &mut |view| sequence = view.sequence).unwrap();
    assert_eq!(sequence, producer.join().unwrap());
}

#[test]
fn views_fall_back_to_ordinary_captures() {
    // Eager stream: the view borrows the published copy.
    let (engine, state) = engine();
    let mut tags = Vec::new();
    engine
        .with_frame(&cached(CaptureTarget::MainDisplay), &mut |view| tags.push(view.rgba(0, 0)[0]))
        .unwrap();
    // Regions and windows are captured normally and lent.
    lock(&state.windows).insert(7, Rect::new(0.0, 0.0, 10.0, 10.0));
    let mut sizes = Vec::new();
    for target in [CaptureTarget::Region(Rect::new(0.0, 0.0, 10.0, 5.0)), CaptureTarget::Window(WindowId(7))]
    {
        engine.with_frame(&cached(target), &mut |view| sizes.push((view.width, view.height))).unwrap();
    }
    assert_eq!((tags, sizes), (vec![1], vec![(20, 10), (20, 20)]));

    // No streaming: a one-shot is lent.
    let (engine, state) = engine_with(CaptureConfig { streaming: false, ..CaptureConfig::default() });
    let mut tag = 0;
    engine.with_frame(&fresh(CaptureTarget::MainDisplay), &mut |view| tag = view.rgba(0, 0)[0]).unwrap();
    assert_eq!((tag, state.display_shots.load(Ordering::SeqCst)), (TAG_SHOT, 1));

    // Errors are the same as for captures.
    state.denied.store(true, Ordering::SeqCst);
    let denied = engine.with_frame(&cached(CaptureTarget::MainDisplay), &mut |_| panic!("no frame"));
    assert!(matches!(denied, Err(Error::PermissionDenied(_))));
    let invalid = CaptureOptions { max_dimension: Some(0), ..CaptureOptions::default() };
    assert!(matches!(engine.with_frame(&invalid, &mut |_| ()), Err(Error::InvalidArgument(_))));
}

// -- window streams ----------------------------------------------------------------------------

fn window_streaming() -> (Engine<Fake>, Arc<FakeState>) {
    engine_with(CaptureConfig {
        window_streams: true,
        fresh_wait: Duration::from_secs(10),
        max_fps: PATIENT_FPS,
        ..CaptureConfig::default()
    })
}

#[test]
fn window_streams_serve_repeated_captures_without_one_shots() {
    let (engine, state) = window_streaming();
    let bounds = Rect::new(20.0, 10.0, 40.0, 30.0);
    lock(&state.windows).insert(7, bounds);
    let target = CaptureTarget::Window(WindowId(7));
    let first = engine.capture(&cached(target)).unwrap();
    assert_eq!((first.width, first.height, first.bounds), (80, 60, bounds));
    assert_eq!(first.rgba(3, 5), [1, 5, 3, 255]);
    let stream = only_stream(&state);
    assert_eq!(
        stream.key,
        StreamKey { source: FrameSource::Window(WindowId(7)), width: 80, height: 60, show_cursor: false }
    );

    let second = engine.capture(&cached(target)).unwrap();
    assert!(Arc::ptr_eq(&first.data, &second.data));
    push(&stream, 5);
    assert_eq!(engine.capture(&cached(target)).unwrap().rgba(0, 0)[0], 5);

    // Fresh captures wait for the window's own stream.
    let producer = {
        let stream = stream.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            push(&stream, 6)
        })
    };
    assert_eq!(engine.capture(&fresh(target)).unwrap().sequence, producer.join().unwrap());
    assert_eq!((attempts(&state), state.window_shots.load(Ordering::SeqCst)), (1, 0));
    assert_eq!(engine.stats().one_shot_captures, 0);

    // A display capture alongside uses its own stream.
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!((attempts(&state), engine.stats().active_streams), (2, 2));
}

#[test]
fn a_moved_window_keeps_its_stream_and_reports_its_new_place() {
    let (engine, state) = window_streaming();
    lock(&state.windows).insert(7, Rect::new(20.0, 10.0, 40.0, 30.0));
    let target = CaptureTarget::Window(WindowId(7));
    let before = engine.capture(&cached(target)).unwrap();
    lock(&state.windows).insert(7, Rect::new(50.0, 25.0, 40.0, 30.0));
    let after = engine.capture(&cached(target)).unwrap();
    assert_eq!(after.bounds, Rect::new(50.0, 25.0, 40.0, 30.0));
    assert!(Arc::ptr_eq(&before.data, &after.data), "same pixels, new position");
    assert_eq!(after.pixel_to_point(40.0, 30.0), Point::new(70.0, 40.0));
    assert_eq!(attempts(&state), 1);

    // Onto a display with another pixel density: the window is rendered anew, so is the stream.
    lock(&state.windows).insert(7, Rect::new(-70.0, 5.0, 40.0, 30.0));
    let moved = engine.capture(&cached(target)).unwrap();
    assert_eq!((moved.width, moved.height, moved.bounds.x), (40, 30, -70.0));
    assert_eq!(attempts(&state), 2);
}

#[test]
fn a_resized_window_gets_a_new_stream_and_a_closed_one_is_not_found() {
    let (engine, state) = window_streaming();
    lock(&state.windows).insert(7, Rect::new(20.0, 10.0, 40.0, 30.0));
    let target = CaptureTarget::Window(WindowId(7));
    engine.capture(&cached(target)).unwrap();
    lock(&state.windows).insert(7, Rect::new(20.0, 10.0, 50.0, 30.0));
    let frame = engine.capture(&cached(target)).unwrap();
    assert_eq!((frame.width, frame.height), (100, 60));
    assert_eq!((attempts(&state), state.stops.load(Ordering::SeqCst)), (2, 1), "old size stopped");
    assert_eq!(engine.stats().active_streams, 1);

    // A size limit is a different stream of the same window, kept alongside.
    let small = CaptureOptions { max_dimension: Some(50), ..cached(target) };
    assert_eq!(engine.capture(&small).unwrap().width, 50);
    assert_eq!((attempts(&state), engine.stats().active_streams), (3, 2));

    lock(&state.windows).remove(&7);
    assert!(matches!(engine.capture(&cached(target)), Err(Error::NotFound(_))));
}

#[test]
fn window_streams_fall_back_to_one_shots_when_they_cannot_start() {
    let (engine, state) = window_streaming();
    lock(&state.windows).insert(7, Rect::new(0.0, 0.0, 10.0, 10.0));
    state.fail_start.store(true, Ordering::SeqCst);
    let options = CaptureOptions { max_age_ms: 500, ..fresh(CaptureTarget::Window(WindowId(7))) };
    let first = engine.capture(&options).unwrap();
    assert_eq!(first.rgba(0, 0)[0], TAG_SHOT);
    let second = engine.capture(&options).unwrap();
    assert!(Arc::ptr_eq(&first.data, &second.data), "one-shots are reused within max_age");
    assert_eq!((attempts(&state), state.window_shots.load(Ordering::SeqCst)), (1, 1));
}

#[test]
fn window_streams_are_opt_in() {
    let (engine, state) = engine();
    lock(&state.windows).insert(7, Rect::new(0.0, 0.0, 10.0, 10.0));
    engine.capture(&cached(CaptureTarget::Window(WindowId(7)))).unwrap();
    assert_eq!((attempts(&state), state.window_shots.load(Ordering::SeqCst)), (0, 1));
}

// -- change notification -----------------------------------------------------------------------

fn expect_change(wake: Wake) -> (u64, FrameChange) {
    match wake {
        Wake::Changed { count, change } => (count, change),
        other => panic!("expected a change, got {other:?}"),
    }
}

#[test]
fn callbacks_receive_every_changed_frame_with_dirty_areas_in_points() {
    let (engine, state) = engine();
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    let stream = only_stream(&state);
    assert!(!stream.wants_dirty(), "nobody listens: the platform skips decoding dirty rectangles");

    let seen = Arc::new(Mutex::new(Vec::new()));
    let subscription = {
        let seen = seen.clone();
        engine.on_change(move |change| lock(&seen).push(change.clone()))
    };
    assert!(stream.wants_dirty());
    // The @2x display: pixel rect (20, 10, 40, 20) is (10, 5, 20, 10) in points.
    let sequence = push_dirty(&stream, 2, Some(&[PixelRect { x: 20, y: 10, width: 40, height: 20 }]));
    push(&stream, 3);
    stream.confirm_idle(Instant::now()); // not a change
    {
        let seen = lock(&seen);
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].source, FrameSource::Display(DisplayId(1)));
        assert_eq!((seen[0].sequence, seen[0].bounds), (sequence, Rect::new(0.0, 0.0, 100.0, 60.0)));
        assert_eq!(seen[0].dirty.as_deref(), Some(&[Rect::new(10.0, 5.0, 20.0, 10.0)][..]));
        assert_eq!(seen[0].dirty_bounds(), Rect::new(10.0, 5.0, 20.0, 10.0));
        assert_eq!((seen[1].dirty.clone(), seen[1].dirty_bounds()), (None, seen[1].bounds));
        // By the time the callback runs, a capture returns the frame it announces.
        assert_eq!(engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap().sequence, seen[1].sequence);
    }
    drop(subscription);
    push(&stream, 4);
    assert_eq!(lock(&seen).len(), 2);
    assert!(!stream.wants_dirty());
}

#[test]
fn watching_a_display_starts_its_stream_and_wakes_on_changes() {
    let (engine, state) = engine();
    let signal = engine.watch(&cached(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!(signal.sources(), [FrameSource::Display(DisplayId(1))]);
    assert_eq!((attempts(&state), signal.count()), (1, 0), "the first frame predates the watch");
    assert_eq!(signal.wait(0, Duration::from_millis(10)), Wake::TimedOut);

    let stream = only_stream(&state);
    let producer = {
        let stream = stream.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            push(&stream, 2)
        })
    };
    let started = Instant::now();
    let (count, change) = expect_change(signal.wait(0, Duration::from_secs(10)));
    assert!(started.elapsed() >= Duration::from_millis(15) && started.elapsed() < Duration::from_secs(5));
    assert_eq!((count, change.sequence), (1, producer.join().unwrap()));
    // The watcher shares the stream captures use.
    assert_eq!(engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap().sequence, change.sequence);
    assert_eq!(attempts(&state), 1);

    // Changes on other displays are not this signal's business; the catch-all signal sees both.
    let all = engine.changes();
    engine.capture(&cached(CaptureTarget::Display(DisplayId(2)))).unwrap();
    let side = lock(&state.started)[1].clone();
    push(&side, 3);
    push(&stream, 4);
    assert_eq!((signal.count(), all.count()), (2, 3), "display 2's first frame, then one change each");
    assert_eq!(all.last_change().unwrap().source, FrameSource::Display(DisplayId(1)));

    assert!(signal.wait_quiet(Duration::from_millis(20), Duration::from_secs(5)));
}

#[test]
fn a_watched_stream_is_exempt_from_the_idle_limit_until_the_watch_ends() {
    let config = CaptureConfig { idle_stop: Some(Duration::from_millis(30)), ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    let signal = engine.watch(&cached(CaptureTarget::MainDisplay)).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!((state.stops.load(Ordering::SeqCst), engine.stats().active_streams), (0, 1));
    assert!(!signal.is_stopped());

    drop(signal);
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.stops.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(state.stops.load(Ordering::SeqCst), 1, "unwatched and unread: stopped");
}

#[test]
fn watching_a_region_reports_only_changes_that_touch_it() {
    let (engine, state) = engine();
    // On the @2x main display: points 10..30 x 5..15 are pixels 20..60 x 10..30.
    let signal = engine.watch(&cached(CaptureTarget::Region(Rect::new(10.0, 5.0, 20.0, 10.0)))).unwrap();
    let stream = only_stream(&state);
    assert_eq!((stream.key.width, stream.key.height), (200, 120), "regions watch the native stream");

    push_dirty(&stream, 2, Some(&[PixelRect { x: 100, y: 100, width: 10, height: 10 }]));
    assert_eq!(signal.count(), 0, "elsewhere on the display");
    push_dirty(
        &stream,
        3,
        Some(&[
            PixelRect { x: 0, y: 0, width: 5, height: 5 },
            PixelRect { x: 50, y: 20, width: 30, height: 30 },
        ]),
    );
    assert_eq!(signal.count(), 1);
    push(&stream, 4);
    assert_eq!(signal.count(), 2, "unknown dirty area: assume the region changed");

    // A region across two displays watches both.
    let both = engine.watch(&cached(CaptureTarget::Region(Rect::new(-30.0, 0.0, 40.0, 20.0)))).unwrap();
    assert_eq!(both.sources().len(), 2);
    assert_eq!(attempts(&state), 2);
    let off = engine.watch(&cached(CaptureTarget::Region(Rect::new(900.0, 900.0, 5.0, 5.0))));
    assert!(matches!(off, Err(Error::NotFound(_))));
}

#[test]
fn watching_a_window_uses_a_window_stream_even_when_captures_do_not() {
    let (engine, state) = engine();
    lock(&state.windows).insert(7, Rect::new(20.0, 10.0, 40.0, 30.0));
    let signal = engine.watch(&cached(CaptureTarget::Window(WindowId(7)))).unwrap();
    assert_eq!(signal.sources(), [FrameSource::Window(WindowId(7))]);
    let stream = only_stream(&state);
    push(&stream, 2);
    let (_, change) = expect_change(signal.wait(0, Duration::ZERO));
    assert_eq!(
        (change.source, change.bounds),
        (FrameSource::Window(WindowId(7)), Rect::new(20.0, 10.0, 40.0, 30.0))
    );
    assert!(matches!(engine.watch(&cached(CaptureTarget::Window(WindowId(8)))), Err(Error::NotFound(_))));
}

#[test]
fn a_watch_is_told_when_its_stream_stops() {
    let (engine, state) = engine();
    let signal = engine.watch(&cached(CaptureTarget::MainDisplay)).unwrap();
    let stream = only_stream(&state);
    let killer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        stream.fail("display went away".into());
    });
    let started = Instant::now();
    assert_eq!(signal.wait(0, Duration::from_secs(10)), Wake::Stopped);
    assert!(started.elapsed() < Duration::from_secs(5));
    killer.join().unwrap();
    assert!(signal.is_stopped());
    assert!(signal.wait_quiet(Duration::from_secs(5), Duration::from_secs(10)), "nothing more will come");
}

#[test]
fn watching_needs_permission_and_streaming() {
    let (engine, state) = engine();
    state.denied.store(true, Ordering::SeqCst);
    assert!(matches!(engine.watch(&CaptureOptions::default()), Err(Error::PermissionDenied(_))));
    assert_eq!(attempts(&state), 0);
    let (one_shots, _) = engine_with(CaptureConfig { streaming: false, ..CaptureConfig::default() });
    assert!(matches!(one_shots.watch(&CaptureOptions::default()), Err(Error::Unsupported(_))));
    let (failing, state) = engine_with(CaptureConfig::default());
    state.fail_start.store(true, Ordering::SeqCst);
    assert!(matches!(failing.watch(&CaptureOptions::default()), Err(Error::Platform { .. })));
}

// -- reconfiguration notices -------------------------------------------------------------------

#[test]
fn a_reconfiguration_notice_stops_affected_streams_at_once() {
    let (engine, state) = engine();
    let main = cached(CaptureTarget::MainDisplay);
    engine.capture(&main).unwrap();
    engine.capture(&cached(CaptureTarget::Display(DisplayId(2)))).unwrap();
    let signal = engine.watch(&main).unwrap();

    // The platform tells us (on its own thread) that the main display changed mode. No capture
    // is made, and the display-list TTL has not passed.
    lock(&state.displays)[0] = display(1, Rect::new(0.0, 0.0, 100.0, 60.0), 1.0, true);
    let notify = lock(&state.reconfiguration).as_ref().and_then(Weak::upgrade).expect("listener registered");
    notify();
    assert_eq!(state.stops.load(Ordering::SeqCst), 1, "only the main display's stream");
    assert_eq!(engine.stats().active_streams, 1);
    assert_eq!(signal.wait(0, Duration::ZERO), Wake::Stopped);

    // The listener dies with the engine.
    drop(notify);
    drop(engine);
    assert!(lock(&state.reconfiguration).as_ref().and_then(Weak::upgrade).is_none());
    assert_eq!(state.stops.load(Ordering::SeqCst), 2);
}
