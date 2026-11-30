//! Snapshot benchmarks.
//!
//! * `walker/*` — the walk machinery alone (queueing, limits, tree assembly) on a synthetic
//!   tree with a free source, i.e. this crate's fixed overhead per element.
//! * `inprocess_menu/*`, `inprocess/*`, `inprocess_rich/*` — the real AXUIElement path against
//!   an AppKit menu and windows owned by this process. There is no IPC here (requests about
//!   one's own process are answered in-process), so this is AppKit's cost of producing the
//!   attributes plus this crate's decoding; it needs no permission. The window groups are
//!   skipped while the screen is locked, because AppKit then exposes no windows.
//! * `uia_mapping/*` — turning 1000 cached UI Automation property sets into elements (role,
//!   attribute and action mapping, physical→logical frames): the Windows backend's per-element
//!   cost once a subtree has been fetched. Platform-free, so it runs everywhere.
//! * `live/*` — full snapshots of the frontmost application and of Finder. These need the
//!   Accessibility permission and are skipped with a note when it is missing.

use std::time::Duration;

use criterion::Criterion;
use cu_ax::walk::{walk, Child, Fetched, Source, WalkParams};
use cu_core::{Element, Result};

struct Synthetic {
    fanout: u32,
    depth: u32,
}

impl Source for Synthetic {
    type Handle = u32; // depth of the node

    fn fetch(&self, depth: &u32, _remaining: Option<Duration>) -> Result<Fetched<u32>> {
        let mut element = Element::new("AXGroup");
        element.title = Some("synthetic".to_owned());
        let children = if *depth < self.depth {
            (0..self.fanout).map(|i| Child::new(depth + 1, Some(i))).collect()
        } else {
            Vec::new()
        };
        Ok(Fetched::new(element, children))
    }

    fn finish(&self, _: &u32, element: &mut Element, path: Option<&str>) {
        element.id = path.map(|p| cu_ax::id::encode(1, Some((0, 0)), Some((0, p))));
    }
}

fn walker(c: &mut Criterion) {
    // 1 + 6 + 36 + 216 + 1296 + 7776 = 9331 elements.
    let source = Synthetic { fanout: 6, depth: 5 };
    let mut group = c.benchmark_group("walker");
    for threads in [1usize, 4] {
        let params = WalkParams { threads, root_path: Some(String::new()), ..Default::default() };
        group.bench_function(format!("9331_elements_free_source_{threads}_threads"), |b| {
            b.iter(|| walk(&source, 0, &params).unwrap().nodes);
        });
    }
    // What `AxBackend` does by default: up to four threads, as many as the latency warrants.
    let params =
        WalkParams { threads: 4, adaptive: true, root_path: Some(String::new()), ..Default::default() };
    group.bench_function("9331_elements_free_source_adaptive", |b| {
        b.iter(|| walk(&source, 0, &params).unwrap().nodes);
    });
    // A source that takes 20 us per element, like a quick application over IPC.
    let slow = Slow(Synthetic { fanout: 6, depth: 3 }, Duration::from_micros(20));
    for (name, threads, adaptive) in [("1_thread", 1, false), ("4_threads", 4, false), ("adaptive", 4, true)]
    {
        let params = WalkParams { threads, adaptive, root_path: Some(String::new()), ..Default::default() };
        group.bench_function(format!("259_elements_20us_source_{name}"), |b| {
            b.iter(|| walk(&slow, 0, &params).unwrap().nodes);
        });
    }
    group.finish();
}

/// [`Synthetic`] with a busy-wait per fetch (sleeping would measure the scheduler instead).
struct Slow(Synthetic, Duration);

impl Source for Slow {
    type Handle = u32;

    fn fetch(&self, depth: &u32, remaining: Option<Duration>) -> Result<Fetched<u32>> {
        let started = std::time::Instant::now();
        while started.elapsed() < self.1 {
            std::hint::spin_loop();
        }
        self.0.fetch(depth, remaining)
    }

