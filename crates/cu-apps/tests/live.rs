//! Live tests against the real OS.
//!
//! The plain tests are read-only (listing apps, windows, displays, permissions) and are safe on
//! a real Mac. Tests that launch, activate, quit, hide, move or focus anything are `#[ignore]`d
//! and additionally require `CU_LIVE_TESTS=1`.
#![cfg(target_os = "macos")]

use std::process::Command;
use std::time::{Duration, Instant};

use cu_apps::{
    permissions, spaces, system, Apps, Change, ChangeMask, OcclusionOptions, PermissionState, WindowQuery,
};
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
        // Usually the window itself or a floating panel; the lock screen when locked.
        eprintln!("hit at window centre: {} (layer {})", hit.app_name, hit.layer);
        assert!(hit.layer >= 0);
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
    let t = Instant::now();
    let s = permissions::status();
    eprintln!("{s:?} (cold {:?})", t.elapsed());
    let t = Instant::now();
    for _ in 0..1000 {
        assert_eq!(permissions::status(), s);
    }
    let warm = t.elapsed() / 1000;
    eprintln!("warm status(): {warm:?}");
    assert!(warm < Duration::from_millis(1), "status() should be served from cache: {warm:?}");
    let a = permissions::attribution();
    eprintln!("attribution: {:?} via {:?}: {}", a.host, a.method, a.explain(Permission::ScreenRecording));
    assert_eq!(a.process.pid, std::process::id() as i32);
    for p in [Permission::ScreenRecording, Permission::Accessibility] {
        assert!(!permissions::caveats(p).is_empty());
    }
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
    let info = match system::system_info() {
        Ok(info) => info,
        Err(cu_core::Error::NotFound(why)) => return eprintln!("skipped: headless session ({why})"),
        Err(e) => panic!("{e}"),
    };
    eprintln!("{info:?} {:?}", system::session());
    assert!(info.os_version.major >= 10);
    assert!(!info.displays.is_empty(), "displays() never returns an empty Ok");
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

#[test]
fn monitor_observes_a_child_process_appear_and_exit() {
    let apps = Apps::new();
    apps.set_poll_interval(Duration::from_millis(20));
    let changes = apps.changes();
    // Declare interest first: it establishes the process-list baseline synchronously.
    let _interest = changes.keep_alive(ChangeMask::PROCESSES);
    let since = changes.latest();
    let mut child = Command::new("/bin/sleep").arg("0.5").spawn().unwrap();
    let pid = child.id() as i32;
    let t = Instant::now();
    let launched = changes.wait_for(
        since,
        Duration::from_secs(5),
        |e| e.change == Change::ProcessLaunched { pid },
        ChangeMask::PROCESSES,
    );
    eprintln!("launch observed after {:?}", t.elapsed());
    assert!(launched.is_some(), "never saw /bin/sleep (pid {pid}) start");
    child.wait().unwrap();
    let exited = changes.wait_for(
        since,
        Duration::from_secs(5),
        |e| e.change == Change::ProcessExited { pid },
        ChangeMask::PROCESSES,
    );
    eprintln!("exit observed after {:?}", t.elapsed());
    let exited = exited.expect("never saw /bin/sleep exit");
    assert!(exited.seq > launched.unwrap().seq);
}

#[test]
fn watched_process_exit_arrives_without_polling() {
    let apps = Apps::new();
    let changes = apps.changes();
    let mut child = Command::new("/bin/sleep").arg("0.2").spawn().unwrap();
    let pid = child.id() as i32;
    let since = changes.latest();
    apps.watch_process(pid).unwrap();
    // No interest declared: the exit comes from kqueue NOTE_EXIT, not from polling.
    let exited = changes.wait_for(
        since,
        Duration::from_secs(5),
        |e| e.change == Change::ProcessExited { pid },
        ChangeMask::NONE,
    );
    assert!(exited.is_some(), "NOTE_EXIT for pid {pid} not reported");
    child.wait().unwrap();
    // An already-dead pid is reported immediately as well.
    let since = changes.latest();
    apps.watch_process(pid).unwrap();
    let again = changes.wait_for(
        since,
        Duration::from_secs(1),
        |e| e.change == Change::ProcessExited { pid },
        ChangeMask::NONE,
    );
    assert!(again.is_some());
    assert!(matches!(apps.watch_process(0), Err(Error::InvalidArgument(_))));
}

