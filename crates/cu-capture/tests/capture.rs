//! Tests through the public API against the real system. Everything here is read-only: frames
//! stay in memory and nothing is injected. Tests that need Screen Recording skip (pass with a
//! note) when the permission is missing; they never request it.

#[cfg(not(any(target_os = "macos", windows)))]
#[test]
fn other_platforms_report_unsupported() {
    use cu_capture::{has_permission, ScreenCapturer, Wake};
    use cu_core::{CaptureOptions, Error, ScreenCapture};

    let screen = ScreenCapturer::new();
    assert!(matches!(screen.displays(), Err(Error::Unsupported(_))));
    assert!(matches!(screen.capture(&CaptureOptions::default()), Err(Error::Unsupported(_))));
    assert!(matches!(screen.with_frame(&CaptureOptions::default(), |_| ()), Err(Error::Unsupported(_))));
    assert!(matches!(screen.watch(&CaptureOptions::default()), Err(Error::Unsupported(_))));
    assert_eq!(screen.changes().wait(0, std::time::Duration::ZERO), Wake::TimedOut);
    assert!(!has_permission());
    assert_eq!(ScreenCapture::has_permission(&screen), None);
}

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use cu_capture::{has_permission, CaptureConfig, CopyMode, FrameSource, ScreenCapturer, Wake};
    use cu_core::{
        CaptureOptions, CaptureTarget, DisplayId, DisplayInfo, Error, Permission, PixelFormat, Rect,
        ScreenCapture, WindowId,
    };

    fn cached(target: CaptureTarget) -> CaptureOptions {
        CaptureOptions { target, max_age_ms: 100, ..CaptureOptions::default() }
    }

    fn fresh(target: CaptureTarget) -> CaptureOptions {
        CaptureOptions { target, max_age_ms: 0, ..CaptureOptions::default() }
    }

    /// The main display for a live test, or `None` (with a note) if the test cannot run here.
    fn live_display(test: &str) -> Option<DisplayInfo> {
        if !has_permission() {
            eprintln!("{test}: skipped (Screen Recording permission not granted to this process)");
            return None;
        }
        if let Some(why) = screen_unavailable() {
            eprintln!("{test}: skipped ({why})");
            return None;
        }
        let main = ScreenCapturer::new().displays().ok()?.into_iter().find(|d| d.is_main);
        if main.is_none() {
            eprintln!("{test}: skipped (no display)");
        }
        main
    }

    /// Why nothing live can be captured right now, if so: while the screen is locked or the
    /// main display sleeps, ScreenCaptureKit offers no displays at all (measured on macOS 26).
    fn screen_unavailable() -> Option<&'static str> {
        use objc2_core_foundation::{CFBoolean, CFString, CFType};
        use objc2_core_graphics::{CGDisplayIsAsleep, CGMainDisplayID, CGSessionCopyCurrentDictionary};
        if CGDisplayIsAsleep(CGMainDisplayID()) {
            return Some("the main display is asleep");
        }
        let session = CGSessionCopyCurrentDictionary()?;
        // SAFETY: the session dictionary has CFString keys; the value is type-checked.
        let session = unsafe { session.cast_unchecked::<CFString, CFType>() };
        let locked = session
            .get(&CFString::from_static_str("CGSSessionScreenIsLocked"))
            .and_then(|v| v.downcast_ref::<CFBoolean>().map(|b| b.as_bool()))
            .unwrap_or(false);
        locked.then_some("the screen is locked")
    }

    /// A default capturer and the main display for a live test.
    fn live(test: &str) -> Option<(ScreenCapturer, DisplayInfo)> {
        Some((ScreenCapturer::new(), live_display(test)?))
    }

    /// A normal on-screen window of another process, big enough to be worth capturing. Read-only
    /// window-server query through the public capture API is not available, so this asks
    /// CoreGraphics the way `cu-apps` would.
    fn some_window() -> Option<(WindowId, Rect)> {
        use objc2_core_foundation::{CFDictionary, CFNumber, CFNumberType, CGRect};
        use objc2_core_graphics::{
            kCGWindowBounds, kCGWindowLayer, kCGWindowNumber, CGRectMakeWithDictionaryRepresentation,
            CGWindowListCopyWindowInfo, CGWindowListOption,
        };
        use std::ffi::c_void;
        let options = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
        let list = CGWindowListCopyWindowInfo(options, 0)?;
        (0..list.count()).find_map(|i| unsafe {
            let info = list.value_at_index(i).cast::<CFDictionary>().as_ref()?;
            let int = |key: *const c_void| {
                let mut value = 0i64;
                info.value(key)
                    .cast::<CFNumber>()
                    .as_ref()?
                    .value(CFNumberType::SInt64Type, (&mut value as *mut i64).cast())
                    .then_some(value)
            };
            let mut rect = CGRect::default();
            let bounds = info.value(kCGWindowBounds as *const _ as *const c_void).cast::<CFDictionary>();
            if !CGRectMakeWithDictionaryRepresentation(bounds.as_ref(), &mut rect) {
                return None;
            }
            let layer = int(kCGWindowLayer as *const _ as *const c_void)?;
            let id = int(kCGWindowNumber as *const _ as *const c_void)?;
            (layer == 0 && rect.size.width >= 200.0 && rect.size.height >= 100.0).then(|| {
                let bounds = Rect::new(rect.origin.x, rect.origin.y, rect.size.width, rect.size.height);
                (WindowId(id as u32), bounds)
            })
        })
    }

    #[test]
    fn displays_are_listed_without_permission() {
        let screen = ScreenCapturer::new();
        let displays = match screen.displays() {
            Ok(displays) => displays,
            Err(Error::NotFound(why)) => return eprintln!("skipped: headless session ({why})"),
            Err(error) => panic!("listing displays needs no permission: {error}"),
        };
        assert!(!displays.is_empty(), "displays() never returns an empty Ok");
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
    fn trait_has_permission_matches_the_preflight_and_never_prompts() {
        let screen = ScreenCapturer::new();
        let via_trait = ScreenCapture::has_permission(&screen);
        assert_eq!(via_trait, Some(has_permission()));
        let backend: &dyn ScreenCapture = &screen;
        assert_eq!(backend.has_permission(), via_trait);
        assert_eq!(screen.stats().streams_started, 0, "checking must not start capturing");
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
    fn change_handles_exist_without_permission_but_watching_needs_it() {
        let screen = ScreenCapturer::builder().copy_mode(CopyMode::OnDemand).window_streams(true).build();
        // Subscribing and waiting start nothing and need nothing.
        let calls = Arc::new(AtomicU64::new(0));
        let subscription = {
            let calls = calls.clone();
            screen.on_change(move |_| {
                calls.fetch_add(1, Ordering::SeqCst);
            })
        };
        let signal = screen.changes();
        assert!(signal.sources().is_empty());
        assert_eq!((signal.count(), signal.last_change()), (0, None));
        if has_permission() {
            eprintln!("permission is granted: the denied half of this test is skipped");
            return;
        }
        assert_eq!(signal.wait(0, Duration::from_millis(20)), Wake::TimedOut);
        for target in [
            CaptureTarget::MainDisplay,
            CaptureTarget::Window(WindowId(1)),
            CaptureTarget::Region(Rect::new(0.0, 0.0, 10.0, 10.0)),
        ] {
            let denied = screen.watch(&cached(target));
            assert!(
                matches!(denied, Err(Error::PermissionDenied(Permission::ScreenRecording))),
                "{denied:?}"
            );
            let denied = screen.with_frame(&cached(target), |view| view.sequence);
            assert!(
                matches!(denied, Err(Error::PermissionDenied(Permission::ScreenRecording))),
                "{denied:?}"
            );
        }
        drop(subscription);
        assert_eq!((calls.load(Ordering::SeqCst), screen.stats().streams_started), (0, 0));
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
    fn live_idle_screen_is_confirmed_by_the_stream() {
        // Reports the cadence the freshness logic assumes: on a still screen ScreenCaptureKit
        // keeps sending "idle" samples. If it does not here, fresh captures still work (see
        // `live_fresh_capture`), they are just served by one-shots.
        let Some((screen, _)) = live("live_idle_cadence") else { return };
        screen.capture(&cached(CaptureTarget::MainDisplay)).expect("warm-up");
        let before = screen.stats();
        std::thread::sleep(Duration::from_secs(1));
        let after = screen.stats();
        let (idle, changed) =
            (after.idle_frames - before.idle_frames, after.frames_received - before.frames_received);
        eprintln!(
            "samples in 1 s at 60 fps max: {idle} idle, {changed} changed; latency {:?}, copy {:?}",
            after.last_frame_latency, after.last_copy_time
        );
        assert!(idle + changed > 0, "the stream delivered nothing at all for a second: {after:?}");
        assert_eq!(after.frames_rejected, 0, "{after:?}");
    }

    #[test]
    fn live_on_demand_frames_match_eager_ones_and_views_do_not_copy() {
        let Some(main) = live_display("live_on_demand") else { return };
        let lazy = ScreenCapturer::builder().copy_mode(CopyMode::OnDemand).build();
        let options = cached(CaptureTarget::MainDisplay);
        let frame = lazy.capture(&options).expect("on-demand capture");
        assert_eq!((frame.width, frame.height), cu_capture::layout::native_pixels(&main));
        assert_eq!((frame.bounds, frame.format), (main.bounds, PixelFormat::Bgra8));
        assert!(frame.data.iter().any(|&b| b != 0), "frame is entirely black");

        // A view of the same frame shows the same pixels, read where the system keeps them.
        let copies = lazy.stats().on_demand_copies;
        let same = lazy
            .with_frame(&options, |view| {
                (view.sequence != frame.sequence)
                    || (0..view.height).step_by(97).all(|y| view.row(y) == frame.row(y))
            })
            .expect("view");
        assert!(same, "a borrowed view differs from the copy of the same frame");

        // Let frames arrive unread: none of them may be copied.
        std::thread::sleep(Duration::from_millis(300));
        let stats = lazy.stats();
        eprintln!(
            "on-demand: {} frames received, {} copied, {} views; handoff {:?}",
            stats.frames_received, stats.on_demand_copies, stats.borrowed_views, stats.last_copy_time
        );
        assert!(stats.on_demand_copies <= copies + 1);
        assert!(stats.on_demand_copies <= stats.frames_received);
        assert!(stats.borrowed_views >= 1);
        let started = Instant::now();
        for _ in 0..1000 {
            lazy.with_frame(&options, |view| std::hint::black_box(view.data[0])).unwrap();
        }
        eprintln!("borrowed view: {:?} per call", started.elapsed() / 1000);
        assert_eq!(lazy.stats().frames_rejected, 0);
    }

    #[test]
    fn live_watch_reports_changes_or_stays_quiet() {
        let Some((screen, main)) = live("live_watch") else { return };
        let signal = screen.watch(&cached(CaptureTarget::MainDisplay)).expect("watch");
        assert_eq!(signal.sources(), [FrameSource::Display(main.id)]);
        // Nothing is injected, so the screen may simply not change: both outcomes are fine,
        // but what is reported must be consistent.
        match signal.wait(0, Duration::from_secs(2)) {
            Wake::Changed { count, change } => {
                assert!(count >= 1);
                assert_eq!((change.source, change.bounds), (FrameSource::Display(main.id), main.bounds));
                match &change.dirty {
                    Some(rects) => {
                        eprintln!(
                            "change #{}: {} dirty rects, bounds {:?}",
                            change.sequence,
                            rects.len(),
                            change.dirty_bounds()
                        );
                        let roomy = Rect::new(
                            main.bounds.x - 1.0,
                            main.bounds.y - 1.0,
                            main.bounds.width + 2.0,
                            main.bounds.height + 2.0,
                        );
                        assert!(
                            rects.iter().all(|r| roomy.contains_rect(r)),
                            "dirty rects outside the display: {rects:?}"
                        );
                    }
                    None => eprintln!("change #{}: the system reported no dirty rects", change.sequence),
                }
                let frame = screen.capture(&cached(CaptureTarget::MainDisplay)).unwrap();
                assert!(frame.sequence >= change.sequence);
            }
            Wake::TimedOut => eprintln!("live_watch: the screen did not change for 2 s"),
            Wake::Stopped => panic!("the watched stream stopped: {:?}", screen.stats()),
        }
        assert_eq!(screen.stats().streams_started, 1, "watching and capturing share one stream");
    }

    #[test]
    fn live_window_stream_serves_repeated_window_captures() {
        let Some(_) = live_display("live_window_stream") else { return };
        let Some((window, bounds)) = some_window() else {
            eprintln!("live_window_stream: skipped (no suitable on-screen window)");
            return;
        };
        let screen = ScreenCapturer::builder().window_streams(true).build();
        let target = CaptureTarget::Window(window);
        let started = Instant::now();
        let first = match screen.capture(&cached(target)) {
            Ok(frame) => frame,
            // The window may have closed between listing and capturing.
            Err(Error::NotFound(_)) => return eprintln!("live_window_stream: skipped (window went away)"),
            Err(other) => panic!("window capture failed: {other}"),
        };
        eprintln!(
            "window stream start + first frame: {:?} ({}x{})",
            started.elapsed(),
            first.width,
            first.height
        );
        assert_eq!((first.bounds.width, first.bounds.height), (bounds.width, bounds.height));
        let aspect = f64::from(first.width) / f64::from(first.height);
        assert!((aspect - bounds.width / bounds.height).abs() < 0.05, "window frame is distorted");
        let started = Instant::now();
        for _ in 0..200 {
            screen.capture(&cached(target)).expect("repeat window capture");
        }
        let stats = screen.stats();
        eprintln!("streamed window capture: {:?} per call; {stats:?}", started.elapsed() / 200);
        // If this fails the window stream never delivered and every capture was a one-shot.
        assert!(stats.one_shot_captures <= 1, "window captures fell back to one-shots: {stats:?}");
        assert_eq!(stats.streams_started, 1);
    }

    #[test]
    fn live_region_across_displays_is_composited() {
        let Some((screen, main)) = live("live_composited_region") else { return };
        let displays = screen.displays().unwrap();
        // A neighbour sharing a vertical edge with the main display.
        let Some(side) = displays.iter().find(|d| {
            !d.is_main
                && (d.bounds.right() == main.bounds.x || d.bounds.x == main.bounds.right())
                && d.bounds.y < main.bounds.bottom() - 50.0
                && d.bounds.bottom() > main.bounds.y + 50.0
        }) else {
            eprintln!("live_composited_region: skipped (needs a second display beside the main one)");
            return;
        };
        let seam = if side.bounds.x < main.bounds.x { main.bounds.x } else { main.bounds.right() };
        let top = main.bounds.y.max(side.bounds.y) + 10.0;
        let region = Rect::new(seam - 60.0, top, 120.0, 30.0);
        let frame = screen.capture(&cached(CaptureTarget::Region(region))).expect("spanning region");
        assert_eq!(frame.bounds, region);
        let scale = main.scale.max(side.scale);
        assert_eq!((frame.width, frame.height), ((120.0 * scale) as u32, (30.0 * scale) as u32));
        assert_eq!(screen.stats().composited_regions, 1);
        assert!(frame.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "every pixel is on a display");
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
