//! The Windows backend: [`AxBackend`] over UI Automation (`IUIAutomation`).
//!
//! Same public API and semantics as the macOS backend, with these Windows specifics:
//!
//! * **Reads are cached.** Every element is read with one cache request carrying every
//!   property an [`Element`] needs ([`crate::uia::ELEMENT_PROPERTIES`]); nothing is ever asked
//!   property by property. By default a whole application (or window) is fetched in **one**
//!   round trip (`FindAllBuildCache` / `BuildUpdatedCache` with `TreeScope_Subtree` over the
//!   control view), and the walker then works from memory — culling, limits, ids and all.
//!   Snapshots with a small node budget (≤ 64) or depth (≤ 1), and applications whose last
//!   full fetch was far larger than the budget asked for, are read level by level instead
//!   (one round trip per expanded element, children with all their properties), so a limit
//!   stops the reading early.
//! * **Classic windows** (plain windows and dialogs whose children are `Button`, `Static`,
//!   `Edit`… child windows) are listed from Win32 instead: UI Automation's proxies cost about
//!   1.5 ms per such control, Win32 about 0.1 ms, for the same tree (see `classic`; switch it
//!   with [`AxBackend::with_win32_controls`]).
//! * **A window's id path** (its index among its process's top-level windows) costs a round
//!   trip that visits every top-level window (~20 ms); it is remembered while the process's
//!   top-level windows are unchanged (z-order, owners, styles), so repeated snapshots skip it.
//! * **Roles** are AX role names (`AXButton`, …) mapped from control types; see
//!   [`crate::uia`] for the role and attribute tables.
//! * **The application element** is synthetic: UIA has none, so `TreeTarget::App` /
//!   `FocusedApp` snapshots have an `AXApplication` root (titled with the executable name)
//!   whose children are the process's top-level windows, front to back.
//! * **Ids** carry the element's `RuntimeId` in the registry, so the same UI element keeps its
//!   id across snapshots; the path part indexes top-level windows of the process, then
//!   control-view children. Window z-order changes reorder the first index, which only matters
//!   once the registry has forgotten an element.
//! * **Permissions**: UI Automation needs none, so [`Accessibility::is_trusted`] is `true`
//!   whenever UIA is available. Applications running at a higher integrity level (elevated)
//!   refuse a normal process (UIPI): that surfaces as `PermissionDenied(Accessibility)`.
//! * **Coordinates**: the process is made per-monitor-DPI-aware (v2) and UIA's physical
//!   pixels are converted to global logical points per monitor ([`crate::uia::to_logical_rect`]).
//! * **Threads**: UIA is called from the multithreaded apartment. A call from a thread that is
//!   already single-threaded (an STA UI thread) runs on a short-lived helper thread instead.
//!   Do not inspect windows owned by a thread that is blocked waiting for this call.

mod classic;
mod com;
mod events;
mod source;
mod sys;

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ::windows::Win32::UI::Accessibility::*;
use cu_core::{
    Accessibility, Element, ElementId, Error, Pid, Point, Result, Tree, TreeOptions, TreeTarget, WindowId,
};

use crate::breaker::Breaker;
use crate::change::{ChangeCallback, ChangeEvent, ChangeHub, ChangeMask, ChangeSource, ChangeSubscription};
use crate::config::{RoleClass, SnapshotSource, SnapshotStats};
use crate::diff::{self, TreeDelta, TreeDiff};
use crate::uia::{self, control, Context, PressStep, UiaAction, UiaProps};
use crate::value::{parse_for_kind, TypedValue, ValueKind};
use crate::walk::{self, Phases, WalkParams, Walked};
use crate::{id, AttributeCost, AxConfig};

use com::{Agile, Uia};
use events::Events;
use source::{Kids, Node, UiaSource};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How far up the tree an element is followed to find where it sits.
const MAX_CLIMB: usize = 64;
/// After failing to find where an element sits, how long single reads skip trying again.
const UNPLACED_RETRY: Duration = Duration::from_secs(5);
/// Snapshots kept for the cache and for `tree_delta`.
const CACHE_ENTRIES: usize = 8;
/// How long a measured tree size steers the choice between whole-subtree and level reads.
const SIZE_MEMORY: Duration = Duration::from_secs(60);

/// A registry key: the element's `RuntimeId` (what identifies it across reads), plus the
/// element object to act on. Equality and hashing look at the runtime id only.
#[derive(Clone)]
pub struct RegKey {
    rid: Arc<[i32]>,
    pid: Pid,
    element: Option<Agile<IUIAutomationElement>>,
}

impl PartialEq for RegKey {
    fn eq(&self, other: &Self) -> bool {
        self.rid == other.rid
    }
}
impl Eq for RegKey {}
impl Hash for RegKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.rid.hash(state);
    }
}

pub(crate) type Registry = crate::registry::Registry<RegKey>;

/// The registry key of a cached element. Elements without a runtime id (rare) are keyed by
/// their object identity, which does not survive a re-read.
fn key_of(pid: Pid, element: &IUIAutomationElement) -> RegKey {
    let mut rid = com::runtime_id(element);
    if rid.is_empty() {
        let raw = ::windows::core::Interface::as_raw(element) as usize as u64;
        rid = vec![i32::MIN, raw as i32, (raw >> 32) as i32];
    }
    RegKey { rid: rid.into(), pid, element: Some(Agile(element.clone())) }
}

/// Mint the id for an element, remembering where it sits and what kind of element it is.
pub(crate) fn mint(
    registry: &Mutex<Registry>,
    pid: Pid,
    element: &IUIAutomationElement,
    role: &str,
    path: Option<&str>,
) -> ElementId {
    let key = key_of(pid, element);
    let mut registry = lock(registry);
    let handle = registry.intern(&key);
    let id = id::encode(pid, Some(handle), path.map(|p| (id::role_hash(role), p)));
    if let Some(tail) = id::tail_of(id.as_str()) {
        registry.set_note(handle.0, handle.1, tail);
    }
    registry.set_tag(handle.0, handle.1, RoleClass::of(role).tag());
    id
}

/// Mint the id for a classic control built from Win32 (see [`classic`]): keyed by the
/// `RuntimeId` UI Automation gives a window, `[42, hwnd]`, with no element object.
pub(crate) fn mint_window(
    registry: &Mutex<Registry>,
    pid: Pid,
    hwnd: isize,
    role: &str,
    path: Option<&str>,
) -> ElementId {
    let key = RegKey { rid: Arc::from([HWND_RUNTIME_ID, hwnd as i32]), pid, element: None };
    let mut registry = lock(registry);
    let handle = registry.intern(&key);
    let id = id::encode(pid, Some(handle), path.map(|p| (id::role_hash(role), p)));
    if let Some(tail) = id::tail_of(id.as_str()) {
        registry.set_note(handle.0, handle.1, tail);
    }
    registry.set_tag(handle.0, handle.1, RoleClass::of(role).tag());
    id
}

/// The first part of the `RuntimeId` UI Automation gives an element that is a window.
const HWND_RUNTIME_ID: i32 = 42;

/// The element of a classic control known by its window's `RuntimeId` (`[42, hwnd]`).
fn window_element(uia: &Uia, rid: &[i32]) -> Option<Agile<IUIAutomationElement>> {
    let &[HWND_RUNTIME_ID, hwnd] = rid else { return None };
    let hwnd = ::windows::Win32::Foundation::HWND(hwnd as isize as *mut std::ffi::c_void);
    // SAFETY: plain COM call; a window handle that is gone is an error result.
    unsafe { uia.automation.ElementFromHandleBuildCache(hwnd, &uia.element) }.ok().map(Agile)
}