#[test]
fn window_cache_serves_repeated_queries_from_memory() {
    let apps = Apps::new().with_window_cache_ttl(Duration::from_secs(5));
    let first = apps.windows().unwrap();
    // Other tests running in parallel may legitimately invalidate the cache (apps appearing,
    // processes exiting), so judge by the fastest of several batches.
    let per_call = (0..20)
        .map(|_| {
            let t = Instant::now();
            for _ in 0..10 {
                assert!(!apps.windows().unwrap().is_empty() || first.is_empty());
            }
            t.elapsed() / 10
        })
        .min()
        .unwrap();
    eprintln!("cached windows(): {per_call:?}/call for {} windows", first.len());
    assert!(per_call < Duration::from_micros(500), "cache miss? {per_call:?}");
    apps.invalidate_window_cache();
    let t = Instant::now();
    let _ = apps.windows().unwrap();
    eprintln!("uncached windows(): {:?}", t.elapsed());
    let uncached = Apps::new().with_window_cache_ttl(Duration::ZERO);
    assert!(!uncached.windows().unwrap().is_empty());
}

#[test]
fn window_details_visibility_and_hit_testing() {
    let apps = Apps::new();
    let details = apps.window_details(&WindowQuery::app_windows()).unwrap();
    let infos = apps.windows_with(&WindowQuery::app_windows()).unwrap();
    assert_eq!(details.len(), infos.len());
    for d in &details {
        assert!(d.alpha > 0.0 && d.alpha <= 1.0);
        assert_eq!(d.on_active_space, Some(true));
    }
    let running = apps.running_apps_with(true).unwrap();
    for d in details.iter().filter(|d| d.bundle_id.is_some()) {
        if let Some(app) = running.iter().find(|a| a.pid == d.info.pid) {
            assert_eq!(app.bundle_id, d.bundle_id, "{d:?}");
        }
    }
    if let Some(front) = details.first() {
        let v = apps.visibility(front.info.id, &OcclusionOptions::default()).unwrap();
        eprintln!("front window visible fraction {:.3}, occluded by {:?}", v.visible_fraction, v.occluded_by);
        assert!((0.0..=1.0).contains(&v.visible_fraction));
        let locked = system::session().is_ok_and(|s| s.screen_locked == Some(true));
        if !locked && !v.is_visible() {
            eprintln!("front app window fully covered (by a full-screen overlay?)");
        }
        if let Some(p) = v.best_point() {
            let hit = apps.window_at_point(p).unwrap().expect("something is under a visible point");
            eprintln!("hit at {p:?}: {} (layer {})", hit.app_name, hit.layer);
        }
    }
    // Every off-screen window from the full list gets a Space verdict when the private API
    // is available; on-screen ones are always on the active Space.
    let all = apps.window_details(&WindowQuery::all()).unwrap();
    assert!(all.iter().filter(|w| w.info.on_screen).all(|w| w.on_active_space == Some(true)));
    let off: Vec<_> = all.iter().filter(|w| !w.info.on_screen && w.info.layer == 0).collect();
    let known = off.iter().filter(|w| w.on_active_space.is_some()).count();
    eprintln!("off-screen normal windows: {}, with a Space verdict: {known}", off.len());
}

#[test]
fn spaces_read_only() {
    match spaces::display_spaces() {
        Ok(ds) => {
            eprintln!("{ds:?}");
            assert!(!ds.is_empty());
            let active = spaces::active_space().unwrap();
            assert!(ds.iter().any(|d| d.spaces.iter().any(|s| s.id == active)));
        }
        Err(e) => eprintln!("private Spaces API unavailable: {e}"),
    }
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
