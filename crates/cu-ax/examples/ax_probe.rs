//! Read-only measurements of the accessibility tree of a running application.
//!
//! ```text
//! cargo run --release -p cu-ax --example ax_probe -- [TARGET] [OPTIONS]
//!
//! TARGET   --frontmost (default) | --pid <pid> | --app <process name, as `pgrep -x` matches it>
//! OPTIONS  --iterations <n>   snapshots per configuration (default 5; the best time is shown)
//!          --compare          time every strategy: threads, AXFrame, phases, attribute sets, actions
//!          --attributes       per-attribute cost on a sample element of the commonest roles
//!          --watch <seconds>  count notifications for that long (use the app meanwhile), then
//!                             show what the cache re-read and how large the diff is
//!          --deadline <ms>    what a snapshot with that time limit keeps
//! ```
//!
//! Nothing here performs an action, writes a value, moves focus or changes an application's
//! accessibility mode, and nothing prompts for permission: without the Accessibility permission
//! it says so and exits.

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("ax_probe needs macOS");
}

#[cfg(target_os = "macos")]
fn main() {
    std::process::exit(probe::run());
}

#[cfg(target_os = "macos")]
mod probe {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use cu_ax::walk::Phases;
    use cu_ax::{id, ActionMode, AttributeProfile, AxBackend, AxConfig, ChangeMask, SnapshotStats, TreeDiff};
    use cu_core::{Accessibility, Element, Pid, Tree, TreeOptions, TreeTarget};

    struct Args {
        target: TreeTarget,
        iterations: usize,
        compare: bool,
        attributes: bool,
        watch: Option<u64>,
        deadline: Option<u32>,
    }

    fn pid_of(name: &str) -> Option<Pid> {
        let out = std::process::Command::new("pgrep").args(["-x", name]).output().ok()?;
        String::from_utf8_lossy(&out.stdout).lines().next()?.trim().parse().ok()
    }

