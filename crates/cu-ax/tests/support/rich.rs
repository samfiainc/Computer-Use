//! In-process checks of the second-pass features against a fixture window with a large table,
//! nested scroll views, a main menu, a sheet and a popover. Included by `inprocess.rs`.
//!
//! Hard assertions are invariants of this crate (two walks of the same UI agree, a patched
//! snapshot equals a fresh one, a diff applies). What AppKit happens to do — where it hangs a
//! sheet, which notifications it posts — is printed as an observation instead.

use std::time::{Duration, Instant};

use cu_ax::walk::Phases;
use cu_ax::{
    id, ActionMode, AttributeProfile, AxBackend, AxConfig, ChangeKind, ChangeMask, SnapshotSource, TreeDiff,
};
use cu_core::{Accessibility, Element, ElementId, Pid, Tree, TreeOptions, TreeTarget};
use objc2::MainThreadMarker;
use objc2_foundation::NSString;

use super::support::{pump, Fixture, Layout, SHEET_TITLE, TITLE};

pub const TABLE_ROWS: usize = 100_000;

fn me() -> Pid {
    std::process::id() as Pid
}

fn app(visible_only: bool) -> TreeOptions {
    TreeOptions { target: TreeTarget::App(me()), visible_only, ..Default::default() }
}

/// Everything about a tree that does not depend on which backend (registry) produced it.
/// Depth, role, title, value, frame and id path of one element.
type Row = (usize, String, Option<String>, Option<String>, Option<cu_core::Rect>, Option<String>);

fn shape(root: &Element) -> Vec<Row> {
    root.iter()
        .map(|(e, depth)| {
            let path = e.id.as_ref().and_then(|i| id::path_of(i.as_str())).map(str::to_owned);
            (depth, e.role.clone(), e.title.clone(), e.value.clone(), e.frame, path)
        })
        .collect()
}

fn count(root: &Element, role: &str) -> usize {
    root.iter().filter(|(e, _)| e.role == role).count()
}

fn labelled(root: &Element, prefix: &str) -> usize {
    root.iter().filter(|(e, _)| e.value.as_deref().is_some_and(|v| v.starts_with(prefix))).count()
}

fn best_of<T>(runs: usize, mut f: impl FnMut() -> T) -> (Duration, T) {
    let mut best = Duration::MAX;
    let mut last = None;
    for _ in 0..runs.max(1) {
        let started = Instant::now();
        let out = f();
        best = best.min(started.elapsed());
        last = Some(out);
    }
    (best, last.expect("at least one run"))
}