    fn finish(&self, depth: &u32, element: &mut Element, path: Option<&str>) {
        self.0.finish(depth, element, path);
    }
}

#[cfg(target_os = "macos")]
#[path = "../tests/support/fixture.rs"]
mod support;

#[cfg(target_os = "macos")]
mod mac {
    use std::time::{Duration, Instant};

    use criterion::Criterion;
    use cu_ax::walk::Phases;
    use cu_ax::{ActionMode, AttributeProfile, AxBackend, AxConfig, SnapshotSource};
    use cu_core::{Accessibility, Pid, TreeOptions, TreeTarget};
    use objc2_foundation::NSString;

    use super::support::{Fixture, Layout, TITLE};

    const LABELS: usize = 1500;

    fn me() -> Pid {
        std::process::id() as Pid
    }

    fn app(visible_only: bool) -> TreeOptions {
        TreeOptions { target: TreeTarget::App(me()), visible_only, ..Default::default() }
    }

    fn window_is_exposed() -> bool {
        let shallow = TreeOptions { max_depth: Some(1), ..app(false) };
        AxBackend::new().tree(&shallow).is_ok_and(|t| t.root.children.iter().any(|c| c.role == "AXWindow"))
    }

    /// The application's menus: readable in-process even while the screen is locked, so these
    /// always run. Small (a few dozen elements) but real AppKit elements.
    fn menus(c: &mut Criterion, mtm: objc2::MainThreadMarker) {
        let fixture = Fixture::build_with(mtm, Layout { menu: true, ..Layout::default() });
        let mut group = c.benchmark_group("inprocess_menu");
        group.sample_size(30).measurement_time(Duration::from_secs(3));
        for (name, frame_attribute) in [("axframe", true), ("position_and_size", false)] {
            let backend = AxBackend::with_config(AxConfig { frame_attribute, ..Default::default() });
            let count = backend.tree(&app(false)).expect("own tree").root.count();
            group.bench_function(format!("snapshot_{count}_elements_{name}"), |b| {
                b.iter(|| backend.tree(&app(false)).unwrap().root.children.len());
            });
        }
        let backend = AxBackend::with_config(AxConfig { actions: ActionMode::None, ..Default::default() });
        group.bench_function("snapshot_no_actions", |b| {
            b.iter(|| backend.tree(&app(false)).unwrap().root.children.len());
        });
        let backend = AxBackend::new();
        group.bench_function("snapshot_visible_only_closed_menus_pruned", |b| {
            b.iter(|| backend.tree(&app(true)).unwrap().root.children.len());
        });
        let tree = backend.tree(&app(false)).unwrap();
        let item = tree.root.find(|e| e.role == "AXMenuItem").and_then(|e| e.id.clone()).expect("menu item");
        group.bench_function("element_by_id", |b| b.iter(|| backend.element(&item).unwrap().enabled));
        let handle_only = cu_ax::id::encode(me(), cu_ax::id::handle_of(item.as_str()), None);
        group.bench_function("locate_by_climbing_parents", |b| {
            b.iter(|| {
                backend.forget_elements();
                // Re-register the element without its path, then find the path again.
                let known = backend.tree(&TreeOptions { max_depth: Some(0), ..app(false) }).unwrap();
                (known.pid, backend.locate(&handle_only).is_ok())
            });
        });
        group.bench_function("tree_delta_unchanged", |b| {
            b.iter(|| backend.tree_delta(&app(false)).unwrap().diff.map(|d| d.unchanged));
        });

        // The observer-driven cache. Unchanged: a reference-count bump. After the application
        // announces that one menu changed: that menu's subtree is re-read, not the tree.
        let cached = AxBackend::with_config(AxConfig {
            cache_max_age: Some(Duration::from_secs(3600)),
            ..Default::default()
        });
        // AppKit goes on adding system items to the Edit menu for a moment after launch,
        // without posting anything; start from the settled tree.
        let fresh = AxBackend::new();
        let mut size = 0;
        for _ in 0..20 {
            super::support::pump(0.15);
            let now = fresh.tree(&app(false)).unwrap().root.count();
            if now == size {
                break;
            }
            size = now;
        }
        cached.tree_shared(&app(false)).unwrap();
        super::support::pump(0.2);
        cached.tree_shared(&app(false)).unwrap();
        group.bench_function(format!("settled_{size}_elements_cached_unchanged"), |b| {
            b.iter(|| cached.tree_shared(&app(false)).unwrap().pid);
        });
        group.bench_function(format!("settled_{size}_elements_walked"), |b| {
            b.iter(|| fresh.tree(&app(false)).unwrap().pid);
        });
        let (mut patched, mut other) = (0u64, 0u64);
        group.bench_function(format!("settled_{size}_elements_cached_after_one_menu_changed"), |b| {
            b.iter_custom(|iterations| {
                let mut total = Duration::ZERO;
                for _ in 0..iterations {
                    let before = cached.change_count(me()).unwrap_or(0);
                    fixture.post_notification(Some("Edit"), "AXLayoutChanged");
                    for _ in 0..500 {
                        if cached.change_count(me()).unwrap_or(0) != before {
                            break;
                        }
                        super::support::pump(0.0005);
                    }
                    // Only the snapshot is timed, not the notification's delivery.
                    let started = Instant::now();
                    let (_, stats) = cached.tree_with_stats(&app(false)).unwrap();
                    total += started.elapsed();
                    match stats.source {
                        SnapshotSource::Patched => patched += 1,
                        _ => other += 1,
                    }
                }
                total
            });
        });
        eprintln!("inprocess_menu/…cached_after_one_menu_changed: {patched} snapshots patched, {other} not");
        group.finish();
        drop(fixture);
    }

