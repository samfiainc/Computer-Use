//! The tree walker: breadth-first, optionally parallel, with depth / node / time limits and
//! visibility culling. Generic over a [`Source`] so all of that logic is testable without the OS.
//!
//! Reading one accessibility element is a synchronous IPC round trip to the target application,
//! so the walk is dominated by waiting, and the walker is built around asking for less:
//!
//! * **Two phases.** A source may offer a cheap *structural* read (role, frame, children) and a
//!   separate *detail* read. With [`Phases::Auto`] the walker switches to structure-first for
//!   elements inside scrolling containers once it has seen that most of them are being culled,
//!   so the off-screen rows of a long list cost one small request each instead of a full one.
//! * **Priorities.** With [`WalkParams::prioritise`] the queue is ordered by the source's
//!   [`rank`](Source::rank) of each top-level child (focused window first) and by distance from
//!   [`WalkParams::focus`], so a walk cut short by a deadline or node limit has already read
//!   what matters. Without it the order is first-in first-out, i.e. breadth-first.
//! * **Threads.** Each worker owns a queue and trades batches with a shared one only when it
//!   runs dry or another worker is idle, so a fast source is not serialised on one lock. With
//!   [`WalkParams::adaptive`] the number of workers follows the measured latency of a fetch:
//!   helpers only pay off when a fetch is slow enough to be worth pipelining.
//! * **Cycles.** A source with [`Source::DETECTS_CYCLES`] has every element compared against its
//!   ancestors before it is read, so an element that lists itself (or an ancestor) as a child
//!   ends the branch instead of the walk running until a limit.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cu_core::{Element, Error, Point, Rect, Result};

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
    /// The source left some of this element's children out (a child-count cap): the tree is
    /// reported as truncated.
    pub partial: bool,
    /// Only the structure was read ([`FetchContext::structure_only`] was honoured): the walker
    /// calls [`Source::complete`] if it keeps the element.
    pub needs_details: bool,
}

impl<H> Fetched<H> {
    /// A fully read, visible element with these children.
    pub fn new(element: Element, children: Vec<Child<H>>) -> Self {
        Self { element, children, hidden: false, partial: false, needs_details: false }
    }
}

/// A child handle plus its position in the parent's full child list (`None` when unknown),
/// which is what path-based ids are built from.
pub struct Child<H> {
    pub handle: H,
    pub index: Option<u32>,
    /// Opaque to the walker: handed back to the source in [`FetchContext::hint`] when this child
    /// is read, so a parent can tell the source something about its children (for example
    /// "this one may have an enormous child list").
    pub hint: u8,
}

impl<H> Child<H> {
    pub fn new(handle: H, index: Option<u32>) -> Self {
        Self { handle, index, hint: 0 }
    }
}

/// What the walker tells the source about one read.
#[derive(Debug, Clone, Copy, Default)]
pub struct FetchContext {
    /// Time left before the walk's deadline, if it has one.
    pub remaining: Option<Duration>,
    /// The [`Child::hint`] the parent attached to this element (0 for the root).
    pub hint: u8,
    /// The walker would like only what it needs to decide whether to keep the element — role,
    /// frame, children. A source that honours this sets [`Fetched::needs_details`].
    pub structure_only: bool,
    /// The children will not be used ([`read_one`]): a source can save itself listing them,
    /// which for a table with a hundred thousand rows is most of the cost.
    pub skip_children: bool,
}

/// Where elements come from. Implementations must be callable from several threads at once.
pub trait Source: Sync {
    /// Handles are shared between worker threads (ancestor chains for cycle detection).
    type Handle: Send + Sync;

    /// Whether [`same_element`](Source::same_element) is implemented, i.e. whether the walker
    /// should guard against elements that appear among their own descendants.
    const DETECTS_CYCLES: bool = false;

    /// Read one element. `remaining` is the time left before the walk's deadline, if any.
    fn fetch(&self, handle: &Self::Handle, remaining: Option<Duration>) -> Result<Fetched<Self::Handle>>;

    /// Called once for every element that made it into the tree, to fill in what is only worth
    /// computing for kept elements (its id, its actions). `path` is the id path suffix.
    fn finish(&self, handle: &Self::Handle, element: &mut Element, path: Option<&str>);

    /// Read one element with more context. This is what the walker calls; the default ignores
    /// the context and does a full [`fetch`](Source::fetch).
    fn fetch_with(&self, handle: &Self::Handle, context: &FetchContext) -> Result<Fetched<Self::Handle>> {
        self.fetch(handle, context.remaining)
    }

    /// Fill in what a structure-only read left out. Called only for elements that survived
    /// culling and only when the read set [`Fetched::needs_details`]; an error drops the
    /// element like a failed fetch would.
    fn complete(
        &self,
        _handle: &Self::Handle,
        _element: &mut Element,
        _remaining: Option<Duration>,
    ) -> Result<()> {
        Ok(())
    }

    /// Whether two handles refer to the same element. Only called when
    /// [`DETECTS_CYCLES`](Source::DETECTS_CYCLES) is set.
    fn same_element(&self, _a: &Self::Handle, _b: &Self::Handle) -> bool {
        false
    }

    /// Importance of a direct child of the walk's root when [`WalkParams::prioritise`] is set:
    /// lower ranks are read first, and everything below a child inherits its rank.
    fn rank(&self, _handle: &Self::Handle) -> u8 {
        0
    }
}