/// Menus are exposed even while the screen is locked, so these run in every environment.
pub fn menu_checks(fixture: &Fixture, window_exposed: bool) {
    let backend = AxBackend::new();
    let all = backend.tree(&app(false)).expect("own tree");
    let bar = all.root.children.iter().find(|c| c.role == "AXMenuBar").expect("menu bar");
    let titles: Vec<&str> = bar.children.iter().filter_map(|c| c.title.as_deref()).collect();
    println!("inprocess: menu bar items {titles:?}");
    assert!(titles.contains(&"Edit"), "{titles:?}");
    let items = count(&all.root, "AXMenuItem");
    assert!(items >= 5, "New, Open, Close, Copy, Paste at least; got {items}");
    for wanted in ["New", "Open", "Close", "Copy", "Paste"] {
        assert!(
            all.root.find(|e| e.role == "AXMenuItem" && e.title.as_deref() == Some(wanted)).is_some(),
            "{wanted}"
        );
    }

    // With `visible_only`, closed menus are not descended into (their items are never read).
    let (visible, stats) = backend.tree_with_stats(&app(true)).expect("visible tree");
    assert_eq!(count(&visible.root, "AXMenuItem"), 0, "no menu is open");
    assert!(visible.root.find(|e| e.role == "AXMenuBarItem").is_some());
    assert_eq!(stats.source, SnapshotSource::Walked);
    assert!((stats.walk.fetches as usize) < all.root.count(), "{stats:?}");
    // ... unless asked for.
    let with_menus = AxBackend::with_config(AxConfig { closed_menus: true, ..Default::default() });
    assert!(count(&with_menus.tree(&app(true)).unwrap().root, "AXMenuItem") >= 5);

    // Ids: every element has a path; a handle-only id can be located again; paths resolve
    // after the registry forgot everything.
    let item = all.root.find(|e| e.role == "AXMenuItem" && e.title.as_deref() == Some("Paste")).unwrap();
    let full = item.id.clone().unwrap();
    let handle = id::handle_of(full.as_str()).expect("handle");
    let handle_only = id::encode(me(), Some(handle), None);
    assert_eq!(backend.element_pid(&full).unwrap(), Some(me()));
    assert_eq!(backend.locate(&handle_only).expect("locate"), full, "climbing AXParent finds the same path");
    assert_eq!(backend.locate(&full).unwrap(), full);
    // A handle-only id of an element seen in a snapshot is re-read with its path attached.
    assert_eq!(backend.element(&handle_only).unwrap().id, Some(full.clone()));
    backend.forget_elements();
    assert_eq!(backend.element(&full).unwrap().title.as_deref(), Some("Paste"));
    assert_eq!(backend.child_count(&bar.id.clone().unwrap()).unwrap(), bar.children.len());

    // Subtree snapshots reproduce their part of the tree, ids included.
    let fresh = backend.tree(&app(false)).unwrap();
    let bar = fresh.root.children.iter().find(|c| c.role == "AXMenuBar").unwrap();
    let sub = backend.subtree(bar.id.as_ref().unwrap(), &app(false)).expect("subtree");
    assert_eq!(&sub.root, bar);

    // A diff of an unchanged UI is empty, and of a renamed item names just that item.
    let first = backend.tree_delta(&app(false)).unwrap();
    assert!(first.diff.is_none());
    let second = backend.tree_delta(&app(false)).unwrap();
    let diff = second.diff.expect("second call has a diff");
    assert!(diff.is_empty(), "{diff:#?}");
    assert_eq!(diff.unchanged, second.tree.root.count());

    notification_checks(fixture);

    // `AXFrame` and `AXPosition` + `AXSize` describe the same rectangle.
    let legacy = AxBackend::with_config(AxConfig { frame_attribute: false, ..Default::default() });
    let (time_legacy, old_way) = best_of(5, || legacy.tree(&app(false)).unwrap());
    let (time_all, all) = best_of(5, || backend.tree(&app(false)).unwrap());
    assert_eq!(shape(&old_way.root), shape(&all.root), "frames differ between AXFrame and position + size");
    assert!(
        all.root.iter().any(|(e, _)| e.frame.is_some_and(|f| f.width > 0.0)),
        "some element has a real frame"
    );
    println!(
        "inprocess: {} menu elements read with AXPosition + AXSize instead of AXFrame: {time_legacy:?}",
        old_way.root.count()
    );
    let (time_visible, visible) = best_of(5, || backend.tree(&app(true)).unwrap());
    println!(
        "inprocess: menu tree: {} elements in {time_all:?} ({:.1} us/element); visible-only {} elements in {time_visible:?}{}",
        all.root.count(),
        time_all.as_secs_f64() * 1e6 / all.root.count() as f64,
        visible.root.count(),
        if window_exposed { "" } else { " (no window exposed)" },
    );
    attribute_costs(&backend, &all, "AXMenuItem");
}

