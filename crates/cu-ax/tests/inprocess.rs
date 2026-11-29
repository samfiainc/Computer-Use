//! End-to-end test of the real AXUIElement code path against a UI this test process owns.
//!
//! A process can always inspect (and act on) its *own* accessibility elements, with or without
//! the Accessibility permission, so this exercises attribute batching, value decoding, ids,
//! limits, culling, the registry, path re-resolution, actions and the change cache for real —
//! without touching any other application. The fixture window is fully transparent, ignores
//! the mouse, is ordered to the back and never becomes key; the process never activates.
//!
//! AppKit needs the main thread, hence `harness = false`.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    fixture::run();
}

#[cfg(target_os = "macos")]
#[path = "support/fixture.rs"]
mod support;

#[cfg(target_os = "macos")]
#[path = "support/rich.rs"]
mod rich;

#[cfg(target_os = "macos")]
mod fixture {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use cu_ax::{id, ActionMode, AxBackend, AxConfig};
    use cu_core::{Accessibility, Element, ElementId, Error, Pid, Tree, TreeOptions, TreeTarget, WindowId};
    use objc2::MainThreadMarker;

    use super::support::{pump, Fixture, Layout, TITLE};

    const LABELS: usize = 1500;

    pub fn run() {
        let mtm = MainThreadMarker::new().expect("test main runs on the main thread");
        // Requests about our own process are answered synchronously on the calling thread, by
        // AppKit itself, so everything below stays on the main thread (and the backend walks
        // its own process single-threaded for the same reason).
        let fixture = Fixture::build(mtm, LABELS);
        if !window_is_exposed() {
            // AppKit lists no windows for the process while the screen is locked or the
            // displays are asleep (and then reports the application as its own child).
            println!(
                "inprocess: SKIPPED window checks: AppKit does not expose the fixture window \
                 (screen locked or displays asleep?)"
            );
            drop(fixture);
            let rich = Fixture::build_with(mtm, Layout { menu: true, ..Layout::default() });
            super::rich::menu_checks(&rich, false);
            super::rich::self_cycle_check(mtm);
            println!("inprocess: ok (menu and cycle checks only)");
            return;
        }
        let result = std::panic::catch_unwind(|| checks(fixture.window_number));
        drop(fixture);
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
        // The menu and notification checks need a full snapshot that is not truncated (a
        // truncated one is never patched), so not the window with the 100 000-row table.
        let menus = Fixture::build_with(mtm, Layout { menu: true, ..Layout::default() });
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| super::rich::menu_checks(&menus, true)));
        drop(menus);
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
        let mut rich = Fixture::build_with(
            mtm,
            Layout { labels: 60, table_rows: super::rich::TABLE_ROWS, scrolled_labels: 400, menu: true },
        );
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| super::rich::checks(&mut rich)));
        drop(rich);
        match result {
            Ok(()) => println!("inprocess: ok"),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    /// Whether AppKit currently lists the fixture window among the application's children.
    fn window_is_exposed() -> bool {
        let shallow = TreeOptions { max_depth: Some(1), ..everything() };
        AxBackend::new().tree(&shallow).is_ok_and(|t| {
            t.root.children.iter().any(|c| c.role == "AXWindow" && c.title.as_deref() == Some(TITLE))
        })
    }

    fn me() -> Pid {
        std::process::id() as Pid
    }

    fn everything() -> TreeOptions {
        TreeOptions { target: TreeTarget::App(me()), visible_only: false, ..Default::default() }
    }

    fn find<'a>(tree: &'a Tree, role: &str, label: &str) -> &'a Element {
        tree.root
            .find(|e| e.role == role && (e.label() == Some(label) || e.value.as_deref() == Some(label)))
            .unwrap_or_else(|| panic!("no {role} labelled {label:?}"))
    }

    fn ids(tree: &Tree) -> HashSet<ElementId> {
        tree.root.iter().map(|(e, _)| e.id.clone().expect("id")).collect()
    }

    fn checks(window_number: u32) {
        let backend = AxBackend::new();
        println!("inprocess: Accessibility permission granted = {}", backend.is_trusted());

        // --- A full snapshot decodes roles, labels, values, frames, flags and actions. ---
        let tree = backend.tree(&everything()).expect("own tree");
        assert_eq!(tree.pid, me());
        assert_eq!(tree.root.role, "AXApplication");
        assert!(!tree.truncated);
        let count = tree.root.count();
        assert!(count > LABELS, "{count} elements");
        assert_eq!(ids(&tree).len(), count, "ids are unique");

        let window = find(&tree, "AXWindow", TITLE);
        let window_frame = window.frame.expect("window frame");
        assert_eq!((window_frame.width, window_frame.x), (800.0, 200.0), "frames are in global points");
        assert!(window_frame.height >= 600.0, "content plus title bar");

        let ok = find(&tree, "AXButton", "OK");
        assert!(ok.enabled && !ok.focused);
        assert!(ok.actions.iter().any(|a| a == "AXPress"), "{:?}", ok.actions);
        // Frames are global points with a top-left origin; AppKit lays the button out from the
        // window's bottom-left, and its accessibility frame includes a pixel or so of bezel.
        let ok_frame = ok.frame.expect("button frame");
        let near = |got: f64, want: f64| (got - want).abs() <= 3.0;
        assert!(near(ok_frame.width, 100.0) && near(ok_frame.height, 30.0), "{ok_frame:?}");
        assert!(near(ok_frame.x, window_frame.x + 20.0), "{ok_frame:?}");
        assert!(near(ok_frame.bottom(), window_frame.bottom() - 20.0), "{ok_frame:?} in {window_frame:?}");

        let checkbox = find(&tree, "AXCheckBox", "Enable");
        assert_eq!(checkbox.value.as_deref(), Some("0"), "numeric values become decimal strings");
        let field = find(&tree, "AXTextField", "hello");
        assert_eq!(field.value.as_deref(), Some("hello"));
        find(&tree, "AXStaticText", "label 0");
        find(&tree, "AXStaticText", &format!("label {}", LABELS - 1));
        find(&tree, "AXStaticText", "far away");

        // --- Ids: stable across snapshots, resolvable by handle, by path, and after eviction. ---
        let again = backend.tree(&everything()).expect("second snapshot");
        assert_eq!(ids(&tree), ids(&again), "the same elements keep the same ids");
        assert!(backend.registry_len() >= count);

        let sample: Vec<&Element> =
            tree.root.iter().map(|(e, _)| e).step_by(97).chain([ok, checkbox, field]).collect();
        let reread = |id: &ElementId, want: &Element| {
            let got = backend.element(id).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert_eq!(
                (&got.role, &got.title, &got.value, &got.frame),
                (&want.role, &want.title, &want.value, &want.frame)
            );
            assert!(got.children.is_empty());
            got
        };
        for element in &sample {
            let full = element.id.as_ref().unwrap();
            assert_eq!(reread(full, element).id.as_ref(), Some(full), "re-reading returns the same id");
            let parsed = id::parse(full).unwrap();
            let (hash, indices) = parsed.path.expect("tree ids carry a path");
            let path_only = id::encode(parsed.pid, None, Some((hash, &id::join_path(&indices))));
            reread(&path_only, element);
        }
        backend.forget_elements();
        assert_eq!(backend.registry_len(), 0);
        for element in &sample {
            reread(element.id.as_ref().unwrap(), element);
        }
        // A path whose role no longer matches, or that runs off the tree, is stale — not wrong.
        let parsed = id::parse(ok.id.as_ref().unwrap()).unwrap();
        let (hash, indices) = parsed.path.unwrap();
        let wrong_role = id::encode(me(), None, Some((hash ^ 1, &id::join_path(&indices))));
        assert!(matches!(backend.element(&wrong_role), Err(Error::StaleElement(_))));
        let off_tree = id::encode(me(), None, Some((hash, "/0/9999/3")));
        assert!(matches!(backend.element(&off_tree), Err(Error::StaleElement(_))));
        let unknown_handle = id::encode(me(), Some((4_000_000, 1)), None);
        assert!(matches!(backend.element(&unknown_handle), Err(Error::StaleElement(_))));

        // --- Limits. ---
        let capped = backend.tree(&TreeOptions { max_nodes: Some(40), ..everything() }).unwrap();
        assert_eq!(capped.root.count(), 40);
        assert!(capped.truncated);
        let shallow = backend.tree(&TreeOptions { max_depth: Some(1), ..everything() }).unwrap();
        assert!(shallow.truncated && shallow.root.iter().all(|(_, d)| d <= 1));
        assert!(shallow.root.children.iter().any(|c| c.role == "AXWindow"));
        let rushed = backend.tree(&TreeOptions { timeout_ms: 1, ..everything() }).unwrap();
        assert!(rushed.truncated && rushed.root.count() < count, "1 ms is not enough for {count} elements");

        // --- Visibility culling drops what lies outside the window. ---
        let visible =
            backend.tree(&TreeOptions { target: TreeTarget::App(me()), ..Default::default() }).unwrap();
        assert!(visible.root.find(|e| e.value.as_deref() == Some("far away")).is_none());
        find(&visible, "AXButton", "OK");
        find(&visible, "AXStaticText", "label 0");
        assert!(visible.root.count() < count);
        println!("inprocess: {} of {count} elements are visible", visible.root.count());

        // --- Window targets. ---
        let by_window = backend
            .tree(&TreeOptions { target: TreeTarget::Window(WindowId(window_number)), ..everything() });
        match by_window {
            Ok(w) => {
                assert_eq!(w.root.role, "AXWindow");
                assert_eq!(w.root.title.as_deref(), Some(TITLE));
                assert_eq!(w.pid, me());
                // (Compared against a fresh snapshot: the registry was emptied above.)
                let fresh = backend.tree(&everything()).unwrap();
                assert_eq!(
                    w.root.id,
                    find(&fresh, "AXWindow", TITLE).id,
                    "a window reached either way has one id"
                );
                assert_eq!(w.root.count(), window.count());
            }
            // Resolving a window goes through the permission check even for our own.
            Err(Error::PermissionDenied(_)) => println!("inprocess: window target skipped (no permission)"),
            Err(e) => panic!("window target: {e}"),
        }

        // --- Writing: these act only on this process's own controls. ---
        let field_id = field.id.as_ref().unwrap();
        backend.set_value(field_id, "changed").expect("set text");
        assert_eq!(backend.element(field_id).unwrap().value.as_deref(), Some("changed"));
        let checkbox_id = checkbox.id.as_ref().unwrap();
        backend.perform_action(checkbox_id, "AXPress").expect("press checkbox");
        assert_eq!(backend.element(checkbox_id).unwrap().value.as_deref(), Some("1"));
        assert!(matches!(backend.perform_action(checkbox_id, "AXNoSuchAction"), Err(Error::Unsupported(_))));
        assert!(matches!(backend.perform_action(checkbox_id, ""), Err(Error::InvalidArgument(_))));
        let label_id = find(&tree, "AXStaticText", "label 0").id.as_ref().unwrap();
        assert!(
            matches!(backend.set_value(label_id, "x"), Err(Error::Unsupported(_))),
            "labels are read-only"
        );

        // --- Hit-testing within the application, keyboard focus, enhanced-UI guard. ---
        let centre = ok.frame.unwrap().center();
        match backend.element_at_in_app(me(), centre) {
            Ok(hit) => {
                println!("inprocess: hit-test at the button's centre -> {} {:?}", hit.role, hit.label());
                assert_eq!(hit.role, "AXButton");
                let (hit, known) =
                    (id::parse(&hit.id.unwrap()).unwrap(), id::parse(ok.id.as_ref().unwrap()).unwrap());
                assert_eq!(hit.handle, known.handle, "the same element keeps its registry handle");
            }
            // AppKit does not implement hit-testing for requests made from inside the process.
            Err(e) => println!("inprocess: in-app hit-test not available in-process: {e}"),
        }
        match backend.focus(field_id) {
            Ok(()) => println!("inprocess: focus accepted"),
            Err(e) => println!("inprocess: focus declined by AppKit for a non-key window: {e}"),
        }
        match backend.enable_enhanced_ui(me()) {
            Ok(guard) => {
                println!(
                    "inprocess: enhanced UI via {} (restore on drop: {})",
                    guard.attribute(),
                    guard.restores_on_drop()
                );
                drop(guard);
            }
            Err(e) => println!("inprocess: enhanced UI not offered by this process: {e}"),
        }

        // --- Action modes return the same tree; time the walk. In-process there is no IPC, so
        // this measures this crate's own per-element cost plus AppKit computing the attributes.
        let shape =
            |t: &Tree| t.root.iter().map(|(e, d)| (e.role.clone(), e.value.clone(), d)).collect::<Vec<_>>();
        let reference = shape(&backend.tree(&everything()).unwrap());
        let iterations =
            std::env::var("CU_AX_ITERATIONS").ok().and_then(|n| n.parse().ok()).unwrap_or(5usize);
        for actions in [ActionMode::All, ActionMode::Interactive, ActionMode::None] {
            let b = AxBackend::with_config(AxConfig { actions, ..Default::default() });
            let mut best = Duration::MAX;
            for _ in 0..iterations {
                let started = Instant::now();
                let t = b.tree(&everything()).unwrap();
                best = best.min(started.elapsed());
                assert_eq!(shape(&t), reference, "actions={actions:?}");
                assert_eq!(t.root.iter().any(|(e, _)| !e.actions.is_empty()), actions != ActionMode::None);
            }
            println!(
                "inprocess: {count} elements, actions={actions:?}: best of {iterations} = {best:?} ({:.1} us/element, no IPC)",
                best.as_secs_f64() * 1e6 / count as f64
            );
        }

        // --- Remembered action names: a repeat snapshot reuses them and reports the same. ---
        let actions = |t: &Tree| t.root.iter().map(|(e, _)| e.actions.clone()).collect::<Vec<_>>();
        let asking = AxBackend::with_config(AxConfig { action_max_age: None, ..Default::default() });
        let remembering = AxBackend::new();
        let _ = remembering.tree(&everything()).unwrap();
        let (mut asked, mut reused) = (Duration::MAX, Duration::MAX);
        for _ in 0..iterations {
            let started = Instant::now();
            let a = asking.tree(&everything()).unwrap();
            asked = asked.min(started.elapsed());
            let started = Instant::now();
            let r = remembering.tree(&everything()).unwrap();
            reused = reused.min(started.elapsed());
            assert_eq!(actions(&r), actions(&a), "remembered actions differ from asked ones");
        }
        println!("inprocess: repeat snapshot, actions asked / remembered: {asked:?} / {reused:?}");

        // --- The change cache: unchanged => same Arc; after a change => a fresh walk. ---
        let cached = AxBackend::with_config(AxConfig {
            cache_max_age: Some(Duration::from_secs(30)),
            ..Default::default()
        });
        let first = cached.tree_shared(&everything()).unwrap();
        pump(0.1); // let registration-time notifications settle
        let warm = cached.tree_shared(&everything()).unwrap();
        let started = Instant::now();
        let hit = cached.tree_shared(&everything()).unwrap();
        let hit_time = started.elapsed();
        if Arc::ptr_eq(&warm, &hit) {
            println!("inprocess: cache hit in {hit_time:?}");
            let field_id = hit.root.find(|e| e.role == "AXTextField").and_then(|e| e.id.clone()).unwrap();
            cached.set_value(&field_id, "changed again").unwrap();
            let mut refreshed = false;
            for _ in 0..50 {
                pump(0.02);
                let next = cached.tree_shared(&everything()).unwrap();
                if !Arc::ptr_eq(&next, &hit) {
                    assert!(next.root.find(|e| e.value.as_deref() == Some("changed again")).is_some());
                    refreshed = true;
                    break;
                }
            }
            assert!(refreshed, "a value change must invalidate the cached snapshot");
            println!("inprocess: cache invalidated by AXValueChanged");
        } else {
            println!("inprocess: cache not exercised (this process could not be observed)");
        }
        drop(first);
    }
}
