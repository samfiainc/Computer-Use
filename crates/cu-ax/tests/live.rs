//! Read-only tests against the real accessibility API.
//!
//! They skip (pass with a note on stderr) when this process lacks the Accessibility permission.
//! Nothing here performs an action, writes a value or moves focus; the tests that would are
//! `#[ignore]`d *and* require `CU_LIVE_TESTS=1`.
#![cfg(target_os = "macos")]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cu_ax::{id, ActionMode, AxBackend, AxConfig};
use cu_core::{
    Accessibility, Element, ElementId, Error, Permission, Pid, Point, Tree, TreeOptions, TreeTarget,
};

fn backend() -> Option<AxBackend> {
    let backend = AxBackend::new();
    if backend.is_trusted() {
        Some(backend)
    } else {
        eprintln!("skipped: Accessibility permission not granted to this process");
        None
    }
}

fn finder_pid() -> Option<Pid> {
    let out = std::process::Command::new("pgrep").args(["-x", "Finder"]).output().ok()?;
    let pid = String::from_utf8_lossy(&out.stdout).lines().next()?.trim().parse().ok();
    if pid.is_none() {
        eprintln!("skipped: Finder is not running");
    }
    pid
}

fn all(target: TreeTarget) -> TreeOptions {
    TreeOptions { target, visible_only: false, ..Default::default() }
}

fn check_tree(tree: &Tree) {
    assert!(tree.pid > 0);
    assert_eq!(tree.root.role, "AXApplication");
    let mut seen = HashSet::new();
    for (element, _) in tree.root.iter() {
        assert!(!element.role.is_empty());
        let id = element.id.as_ref().expect("every element has an id");
        assert!(seen.insert(id.clone()), "duplicate id {id}");
        let parsed = id::parse(id).expect("ids parse");
        assert_eq!(parsed.pid, tree.pid);
        assert!(parsed.handle.is_some());
    }
}

#[test]
fn without_permission_everything_reports_permission_denied() {
    let backend = AxBackend::new();
    if backend.is_trusted() {
        return;
    }
    let denied = |e: Error| matches!(e, Error::PermissionDenied(Permission::Accessibility));
    assert!(denied(backend.tree(&TreeOptions::default()).unwrap_err()));
    assert!(denied(backend.element_at(Point::new(10.0, 10.0)).unwrap_err()));
    assert!(denied(backend.focused_element().unwrap_err()));
    assert!(denied(backend.element(&ElementId::new("1.0.0")).unwrap_err()));
}

#[test]
fn bad_targets_and_ids_are_clean_errors() {
    let Some(backend) = backend() else { return };
    // Above the kernel's pid range, so it cannot be a live process.
    assert!(matches!(backend.tree(&all(TreeTarget::App(99_999_999))), Err(Error::NotFound(_))));
    assert!(matches!(
        backend.tree(&all(TreeTarget::Window(cu_core::WindowId(u32::MAX - 7)))),
        Err(Error::NotFound(_))
    ));
    assert!(matches!(backend.element(&ElementId::new("mock-3")), Err(Error::InvalidArgument(_))));
    assert!(matches!(backend.element(&ElementId::new("99999999.0.0")), Err(Error::StaleElement(_))));
}

#[test]
fn frontmost_app_snapshot() {
    let Some(backend) = backend() else { return };
    let started = Instant::now();
    let tree = match backend.tree(&TreeOptions::default()) {
        Ok(t) => t,
        Err(Error::NotFound(why)) => return eprintln!("skipped: {why}"),
        Err(e) => panic!("{e}"),
    };
    eprintln!(
        "frontmost: {} (pid {}), {} visible elements in {:?}, truncated={}",
        tree.app_name,
        tree.pid,
        tree.root.count(),
        started.elapsed(),
        tree.truncated
    );
    check_tree(&tree);
    assert!(!tree.truncated);
}