/// Watch this process, rename a menu item, and follow the change through the observer, the
/// patched cache and the diff. Whether AppKit posts a notification for the rename is its
/// business; if it does, everything downstream must be exact.
fn notification_checks(fixture: &Fixture) {
    // AppKit keeps adding system items (Writing Tools, AutoFill, …) to the Edit menu for a
    // moment after launch, without saying so; wait until two looks at the tree agree. This
    // comes before the observer is registered: those items are served by other processes,
    // and HIServices has been seen to crash in its own queue
    // (`processObserverForRemoteProcessNotifications`) when an observer of this very process
    // is being set up while they appear.
    let plain = AxBackend::new();
    let mut size = 0;
    for _ in 0..20 {
        pump(0.15);
        let now = plain.tree(&app(false)).unwrap().root.count();
        if now == size {
            break;
        }
        size = now;
    }
    let cached = AxBackend::with_config(AxConfig {
        cache_max_age: Some(Duration::from_secs(60)),
        ..Default::default()
    });
    let subscription = match cached.watch(me(), ChangeMask::ALL) {
        Ok(subscription) => subscription,
        Err(e) => return println!("inprocess: NOTE this process cannot be observed: {e}"),
    };
    let before = cached.tree_delta(&app(false)).expect("first delta");
    assert!(before.diff.is_none());
    pump(0.1);
    subscription.drain();
    let (warm, stats) = cached.tree_with_stats(&app(false)).unwrap();
    let (again, repeat) = cached.tree_with_stats(&app(false)).unwrap();
    println!(
        "inprocess: observed menu tree of {} elements; repeat snapshots: {:?} then {:?} in {:?}",
        warm.root.count(),
        stats.source,
        repeat.source,
        repeat.elapsed
    );
    assert_eq!(repeat.source, SnapshotSource::Cached, "nothing was posted in between");
    assert!(std::sync::Arc::ptr_eq(&warm, &again));
    let full_walk = warm.root.count() as u32;

    // AppKit says nothing when a menu item is renamed, so a snapshot taken now is the cached
    // one: that is the documented limit of the cache (bounded by `cache_max_age`).
    assert!(fixture.rename_edit_item("Copy", "Copy That"));
    pump(0.1);
    assert!(subscription.try_next().is_none(), "AppKit posts nothing for a renamed menu item");
    assert_eq!(cached.tree_with_stats(&app(false)).unwrap().1.source, SnapshotSource::Cached);

    // Each step: the application announces a change (as a well-behaved one does), and the next
    // snapshot must (a) arrive as an event naming the right element, (b) be produced by
    // re-reading only part of the tree, and (c) equal a fresh walk.
    let steps: [(Option<&str>, &str, &str, ChangeKind); 4] = [
        // The Edit menu's content changed: its subtree is re-read, which finds the rename.
        (Some("Edit"), "AXLayoutChanged", "AXMenu", ChangeKind::LayoutChanged),
        // A title change is a single element.
        (Some(""), "AXTitleChanged", "AXMenuBar", ChangeKind::TitleChanged),
        // A menu opening shows in its parent (the menu bar item's selection).
        (Some("Edit"), "AXMenuOpened", "AXMenu", ChangeKind::MenuOpened),
        // The application element itself: one element, at the root.
        (None, "AXTitleChanged", "AXApplication", ChangeKind::TitleChanged),
    ];
    let count = cached.change_count(me()).expect("observed");
    for (step, (target, notification, role, kind)) in steps.into_iter().enumerate() {
        assert!(fixture.post_notification(target, notification));
        let event = (0..50).find_map(|_| {
            pump(0.01);
            subscription.try_next()
        });
        let event = event.unwrap_or_else(|| panic!("{notification} was not delivered"));
        assert_eq!((event.pid, event.kind, event.notification), (me(), kind, notification));
        let about =
            cached.element(event.element.as_ref().expect("element id")).expect("element of the event");
        assert_eq!(about.role, role, "{notification}");
        assert_eq!(cached.change_count(me()), Some(count + step as u64 + 1));

        let (after, stats) = cached.tree_with_stats(&app(false)).unwrap();
        let fresh = plain.tree(&app(false)).unwrap();
        println!(
            "inprocess: {notification} about {role}: snapshot {:?} in {:?}, {} subtree(s) + {} node(s), {} reads (a walk makes {full_walk})",
            stats.source, stats.elapsed, stats.subtrees, stats.nodes, stats.walk.fetches + stats.nodes,
        );
        assert_eq!(stats.source, SnapshotSource::Patched, "{notification}");
        assert!(stats.walk.fetches + stats.nodes < full_walk / 2, "{stats:?}");
        assert_eq!(shape(&after.root), shape(&fresh.root), "{notification}: patched snapshot != fresh walk");
        assert!(!after.truncated);
        // Unchanged elements keep their ids across a patch.
        let ids = |t: &Tree| {
            t.root.iter().filter_map(|(e, _)| e.id.clone()).collect::<std::collections::HashSet<_>>()
        };
        assert!(ids(&after).is_superset(&ids(&warm)) || step == 0);
        if step == 0 {
            assert!(
                after.root.find(|e| e.title.as_deref() == Some("Copy That")).is_some(),
                "the rename was picked up"
            );
            assert_eq!((stats.subtrees, stats.nodes), (1, 0));
            // The diff against the snapshot from before the rename is that one item.
            let delta = cached.tree_delta(&app(false)).unwrap();
            assert_eq!(delta.stats.source, SnapshotSource::Cached, "nothing new since the patch");
            let diff = delta.diff.expect("diff");
            println!(
                "inprocess: the diff for the rename carries {} of {full_walk} elements",
                diff.elements()
            );
            assert_eq!(diff.changed.len(), 1, "{diff:#?}");
            assert_eq!(diff.changed[0].title.as_deref(), Some("Copy That"));
            assert!(diff.added.is_empty() && diff.removed.is_empty());
            assert_eq!(diff.apply(&before.tree.root).as_ref(), Some(&delta.tree.root));
        }
    }
    assert!(subscription.wait_quiet(Duration::from_millis(20), Duration::from_secs(2)), "the UI settles");
    assert_eq!(subscription.lost(), 0);

    // A callback sees the same events, on the observer's thread, until its guard is dropped.
    let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = seen.clone();
    let guard = cached
        .on_change(me(), ChangeMask::of(&[ChangeKind::LayoutChanged]), move |event| {
            assert_eq!(event.kind, ChangeKind::LayoutChanged);
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        })
        .expect("on_change");
    fixture.post_notification(Some("Edit"), "AXLayoutChanged");
    fixture.post_notification(Some(""), "AXTitleChanged"); // filtered out by the mask
    for _ in 0..50 {
        pump(0.01);
        if seen.load(std::sync::atomic::Ordering::Relaxed) > 0 {
            break;
        }
    }
    assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 1);
    drop(guard);
    fixture.post_notification(Some("Edit"), "AXLayoutChanged");
    pump(0.1);
    assert_eq!(seen.load(std::sync::atomic::Ordering::Relaxed), 1, "a dropped guard hears nothing");

    // A notification this crate cannot bound (application-level) walks the tree again.
    subscription.drain();
    fixture.post_notification(None, "AXApplicationActivated");
    pump(0.1);
    let (_, stats) = cached.tree_with_stats(&app(false)).unwrap();
    println!("inprocess: AXApplicationActivated: snapshot {:?}", stats.source);
    assert_eq!(stats.source, SnapshotSource::Walked);

    assert!(fixture.rename_edit_item("Copy That", "Copy"));
    fixture.post_notification(Some("Edit"), "AXLayoutChanged");
    pump(0.05);
}