/// What a cached snapshot is a snapshot of.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    pid: Pid,
    window: Option<u32>,
    max_depth: Option<u32>,
    max_nodes: Option<u32>,
    visible_only: bool,
}

impl CacheKey {
    fn new(pid: Pid, window: Option<u32>, options: &TreeOptions) -> Self {
        Self {
            pid,
            window,
            max_depth: options.max_depth,
            max_nodes: options.max_nodes,
            visible_only: options.visible_only,
        }
    }
}

struct CacheEntry {
    key: CacheKey,
    changes: u64,
    taken: Instant,
    tree: Arc<Tree>,
}

/// A top-level window's id path, with the Win32 state it was computed in.
type WindowPath = (Vec<sys::TopLevel>, Option<String>);

/// The process and window a [`TreeTarget`] names.
struct Located {
    pid: Pid,
    window: Option<u32>,
}

/// A resolved [`TreeTarget`].
struct Target {
    pid: Pid,
    root: Node,
    root_path: Option<String>,
    /// Whether the snapshot reads whole subtrees, when resolving already decided it.
    whole: Option<bool>,
}

/// Accessibility backend over UI Automation. See the [crate docs](crate) and the module docs.
///
/// Cheap to share: every method takes `&self` and may be called from any thread.
pub struct AxBackend {
    config: AxConfig,
    uia: OnceLock<std::result::Result<Arc<Agile<Uia>>, String>>,
    registry: Arc<Mutex<Registry>>,
    hub: Arc<ChangeHub>,
    events: Mutex<Option<Events>>,
    breaker: Breaker,
    cache: Mutex<Vec<CacheEntry>>,
    previous: Mutex<Vec<(CacheKey, Arc<Tree>)>>,
    latency: Mutex<HashMap<Pid, Duration>>,
    /// Elements the last whole-subtree read of a process listed, and when.
    sizes: Mutex<HashMap<Pid, (usize, Instant)>>,
    /// Top-level windows' id paths, with the Win32 state they were computed in.
    window_paths: Mutex<HashMap<(Pid, u32), WindowPath>>,
    /// See [`with_win32_controls`](Self::with_win32_controls).
    win32_controls: bool,
    /// Elements built from Win32 so far.
    pub(crate) win32_built: std::sync::atomic::AtomicU64,
}

impl Default for AxBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AxBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AxBackend").field("config", &self.config).finish_non_exhaustive()
    }
}

/// Guard returned by [`AxBackend::enable_enhanced_ui`]. On Windows there is nothing to switch
/// on — Chromium and Electron build their UIA tree as soon as a UIA client asks — so the guard
/// only reports that and restores nothing.
#[derive(Debug)]
pub struct EnhancedUi(());

impl EnhancedUi {
    /// Always `"UIAutomation"`: the tree is served on demand.
    pub fn attribute(&self) -> &'static str {
        "UIAutomation"
    }

    pub fn restores_on_drop(&self) -> bool {
        false
    }
}

impl AxBackend {
    /// A backend with [`AxConfig::default`].
    pub fn new() -> Self {
        Self::with_config(AxConfig::default())
    }