    pub fn inprocess(c: &mut Criterion) {
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return eprintln!("inprocess benches skipped: not on the main thread");
        };
        menus(c, mtm);
        let fixture = Fixture::build(mtm, LABELS);
        if !window_is_exposed() {
            return eprintln!(
                "inprocess window benches skipped: AppKit does not expose the fixture window \
                 (screen locked or displays asleep?)"
            );
        }
        let everything = app(false);
        let visible = app(true);

        let mut group = c.benchmark_group("inprocess");
        group.sample_size(20).measurement_time(Duration::from_secs(4));
        for (name, actions) in [("actions_all", ActionMode::All), ("actions_none", ActionMode::None)] {
            let backend = AxBackend::with_config(AxConfig { actions, ..Default::default() });
            let count = backend.tree(&everything).expect("own tree").root.count();
            group.bench_function(format!("snapshot_{count}_elements_{name}"), |b| {
                b.iter(|| backend.tree(&everything).unwrap().root.children.len());
            });
        }
        // The first pass's way of asking for frames, for comparison.
        let legacy = AxBackend::with_config(AxConfig { frame_attribute: false, ..Default::default() });
        group.bench_function("snapshot_actions_all_position_and_size", |b| {
            b.iter(|| legacy.tree(&everything).unwrap().root.children.len());
        });
        let tailored =
            AxBackend::with_config(AxConfig { attributes: AttributeProfile::Tailored, ..Default::default() });
        tailored.tree(&everything).unwrap(); // learn the roles
        group.bench_function("snapshot_actions_all_tailored_attributes", |b| {
            b.iter(|| tailored.tree(&everything).unwrap().root.children.len());
        });
        let backend = AxBackend::new();
        group.bench_function("snapshot_visible_only", |b| {
            b.iter(|| backend.tree(&visible).unwrap().root.children.len());
        });
        group.bench_function("snapshot_first_100_elements", |b| {
            let capped = TreeOptions { max_nodes: Some(100), ..everything };
            b.iter(|| backend.tree(&capped).unwrap().root.children.len());
        });
        let window = TreeOptions {
            target: TreeTarget::Window(cu_core::WindowId(fixture.window_number)),
            max_depth: Some(0),
            ..everything
        };
        assert_eq!(backend.tree(&window).expect("window target").root.title.as_deref(), Some(TITLE));
        group.bench_function("resolve_window_target", |b| b.iter(|| backend.tree(&window).unwrap().pid));
        let sample = backend.tree(&everything).unwrap();
        let button = sample.root.find(|e| e.role == "AXButton").and_then(|e| e.id.clone()).expect("button");
        group.bench_function("element_by_id", |b| b.iter(|| backend.element(&button).unwrap().enabled));

