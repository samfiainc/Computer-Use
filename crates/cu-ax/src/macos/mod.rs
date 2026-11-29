//! The macOS backend: [`AxBackend`] over `AXUIElement`.

mod observer;
mod sys;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cu_core::{
    Accessibility, Element, ElementId, Error, Permission, Pid, Point, Rect, Result, Tree, TreeOptions,
    TreeTarget, WindowId,
};
use objc2_core_foundation::{CFArray, CFBoolean, CFNumber, CFRetained, CFString, CFType};

use crate::error::{ax_error, code};
use crate::registry::Registry;
use crate::value::{parse_for_kind, truncate_chars, AxValue, TypedValue};
use crate::walk::{self, Child, Fetched, Source, WalkParams, Walked};
use crate::{cull, id, AttributeCost, AxConfig};

use observer::ChangeTracker;
use sys::{AxCode, AxElement};

// Positions in the batched attribute request. `SINGLE` is the prefix without `AXChildren`.
const ROLE: isize = 0;
const SUBROLE: isize = 1;
const TITLE: isize = 2;
const VALUE: isize = 3;
const DESCRIPTION: isize = 4;
const IDENTIFIER: isize = 5;
const POSITION: isize = 6;
const SIZE: isize = 7;
const ENABLED: isize = 8;
const FOCUSED: isize = 9;
const SELECTED: isize = 10;
const CHILDREN: isize = 11;

const BATCH: [&str; 12] = [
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

// The follow-up request made only for collection roles when culling (see
// `cull::reports_visible_subset`).
const VISIBLE_CHILDREN: isize = 0;
const ROWS: isize = 1;
const VISIBLE_ROWS: isize = 2;

/// Attribute-name strings and request arrays, created once per process.
struct Names {
    single: CFRetained<CFArray<CFString>>,
    node: CFRetained<CFArray<CFString>>,
    visible_subset: CFRetained<CFArray<CFString>>,
    minimized: CFRetained<CFString>,
    app_windows: CFRetained<CFArray<CFString>>,
    role: CFRetained<CFString>,
    title: CFRetained<CFString>,
    value: CFRetained<CFString>,
    children: CFRetained<CFString>,
    focused: CFRetained<CFString>,
    focused_application: CFRetained<CFString>,
    focused_ui_element: CFRetained<CFString>,
}

// SAFETY: every field is an immutable CoreFoundation object (constant strings and immutable
// arrays of them); CF guarantees those are safe to read and retain/release from any thread.
unsafe impl Send for Names {}
// SAFETY: as above.
unsafe impl Sync for Names {}

fn names() -> &'static Names {
    static NAMES: OnceLock<Names> = OnceLock::new();
    NAMES.get_or_init(|| {
        let strings: Vec<CFRetained<CFString>> = BATCH.iter().map(|s| CFString::from_static_str(s)).collect();
        let array = |n: usize| {
            let refs: Vec<&CFString> = strings[..n].iter().map(|s| &**s).collect();
            CFArray::from_objects(&refs)
        };
        let s = CFString::from_static_str;
        Names {
            single: array(CHILDREN as usize),
            node: array(CHILDREN as usize + 1),
            visible_subset: CFArray::from_objects(&[
                &*s("AXVisibleChildren"),
                &*s("AXRows"),
                &*s("AXVisibleRows"),
            ]),
            minimized: s("AXMinimized"),
            app_windows: CFArray::from_objects(&[&*s("AXWindows"), &*s("AXChildren")]),
            role: s("AXRole"),
            title: s("AXTitle"),
            value: s("AXValue"),
            children: s("AXChildren"),
            focused: s("AXFocused"),
            focused_application: s("AXFocusedApplication"),
            focused_ui_element: s("AXFocusedUIElement"),
        }
    })
}