/// Print what each attribute of one element of `role` costs to read.
fn attribute_costs(backend: &AxBackend, tree: &Tree, role: &str) {
    const ATTRIBUTES: [&str; 12] = [
        "AXRole",
        "AXSubrole",
        "AXTitle",
        "AXValue",
        "AXDescription",
        "AXIdentifier",
        "AXPosition",
        "AXSize",
        "AXEnabled",
        "AXFocused",
        "AXSelected",
        "AXChildren",
    ];
    let Some(id) = tree.root.find(|e| e.role == role).and_then(|e| e.id.clone()) else { return };
    let Ok(costs) = backend.profile_attributes(&id, &ATTRIBUTES, 30) else { return };
    let line: Vec<String> = costs
        .iter()
        .map(|c| {
            format!(
                "{}{}={:.1}",
                &c.attribute[2..],
                if c.supported { "" } else { "(n/a)" },
                c.mean.as_secs_f64() * 1e6
            )
        })
        .collect();
    let us = |attributes: &[&str]| {
        backend.profile_batch(&id, attributes, 30).map_or(f64::NAN, |d| d.as_secs_f64() * 1e6)
    };
    println!("inprocess: {role} attribute cost in us: {}", line.join(" "));
    println!(
        "inprocess: {role} batched: all 12 = {:.1} us, structure (role, position, size, children) = {:.1} us, details = {:.1} us",
        us(&ATTRIBUTES),
        us(&["AXRole", "AXPosition", "AXSize", "AXChildren"]),
        us(&["AXSubrole", "AXTitle", "AXValue", "AXDescription", "AXIdentifier", "AXEnabled", "AXFocused", "AXSelected"]),
    );
    println!(
        "inprocess: {role} geometry: position+size = {:.1} us, AXFrame = {:.1} us; role alone = {:.1} us; role+children = {:.1} us",
        us(&["AXPosition", "AXSize"]),
        us(&["AXFrame"]),
        us(&["AXRole"]),
        us(&["AXRole", "AXChildren"]),
    );
}

