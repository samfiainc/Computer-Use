//! The tree walker: breadth-first, optionally parallel, with depth / node / time limits and
//! visibility culling. Generic over a [`Source`] so all of that logic is testable without the OS.
//!
//! Reading one accessibility element is a synchronous IPC round trip to the target application,
//! so the walk is dominated by waiting. Several workers share one FIFO queue: while one waits on
//! a reply the others already have their requests in flight. FIFO order makes the walk
//! breadth-first, so a node limit keeps the top of every window rather than all of one.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cu_core::{Element, Error, Rect, Result};

use crate::cull;
use crate::id;

/// One element as read from the source, before the walker decides whether to keep it.
pub struct Fetched<H> {
    /// The element with `id`, `actions` and `children` left empty.
    pub element: Element,
    /// Children to descend into, in display order.
    pub children: Vec<Child<H>>,
    /// The source knows this element is not on screen (for example a minimised window).
    pub hidden: bool,
}

/// A child handle plus its position in the parent's full child list (`None` when unknown),
/// which is what path-based ids are built from.
pub struct Child<H> {
    pub handle: H,
    pub index: Option<u32>,
}

/// Where elements come from. Implementations must be callable from several threads at once.
pub trait Source: Sync {
    type Handle: Send;

    /// Read one element. `remaining` is the time left before the walk's deadline, if any.
    fn fetch(&self, handle: &Self::Handle, remaining: Option<Duration>) -> Result<Fetched<Self::Handle>>;

    /// Called once for every element that made it into the tree, to fill in what is only worth
    /// computing for kept elements (its id, its actions). `path` is the id path suffix.
    fn finish(&self, handle: &Self::Handle, element: &mut Element, path: Option<&str>);
}

/// Limits and culling inputs for one walk.
#[derive(Debug, Clone, Default)]
pub struct WalkParams {
    /// Elements deeper than this (root = 0) are not read.
    pub max_depth: Option<u32>,
    /// Upper bound on elements in the result (at least the root is always returned).
    pub max_nodes: Option<u32>,
    pub deadline: Option<Instant>,
    pub visible_only: bool,
    /// Display bounds used for culling when `visible_only`.
    pub screens: Vec<Rect>,
    /// Worker threads including the caller; 0 or 1 walks on the calling thread only.
    pub threads: usize,
    /// Id path suffix of the root (`None` when unknown, which disables path ids below it).
    pub root_path: Option<String>,
    /// A fetch failing with `Error::Timeout` after at least this long means the application has
    /// stopped answering, and the walk gives up instead of waiting once per remaining element.
    pub hang_threshold: Option<Duration>,
}

/// The result of a walk.
#[derive(Debug)]
pub struct Walked {
    pub root: Element,
    /// A depth, node or time limit cut the walk short.
    pub truncated: bool,
    /// The deadline passed or the application stopped responding (implies `truncated`).
    pub timed_out: bool,
    /// Elements in `root`'s subtree, including it.
    pub nodes: usize,
}

const NO_PARENT: u32 = u32::MAX;
/// Helper threads are only started once this many elements are waiting, so small trees never
/// pay for thread creation.
const SPAWN_THRESHOLD: usize = 6;

struct Task<H> {
    handle: H,
    parent: u32,
    order: u32,
    depth: u32,
    clip: Option<Rect>,
    path: Option<String>,
}

struct Done {
    index: u32,
    parent: u32,
    order: u32,
    element: Element,
}

struct Queue<H> {
    tasks: VecDeque<Task<H>>,
    /// Tasks queued or being processed; the walk is over when this reaches zero.
    pending: usize,
}

struct Shared<'a, S: Source> {
    source: &'a S,
    params: &'a WalkParams,
    max_nodes: u32,
    queue: Mutex<Queue<S::Handle>>,
    wake: Condvar,
    accepted: AtomicU32,
    truncated: AtomicBool,
    timed_out: AtomicBool,
    abort: AtomicBool,
    fatal: Mutex<Option<Error>>,
}

