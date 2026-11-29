//! Tests through the public API against the real system. Everything here is read-only: frames
//! stay in memory and nothing is injected. Tests that need Screen Recording skip (pass with a
//! note) when the permission is missing; they never request it.

use std::time::{Duration, Instant};

use cu_capture::{has_permission, CaptureConfig, ScreenCapturer};
use cu_core::{
    CaptureOptions, CaptureTarget, DisplayId, Error, Permission, PixelFormat, Rect, ScreenCapture, WindowId,
};

fn cached(target: CaptureTarget) -> CaptureOptions {
    CaptureOptions { target, max_age_ms: 100, ..CaptureOptions::default() }
}

fn fresh(target: CaptureTarget) -> CaptureOptions {
    CaptureOptions { target, max_age_ms: 0, ..CaptureOptions::default() }
}

/// The capturer and main display for a live test, or `None` (with a note) if it cannot run here.
fn live(test: &str) -> Option<(ScreenCapturer, cu_core::DisplayInfo)> {
    if !cfg!(target_os = "macos") {
        eprintln!("{test}: skipped (not macOS)");
        return None;
    }
    if !has_permission() {
        eprintln!("{test}: skipped (Screen Recording permission not granted to this process)");
        return None;
    }
    let screen = ScreenCapturer::new();
    let Some(main) = screen.displays().ok()?.into_iter().find(|d| d.is_main) else {
        eprintln!("{test}: skipped (no display)");
        return None;
    };
    Some((screen, main))
}

