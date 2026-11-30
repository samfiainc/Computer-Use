//! Live tests against the real Windows desktop.
//!
//! The plain tests are read-only (listing displays, apps, windows, permissions, resolving
//! without launching) and skip cleanly when the session has no desktop. Tests that launch,
//! activate, move, minimize or quit anything are `#[ignore]`d, additionally require
//! `CU_LIVE_TESTS=1`, and are meant for the disposable CI runner only.
#![cfg(windows)]

use std::time::{Duration, Instant};

use cu_apps::{
    permissions, system, Apps, Change, ChangeMask, OcclusionOptions, PermissionState, QuitOptions,
    WindowQuery,
};
use cu_core::{AppControl, Error, Permission, Point, Rect, Size};

fn live_enabled() -> bool {
    std::env::var("CU_LIVE_TESTS").is_ok_and(|v| v == "1")
}

/// Skip (return `None`) when the session has no display, e.g. a service session.
fn displays() -> Option<Vec<cu_core::DisplayInfo>> {
    match system::displays() {
        Ok(d) => Some(d),
        Err(Error::NotFound(_)) => {
            eprintln!("skipping: no display in this session");
            None
        }
        Err(e) => panic!("displays failed: {e}"),
    }
}

#[test]
fn displays_are_logical_and_primary_first() {
    let Some(ds) = displays() else { return };
    assert!(!ds.is_empty());
    assert!(ds[0].is_main, "primary first: {ds:#?}");
    assert_eq!(ds.iter().filter(|d| d.is_main).count(), 1);
    // The primary monitor's logical origin is the global origin.
    assert_eq!((ds[0].bounds.x, ds[0].bounds.y), (0.0, 0.0));
    for d in &ds {
        assert!(d.scale >= 1.0 && d.scale <= 5.0, "{d:?}");
        assert!(d.bounds.width > 0.0 && d.bounds.height > 0.0);
        assert!(d.name.as_deref().is_some_and(|n| n.contains("DISPLAY")));
    }
}

#[test]
fn system_facts_read() {
    let v = system::os_version().unwrap();
    assert_eq!(v.major, 10, "Windows 10 and 11 both report 10: {v}");
    assert!(v.patch >= 10240, "build number: {v}");
    let locale = system::locale().unwrap();
    assert!(!locale.is_empty() && !locale.contains('-'), "{locale}");
    let _ = system::dark_mode().unwrap();
    let s = system::session().unwrap();
    eprintln!("session: {s:?}");
}

#[test]
fn window_list_is_well_formed() {
    if displays().is_none() {
        return;
    }
    let apps = Apps::new();
    let t = Instant::now();
    let all = apps.windows_with(&WindowQuery::all()).unwrap();
    eprintln!("{} windows (all) in {:?}", all.len(), t.elapsed());
    let t = Instant::now();
    let on = apps.windows().unwrap();
    eprintln!("{} on-screen windows in {:?}", on.len(), t.elapsed());
    assert!(on.iter().all(|w| w.on_screen && w.id.0 != 0 && w.pid > 0));
    assert!(on.len() <= all.len());
    for w in &on {
        assert!(w.bounds.x.is_finite() && w.bounds.width > 0.0, "{w:?}");
        assert_eq!(apps.window(w.id).map(|x| x.pid).ok(), Some(w.pid), "{w:?}");
    }
    let details = apps.window_details(&WindowQuery::app_windows()).unwrap();
    assert!(details.iter().all(|d| d.info.layer == 0 && d.alpha > 0.0));
    // Cached: a second query is served from memory.
    let t = Instant::now();
    let again = apps.windows().unwrap();
    eprintln!("cached query: {:?}", t.elapsed());
    assert_eq!(again.len(), on.len());
    assert!(matches!(apps.window(cu_core::WindowId(0)), Err(Error::NotFound(_))));
}

#[test]
fn running_apps_and_frontmost() {
    if displays().is_none() {
        return;
    }
    let apps = Apps::new();
    let regular = apps.running_apps().unwrap();
    eprintln!("apps: {:?}", regular.iter().map(|a| (&a.name, a.pid, &a.bundle_id)).collect::<Vec<_>>());
    assert!(regular.iter().all(|a| a.pid > 0 && !a.name.is_empty()));
    assert!(regular.iter().filter(|a| a.active).count() <= 1);
    let all = apps.running_apps_with(true).unwrap();
    assert!(all.len() >= regular.len());
    match apps.frontmost_app() {
        Ok(front) => {
            assert!(front.active);
            assert_eq!(apps.frontmost_pid().unwrap(), front.pid);
        }
        Err(e) => eprintln!("no frontmost app: {e}"),
    }
}