#[test]
fn finder_snapshot_ids_are_stable_and_resolvable() {
    let Some(backend) = backend() else { return };
    let Some(pid) = finder_pid() else { return };
    let options = all(TreeTarget::App(pid));

    let started = Instant::now();
    let first = backend.tree(&options).unwrap();
    let took = started.elapsed();
    check_tree(&first);
    assert_eq!(first.pid, pid);
    assert_eq!(first.app_name, "Finder");
    let count = first.root.count();
    eprintln!("Finder: {count} elements (everything) in {took:?}");
    assert!(count > 20, "Finder always has a menu bar");
    assert!(first.root.iter().any(|(e, _)| e.role == "AXMenuBar"));
    assert!(first.root.iter().any(|(e, _)| e.actions.iter().any(|a| a == "AXPress")));
    // Finder lists some elements under two parents (each sidebar section's header text and
    // "Show All" button sit both in the section's row and directly under the outline). Such an
    // element appears twice in the tree, with two ids that differ in their path but share one
    // registry handle, because the registry interns by CFEqual. So the registry holds one entry
    // per *distinct* element, which can be fewer than the tree's element count.
    let mut by_handle: HashMap<(u32, u32), Vec<&Element>> = HashMap::new();
    for (element, _) in first.root.iter() {
        let handle = id::parse(element.id.as_ref().unwrap()).unwrap().handle.unwrap();
        by_handle.entry(handle).or_default().push(element);
    }
    let shared = by_handle.values().filter(|copies| copies.len() > 1).count();
    eprintln!("Finder: {} distinct elements, {shared} listed under two parents", by_handle.len());
    for copies in by_handle.values() {
        // Two copies of one element are the same element: same role, title and frame.
        let key = |e: &Element| (e.role.clone(), e.title.clone(), e.frame);
        assert!(copies.iter().all(|e| key(e) == key(copies[0])), "one handle, different elements");
    }
    assert!(backend.registry_len() >= by_handle.len());

    // The same elements get the same ids on the next snapshot.
    let second = backend.tree(&options).unwrap();
    let ids = |t: &Tree| t.root.iter().filter_map(|(e, _)| e.id.clone()).collect::<HashSet<_>>();
    let (a, b) = (ids(&first), ids(&second));
    let common = a.intersection(&b).count();
    assert!(common * 10 >= a.len() * 9, "only {common} of {} ids survived a re-snapshot", a.len());

    // Re-read a spread of elements three ways: by full id, by path alone, and by full id after
    // the registry has forgotten everything (which forces the path fallback).
    let sample: Vec<&Element> = first.root.iter().map(|(e, _)| e).step_by((count / 12).max(1)).collect();
    let reread = |id: &ElementId, want: &Element| match backend.element(id) {
        Ok(got) => {
            assert_eq!(got.role, want.role, "{id}");
            assert!(got.children.is_empty());
            assert!(got.id.is_some());
        }
        // Finder may legitimately drop an element between the snapshot and the re-read.
        Err(Error::StaleElement(_)) => eprintln!("note: {id} went stale"),
        Err(e) => panic!("{id}: {e}"),
    };
    for element in &sample {
        reread(element.id.as_ref().unwrap(), element);
    }
    for element in &sample {
        let full = element.id.as_ref().unwrap().as_str();
        let (head, path) = full.split_once('@').expect("tree ids carry a path");
        let pid_only = head.split('.').next().unwrap();
        reread(&ElementId::new(format!("{pid_only}@{path}")), element);
    }
    backend.forget_elements();
    assert_eq!(backend.registry_len(), 0);
    for element in &sample {
        reread(element.id.as_ref().unwrap(), element);
    }
}