fn is_own_process(pid: Pid) -> bool {
    u32::try_from(pid).is_ok_and(|p| p == std::process::id())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn text(values: &CFArray, index: isize) -> Option<String> {
    sys::item(values, index).and_then(sys::decode).map(AxValue::into_string)
}

fn non_empty(values: &CFArray, index: isize) -> Option<String> {
    text(values, index).filter(|s| !s.is_empty())
}

fn flag(values: &CFArray, index: isize) -> Option<bool> {
    sys::item(values, index).and_then(sys::decode).and_then(|v| v.as_bool())
}

fn element_list(values: &CFArray, index: isize) -> Option<Vec<AxElement>> {
    sys::item(values, index).and_then(sys::elements)
}

/// Build an [`Element`] (without id, actions or children) from a batched attribute reply.
fn element_from(values: &CFArray, max_value_chars: Option<usize>) -> Element {
    let frame = match (
        sys::item(values, POSITION).and_then(sys::decode),
        sys::item(values, SIZE).and_then(sys::decode),
    ) {
        (Some(AxValue::Point { x, y }), Some(AxValue::Size { width, height })) => {
            Some(Rect::new(x, y, width, height))
        }
        _ => None,
    };
    let value = text(values, VALUE).map(|v| match max_value_chars {
        Some(max) => truncate_chars(v, max),
        None => v,
    });
    Element {
        id: None,
        role: non_empty(values, ROLE).unwrap_or_else(|| "AXUnknown".to_owned()),
        subrole: non_empty(values, SUBROLE),
        title: non_empty(values, TITLE),
        value,
        description: non_empty(values, DESCRIPTION),
        identifier: non_empty(values, IDENTIFIER),
        frame,
        enabled: flag(values, ENABLED).unwrap_or(true),
        focused: flag(values, FOCUSED).unwrap_or(false),
        selected: flag(values, SELECTED).unwrap_or(false),
        actions: Vec::new(),
        children: Vec::new(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    pid: Pid,
    window: Option<u32>,
    max_depth: Option<u32>,
    max_nodes: Option<u32>,
    visible_only: bool,
}

struct CacheEntry {
    key: CacheKey,
    changes: u64,
    taken: Instant,
    tree: Arc<Tree>,
}

const CACHE_ENTRIES: usize = 8;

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
pub struct AxBackend {
    config: AxConfig,
    system: AxElement,
    registry: Mutex<Registry<AxElement>>,
    trusted: AtomicBool,
    tracker: ChangeTracker,
    cache: Mutex<Vec<CacheEntry>>,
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
        Self {
            registry: Mutex::new(Registry::new(config.registry_capacity, seed)),
            config,
            system,
            trusted: AtomicBool::new(false),
            tracker: ChangeTracker::new(),
            cache: Mutex::new(Vec::new()),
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
    }

    /// Like [`Accessibility::tree`], but returns the snapshot behind an `Arc`. With the
    /// snapshot cache enabled a cache hit is then a reference-count bump instead of a deep copy.
    pub fn tree_shared(&self, options: &TreeOptions) -> Result<Arc<Tree>> {
        match options.target {
            TreeTarget::App(pid) => self.ensure_trusted_for(pid)?,
            TreeTarget::FocusedApp => self.ensure_trusted()?,
            TreeTarget::Window(_) => {} // checked once the owning process is known
        }
        let deadline = (options.timeout_ms > 0)
            .then(|| Instant::now() + Duration::from_millis(u64::from(options.timeout_ms)));
        let target = self.resolve_target(options.target)?;

        let key = CacheKey {
            pid: target.pid,
            window: target.window,
            max_depth: options.max_depth,
            max_nodes: options.max_nodes,
            visible_only: options.visible_only,
        };
        // Read the change counter before walking, so a change during the walk invalidates it.
        let tracked = self.config.cache_max_age.and_then(|max_age| {
            let counter = self.tracker.counter(target.pid, &AxElement::application(target.pid))?;
            Some((max_age, counter.load(Ordering::Relaxed)))
        });
        if let Some((max_age, changes)) = tracked {
            let cache = lock(&self.cache);
            if let Some(hit) =
                cache.iter().find(|e| e.key == key && e.changes == changes && e.taken.elapsed() <= max_age)
            {
                if sys::process_exists(target.pid) {
                    return Ok(hit.tree.clone());
                }
            }
        }

        let walked = self.walk_from(target.pid, &target.root, target.root_path.clone(), options, deadline)?;

        let app_name = match target.app_name {
            Some(name) => name,
            None if walked.root.role == "AXApplication" => walked.root.title.clone().unwrap_or_default(),
            None => self.app_name(target.pid),
        };
        let tree =
            Arc::new(Tree { pid: target.pid, app_name, root: walked.root, truncated: walked.truncated });

        if let (Some((_, changes)), false) = (tracked, walked.timed_out) {
            let mut cache = lock(&self.cache);
            cache.retain(|e| e.key != key);
            if cache.len() >= CACHE_ENTRIES {
                if let Some(oldest) = (0..cache.len()).min_by_key(|&i| cache[i].taken) {
                    cache.swap_remove(oldest);
                }
            }
            cache.push(CacheEntry { key, changes, taken: Instant::now(), tree: tree.clone() });
        }
        Ok(tree)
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
        let source = AxSource { backend: self, pid, visible_only: options.visible_only };
        let params = WalkParams {
            max_depth: options.max_depth,
            max_nodes: options.max_nodes,
            deadline,
            visible_only: options.visible_only,
            screens: if options.visible_only { sys::screens() } else { Vec::new() },
            // Requests about our own process are served on the calling thread by AppKit, which
            // is not thread-safe; only cross-process walks (real IPC) may fan out.
            threads: if is_own_process(pid) { 1 } else { self.config.effective_threads() },
            root_path,
            hang_threshold: Some(self.config.messaging_timeout.mul_f32(0.8)),
            ..WalkParams::default()
        };
        walk::walk(&source, root.clone(), &params).map_err(|e| match e {
            // A dead pid answers like a dead element; say what actually happened.
            Error::StaleElement(_) | Error::Timeout(..) if !sys::process_exists(pid) => {
                Error::NotFound(format!("no running application with pid {pid}"))
            }
            e => e,
        })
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
        self.read_single(&element, None)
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

    fn frontmost_pid(&self) -> Result<Pid> {
        let focused = self
            .system
            .copy_attribute(&names().focused_application)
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
                let Ok(values) = candidate.copy_multiple(names().single.as_ref()) else { continue };
                let e = element_from(&values, None);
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

    fn mint_id(&self, pid: Pid, element: &AxElement, role: &str, path: Option<&str>) -> ElementId {
        let handle = lock(&self.registry).intern(element);
        id::encode(pid, Some(handle), path.map(|p| (id::role_hash(role), p)))
    }

    /// Read one element with its actions and id, children not populated.
    fn read_single(&self, element: &AxElement, path: Option<&str>) -> Result<Element> {
        element.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
        let values =
            element.copy_multiple(names().single.as_ref()).map_err(|c| self.error(c, "read element"))?;
        let mut out = element_from(&values, self.config.max_value_chars);
        out.actions = element.action_names().unwrap_or_default();
        let pid = element.pid().map_err(|c| self.error(c, "read element pid"))?;
        out.id = Some(self.mint_id(pid, element, &out.role, path));
        Ok(out)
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

struct AxSource<'a> {
    backend: &'a AxBackend,
    pid: Pid,
    visible_only: bool,
}

impl Source for AxSource<'_> {
    type Handle = AxElement;

    // Real applications do hand out trees with loops: AppKit itself lists the application
    // element as its own child when none of the process's windows are on the active Space.
    const DETECTS_CYCLES: bool = true;

    fn same_element(&self, a: &AxElement, b: &AxElement) -> bool {
        a == b
    }

    fn fetch(&self, handle: &AxElement, remaining: Option<Duration>) -> Result<Fetched<AxElement>> {
        let config = &self.backend.config;
        // Never wait on one element longer than the walk has left.
        let timeout = remaining.map_or(config.messaging_timeout, |r| r.min(config.messaging_timeout));
        handle.set_messaging_timeout(timeout.max(Duration::from_millis(5)).as_secs_f32());
        let values = handle.copy_multiple(names().node.as_ref()).map_err(|c| {
            match self.backend.error(c, "read element") {
                Error::Timeout(_, what) => Error::Timeout(timeout, what),
                e => e,
            }
        })?;
        let element = element_from(&values, config.max_value_chars);
        let all = element_list(&values, CHILDREN).unwrap_or_default();

        let mut hidden = false;
        let children: Vec<Child<AxElement>> = if !self.visible_only {
            all.into_iter().enumerate().map(|(i, handle)| Child::new(handle, Some(i as u32))).collect()
        } else if element.role == "AXMenuBarItem" && !element.selected && !config.closed_menus {
            // A menu that is not open: its items exist but nobody can see them.
            Vec::new()
        } else {
            if element.role == "AXWindow" {
                hidden = handle
                    .copy_attribute(&names().minimized)
                    .ok()
                    .and_then(|v| sys::decode(&v))
                    .and_then(|v| v.as_bool())
                    == Some(true);
            }
            // Collections can say which children are on screen; one more round trip for them
            // saves reading every off-screen row.
            let subset = (!hidden && !all.is_empty() && cull::reports_visible_subset(&element.role))
                .then(|| handle.copy_multiple(names().visible_subset.as_ref()).ok())
                .flatten();
            let part = |index| subset.as_deref().and_then(|values| element_list(values, index));
            cull::select_children(all, part(VISIBLE_CHILDREN), part(ROWS), part(VISIBLE_ROWS))
                .into_iter()
                .map(|(handle, index)| Child::new(handle, index))
                .collect()
        };
        Ok(Fetched { hidden, ..Fetched::new(element, children) })
    }

    fn finish(&self, handle: &AxElement, element: &mut Element, path: Option<&str>) {
        if self.backend.config.actions.wants(&element.role) {
            element.actions = handle.action_names().unwrap_or_default();
        }
        element.id = Some(self.backend.mint_id(self.pid, handle, &element.role, path));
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
        self.read_single(&element, None)
    }

    fn focused_element(&self) -> Result<Element> {
        self.ensure_trusted()?;
        let name = &names().focused_ui_element;
        let from_system = self.system.copy_attribute(name).ok().and_then(|v| AxElement::from_cf(&v));
        let element = match from_system {
            Some(e) => e,
            None => {
                // The system-wide element sometimes has no answer; ask the frontmost app itself.
                let app = AxElement::application(self.frontmost_pid()?);
                app.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
                app.copy_attribute(name)
                    .map_err(|c| match c {
                        code::NO_VALUE | code::ATTRIBUTE_UNSUPPORTED => {
                            Error::NotFound("no focused element".into())
                        }
                        c => self.error(c, "read focused element"),
                    })
                    .and_then(|v| {
                        AxElement::from_cf(&v).ok_or_else(|| Error::NotFound("no focused element".into()))
                    })?
            }
        };
        self.read_single(&element, None)
    }

    fn element(&self, id: &ElementId) -> Result<Element> {
        self.with_element(id, |element, path| self.read_single(element, path))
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