/// When to read structure and details separately (see the [module docs](self)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phases {
    /// Always one full read per element.
    #[default]
    Single,
    /// Structure first for elements inside scrolling containers, once the walk has seen that
    /// most of those are culled. Only matters with `visible_only`.
    Auto,
    /// Structure first for every element below the root whenever `visible_only` is set.
    Two,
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
    /// Worker threads including the caller; 0 or 1 walks on the calling thread only. With
    /// [`adaptive`](Self::adaptive) this is the upper bound.
    pub threads: usize,
    /// Id path suffix of the root (`None` when unknown, which disables path ids below it).
    pub root_path: Option<String>,
    /// A fetch failing with `Error::Timeout` after at least this long means the application has
    /// stopped answering, and the walk gives up instead of waiting once per remaining element.
    pub hang_threshold: Option<Duration>,
    /// Choose the number of workers (up to `threads`) from how long fetches take, instead of
    /// always starting `threads`. See [`threads_for_latency`].
    pub adaptive: bool,
    /// What a fetch from this source took last time, if known: lets an adaptive walk pick its
    /// thread count before it has measured anything itself.
    pub expected_latency: Option<Duration>,
    /// Whether to split reads into structure and details.
    pub phases: Phases,
    /// Order the queue by [`Source::rank`] and distance from [`focus`](Self::focus) instead of
    /// first-in first-out. Worth it only when a limit may cut the walk short.
    pub prioritise: bool,
    /// The point of interest (typically the centre of the focused element) for prioritisation.
    pub focus: Option<Point>,
    /// The clip rectangle the root inherits from ancestors that are not part of this walk.
    pub root_clip: Option<Rect>,
    /// Depth of the root in the tree it belongs to; `max_depth` counts from that tree's root.
    pub root_depth: u32,
    /// The root lies inside a scrolling container that is not part of this walk.
    pub root_scrolled: bool,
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
    /// The walk was abandoned because a fetch ran into the hang threshold.
    pub hung: bool,
    /// The source reported the root itself as not on screen.
    pub root_hidden: bool,
    /// What the walk cost.
    pub stats: WalkStats,
}

/// Counters describing one walk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WalkStats {
    /// Elements read (full or structure-only), whether or not they were kept.
    pub fetches: u32,
    /// Of those, how many were structure-only reads.
    pub structure_fetches: u32,
    /// Detail reads made for kept elements after a structure-only read.
    pub detail_fetches: u32,
    /// Elements read and then dropped by visibility culling.
    pub culled: u32,
    /// Children dropped because they are one of their own ancestors.
    pub cycles: u32,
    /// Time spent inside the source's fetch calls, summed over all threads.
    pub fetch_time: Duration,
    /// The quickest single fetch (zero if none was made): what the source costs when nothing
    /// else gets in the way.
    pub fastest_fetch: Duration,
    /// Threads that took part, including the caller.
    pub threads: u32,
}

impl WalkStats {
    /// Mean time of one read, if any were made.
    pub fn mean_fetch(&self) -> Option<Duration> {
        let reads = self.fetches + self.detail_fetches;
        (reads > 0).then(|| self.fetch_time / reads)
    }

    /// Add another walk's (or worker's) counters to these. `threads` is left alone.
    pub fn absorb(&mut self, other: &WalkStats) {
        self.fetches += other.fetches;
        self.structure_fetches += other.structure_fetches;
        self.detail_fetches += other.detail_fetches;
        self.culled += other.culled;
        self.cycles += other.cycles;
        self.fetch_time += other.fetch_time;
        self.fastest_fetch = match (self.fastest_fetch, other.fastest_fetch) {
            (a, Duration::ZERO) => a,
            (Duration::ZERO, b) => b,
            (a, b) => a.min(b),
        };
    }
}

/// How many walker threads are worth running when one fetch takes `latency`.
///
/// Below ~8 µs per fetch (a source answering from memory, or in-process) there is nothing to
/// overlap and a second thread only adds contention. Above that, threads pay off as far as the
/// source can serve requests concurrently: a synthetic 20 µs source scales almost linearly,
/// while a real application answers one request at a time and extra threads only overlap this
/// side's share of each round trip with the application's. The steps are therefore a
/// heuristic — cheap to be wrong about, since they only ever choose between one and four
/// threads — and not yet calibrated against real cross-process latencies.
pub fn threads_for_latency(latency: Duration, max: usize) -> usize {
    let wanted = match latency.as_micros() {
        0..=7 => 1,
        8..=29 => 2,
        30..=99 => 3,
        _ => 4,
    };
    wanted.min(max.max(1))
}

const NO_PARENT: u32 = u32::MAX;
/// Helper threads are only started once this many elements are waiting, so small trees never
/// pay for thread creation.
const SPAWN_THRESHOLD: usize = 6;
/// Fetches an adaptive walk measures before it decides how many helpers to start.
const PROBE_FETCHES: u32 = 6;
/// A worker hands half of its queue to the shared one when it holds more than this.
const MAX_LOCAL: usize = 256;
/// Most tasks a worker takes from the shared queue at once.
const MAX_GRAB: usize = 64;
/// Roughly what waking a parked thread costs, and what the walker itself spends per element
/// around a fetch: together they decide when handing work to an idle worker pays off.
const WAKE_COST_NANOS: u64 = 60_000;
const FETCH_OVERHEAD_NANOS: u64 = 300;
/// Scroll-clipped elements an `Auto` walk observes before it trusts the cull rate.
const LEAN_SAMPLES: u32 = 16;

/// One link of a task's ancestor chain, kept only for cycle detection.
struct Link<H> {
    handle: H,
    parent: Option<Arc<Link<H>>>,
}

struct Task<H> {
    handle: H,
    parent: u32,
    order: u32,
    depth: u32,
    clip: Option<Rect>,
    path: Option<String>,
    ancestors: Option<Arc<Link<H>>>,
    hint: u8,
    /// Inside a scrolling container.
    scrolled: bool,
    rank: u8,
    /// Distance of the parent's frame from the focus point, in whole points.
    distance: u32,
}

impl<H> Task<H> {
    /// Lower sorts first. `parent` indices are handed out in processing order, so with equal
    /// rank and distance this is first-in first-out.
    fn key(&self) -> (u8, u32, u32, u32) {
        (self.rank, self.distance, self.parent.wrapping_add(1), self.order)
    }
}

struct Ranked<H>(Task<H>);

impl<H> PartialEq for Ranked<H> {
    fn eq(&self, other: &Self) -> bool {
        self.0.key() == other.0.key()
    }
}
impl<H> Eq for Ranked<H> {}
impl<H> PartialOrd for Ranked<H> {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}
impl<H> Ord for Ranked<H> {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        // `BinaryHeap` is a max-heap; the smallest key must come out first.
        other.0.key().cmp(&self.0.key())
    }
}