#[test]
fn limits_are_honoured_on_a_real_tree() {
    let Some(backend) = backend() else { return };
    let Some(pid) = finder_pid() else { return };
    let base = all(TreeTarget::App(pid));

    let capped = backend.tree(&TreeOptions { max_nodes: Some(25), ..base }).unwrap();
    assert_eq!(capped.root.count(), 25);
    assert!(capped.truncated);

    let shallow = backend.tree(&TreeOptions { max_depth: Some(1), ..base }).unwrap();
    assert!(shallow.truncated);
    assert!(shallow.root.iter().all(|(_, depth)| depth <= 1));
    assert!(!shallow.root.children.is_empty());

    let root_only = backend.tree(&TreeOptions { max_depth: Some(0), ..base }).unwrap();
    assert_eq!(root_only.root.count(), 1);

    let started = Instant::now();
    let rushed = backend.tree(&TreeOptions { timeout_ms: 1, ..base }).unwrap();
    assert!(started.elapsed() < Duration::from_millis(500));
    eprintln!("1 ms budget: {} elements, truncated={}", rushed.root.count(), rushed.truncated);
}

#[test]
fn visible_only_is_a_subset_and_skips_closed_menus() {
    let Some(backend) = backend() else { return };
    let Some(pid) = finder_pid() else { return };
    let everything = backend.tree(&all(TreeTarget::App(pid))).unwrap();
    let started = Instant::now();
    let visible = backend.tree(&TreeOptions { target: TreeTarget::App(pid), ..Default::default() }).unwrap();
    eprintln!(
        "Finder: {} visible elements in {:?} (of {})",
        visible.root.count(),
        started.elapsed(),
        everything.root.count()
    );
    assert!(visible.root.count() <= everything.root.count());
    assert!(visible.root.iter().any(|(e, _)| e.role == "AXMenuBarItem"), "the menu bar itself is visible");
    assert!(!visible.root.iter().any(|(e, _)| e.role == "AXMenuItem"), "closed menus are not walked");

    let with_menus = AxBackend::with_config(AxConfig { closed_menus: true, ..Default::default() });
    let tree = with_menus.tree(&TreeOptions { target: TreeTarget::App(pid), ..Default::default() }).unwrap();
    assert!(tree.root.iter().any(|(e, _)| e.role == "AXMenuItem"));
}

#[test]
fn thread_counts_and_action_modes_agree_on_structure() {
    let Some(_) = backend() else { return };
    let Some(pid) = finder_pid() else { return };
    let options = all(TreeTarget::App(pid));
    let shape = |t: &Tree| t.root.iter().map(|(e, d)| (e.role.clone(), d)).collect::<Vec<_>>();
    let mut shapes = Vec::new();
    for (threads, actions) in [(1, ActionMode::All), (4, ActionMode::All), (4, ActionMode::None)] {
        let backend = AxBackend::with_config(AxConfig { threads, actions, ..Default::default() });
        let started = Instant::now();
        let tree = backend.tree(&options).unwrap();
        eprintln!(
            "threads={threads} actions={actions:?}: {} elements in {:?}",
            tree.root.count(),
            started.elapsed()
        );
        if actions == ActionMode::None {
            assert!(tree.root.iter().all(|(e, _)| e.actions.is_empty()));
        }
        shapes.push(shape(&tree));
    }
    // Finder is idle in the background, so its tree should not change between walks; allow
    // for the odd element appearing or vanishing rather than flake.
    for other in &shapes[1..] {
        let diff = shapes[0].len().abs_diff(other.len());
        assert!(diff * 50 <= shapes[0].len(), "trees differ by {diff} elements");
    }
}

#[test]
fn hit_test_and_focus_queries() {
    let Some(backend) = backend() else { return };
    // The menu bar's Apple menu is always at the top-left of the main display.
    match backend.element_at(Point::new(20.0, 10.0)) {
        Ok(element) => {
            eprintln!("element at (20, 10): {} {:?}", element.role, element.label());
            assert!(!element.role.is_empty());
            let id = element.id.expect("hit-tested elements get an id");
            assert_eq!(backend.element(&id).unwrap().role, element.role);
        }
        Err(Error::NotFound(why)) => eprintln!("note: {why}"),
        Err(e) => panic!("{e}"),
    }
    match backend.focused_element() {
        Ok(element) => assert!(element.id.is_some()),
        Err(Error::NotFound(_) | Error::Timeout(..)) => {}
        Err(e) => panic!("{e}"),
    }
}