        let cached = AxBackend::with_config(AxConfig {
            cache_max_age: Some(Duration::from_secs(3600)),
            ..Default::default()
        });
        cached.tree_shared(&everything).unwrap();
        super::support::pump(0.2);
        cached.tree_shared(&everything).unwrap();
        group.bench_function("snapshot_cached_unchanged_shared", |b| {
            b.iter(|| cached.tree_shared(&everything).unwrap().pid);
        });
        group.bench_function("snapshot_cached_unchanged_cloned", |b| {
            b.iter(|| cached.tree(&everything).unwrap().pid);
        });
        // One value changes between snapshots: the cache re-reads that element instead of
        // walking all 1500. Only the snapshot is timed, not the edit or its notification.
        let mut patched = 0u64;
        let mut walked = 0u64;
        group.bench_function("snapshot_cached_after_one_value_change", |b| {
            b.iter_custom(|iterations| {
                let mut total = Duration::ZERO;
                for i in 0..iterations {
                    let before = cached.change_count(me()).unwrap_or(0);
                    fixture.field.setStringValue(&NSString::from_str(&format!("edit {i}")));
                    for _ in 0..200 {
                        if cached.change_count(me()).unwrap_or(0) != before {
                            break;
                        }
                        super::support::pump(0.001);
                    }
                    let started = Instant::now();
                    let (_, stats) = cached.tree_with_stats(&everything).unwrap();
                    total += started.elapsed();
                    match stats.source {
                        SnapshotSource::Patched => patched += 1,
                        _ => walked += 1,
                    }
                }
                total
            });
        });
        eprintln!(
            "inprocess/snapshot_cached_after_one_value_change: {patched} patched, {walked} walked or cached"
        );
        group.finish();
        drop(fixture);

        // The rich fixture: a 100 000-row table, 460 labels in nested scroll views, a menu.
        let rich = Fixture::build_with(
            mtm,
            Layout { labels: 60, table_rows: 100_000, scrolled_labels: 400, menu: true },
        );
        let mut group = c.benchmark_group("inprocess_rich");
        group.sample_size(20).measurement_time(Duration::from_secs(4));
        for (name, phases, attributes) in [
            ("single_pass", Phases::Single, AttributeProfile::Full),
            ("auto_two_phase", Phases::Auto, AttributeProfile::Full),
            ("always_two_phase", Phases::Two, AttributeProfile::Full),
            ("auto_two_phase_tailored", Phases::Auto, AttributeProfile::Tailored),
        ] {
            let backend = AxBackend::with_config(AxConfig { phases, attributes, ..Default::default() });
            let (tree, stats) = backend.tree_with_stats(&visible).expect("visible tree");
            eprintln!(
                "inprocess_rich/visible_only_{name}: {} elements, {} reads ({} structure-only), {} culled",
                tree.root.count(),
                stats.walk.fetches + stats.walk.detail_fetches,
                stats.walk.structure_fetches,
                stats.walk.culled
            );
            group.bench_function(format!("visible_only_{name}"), |b| {
                b.iter(|| backend.tree(&visible).unwrap().root.children.len());
            });
        }
        let capped = AxBackend::with_config(AxConfig { max_children: 200, ..Default::default() });
        group.bench_function("everything_max_children_200", |b| {
            b.iter(|| capped.tree(&everything).unwrap().root.children.len());
        });
        let deadline = TreeOptions { timeout_ms: 5, ..visible };
        group.bench_function("visible_only_5ms_deadline_prioritised", |b| {
            b.iter(|| backend.tree(&deadline).unwrap().root.children.len());
        });
        group.finish();
        drop(rich);
    }

    fn finder_pid() -> Option<Pid> {
        let out = std::process::Command::new("pgrep").args(["-x", "Finder"]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).lines().next()?.trim().parse().ok()
    }

    pub fn live(c: &mut Criterion) {
        let backend = AxBackend::new();
        if !backend.is_trusted() {
            return eprintln!("live benches skipped: Accessibility permission not granted to this process");
        }
        let mut group = c.benchmark_group("live");
        group.sample_size(20).measurement_time(Duration::from_secs(5));
        let mut targets = vec![("frontmost", TreeTarget::FocusedApp)];
        if let Some(pid) = finder_pid() {
            targets.push(("finder", TreeTarget::App(pid)));
        }
        for (name, target) in targets {
            for (mode, visible_only) in [("visible", true), ("everything", false)] {
                let options = TreeOptions { target, visible_only, ..Default::default() };
                let Ok(tree) = backend.tree(&options) else { continue };
                eprintln!("live/{name}_{mode}: {} ({} elements)", tree.app_name, tree.root.count());
                group.bench_function(format!("{name}_{mode}"), |b| {
                    b.iter(|| backend.tree(&options).map(|t| t.pid).unwrap_or_default());
                });
            }
            let serial = AxBackend::with_config(AxConfig { threads: 1, ..Default::default() });
            let no_actions =
                AxBackend::with_config(AxConfig { actions: ActionMode::None, ..Default::default() });
            let options = TreeOptions { target, visible_only: false, ..Default::default() };
            group.bench_function(format!("{name}_everything_1_thread"), |b| {
                b.iter(|| serial.tree(&options).map(|t| t.pid).unwrap_or_default());
            });
            group.bench_function(format!("{name}_everything_no_actions"), |b| {
                b.iter(|| no_actions.tree(&options).map(|t| t.pid).unwrap_or_default());
            });
        }
        group.finish();
    }
}