/// A task queue: first-in first-out, or ordered by [`Task::key`].
enum TaskQueue<H> {
    Fifo(VecDeque<Task<H>>),
    Ranked(BinaryHeap<Ranked<H>>),
}

impl<H> TaskQueue<H> {
    fn new(prioritised: bool) -> Self {
        if prioritised {
            TaskQueue::Ranked(BinaryHeap::new())
        } else {
            TaskQueue::Fifo(VecDeque::new())
        }
    }

    fn len(&self) -> usize {
        match self {
            TaskQueue::Fifo(q) => q.len(),
            TaskQueue::Ranked(q) => q.len(),
        }
    }

    fn push(&mut self, task: Task<H>) {
        match self {
            TaskQueue::Fifo(q) => q.push_back(task),
            TaskQueue::Ranked(q) => q.push(Ranked(task)),
        }
    }

    fn pop(&mut self) -> Option<Task<H>> {
        match self {
            TaskQueue::Fifo(q) => q.pop_front(),
            TaskQueue::Ranked(q) => q.pop().map(|r| r.0),
        }
    }

    /// Move up to `count` tasks, taken from the front, into `to`.
    fn take_front(&mut self, count: usize, to: &mut TaskQueue<H>) {
        for _ in 0..count {
            match self.pop() {
                Some(task) => to.push(task),
                None => break,
            }
        }
    }

    /// Move half of the tasks into `to`: the newest of a FIFO (so this queue keeps working
    /// breadth-first on what it already started), every other one of a ranked queue (so both
    /// sides keep important work).
    fn share_half(&mut self, to: &mut TaskQueue<H>) {
        match self {
            TaskQueue::Fifo(q) => {
                let keep = q.len() - q.len() / 2;
                for task in q.drain(keep..) {
                    to.push(task);
                }
            }
            TaskQueue::Ranked(q) => {
                let mut all = std::mem::take(q).into_sorted_vec();
                // Sorted ascending by `Ord`, i.e. least important first.
                let mut give = true;
                while let Some(task) = all.pop() {
                    give = !give;
                    if give {
                        to.push(task.0);
                    } else {
                        q.push(task);
                    }
                }
            }
        }
    }
}

struct Done {
    index: u32,
    parent: u32,
    order: u32,
    element: Element,
}

struct Shared<'a, S: Source> {
    source: &'a S,
    params: &'a WalkParams,
    max_nodes: u32,
    global: Mutex<TaskQueue<S::Handle>>,
    wake: Condvar,
    /// Tasks queued anywhere or being processed; the walk is over when this reaches zero.
    pending: AtomicUsize,
    /// Workers waiting on `wake` for the shared queue to fill.
    idle: AtomicUsize,
    accepted: AtomicU32,
    truncated: AtomicBool,
    timed_out: AtomicBool,
    abort: AtomicBool,
    hung: AtomicBool,
    root_hidden: AtomicBool,
    /// Scroll-clipped elements read / culled so far, for `Phases::Auto`.
    scrolled_seen: AtomicU32,
    scrolled_culled: AtomicU32,
    fatal: Mutex<Option<Error>>,
}

/// One thread's share of a walk.
struct Worker<H> {
    queue: TaskQueue<H>,
    done: Vec<Done>,
    stats: WalkStats,
    /// Change to `Shared::pending` this worker has not published yet. It is published
    /// whenever the worker touches the shared queue, which is the only time others look.
    unpublished: isize,
}

