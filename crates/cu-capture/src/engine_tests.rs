//! Engine behaviour against a fake platform: no OS, no permission, deterministic frames.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

use cu_core::{DisplayId, Permission, Point};

use super::*;
use crate::slot::FrameMeta;

const TAG_SHOT: u8 = 0xAA;

#[derive(Default)]
struct FakeState {
    denied: AtomicBool,
    fail_start: AtomicBool,
    /// Start streams without delivering a first frame.
    silent_start: AtomicBool,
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
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(&[x as u8, y as u8, tag, 255]);
        }
    }
}

/// Publish a frame into a stream the way the platform callback would.
fn push(shared: &StreamShared, tag: u8) -> u64 {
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
    shared.slot.publish(meta, |buffer| fill(buffer, stride, tag))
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

    fn start_stream(
        &self,
        shared: &Arc<StreamShared>,
        _: &DisplayInfo,
        _: &CaptureConfig,
    ) -> Result<FakeStream> {
        self.0.start_attempts.fetch_add(1, Ordering::SeqCst);
        if self.0.fail_start.load(Ordering::SeqCst) {
            return Err(Error::platform(-3802, "fake start failure"));
        }
        lock(&self.0.started).push(shared.clone());
        if !self.0.silent_start.load(Ordering::SeqCst) {
            push(shared, 1);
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

/// Generous `fresh_wait` so a slow test machine never turns a fresh capture into a fallback.
fn engine() -> (Engine<Fake>, Arc<FakeState>) {
    engine_with(CaptureConfig { fresh_wait: Duration::from_secs(10), ..CaptureConfig::default() })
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
fn display_ids_select_displays() {
    let (engine, state) = engine();
    let frame = engine.capture(&cached(CaptureTarget::Display(DisplayId(2)))).unwrap();
    assert_eq!((frame.width, frame.height), (80, 50));
    assert_eq!(frame.bounds, Rect::new(-80.0, 0.0, 80.0, 50.0));
    assert_eq!(frame.pixel_to_point(40.0, 25.0), Point::new(-40.0, 25.0));
    assert_eq!(only_stream(&state).key.display, 2);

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
fn fresh_capture_falls_back_to_a_one_shot_when_the_stream_is_silent() {
    let config = CaptureConfig { fresh_wait: Duration::from_millis(60), ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    let started = Instant::now();
    let frame = engine.capture(&fresh(CaptureTarget::MainDisplay)).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(60), "should have waited out fresh_wait");
    assert_eq!(frame.rgba(0, 0)[0], TAG_SHOT);
    assert_eq!((frame.width, frame.height), (200, 120));
    assert!(frame.sequence > 1, "one-shots draw from the same sequence counter");
    let stats = engine.stats();
    assert_eq!((stats.fresh_fallbacks, stats.one_shot_captures, stats.fresh_captures), (1, 1, 0));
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
    let config = CaptureConfig { fresh_wait: Duration::from_secs(5), ..CaptureConfig::default() };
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
fn a_stream_that_never_delivers_times_out_and_is_stopped() {
    let config = CaptureConfig { timeout: Duration::from_millis(60), ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    state.silent_start.store(true, Ordering::SeqCst);
    let frame = engine.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
    assert_eq!(frame.rgba(0, 0)[0], TAG_SHOT);
    assert_eq!(state.stops.load(Ordering::SeqCst), 1, "the half-started stream must be stopped");
    assert_eq!(engine.stats().active_streams, 0);
}

#[test]
fn an_idle_stream_stops_itself_and_restarts_on_demand() {
    let config = CaptureConfig { idle_stop: Some(Duration::from_millis(20)), ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    let options = cached(CaptureTarget::MainDisplay);
    engine.capture(&options).unwrap();
    let stream = only_stream(&state);

    assert!(!stream.should_idle_stop(Instant::now()), "just used");
    std::thread::sleep(Duration::from_millis(30));
    assert!(stream.should_idle_stop(Instant::now()));
    assert!(!stream.should_idle_stop(Instant::now()), "reported once");
    assert!(stream.slot.latest().is_none(), "an idle stream releases its frame memory");

    let frame = engine.capture(&options).unwrap();
    assert_eq!((attempts(&state), frame.sequence), (2, 2));
    let stats = engine.stats();
    assert_eq!((stats.streams_stopped, stats.active_streams), (1, 1));
}

#[test]
fn captures_keep_a_stream_from_idling_out() {
    let config = CaptureConfig { idle_stop: Some(Duration::from_millis(40)), ..CaptureConfig::default() };
    let (engine, state) = engine_with(config);
    let options = cached(CaptureTarget::MainDisplay);
    engine.capture(&options).unwrap();
    let stream = only_stream(&state);
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(15));
        engine.capture(&options).unwrap(); // fast path
        assert!(!stream.should_idle_stop(Instant::now()));
    }
    assert_eq!(attempts(&state), 1);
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
    assert_eq!(only_stream(&state).key.display, 1);

    // On display 2 (@1x, origin -80): global x -50 → local pixel 30.
    let region = Rect::new(-50.0, 10.0, 20.0, 10.0);
    let frame = engine.capture(&cached(CaptureTarget::Region(region))).unwrap();
    assert_eq!((frame.width, frame.height), (20, 10));
    assert_eq!(frame.bounds, region);
    assert_eq!(frame.rgba(0, 0), [1, 10, 30, 255]);
    assert_eq!(frame.point_to_pixel(Point::new(-45.0, 12.0)), (5.0, 2.0));
}

#[test]
fn regions_spanning_displays_are_clipped_to_the_one_they_mostly_cover() {
    let (engine, _) = engine();
    // 30 pt on display 2, 10 pt on the main display.
    let frame = engine.capture(&cached(CaptureTarget::Region(Rect::new(-30.0, 0.0, 40.0, 20.0)))).unwrap();
    assert_eq!(frame.bounds, Rect::new(-30.0, 0.0, 30.0, 20.0));
    assert_eq!((frame.width, frame.height), (30, 20));
    // Partly off every display: clipped to what exists.
    let frame = engine.capture(&cached(CaptureTarget::Region(Rect::new(90.0, 50.0, 500.0, 500.0)))).unwrap();
    assert_eq!(frame.bounds, Rect::new(90.0, 50.0, 10.0, 10.0));
    assert_eq!((frame.width, frame.height), (20, 20));

    let err =
        engine.capture(&cached(CaptureTarget::Region(Rect::new(500.0, 500.0, 10.0, 10.0)))).unwrap_err();
    assert!(matches!(err, Error::NotFound(_)), "{err}");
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
