//! The macOS backend: [`AxBackend`] over `AXUIElement`.

mod attrs;
mod cache;
mod observer;
mod source;
mod sys;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cu_core::{
    Accessibility, Element, ElementId, Error, Permission, Pid, Point, Result, Tree, TreeOptions, TreeTarget,
    WindowId,
};
use objc2_core_foundation::{CFArray, CFBoolean, CFNumber, CFRetained, CFString, CFType};

use crate::breaker::Breaker;
use crate::change::{ChangeCallback, ChangeEvent, ChangeHub, ChangeMask, ChangeSource, ChangeSubscription};
use crate::config::{RoleClass, SnapshotSource, SnapshotStats};
use crate::diff::{self, TreeDelta, TreeDiff};
use crate::error::{ax_error, code};
use crate::registry::Registry;
use crate::value::{parse_for_kind, AxValue, TypedValue};
use crate::walk::{self, WalkParams, Walked};
use crate::{id, AttributeCost, AxConfig};

use attrs::{decode_into, element_list, names, requests, Geometry};
use cache::{CacheEntry, CacheKey, CACHE_ENTRIES};
use observer::ChangeTracker;
use source::AxSource;
use sys::{AxCode, AxElement};

fn is_own_process(pid: Pid) -> bool {
    u32::try_from(pid).is_ok_and(|p| p == std::process::id())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How far up `AXParent` an element is followed to find where it sits.
const MAX_CLIMB: usize = 64;
/// After failing to find where an element sits, how long `element_at` / `focused_element` give
/// it an id without a path instead of trying again.
const UNPLACED_RETRY: Duration = Duration::from_secs(5);

/// A resolved [`TreeTarget`].
struct Target {
    pid: Pid,
    root: AxElement,
    /// Id path of `root` below the application element, when known.
    root_path: Option<String>,
    window: Option<u32>,
    /// Application name, when resolving the target already revealed it.
    app_name: Option<String>,
}

/// Accessibility backend over the `AXUIElement` API. See the [crate docs](crate).
///
/// Cheap to share: every method takes `&self` and may be called from any thread.
///
/// The exception is requests about **this process's own** elements: AppKit answers those
/// synchronously on the calling thread, and AppKit is main-thread-only. Call from the main
/// thread when targeting your own process. Other processes are answered over IPC, from any
/// thread.
pub struct AxBackend {
    config: AxConfig,
    system: AxElement,
    registry: Arc<Mutex<Registry<AxElement>>>,
    trusted: AtomicBool,
    hub: Arc<ChangeHub>,
    tracker: ChangeTracker,
    cache: Mutex<Vec<CacheEntry>>,
    /// The last snapshot handed out per target, for [`AxBackend::tree_delta`].
    previous: Mutex<Vec<(CacheKey, Arc<Tree>)>>,
    breaker: Breaker,
    /// Mean fetch time last measured per application, to size the next walk's thread pool.
    latency: Mutex<HashMap<Pid, Duration>>,
    /// Applications found not to support `AXFrame`.
    legacy_geometry: Mutex<HashSet<Pid>>,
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

impl AxBackend {
    /// A backend with [`AxConfig::default`].
    pub fn new() -> Self {
        Self::with_config(AxConfig::default())
    }

    /// Creating a backend never prompts for permission and performs no IPC.
    ///
    /// It does set this process's default accessibility messaging timeout to
    /// [`AxConfig::messaging_timeout`].
    pub fn with_config(config: AxConfig) -> Self {
        let system = AxElement::system_wide();
        system.set_messaging_timeout(config.messaging_timeout.as_secs_f32());
        // Seed slot generations unpredictably so ids from an earlier process do not resolve
        // through this registry by accident; they fall back to their path instead.
        let seed = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0x9e37_79b9, |d| d.subsec_nanos())
            ^ std::process::id().rotate_left(16);
        let registry = Arc::new(Mutex::new(Registry::new(config.registry_capacity, seed)));
        let hub = Arc::new(ChangeHub::new());
        Self {
            tracker: ChangeTracker::new(hub.clone(), registry.clone()),
            registry,
            hub,
            breaker: Breaker::new(
                config.breaker_threshold,
                config.breaker_cooldown,
                config.breaker_max_cooldown,
            ),
            config,
            system,
            trusted: AtomicBool::new(false),
            cache: Mutex::new(Vec::new()),
            previous: Mutex::new(Vec::new()),
            latency: Mutex::new(HashMap::new()),
            legacy_geometry: Mutex::new(HashSet::new()),
        }
    }

    pub fn config(&self) -> &AxConfig {
        &self.config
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

    /// Like [`Accessibility::tree`], but returns the snapshot behind an `Arc`. With the
    /// snapshot cache enabled a cache hit is then a reference-count bump instead of a deep copy.
    pub fn tree_shared(&self, options: &TreeOptions) -> Result<Arc<Tree>> {
        self.tree_with_stats(options).map(|(tree, _)| tree)
    }

    /// [`tree_shared`](Self::tree_shared), plus where the snapshot came from (a walk, the
    /// cache, or a cached snapshot with the changed subtrees re-read) and what that cost.
    pub fn tree_with_stats(&self, options: &TreeOptions) -> Result<(Arc<Tree>, SnapshotStats)> {
        match options.target {
            TreeTarget::App(pid) => self.ensure_trusted_for(pid)?,
            TreeTarget::FocusedApp => self.ensure_trusted()?,
            TreeTarget::Window(_) => {} // checked once the owning process is known
        }
        let started = Instant::now();
        let deadline =
            (options.timeout_ms > 0).then(|| started + Duration::from_millis(u64::from(options.timeout_ms)));
        let target = self.resolve_target(options.target)?;
        self.admit(target.pid)?;

        let key = CacheKey::new(target.pid, target.window, options);
        let watched = self.config.cache_max_age.and_then(|max_age| {
            Some((max_age, self.tracker.watch(target.pid, &AxElement::application(target.pid))?))
        });
        if let Some((max_age, watched)) = &watched {
            let hit = lock(&self.cache)
                .iter()
                .find(|e| e.key == key && e.taken.elapsed() <= *max_age)
                .map(|e| (e.tree.clone(), e.changes, e.taken));
            if let Some((tree, changes, taken)) = hit.filter(|_| sys::process_exists(target.pid)) {
                let (newest, events) = watched.since(changes);
                match events {
                    Some(events) if events.is_empty() => {
                        let stats = SnapshotStats {
                            elapsed: started.elapsed(),
                            ..SnapshotStats::of(SnapshotSource::Cached)
                        };
                        return Ok((tree, stats));
                    }
                    // Something changed: re-read just those parts, if the snapshot is one that
                    // can be patched and the notifications say enough.
                    Some(events) if !tree.truncated && options.max_nodes.is_none() => {
                        let params =
                            self.walk_params(target.pid, target.root_path.clone(), options, deadline);
                        if let Some((root, patched)) = self.patch(target.pid, &tree, &events, &params)? {
                            let tree = Arc::new(Tree {
                                pid: tree.pid,
                                app_name: tree.app_name.clone(),
                                root,
                                truncated: patched.truncated,
                            });
                            self.store(CacheEntry { key, changes: newest, taken, tree: tree.clone() });
                            self.breaker.record_answer(target.pid);
                            let stats = SnapshotStats {
                                walk: patched.stats,
                                elapsed: started.elapsed(),
                                subtrees: patched.subtrees,
                                nodes: patched.nodes,
                                ..SnapshotStats::of(SnapshotSource::Patched)
                            };
                            return Ok((tree, stats));
                        }
                    }
                    _ => {}
                }
            }
        }

        // Read the notification count before walking, so a change during the walk is seen as
        // one that happened after the snapshot.
        let changes = watched.as_ref().map(|(_, w)| w.count());
        let walked = self.walk_from(target.pid, &target.root, target.root_path.clone(), options, deadline)?;
        let app_name = match target.app_name {
            Some(name) => name,
            None if walked.root.role == "AXApplication" => walked.root.title.clone().unwrap_or_default(),
            None => self.app_name(target.pid),
        };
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
    }

    /// A snapshot together with what changed since the previous `tree_delta` call for the same
    /// target and limits. The first call for a target returns no diff.
    ///
    /// This composes with the snapshot cache: with [`AxConfig::cache_max_age`] set, the new
    /// snapshot is itself produced by re-reading only what the application reported as changed.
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

    /// The walker parameters for a snapshot of `pid` with these options.
    fn walk_params(
        &self,
        pid: Pid,
        root_path: Option<String>,
        options: &TreeOptions,
        deadline: Option<Instant>,
    ) -> WalkParams {
        // Requests about our own process are served on the calling thread by AppKit, which is
        // not thread-safe; only cross-process walks (real IPC) may fan out.
        let own = is_own_process(pid);
        WalkParams {
            max_depth: options.max_depth,
            max_nodes: options.max_nodes,
            deadline,
            visible_only: options.visible_only,
            screens: if options.visible_only { sys::screens() } else { Vec::new() },
            threads: if own { 1 } else { self.config.effective_threads() },
            root_path,
            hang_threshold: Some(self.config.messaging_timeout.mul_f32(0.8)),
            adaptive: self.config.threads == 0,
            expected_latency: lock(&self.latency).get(&pid).copied(),
            phases: self.config.phases,
            ..WalkParams::default()
        }
    }

    /// Walk the tree below `root`, an element of process `pid`.
    fn walk_from(
        &self,
        pid: Pid,
        root: &AxElement,
        root_path: Option<String>,
        options: &TreeOptions,
        deadline: Option<Instant>,
    ) -> Result<Walked> {
        let mut params = self.walk_params(pid, root_path, options, deadline);
        let mut source = self.source(pid, options.visible_only);
        // A walk that may be cut short reads what the user is looking at first.
        if self.config.prioritise && (deadline.is_some() || options.max_nodes.is_some()) {
            let focus = self.focus_of(pid);
            params.prioritise = true;
            params.focus = focus.point;
            source.focus_window = focus.window;
            source.main_window = focus.main_window;
        }
        let walked = walk::walk(&source, root.clone(), &params);
        if source.frames.unsupported() {
            lock(&self.legacy_geometry).insert(pid);
        }
        match &walked {
            Ok(w) if w.hung => {
                self.breaker.record_hang(pid, Instant::now());
            }
            Ok(w) => {
                self.breaker.record_answer(pid);
                if let Some(mean) = w.stats.mean_fetch().filter(|_| w.stats.fetches >= 8) {
                    let mut latency = lock(&self.latency);
                    if latency.len() > 256 {
                        latency.clear();
                    }
                    // Smooth, so one odd walk does not flip the thread count back and forth.
                    let smoothed = latency.get(&pid).map_or(mean, |old| (*old * 3 + mean) / 4);
                    latency.insert(pid, smoothed);
                }
            }
            Err(Error::Timeout(..)) if sys::process_exists(pid) => {
                self.breaker.record_hang(pid, Instant::now());
            }
            Err(_) => {}
        }
        walked.map_err(|e| match e {
            // A dead pid answers like a dead element; say what actually happened.
            Error::StaleElement(_) | Error::Timeout(..) if !sys::process_exists(pid) => {
                Error::NotFound(format!("no running application with pid {pid}"))
            }
            e => e,
        })
    }

    /// The walker source for elements of `pid`.
    fn source(&self, pid: Pid, visible_only: bool) -> AxSource<'_> {
        AxSource {
            backend: self,
            pid,
            visible_only,
            focus_window: None,
            main_window: None,
            geometry: self.geometry(pid),
            frames: source::FrameStats::default(),
        }
    }

    /// How frames are asked of `pid`: `AXFrame`, unless a walk found it does not have it.
    fn geometry(&self, pid: Pid) -> Geometry {
        if !self.config.frame_attribute || lock(&self.legacy_geometry).contains(&pid) {
            Geometry::PositionAndSize
        } else {
            Geometry::Frame
        }
    }

    /// An element's frame from `AXPosition` and `AXSize` (one round trip).
    fn frame_of(&self, element: &AxElement) -> Option<cu_core::Rect> {
        let values = element.copy_multiple(names().frame.as_ref()).ok()?;
        attrs::frame_from(sys::item(&values, 0), sys::item(&values, 1))
    }

    /// Read every attribute of one element (no children), in whichever geometry its
    /// application supports.
    fn read_attributes(
        &self,
        element: &AxElement,
        max_value_chars: Option<usize>,
    ) -> std::result::Result<Element, AxCode> {
        let pid = element.pid().unwrap_or(0);
        let request = &requests(self.geometry(pid)).node.bare;
        let values = element.copy_multiple(request.names())?;
        let mut out = Element::new("");
        decode_into(request, &values, &mut out, max_value_chars);
        if out.frame.is_none() && out.role != "AXApplication" && request.attrs().contains(&attrs::Attr::Frame)
        {
            out.frame = self.frame_of(element);
        }
        Ok(out)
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

    /// Subscribe to accessibility notifications of an application: value, focus, window,
    /// layout and lifetime changes, each carrying the id of the element it is about.
    ///
    /// Registers an `AXObserver` for the application on first use (kept for the life of this
    /// backend) and delivers from a dedicated thread. Needs the Accessibility permission for
    /// other applications; `Error::Unsupported` if the application accepts no observer.
    pub fn watch(&self, pid: Pid, mask: ChangeMask) -> Result<ChangeSubscription> {
        self.observe(pid)?;
        Ok(self.hub.subscribe(Some(pid), mask))
    }

    /// Like [`watch`](Self::watch), but runs `callback` on the observer thread for every
    /// matching notification until the returned guard is dropped. Keep the callback short and
    /// do not call back into this backend from it.
    pub fn on_change(
        &self,
        pid: Pid,
        mask: ChangeMask,
        callback: impl Fn(&ChangeEvent) + Send + Sync + 'static,
    ) -> Result<ChangeCallback> {
        self.observe(pid)?;
        Ok(self.hub.on_change(Some(pid), mask, callback))
    }

    /// How many notifications `pid` has posted since this backend started observing it, or
    /// `None` if it is not being observed. One atomic load.
    pub fn change_count(&self, pid: Pid) -> Option<u64> {
        self.tracker.watched(pid).map(|w| w.count())
    }

    fn observe(&self, pid: Pid) -> Result<()> {
        self.ensure_trusted_for(pid)?;
        if !sys::process_exists(pid) {
            return Err(Error::NotFound(format!("no running application with pid {pid}")));
        }
        match self.tracker.watch(pid, &AxElement::application(pid)) {
            Some(_) => Ok(()),
            None => Err(Error::Unsupported(format!(
                "application {pid} accepts no accessibility observer (no notification could be registered)"
            ))),
        }
    }

    /// The application's focused window, main window and the point the user is working at
    /// (the centre of the focused element, else of the focused window). Two round trips.
    fn focus_of(&self, pid: Pid) -> Focus {
        let app = AxElement::application(pid);
        app.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
        let Ok(values) = app.copy_multiple(names().app_focus.as_ref()) else { return Focus::default() };
        let window = attrs::element_at(&values, 0);
        let main_window = attrs::element_at(&values, 1);
        let centre = |element: &AxElement| {
            let values = element.copy_multiple(names().frame.as_ref()).ok()?;
            attrs::frame_from(sys::item(&values, 0), sys::item(&values, 1)).map(|f| f.center())
        };
        let point = attrs::element_at(&values, 2)
            .as_ref()
            .and_then(centre)
            .or_else(|| window.as_ref().and_then(centre));
        Focus { window, main_window, point }
    }

    /// The name of an application, read from its application element.
    fn app_name(&self, pid: Pid) -> String {
        AxElement::application(pid)
            .copy_attribute(&names().title)
            .ok()
            .and_then(|v| sys::decode(&v))
            .map(AxValue::into_string)
            .unwrap_or_default()
    }

    /// Snapshot the subtree below one element instead of a whole application or window.
    ///
    /// `options.target` is ignored; depth, node and time limits and `visible_only` apply, with
    /// depth counted from `root`. Culling only knows the clip rectangles inside the subtree:
    /// something scrolled out of a container *above* `root` is still reported. Ids in the
    /// result carry a path when `root`'s id does.
    pub fn subtree(&self, root: &ElementId, options: &TreeOptions) -> Result<Tree> {
        let pid = id::pid_of(root)?;
        let deadline = (options.timeout_ms > 0)
            .then(|| Instant::now() + Duration::from_millis(u64::from(options.timeout_ms)));
        let walked = self.with_element(root, |element, path| {
            self.walk_from(pid, element, path.map(str::to_owned), options, deadline)
        })?;
        Ok(Tree { pid, app_name: self.app_name(pid), root: walked.root, truncated: walked.truncated })
    }

    /// How many children an element reports, without transferring them (one cheap round
    /// trip, however long the list is). Read-only.
    pub fn child_count(&self, id: &ElementId) -> Result<usize> {
        self.with_element(id, |element, _| {
            element.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
            match element.value_count(&names().children) {
                Ok(count) => Ok(count),
                Err(code::NO_VALUE | code::ATTRIBUTE_UNSUPPORTED) => Ok(0),
                Err(c) => Err(self.error(c, "count children")),
            }
        })
    }

    /// The names of every attribute an element supports. Read-only; one round trip.
    pub fn attribute_names(&self, id: &ElementId) -> Result<Vec<String>> {
        self.with_element(id, |element, _| {
            element.attribute_names().map_err(|c| self.error(c, "read attribute names"))
        })
    }

    /// Measure what reading attributes of one element costs: each of `attributes` on its own,
    /// averaged over `iterations` reads. Read-only. This is the tool for finding out where an
    /// application spends its time answering — the walker's attribute sets were chosen with it.
    pub fn profile_attributes(
        &self,
        id: &ElementId,
        attributes: &[&str],
        iterations: u32,
    ) -> Result<Vec<AttributeCost>> {
        let iterations = iterations.max(1);
        self.with_element(id, |element, _| {
            element.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
            let mut costs = Vec::with_capacity(attributes.len());
            for attribute in attributes {
                let name = CFString::from_str(attribute);
                let mut supported = false;
                let started = Instant::now();
                for _ in 0..iterations {
                    match element.copy_attribute(&name) {
                        Ok(_) | Err(code::NO_VALUE) => supported = true,
                        Err(code::ATTRIBUTE_UNSUPPORTED) => {}
                        Err(c) => return Err(self.error(c, "profile attribute")),
                    }
                }
                costs.push(AttributeCost {
                    attribute: (*attribute).to_owned(),
                    supported,
                    mean: started.elapsed() / iterations,
                });
            }
            Ok(costs)
        })
    }

    /// Measure reading `attributes` of one element together in a single batched request,
    /// averaged over `iterations`. Read-only.
    pub fn profile_batch(&self, id: &ElementId, attributes: &[&str], iterations: u32) -> Result<Duration> {
        let iterations = iterations.max(1);
        let strings: Vec<CFRetained<CFString>> = attributes.iter().map(|a| CFString::from_str(a)).collect();
        let refs: Vec<&CFString> = strings.iter().map(|s| &**s).collect();
        let request = CFArray::from_objects(&refs);
        self.with_element(id, |element, _| {
            element.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
            let started = Instant::now();
            for _ in 0..iterations {
                element.copy_multiple(request.as_ref()).map_err(|c| self.error(c, "profile batch"))?;
            }
            Ok(started.elapsed() / iterations)
        })
    }

    /// Mint an id for an `AXUIElementRef` obtained elsewhere (an embedding application that
    /// already holds one, or AppKit's own element for a view in this process). The element is
    /// retained by the id registry like any other; the id carries no path.
    ///
    /// # Safety
    /// `element` must be null or point to a live CoreFoundation object for the duration of the
    /// call. Anything that is not an `AXUIElement` is rejected with `Error::InvalidArgument`.
    pub unsafe fn adopt_element(&self, element: *const std::ffi::c_void) -> Result<ElementId> {
        // SAFETY: guaranteed by the caller.
        let element = unsafe { AxElement::from_borrowed_raw(element) }
            .ok_or_else(|| Error::InvalidArgument("not an AXUIElement reference".into()))?;
        let pid = element.pid().map_err(|c| self.error(c, "read element pid"))?;
        self.ensure_trusted_for(pid)?;
        let handle = lock(&self.registry).intern(&element);
        Ok(id::encode(pid, Some(handle), None))
    }

    /// Hit-test within one application: the deepest element of `pid` at a global point
    /// (children are not populated). Unlike [`Accessibility::element_at`] this ignores other
    /// applications' windows covering the point.
    pub fn element_at_in_app(&self, pid: Pid, point: Point) -> Result<Element> {
        self.ensure_trusted_for(pid)?;
        let app = AxElement::application(pid);
        app.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
        let element =
            app.element_at(point.x as f32, point.y as f32).map_err(|c| self.hit_test_error(c, point))?;
        self.read_single(&element, None, Some(self.config.path_budget))
    }

    fn hit_test_error(&self, code: AxCode, point: Point) -> Error {
        match code {
            code::NO_VALUE | code::FAILURE | code::ILLEGAL_ARGUMENT => {
                Error::NotFound(format!("no accessibility element at ({}, {})", point.x, point.y))
            }
            c => self.error(c, "hit-test"),
        }
    }

    /// Ask an Electron / Chromium application to build its accessibility tree, which such apps
    /// skip until an assistive client announces itself.
    ///
    /// Sets `AXManualAccessibility` (Electron) on the application element, or failing that
    /// `AXEnhancedUserInterface` (Chromium, and what VoiceOver sets). The attribute is restored
    /// when the returned guard is dropped. **This writes to the target application**, so it is
    /// strictly opt-in; the tree usually takes a moment to appear after enabling.
    pub fn enable_enhanced_ui(&self, pid: Pid) -> Result<EnhancedUi> {
        self.ensure_trusted_for(pid)?;
        if !sys::process_exists(pid) {
            return Err(Error::NotFound(format!("no running application with pid {pid}")));
        }
        let app = AxElement::application(pid);
        let on: &CFType = CFBoolean::new(true).as_ref();
        let mut last = code::ATTRIBUTE_UNSUPPORTED;
        for attribute in ["AXManualAccessibility", "AXEnhancedUserInterface"] {
            let name = CFString::from_static_str(attribute);
            let already_on =
                app.copy_attribute(&name).ok().and_then(|v| sys::decode(&v)).and_then(|v| v.as_bool())
                    == Some(true);
            if already_on {
                return Ok(EnhancedUi { app, attribute, restore: false });
            }
            match app.set_attribute(&name, on) {
                Ok(()) => return Ok(EnhancedUi { app, attribute, restore: true }),
                Err(e) => last = e,
            }
        }
        Err(self.error(last, "enable enhanced accessibility"))
    }

    fn ensure_trusted(&self) -> Result<()> {
        if self.trusted.load(Ordering::Relaxed) {
            return Ok(());
        }
        if sys::is_trusted() {
            self.trusted.store(true, Ordering::Relaxed);
            Ok(())
        } else {
            Err(Error::PermissionDenied(Permission::Accessibility))
        }
    }

    /// A process may always inspect its own elements; anything else needs the permission.
    fn ensure_trusted_for(&self, pid: Pid) -> Result<()> {
        if is_own_process(pid) {
            Ok(())
        } else {
            self.ensure_trusted()
        }
    }

    /// Convert an `AXError`, recognising a permission that was revoked while running (which
    /// can surface as "cannot complete" rather than "API disabled").
    fn error(&self, code: AxCode, what: &str) -> Error {
        if code == code::API_DISABLED || (code == code::CANNOT_COMPLETE && !sys::is_trusted()) {
            self.trusted.store(false, Ordering::Relaxed);
            return Error::PermissionDenied(Permission::Accessibility);
        }
        ax_error(code, what, self.config.messaging_timeout)
    }

    /// An attribute of the system-wide element. Those that depend on which application is
    /// focused fail with `kAXErrorCannotComplete` until this process has a window-server
    /// connection; that failure opens it and asks once more.
    fn system_attribute(&self, name: &CFString) -> std::result::Result<CFRetained<CFType>, AxCode> {
        sys::retry_once_connected(|| self.system.copy_attribute(name), sys::connect_window_server)
    }

    fn frontmost_pid(&self) -> Result<Pid> {
        let focused = self
            .system_attribute(&names().focused_application)
            .ok()
            .and_then(|v| AxElement::from_cf(&v))
            .and_then(|app| app.pid().ok());
        focused
            .or_else(sys::frontmost_window_owner)
            .ok_or_else(|| Error::NotFound("no frontmost application".into()))
    }

    fn resolve_target(&self, target: TreeTarget) -> Result<Target> {
        match target {
            TreeTarget::FocusedApp => {
                let pid = self.frontmost_pid()?;
                Ok(Target {
                    pid,
                    root: AxElement::application(pid),
                    root_path: Some(String::new()),
                    window: None,
                    app_name: None,
                })
            }
            TreeTarget::App(pid) => {
                if !sys::process_exists(pid) {
                    return Err(Error::NotFound(format!("no running application with pid {pid}")));
                }
                Ok(Target {
                    pid,
                    root: AxElement::application(pid),
                    root_path: Some(String::new()),
                    window: None,
                    app_name: None,
                })
            }
            TreeTarget::Window(WindowId(window)) => self.resolve_window(window),
        }
    }

    fn resolve_window(&self, window: u32) -> Result<Target> {
        let info =
            sys::window_info(window).ok_or_else(|| Error::NotFound(format!("no window with id {window}")))?;
        self.ensure_trusted_for(info.pid)?;
        let app = AxElement::application(info.pid);
        app.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
        let lists = app
            .copy_multiple(names().app_windows.as_ref())
            .map_err(|c| self.error(c, "list application windows"))?;
        let windows = element_list(&lists, 0).unwrap_or_default();
        let children = element_list(&lists, 1).unwrap_or_default();

        let mut found = windows.iter().chain(&children).find(|w| w.window_id() == Some(window)).cloned();
        if found.is_none() {
            // The private id lookup failed (or the symbol misbehaves on this OS): fall back to
            // matching the window server's geometry, and its title when it is allowed to tell.
            let mut by_frame = Vec::new();
            for candidate in &windows {
                let Ok(e) = self.read_attributes(candidate, None) else { continue };
                let same_frame = e.frame.is_some_and(|f| {
                    (f.x - info.bounds.x).abs() <= 1.0
                        && (f.y - info.bounds.y).abs() <= 1.0
                        && (f.width - info.bounds.width).abs() <= 1.0
                        && (f.height - info.bounds.height).abs() <= 1.0
                });
                if same_frame {
                    let same_title =
                        !info.title.is_empty() && e.title.as_deref() == Some(info.title.as_str());
                    by_frame.push((same_title, candidate.clone()));
                }
            }
            found = by_frame
                .iter()
                .find(|(same_title, _)| *same_title)
                .or(by_frame.first())
                .map(|(_, w)| w.clone());
        }
        let root = found.ok_or_else(|| {
            Error::NotFound(format!(
                "window {window} has no accessibility element (other Space, or not a window?)"
            ))
        })?;
        let root_path = children.iter().position(|c| *c == root).map(|i| id::push_index("", i as u32));
        Ok(Target {
            pid: info.pid,
            root,
            root_path,
            window: Some(window),
            app_name: Some(info.owner_name).filter(|n| !n.is_empty()),
        })
    }

    /// Mint the id for an element, remembering in the registry where it sits and what kind of
    /// element it is.
    fn mint_id(&self, pid: Pid, element: &AxElement, role: &str, path: Option<&str>) -> ElementId {
        let mut registry = lock(&self.registry);
        let handle = registry.intern(element);
        let id = id::encode(pid, Some(handle), path.map(|p| (id::role_hash(role), p)));
        if let Some(tail) = id::tail_of(id.as_str()) {
            registry.set_note(handle.0, handle.1, tail);
        }
        registry.set_tag(handle.0, handle.1, RoleClass::of(role).tag());
        id
    }

    /// An element's action names: the ones read for it within `max_age`, if any (and it is
    /// still an element of `role`), else asked for and remembered. `None` always asks. The
    /// element must already be registered (minted) for the answer to be remembered.
    fn actions_of(&self, element: &AxElement, role: &str, max_age: Option<Duration>) -> Vec<String> {
        let role = id::role_hash(role);
        if let Some(max_age) = max_age {
            let known = lock(&self.registry).actions(element, role, max_age, Instant::now());
            if let Some(names) = known {
                return names.to_vec();
            }
        }
        let asked = Instant::now();
        match element.action_names() {
            Ok(names) => {
                lock(&self.registry).set_actions(element, names.as_slice().into(), asked, role);
                names
            }
            Err(_) => Vec::new(),
        }
    }

    /// Read one element with its actions and id, children not populated. Without a `path` the
    /// id still gets one if the element was seen in a snapshot before, or if `climb` allows
    /// finding it out by walking up to the application.
    fn read_single(
        &self,
        element: &AxElement,
        path: Option<&str>,
        climb: Option<Duration>,
    ) -> Result<Element> {
        element.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
        let mut out = self
            .read_attributes(element, self.config.max_value_chars)
            .map_err(|c| self.error(c, "read element"))?;
        let pid = element.pid().map_err(|c| self.error(c, "read element pid"))?;
        let known = || {
            let registry = lock(&self.registry);
            let (slot, generation) = registry.lookup(element)?;
            registry.note(slot, generation).and_then(id::path_of).map(str::to_owned)
        };
        let mut failed = None;
        let path = match path {
            Some(path) => Some(path.to_owned()),
            None => known().or_else(|| {
                let budget = climb?;
                let now = Instant::now();
                // Some elements cannot be placed at all (an Electron text area is not among its
                // parent's children); do not pay for the same failure on every read.
                if lock(&self.registry).unplaced(element, UNPLACED_RETRY, now) {
                    return None;
                }
                let found = self.climb(pid, element, now + budget);
                failed = found.is_none().then_some(now);
                found
            }),
        };
        out.id = Some(self.mint_id(pid, element, &out.role, path.as_deref()));
        if let Some(at) = failed {
            lock(&self.registry).set_unplaced(element, at);
        }
        // Always asked: a single read is how a caller checks what an element offers now.
        out.actions = self.actions_of(element, &out.role, None);
        Ok(out)
    }

    /// Find the child-index path of an element by following `AXParent` up to the application
    /// element (two round trips per level), stopping early at an ancestor whose path is known.
    fn climb(&self, pid: Pid, element: &AxElement, deadline: Instant) -> Option<String> {
        let app = AxElement::application(pid);
        let mut indices = Vec::new();
        let mut current = element.clone();
        for _ in 0..MAX_CLIMB {
            let prefix = if current == app {
                Some(String::new())
            } else if indices.is_empty() {
                None
            } else {
                let registry = lock(&self.registry);
                registry
                    .lookup(&current)
                    .and_then(|(slot, generation)| registry.note(slot, generation))
                    .and_then(id::path_of)
                    .map(str::to_owned)
            };
            if let Some(mut path) = prefix {
                indices.reverse();
                path.push_str(&id::join_path(&indices));
                return Some(path);
            }
            if Instant::now() >= deadline {
                return None;
            }
            current.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
            let parent = current.copy_attribute(&names().parent).ok()?;
            let parent = AxElement::from_cf(&parent)?;
            let siblings = parent.copy_attribute(&names().children).ok()?;
            let siblings = siblings.downcast_ref::<CFArray>()?;
            let index =
                sys::items(siblings).position(|s| AxElement::from_cf(s).is_some_and(|s| s == current))?;
            indices.push(index as u32);
            current = parent;
        }
        None
    }

    /// Give an id a path part if it has none, by finding out where its element sits. The
    /// returned id refers to the same element and keeps resolving after the registry has
    /// forgotten it (and across processes). `Error::NotFound` if the element is not reachable
    /// from its application through `AXParent` / `AXChildren`.
    pub fn locate(&self, id: &ElementId) -> Result<ElementId> {
        if id::path_of(id.as_str()).is_some() {
            return Ok(id.clone());
        }
        let pid = id::pid_of(id)?;
        self.with_element(id, |element, _| {
            let deadline = Instant::now() + self.config.messaging_timeout;
            let path = self.climb(pid, element, deadline).ok_or_else(|| {
                Error::NotFound(format!("element {id} is not reachable from its application element"))
            })?;
            element.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
            let role = element
                .copy_attribute(&names().role)
                .ok()
                .and_then(|v| sys::decode(&v))
                .map(AxValue::into_string)
                .unwrap_or_default();
            Ok(self.mint_id(pid, element, &role, Some(&path)))
        })
    }

    /// Follow a child-index path down from the application element.
    fn resolve_path(&self, pid: Pid, role_hash: u16, path: &[u32]) -> Result<AxElement> {
        let stale = |why: &str| Error::StaleElement(format!("pid {pid} path {}: {why}", id::join_path(path)));
        let mut current = AxElement::application(pid);
        for &index in path {
            current.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
            let children = current.copy_attribute(&names().children).map_err(|c| match c {
                code::ATTRIBUTE_UNSUPPORTED | code::NO_VALUE => stale("an ancestor no longer has children"),
                c => self.error(c, "resolve element path"),
            })?;
            current = children
                .downcast_ref::<CFArray>()
                .and_then(|a| sys::item(a, index as isize))
                .and_then(AxElement::from_cf)
                .ok_or_else(|| stale("child index out of range"))?;
        }
        let role = current
            .copy_attribute(&names().role)
            .ok()
            .and_then(|v| sys::decode(&v))
            .map(AxValue::into_string)
            .unwrap_or_default();
        if id::role_hash(&role) != role_hash {
            return Err(stale("the path now leads to a different kind of element"));
        }
        Ok(current)
    }

    /// Run `op` on the element an id refers to: through the registry when it still knows the
    /// element, otherwise (or if that element has died) by re-resolving the id's path.
    fn with_element<T>(
        &self,
        id: &ElementId,
        op: impl Fn(&AxElement, Option<&str>) -> Result<T>,
    ) -> Result<T> {
        let parsed = id::parse(id)?;
        self.ensure_trusted_for(parsed.pid)?;
        self.admit(parsed.pid)?;
        let op = |element: &AxElement, path: Option<&str>| {
            let result = op(element, path);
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
            let known = lock(&self.registry).get(slot, generation).filter(|e| e.pid() == Ok(parsed.pid));
            if let Some(element) = known {
                match op(&element, path.as_deref()) {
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
            Some((role_hash, indices)) => {
                let element = self.resolve_path(parsed.pid, *role_hash, indices)?;
                op(&element, path.as_deref())
            }
            None => Err(Error::StaleElement(format!("element {id} is no longer known and carries no path"))),
        }
    }
}

/// What [`AxBackend::focus_of`] found.
#[derive(Default)]
struct Focus {
    window: Option<AxElement>,
    main_window: Option<AxElement>,
    point: Option<Point>,
}

impl ChangeSource for AxBackend {
    fn subscribe(&self, pid: Pid, mask: ChangeMask) -> Result<ChangeSubscription> {
        self.watch(pid, mask)
    }
}

impl Accessibility for AxBackend {
    fn is_trusted(&self) -> bool {
        let trusted = sys::is_trusted();
        self.trusted.store(trusted, Ordering::Relaxed);
        trusted
    }

    fn tree(&self, options: &TreeOptions) -> Result<Tree> {
        self.tree_shared(options).map(Arc::unwrap_or_clone)
    }

    fn element_at(&self, point: Point) -> Result<Element> {
        self.ensure_trusted()?;
        let element = self
            .system
            .element_at(point.x as f32, point.y as f32)
            .map_err(|c| self.hit_test_error(c, point))?;
        self.read_single(&element, None, Some(self.config.path_budget))
    }

    fn focused_element(&self) -> Result<Element> {
        self.ensure_trusted()?;
        let name = &names().focused_ui_element;
        let from_system = self.system_attribute(name);
        let element = match from_system.as_deref().ok().and_then(AxElement::from_cf) {
            Some(e) => e,
            None => {
                // The system-wide element has no answer (the focused application has no focused
                // element, or did not answer in time): ask the frontmost application itself.
                let pid = self.frontmost_pid()?;
                let app = AxElement::application(pid);
                app.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
                let none = |why: &str| {
                    Error::NotFound(format!(
                        "no focused element: the focused application (pid {pid}) {why} \
                         (system-wide: {})",
                        from_system
                            .as_ref()
                            .err()
                            .map_or("not an element", |c| crate::error::ax_error_name(*c))
                    ))
                };
                app.copy_attribute(name)
                    .map_err(|c| match c {
                        code::NO_VALUE | code::ATTRIBUTE_UNSUPPORTED => none("reports none"),
                        c => self.error(c, "read focused element"),
                    })
                    .and_then(|v| AxElement::from_cf(&v).ok_or_else(|| none("answers with a non-element")))?
            }
        };
        self.read_single(&element, None, Some(self.config.path_budget))
    }

    fn element(&self, id: &ElementId) -> Result<Element> {
        self.with_element(id, |element, path| self.read_single(element, path, None))
    }

    /// Note that some applications answer `AXPress` only after the UI it triggers (a modal
    /// sheet, a menu) is dismissed; that surfaces as `Error::Timeout` although the press landed.
    fn perform_action(&self, id: &ElementId, action: &str) -> Result<()> {
        if action.is_empty() {
            return Err(Error::InvalidArgument("empty accessibility action name".into()));
        }
        let name = CFString::from_str(action);
        self.with_element(id, |element, _| {
            element.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
            element.perform(&name).map_err(|c| self.error(c, &format!("perform {action}")))
        })
    }

    /// Writes `AXValue`, encoding `value` to match the type the element currently holds: a
    /// number for sliders and checkboxes, a boolean for boolean-valued controls, text otherwise.
    fn set_value(&self, id: &ElementId, value: &str) -> Result<()> {
        let name = &names().value;
        self.with_element(id, |element, _| {
            element.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
            if !element.is_settable(name).map_err(|c| self.error(c, "check AXValue is settable"))? {
                return Err(Error::Unsupported(format!("the value of element {id} is read-only")));
            }
            let kind =
                element.copy_attribute(name).map_or(crate::value::ValueKind::String, |v| sys::value_kind(&v));
            let new: CFRetained<CFType> = match parse_for_kind(kind, value)? {
                TypedValue::String(s) => CFString::from_str(&s).into(),
                TypedValue::Int(i) => CFNumber::new_i64(i).into(),
                TypedValue::Float(f) => CFNumber::new_f64(f).into(),
                TypedValue::Bool(b) => CFRetained::<CFBoolean>::from(CFBoolean::new(b)).into(),
            };
            element.set_attribute(name, &new).map_err(|c| self.error(c, "set AXValue"))
        })
    }

    /// Decoded from the id itself: no lookup and no IPC.
    fn element_pid(&self, id: &ElementId) -> Result<Option<Pid>> {
        id::pid_of(id).map(Some)
    }

    fn focus(&self, id: &ElementId) -> Result<()> {
        let name = &names().focused;
        let on: &CFType = CFBoolean::new(true).as_ref();
        self.with_element(id, |element, _| {
            element.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
            element.set_attribute(name, on).map_err(|c| match c {
                code::ATTRIBUTE_UNSUPPORTED => {
                    Error::Unsupported(format!("element {id} cannot take keyboard focus"))
                }
                c => self.error(c, "set AXFocused"),
            })
        })
    }
}

/// Keeps an application's enhanced accessibility mode on; restores it when dropped.
/// Returned by [`AxBackend::enable_enhanced_ui`].
#[derive(Debug)]
pub struct EnhancedUi {
    app: AxElement,
    attribute: &'static str,
    restore: bool,
}

impl EnhancedUi {
    /// The attribute that is (now) on: `AXManualAccessibility` or `AXEnhancedUserInterface`.
    pub fn attribute(&self) -> &'static str {
        self.attribute
    }

    /// Whether dropping this guard will switch the attribute back off (false when the
    /// application already had it on).
    pub fn restores_on_drop(&self) -> bool {
        self.restore
    }
}

impl Drop for EnhancedUi {
    fn drop(&mut self) {
        if self.restore {
            let off: &CFType = CFBoolean::new(false).as_ref();
            let _ = self.app.set_attribute(&CFString::from_static_str(self.attribute), off);
        }
    }
}