impl<S: Source> Shared<'_, S> {
    fn lock(&self) -> MutexGuard<'_, TaskQueue<S::Handle>> {
        self.global.lock().unwrap_or_else(PoisonError::into_inner)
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

    /// Handle a failed read of a non-root element. Always drops the element.
    fn read_failed(&self, error: Error, is_root: bool, took: Duration) {
        match error {
            e if is_root => self.fail(e),
            e @ Error::PermissionDenied(_) => self.fail(e),
            Error::Timeout(..) => {
                // The element did not answer. If that took the whole messaging timeout the
                // application is hung and every further read would wait just as long.
                self.give_up();
                if self.params.hang_threshold.is_some_and(|t| took >= t) {
                    self.hung.store(true, Ordering::Relaxed);
                    self.abort.store(true, Ordering::Relaxed);
                }
            }
            // The element went away (or misbehaved) mid-walk: leave it out.
            _ => {}
        }
    }

    fn wants_structure_only(&self, task: &Task<S::Handle>) -> bool {
        if !self.params.visible_only || task.parent == NO_PARENT {
            return false;
        }
        match self.params.phases {
            Phases::Single => false,
            Phases::Two => true,
            Phases::Auto => {
                task.scrolled && {
                    let seen = self.scrolled_seen.load(Ordering::Relaxed);
                    seen >= LEAN_SAMPLES && self.scrolled_culled.load(Ordering::Relaxed) * 2 > seen
                }
            }
        }
    }

    /// Read one element and queue the tasks for its children on `worker`. Returns how many
    /// were queued.
    fn process(&self, task: Task<S::Handle>, worker: &mut Worker<S::Handle>) -> usize {
        let (parent_index, sibling_order) = (task.parent, task.order);
        let is_root = parent_index == NO_PARENT;
        if self.abort.load(Ordering::Relaxed) {
            return 0;
        }
        if !is_root && self.accepted.load(Ordering::Relaxed) >= self.max_nodes {
            self.truncated.store(true, Ordering::Relaxed);
            return 0;
        }
        if S::DETECTS_CYCLES {
            let mut link = task.ancestors.as_deref();
            while let Some(ancestor) = link {
                if self.source.same_element(&ancestor.handle, &task.handle) {
                    worker.stats.cycles += 1;
                    return 0;
                }
                link = ancestor.parent.as_deref();
            }
        }
        let started = Instant::now();
        let mut remaining = None;
        if let Some(deadline) = self.params.deadline {
            let left = deadline.saturating_duration_since(started);
            if left.is_zero() && !is_root {
                self.give_up();
                return 0;
            }
            remaining = Some(left);
        }

        let structure_only = self.wants_structure_only(&task);
        let context = FetchContext { remaining, hint: task.hint, structure_only, skip_children: false };
        let fetched = self.source.fetch_with(&task.handle, &context);
        let took = started.elapsed();
        worker.stats.fetches += 1;
        worker.stats.fetch_time += took;
        if worker.stats.fastest_fetch.is_zero() || took < worker.stats.fastest_fetch {
            worker.stats.fastest_fetch = took;
        }
        let fetched = match fetched {
            Ok(f) => f,
            Err(e) => {
                self.read_failed(e, is_root, took);
                return 0;
            }
        };
        let Fetched { mut element, children, hidden, partial, needs_details } = fetched;
        if needs_details {
            worker.stats.structure_fetches += 1;
        }
        if is_root && hidden {
            self.root_hidden.store(true, Ordering::Relaxed);
        }

        let visible_only = self.params.visible_only;
        let clip = if visible_only { cull::effective_clip(&element.role, task.clip) } else { None };
        if visible_only && !is_root {
            let culled =
                hidden || !cull::is_visible(element.frame.as_ref(), clip.as_ref(), &self.params.screens);
            if task.scrolled && self.params.phases == Phases::Auto {
                self.scrolled_seen.fetch_add(1, Ordering::Relaxed);
                if culled {
                    self.scrolled_culled.fetch_add(1, Ordering::Relaxed);
                }
            }
            if culled {
                worker.stats.culled += 1;
                return 0;
            }
        }

        if needs_details {
            let started = Instant::now();
            let left = self.params.deadline.map(|d| d.saturating_duration_since(started));
            let completed = self.source.complete(&task.handle, &mut element, left);
            let took = started.elapsed();
            worker.stats.detail_fetches += 1;
            worker.stats.fetch_time += took;
            if let Err(e) = completed {
                self.read_failed(e, is_root, took);
                return 0;
            }
        }

        let max = self.max_nodes;
        // `fetch_update` is deprecated in favour of `try_update` on newer toolchains, which the
        // MSRV does not have yet.
        #[allow(deprecated)]
        let Ok(index) =
            self.accepted.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < max).then_some(n + 1))
        else {
            self.truncated.store(true, Ordering::Relaxed);
            return 0;
        };

        self.source.finish(&task.handle, &mut element, task.path.as_deref());
        if partial {
            self.truncated.store(true, Ordering::Relaxed);
        }

        let mut queued = 0;
        if !children.is_empty() {
            if self.params.max_depth.is_some_and(|d| task.depth >= d) {
                self.truncated.store(true, Ordering::Relaxed);
            } else {
                let child_clip = if visible_only {
                    cull::child_clip(&element.role, element.frame.as_ref(), clip)
                } else {
                    None
                };
                let scrolled = task.scrolled || cull::scrolls_content(&element.role);
                let distance = match (self.params.prioritise, self.params.focus, &element.frame) {
                    (true, Some(focus), Some(frame)) => distance_to(frame, focus),
                    (true, Some(_), None) => task.distance,
                    _ => 0,
                };
                let rank_children = self.params.prioritise && is_root;
                let Task { handle, path, ancestors, rank, depth, .. } = task;
                let ancestors = S::DETECTS_CYCLES.then(|| Arc::new(Link { handle, parent: ancestors }));
                queued = children.len();
                for (order, child) in children.into_iter().enumerate() {
                    let path = match (&path, child.index) {
                        (Some(p), Some(i)) => Some(id::push_index(p, i)),
                        _ => None,
                    };
                    let rank = if rank_children { self.source.rank(&child.handle) } else { rank };
                    worker.queue.push(Task {
                        handle: child.handle,
                        parent: index,
                        order: order as u32,
                        depth: depth + 1,
                        clip: child_clip,
                        path,
                        ancestors: ancestors.clone(),
                        hint: child.hint,
                        scrolled,
                        rank,
                        distance,
                    });
                }
            }
        }
        worker.done.push(Done { index, parent: parent_index, order: sibling_order, element });
        queued
    }

    /// Hand part of a worker's queue to the shared one when others could use it.
    fn share(&self, worker: &mut Worker<S::Handle>, max_local: usize) {
        let len = worker.queue.len();
        if len < 2 {
            return;
        }
        let idle = self.idle.load(Ordering::Relaxed);
        // Waking a sleeping worker costs tens of microseconds; it is only worth it when the
        // work handed over takes longer than that. With a slow source two queued fetches
        // already do, with a free one it takes a few hundred.
        let worth_waking = idle > 0 && {
            let per_task = worker.stats.fetch_time.as_nanos() as u64 / u64::from(worker.stats.fetches.max(1));
            (len as u64 / 2).saturating_mul(per_task.max(FETCH_OVERHEAD_NANOS)) >= WAKE_COST_NANOS
        };
        if len > max_local || worth_waking {
            self.publish(worker);
            let mut global = self.lock();
            worker.queue.share_half(&mut global);
            drop(global);
            if idle > 1 {
                self.wake.notify_all();
            } else {
                self.wake.notify_one();
            }
        }
    }

    /// Refill a worker's empty queue from the shared one, waiting for work if other workers
    /// still have some. Returns `false` when the walk is over.
    fn refill(&self, worker: &mut Worker<S::Handle>) -> bool {
        if self.publish(worker) == 0 {
            // Take the lock so a worker between its `pending` check and its wait cannot miss this.
            drop(self.lock());
            self.wake.notify_all();
            return false;
        }
        let mut global = self.lock();
        loop {
            let available = global.len();
            if available > 0 {
                let waiting = self.idle.load(Ordering::Relaxed);
                let most = if self.params.prioritise { 1 } else { MAX_GRAB };
                let grab = (available / (waiting + 1)).clamp(1, most);
                global.take_front(grab, &mut worker.queue);
                return true;
            }
            if self.pending.load(Ordering::Acquire) == 0 {
                return false;
            }
            self.idle.fetch_add(1, Ordering::Relaxed);
            global = self.wake.wait(global).unwrap_or_else(PoisonError::into_inner);
            self.idle.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Process one task from the worker's own queue. Returns `false` if it was empty.
    fn step(&self, worker: &mut Worker<S::Handle>) -> bool {
        let Some(task) = worker.queue.pop() else { return false };
        let queued = self.process(task, worker);
        // One task finished, `queued` were added.
        worker.unpublished += queued as isize - 1;
        true
    }

    /// Add the worker's unpublished task count to `pending` and return the new total.
    ///
    /// `pending` therefore lags behind for workers that are busy with their own queue, but
    /// never reads zero early: every such worker took its first task from the shared queue (or
    /// holds the root), and that task stays counted until the worker publishes, which it does
    /// before it looks at the shared queue again.
    fn publish(&self, worker: &mut Worker<S::Handle>) -> usize {
        let delta = std::mem::take(&mut worker.unpublished);
        if delta == 0 {
            return self.pending.load(Ordering::Acquire);
        }
        // Two's complement: adding a negative delta as usize subtracts.
        self.pending.fetch_add(delta as usize, Ordering::AcqRel).wrapping_add(delta as usize)
    }

    /// Work until the walk is finished. `solo` means no other worker exists, so there is
    /// nobody to share with and the worker's own queue keeps the exact order.
    fn run(&self, worker: &mut Worker<S::Handle>, solo: bool) {
        if solo {
            while self.step(worker) {}
            return;
        }
        if self.params.prioritise {
            // Order matters more than lock traffic here (a prioritised walk is one that expects
            // to be cut short, and its fetches are slow): every worker takes the single most
            // important task from the shared queue and puts all children straight back.
            loop {
                let count = worker.queue.len();
                if count > 0 {
                    self.publish(worker);
                    let mut global = self.lock();
                    worker.queue.take_front(count, &mut global);
                    drop(global);
                    self.wake.notify_all();
                }
                if !self.refill(worker) {
                    return;
                }
                self.step(worker);
            }
        }
        loop {
            while self.step(worker) {
                self.share(worker, MAX_LOCAL);
            }
            if !self.refill(worker) {
                return;
            }
        }
    }
}

/// Distance in whole points from `point` to the nearest point of `frame` (0 when inside).
fn distance_to(frame: &Rect, point: Point) -> u32 {
    let dx = (frame.x - point.x).max(point.x - (frame.x + frame.width)).max(0.0);
    let dy = (frame.y - point.y).max(point.y - (frame.y + frame.height)).max(0.0);
    dx.hypot(dy).min(1.0e9) as u32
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
        global: Mutex::new(TaskQueue::new(params.prioritise)),
        wake: Condvar::new(),
        pending: AtomicUsize::new(1),
        idle: AtomicUsize::new(0),
        accepted: AtomicU32::new(0),
        truncated: AtomicBool::new(false),
        timed_out: AtomicBool::new(false),
        abort: AtomicBool::new(false),
        hung: AtomicBool::new(false),
        root_hidden: AtomicBool::new(false),
        scrolled_seen: AtomicU32::new(0),
        scrolled_culled: AtomicU32::new(0),
        fatal: Mutex::new(None),
    };
    let new_worker = || Worker {
        queue: TaskQueue::new(params.prioritise),
        done: Vec::new(),
        stats: WalkStats::default(),
        unpublished: 0,
    };
    let mut main = new_worker();
    main.queue.push(Task {
        handle: root,
        parent: NO_PARENT,
        order: 0,
        depth: params.root_depth,
        clip: params.root_clip,
        path: params.root_path.clone(),
        ancestors: None,
        hint: 0,
        scrolled: params.root_scrolled,
        rank: 0,
        distance: 0,
    });

    // Start alone: small trees never pay for threads, and an adaptive walk needs a few
    // fetches to see how slow the source is.
    let max_threads = params.threads.max(1);
    let mut helpers = 0;
    if max_threads > 1 {
        let probes = if params.adaptive && params.expected_latency.is_none() { PROBE_FETCHES } else { 0 };
        while main.queue.len() < SPAWN_THRESHOLD || main.stats.fetches < probes {
            if !shared.step(&mut main) {
                break;
            }
        }
        if main.queue.len() >= SPAWN_THRESHOLD {
            let wanted = if params.adaptive {
                // The quickest of the probes, not their mean: one fetch that hit a cold cache or
                // a context switch must not pass a free source off as a slow one.
                let latency = params.expected_latency.unwrap_or(main.stats.fastest_fetch);
                threads_for_latency(latency, max_threads)
            } else {
                max_threads
            };
            // No more helpers than there is work to hand them.
            helpers = (wanted - 1).min(main.queue.len() / 2);
        }
    }

    let mut done;
    let mut stats;
    if helpers == 0 {
        shared.run(&mut main, true);
        done = main.done;
        stats = main.stats;
    } else {
        let shared = &shared;
        let workers: Vec<Worker<S::Handle>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..helpers)
                .map(|_| {
                    let mut worker = new_worker();
                    scope.spawn(move || {
                        shared.run(&mut worker, false);
                        worker
                    })
                })
                .collect();
            shared.run(&mut main, false);
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        });
        done = main.done;
        stats = main.stats;
        for mut worker in workers {
            done.append(&mut worker.done);
            stats.absorb(&worker.stats);
        }
    }
    stats.threads = helpers as u32 + 1;

    if let Some(error) = shared.fatal.into_inner().unwrap_or_else(PoisonError::into_inner) {
        return Err(error);
    }
    let nodes = done.len();
    let root = assemble(done).ok_or_else(|| Error::other("accessibility walk produced no root element"))?;
    let timed_out = shared.timed_out.load(Ordering::Relaxed);
    Ok(Walked {
        root,
        truncated: shared.truncated.load(Ordering::Relaxed) || timed_out,
        timed_out,
        nodes,
        hung: shared.hung.load(Ordering::Relaxed),
        root_hidden: shared.root_hidden.load(Ordering::Relaxed),
        stats,
    })
}

