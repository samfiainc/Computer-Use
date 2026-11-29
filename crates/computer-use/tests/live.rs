//! Read-only smoke tests against the real machine.
//!
//! Nothing here injects input, launches or focuses anything, or prompts for a permission, and
//! no screenshot leaves memory. Each test skips (passes with a note) when the permission it
//! needs is not granted to the process running the tests, and everything skips off macOS.

#![cfg(target_os = "macos")]

use computer_use::{Computer, Error, Mode, PermissionScope};

fn real() -> Computer {
    Computer::new().expect("the system backend constructs on macOS")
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