/// `focused_element` in a loop: every failure must be a legitimate "nothing is focused" (the
/// focused application says so, or no application is frontmost at all, as on a hosted CI
/// runner between jobs) or the application not answering in time — never a raw
/// platform error, and never a failure of the system-wide element leaking through.
#[test]
fn focused_element_failures_are_legitimate() {
    let Some(backend) = backend() else { return };
    let (mut ok, mut none, mut slow) = (0, 0, 0);
    for _ in 0..200 {
        match backend.focused_element() {
            Ok(element) => {
                assert!(element.id.is_some());
                ok += 1;
            }
            Err(Error::NotFound(why)) => {
                assert!(why.contains("focused application") || why == "no frontmost application", "{why}");
                none += 1;
            }
            Err(Error::Timeout(..)) => slow += 1,
            Err(e) => panic!("{e}"),
        }
    }
    eprintln!("focused_element x200: {ok} found, {none} none focused, {slow} timed out");
}

#[test]
fn cached_snapshots_are_shared() {
    let Some(_) = backend() else { return };
    let Some(pid) = finder_pid() else { return };
    let backend = AxBackend::with_config(AxConfig {
        cache_max_age: Some(Duration::from_secs(5)),
        ..Default::default()
    });
    let options = all(TreeTarget::App(pid));
    let first = backend.tree_shared(&options).unwrap();
    let mut hits = 0;
    let mut fastest = Duration::MAX;
    for _ in 0..20 {
        let started = Instant::now();
        let again = backend.tree_shared(&options).unwrap();
        fastest = fastest.min(started.elapsed());
        assert_eq!(again.pid, pid);
        hits += usize::from(Arc::ptr_eq(&first, &again));
    }
    // Whether Finder stays silent for the whole loop is up to Finder; report, don't assert.
    eprintln!("cache: {hits}/20 repeat snapshots were served from memory, fastest {fastest:?}");
    // A different question is never answered from another question's cache entry.
    let shallow = backend.tree_shared(&TreeOptions { max_depth: Some(0), ..options }).unwrap();
    assert_eq!(shallow.root.count(), 1);
}

/// Role, frame and depth of every element: what must not depend on how the tree was read.
fn geometry(tree: &Tree) -> Vec<(usize, String, Option<cu_core::Rect>)> {
    tree.root.iter().map(|(e, depth)| (depth, e.role.clone(), e.frame)).collect()
}

#[test]
fn reading_strategies_agree_on_a_real_tree() {
    use cu_ax::walk::Phases;
    use cu_ax::AttributeProfile;
    let Some(_) = backend() else { return };
    let Some(pid) = finder_pid() else { return };
    let visible = TreeOptions { target: TreeTarget::App(pid), ..Default::default() };
    let reference = AxBackend::with_config(AxConfig {
        frame_attribute: false,
        phases: Phases::Single,
        ..Default::default()
    });
    let Ok(want) = reference.tree(&visible) else { return };
    let configs: [(&str, AxConfig); 4] = [
        ("AXFrame", AxConfig { phases: Phases::Single, ..Default::default() }),
        ("two-phase", AxConfig { phases: Phases::Two, ..Default::default() }),
        ("defaults", AxConfig::default()),
        ("tailored", AxConfig { attributes: AttributeProfile::Tailored, ..Default::default() }),
    ];
    for (name, config) in configs {
        let backend = AxBackend::with_config(config);
        let (tree, stats) = backend.tree_with_stats(&visible).unwrap();
        eprintln!("Finder visible-only, {name}: {} elements, {:?}", tree.root.count(), stats.walk);
        // Finder may change between two snapshots; frames of the elements both have must agree.
        let (a, b) = (geometry(&want), geometry(&tree));
        let same = a.iter().zip(&b).filter(|(x, y)| x == y).count();
        assert!(same * 10 >= a.len().min(b.len()) * 9, "{name}: only {same} of {} elements agree", a.len());
        assert!(tree.root.iter().any(|(e, _)| e.frame.is_some()), "{name}: no element has a frame");
    }
}

