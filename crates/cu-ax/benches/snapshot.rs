//! Snapshot benchmarks.
//!
//! * `walker/*` — the walk machinery alone (queueing, limits, tree assembly) on a synthetic
//!   tree with a free source, i.e. this crate's fixed overhead per element.
//! * `inprocess/*` — the real AXUIElement path against an AppKit window owned by this process.
//!   There is no IPC here (requests about one's own process are answered in-process), so this
//!   is AppKit's cost of producing the attributes plus this crate's decoding; it needs no
//!   permission.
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
    use std::time::Duration;

    use criterion::Criterion;
    use cu_ax::{ActionMode, AxBackend, AxConfig};
    use cu_core::{Accessibility, Pid, TreeOptions, TreeTarget};

    const LABELS: usize = 1500;

    pub fn inprocess(c: &mut Criterion) {
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return eprintln!("inprocess benches skipped: not on the main thread");
        };
        let fixture = super::support::Fixture::build(mtm, LABELS);
        let me = std::process::id() as Pid;
        let everything =
            TreeOptions { target: TreeTarget::App(me), visible_only: false, ..Default::default() };
        let visible = TreeOptions { target: TreeTarget::App(me), ..Default::default() };

        let mut group = c.benchmark_group("inprocess");
        group.sample_size(20).measurement_time(Duration::from_secs(4));
        for (name, actions) in [("actions_all", ActionMode::All), ("actions_none", ActionMode::None)] {
            let backend = AxBackend::with_config(AxConfig { actions, ..Default::default() });
            let count = backend.tree(&everything).expect("own tree").root.count();
            group.bench_function(format!("snapshot_{count}_elements_{name}"), |b| {
                b.iter(|| backend.tree(&everything).unwrap().root.children.len());
            });
        }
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
        assert_eq!(
            backend.tree(&window).expect("window target").root.title.as_deref(),
            Some(super::support::TITLE)
        );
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
        group.finish();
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

fn main() {
    let mut criterion = Criterion::default().configure_from_args();
    walker(&mut criterion);
    #[cfg(target_os = "macos")]
    {
        mac::inprocess(&mut criterion);
        mac::live(&mut criterion);
    }
    criterion.final_summary();
}