    /// Creating a backend never prompts and makes no COM calls; UI Automation is created on
    /// first use. [`AxConfig::messaging_timeout`] becomes UIA's connection timeout, and four
    /// times it (at least two seconds) the transaction timeout.
    pub fn with_config(config: AxConfig) -> Self {
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0x9e37_79b9, |d| d.subsec_nanos())
            ^ std::process::id().rotate_left(16);
        Self {
            registry: Arc::new(Mutex::new(Registry::new(config.registry_capacity, seed))),
            hub: Arc::new(ChangeHub::new()),
            events: Mutex::new(None),
            breaker: Breaker::new(
                config.breaker_threshold,
                config.breaker_cooldown,
                config.breaker_max_cooldown,
            ),
            config,
            uia: OnceLock::new(),
            cache: Mutex::new(Vec::new()),
            previous: Mutex::new(Vec::new()),
            latency: Mutex::new(HashMap::new()),
            sizes: Mutex::new(HashMap::new()),
            window_paths: Mutex::new(HashMap::new()),
            win32_controls: true,
            win32_built: Default::default(),
        }
    }

    pub fn config(&self) -> &AxConfig {
        &self.config
    }

    /// The UIA client, created on first use. Call only from an MTA thread.
    fn uia(&self) -> Result<Arc<Agile<Uia>>> {
        let created = self.uia.get_or_init(|| {
            sys::ensure_dpi_awareness();
            let connection = self.config.messaging_timeout;
            let transaction = (connection * 4).max(Duration::from_secs(2));
            Uia::new(connection, transaction)
                .map(|uia| Arc::new(Agile(uia)))
                .map_err(|e| format!("cannot create the UI Automation client: {e}"))
        });
        created.clone().map_err(Error::Unsupported)
    }

    fn err(&self, e: &::windows::core::Error, what: &str) -> Error {
        com::error(e, what, self.config.messaging_timeout)
    }

    /// Number of elements currently retained by the id registry.
    pub fn registry_len(&self) -> usize {
        lock(&self.registry).len()
    }

    /// Release every retained element and drop cached snapshots. Ids minted so far still
    /// resolve through their path part, if they have one.
    pub fn forget_elements(&self) {
        lock(&self.registry).clear();
        lock(&self.cache).clear();
        lock(&self.previous).clear();
    }

    /// Like [`Accessibility::tree`], but returns the snapshot behind an `Arc`.
    pub fn tree_shared(&self, options: &TreeOptions) -> Result<Arc<Tree>> {
        self.tree_with_stats(options).map(|(tree, _)| tree)
    }

    /// [`tree_shared`](Self::tree_shared), plus where the snapshot came from and what it cost.
    ///
    /// With [`AxConfig::cache_max_age`] set, the target process is watched for UIA events and
    /// a snapshot younger than the bound is reused when no event arrived since it was taken
    /// (a reference-count bump). Anything else walks again; cached snapshots are not patched
    /// on Windows.
    pub fn tree_with_stats(&self, options: &TreeOptions) -> Result<(Arc<Tree>, SnapshotStats)> {
        com::run_mta(|| {
            let uia = self.uia()?;
            let started = Instant::now();
            let deadline = (options.timeout_ms > 0)
                .then(|| started + Duration::from_millis(u64::from(options.timeout_ms)));
            let located = self.locate_target(options.target)?;
            self.admit(located.pid)?;
            let key = CacheKey::new(located.pid, located.window, options);
            let changes = self.config.cache_max_age.and_then(|_| {
                self.observe(located.pid).ok()?;
                self.change_count(located.pid)
            });
            if let (Some(max_age), Some(changes)) = (self.config.cache_max_age, changes) {
                let hit = lock(&self.cache)
                    .iter()
                    .find(|e| e.key == key && e.changes == changes && e.taken.elapsed() <= max_age)
                    .map(|e| e.tree.clone());
                if let Some(tree) = hit {
                    let stats = SnapshotStats {
                        elapsed: started.elapsed(),
                        ..SnapshotStats::of(SnapshotSource::Cached)
                    };
                    return Ok((tree, stats));
                }
            }
            let target = self.resolve(&uia, &located, options)?;
            let app_name = sys::process_name(target.pid);
            let walked = self.walk_from(
                &uia,
                target.pid,
                &target.root,
                target.root_path,
                options,
                deadline,
                &app_name,
                target.whole,
            )?;
            let stats = SnapshotStats {
                walk: walked.stats,
                elapsed: started.elapsed(),
                ..SnapshotStats::of(SnapshotSource::Walked)
            };
            let tree =
                Arc::new(Tree { pid: target.pid, app_name, root: walked.root, truncated: walked.truncated });
            if let (Some(changes), false) = (changes, walked.timed_out) {
                self.store(CacheEntry { key, changes, taken: Instant::now(), tree: tree.clone() });
            }
            Ok((tree, stats))
        })
    }

    fn store(&self, entry: CacheEntry) {
        let mut cache = lock(&self.cache);
        cache.retain(|e| e.key != entry.key);
        if cache.len() >= CACHE_ENTRIES {
            if let Some(oldest) = (0..cache.len()).min_by_key(|&i| cache[i].taken) {
                cache.swap_remove(oldest);
            }
        }
        cache.push(entry);
    }

    /// A snapshot together with what changed since the previous `tree_delta` call for the same
    /// target and limits. The first call for a target returns no diff.
    pub fn tree_delta(&self, options: &TreeOptions) -> Result<TreeDelta> {
        let (tree, stats) = self.tree_with_stats(options)?;
        let window = match options.target {
            TreeTarget::Window(WindowId(window)) => Some(window),
            _ => None,
        };
        let key = CacheKey::new(tree.pid, window, options);
        let mut previous = lock(&self.previous);
        let position = previous.iter().position(|(k, _)| *k == key);
        let diff = position.map(|i| {
            let old = &previous[i].1;
            if Arc::ptr_eq(old, &tree) {
                TreeDiff { unchanged: tree.root.count(), ..TreeDiff::default() }
            } else {
                diff::diff(&old.root, &tree.root)
            }
        });
        if let Some(i) = position {
            previous.remove(i);
        } else if previous.len() >= CACHE_ENTRIES {
            previous.remove(0);
        }
        previous.push((key, tree.clone()));
        Ok(TreeDelta { tree, diff, stats })
    }

    /// Whether to fetch whole subtrees in one round trip for this snapshot (see module docs).
    fn whole_subtrees(&self, pid: Pid, options: &TreeOptions) -> bool {
        if let Some(fixed) = self.config.whole_subtree {
            return fixed;
        }
        if options.max_depth.is_some_and(|d| d <= 1) {
            return false;
        }
        let Some(budget) = options.max_nodes else { return true };
        if budget <= 64 {
            return false;
        }
        let mut sizes = lock(&self.sizes);
        match sizes.get(&pid) {
            Some(&(_, at)) if at.elapsed() > SIZE_MEMORY => {
                sizes.remove(&pid);
                true
            }
            Some(&(size, _)) => size <= 4000 || size <= budget as usize * 8,
            None => true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_from(
        &self,
        uia: &Uia,
        pid: Pid,
        root: &Node,
        root_path: Option<String>,
        options: &TreeOptions,
        deadline: Option<Instant>,
        app_name: &str,
        whole: Option<bool>,
    ) -> Result<Walked> {
        let whole = whole.unwrap_or_else(|| self.whole_subtrees(pid, options));
        let walked = self.walk_once(uia, pid, root, root_path.clone(), options, deadline, app_name, whole);
        let walked = match walked {
            // The whole-subtree request did not finish in time. If the application still
            // answers small requests, it is just big: read it level by level.
            Err(Error::Timeout(..)) if whole && uia.windows_of(pid, &uia.identity).is_ok() => {
                lock(&self.sizes).insert(pid, (usize::MAX, Instant::now()));
                self.walk_once(uia, pid, root, root_path, options, deadline, app_name, false)
            }
            other => other,
        };
        match &walked {
            Ok(w) if w.hung => {
                self.breaker.record_hang(pid, Instant::now());
            }
            Ok(_) => self.breaker.record_answer(pid),
            Err(_) => {}
        }
        walked.map_err(|e| self.read_failed(pid, e))
    }

    /// Record a failed read with the circuit breaker, and name an application that is gone.
    fn read_failed(&self, pid: Pid, e: Error) -> Error {
        match e {
            Error::Timeout(..) if sys::process_exists(pid) => {
                self.breaker.record_hang(pid, Instant::now());
                e
            }
            Error::StaleElement(_) | Error::Timeout(..) if !sys::process_exists(pid) => {
                Error::NotFound(format!("no running application with pid {pid}"))
            }
            e => e,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_once(
        &self,
        uia: &Uia,
        pid: Pid,
        root: &Node,
        root_path: Option<String>,
        options: &TreeOptions,
        deadline: Option<Instant>,
        app_name: &str,
        whole: bool,
    ) -> Result<Walked> {
        let monitors = sys::monitors();
        let kids = if whole { Kids::Subtree } else { Kids::Fetch };
        let root = match root {
            Node::App { pid, .. } => Node::App { pid: *pid, kids },
            Node::Element { element, kids: kept @ (Kids::Cached | Kids::Classic) } => {
                Node::Element { element: element.clone(), kids: *kept }
            }
            Node::Element { element, .. } => Node::Element { element: element.clone(), kids },
            Node::Win32 { .. } => root.clone(),
        };
        let foreground = sys::foreground();
        let prioritise = self.config.prioritise && (deadline.is_some() || options.max_nodes.is_some());
        let focus = if prioritise {
            foreground
                .and_then(|(hwnd, _)| sys::window_rect(hwnd))
                .map(|r| uia::to_logical_rect(&monitors, r).center())
        } else {
            None
        };
        let params = WalkParams {
            max_depth: options.max_depth,
            max_nodes: options.max_nodes,
            deadline,
            visible_only: options.visible_only,
            screens: if options.visible_only {
                monitors.iter().map(uia::Monitor::logical).collect()
            } else {
                Vec::new()
            },
            // A cached subtree is read from memory: threads would only add contention.
            threads: if whole { 1 } else { self.config.effective_threads() },
            root_path,
            hang_threshold: Some(self.config.messaging_timeout.mul_f32(0.8)),
            adaptive: self.config.threads == 0,
            expected_latency: lock(&self.latency).get(&pid).copied(),
            phases: Phases::Single,
            prioritise,
            focus,
            ..WalkParams::default()
        };
        let source = UiaSource {
            backend: self,
            uia,
            pid,
            app_name: app_name.to_owned(),
            monitors,
            foreground: foreground.map_or(0, |(hwnd, _)| hwnd.0 as isize),
            listed: Default::default(),
            classic: self.win32_controls,
        };
        let walked = walk::walk(&source, root, &params);
        let listed = source.listed.load(std::sync::atomic::Ordering::Relaxed);
        if whole && walked.is_ok() {
            lock(&self.sizes).insert(pid, (listed, Instant::now()));
        }
        if let Ok(w) = &walked {
            if !whole {
                if let Some(mean) = w.stats.mean_fetch().filter(|_| w.stats.fetches >= 8) {
                    let mut latency = lock(&self.latency);
                    if latency.len() > 256 {
                        latency.clear();
                    }
                    let smoothed = latency.get(&pid).map_or(mean, |old| (*old * 3 + mean) / 4);
                    latency.insert(pid, smoothed);
                }
            }
        }
        walked
    }

    /// The process (and window) a target names, from Win32 alone: enough for the snapshot
    /// cache to answer before anything is asked of UI Automation.
    fn locate_target(&self, target: TreeTarget) -> Result<Located> {
        match target {
            TreeTarget::FocusedApp => {
                let (_, pid) =
                    sys::foreground().ok_or_else(|| Error::NotFound("no frontmost application".into()))?;
                Ok(Located { pid, window: None })
            }
            TreeTarget::App(pid) => {
                if !sys::process_exists(pid) {
                    return Err(Error::NotFound(format!("no running application with pid {pid}")));
                }
                Ok(Located { pid, window: None })
            }
            TreeTarget::Window(WindowId(window)) => {
                let (_, pid) = sys::window(window)
                    .ok_or_else(|| Error::NotFound(format!("no window with id {window}")))?;
                Ok(Located { pid, window: Some(window) })
            }
        }
    }

    /// The walk's root for a located target.
    ///
    /// A window is read here already: with its whole subtree when the snapshot reads whole
    /// subtrees (so the walk starts from memory), else on its own. Its id path — its index
    /// among the process's top-level windows — needs a round trip to the desktop that costs
    /// about as much as reading a small window (it visits every top-level window), so it is
    /// remembered together with the Win32 state it depends on (the process's top-level windows
    /// in z-order, with visibility and owner) and asked again only when that state changed.
    fn resolve(&self, uia: &Uia, located: &Located, options: &TreeOptions) -> Result<Target> {
        let pid = located.pid;
        let Some(window) = located.window else {
            return Ok(Target {
                pid,
                root: Node::App { pid, kids: Kids::Fetch },
                root_path: Some(String::new()),
                whole: None,
            });
        };
        let (hwnd, _) =
            sys::window(window).ok_or_else(|| Error::NotFound(format!("no window with id {window}")))?;
        let whole = self.whole_subtrees(pid, options);
        if self.win32_controls
            && classic::container(&classic::Window::of(hwnd), true, self.config.messaging_timeout).is_some()
        {
            // SAFETY: as below.
            let element = unsafe { uia.automation.ElementFromHandleBuildCache(hwnd, &uia.classic_element) }
                .map_err(|e| self.read_failed(pid, self.err(&e, "read window")))?;
            let root_path = self.window_path(uia, pid, window, &element);
            let root = Node::Element { element: Agile(element), kids: Kids::Classic };
            return Ok(Target { pid, root, root_path, whole: Some(whole) });
        }
        let request = if whole { &uia.subtree } else { &uia.element };
        // SAFETY: plain COM call on live interfaces; `hwnd` names a window (checked above, and a
        // window gone since then is an error result, not undefined behaviour).
        let read = unsafe { uia.automation.ElementFromHandleBuildCache(hwnd, request) };
        let (element, kids, whole) = match read {
            Ok(element) => (element, if whole { Kids::Cached } else { Kids::Fetch }, whole),
            Err(e) => match self.err(&e, "read window") {
                // The whole-subtree request did not finish in time. If the application still
                // answers small requests, it is just big: read it level by level.
                Error::Timeout(..) if whole && uia.windows_of(pid, &uia.identity).is_ok() => {
                    lock(&self.sizes).insert(pid, (usize::MAX, Instant::now()));
                    // SAFETY: as above.
                    let element = unsafe { uia.automation.ElementFromHandleBuildCache(hwnd, &uia.element) }
                        .map_err(|e| self.read_failed(pid, self.err(&e, "read window")))?;
                    (element, Kids::Fetch, false)
                }
                e => return Err(self.read_failed(pid, e)),
            },
        };
        let root_path = self.window_path(uia, pid, window, &element);
        Ok(Target {
            pid,
            root: Node::Element { element: Agile(element), kids },
            root_path,
            whole: Some(whole),
        })
    }

    /// The id path of a top-level window: its index among its process's top-level windows in
    /// UI Automation's order (see [`resolve`](Self::resolve) for the memo).
    fn window_path(
        &self,
        uia: &Uia,
        pid: Pid,
        window: u32,
        element: &IUIAutomationElement,
    ) -> Option<String> {
        let state = sys::top_level_state(pid);
        if let Some((_, path)) = lock(&self.window_paths).get(&(pid, window)).filter(|(s, _)| *s == state) {
            return path.clone();
        }
        let rid = com::runtime_id(element);
        let siblings = uia.windows_of(pid, &uia.identity).ok()?;
        let path =
            siblings.iter().position(|w| com::runtime_id(w) == rid).map(|i| id::push_index("", i as u32));
        let mut paths = lock(&self.window_paths);
        if paths.len() >= 256 {
            paths.clear();
        }
        paths.insert((pid, window), (state, path.clone()));
        path
    }

    /// Mint the id for a classic control built from Win32 (used by the walker source).
    pub(crate) fn mint_hwnd(&self, pid: Pid, hwnd: isize, role: &str, path: Option<&str>) -> ElementId {
        mint_window(&self.registry, pid, hwnd, role, path)
    }

    /// Whether snapshots build classic Win32 controls (`Button`, `Static`, `Edit` child
    /// windows of plain windows and dialogs) from Win32 instead of reading them through UI
    /// Automation's proxies (see the `classic` module): on by default. The tree is the same
    /// either way — anything the fast path is unsure about is read through UI Automation, and
    /// the live test `uia_win32_fast_path_reads_the_same_tree` compares both. Off is for
    /// comparing.
    pub fn with_win32_controls(mut self, on: bool) -> Self {
        self.win32_controls = on;
        self
    }

    /// How many elements snapshots have built from Win32 instead of UI Automation so far
    /// (see [`with_win32_controls`](Self::with_win32_controls)).
    pub fn win32_built(&self) -> u64 {
        self.win32_built.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Mint the id for a cached element (used by the walker source).
    pub(crate) fn mint_id(
        &self,
        pid: Pid,
        element: &IUIAutomationElement,
        role: &str,
        path: Option<&str>,
    ) -> ElementId {
        mint(&self.registry, pid, element, role, path)
    }

    /// Fail fast if `pid`'s circuit is open.
    fn admit(&self, pid: Pid) -> Result<()> {
        self.breaker.admit(pid, Instant::now()).map_err(|retry_in| {
            Error::Timeout(
                retry_in,
                format!("application {pid} stopped answering accessibility requests; not asking again yet"),
            )
        })
    }

    /// Whether requests to `pid` are currently refused without being sent, because the
    /// application repeatedly failed to answer (see [`breaker`](crate::breaker)).
    pub fn is_unresponsive(&self, pid: Pid) -> bool {
        self.breaker.is_open(pid, Instant::now())
    }

    /// Close `pid`'s circuit immediately, for a caller that knows the application is back.
    pub fn reset_unresponsive(&self, pid: Pid) {
        self.breaker.reset(pid);
    }

    /// Subscribe to UI Automation events of a process: structure, name / value / toggle /
    /// expand / enabled / selection changes, focus, windows and menus, each reported with the
    /// AX notification name the macOS backend uses and the id of the element it is about.
    ///
    /// Registers handlers for the process on first use (kept for the life of this backend);
    /// they are delivered from UIA's own threads.
    pub fn watch(&self, pid: Pid, mask: ChangeMask) -> Result<ChangeSubscription> {
        self.observe(pid)?;
        Ok(self.hub.subscribe(Some(pid), mask))
    }

    /// Like [`watch`](Self::watch), but runs `callback` for every matching event until the
    /// returned guard is dropped. Keep it short and do not call back into this backend from it.
    pub fn on_change(
        &self,
        pid: Pid,
        mask: ChangeMask,
        callback: impl Fn(&ChangeEvent) + Send + Sync + 'static,
    ) -> Result<ChangeCallback> {
        self.observe(pid)?;
        Ok(self.hub.on_change(Some(pid), mask, callback))
    }

    /// How many events `pid` has raised since this backend started watching it, or `None` if
    /// it is not being watched. One atomic load.
    pub fn change_count(&self, pid: Pid) -> Option<u64> {
        lock(&self.events).as_ref().and_then(|e| e.count(pid))
    }

    fn observe(&self, pid: Pid) -> Result<()> {
        if !sys::process_exists(pid) {
            return Err(Error::NotFound(format!("no running application with pid {pid}")));
        }
        let mut events = lock(&self.events);
        if events.is_none() {
            let uia = com::run_mta(|| self.uia())?;
            *events = Some(Events::start(
                uia,
                self.hub.clone(),
                self.registry.clone(),
                self.config.messaging_timeout,
            )?);
        }
        let events = events.as_ref().expect("just started");
        events.watch(pid)
    }

    /// Snapshot the subtree below one element instead of a whole application or window.
    ///
    /// `options.target` is ignored; depth, node and time limits and `visible_only` apply, with
    /// depth counted from `root`. Ids in the result carry a path when `root`'s id does.
    pub fn subtree(&self, root: &ElementId, options: &TreeOptions) -> Result<Tree> {
        let pid = id::pid_of(root)?;
        let deadline = (options.timeout_ms > 0)
            .then(|| Instant::now() + Duration::from_millis(u64::from(options.timeout_ms)));
        let app_name = sys::process_name(pid);
        let walked = self.with_element(root, |uia, element, path| {
            let root = match element {
                Some(e) => Node::Element { element: Agile(e.clone()), kids: Kids::Fetch },
                None => Node::App { pid, kids: Kids::Fetch },
            };
            self.walk_from(uia, pid, &root, path.map(str::to_owned), options, deadline, &app_name, None)
        })?;
        Ok(Tree { pid, app_name, root: walked.root, truncated: walked.truncated })
    }

    /// How many control-view children an element has (one round trip). Read-only.
    pub fn child_count(&self, id: &ElementId) -> Result<usize> {
        self.with_element(id, |uia, element, _| {
            let children = match element {
                Some(e) => uia.children_of(e, &uia.identity),
                None => uia.windows_of(id::pid_of(id)?, &uia.identity),
            };
            children.map(|c| c.len()).map_err(|e| self.err(&e, "count children"))
        })
    }

    /// The names of the UIA properties (from those this crate reads) the element supports,
    /// e.g. `Name`, `ValueValue`, `IsInvokePatternAvailable`. Read-only; one round trip.
    pub fn attribute_names(&self, id: &ElementId) -> Result<Vec<String>> {
        self.with_element(id, |uia, element, _| {
            let Some(element) = element else { return Ok(Vec::new()) };
            // SAFETY: plain COM call on live interfaces.
            let fresh = unsafe { element.BuildUpdatedCache(&uia.element) }
                .map_err(|e| self.err(&e, "read element"))?;
            Ok(uia::ELEMENT_PROPERTIES
                .iter()
                .filter(|&&p| com::cached(&fresh, p) != com::Value::None)
                .filter_map(|&p| uia::property_name(p).map(str::to_owned))
                .collect())
        })
    }

    /// Measure reading each of `attributes` (UIA property names such as `Name` or
    /// `BoundingRectangle`, see [`uia::property_name`]) on its own, averaged over `iterations`.
    /// Unknown names are reported unsupported without being timed. Read-only.
    pub fn profile_attributes(
        &self,
        id: &ElementId,
        attributes: &[&str],
        iterations: u32,
    ) -> Result<Vec<AttributeCost>> {
        let iterations = iterations.max(1);
        self.with_element(id, |_, element, _| {
            let Some(element) = element else {
                return Err(Error::Unsupported(
                    "the application element has no UI Automation properties".into(),
                ));
            };
            let mut costs = Vec::with_capacity(attributes.len());
            for &attribute in attributes {
                let Some(property) = uia::property_id(attribute) else {
                    costs.push(AttributeCost {
                        attribute: attribute.to_owned(),
                        supported: false,
                        mean: Duration::ZERO,
                    });
                    continue;
                };
                let mut supported = false;
                let started = Instant::now();
                for _ in 0..iterations {
                    // SAFETY: plain COM call on a live element.
                    let v = unsafe { element.GetCurrentPropertyValue(UIA_PROPERTY_ID(property)) }
                        .map_err(|e| self.err(&e, "profile attribute"))?;
                    supported |= com::decode(&v) != com::Value::None;
                }
                costs.push(AttributeCost {
                    attribute: attribute.to_owned(),
                    supported,
                    mean: started.elapsed() / iterations,
                });
            }
            Ok(costs)
        })
    }

    /// Measure reading `attributes` together in one cache request, averaged over `iterations`.
    pub fn profile_batch(&self, id: &ElementId, attributes: &[&str], iterations: u32) -> Result<Duration> {
        let iterations = iterations.max(1);
        self.with_element(id, |uia, element, _| {
            let Some(element) = element else {
                return Err(Error::Unsupported(
                    "the application element has no UI Automation properties".into(),
                ));
            };
            // SAFETY: plain COM calls on live interfaces.
            unsafe {
                let request =
                    uia.automation.CreateCacheRequest().map_err(|e| self.err(&e, "create cache request"))?;
                for p in attributes.iter().filter_map(|a| uia::property_id(a)) {
                    request.AddProperty(UIA_PROPERTY_ID(p)).map_err(|e| self.err(&e, "add property"))?;
                }
                let started = Instant::now();
                for _ in 0..iterations {
                    element.BuildUpdatedCache(&request).map_err(|e| self.err(&e, "profile batch"))?;
                }
                Ok(started.elapsed() / iterations)
            }
        })
    }

    /// Mint an id for an `IUIAutomationElement` obtained elsewhere. The id carries no path.
    ///
    /// # Safety
    /// `element` must be null or a valid `IUIAutomationElement*` for the duration of the call
    /// (it is AddRef'd, not adopted). The caller's object must be usable from the MTA.
    pub unsafe fn adopt_element(&self, element: *const std::ffi::c_void) -> Result<ElementId> {
        if element.is_null() {
            return Err(Error::InvalidArgument("null IUIAutomationElement".into()));
        }
        // SAFETY: guaranteed by the caller; `from_raw_borrowed` does not take ownership.
        let borrowed = unsafe {
            <IUIAutomationElement as ::windows::core::Interface>::from_raw_borrowed(
                &(element as *mut std::ffi::c_void),
            )
        }
        .ok_or_else(|| Error::InvalidArgument("not an IUIAutomationElement".into()))?
        .clone();
        let borrowed = Agile(borrowed);
        com::run_mta(|| {
            let uia = self.uia()?;
            // SAFETY: plain COM call on live interfaces.
            let fresh = unsafe { borrowed.BuildUpdatedCache(&uia.element) }
                .map_err(|e| self.err(&e, "read element"))?;
            let pid = com::process_id(&fresh);
            let (role, _) = uia::role_for(&com::props(&fresh), Context::Normal);
            Ok(self.mint_id(pid, &fresh, role, None))
        })
    }

    /// Hit-test within one application: the deepest element of `pid` at a global point,
    /// ignoring other applications' windows covering it (children are not populated).
    /// Descends from the process's top-level windows, one round trip per level.
    pub fn element_at_in_app(&self, pid: Pid, point: Point) -> Result<Element> {
        com::run_mta(|| {
            let uia = self.uia()?;
            self.admit(pid)?;
            let monitors = sys::monitors();
            let p = uia::to_physical_point(&monitors, point);
            let contains = |e: &IUIAutomationElement| com::props(e).bounds.is_some_and(|b| b.contains(p));
            let not_found = || Error::NotFound(format!("no element of {pid} at ({}, {})", point.x, point.y));
            let windows = uia.windows_of(pid, &uia.element).map_err(|e| self.err(&e, "list windows"))?;
            let mut current = windows.into_iter().find(|w| contains(w)).ok_or_else(not_found)?;
            for _ in 0..MAX_CLIMB {
                let children =
                    uia.children_of(&current, &uia.element).map_err(|e| self.err(&e, "hit-test"))?;
                match children.into_iter().rev().find(|c| contains(c)) {
                    Some(child) => current = child,
                    None => break,
                }
            }
            self.read_single(&uia, &current, None, Some(self.config.path_budget), &monitors)
        })
    }

    /// On Windows there is nothing to enable: Chromium and Electron build their UI Automation
    /// tree when a client asks. Returns a guard that restores nothing (`NotFound` if the
    /// process is not running).
    pub fn enable_enhanced_ui(&self, pid: Pid) -> Result<EnhancedUi> {
        if !sys::process_exists(pid) {
            return Err(Error::NotFound(format!("no running application with pid {pid}")));
        }
        Ok(EnhancedUi(()))
    }

    /// Give an id a path part if it has none, by finding out where its element sits.
    pub fn locate(&self, id: &ElementId) -> Result<ElementId> {
        if id::path_of(id.as_str()).is_some() {
            return Ok(id.clone());
        }
        let pid = id::pid_of(id)?;
        self.with_element(id, |uia, element, _| {
            let element = element.ok_or_else(|| Error::NotFound(format!("element {id} has no element")))?;
            // SAFETY: plain COM call on live interfaces.
            let fresh = unsafe { element.BuildUpdatedCache(&uia.element) }
                .map_err(|e| self.err(&e, "read element"))?;
            let deadline = Instant::now() + self.config.messaging_timeout;
            let path = self.climb(uia, pid, &fresh, deadline).ok_or_else(|| {
                Error::NotFound(format!("element {id} is not reachable from its application's windows"))
            })?;
            let context = self.context_of(uia, &fresh);
            let (role, _) = uia::role_for(&com::props(&fresh), context);
            Ok(self.mint_id(pid, &fresh, role, Some(&path)))
        })
    }

    /// The role context of an element read on its own: only menu items ask their parent.
    fn context_of(&self, uia: &Uia, element: &IUIAutomationElement) -> Context {
        if com::control_type(element) != control::MENU_ITEM {
            return Context::Normal;
        }
        // SAFETY: plain COM call on live interfaces.
        match unsafe { uia.walker.GetParentElementBuildCache(element, &uia.identity) } {
            Ok(parent) if com::control_type(&parent) == control::MENU_BAR => Context::MenuBar,
            _ => Context::Normal,
        }
    }

    /// Read one element (with its properties cached) with its actions and id.
    fn read_single(
        &self,
        uia: &Uia,
        element: &IUIAutomationElement,
        path: Option<&str>,
        climb: Option<Duration>,
        monitors: &[uia::Monitor],
    ) -> Result<Element> {
        let props = com::props(element);
        let pid = com::process_id(element);
        let context = self.context_of(uia, element);
        let mut out = props.to_element(
            context,
            |r| uia::to_logical_rect(monitors, r),
            true,
            self.config.max_value_chars,
        );
        let key = key_of(pid, element);
        let known = || {
            let registry = lock(&self.registry);
            let (slot, generation) = registry.lookup(&key)?;
            registry.note(slot, generation).and_then(id::path_of).map(str::to_owned)
        };
        let mut failed = None;
        let path = match path {
            Some(path) => Some(path.to_owned()),
            None => known().or_else(|| {
                let budget = climb?;
                let now = Instant::now();
                if lock(&self.registry).unplaced(&key, UNPLACED_RETRY, now) {
                    return None;
                }
                let found = self.climb(uia, pid, element, now + budget);
                failed = found.is_none().then_some(now);
                found
            }),
        };
        out.id = Some(self.mint_id(pid, element, &out.role, path.as_deref()));
        if let Some(at) = failed {
            lock(&self.registry).set_unplaced(&key, at);
        }
        Ok(out)
    }

    /// Find the child-index path of an element by walking up the control view to the
    /// desktop (two round trips per level), stopping early at an ancestor whose path is known.
    fn climb(
        &self,
        uia: &Uia,
        pid: Pid,
        element: &IUIAutomationElement,
        deadline: Instant,
    ) -> Option<String> {
        let mut indices: Vec<u32> = Vec::new();
        let mut current = element.clone();
        let desktop = com::runtime_id(&uia.root);
        for _ in 0..MAX_CLIMB {
            if !indices.is_empty() {
                let known = {
                    let registry = lock(&self.registry);
                    registry
                        .lookup(&key_of(pid, &current))
                        .and_then(|(slot, generation)| registry.note(slot, generation))
                        .and_then(id::path_of)
                        .map(str::to_owned)
                };
                if let Some(mut path) = known {
                    indices.reverse();
                    path.push_str(&id::join_path(&indices));
                    return Some(path);
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            let rid = com::runtime_id(&current);
            // SAFETY: plain COM call on live interfaces.
            let parent = unsafe { uia.walker.GetParentElementBuildCache(&current, &uia.identity) }.ok()?;
            let parent_rid = com::runtime_id(&parent);
            let at_top = parent_rid == desktop || com::native_window(&parent) == sys::desktop_window();
            let siblings = if at_top {
                uia.windows_of(pid, &uia.identity)
            } else {
                uia.children_of(&parent, &uia.identity)
            };
            let index = siblings.ok()?.iter().position(|s| com::runtime_id(s) == rid)?;
            indices.push(index as u32);
            if at_top {
                indices.reverse();
                return Some(id::join_path(&indices));
            }
            current = parent;
        }
        None
    }

    /// Follow a child-index path down from the process's top-level windows.
    fn resolve_path(
        &self,
        uia: &Uia,
        pid: Pid,
        role_hash: u16,
        path: &[u32],
    ) -> Result<IUIAutomationElement> {
        let stale = |why: &str| Error::StaleElement(format!("pid {pid} path {}: {why}", id::join_path(path)));
        let (&first, rest) = path.split_first().ok_or_else(|| stale("the application element"))?;
        let windows = uia.windows_of(pid, &uia.element).map_err(|e| self.err(&e, "resolve element path"))?;
        let mut current =
            windows.into_iter().nth(first as usize).ok_or_else(|| stale("window index out of range"))?;
        let mut parent_type = 0;
        for &index in rest {
            let children =
                uia.children_of(&current, &uia.element).map_err(|e| self.err(&e, "resolve element path"))?;
            parent_type = com::control_type(&current);
            current =
                children.into_iter().nth(index as usize).ok_or_else(|| stale("child index out of range"))?;
        }
        let context = if parent_type == control::MENU_BAR { Context::MenuBar } else { Context::Normal };
        let (role, _) = uia::role_for(&com::props(&current), context);
        if id::role_hash(role) != role_hash {
            return Err(stale("the path now leads to a different kind of element"));
        }
        Ok(current)
    }

    /// Run `op` on the element an id refers to (`None` for the synthetic application
    /// element): through the registry when it still knows the element, otherwise (or if that
    /// element has died) by re-resolving the id's path. Runs on an MTA thread.
    fn with_element<T: Send>(
        &self,
        id: &ElementId,
        op: impl Fn(&Uia, Option<&IUIAutomationElement>, Option<&str>) -> Result<T> + Sync,
    ) -> Result<T> {
        let parsed = id::parse(id)?;
        com::run_mta(|| {
            let uia = self.uia()?;
            self.admit(parsed.pid)?;
            let op = |element: Option<&IUIAutomationElement>, path: Option<&str>| {
                let result = op(&uia, element, path);
                match &result {
                    Err(Error::Timeout(..)) => {
                        self.breaker.record_hang(parsed.pid, Instant::now());
                    }
                    Ok(_) => self.breaker.record_answer(parsed.pid),
                    Err(_) => {}
                }
                result
            };
            let path = parsed.path.as_ref().map(|(_, indices)| id::join_path(indices));
            if let Some((slot, generation)) = parsed.handle {
                let known = lock(&self.registry).get(slot, generation).filter(|k| k.pid == parsed.pid);
                let element = known.and_then(|k| k.element.or_else(|| window_element(&uia, &k.rid)));
                if let Some(element) = element {
                    match op(Some(&element), path.as_deref()) {
                        Err(Error::StaleElement(_)) if parsed.path.is_some() => {
                            lock(&self.registry).remove(slot, generation);
                        }
                        Err(e @ Error::StaleElement(_)) => {
                            lock(&self.registry).remove(slot, generation);
                            return Err(e);
                        }
                        other => return other,
                    }
                }
            }
            match &parsed.path {
                Some((_, indices)) if indices.is_empty() => {
                    if !sys::process_exists(parsed.pid) {
                        return Err(Error::StaleElement(format!("application {} is gone", parsed.pid)));
                    }
                    op(None, path.as_deref())
                }
                Some((role_hash, indices)) => {
                    let element = self.resolve_path(&uia, parsed.pid, *role_hash, indices)?;
                    op(Some(&element), path.as_deref())
                }
                None => {
                    Err(Error::StaleElement(format!("element {id} is no longer known and carries no path")))
                }
            }
        })
    }

    /// Read an element afresh with its control patterns cached, for an action.
    fn for_action(
        &self,
        uia: &Uia,
        element: Option<&IUIAutomationElement>,
        what: &str,
    ) -> Result<(IUIAutomationElement, UiaProps)> {
        let element = element.ok_or_else(|| {
            Error::Unsupported(format!("{what}: the application element has no UI Automation counterpart"))
        })?;
        // SAFETY: plain COM call on live interfaces.
        let fresh = unsafe { element.BuildUpdatedCache(&uia.action) }.map_err(|e| self.err(&e, what))?;
        let props = com::props(&fresh);
        Ok((fresh, props))
    }

    /// A cached control pattern of an element read by [`for_action`](Self::for_action).
    fn pattern<T: ::windows::core::Interface>(
        &self,
        element: &IUIAutomationElement,
        id: i32,
        what: &str,
    ) -> Result<T> {
        // SAFETY: plain COM call; the pattern was cached by the action request.
        unsafe { element.GetCachedPatternAs::<T>(UIA_PATTERN_ID(id)) }.map_err(|e| self.err(&e, what))
    }

    fn press(&self, element: &IUIAutomationElement, props: &UiaProps) -> Result<()> {
        use uia::pattern as p;
        let plan = uia::press_plan(props.patterns, !props.default_action.is_empty());
        let step = plan.first().ok_or_else(|| Error::Unsupported("this element cannot be pressed".into()))?;
        let what = "press";
        // SAFETY (all arms): plain COM calls on patterns cached for this element.
        unsafe {
            match step {
                PressStep::Invoke => {
                    self.pattern::<IUIAutomationInvokePattern>(element, p::INVOKE, what)?.Invoke()
                }
                PressStep::Toggle => {
                    self.pattern::<IUIAutomationTogglePattern>(element, p::TOGGLE, what)?.Toggle()
                }
                PressStep::Select => self
                    .pattern::<IUIAutomationSelectionItemPattern>(element, p::SELECTION_ITEM, what)?
                    .Select(),
                PressStep::ExpandCollapse => {
                    let pattern = self.pattern::<IUIAutomationExpandCollapsePattern>(
                        element,
                        p::EXPAND_COLLAPSE,
                        what,
                    )?;
                    if props.expand_state == Some(ExpandCollapseState_Collapsed.0) {
                        pattern.Expand()
                    } else {
                        pattern.Collapse()
                    }
                }
                PressStep::DefaultAction => self
                    .pattern::<IUIAutomationLegacyIAccessiblePattern>(element, p::LEGACY_IACCESSIBLE, what)?
                    .DoDefaultAction(),
            }
        }
        .map_err(|e| self.err(&e, what))
    }

    fn step_range(&self, element: &IUIAutomationElement, up: bool) -> Result<()> {
        let what = if up { "increment" } else { "decrement" };
        let range: IUIAutomationRangeValuePattern = self.pattern(element, uia::pattern::RANGE_VALUE, what)?;
        // SAFETY: plain COM calls on a live pattern.
        unsafe {
            let value = range.CurrentValue().map_err(|e| self.err(&e, what))?;
            let small = range.CurrentSmallChange().unwrap_or(1.0);
            let step = if small > 0.0 { small } else { 1.0 };
            let (min, max) =
                (range.CurrentMinimum().unwrap_or(f64::MIN), range.CurrentMaximum().unwrap_or(f64::MAX));
            let next = if up { value + step } else { value - step };
            range.SetValue(next.clamp(min.min(max), max.max(min))).map_err(|e| self.err(&e, what))
        }
    }
}

impl ChangeSource for AxBackend {
    fn subscribe(&self, pid: Pid, mask: ChangeMask) -> Result<ChangeSubscription> {
        self.watch(pid, mask)
    }
}

impl Accessibility for AxBackend {
    /// UI Automation needs no permission: `true` whenever it can be created.
    fn is_trusted(&self) -> bool {
        com::run_mta(|| self.uia().is_ok())
    }

    fn tree(&self, options: &TreeOptions) -> Result<Tree> {
        self.tree_shared(options).map(Arc::unwrap_or_clone)
    }

    fn element_at(&self, point: Point) -> Result<Element> {
        com::run_mta(|| {
            let uia = self.uia()?;
            let monitors = sys::monitors();
            let p = sys::point(uia::to_physical_point(&monitors, point));
            // SAFETY: plain COM call on live interfaces.
            let element = unsafe { uia.automation.ElementFromPointBuildCache(p, &uia.element) }.map_err(
                |e| match self.err(&e, "hit-test") {
                    e @ (Error::PermissionDenied(_) | Error::Timeout(..)) => e,
                    _ => Error::NotFound(format!("no accessibility element at ({}, {})", point.x, point.y)),
                },
            )?;
            self.read_single(&uia, &element, None, Some(self.config.path_budget), &monitors)
        })
    }

    fn focused_element(&self) -> Result<Element> {
        com::run_mta(|| {
            let uia = self.uia()?;
            // SAFETY: plain COM call on live interfaces.
            let element = unsafe { uia.automation.GetFocusedElementBuildCache(&uia.element) }.map_err(
                |e| match self.err(&e, "read focused element") {
                    e @ (Error::PermissionDenied(_) | Error::Timeout(..)) => e,
                    e => Error::NotFound(format!("no focused element ({e})")),
                },
            )?;
            self.read_single(&uia, &element, None, Some(self.config.path_budget), &sys::monitors())
        })
    }

    fn element(&self, id: &ElementId) -> Result<Element> {
        let pid = id::pid_of(id)?;
        self.with_element(id, |uia, element, path| match element {
            None => {
                let mut app = Element::new("AXApplication");
                let name = sys::process_name(pid);
                app.title = (!name.is_empty()).then_some(name);
                app.id = Some(id.clone());
                Ok(app)
            }
            Some(element) => {
                // SAFETY: plain COM call on live interfaces.
                let fresh = unsafe { element.BuildUpdatedCache(&uia.element) }
                    .map_err(|e| self.err(&e, "read element"))?;
                self.read_single(uia, &fresh, path, None, &sys::monitors())
            }
        })
    }

    /// Accepts the names [`Element::actions`] lists (`AXPress`, `AXToggle`, `AXExpand`,
    /// `AXCollapse`, `AXPick`, `AXScrollToVisible`, `AXIncrement`, `AXDecrement`, `AXRaise`)
    /// and UIA-style names (`invoke`, `select`, `scrollIntoView`, …); see [`UiaAction::parse`].
    /// `AXPress` uses Invoke, else Toggle, else SelectionItem.Select, else ExpandCollapse,
    /// else the legacy default action.
    fn perform_action(&self, id: &ElementId, action: &str) -> Result<()> {
        if action.is_empty() {
            return Err(Error::InvalidArgument("empty accessibility action name".into()));
        }
        let parsed = UiaAction::parse(action)
            .ok_or_else(|| Error::Unsupported(format!("{action} is not an action UI Automation offers")))?;
        use uia::pattern as p;
        self.with_element(id, |uia, element, _| {
            let (element, props) = self.for_action(uia, element, action)?;
            let what = action;
            let has = |pattern| props.patterns.contains(pattern);
            let unsupported = || Error::Unsupported(format!("element {id} does not support {action}"));
            // SAFETY (all arms): plain COM calls on patterns cached for this element.
            let result = unsafe {
                match parsed {
                    UiaAction::Press => return self.press(&element, &props),
                    UiaAction::Toggle if has(uia::Patterns::TOGGLE) => {
                        self.pattern::<IUIAutomationTogglePattern>(&element, p::TOGGLE, what)?.Toggle()
                    }
                    UiaAction::Expand | UiaAction::ShowMenu if has(uia::Patterns::EXPAND_COLLAPSE) => self
                        .pattern::<IUIAutomationExpandCollapsePattern>(&element, p::EXPAND_COLLAPSE, what)?
                        .Expand(),
                    UiaAction::Collapse if has(uia::Patterns::EXPAND_COLLAPSE) => self
                        .pattern::<IUIAutomationExpandCollapsePattern>(&element, p::EXPAND_COLLAPSE, what)?
                        .Collapse(),
                    UiaAction::Select if has(uia::Patterns::SELECTION_ITEM) => self
                        .pattern::<IUIAutomationSelectionItemPattern>(&element, p::SELECTION_ITEM, what)?
                        .Select(),
                    UiaAction::ScrollIntoView if has(uia::Patterns::SCROLL_ITEM) => self
                        .pattern::<IUIAutomationScrollItemPattern>(&element, p::SCROLL_ITEM, what)?
                        .ScrollIntoView(),
                    UiaAction::Increment | UiaAction::Decrement
                        if has(uia::Patterns::RANGE_VALUE) && !props.range_read_only =>
                    {
                        return self.step_range(&element, parsed == UiaAction::Increment);
                    }
                    UiaAction::Raise | UiaAction::Focus => element.SetFocus(),
                    UiaAction::DefaultAction if has(uia::Patterns::LEGACY) => self
                        .pattern::<IUIAutomationLegacyIAccessiblePattern>(
                            &element,
                            p::LEGACY_IACCESSIBLE,
                            what,
                        )?
                        .DoDefaultAction(),
                    _ => return Err(unsupported()),
                }
            };
            result.map_err(|e| self.err(&e, what))
        })
    }

    /// Writes the element's value: the Value pattern for text, RangeValue for numbers
    /// (sliders, spinners), Toggle for checkboxes (`true`/`false`/`1`/`0`), SelectionItem for
    /// radio buttons and tabs, else the legacy `IAccessible` value. `Unsupported` when none
    /// applies or the value is read-only.
    fn set_value(&self, id: &ElementId, value: &str) -> Result<()> {
        use uia::{pattern as p, Patterns};
        self.with_element(id, |uia, element, _| {
            let (element, props) = self.for_action(uia, element, "set value")?;
            let what = "set value";
            let has = |pattern| props.patterns.contains(pattern);
            // SAFETY (all branches): plain COM calls on patterns cached for this element.
            unsafe {
                if has(Patterns::VALUE) && !props.value_read_only {
                    let pattern: IUIAutomationValuePattern = self.pattern(&element, p::VALUE, what)?;
                    return pattern.SetValue(&com::bstr(value)).map_err(|e| self.err(&e, what));
                }
                if has(Patterns::RANGE_VALUE) && !props.range_read_only {
                    let TypedValue::Float(number) = parse_for_kind(ValueKind::Float, value)? else {
                        unreachable!("parse_for_kind(Float) yields a float")
                    };
                    let pattern: IUIAutomationRangeValuePattern =
                        self.pattern(&element, p::RANGE_VALUE, what)?;
                    return pattern.SetValue(number).map_err(|e| self.err(&e, what));
                }
                if has(Patterns::TOGGLE) {
                    let want = match parse_for_kind(ValueKind::Int, value)? {
                        TypedValue::Int(i) => i.clamp(0, 2) as i32,
                        _ => {
                            return Err(Error::InvalidArgument(format!(
                                "cannot set a toggle state from {value:?}"
                            )))
                        }
                    };
                    let pattern: IUIAutomationTogglePattern = self.pattern(&element, p::TOGGLE, what)?;
                    // Toggling cycles off → on (→ indeterminate); at most three steps reach any state.
                    for _ in 0..3 {
                        let state = pattern.CurrentToggleState().map_err(|e| self.err(&e, what))?;
                        if state.0 == want {
                            return Ok(());
                        }
                        pattern.Toggle().map_err(|e| self.err(&e, what))?;
                    }
                    let state = pattern.CurrentToggleState().map_err(|e| self.err(&e, what))?;
                    return if state.0 == want {
                        Ok(())
                    } else {
                        Err(Error::Unsupported(format!("element {id} cannot reach toggle state {want}")))
                    };
                }
                if has(Patterns::SELECTION_ITEM) {
                    let TypedValue::Bool(on) = parse_for_kind(ValueKind::Bool, value)? else {
                        unreachable!("parse_for_kind(Bool) yields a bool")
                    };
                    let pattern: IUIAutomationSelectionItemPattern =
                        self.pattern(&element, p::SELECTION_ITEM, what)?;
                    let result = if on { pattern.Select() } else { pattern.RemoveFromSelection() };
                    return result.map_err(|e| self.err(&e, what));
                }
                if has(Patterns::LEGACY) && !has(Patterns::VALUE) && !has(Patterns::RANGE_VALUE) {
                    let pattern: IUIAutomationLegacyIAccessiblePattern =
                        self.pattern(&element, p::LEGACY_IACCESSIBLE, what)?;
                    return pattern
                        .SetValue(&::windows::core::HSTRING::from(value))
                        .map_err(|e| self.err(&e, what));
                }
            }
            Err(Error::Unsupported(format!("the value of element {id} is read-only")))
        })
    }

    fn focus(&self, id: &ElementId) -> Result<()> {
        self.with_element(id, |_, element, _| {
            let element = element
                .ok_or_else(|| Error::Unsupported(format!("element {id} cannot take keyboard focus")))?;
            // SAFETY: plain COM call on a live element.
            unsafe { element.SetFocus() }.map_err(|e| match self.err(&e, "set focus") {
                Error::Unsupported(_) | Error::InvalidArgument(_) => {
                    Error::Unsupported(format!("element {id} cannot take keyboard focus"))
                }
                e => e,
            })
        })
    }

    /// Decoded from the id itself: no lookup and no IPC.
    fn element_pid(&self, id: &ElementId) -> Result<Option<Pid>> {
        id::pid_of(id).map(Some)
    }
}

impl Drop for AxBackend {
    fn drop(&mut self) {
        lock(&self.events).take();
    }
}