impl<S: Source> Shared<'_, S> {
    fn lock(&self) -> MutexGuard<'_, Queue<S::Handle>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fail(&self, error: Error) {
        let mut slot = self.fatal.lock().unwrap_or_else(PoisonError::into_inner);
        slot.get_or_insert(error);
        self.abort.store(true, Ordering::Relaxed);
    }

    fn give_up(&self) {
        self.truncated.store(true, Ordering::Relaxed);
        self.timed_out.store(true, Ordering::Relaxed);
    }

    /// Read one element and return the tasks for its children.
    fn process(&self, task: Task<S::Handle>, done: &mut Vec<Done>) -> Vec<Task<S::Handle>> {
        let is_root = task.parent == NO_PARENT;
        if self.abort.load(Ordering::Relaxed) {
            return Vec::new();
        }
        if !is_root && self.accepted.load(Ordering::Relaxed) >= self.max_nodes {
            self.truncated.store(true, Ordering::Relaxed);
            return Vec::new();
        }
        let mut remaining = None;
        if let Some(deadline) = self.params.deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() && !is_root {
                self.give_up();
                return Vec::new();
            }
            remaining = Some(left);
        }

        let started = Instant::now();
        let fetched = match self.source.fetch(&task.handle, remaining) {
            Ok(f) => f,
            Err(e) if is_root => {
                self.fail(e);
                return Vec::new();
            }
            Err(e @ Error::PermissionDenied(_)) => {
                self.fail(e);
                return Vec::new();
            }
            Err(Error::Timeout(..)) => {
                // The element did not answer. If that took the whole messaging timeout the
                // application is hung and every further read would wait just as long.
                self.give_up();
                if self.params.hang_threshold.is_some_and(|t| started.elapsed() >= t) {
                    self.abort.store(true, Ordering::Relaxed);
                }
                return Vec::new();
            }
            // The element went away (or misbehaved) mid-walk: leave it out.
            Err(_) => return Vec::new(),
        };
        let Fetched { mut element, children, hidden } = fetched;

        let visible_only = self.params.visible_only;
        if visible_only
            && !is_root
            && (hidden || !cull::is_visible(element.frame.as_ref(), task.clip.as_ref(), &self.params.screens))
        {
            return Vec::new();
        }

        let max = self.max_nodes;
        let Ok(index) =
            self.accepted.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < max).then_some(n + 1))
        else {
            self.truncated.store(true, Ordering::Relaxed);
            return Vec::new();
        };

        self.source.finish(&task.handle, &mut element, task.path.as_deref());

        let mut tasks = Vec::new();
        if !children.is_empty() {
            if self.params.max_depth.is_some_and(|d| task.depth >= d) {
                self.truncated.store(true, Ordering::Relaxed);
            } else {
                let clip = if visible_only {
                    cull::child_clip(&element.role, element.frame.as_ref(), task.clip)
                } else {
                    None
                };
                tasks.reserve_exact(children.len());
                for (order, child) in children.into_iter().enumerate() {
                    let path = match (&task.path, child.index) {
                        (Some(p), Some(i)) => Some(id::push_index(p, i)),
                        _ => None,
                    };
                    tasks.push(Task {
                        handle: child.handle,
                        parent: index,
                        order: order as u32,
                        depth: task.depth + 1,
                        clip,
                        path,
                    });
                }
            }
        }
        done.push(Done { index, parent: task.parent, order: task.order, element });
        tasks
    }

    /// Process tasks until the walk is finished (returns `true`), or — when `until_backlog` is
    /// set — until that many tasks are waiting (returns `false` without finishing).
    fn work(&self, done: &mut Vec<Done>, until_backlog: Option<usize>) -> bool {
        let mut queue = self.lock();
        loop {
            if until_backlog.is_some_and(|n| queue.tasks.len() >= n) {
                return false;
            }
            let task = loop {
                if let Some(task) = queue.tasks.pop_front() {
                    break task;
                }
                if queue.pending == 0 {
                    return true;
                }
                queue = self.wake.wait(queue).unwrap_or_else(PoisonError::into_inner);
            };
            drop(queue);
            let children = self.process(task, done);
            queue = self.lock();
            let added = children.len();
            queue.tasks.extend(children);
            queue.pending = queue.pending + added - 1;
            if queue.pending == 0 || added > 1 {
                self.wake.notify_all();
            }
        }
    }
}