/// With no window exposed and no menu, AppKit reports the application element as its own only
/// child. The walk must notice instead of descending forever.
pub fn self_cycle_check(mtm: MainThreadMarker) {
    objc2_app_kit::NSApplication::sharedApplication(mtm).setMainMenu(None);
    pump(0.05);
    let backend = AxBackend::new();
    let (tree, stats) = backend
        .tree_with_stats(&TreeOptions { max_nodes: Some(2000), ..app(false) })
        .expect("tree of a process with nothing to show");
    println!(
        "inprocess: application with nothing exposed: {} element(s), {} cycle(s) cut, truncated={}",
        tree.root.count(),
        stats.walk.cycles,
        tree.truncated
    );
    assert!(tree.root.count() < 2000, "the walk ran into the node limit: a cycle was followed");
    assert!(!tree.truncated);
}

/// The window checks. [`menu_checks`] runs separately, against a fixture without the table:
/// with it the full snapshot is truncated by `max_children`, and truncated ones are not patched.
pub fn checks(fixture: &mut Fixture) {
    let backend = AxBackend::new();

    // --- A table with 100 000 rows. ---
    // Asked for what is visible, the table is read through its visible rows: a few dozen
    // elements, not a hundred thousand.
    let (visible, stats) = backend.tree_with_stats(&app(true)).expect("visible tree");
    assert!(!visible.truncated);
    let table = visible.root.find(|e| e.role == "AXTable").expect("table");
    let table_id = table.id.clone().unwrap();
    let rows = count(table, "AXRow");
    let reported = backend.child_count(&table_id).unwrap();
    println!(
        "inprocess: table reports {reported} children; visible-only walk kept {rows} rows, {} elements in all, {} reads in {:?}",
        visible.root.count(),
        stats.walk.fetches + stats.walk.detail_fetches,
        stats.elapsed
    );
    assert!(reported >= TABLE_ROWS, "{reported}");
    assert!((1..200).contains(&rows), "{rows} rows of {TABLE_ROWS} are on screen");
    assert!(visible.root.count() < 3000, "{}", visible.root.count());
    println!("inprocess: cells reading \"row 0…\" in the visible tree: {}", labelled(&visible.root, "row 0"));
    // What the careful path avoids: one request for the whole child list.
    for attributes in
        [&["AXChildren"][..], &["AXRows"], &["AXVisibleRows"], &["AXRole", "AXPosition", "AXSize"]]
    {
        if let Ok(cost) = backend.profile_batch(&table_id, attributes, 1) {
            println!("inprocess: table {attributes:?} in one request: {cost:?}");
        }
    }
    let (count_time, _) = best_of(3, || backend.child_count(&table_id).unwrap());
    println!("inprocess: table child count: {count_time:?}");

    // Asked for everything, the child cap bounds the walk and says so.
    let capped = AxBackend::with_config(AxConfig {
        max_children: 40,
        actions: ActionMode::None,
        ..Default::default()
    });
    let (everything, stats) = capped.tree_with_stats(&app(false)).expect("capped tree");
    let table = everything.root.find(|e| e.role == "AXTable").expect("table");
    assert!(everything.truncated, "a capped child list is a truncation");
    assert!(table.children.len() <= 40, "{}", table.children.len());
    println!(
        "inprocess: everything with max_children=40: {} elements ({} under the table) in {:?}",
        everything.root.count(),
        table.count(),
        stats.elapsed
    );

    // --- Nested scroll views: 400 + 60 labels, of which a dozen or so can be seen. ---
    let scrolled = labelled(&visible.root, "scrolled ");
    let nested = labelled(&visible.root, "nested ");
    println!(
        "inprocess: visible-only keeps {scrolled} of 400 scrolled labels and {nested} of 60 nested ones"
    );
    assert!((1..60).contains(&scrolled), "{scrolled}");
    assert!(nested < 30, "{nested}");
    let all_labels = AxBackend::with_config(AxConfig { max_children: 40, ..Default::default() });
    let everything = all_labels.tree(&app(false)).unwrap();
    assert_eq!(labelled(&everything.root, "scrolled "), 400);
    assert_eq!(labelled(&everything.root, "nested "), 60);

    // --- One read or two: every strategy returns the same tree; compare what each costs. ---
    let reference = shape(&visible.root);
    for (name, phases, attributes) in [
        ("single pass", Phases::Single, AttributeProfile::Full),
        ("auto two-phase", Phases::Auto, AttributeProfile::Full),
        ("always two-phase", Phases::Two, AttributeProfile::Full),
        ("auto two-phase, tailored attributes", Phases::Auto, AttributeProfile::Tailored),
        ("single pass, tailored attributes", Phases::Single, AttributeProfile::Tailored),
    ] {
        let b = AxBackend::with_config(AxConfig { phases, attributes, ..Default::default() });
        let (time, (tree, stats)) = best_of(5, || b.tree_with_stats(&app(true)).unwrap());
        let got = shape(&tree.root);
        if attributes == AttributeProfile::Full {
            assert_eq!(got, reference, "{name}");
        } else if got != reference {
            let differing = got.iter().zip(&reference).filter(|(a, b)| a != b).count();
            println!("inprocess: NOTE {name}: {differing} elements differ from the full read");
        }
        println!(
            "inprocess: visible-only, {name}: {} elements in {time:?}; {} reads ({} structure-only, {} detail), {} culled",
            tree.root.count(),
            stats.walk.fetches + stats.walk.detail_fetches,
            stats.walk.structure_fetches,
            stats.walk.detail_fetches,
            stats.walk.culled,
        );
    }
    attribute_costs(&backend, &visible, "AXStaticText");
    attribute_costs(&backend, &visible, "AXButton");
    attribute_costs(&backend, &visible, "AXRow");

    // --- A walk cut short still returns a well-formed tree. ---
    let rushed = backend.tree(&TreeOptions { timeout_ms: 2, ..app(true) }).unwrap();
    let limited = backend.tree(&TreeOptions { max_nodes: Some(50), ..app(true) }).unwrap();
    assert!(rushed.truncated && limited.truncated);
    assert_eq!(limited.root.count(), 50);
    println!("inprocess: 2 ms deadline kept {} elements", rushed.root.count());

    // --- Change notifications, the patched cache and diffs. ---
    let cached = AxBackend::with_config(AxConfig {
        cache_max_age: Some(Duration::from_secs(60)),
        ..Default::default()
    });
    let plain = AxBackend::new();
    let subscription = cached.watch(me(), ChangeMask::ALL).expect("watch own process");
    let first = cached.tree_delta(&app(true)).unwrap();
    assert!(first.diff.is_none());
    pump(0.2); // registration-time notifications
    subscription.drain();
    let warm = cached.tree_delta(&app(true)).unwrap();
    let (again, stats) = cached.tree_with_stats(&app(true)).unwrap();
    if stats.source != SnapshotSource::Cached {
        println!("inprocess: NOTE the UI did not stay quiet ({:?}); cache checks skipped", stats.source);
    } else {
        assert!(std::sync::Arc::ptr_eq(&warm.tree, &again));
        // Type into the field: AppKit posts AXValueChanged for it.
        let field = again.root.find(|e| e.role == "AXTextField").and_then(|e| e.id.clone()).unwrap();
        cached.set_value(&field, "typed by the test").unwrap();
        let mut event = None;
        for _ in 0..50 {
            pump(0.02);
            event = event.or_else(|| subscription.try_next());
            if event.is_some() {
                break;
            }
        }
        match event {
            None => println!("inprocess: NOTE no notification arrived for a value change"),
            Some(event) => {
                println!(
                    "inprocess: notification {} ({:?}) for {:?}",
                    event.notification, event.kind, event.element
                );
                assert_eq!(event.pid, me());
                if event.kind == ChangeKind::ValueChanged {
                    let about = cached.element(event.element.as_ref().unwrap()).unwrap();
                    assert_eq!(about.value.as_deref(), Some("typed by the test"));
                }
                assert!(cached.change_count(me()).unwrap() >= 1);
                pump(0.1);
                let delta = cached.tree_delta(&app(true)).unwrap();
                println!(
                    "inprocess: after a value change: {:?} in {:?}, {} subtree(s) + {} node(s) re-read with {} reads",
                    delta.stats.source,
                    delta.stats.elapsed,
                    delta.stats.subtrees,
                    delta.stats.nodes,
                    delta.stats.walk.fetches,
                );
                // Patched or walked, the snapshot is what a fresh walk returns ...
                let fresh = plain.tree(&app(true)).unwrap();
                assert_eq!(shape(&delta.tree.root), shape(&fresh.root));
                // ... and the diff against the previous one is the edit, and applies.
                let diff: TreeDiff = delta.diff.expect("diff");
                assert!(
                    diff.changed.iter().any(|e| e.value.as_deref() == Some("typed by the test")),
                    "{diff:#?}"
                );
                println!(
                    "inprocess: the diff carries {} of {} elements",
                    diff.elements(),
                    delta.tree.root.count()
                );
                assert!(
                    diff.elements() * 10 < delta.tree.root.count(),
                    "one edit is a small diff: {diff:#?}"
                );
                assert_eq!(diff.apply(&warm.tree.root).as_ref(), Some(&delta.tree.root));
                assert!(subscription.wait_quiet(Duration::from_millis(30), Duration::from_secs(2)));
                let (full_time, _) = best_of(3, || plain.tree(&app(true)).unwrap());
                println!("inprocess: a full visible-only walk takes {full_time:?} for comparison");
            }
        }

        // Moving the window moves every frame in it.
        fixture.window.setFrameOrigin(objc2_foundation::NSPoint::new(230.0, 180.0));
        pump(0.3);
        let (moved, stats) = cached.tree_with_stats(&app(true)).unwrap();
        println!("inprocess: after moving the window: {:?} in {:?}", stats.source, stats.elapsed);
        if stats.source == SnapshotSource::Cached {
            println!("inprocess: NOTE AppKit posted nothing for a programmatic window move");
        } else {
            assert_eq!(shape(&moved.root), shape(&plain.tree(&app(true)).unwrap().root));
        }
    }
    fixture.field.setStringValue(&NSString::from_str("hello"));

    // --- Sheets and popovers hang off the window but are not clipped by it. ---
    fixture.show_sheet();
    let with_sheet = backend.tree(&app(true)).unwrap();
    match with_sheet.root.find(|e| e.role == "AXButton" && e.title.as_deref() == Some("Sheet OK")) {
        Some(_) => {
            let sheet = with_sheet.root.find(|e| e.role == "AXSheet");
            println!(
                "inprocess: sheet button found; AXSheet element: {}, title {:?}",
                sheet.is_some(),
                sheet.and_then(|s| s.title.clone())
            );
        }
        None => println!("inprocess: NOTE the sheet ({SHEET_TITLE}) is not in the visible tree"),
    }
    assert_eq!(
        shape(&with_sheet.root),
        shape(
            &AxBackend::with_config(AxConfig { phases: Phases::Two, ..Default::default() })
                .tree(&app(true))
                .unwrap()
                .root
        )
    );
    fixture.end_sheet();

    fixture.show_popover();
    let with_popover = backend.tree(&app(true)).unwrap();
    let everything = AxBackend::with_config(AxConfig { max_children: 40, ..Default::default() })
        .tree(&app(false))
        .unwrap();
    let in_all = everything.root.find(|e| e.title.as_deref() == Some("Popover OK")).is_some();
    let in_visible = with_popover.root.find(|e| e.title.as_deref() == Some("Popover OK")).is_some();
    println!("inprocess: popover button in the full tree: {in_all}, in the visible tree: {in_visible}");
    assert!(!in_all || in_visible, "a popover that is in the tree and on screen must survive culling");
    fixture.close_popover();

    // --- An element handed in from outside (here: AppKit's own for the window) is the same
    // element the tree has, and can be given its path.
    let tree = backend.tree(&app(true)).unwrap();
    let window =
        tree.root.find(|e| e.role == "AXWindow" && e.title.as_deref() == Some(TITLE)).expect("window");
    // SAFETY: the pointer is a live AXUIElementRef AppKit just created for the window.
    let adopted: ElementId = unsafe { backend.adopt_element(fixture.window_element()) }.expect("adopt");
    assert_eq!(id::handle_of(adopted.as_str()), id::handle_of(window.id.as_ref().unwrap().as_str()));
    assert_eq!(backend.element(&adopted).unwrap().title.as_deref(), Some(TITLE));
    assert_eq!(backend.locate(&adopted).unwrap(), window.id.clone().unwrap());
    // SAFETY: null is explicitly allowed and rejected.
    assert!(unsafe { backend.adopt_element(std::ptr::null()) }.is_err());
    let sub = backend.subtree(&adopted, &app(true)).unwrap();
    assert_eq!(shape(&sub.root).len(), window.count());
    let _ = Layout::default();
}
