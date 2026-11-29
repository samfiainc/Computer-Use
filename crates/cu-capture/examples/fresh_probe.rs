//! Measures fresh (`max_age_ms == 0`) captures against the real screen, from the main thread
//! like a command-line tool would: the cold first capture, warm fresh display / region /
//! window captures, and how often the stream actually delivers samples (changed and idle).
//!
//! Needs Screen Recording; frames stay in memory, nothing is written or sent anywhere.
//!
//! ```sh
//! cargo run --release -p cu-capture --example fresh_probe -- [iterations] [pause_ms]
//! ```

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("fresh_probe measures ScreenCaptureKit and only runs on macOS");
}

#[cfg(target_os = "macos")]
fn main() {
    probe::main();
}

#[cfg(target_os = "macos")]
mod probe {
    use std::time::{Duration, Instant};

    use cu_capture::{has_permission, CaptureConfig, ScreenCapturer};
    use cu_core::{CaptureOptions, CaptureTarget, Rect, ScreenCapture, WindowId};

    fn percentile(sorted: &[Duration], p: f64) -> Duration {
        if sorted.is_empty() {
            return Duration::ZERO;
        }
        sorted[((sorted.len() - 1) as f64 * p).round() as usize]
    }

    fn summary(name: &str, mut times: Vec<Duration>) {
        times.sort();
        println!(
            "{name:<28} n={:<4} p50 {:>9.2?}  p90 {:>9.2?}  max {:>9.2?}",
            times.len(),
            percentile(&times, 0.5),
            percentile(&times, 0.9),
            times.last().copied().unwrap_or_default()
        );
    }

    fn fresh(target: CaptureTarget) -> CaptureOptions {
        CaptureOptions { target, max_age_ms: 0, ..CaptureOptions::default() }
    }

    /// A normal on-screen window of another app, through `cu-apps`-like CoreGraphics reads.
    fn some_window() -> Option<WindowId> {
        use objc2_core_foundation::{CFDictionary, CFNumber, CFNumberType};
        use objc2_core_graphics::{
            kCGWindowLayer, kCGWindowNumber, CGWindowListCopyWindowInfo, CGWindowListOption,
        };
        use std::ffi::c_void;
        let options = CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
        let list = CGWindowListCopyWindowInfo(options, 0)?;
        (0..list.count()).find_map(|i| {
            // SAFETY: the window list holds CFDictionaries that live as long as `list`; values are
            // CFNumbers read with their declared type.
            unsafe {
                let info = list.value_at_index(i).cast::<CFDictionary>().as_ref()?;
                let int = |key: *const c_void| {
                    let mut value = 0i64;
                    info.value(key)
                        .cast::<CFNumber>()
                        .as_ref()?
                        .value(CFNumberType::SInt64Type, (&mut value as *mut i64).cast())
                        .then_some(value)
                };
                let layer = int((kCGWindowLayer as *const _ as *const c_void).cast())?;
                let id = int((kCGWindowNumber as *const _ as *const c_void).cast())?;
                (layer == 0).then_some(WindowId(id as u32))
            }
        })
    }