/// Walk the tree under `root`.
///
/// Fails only if the root itself cannot be read or the source reports a missing permission;
/// any other per-element failure just leaves that element out.
pub fn walk<S: Source>(source: &S, root: S::Handle, params: &WalkParams) -> Result<Walked> {
    let shared = Shared {
        source,
        params,
        max_nodes: params.max_nodes.unwrap_or(u32::MAX - 1).clamp(1, u32::MAX - 1),
        queue: Mutex::new(Queue { tasks: VecDeque::new(), pending: 1 }),
        wake: Condvar::new(),
        accepted: AtomicU32::new(0),
        truncated: AtomicBool::new(false),
        timed_out: AtomicBool::new(false),
        abort: AtomicBool::new(false),
        fatal: Mutex::new(None),
    };
    shared.lock().tasks.push_back(Task {
        handle: root,
        parent: NO_PARENT,
        order: 0,
        depth: 0,
        clip: None,
        path: params.root_path.clone(),
    });

    let mut done = Vec::new();
    let helpers = params.threads.saturating_sub(1);
    if helpers == 0 {
        shared.work(&mut done, None);
    } else if !shared.work(&mut done, Some(SPAWN_THRESHOLD)) {
        let shared = &shared;
        let mut batches: Vec<Vec<Done>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..helpers)
                .map(|_| {
                    scope.spawn(move || {
                        let mut local = Vec::new();
                        shared.work(&mut local, None);
                        local
                    })
                })
                .collect();
            shared.work(&mut done, None);
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        for batch in &mut batches {
            done.append(batch);
        }
    }

    if let Some(error) = shared.fatal.into_inner().unwrap_or_else(PoisonError::into_inner) {
        return Err(error);
    }
    let nodes = done.len();
    let root = assemble(done).ok_or_else(|| Error::other("accessibility walk produced no root element"))?;
    let timed_out = shared.timed_out.load(Ordering::Relaxed);
    Ok(Walked { root, truncated: shared.truncated.load(Ordering::Relaxed) || timed_out, timed_out, nodes })
}