fn uia_mapping(c: &mut Criterion) {
    use cu_ax::uia::{self, control, Context, Monitor, Patterns, UiaProps};
    use cu_core::Rect;
    let monitors = [
        Monitor { physical: Rect::new(0.0, 0.0, 2880.0, 1620.0), scale: 1.5 },
        Monitor { physical: Rect::new(2880.0, 0.0, 1920.0, 1080.0), scale: 1.0 },
    ];
    let kinds = [
        (control::BUTTON, Patterns::INVOKE),
        (control::TEXT, Patterns::default()),
        (control::EDIT, Patterns::VALUE),
        (control::CHECK_BOX, Patterns::TOGGLE),
        (control::LIST_ITEM, Patterns::SELECTION_ITEM.with(Patterns::SCROLL_ITEM)),
        (control::PANE, Patterns::default()),
    ];
    let props: Vec<UiaProps> = (0..1000)
        .map(|i| {
            let (control_type, patterns) = kinds[i % kinds.len()];
            UiaProps {
                control_type,
                name: format!("element {i}"),
                automation_id: format!("id{i}"),
                bounds: Some(Rect::new((i % 40) as f64 * 70.0, (i / 40) as f64 * 60.0, 64.0, 24.0)),
                enabled: true,
                value: patterns.contains(Patterns::VALUE).then(|| "text".to_owned()),
                toggle_state: patterns.contains(Patterns::TOGGLE).then_some(1),
                selected: patterns.contains(Patterns::SELECTION_ITEM).then_some(false),
                patterns,
                ..Default::default()
            }
        })
        .collect();
    c.bench_function("uia_mapping/1000_elements", |b| {
        b.iter(|| {
            props
                .iter()
                .map(|p| p.to_element(Context::Normal, |r| uia::to_logical_rect(&monitors, r), true, None))
                .filter(|e| e.frame.is_some())
                .count()
        })
    });
}

fn main() {
    let mut criterion = Criterion::default().configure_from_args();
    walker(&mut criterion);
    uia_mapping(&mut criterion);
    #[cfg(target_os = "macos")]
    {
        mac::inprocess(&mut criterion);
        mac::live(&mut criterion);
    }
    criterion.final_summary();
}