    pub fn main() {
        let mut args = std::env::args().skip(1);
        let iterations: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(40);
        let pause = Duration::from_millis(args.next().and_then(|a| a.parse().ok()).unwrap_or(100));
        // Optional display id to measure instead of the main display (a quiet secondary display
        // shows the static-screen behaviour).
        let display = args.next().and_then(|a| a.parse().ok()).map(cu_core::DisplayId);
        let display_target = display.map_or(CaptureTarget::MainDisplay, CaptureTarget::Display);
        // Optional window id to measure instead of the frontmost window (a static window shows how
        // streams behave when nothing changes).
        let window_arg = args.next().and_then(|a| a.parse().ok()).map(WindowId);
        if !has_permission() {
            println!("Screen Recording is not granted to this process; nothing to measure");
            return;
        }

        let started = Instant::now();
        let screen = ScreenCapturer::new();
        let first = screen.capture(&fresh(display_target));
        println!(
            "cold fresh capture: {:?} ({:?})",
            started.elapsed(),
            first.as_ref().map(|f| (f.width, f.height))
        );
        println!("  {:?}", screen.stats());

        // How the stream actually speaks: poll the counters for two seconds.
        let before = screen.stats();
        let (mut last_frames, mut last_idle) = (before.frames_received, before.idle_frames);
        let (mut gaps, mut previous) = (Vec::new(), Instant::now());
        let watch = Instant::now();
        while watch.elapsed() < Duration::from_secs(2) {
            let s = screen.stats();
            if s.frames_received != last_frames || s.idle_frames != last_idle {
                gaps.push(previous.elapsed());
                previous = Instant::now();
                (last_frames, last_idle) = (s.frames_received, s.idle_frames);
            }
            // Keep the stream from idling out while we watch.
            let _ = screen.capture(&CaptureOptions { max_age_ms: 1000, ..fresh(display_target) });
            std::thread::sleep(Duration::from_millis(1));
        }
        let after = screen.stats();
        println!(
            "stream samples in 2 s: {} changed, {} idle",
            after.frames_received - before.frames_received,
            after.idle_frames - before.idle_frames
        );
        summary("gap between samples", gaps);

        let main = screen
            .displays()
            .ok()
            .and_then(|d| d.into_iter().find(|d| display.map_or(d.is_main, |id| d.id == id)));
        let region =
            main.map(|d| Rect::new(d.bounds.center().x - 200.0, d.bounds.center().y - 150.0, 400.0, 300.0));
        let mut targets = vec![("fresh display", display_target)];
        if let Some(region) = region {
            targets.push(("fresh region 400x300", CaptureTarget::Region(region)));
        }
        for (name, target) in targets {
            let base = screen.stats();
            let times: Vec<_> = (0..iterations)
                .map(|_| {
                    std::thread::sleep(pause);
                    let t = Instant::now();
                    screen.capture(&fresh(target)).expect("capture");
                    t.elapsed()
                })
                .collect();
            summary(name, times);
            let s = screen.stats();
            println!(
                "  fresh {} quiet {} fallbacks {} one-shots {}",
                s.fresh_captures - base.fresh_captures,
                s.quiet_confirmations - base.quiet_confirmations,
                s.fresh_fallbacks - base.fresh_fallbacks,
                s.one_shot_captures - base.one_shot_captures
            );
        }

        // One-shots from the main thread: alone, and while a stream of the same display runs.
        for (name, config) in [
            ("display one-shot, no stream", CaptureConfig { streaming: false, ..CaptureConfig::default() }),
            (
                "display one-shot beside stream",
                CaptureConfig { fresh_wait: Duration::ZERO, ..CaptureConfig::default() },
            ),
        ] {
            let screen = ScreenCapturer::with_config(config);
            let mut times = Vec::new();
            let mut errors = Vec::new();
            for _ in 0..iterations.min(10) {
                std::thread::sleep(pause);
                let t = Instant::now();
                match screen.capture(&fresh(display_target)) {
                    Ok(_) => times.push(t.elapsed()),
                    Err(e) => errors.push(format!("{e} after {:?}", t.elapsed())),
                }
            }
            summary(name, times);
            println!("  errors {errors:?}\n  {:?}", screen.stats());
        }

        if let Some(window) = window_arg.or_else(some_window) {
            for (name, streams) in [("window one-shot", false), ("window stream", true)] {
                let screen = ScreenCapturer::with_config(CaptureConfig {
                    window_streams: streams,
                    ..CaptureConfig::default()
                });
                let mut times = Vec::new();
                let t = Instant::now();
                let first = screen.capture(&fresh(CaptureTarget::Window(window)));
                println!("{name}: first capture {:?} ok={}", t.elapsed(), first.is_ok());
                for _ in 0..iterations.min(20) {
                    std::thread::sleep(pause);
                    let t = Instant::now();
                    if screen.capture(&fresh(CaptureTarget::Window(window))).is_ok() {
                        times.push(t.elapsed());
                    }
                }
                summary(name, times);
                println!("  {:?}", screen.stats());
            }
        }
    }
}