#[test]
fn subtrees_stats_and_deltas_on_a_real_tree() {
    let Some(backend) = backend() else { return };
    let Some(pid) = finder_pid() else { return };
    let options = all(TreeTarget::App(pid));
    let (tree, stats) = backend.tree_with_stats(&options).unwrap();
    eprintln!("Finder everything: {:?} in {:?}: {:?}", stats.source, stats.elapsed, stats.walk);
    assert_eq!(stats.source, cu_ax::SnapshotSource::Walked);
    assert!(stats.walk.fetches as usize >= tree.root.count());
    assert!(stats.walk.threads >= 1);

    let bar = tree.root.children.iter().find(|c| c.role == "AXMenuBar").expect("menu bar");
    let sub = backend.subtree(bar.id.as_ref().unwrap(), &options).unwrap();
    assert_eq!(sub.root.role, "AXMenuBar");
    assert_eq!(sub.root.id, bar.id);
    assert!(sub.root.count() * 10 >= bar.count() * 9);
    assert_eq!(backend.element_pid(bar.id.as_ref().unwrap()).unwrap(), Some(pid));
    assert_eq!(backend.child_count(bar.id.as_ref().unwrap()).unwrap(), bar.children.len());

    let before = backend.tree_delta(&options).unwrap();
    assert!(before.diff.is_none());
    let delta = backend.tree_delta(&options).unwrap();
    let diff = delta.diff.expect("second delta has a diff");
    eprintln!(
        "Finder delta between two snapshots: {} of {} elements",
        diff.elements(),
        delta.tree.root.count()
    );
    assert_eq!(
        diff.apply(&before.tree.root).as_ref(),
        Some(&delta.tree.root),
        "the diff reproduces the snapshot"
    );
    assert!(!backend.is_unresponsive(pid));
}