#[cfg(not(target_os = "macos"))]
#[test]
fn other_platforms_report_unsupported() {
    let screen = ScreenCapturer::new();
    assert!(matches!(screen.displays(), Err(Error::Unsupported(_))));
    assert!(matches!(screen.capture(&CaptureOptions::default()), Err(Error::Unsupported(_))));
    assert!(!has_permission());
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;

    #[test]
    fn displays_are_listed_without_permission() {
        let screen = ScreenCapturer::new();
        let displays = screen.displays().expect("listing displays needs no permission");
        if displays.is_empty() {
            eprintln!("skipped: headless session");
            return;
        }
        let mains: Vec<_> = displays.iter().filter(|d| d.is_main).collect();
        assert_eq!(mains.len(), 1);
        assert_eq!((mains[0].bounds.x, mains[0].bounds.y), (0.0, 0.0));
        for d in &displays {
            assert!(d.bounds.width > 0.0 && d.bounds.height > 0.0 && d.scale >= 1.0, "{d:?}");
            assert!(d.name.as_deref().is_some_and(|n| !n.is_empty()));
        }
        assert_eq!(screen.stats().streams_started, 0, "listing displays must not start capturing");
    }

    #[test]
    fn missing_permission_is_reported_cleanly_and_quickly() {
        if has_permission() {
            eprintln!("skipped: permission is granted, nothing to deny");
            return;
        }
        let screen = ScreenCapturer::new();
        let started = Instant::now();
        for target in [
            CaptureTarget::MainDisplay,
            CaptureTarget::Display(DisplayId(1)),
            CaptureTarget::Window(WindowId(1)),
            CaptureTarget::Region(Rect::new(0.0, 0.0, 100.0, 100.0)),
        ] {
            for options in [cached(target), fresh(target)] {
                match screen.capture(&options) {
                    Err(Error::PermissionDenied(Permission::ScreenRecording)) => {}
                    other => panic!("{target:?}: expected PermissionDenied, got {other:?}"),
                }
            }
        }
        // Denials come from a cached preflight: no prompt, no stream, no waiting.
        assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
        let stats = screen.stats();
        assert_eq!((stats.streams_started, stats.one_shot_captures, stats.active_streams), (0, 0, 0));
        assert!(!screen.has_permission());
    }

    #[test]
    fn invalid_arguments_are_rejected_regardless_of_permission() {
        let screen = ScreenCapturer::new();
        let zero = CaptureOptions { max_dimension: Some(0), ..CaptureOptions::default() };
        assert!(matches!(screen.capture(&zero), Err(Error::InvalidArgument(_))));
        let empty = cached(CaptureTarget::Region(Rect::new(10.0, 10.0, 0.0, 0.0)));
        assert!(matches!(screen.capture(&empty), Err(Error::InvalidArgument(_))));
    }

    #[test]
    fn configuration_is_normalized() {
        let screen = ScreenCapturer::builder().max_fps(100_000).queue_depth(0).max_streams(0).build();
        let config = screen.config();
        assert_eq!((config.max_fps, config.queue_depth, config.max_streams), (240, 3, 1));
        assert_eq!(ScreenCapturer::default().config(), &CaptureConfig::default());
    }

    #[test]
    fn live_cached_capture_is_native_and_instant() {
        let Some((screen, main)) = live("live_cached_capture") else { return };
        let options = cached(CaptureTarget::MainDisplay);
        let started = Instant::now();
        let first = screen.capture(&options).expect("first capture");
        eprintln!("stream start + first frame: {:?}", started.elapsed());
        let native = cu_capture::layout::native_pixels(&main);
        assert_eq!((first.width, first.height), native);
        assert_eq!(first.bounds, main.bounds);
        assert_eq!(first.format, PixelFormat::Bgra8);
        assert!(first.stride >= first.width as usize * 4);
        assert!(first.data.iter().any(|&b| b != 0), "frame is entirely black");

        const ROUNDS: u32 = 10_000;
        let started = Instant::now();
        let mut last = first.sequence;
        for _ in 0..ROUNDS {
            let frame = screen.capture(&options).unwrap();
            assert!(frame.sequence >= last);
            last = frame.sequence;
        }
        let each = started.elapsed() / ROUNDS;
        eprintln!("cached capture: {each:?} per call; stats: {:?}", screen.stats());
        assert!(each < Duration::from_millis(1), "cached capture took {each:?}");
        assert_eq!(screen.stats().streams_started, 1);
    }

    #[test]
    fn live_fresh_capture_reflects_the_time_of_the_call() {
        let Some((screen, _)) = live("live_fresh_capture") else { return };
        screen.capture(&cached(CaptureTarget::MainDisplay)).expect("warm-up");
        std::thread::sleep(Duration::from_millis(300));
        let mut worst = Duration::ZERO;
        for _ in 0..20 {
            let started = Instant::now();
            let frame = screen.capture(&fresh(CaptureTarget::MainDisplay)).expect("fresh capture");
            worst = worst.max(started.elapsed());
            assert!(frame.width > 0);
        }
        let stats = screen.stats();
        eprintln!("fresh capture: worst {worst:?}; stats: {stats:?}");
        // If this fails, the stream is not confirming idle frames and every fresh capture on a
        // static screen pays `fresh_wait` plus a one-shot.
        assert_eq!(stats.fresh_fallbacks, 0, "fresh captures fell back to one-shots: {stats:?}");
        assert!(worst < Duration::from_millis(250), "fresh capture took {worst:?}");
    }

    #[test]
    fn live_max_dimension_is_scaled_by_the_system() {
        let Some((screen, main)) = live("live_max_dimension") else { return };
        let options = CaptureOptions { max_dimension: Some(800), ..cached(CaptureTarget::MainDisplay) };
        let frame = screen.capture(&options).expect("scaled capture");
        assert_eq!(frame.width.max(frame.height), 800);
        assert_eq!(frame.bounds, main.bounds);
        let aspect = main.bounds.width / main.bounds.height;
        assert!((f64::from(frame.width) / f64::from(frame.height) - aspect).abs() < 0.01);
    }

    #[test]
    fn live_region_capture_matches_its_bounds() {
        let Some((screen, main)) = live("live_region") else { return };
        let region = Rect::new(main.bounds.x + 20.0, main.bounds.y + 30.0, 200.0, 100.0);
        let frame = screen.capture(&cached(CaptureTarget::Region(region))).expect("region capture");
        assert_eq!(frame.bounds, region);
        let expect = |points: f64| (points * main.scale).round() as u32;
        assert_eq!((frame.width, frame.height), (expect(200.0), expect(100.0)));
        // The crop is the same pixels as that part of the full frame taken from the same image.
        let full = screen.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
        if full.sequence == frame.sequence {
            let (x, y) = full.point_to_pixel(region.origin());
            assert_eq!(frame.rgba(0, 0), full.rgba(x as u32, y as u32));
        }
    }

    #[test]
    fn live_one_shot_and_rgba_capture_work_without_a_stream() {
        let Some((_, main)) = live("live_one_shot") else { return };
        let screen = ScreenCapturer::builder().streaming(false).pixel_format(PixelFormat::Rgba8).build();
        let started = Instant::now();
        let frame = screen.capture(&fresh(CaptureTarget::MainDisplay)).expect("one-shot capture");
        eprintln!("one-shot display capture: {:?}", started.elapsed());
        assert_eq!((frame.width, frame.height), cu_capture::layout::native_pixels(&main));
        assert_eq!(frame.format, PixelFormat::Rgba8);
        let stats = screen.stats();
        assert_eq!((stats.streams_started, stats.one_shot_captures), (0, 1));
    }

    #[test]
    fn live_unknown_targets_are_not_found() {
        let Some((screen, _)) = live("live_unknown_targets") else { return };
        let no_display = screen.capture(&cached(CaptureTarget::Display(DisplayId(0xDEAD_BEEF))));
        assert!(matches!(no_display, Err(Error::NotFound(_))), "{no_display:?}");
        let no_window = screen.capture(&fresh(CaptureTarget::Window(WindowId(0xDEAD_BEEF))));
        assert!(matches!(no_window, Err(Error::NotFound(_))), "{no_window:?}");
        let off_screen = screen.capture(&cached(CaptureTarget::Region(Rect::new(1e7, 1e7, 10.0, 10.0))));
        assert!(matches!(off_screen, Err(Error::NotFound(_))), "{off_screen:?}");
    }
}
