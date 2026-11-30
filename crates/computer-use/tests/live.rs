//! Read-only smoke tests against the real machine.
//!
//! Nothing here injects input, launches or focuses anything, or prompts for a permission, and
//! no screenshot leaves memory. Each test skips (passes with a note) when the permission it
//! needs is not granted to the process running the tests. They run on macOS and Windows (where
//! nothing needs granting) and are compiled out elsewhere.

#![cfg(any(target_os = "macos", windows))]

use computer_use::{Computer, Error, Mode, PermissionScope};

fn real() -> Computer {
    Computer::new().expect("the system backend constructs on macOS and Windows")
}

fn skip(what: &str, why: &dyn std::fmt::Display) {
    eprintln!("skipping {what}: {why}");
}

#[test]
fn construction_is_cheap_and_silent() {
    let start = std::time::Instant::now();
    let computer = real();
    let elapsed = start.elapsed();
    assert_eq!(computer.mode(), Mode::System);
    assert!(computer.system().is_some());
    assert!(computer.backend().ocr.is_some() == cfg!(feature = "ocr"));
    // No stream start, no tree walk, no dialog: far below anything that touches the OS.
    assert!(elapsed < std::time::Duration::from_millis(250), "construction took {elapsed:?}");
    assert!(computer_use::system_backend().is_ok());
}

#[test]
fn permissions_report_is_consistent() {
    let computer = real();
    let report = computer.permissions();
    assert_eq!(report.scope, PermissionScope::Process);
    assert_eq!(report, computer_use::permissions());
    assert_eq!(report.help().is_none(), report.all_granted());
    assert_eq!(report.check().is_ok(), report.all_granted());
    eprintln!("{report}");
}

#[test]
fn displays_need_no_permission() {
    let displays = real().displays().unwrap();
    if displays.is_empty() {
        // Headless session, or every display is asleep.
        return skip("displays", &"no active display");
    }
    assert!(displays.iter().filter(|d| d.is_main).count() <= 1);
    assert!(displays.iter().all(|d| d.scale >= 1.0 && !d.bounds.is_empty()));
}

#[test]
fn apps_and_windows_are_listed() {
    let computer = real();
    let apps = computer.apps().unwrap();
    assert!(apps.iter().all(|a| a.pid > 0));
    // The frontmost app can be one the app list leaves out (the login window while the
    // screen is locked), so the two are only reported, not cross-checked.
    match computer.frontmost_app() {
        Ok(front) => eprintln!("{} apps, frontmost {:?}", apps.len(), front.name),
        Err(e) => skip("frontmost app", &e),
    }
    let windows = computer.windows().unwrap();
    assert!(windows.iter().all(|w| w.pid > 0));
}