/// Read a single element completely (details, id, actions), without its children. Returns the
/// element and whether the source reports it as hidden.
pub fn read_one<S: Source>(source: &S, handle: &S::Handle, path: Option<&str>) -> Result<(Element, bool)> {
    let fetched =
        source.fetch_with(handle, &FetchContext { skip_children: true, ..FetchContext::default() })?;
    let mut element = fetched.element;
    if fetched.needs_details {
        source.complete(handle, &mut element, None)?;
    }
    source.finish(handle, &mut element, path);
    Ok((element, fetched.hidden))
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
        rank: u8,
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
        structure: AtomicUsize,
        completes: AtomicUsize,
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
            let children = n.kids.iter().enumerate().map(|(i, k)| Child::new(k, Some(i as u32))).collect();
            Ok(Fetched { hidden: n.hidden, ..Fetched::new(element, children) })
        }

        fn finish(&self, _: &&'static Node, element: &mut Element, path: Option<&str>) {
            element.id = path.map(|p| ElementId::new(format!("id{p}")));
        }

        fn fetch_with(&self, n: &&'static Node, context: &FetchContext) -> Result<Fetched<&'static Node>> {
            let mut fetched = self.fetch(n, context.remaining)?;
            if context.structure_only {
                self.structure.fetch_add(1, Ordering::Relaxed);
                fetched.element.title = None;
                fetched.needs_details = true;
            }
            Ok(fetched)
        }

        fn complete(&self, n: &&'static Node, element: &mut Element, _: Option<Duration>) -> Result<()> {
            self.completes.fetch_add(1, Ordering::Relaxed);
            element.title = Some(n.title.clone());
            Ok(())
        }

        fn rank(&self, n: &&'static Node) -> u8 {
            n.rank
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

        assert!(!w.hung, "a quick refusal is not a hang");

        // With a hang threshold of zero the first timeout abandons the rest of the walk.
        let p = WalkParams { hang_threshold: Some(Duration::ZERO), ..params(1) };
        let w = walk(&Fake::default(), tree, &p).unwrap();
        assert_eq!(titles(&w.root), ["app", "a"]);
        assert!(w.hung && w.timed_out && w.truncated, "which is what trips the circuit breaker");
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
    /// A window holding a scroll area with `rows` rows of which the first `visible` are on
    /// screen, plus a button.
    fn scrolling(rows: usize, visible: usize) -> Node {
        let window = Rect::new(0.0, 0.0, 400.0, 300.0);
        let scroll = Rect::new(0.0, 0.0, 400.0, visible as f64 * 20.0);
        let row = |i: usize| {
            framed(
                "AXRow",
                &format!("row {i}"),
                Rect::new(0.0, i as f64 * 20.0, 400.0, 20.0),
                vec![framed(
                    "AXCell",
                    &format!("cell {i}"),
                    Rect::new(0.0, i as f64 * 20.0, 100.0, 20.0),
                    vec![],
                )],
            )
        };
        node(
            "AXApplication",
            "app",
            vec![framed(
                "AXWindow",
                "win",
                window,
                vec![
                    framed("AXScrollArea", "scroll", scroll, (0..rows).map(row).collect()),
                    framed("AXButton", "ok", Rect::new(300.0, 270.0, 80.0, 20.0), vec![]),
                ],
            )],
        )
    }

    #[test]
    fn two_phase_walks_return_the_same_tree_and_skip_details_of_culled_elements() {
        let screen = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let tree = leak(scrolling(400, 10));
        let visible = |phases, threads| WalkParams {
            visible_only: true,
            screens: vec![screen],
            phases,
            ..params(threads)
        };
        let single = Fake::default();
        let reference = walk(&single, tree, &visible(Phases::Single, 1)).unwrap();
        // app, window, scroll, button, 10 rows and their cells.
        assert_eq!(reference.nodes, 24);
        assert_eq!(reference.stats.fetches, 4 + 400 + 10);
        assert_eq!(reference.stats.culled, 390);
        assert_eq!((reference.stats.structure_fetches, reference.stats.detail_fetches), (0, 0));

        for threads in [1, 4] {
            let fake = Fake::default();
            let two = walk(&fake, tree, &visible(Phases::Two, threads)).unwrap();
            assert_eq!(two.root, reference.root, "threads={threads}");
            assert_eq!(two.stats.fetches, 414);
            assert_eq!(two.stats.structure_fetches, 413, "everything but the root");
            assert_eq!(two.stats.detail_fetches, 23, "details only for what was kept");
            assert_eq!(fake.completes.load(Ordering::Relaxed), 23);

            // Auto reads the first scroll-clipped elements in full, sees them culled, and
            // switches; nothing outside the scroll area is ever split.
            let fake = Fake::default();
            let auto = walk(&fake, tree, &visible(Phases::Auto, threads)).unwrap();
            assert_eq!(auto.root, reference.root, "threads={threads}");
            let lean = auto.stats.structure_fetches;
            // 10 visible rows and 11 culled ones are read in full before the cull rate passes
            // one half; the other 379 rows and the 10 visible cells are read structure-first.
            assert!((370..=395).contains(&lean), "{lean} structure-only reads");
            assert!(auto.stats.detail_fetches <= 20);
        }

        // When nothing is being culled, Auto never pays for a second read.
        let all_visible = leak(scrolling(12, 12));
        let auto = walk(&Fake::default(), all_visible, &visible(Phases::Auto, 1)).unwrap();
        assert_eq!((auto.stats.structure_fetches, auto.stats.culled), (0, 0));
        // And without culling there is no second phase at all.
        let fake = Fake::default();
        let everything = walk(&fake, tree, &WalkParams { phases: Phases::Two, ..params(1) }).unwrap();
        assert_eq!(everything.nodes, 4 + 800);
        assert_eq!(everything.stats.structure_fetches, 0);
    }

    #[test]
    fn a_truncated_prioritised_walk_holds_what_is_near_the_focus() {
        // Three windows of 3 groups x 30 buttons; the focus is in the last group of the last
        // window, which the source ranks first.
        let window = |w: usize, rank: u8| {
            let groups = (0..3)
                .map(|g| {
                    let frame = Rect::new(g as f64 * 100.0, w as f64 * 1000.0, 100.0, 300.0);
                    let buttons = (0..30)
                        .map(|b| {
                            framed(
                                "AXButton",
                                &format!("w{w}g{g}b{b}"),
                                Rect::new(frame.x, frame.y + b as f64 * 10.0, 100.0, 10.0),
                                vec![],
                            )
                        })
                        .collect();
                    framed("AXGroup", &format!("w{w}g{g}"), frame, buttons)
                })
                .collect();
            Node {
                rank,
                ..framed(
                    "AXWindow",
                    &format!("w{w}"),
                    Rect::new(0.0, w as f64 * 1000.0, 300.0, 300.0),
                    groups,
                )
            }
        };
        let tree = leak(node("AXApplication", "app", vec![window(0, 2), window(1, 2), window(2, 0)]));
        let focus = Point::new(250.0, 2150.0);
        let limited =
            |prioritise| WalkParams { max_nodes: Some(40), prioritise, focus: Some(focus), ..params(1) };

        // Breadth-first, 40 nodes are the app, 3 windows, 9 groups and the first buttons of
        // window 0: nothing of the focused group.
        let plain = walk(&Fake::default(), tree, &limited(false)).unwrap();
        assert!(plain.truncated);
        let got = titles(&plain.root);
        assert!(!got.iter().any(|t| t.starts_with("w2g2b")), "{got:?}");

        let ranked = walk(&Fake::default(), tree, &limited(true)).unwrap();
        assert!(ranked.truncated);
        assert_eq!(ranked.nodes, 40);
        let got = titles(&ranked.root);
        // The focused window was read first and, inside it, the group under the focus.
        for b in 0..30 {
            assert!(got.contains(&format!("w2g2b{b}")), "missing w2g2b{b} in {got:?}");
        }
        assert!(got.contains(&"w2".to_owned()) && got.contains(&"w2g0".to_owned()));
        assert!(!got.iter().any(|t| t.starts_with("w0g")), "other windows wait: {got:?}");
        // Whatever was read still sits in document order.
        assert_eq!(ranked.root.children.last().unwrap().title.as_deref(), Some("w2"));

        // The same under a deadline, with several threads.
        let fake = Fake { delay: Some(Duration::from_millis(1)), ..Default::default() };
        let p = WalkParams {
            deadline: Some(Instant::now() + Duration::from_millis(25)),
            prioritise: true,
            focus: Some(focus),
            ..params(2)
        };
        let rushed = walk(&fake, tree, &p).unwrap();
        assert!(rushed.truncated && rushed.timed_out);
        let got = titles(&rushed.root);
        // However far it got (that depends on the machine), it went for the focus first.
        let read = |prefix: &str| got.iter().filter(|t| t.starts_with(prefix)).count();
        assert!(read("w0g0b") == 0 || read("w2g2b") == 30, "{got:?}");
        assert!(read("w2g0b") == 0 || read("w2g2b") >= 25, "{got:?}");

        // Without limits prioritisation changes nothing about the result.
        let full =
            walk(&Fake::default(), tree, &WalkParams { prioritise: true, focus: Some(focus), ..params(4) })
                .unwrap();
        let mut want = Vec::new();
        expected_titles(tree, &mut want);
        assert_eq!(titles(&full.root), want);
    }

    /// A graph source: handles are node numbers, edges may form cycles.
    struct Graph {
        edges: Vec<Vec<u32>>,
        detect: bool,
    }

    struct Cyclic(Graph);
    struct Blind(Graph);

    impl Graph {
        fn read(&self, n: u32) -> Fetched<u32> {
            let mut element = Element::new("AXGroup");
            element.title = Some(n.to_string());
            let kids = self.edges[n as usize].iter().enumerate().map(|(i, &k)| Child::new(k, Some(i as u32)));
            Fetched::new(element, kids.collect())
        }
    }

    impl Source for Cyclic {
        type Handle = u32;
        const DETECTS_CYCLES: bool = true;
        fn fetch(&self, n: &u32, _: Option<Duration>) -> Result<Fetched<u32>> {
            Ok(self.0.read(*n))
        }
        fn finish(&self, _: &u32, _: &mut Element, _: Option<&str>) {}
        fn same_element(&self, a: &u32, b: &u32) -> bool {
            self.0.detect && a == b
        }
    }

    impl Source for Blind {
        type Handle = u32;
        fn fetch(&self, n: &u32, _: Option<Duration>) -> Result<Fetched<u32>> {
            Ok(self.0.read(*n))
        }
        fn finish(&self, _: &u32, _: &mut Element, _: Option<&str>) {}
    }

    #[test]
    fn cycles_end_the_branch_instead_of_the_walk() {
        // 0 -> 1 -> 2 -> {3, 0 (ancestor), 2 (itself)}; 3 -> 1 (ancestor); and 1 also lists 4,
        // which appears a second time under 2 (shared, not a cycle: kept in both places).
        let edges = vec![vec![1], vec![2, 4], vec![3, 0, 2, 4], vec![1], vec![]];
        for threads in [1, 4] {
            let source = Cyclic(Graph { edges: edges.clone(), detect: true });
            let w = walk(&source, 0, &params(threads)).unwrap();
            assert_eq!(titles(&w.root), ["0", "1", "2", "3", "4", "4"]);
            assert_eq!(w.stats.cycles, 3);
            assert!(!w.truncated, "a cycle is not a limit");
        }
        // A source that cannot compare elements is still bounded by the caller's limits.
        let blind = Blind(Graph { edges: edges.clone(), detect: false });
        let w = walk(&blind, 0, &WalkParams { max_nodes: Some(500), ..params(4) }).unwrap();
        assert!(w.truncated);
        assert_eq!(w.nodes, 500);
        let w = walk(&blind, 0, &WalkParams { max_depth: Some(20), ..params(1) }).unwrap();
        assert!(w.truncated && w.root.iter().all(|(_, depth)| depth <= 20));
        let started = Instant::now();
        let p = WalkParams { deadline: Some(started + Duration::from_millis(20)), ..params(2) };
        let w = walk(&blind, 0, &p).unwrap();
        assert!(w.timed_out && started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn thread_count_follows_fetch_latency() {
        assert_eq!(threads_for_latency(Duration::from_micros(2), 8), 1);
        assert_eq!(threads_for_latency(Duration::from_micros(20), 8), 2);
        assert_eq!(threads_for_latency(Duration::from_micros(60), 8), 3);
        assert_eq!(threads_for_latency(Duration::from_millis(5), 8), 4);
        assert_eq!(threads_for_latency(Duration::from_millis(5), 2), 2);
        assert_eq!(threads_for_latency(Duration::from_millis(5), 0), 1);

        let tree = leak(bushy(3, 6, "r".into())); // 259 nodes
        let adaptive = |expected| WalkParams { adaptive: true, expected_latency: expected, ..params(4) };
        // A free source: helpers would only fight over the queue.
        let w = walk(&Fake::default(), tree, &adaptive(None)).unwrap();
        assert_eq!((w.nodes, w.stats.threads), (259, 1));
        // A slow one gets them, as measured by the walk itself...
        let slow = Fake { delay: Some(Duration::from_micros(400)), ..Default::default() };
        let w = walk(&slow, tree, &adaptive(None)).unwrap();
        assert_eq!(w.nodes, 259);
        assert!(w.stats.threads >= 3, "{:?}", w.stats);
        assert!(w.stats.mean_fetch().unwrap() >= Duration::from_micros(400));
        // ... or as remembered from an earlier walk, in either direction.
        let w = walk(&slow, tree, &adaptive(Some(Duration::from_micros(5)))).unwrap();
        assert_eq!(w.stats.threads, 1);
        let w = walk(&Fake::default(), tree, &adaptive(Some(Duration::from_millis(1)))).unwrap();
        assert_eq!(w.stats.threads, 4);
        // A fixed count is honoured as before.
        let w = walk(&Fake::default(), tree, &params(3)).unwrap();
        assert_eq!(w.stats.threads, 3);
        // And a tree too small to share is walked alone.
        let tiny = leak(bushy(1, 3, "r".into()));
        assert_eq!(walk(&slow, tiny, &params(4)).unwrap().stats.threads, 1);
    }

    #[test]
    fn slow_sources_are_pipelined() {
        let tree = leak(bushy(3, 6, "r".into())); // 259 nodes
        let slow = Fake { delay: Some(Duration::from_millis(1)), ..Default::default() };
        let time = |threads| {
            let started = Instant::now();
            assert_eq!(walk(&slow, tree, &params(threads)).unwrap().nodes, 259);
            started.elapsed()
        };
        let (one, four) = (time(1), time(4));
        assert!(four * 2 < one, "1 thread {one:?}, 4 threads {four:?}");
    }

    #[test]
    fn many_threads_terminate_on_every_shape() {
        let shapes =
            [leak(bushy(5, 3, "r".into())), leak(bushy(1, 700, "r".into())), leak(bushy(9, 2, "r".into()))];
        for round in 0..40 {
            for tree in shapes {
                let mut want = Vec::new();
                expected_titles(tree, &mut want);
                let p = WalkParams { prioritise: round % 2 == 1, ..params(2 + round % 7) };
                let w = walk(&Fake::default(), tree, &p).unwrap();
                assert_eq!(w.nodes, want.len());
                assert_eq!(titles(&w.root), want);
            }
        }
    }

    #[test]
    fn sub_walks_inherit_clip_depth_and_path() {
        let screen = Rect::new(0.0, 0.0, 1000.0, 800.0);
        let tree = leak(scrolling(40, 10));
        let scroll = &tree.kids[0].kids[0];
        let window_frame = tree.kids[0].frame.unwrap();
        let full = walk(
            &Fake::default(),
            tree,
            &WalkParams { visible_only: true, screens: vec![screen], max_depth: Some(3), ..params(1) },
        )
        .unwrap();
        // Rows are at depth 3, their cells at depth 4 are cut.
        assert!(full.truncated);
        let p = WalkParams {
            visible_only: true,
            screens: vec![screen],
            max_depth: Some(3),
            root_path: Some("/0/0".into()),
            root_depth: 2,
            root_clip: Some(window_frame),
            ..params(1)
        };
        let sub = walk(&Fake::default(), scroll, &p).unwrap();
        assert_eq!(sub.root, full.root.children[0].children[0], "a sub-walk reproduces its part of the tree");
        assert!(sub.truncated);
        assert!(!sub.root_hidden);

        let (one, hidden) = read_one(&Fake::default(), &scroll, Some("/0/0")).unwrap();
        assert!(!hidden && one.children.is_empty());
        assert_eq!(one.id, sub.root.id);
        assert_eq!(one.title, sub.root.title);
    }

    struct Hinting;

    impl Source for Hinting {
        type Handle = u8;
        fn fetch(&self, _: &u8, _: Option<Duration>) -> Result<Fetched<u8>> {
            unreachable!("the walker reads through fetch_with")
        }
        fn fetch_with(&self, n: &u8, context: &FetchContext) -> Result<Fetched<u8>> {
            assert_eq!(context.hint, *n, "the parent's hint comes back with the child");
            let children = if *n == 0 {
                (1..=3).map(|k| Child { hint: k, ..Child::new(k, None) }).collect()
            } else {
                Vec::new()
            };
            Ok(Fetched { partial: *n == 2, ..Fetched::new(Element::new("AXGroup"), children) })
        }
        fn finish(&self, _: &u8, _: &mut Element, _: Option<&str>) {}
    }

    #[test]
    fn hints_reach_the_source_and_partial_reads_truncate() {
        let w = walk(&Hinting, 0, &params(1)).unwrap();
        assert_eq!(w.nodes, 4);
        assert!(w.truncated && !w.timed_out, "a capped child list is a truncation");
    }
}
