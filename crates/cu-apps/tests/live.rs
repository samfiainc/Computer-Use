//! Live tests against the real OS.
//!
//! The plain tests are read-only (listing apps, windows, displays, permissions) and are safe on
//! a real Mac. Tests that launch, activate, quit, hide, move or focus anything are `#[ignore]`d
//! and additionally require `CU_LIVE_TESTS=1`.
#![cfg(target_os = "macos")]

use std::time::Instant;

use cu_apps::{permissions, system, Apps, PermissionState, WindowQuery};
use cu_core::{AppControl, Error, Permission, Point, WindowId};

fn live_enabled() -> bool {
    std::env::var("CU_LIVE_TESTS").is_ok_and(|v| v == "1")
}

#[test]
fn running_apps_lists_this_session() {
    let apps = Apps::new();
    let regular = apps.running_apps().unwrap();
    assert!(!regular.is_empty(), "a logged-in session always has regular apps (Finder)");
    assert!(regular.iter().all(|a| a.pid > 0));
    let finder = regular.iter().find(|a| a.bundle_id.as_deref() == Some("com.apple.finder"));
    assert!(finder.is_some(), "Finder should be running: {regular:#?}");
    assert!(finder.unwrap().path.as_deref().is_some_and(|p| p.ends_with("Finder.app")));
    let all = apps.running_apps_with(true).unwrap();
    assert!(all.len() >= regular.len());
    assert!(regular.iter().filter(|a| a.active).count() <= 1);
}

#[test]
fn frontmost_app_is_consistent() {
    let apps = Apps::new();
    let t = Instant::now();
    let front = apps.frontmost_app().unwrap();
    eprintln!("first frontmost_app: {:?} -> {} ({})", t.elapsed(), front.name, front.pid);
    assert!(front.active);
    assert_eq!(apps.frontmost_pid().unwrap(), front.pid);
    assert_eq!(apps.app(front.pid).unwrap().pid, front.pid);
    let t = Instant::now();
    for _ in 0..1000 {
        apps.frontmost_app().unwrap();
    }
    eprintln!("warm frontmost_app: {:?}/call", t.elapsed() / 1000);
}

#[test]
fn window_list_is_well_formed() {
    let apps = Apps::new();
    let ws = apps.windows().unwrap();
    assert!(!ws.is_empty(), "there is always at least the menu bar");
    assert!(ws.iter().all(|w| w.on_screen));
    let app_windows = apps.windows_with(&WindowQuery::app_windows()).unwrap();
    assert!(app_windows.iter().all(|w| w.layer == 0 && w.bounds.width >= 2.0));
    let all = apps.windows_with(&WindowQuery::all()).unwrap();
    assert!(all.len() >= ws.len());

    if !permissions::check(Permission::ScreenRecording).is_granted() {
        eprintln!("no Screen Recording: titles of other apps are withheld (expected empty)");
    }
    // Every on-screen window can be looked up by id.
    if let Some(w) = app_windows.first() {
        let again = apps.window(w.id).unwrap();
        assert_eq!(again.id, w.id);
        assert_eq!(again.pid, w.pid);
        // Something in the normal..status layers is under the centre of the front window
        // (usually the window itself, unless a floating panel overlaps it).
        let hit = apps.window_at_point(w.bounds.center()).unwrap().expect("a window under the point");
        assert!((0..=25).contains(&hit.layer));
        let mine = apps.windows_for_app(w.pid).unwrap();
        assert!(mine.iter().any(|x| x.id == w.id));
    }
    assert!(matches!(apps.window(WindowId(u32::MAX)), Err(Error::NotFound(_))));
    let _ = apps.frontmost_window().unwrap();
    let _ = apps.window_at_point(Point::new(-100_000.0, -100_000.0)).unwrap();
}

#[test]
fn resolves_without_launching() {
    let apps = Apps::new();
    let by_id = apps.resolve("com.apple.finder").unwrap();
    assert!(by_id.path.ends_with("Finder.app"), "{by_id:?}");
    assert!(by_id.pid.is_some());
    let by_name = apps.resolve("Finder").unwrap();
    assert_eq!(by_name.path, by_id.path);
    let calc = apps.resolve("calculator").unwrap();
    assert!(calc.path.ends_with("Calculator.app"), "{calc:?}");
    let by_path = apps.resolve(&calc.path).unwrap();
    assert_eq!(by_path.path, calc.path);
    assert!(matches!(apps.resolve("/nonexistent/Nope.app"), Err(Error::NotFound(_))));
    assert!(matches!(apps.resolve("zzqqxxnotanapp"), Err(Error::NotFound(_))));
}

#[test]
fn permissions_report_without_prompting() {
    let s = permissions::status();
    eprintln!("{s:?}");
    assert_eq!(s.accessibility, permissions::check(Permission::Accessibility));
    // Finder is always running, so this answers definitively (never prompts with ask = false).
    let finder = permissions::automation("com.apple.finder", false);
    eprintln!("automation(Finder) = {finder:?}");
    assert_ne!(
        permissions::automation("com.example.definitely.not.running", false),
        PermissionState::Granted
    );
}

#[test]
fn system_info_reads() {
    let info = system::system_info().unwrap();
    eprintln!("{info:?}");
    assert!(info.os_version.major >= 10);
    assert!(!info.displays.is_empty());
    assert!(info.displays[0].is_main);
    assert!(info.displays.iter().all(|d| d.scale >= 1.0 && !d.bounds.is_empty()));
    assert_eq!(info.displays[0].bounds.origin(), Point::new(0.0, 0.0));
}

#[test]
fn ax_window_ops_report_missing_permission() {
    if permissions::check(Permission::Accessibility).is_granted() {
        return; // would act on a real window; covered by the ignored live tests
    }
    let apps = Apps::new();
    let Some(w) = apps.windows_with(&WindowQuery::app_windows()).unwrap().into_iter().next() else { return };
    assert!(matches!(apps.focus_window(w.id), Err(Error::PermissionDenied(Permission::Accessibility))));
    assert!(matches!(apps.window_title_ax(w.id), Err(Error::PermissionDenied(Permission::Accessibility))));
}

// ---- Mutating tests: never run during development. ----------------------------------------

#[test]
#[ignore = "launches and quits Calculator; set CU_LIVE_TESTS=1"]
fn launch_activate_hide_quit_calculator() {
    if !live_enabled() {
        return;
    }
    let apps = Apps::new();
    let opts = cu_apps::LaunchOptions { wait: cu_apps::WaitFor::Window, ..Default::default() };
    let pid = apps.launch_with("Calculator", &opts).unwrap();
    assert!(!apps.windows_for_app(pid).unwrap().is_empty());
    apps.activate(pid).unwrap();
    apps.hide(pid).unwrap();
    apps.unhide(pid).unwrap();
    apps.quit_with(pid, &cu_apps::QuitOptions { force: true, ..Default::default() }).unwrap();
}

#[test]
#[ignore = "moves and focuses a real window; set CU_LIVE_TESTS=1"]
fn focus_move_resize_frontmost_window() {
    if !live_enabled() {
        return;
    }
    let apps = Apps::new();
    let w = apps.frontmost_window().unwrap().expect("a window");
    apps.focus_window(w.id).unwrap();
    let frame = w.bounds;
    apps.move_window(w.id, Point::new(frame.x + 10.0, frame.y + 10.0)).unwrap();
    apps.set_window_frame(w.id, frame).unwrap();
}

#[test]
#[ignore = "opens a URL in the default browser; set CU_LIVE_TESTS=1"]
fn open_url() {
    if !live_enabled() {
        return;
    }
    Apps::new().open("https://example.com").unwrap();
}