    fn parse() -> Result<Args, String> {
        let mut args = Args {
            target: TreeTarget::FocusedApp,
            iterations: 5,
            compare: false,
            attributes: false,
            watch: None,
            deadline: None,
        };
        let mut it = std::env::args().skip(1);
        let number = |it: &mut dyn Iterator<Item = String>, flag: &str| {
            it.next().and_then(|v| v.parse::<u64>().ok()).ok_or(format!("{flag} needs a number"))
        };
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--frontmost" => args.target = TreeTarget::FocusedApp,
                "--pid" => args.target = TreeTarget::App(number(&mut it, "--pid")? as Pid),
                "--app" => {
                    let name = it.next().ok_or("--app needs a process name")?;
                    let pid = pid_of(&name).ok_or(format!("no process named {name:?} (pgrep -x)"))?;
                    args.target = TreeTarget::App(pid);
                }
                "--iterations" => args.iterations = number(&mut it, "--iterations")?.max(1) as usize,
                "--compare" => args.compare = true,
                "--attributes" => args.attributes = true,
                "--watch" => args.watch = Some(number(&mut it, "--watch")?),
                "--deadline" => args.deadline = Some(number(&mut it, "--deadline")? as u32),
                other => {
                    return Err(format!("unknown argument {other:?}; see the top of examples/ax_probe.rs"))
                }
            }
        }
        Ok(args)
    }

    fn measure(
        backend: &AxBackend,
        options: &TreeOptions,
        iterations: usize,
    ) -> Option<(Duration, std::sync::Arc<Tree>, SnapshotStats)> {
        let mut best: Option<(Duration, std::sync::Arc<Tree>, SnapshotStats)> = None;
        for _ in 0..iterations {
            let started = Instant::now();
            match backend.tree_with_stats(options) {
                Ok((tree, stats)) => {
                    let took = started.elapsed();
                    if best.as_ref().is_none_or(|(b, _, _)| took < *b) {
                        best = Some((took, tree, stats));
                    }
                }
                Err(e) => {
                    println!("    error: {e}");
                    return None;
                }
            }
        }
        best
    }

    fn line(name: &str, backend: &AxBackend, options: &TreeOptions, iterations: usize) {
        let Some((took, tree, stats)) = measure(backend, options, iterations) else { return };
        let reads = stats.walk.fetches + stats.walk.detail_fetches;
        println!(
            "  {name:<44} {:>9.2} ms  {:>6} elements  {:>6} reads ({} structure-only, {} culled)  {:>6.1} us/read in the app  {} thread(s){}",
            took.as_secs_f64() * 1e3,
            tree.root.count(),
            reads,
            stats.walk.structure_fetches,
            stats.walk.culled,
            stats.walk.mean_fetch().map_or(0.0, |d| d.as_secs_f64() * 1e6),
            stats.walk.threads,
            if tree.truncated { "  TRUNCATED" } else { "" },
        );
    }

    fn histogram(root: &Element) -> Vec<(String, usize)> {
        let mut roles: HashMap<&str, usize> = HashMap::new();
        for (e, _) in root.iter() {
            *roles.entry(e.role.as_str()).or_default() += 1;
        }
        let mut roles: Vec<(String, usize)> = roles.into_iter().map(|(r, n)| (r.to_owned(), n)).collect();
        roles.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        roles
    }

    pub fn run() -> i32 {
        let args = match parse() {
            Ok(args) => args,
            Err(message) => {
                eprintln!("{message}");
                return 2;
            }
        };
        let backend = AxBackend::new();
        if !backend.is_trusted() {
            eprintln!(
                "This process does not have the Accessibility permission, so it cannot read other applications.\n\
                 Grant it to the terminal you run this from: System Settings > Privacy & Security > Accessibility.\n\
                 (Nothing was read and no permission prompt was triggered.)"
            );
            return 2;
        }
        let visible = TreeOptions { target: args.target, ..Default::default() };
        let everything = TreeOptions { visible_only: false, ..visible };
        let n = args.iterations;

        let Some((took, tree, stats)) = measure(&backend, &visible, 1) else { return 1 };
        let pid = tree.pid;
        println!(
            "{} (pid {pid}): first visible-only snapshot {took:?}, {} elements, depth {}",
            tree.app_name,
            tree.root.count(),
            tree.root.iter().map(|(_, d)| d).max().unwrap_or(0)
        );
        println!("  walk: {:?}", stats.walk);
        let roles = histogram(&tree.root);
        let top: Vec<String> = roles.iter().take(12).map(|(r, n)| format!("{r} {n}")).collect();
        println!("  roles: {}", top.join(", "));
        let with_path = tree
            .root
            .iter()
            .filter(|(e, _)| e.id.as_ref().is_some_and(|i| id::path_of(i.as_str()).is_some()))
            .count();
        println!("  ids with a path: {with_path} of {}", tree.root.count());
        for (e, _) in tree.root.iter().filter(|(e, _)| {
            matches!(e.role.as_str(), "AXTable" | "AXOutline" | "AXList" | "AXBrowser" | "AXWebArea")
        }) {
            if let Some(count) = e.id.as_ref().and_then(|i| backend.child_count(i).ok()) {
                println!(
                    "  {} {:?}: reports {count} children, snapshot holds {}",
                    e.role,
                    e.label().unwrap_or(""),
                    e.children.len()
                );
            }
        }

        println!("\nDefault configuration:");
        let target = TreeTarget::App(pid);
        let visible = TreeOptions { target, ..visible };
        let everything = TreeOptions { target, ..everything };
        line("visible only", &backend, &visible, n);
        line("everything", &backend, &everything, n);

        if args.compare {
            // Best-of-n would otherwise let every row after the first read reuse remembered
            // action names; the strategy rows compare what a walk costs when it asks for them.
            let config = |change: &dyn Fn(&mut AxConfig)| {
                let mut config = AxConfig { action_max_age: None, ..AxConfig::default() };
                change(&mut config);
                AxBackend::with_config(config)
            };
            println!("\nThreads (everything):");
            for threads in [1usize, 2, 4, 8] {
                line(
                    &format!("{threads} thread(s), fixed"),
                    &config(&|c| c.threads = threads),
                    &everything,
                    n,
                );
            }
            line("adaptive (default)", &config(&|_| {}), &everything, n + 1);
            println!("\nGeometry (everything):");
            line("AXFrame (default)", &config(&|_| {}), &everything, n);
            line("AXPosition + AXSize", &config(&|c| c.frame_attribute = false), &everything, n);
            println!("\nPhases (visible only):");
            for (name, phases) in [
                ("single pass", Phases::Single),
                ("auto (default)", Phases::Auto),
                ("always two-phase", Phases::Two),
            ] {
                line(name, &config(&|c| c.phases = phases), &visible, n);
            }
            println!("\nAttribute sets (first snapshot learns the roles):");
            let tailored = config(&|c| c.attributes = AttributeProfile::Tailored);
            let _ = tailored.tree(&everything);
            line("full (default), everything", &config(&|_| {}), &everything, n);
            line("tailored, everything", &tailored, &everything, n);
            line("tailored, visible only", &tailored, &visible, n);
            println!("\nActions (everything):");
            for (name, actions) in [
                ("all, asked every time", ActionMode::All),
                ("interactive roles only", ActionMode::Interactive),
                ("none", ActionMode::None),
            ] {
                line(name, &config(&|c| c.actions = actions), &everything, n);
            }
            let remembering = AxBackend::new();
            let _ = remembering.tree(&everything);
            line("all, remembered for 10 s (default)", &remembering, &everything, n);
            println!("\nMenus:");
            line("visible only, closed menus included", &config(&|c| c.closed_menus = true), &visible, n);
            line("visible only, with status items", &config(&|c| c.menu_extras = true), &visible, n);
        }

        if args.attributes {
            const ATTRIBUTES: [&str; 14] = [
                "AXRole",
                "AXSubrole",
                "AXTitle",
                "AXValue",
                "AXDescription",
                "AXIdentifier",
                "AXPosition",
                "AXSize",
                "AXFrame",
                "AXEnabled",
                "AXFocused",
                "AXSelected",
                "AXChildren",
                "AXParent",
            ];
            println!("\nCost of one attribute read, in microseconds ((-) = the element does not have it):");
            for (role, _) in roles.iter().take(6) {
                let Some(sample) = tree.root.find(|e| &e.role == role).and_then(|e| e.id.clone()) else {
                    continue;
                };
                match backend.profile_attributes(&sample, &ATTRIBUTES, 20) {
                    Ok(costs) => {
                        let cells: Vec<String> = costs
                            .iter()
                            .map(|c| {
                                format!(
                                    "{}{}={:.0}",
                                    &c.attribute[2..],
                                    if c.supported { "" } else { "(-)" },
                                    c.mean.as_secs_f64() * 1e6
                                )
                            })
                            .collect();
                        println!("  {role}: {}", cells.join(" "));
                        let us = |a: &[&str]| {
                            backend.profile_batch(&sample, a, 20).map_or(f64::NAN, |d| d.as_secs_f64() * 1e6)
                        };
                        println!(
                            "    batched: all = {:.0}, role+frame+children = {:.0}, role+position+size+children = {:.0}, role only = {:.0}",
                            us(&["AXRole", "AXSubrole", "AXTitle", "AXValue", "AXDescription", "AXIdentifier", "AXFrame", "AXEnabled", "AXFocused", "AXSelected", "AXChildren"]),
                            us(&["AXRole", "AXFrame", "AXChildren"]),
                            us(&["AXRole", "AXPosition", "AXSize", "AXChildren"]),
                            us(&["AXRole"]),
                        );
                    }
                    Err(e) => println!("  {role}: {e}"),
                }
            }
        }

        if let Some(ms) = args.deadline {
            println!("\nWith a {ms} ms time limit (visible only):");
            let focused = backend.focused_element().ok().and_then(|e| e.id);
            for (name, prioritise) in [("prioritised (default)", true), ("breadth-first", false)] {
                let b = AxBackend::with_config(AxConfig { prioritise, ..Default::default() });
                let _ = b.tree(&visible); // learn the latency, so the timed walk starts at full width
                match b.tree(&TreeOptions { timeout_ms: ms, ..visible }) {
                    Ok(t) => {
                        let has_focus = focused.as_ref().is_some_and(|f| {
                            t.root
                                .find(|e| {
                                    e.id.as_ref()
                                        .is_some_and(|i| id::identity(i.as_str()) == id::identity(f.as_str()))
                                })
                                .is_some()
                        });
                        println!("  {name:<24} kept {} elements, truncated={}, contains the focused element: {has_focus}", t.root.count(), t.truncated);
                    }
                    Err(e) => println!("  {name}: {e}"),
                }
            }
        }

        if let Some(seconds) = args.watch {
            println!("\nCache and notifications:");
            let cached = AxBackend::with_config(AxConfig {
                cache_max_age: Some(Duration::from_secs(600)),
                ..Default::default()
            });
            let subscription = match cached.watch(pid, ChangeMask::ALL) {
                Ok(s) => s,
                Err(e) => {
                    println!("  cannot observe this application: {e}");
                    return 0;
                }
            };
            let first = cached.tree_delta(&visible);
            if let Err(e) = &first {
                println!("  {e}");
                return 1;
            }
            line("unchanged (cache hit expected)", &cached, &visible, n);
            println!("  watching for {seconds} s: use the application now (type, scroll, open a menu, move a window)");
            let until = Instant::now() + Duration::from_secs(seconds);
            let mut kinds: HashMap<&'static str, usize> = HashMap::new();
            while let Some(left) = until.checked_duration_since(Instant::now()) {
                if let Some(event) = subscription.wait(left.min(Duration::from_millis(250))) {
                    *kinds.entry(event.notification).or_default() += 1;
                }
            }
            let mut kinds: Vec<_> = kinds.into_iter().collect();
            kinds.sort_by_key(|kind| std::cmp::Reverse(kind.1));
            println!("  notifications: {kinds:?} ({} lost)", subscription.lost());
            match cached.tree_delta(&visible) {
                Ok(delta) => {
                    let diff: TreeDiff = delta.diff.unwrap_or_default();
                    println!(
                        "  next snapshot: {:?} in {:?} ({} subtree(s), {} node(s), {} reads); diff carries {} of {} elements ({} removed, {} added, {} changed)",
                        delta.stats.source,
                        delta.stats.elapsed,
                        delta.stats.subtrees,
                        delta.stats.nodes,
                        delta.stats.walk.fetches + delta.stats.walk.detail_fetches,
                        diff.elements(),
                        delta.tree.root.count(),
                        diff.removed.len(),
                        diff.added.len(),
                        diff.changed.len(),
                    );
                    // The patched snapshot must be what a fresh walk returns.
                    let fresh = AxBackend::new().tree(&visible);
                    if let Ok(fresh) = fresh {
                        let shape = |t: &Tree| {
                            t.root
                                .iter()
                                .map(|(e, d)| (d, e.role.clone(), e.title.clone(), e.value.clone(), e.frame))
                                .collect::<Vec<_>>()
                        };
                        let same = shape(&fresh) == shape(&delta.tree);
                        println!(
                            "  equal to a fresh walk taken right after: {same}{}",
                            if same {
                                ""
                            } else {
                                "  <-- if the app was idle, this is a cache bug; please report the notifications above"
                            }
                        );
                    }
                }
                Err(e) => println!("  {e}"),
            }
        }
        0
    }
}