#[test]
fn hit_tested_elements_get_a_path() {
    let Some(backend) = backend() else { return };
    // Somewhere in the menu bar: owned by the frontmost application or the system UI.
    let Ok(element) = backend.element_at(Point::new(20.0, 10.0)) else { return };
    let id = element.id.expect("id");
    let parsed = id::parse(&id).unwrap();
    eprintln!("element at (20, 10): {} with id {id}", element.role);
    match backend.locate(&id) {
        Ok(located) => {
            let located = id::parse(&located).unwrap();
            assert_eq!(located.handle, parsed.handle, "locating does not change which element it is");
            let (hash, path) = located.path.expect("a located id has a path");
            // The path alone leads back to an element of the same role.
            let by_path = id::encode(located.pid, None, Some((hash, &id::join_path(&path))));
            assert_eq!(backend.element(&by_path).unwrap().role, element.role);
        }
        Err(Error::NotFound(why)) => eprintln!("note: {why}"),
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn watching_is_read_only() {
    use cu_ax::{ChangeMask, ChangeSource};
    let Some(backend) = backend() else { return };
    let Some(pid) = finder_pid() else { return };
    let subscription = match backend.watch(pid, ChangeMask::ALL) {
        Ok(s) => s,
        Err(Error::Unsupported(why)) => return eprintln!("skipped: {why}"),
        Err(e) => panic!("{e}"),
    };
    assert!(backend.change_count(pid).is_some());
    // Nothing is done to Finder; whatever it posts on its own in 100 ms is reported.
    let mut seen = 0;
    while let Some(event) = subscription.wait(Duration::from_millis(100)) {
        assert_eq!(event.pid, pid);
        seen += 1;
        if seen >= 50 {
            break;
        }
    }
    eprintln!("Finder posted {seen} notification(s) while idle");
    let source: &dyn ChangeSource = &backend;
    assert!(source.subscribe(pid, ChangeMask::ALL).is_ok());
    assert!(matches!(backend.watch(99_999_999, ChangeMask::ALL), Err(Error::NotFound(_))));
}

#[test]
fn dock_and_status_items() {
    let Some(backend) = backend() else { return };
    let dock = std::process::Command::new("pgrep").args(["-x", "Dock"]).output().ok();
    let dock =
        dock.and_then(|o| String::from_utf8_lossy(&o.stdout).lines().next()?.trim().parse::<Pid>().ok());
    if let Some(pid) = dock {
        let tree = backend.tree(&TreeOptions { target: TreeTarget::App(pid), ..Default::default() }).unwrap();
        let items = tree.root.iter().filter(|(e, _)| e.role == "AXDockItem").count();
        eprintln!("Dock: {} visible elements, {items} dock items", tree.root.count());
        check_tree(&tree);
    }
    let extras = AxBackend::with_config(AxConfig { menu_extras: true, ..Default::default() });
    if let Ok(tree) = extras.tree(&TreeOptions::default()) {
        let bars = tree.root.children.iter().filter(|c| c.role == "AXMenuBar").count();
        eprintln!("{}: {bars} menu bar element(s) with status items included", tree.app_name);
        assert!(tree.root.iter().all(|(e, _)| e.id.is_some()));
    }
}

fn live_actions_allowed() -> bool {
    std::env::var("CU_LIVE_TESTS").as_deref() == Ok("1")
}

/// Performs a real accessibility action on Finder. Never run during development.
#[test]
#[ignore = "performs a real AX action; needs CU_LIVE_TESTS=1"]
fn live_perform_action_on_finder_menu_bar() {
    if !live_actions_allowed() {
        return;
    }
    let Some(backend) = backend() else { return };
    let Some(pid) = finder_pid() else { return };
    let tree = backend.tree(&all(TreeTarget::App(pid))).unwrap();
    let item = tree.root.find(|e| e.role == "AXMenuBarItem" && e.title.as_deref() == Some("View")).unwrap();
    let id = item.id.clone().unwrap();
    backend.perform_action(&id, "AXPress").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    backend.perform_action(&id, "AXCancel").unwrap();
    assert!(matches!(backend.perform_action(&id, "AXNoSuchAction"), Err(Error::Unsupported(_))));
}

/// Writes a value and moves keyboard focus in the frontmost app. Never run during development.
#[test]
#[ignore = "sets a value and moves focus; needs CU_LIVE_TESTS=1"]
fn live_set_value_and_focus() {
    if !live_actions_allowed() {
        return;
    }
    let Some(backend) = backend() else { return };
    let tree = backend.tree(&TreeOptions::default()).unwrap();
    let Some(field) = tree.root.find(|e| e.role == "AXTextField" && e.enabled) else {
        return eprintln!("skipped: no text field in the frontmost app");
    };
    let id = field.id.clone().unwrap();
    backend.focus(&id).unwrap();
    backend.set_value(&id, "cu-ax live test").unwrap();
    assert_eq!(backend.element(&id).unwrap().value.as_deref(), Some("cu-ax live test"));
    backend.set_value(&id, field.value.as_deref().unwrap_or("")).unwrap();
}

/// Switches on an Electron app's accessibility tree. Never run during development.
#[test]
#[ignore = "writes an attribute on another app; needs CU_LIVE_TESTS=1 and CU_AX_ELECTRON_PID"]
fn live_enhanced_ui_round_trip() {
    if !live_actions_allowed() {
        return;
    }
    let Some(backend) = backend() else { return };
    let Some(pid) = std::env::var("CU_AX_ELECTRON_PID").ok().and_then(|p| p.parse::<Pid>().ok()) else {
        return eprintln!("skipped: set CU_AX_ELECTRON_PID");
    };
    let before = backend.tree(&all(TreeTarget::App(pid))).unwrap().root.count();
    let guard = backend.enable_enhanced_ui(pid).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let after = backend.tree(&all(TreeTarget::App(pid))).unwrap().root.count();
    eprintln!("{}: {before} -> {after} elements", guard.attribute());
    assert!(after >= before);
}