#[test]
fn screenshot_or_clean_permission_error() {
    let computer = real();
    if !computer.permissions().can_capture() {
        match computer.screenshot() {
            Err(Error::PermissionDenied(p)) => skip("screenshot", &p),
            Err(e) => skip("screenshot", &e),
            Ok(_) => {}
        }
        return;
    }
    match computer.screenshot() {
        Ok(shot) => {
            assert!(shot.frame.width > 0 && shot.frame.height > 0);
            assert_eq!(&shot.bytes[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!((shot.width(), shot.height()), (shot.frame.width, shot.frame.height));
        }
        Err(e) => skip("screenshot", &e),
    }
}

#[test]
fn tree_or_clean_permission_error() {
    let computer = real();
    match computer.tree() {
        Ok(tree) => {
            assert!(tree.pid > 0);
            assert!(tree.root.count() >= 1);
            // Selectors run against the live tree without acting on it.
            assert!(computer.find_all("*").is_ok());
        }
        Err(Error::PermissionDenied(p)) => skip("tree", &p),
        Err(e) => skip("tree", &e),
    }
}

#[test]
fn observe_never_fails() {
    let computer = real();
    let seen = computer.observe();
    let report = computer.permissions();
    if !report.can_read_ui() || !report.can_capture() {
        assert!(!seen.notes.is_empty() || !seen.marks.is_empty(), "a partial observation explains itself");
    }
    assert!(computer.last_observation().is_some());
    let text = computer.describe();
    eprintln!("{} marks, {} chars of outline", seen.marks.len(), text.len());
}

#[test]
fn settle_without_capture_degrades_to_a_pause() {
    let computer = real();
    if computer.permissions().can_capture() {
        // With capture available this would start a stream; covered by the mock tests.
        return;
    }
    match computer.settle() {
        Ok(settled) => assert!(!settled.settled && settled.frame.is_none()),
        Err(e) => skip("settle", &e),
    }
}

/// Watching is read-only: a capture stream, an accessibility observer on the frontmost
/// application and the window monitor. Nothing is sent to any application.
#[test]
fn event_sources_come_up_on_the_first_settle() {
    let computer = real();
    assert!(!computer.event_status().any(), "nothing is subscribed by construction");
    let options = computer_use::SettleOptions {
        timeout: std::time::Duration::from_millis(1500),
        ..computer_use::SettleOptions::default()
    };
    // Without Screen Recording this is a short blind pause; the sources come up all the same.
    let settled = match computer.settle_with(&options) {
        Ok(settled) => settled,
        Err(e) => return skip("settle", &e),
    };
    let status = computer.event_status();
    eprintln!(
        "settled={} changed={} in {:?} on {} frames; {status:?}",
        settled.settled, settled.changed, settled.elapsed, settled.frames
    );
    assert!(status.apps, "the app and window monitor needs no permission");
    let report = computer.permissions();
    if cfg!(feature = "wait") && settled.frame.is_some() {
        assert!(status.screen, "a capturable screen announces its frames");
    }
    if !report.can_capture() {
        assert!(!status.screen, "no stream is started without Screen Recording");
    }
    if !report.can_read_ui() {
        assert!(!status.accessibility, "no observer is registered without Accessibility");
    }

    // A step observes without acting when given no actions.
    let step = computer.step(&[], computer_use::ObserveMode::Diff).unwrap();
    eprintln!("step: {:?} event_driven={} {:?}", step.effect, step.event_driven, step.timings);
    assert_eq!(step.performed, 0);
    assert!(step.text.is_some());
    assert_eq!(step.event_driven, status.screen);
}

#[cfg(feature = "ocr")]
#[test]
fn repeated_text_searches_reuse_the_tracker() {
    let computer = real();
    if !computer.permissions().can_capture() {
        return skip("text search", &"Screen Recording is not granted");
    }
    let tracker = computer.text_tracker().expect("the system backend has a text tracker");
    assert!(tracker.latest().is_none());
    let first = std::time::Instant::now();
    if let Err(e) = computer.find_all_text("the") {
        return skip("text search", &e);
    }
    let first = first.elapsed();
    let again = std::time::Instant::now();
    let hits = computer.find_all_text("the").unwrap();
    eprintln!("first search {first:?}, second {:?}, {} hits", again.elapsed(), hits.len());
    let latest = tracker.latest().expect("the tracker holds the text of the last frame searched");
    assert!(hits.iter().all(|hit| latest.frame_bounds.intersects(&hit.bounds)));
}

/// Making a scope resolves the window and builds a driver; it sends nothing.
#[test]
fn a_window_scope_resolves_a_real_window_or_refuses() {
    let computer = real();
    let missing = computer.for_window(computer_use::WindowId(u32::MAX)).unwrap_err();
    assert!(matches!(missing, Error::NotFound(_)), "{missing}");
    let Some(window) = computer.windows().unwrap().into_iter().find(|w| w.on_screen && w.layer == 0) else {
        return skip("window scope", &"no ordinary window is on screen");
    };
    let scope = computer.for_window(&window).unwrap();
    assert_eq!(scope.window().id, window.id);
    assert!(scope.delivers_events());
    assert_eq!(scope.refresh().unwrap().pid, window.pid);
}

/// Windows: nothing to grant, and the UIPI / secure-desktop limits are reported.
#[cfg(windows)]
#[test]
fn windows_reports_limits_instead_of_grants() {
    let report = real().permissions();
    assert!(report.all_granted() && report.help().is_none());
    assert!(report.elevated.is_some(), "elevation is always known on Windows");
    eprintln!("{report}\nlimits: {:?}", report.limits());
    let help = computer_use::explain(&Error::PermissionDenied(computer_use::core::Permission::Accessibility));
    assert!(help.contains("UIPI") && !help.contains("System Settings"), "{help}");
}

/// Windows: frames carry their display's scale, and a full-display screenshot covers that
/// display's logical bounds (points = physical pixels / scale).
#[cfg(windows)]
#[test]
fn windows_frames_follow_the_coordinate_model() {
    let computer = real();
    let displays = computer.displays().unwrap();
    let Some(main) = displays.iter().find(|d| d.is_main) else {
        return skip("coordinate model", &"no main display");
    };
    assert_eq!((main.bounds.x, main.bounds.y), (0.0, 0.0), "the primary monitor is the origin");
    let frame = match computer.capture(&computer_use::core::CaptureOptions::default()) {
        Ok(frame) => frame,
        Err(e) => return skip("capture", &e),
    };
    eprintln!(
        "main {:?} scale {}; frame {}x{} bounds {:?}",
        main.bounds, main.scale, frame.width, frame.height, frame.bounds
    );
    assert!(
        (frame.scale_x() - main.scale).abs() < 0.02,
        "frame scale {} vs display {}",
        frame.scale_x(),
        main.scale
    );
    assert!((frame.bounds.width - main.bounds.width).abs() < 1.0);
}