#[test]
fn permissions_are_granted_and_limits_reported() {
    let s = permissions::status();
    assert!(s.all_granted(), "{s:?}");
    assert_eq!(permissions::check(Permission::Automation), PermissionState::Unknown);
    let l = permissions::limits();
    assert!(l.integrity.is_some());
    let help = permissions::help();
    assert!(help.contains("Windows"), "{help}");
    eprintln!("limits: {l:?}\n{help}");
    assert_eq!(permissions::can_drive(std::process::id() as i32), Some(true));
}

#[test]
fn resolves_notepad_without_launching() {
    let apps = Apps::new();
    let loc = apps.resolve("notepad").unwrap();
    eprintln!("notepad resolves to {loc:?}");
    assert!(loc.name.to_lowercase().contains("notepad"));
    assert!(matches!(apps.resolve("no such app zzqx"), Err(Error::NotFound(_))));
    let by_path = apps.resolve(r"%WINDIR%\System32\notepad.exe").unwrap();
    assert!(by_path.path.to_lowercase().ends_with("notepad.exe"));
}

#[test]
#[ignore = "launches, moves, minimizes and quits Notepad; CI runner only (CU_LIVE_TESTS=1)"]
fn launch_focus_move_quit_notepad() {
    if !live_enabled() {
        eprintln!("set CU_LIVE_TESTS=1 to run");
        return;
    }
    let apps = Apps::new();
    let changes = apps.changes();
    let _watch = changes.keep_alive(ChangeMask::ALL);
    let since = changes.latest();

    let t = Instant::now();
    let pid = apps
        .launch_with("notepad", &cu_apps::LaunchOptions { new_instance: true, ..Default::default() })
        .unwrap();
    eprintln!("launched notepad pid {pid} in {:?}", t.elapsed());
    let wins = apps.windows_for_app(pid).unwrap();
    assert!(!wins.is_empty(), "notepad shows a window");
    let w = wins[0].clone();
    eprintln!("window: {w:?}");

    apps.focus_window(w.id).unwrap();
    assert_eq!(apps.frontmost_pid().unwrap(), pid);
    assert_eq!(apps.frontmost_window().unwrap().map(|f| f.id), Some(w.id));
    let front = changes.wait_for(
        since,
        Duration::from_secs(5),
        |e| e.change == Change::FrontmostChanged { pid },
        ChangeMask::FRONTMOST,
    );
    assert!(front.is_some(), "a FrontmostChanged event for notepad");

    let target = Rect::new(100.0, 120.0, 640.0, 480.0);
    apps.set_window_frame(w.id, target).unwrap();
    let moved = apps.window(w.id).unwrap().bounds;
    eprintln!("moved to {moved:?}");
    assert!((moved.x - target.x).abs() <= 2.0 && (moved.y - target.y).abs() <= 2.0, "{moved:?}");
    assert!((moved.width - target.width).abs() <= 2.0, "{moved:?}");
    apps.move_window(w.id, Point::new(150.0, 150.0)).unwrap();
    apps.resize_window(w.id, Size::new(700.0, 500.0)).unwrap();

    let vis = apps.visibility(w.id, &OcclusionOptions::default()).unwrap();
    assert!(vis.is_visible(), "{vis:?}");
    let hit = apps.window_at_point(vis.best_point().unwrap()).unwrap();
    assert_eq!(hit.map(|h| h.pid), Some(pid));

    apps.minimize_window(w.id, true).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(!apps.window(w.id).unwrap().on_screen);
    assert!(apps.app(pid).unwrap().hidden);
    apps.activate(pid).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(apps.window(w.id).unwrap().on_screen);

    apps.hide(pid).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(apps.app(pid).unwrap().hidden);
    apps.unhide(pid).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(!apps.app(pid).unwrap().hidden);

    let windows_changed = changes.events_since(since, ChangeMask::WINDOWS);
    assert!(!windows_changed.events.is_empty(), "window changes were observed");

    let quit = apps.quit_with(pid, &QuitOptions { timeout: Duration::from_secs(10), force: true });
    assert!(quit.is_ok(), "{quit:?}");
    let gone = changes.wait_for(
        since,
        Duration::from_secs(5),
        |e| matches!(e.change, Change::AppTerminated { pid: p } if p == pid),
        ChangeMask::APPS,
    );
    eprintln!("termination event: {gone:?}");
}

#[test]
#[ignore = "opens a file with its default app; CI runner only (CU_LIVE_TESTS=1)"]
fn open_a_text_file() {
    if !live_enabled() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("cu-apps-open-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hello.txt");
    std::fs::write(&file, "hello").unwrap();
    let apps = Apps::new();
    apps.open(file.to_str().unwrap()).unwrap();
    assert!(matches!(apps.open(dir.join("missing.txt").to_str().unwrap()), Err(Error::NotFound(_))));
}