/// Rebuild the tree from flat records. Indices are dense and every parent's index is lower
/// than its children's, so one reverse pass attaches each finished subtree to its parent.
fn assemble(done: Vec<Done>) -> Option<Element> {
    let n = done.len();
    let mut slots: Vec<Option<Done>> = Vec::with_capacity(n);
    slots.resize_with(n, || None);
    for d in done {
        let i = d.index as usize;
        if i < n {
            slots[i] = Some(d);
        }
    }
    let mut pending: Vec<Vec<(u32, Element)>> = Vec::with_capacity(n);
    pending.resize_with(n, Vec::new);
    for i in (0..n).rev() {
        let Some(Done { parent, order, mut element, .. }) = slots[i].take() else { continue };
        let mut kids = std::mem::take(&mut pending[i]);
        if !kids.is_empty() {
            kids.sort_unstable_by_key(|(order, _)| *order);
            element.children = kids.into_iter().map(|(_, e)| e).collect();
        }
        if parent == NO_PARENT {
            return Some(element);
        }
        pending.get_mut(parent as usize)?.push((order, element));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::ElementId;
    use std::sync::atomic::AtomicUsize;

    /// A scripted tree. Handles are borrowed nodes.
    #[derive(Default)]
    struct Node {
        role: &'static str,
        title: String,
        frame: Option<Rect>,
        hidden: bool,
        fail: Option<fn() -> Error>,
        kids: Vec<Node>,
    }

    fn node(role: &'static str, title: impl Into<String>, kids: Vec<Node>) -> Node {
        Node { role, title: title.into(), kids, ..Default::default() }
    }

    fn framed(role: &'static str, title: &str, frame: Rect, kids: Vec<Node>) -> Node {
        Node { frame: Some(frame), ..node(role, title, kids) }
    }

    #[derive(Default)]
    struct Fake {
        fetches: AtomicUsize,
        delay: Option<Duration>,
    }

    impl Source for Fake {
        type Handle = &'static Node;

        fn fetch(&self, n: &&'static Node, _remaining: Option<Duration>) -> Result<Fetched<&'static Node>> {
            self.fetches.fetch_add(1, Ordering::Relaxed);
            if let Some(d) = self.delay {
                std::thread::sleep(d);
            }
            if let Some(fail) = n.fail {
                return Err(fail());
            }
            let mut element = Element::new(n.role);
            element.title = Some(n.title.clone());
            element.frame = n.frame;
            let children =
                n.kids.iter().enumerate().map(|(i, k)| Child { handle: k, index: Some(i as u32) }).collect();
            Ok(Fetched { element, children, hidden: n.hidden })
        }

        fn finish(&self, _: &&'static Node, element: &mut Element, path: Option<&str>) {
            element.id = path.map(|p| ElementId::new(format!("id{p}")));
        }
    }

    fn leak(n: Node) -> &'static Node {
        Box::leak(Box::new(n))
    }

    /// A tree with `fanout` children per node down to `depth` levels below the root.
    fn bushy(depth: u32, fanout: usize, name: String) -> Node {
        let kids = if depth == 0 {
            vec![]
        } else {
            (0..fanout).map(|i| bushy(depth - 1, fanout, format!("{name}.{i}"))).collect()
        };
        node("AXGroup", name, kids)
    }

    fn titles(e: &Element) -> Vec<String> {
        e.iter().map(|(e, _)| e.title.clone().unwrap_or_default()).collect()
    }

    fn params(threads: usize) -> WalkParams {
        WalkParams { threads, root_path: Some(String::new()), ..Default::default() }
    }

    fn expected_titles(n: &Node, out: &mut Vec<String>) {
        out.push(n.title.clone());
        n.kids.iter().for_each(|k| expected_titles(k, out));
    }

    #[test]
    fn full_walk_preserves_structure_and_order_at_any_thread_count() {
        let tree = leak(bushy(4, 4, "r".into()));
        let mut want = Vec::new();
        expected_titles(tree, &mut want);
        assert_eq!(want.len(), 341);
        for threads in [0, 1, 2, 4, 8] {
            let fake = Fake::default();
            let w = walk(&fake, tree, &params(threads)).unwrap();
            assert!(!w.truncated && !w.timed_out);
            assert_eq!(w.nodes, 341);
            assert_eq!(w.root.count(), 341);
            assert_eq!(titles(&w.root), want, "threads={threads}");
            assert_eq!(fake.fetches.load(Ordering::Relaxed), 341);
        }
    }

    #[test]
    fn ids_carry_the_child_index_path() {
        let tree = leak(bushy(2, 3, "r".into()));
        let w = walk(&Fake::default(), tree, &params(4)).unwrap();
        assert_eq!(w.root.id, Some(ElementId::new("id")));
        assert_eq!(w.root.children[2].id, Some(ElementId::new("id/2")));
        assert_eq!(w.root.children[1].children[0].id, Some(ElementId::new("id/1/0")));
        // Without a root path nothing below gets one either.
        let w = walk(&Fake::default(), tree, &WalkParams::default()).unwrap();
        assert!(w.root.iter().all(|(e, _)| e.id.is_none()));
    }

    #[test]
    fn max_depth_cuts_and_flags_truncation() {
        let tree = leak(bushy(3, 2, "r".into()));
        for threads in [1, 4] {
            let fake = Fake::default();
            let w = walk(&fake, tree, &WalkParams { max_depth: Some(1), ..params(threads) }).unwrap();
            assert!(w.truncated && !w.timed_out);
            assert_eq!(w.nodes, 3);
            assert!(w.root.children.iter().all(|c| c.children.is_empty()));
            assert_eq!(fake.fetches.load(Ordering::Relaxed), 3, "deeper elements are never read");

            let w =
                walk(&Fake::default(), tree, &WalkParams { max_depth: Some(0), ..params(threads) }).unwrap();
            assert!(w.truncated);
            assert_eq!(w.nodes, 1);

            // A limit at or below the real depth truncates nothing.
            let w =
                walk(&Fake::default(), tree, &WalkParams { max_depth: Some(3), ..params(threads) }).unwrap();
            assert!(!w.truncated);
            assert_eq!(w.nodes, 15);
        }
    }

    #[test]
    fn max_nodes_is_exact_and_breadth_first() {
        let tree = leak(bushy(3, 3, "r".into())); // 40 nodes
        let w = walk(&Fake::default(), tree, &WalkParams { max_nodes: Some(13), ..params(1) }).unwrap();
        assert!(w.truncated);
        assert_eq!(w.nodes, 13);
        // Single-threaded, the 13 are exactly the top three levels.
        assert_eq!(w.root.children.len(), 3);
        assert!(w.root.children.iter().all(|c| c.children.len() == 3));
        assert!(w.root.iter().all(|(_, depth)| depth <= 2));

        for threads in [2, 4, 8] {
            for max in [1, 2, 7, 39] {
                let w = walk(&Fake::default(), tree, &WalkParams { max_nodes: Some(max), ..params(threads) })
                    .unwrap();
                assert!(w.truncated);
                assert_eq!(w.nodes, max as usize);
                assert_eq!(w.root.count(), max as usize);
            }
            let w =
                walk(&Fake::default(), tree, &WalkParams { max_nodes: Some(40), ..params(threads) }).unwrap();
            assert!(!w.truncated);
            assert_eq!(w.nodes, 40);
        }
        // Zero still returns the root.
        let w = walk(&Fake::default(), tree, &WalkParams { max_nodes: Some(0), ..params(1) }).unwrap();
        assert_eq!(w.nodes, 1);
        assert!(w.truncated);
    }

    #[test]
    fn deadline_returns_a_partial_tree() {
        let tree = leak(bushy(4, 4, "r".into()));
        for threads in [1, 4] {
            let fake = Fake { delay: Some(Duration::from_millis(2)), ..Default::default() };
            let started = Instant::now();
            let p = WalkParams { deadline: Some(started + Duration::from_millis(30)), ..params(threads) };
            let w = walk(&fake, tree, &p).unwrap();
            assert!(w.truncated && w.timed_out);
            assert!(w.nodes >= 1 && w.nodes < 341, "nodes={}", w.nodes);
            assert!(started.elapsed() < Duration::from_millis(500));
        }
        // An already-expired deadline still yields the root.
        let p = WalkParams { deadline: Some(Instant::now()), ..params(1) };
        let w = walk(&Fake::default(), tree, &p).unwrap();
        assert_eq!(w.nodes, 1);
        assert!(w.timed_out);
    }

    #[test]
    fn culling_skips_offscreen_subtrees_without_reading_them() {
        let screen = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let window = Rect::new(100.0, 100.0, 400.0, 300.0);
        let tree = leak(node(
            "AXApplication",
            "app",
            vec![
                framed(
                    "AXWindow",
                    "win",
                    window,
                    vec![
                        framed("AXButton", "inside", Rect::new(120.0, 120.0, 50.0, 20.0), vec![]),
                        framed(
                            "AXGroup",
                            "outside-window",
                            Rect::new(600.0, 120.0, 50.0, 20.0),
                            vec![node("AXButton", "never-read", vec![])],
                        ),
                        framed(
                            "AXScrollArea",
                            "scroll",
                            Rect::new(100.0, 200.0, 400.0, 100.0),
                            vec![
                                framed("AXRow", "row-visible", Rect::new(100.0, 250.0, 400.0, 20.0), vec![]),
                                // Inside the window, but scrolled out of the scroll area.
                                framed("AXRow", "row-clipped", Rect::new(100.0, 320.0, 400.0, 20.0), vec![]),
                            ],
                        ),
                        node("AXGroup", "frameless", vec![]),
                    ],
                ),
                framed(
                    "AXWindow",
                    "offscreen-window",
                    Rect::new(2000.0, 0.0, 100.0, 100.0),
                    vec![node("AXButton", "never-read-2", vec![])],
                ),
                Node { hidden: true, ..framed("AXWindow", "minimised", window, vec![]) },
            ],
        ));
        for threads in [1, 4] {
            let fake = Fake::default();
            let p = WalkParams { visible_only: true, screens: vec![screen], ..params(threads) };
            let w = walk(&fake, tree, &p).unwrap();
            assert_eq!(titles(&w.root), ["app", "win", "inside", "scroll", "row-visible", "frameless"]);
            assert!(!w.truncated, "culling is not truncation");
            assert_eq!(fake.fetches.load(Ordering::Relaxed), 10, "children of culled elements are not read");

            let fake = Fake::default();
            let w = walk(&fake, tree, &params(threads)).unwrap();
            assert_eq!(w.nodes, 12, "without visible_only everything is returned");
        }
    }

    #[test]
    fn element_failures_are_contained() {
        let tree = leak(node(
            "AXApplication",
            "app",
            vec![
                node("AXButton", "a", vec![]),
                Node {
                    fail: Some(|| Error::StaleElement("gone".into())),
                    ..node("AXButton", "dead", vec![])
                },
                Node {
                    fail: Some(|| Error::Timeout(Duration::ZERO, "busy".into())),
                    ..node("AXButton", "slow", vec![])
                },
                node("AXButton", "b", vec![]),
            ],
        ));
        let w = walk(&Fake::default(), tree, &params(1)).unwrap();
        assert_eq!(titles(&w.root), ["app", "a", "b"]);
        assert!(w.truncated && w.timed_out, "an unanswered element makes the tree partial");

        // With a hang threshold of zero the first timeout abandons the rest of the walk.
        let p = WalkParams { hang_threshold: Some(Duration::ZERO), ..params(1) };
        let w = walk(&Fake::default(), tree, &p).unwrap();
        assert_eq!(titles(&w.root), ["app", "a"]);
    }

    #[test]
    fn root_and_permission_failures_are_errors() {
        let dead = leak(Node {
            fail: Some(|| Error::StaleElement("gone".into())),
            ..node("AXApplication", "x", vec![])
        });
        assert!(matches!(walk(&Fake::default(), dead, &params(4)), Err(Error::StaleElement(_))));

        let denied = leak(node(
            "AXApplication",
            "app",
            vec![Node {
                fail: Some(|| Error::PermissionDenied(cu_core::Permission::Accessibility)),
                ..node("AXWindow", "w", vec![])
            }],
        ));
        assert!(matches!(walk(&Fake::default(), denied, &params(1)), Err(Error::PermissionDenied(_))));
    }

    #[test]
    fn wide_and_deep_shapes() {
        let wide =
            leak(node("AXList", "root", (0..5000).map(|i| node("AXRow", i.to_string(), vec![])).collect()));
        let w = walk(&Fake::default(), wide, &params(4)).unwrap();
        assert_eq!(w.nodes, 5001);
        assert_eq!(w.root.children[4999].title.as_deref(), Some("4999"));

        let mut deep = node("AXGroup", "leaf", vec![]);
        for i in 0..2000 {
            deep = node("AXGroup", i.to_string(), vec![deep]);
        }
        let w = walk(&Fake::default(), leak(deep), &params(4)).unwrap();
        assert_eq!(w.nodes, 2001);
    }
}
