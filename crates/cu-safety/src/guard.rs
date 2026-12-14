//! [`GuardedBackend`]: a [`Backend`] whose every capability enforces a [`Policy`].

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cu_core::{
    Accessibility, Action, AppControl, AppInfo, Backend, CaptureOptions, CaptureTarget, DisplayInfo, Element,
    ElementId, Error, Frame, InputDriver, Interrupt, Key, KeyChord, Modifiers, MouseButton, Pid, Point, Rect,
    Result, ScreenCapture, TextRecognizer, TextRegion, Tree, TreeOptions, TreeTarget, WindowId, WindowInfo,
};

use crate::abort::AbortHandle;
use crate::audit::{AuditLog, AuditRecord, Outcome};
use crate::keys::{canonical_key, modifier_of};
use crate::policy::Policy;
use crate::rate::{Clock, RateLimiter, SessionLimits, SystemClock};
use crate::redact::{redact_frame, redaction_rects};
use crate::rules::{launch_stem, same_app_name, CompiledPolicy, Decision, Op, ReadTarget, TargetView};

/// What a [`Confirmer`] is asked to approve.
#[derive(Debug, Clone, Copy)]
pub struct ConfirmRequest<'a> {
    /// The operation, with its real arguments (typed text is *not* redacted here: the person
    /// approving needs to see it).
    pub op: &'a Op<'a>,
    /// Why the policy wants confirmation.
    pub reason: &'a str,
    /// The app / window / element the operation targets, as far as it could be resolved.
    pub target: TargetView<'a>,
}

/// Human-in-the-loop approval. Called synchronously on the thread performing the action, which
/// blocks until it returns; return `true` to let the action through.
pub trait Confirmer: Send + Sync {
    fn confirm(&self, request: &ConfirmRequest<'_>) -> bool;
}

impl<F> Confirmer for F
where
    F: Fn(&ConfirmRequest<'_>) -> bool + Send + Sync,
{
    fn confirm(&self, request: &ConfirmRequest<'_>) -> bool {
        self(request)
    }
}

/// The default [`Confirmer`]: refuses everything, so "needs confirmation" means "blocked"
/// until a real confirmer is plugged in.
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyAll;

impl Confirmer for DenyAll {
    fn confirm(&self, _request: &ConfirmRequest<'_>) -> bool {
        false
    }
}

/// Tells the guard which process owns an element handle. Element ids are opaque to this
/// crate; without one the guard asks the backend's
/// [`Accessibility::element_pid`](cu_core::Accessibility::element_pid), and failing that
/// attributes an element to whichever windows contain its frame and applies the strictest
/// verdict among them.
pub trait ElementOwner: Send + Sync {
    fn owner_pid(&self, id: &ElementId) -> Option<Pid>;
}

impl<F> ElementOwner for F
where
    F: Fn(&ElementId) -> Option<Pid> + Send + Sync,
{
    fn owner_pid(&self, id: &ElementId) -> Option<Pid> {
        self(id)
    }
}

/// Counters since the guard was created. Reads are not counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuardStats {
    /// Performed without needing confirmation.
    pub allowed: u64,
    /// Performed after the confirmer approved.
    pub confirmed: u64,
    /// Refused by policy, a limit, or a failed target lookup.
    pub denied: u64,
    /// Refused by the confirmer.
    pub refused: u64,
    /// Passed the policy in dry-run mode (nothing performed).
    pub dry_run: u64,
    /// Refused because the kill switch was tripped.
    pub aborted: u64,
}

#[derive(Default)]
struct Counters {
    allowed: AtomicU64,
    confirmed: AtomicU64,
    denied: AtomicU64,
    refused: AtomicU64,
    dry_run: AtomicU64,
    aborted: AtomicU64,
}

impl Counters {
    fn bump(&self, outcome: Outcome) {
        let counter = match outcome {
            Outcome::Allowed => &self.allowed,
            Outcome::Confirmed => &self.confirmed,
            Outcome::Denied => &self.denied,
            Outcome::Refused => &self.refused,
            Outcome::DryRun => &self.dry_run,
            Outcome::Aborted => &self.aborted,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// Minimum spacing of the agent's own Escape presses while a kill-switch watcher listens:
/// a watcher in poll mode ignores Escape shortly after a synthetic one, so a stream of them
/// would hide the user's.
const ESCAPE_SPACING: Duration = Duration::from_secs(1);

/// Typed text longer than this (bytes) is delivered in pieces, with the kill switch and (when
/// revalidating) the frontmost app checked between them.
const TEXT_CHUNK: usize = 256;

/// `kCGPopUpMenuWindowLevel`: the layer of open menus (menu-bar, context, pop-up and Dock).
const POPUP_MENU_LEVEL: i32 = 101;

/// How deep and how long the guard looks for the highlighted item of an open menu. Menu
/// items sit a few levels below the application (menu bar, menu bar item, menu, item, and
/// two more per submenu).
const MENU_DEPTH: u32 = 12;
const MENU_TIMEOUT_MS: u32 = 250;

/// Whether a keyboard operation would pick the highlighted item of an open menu.
fn selects_menu_item(op: &Op<'_>) -> bool {
    match op {
        Op::Key { chord } | Op::KeyDown { chord } => {
            matches!(canonical_key(chord.key), Key::Return | Key::Space | Key::Char('\u{3}'))
        }
        Op::TypeText { text } => text.contains(['\n', '\r', ' ', '\u{3}']),
        _ => false,
    }
}

/// One fetch of the window, app and display lists.
struct Snapshot {
    at: Duration,
    windows: Vec<WindowInfo>,
    apps: Vec<AppInfo>,
    /// Display bounds; empty when the backend could not list them, in which case pointer
    /// actions under region or app rules are refused.
    displays: Vec<Rect>,
    error: Option<String>,
}

impl Snapshot {
    fn window_at(&self, p: Point) -> Option<usize> {
        self.windows.iter().position(|w| w.on_screen && w.bounds.contains(p))
    }

    fn window_by_id(&self, id: WindowId) -> Option<usize> {
        self.windows.iter().position(|w| w.id == id)
    }

    fn app(&self, pid: Pid) -> Option<usize> {
        self.apps.iter().position(|a| a.pid == pid)
    }

    fn of_window(&self, window: usize) -> Candidate {
        let pid = self.windows[window].pid;
        Candidate { window: Some(window), app: self.app(pid), pid: Some(pid) }
    }

    fn of_pid(&self, pid: Pid, window: Option<usize>) -> Candidate {
        Candidate { window, app: self.app(pid), pid: Some(pid) }
    }

    fn at_point(&self, p: Point) -> Candidate {
        self.window_at(p).map(|w| self.of_window(w)).unwrap_or_default()
    }

    fn frontmost_pid(&self) -> Option<Pid> {
        self.apps.iter().find(|a| a.active).map(|a| a.pid)
    }

    fn frontmost(&self) -> Candidate {
        match self.apps.iter().position(|a| a.active) {
            Some(app) => {
                let pid = self.apps[app].pid;
                let window = self.windows.iter().position(|w| w.pid == pid && w.on_screen && w.layer == 0);
                Candidate { window, app: Some(app), pid: Some(pid) }
            }
            None => Candidate::default(),
        }
    }

    /// Every on-screen window of `pid` (the whole app is what a tree read returns), or the app
    /// alone when it has none.
    fn all_of(&self, pid: Pid) -> Vec<Candidate> {
        let all: Vec<Candidate> = (0..self.windows.len())
            .filter(|&i| self.windows[i].pid == pid && self.windows[i].on_screen)
            .map(|i| self.of_window(i))
            .collect();
        if all.is_empty() {
            vec![self.of_pid(pid, None)]
        } else {
            all
        }
    }

    fn on_screen(&self, p: Point) -> bool {
        self.displays.is_empty() || self.displays.iter().any(|d| d.contains(p))
    }
}

/// Indices into a [`Snapshot`] naming one possible target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Candidate {
    window: Option<usize>,
    app: Option<usize>,
    pid: Option<Pid>,
}

fn view_of<'a>(snapshot: &'a Snapshot, candidate: Candidate, element: Option<&'a Element>) -> TargetView<'a> {
    let app = candidate.app.map(|i| &snapshot.apps[i]);
    let mut view = match (candidate.window, app) {
        (Some(w), _) => TargetView::of_window(&snapshot.windows[w], app),
        (None, Some(app)) => TargetView::of_app(app),
        (None, None) => TargetView { pid: candidate.pid, ..TargetView::default() },
    };
    if let Some(element) = element {
        view.element_role = Some(element.role.as_str());
        view.element_subrole = element.subrole.as_deref();
    }
    view
}

/// The label the element-title rules look at: title, else description.
fn element_label(element: &Element) -> Option<&str> {
    [&element.title, &element.description].into_iter().filter_map(|s| s.as_deref()).find(|s| !s.is_empty())
}

fn is_dock(view: &TargetView<'_>) -> bool {
    view.bundle_id.is_some_and(|b| b.eq_ignore_ascii_case("com.apple.dock"))
        || (view.bundle_id.is_none() && view.app_name == Some("Dock"))
}

/// What an operation was found to target; kept for revalidation, the confirmer and the audit
/// record.
#[derive(Default)]
struct Resolved {
    snapshot: Option<Arc<Snapshot>>,
    /// The snapshot was fetched while judging this operation (not taken from the cache).
    fresh: bool,
    candidate: Candidate,
    element: Option<Element>,
    /// Set by `verify_after` when the frontmost app changed during delivery.
    note: Option<String>,
    /// A drag that may open a menu on the way (it starts on the menu bar, a menu, the Dock, or
    /// uses another button than the left): its release point is checked once the button is
    /// down and the menu is open.
    check_release: bool,
}

impl Resolved {
    fn view(&self) -> TargetView<'_> {
        match &self.snapshot {
            Some(snapshot) => view_of(snapshot, self.candidate, self.element.as_ref()),
            None => TargetView::default(),
        }
    }
}

#[derive(Default)]
struct Held {
    /// Buttons pressed through the guard and where the pointer was last allowed to be.
    buttons: Vec<(MouseButton, Point)>,
    /// Keys pressed through the guard, each with the modifiers pressed along with it: the
    /// driver holds those until the key is released, so they are held too.
    keys: Vec<(Key, Modifiers)>,
}

struct Shared {
    inner: Backend,
    policy: CompiledPolicy,
    dry_run: bool,
    abort: AbortHandle,
    clock: Arc<dyn Clock>,
    limiter: RateLimiter,
    session: SessionLimits,
    confirmer: Arc<dyn Confirmer>,
    owner: Option<Arc<dyn ElementOwner>>,
    audit: Option<Arc<AuditLog>>,
    cache: Mutex<Option<Arc<Snapshot>>>,
    cache_ttl: Duration,
    invalidate_on_action: bool,
    held: Mutex<Held>,
    /// Whether any key is held through the guard, so the common case skips the lock.
    keys_held: std::sync::atomic::AtomicBool,
    counters: Counters,
    redacts_frames: bool,
}

/// Whether a launch of `spec` (already trimmed) may resolve to the running `app`. Launchers
/// match names loosely (case, spacing, punctuation, a `.app` suffix in any case) and bundle
/// ids without regard to case, so the guard does too.
fn launch_names(app: &AppInfo, spec: &str) -> bool {
    let stem = launch_stem(spec);
    same_app_name(&app.name, spec)
        || same_app_name(&app.name, stem)
        || app.bundle_id.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(spec))
        || app.path.as_deref().is_some_and(|p| p.trim_end_matches('/') == spec.trim_end_matches('/'))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// `~` expanded and symlinks resolved, plus whether the file is executable, for a local path
/// that exists. `None` when it does not (the handler will fail to open it too).
fn resolve_file(path: &str) -> Option<(String, bool)> {
    let expanded: Cow<'_, str> = match path.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            Cow::Owned(format!("{}{rest}", std::env::var("HOME").ok()?))
        }
        _ => Cow::Borrowed(path),
    };
    let resolved = std::fs::canonicalize(&*expanded).ok()?;
    let meta = std::fs::metadata(&resolved).ok()?;
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = {
        let _ = &meta;
        false
    };
    Some((resolved.to_string_lossy().into_owned(), executable))
}

impl Shared {
    /// The window / app / display lists, from the cache when young enough. The flag says
    /// whether they were fetched just now.
    fn snapshot(&self, now: Duration, fresh: bool) -> (Arc<Snapshot>, bool) {
        let mut slot = lock(&self.cache);
        if let Some(cached) = slot.as_ref().filter(|_| !fresh) {
            // A clock reading older than the snapshot means the clock went backwards: refetch
            // rather than trust the snapshot forever.
            if now >= cached.at && now - cached.at < self.cache_ttl {
                return (cached.clone(), false);
            }
        }
        let (windows, window_error) = match self.inner.apps.windows() {
            Ok(windows) => (windows, None),
            Err(e) => (Vec::new(), Some(format!("window list unavailable: {e}"))),
        };
        let (apps, app_error) = match self.inner.apps.running_apps() {
            Ok(apps) => (apps, None),
            Err(e) => (Vec::new(), Some(format!("app list unavailable: {e}"))),
        };
        let displays =
            self.inner.screen.displays().map(|d| d.iter().map(|d| d.bounds).collect()).unwrap_or_default();
        let snapshot =
            Arc::new(Snapshot { at: now, windows, apps, displays, error: window_error.or(app_error) });
        *slot = Some(snapshot.clone());
        (snapshot, true)
    }

    fn invalidate(&self) {
        *lock(&self.cache) = None;
    }

    fn held_modifiers(&self) -> Modifiers {
        if !self.keys_held.load(Ordering::Acquire) {
            return Modifiers::NONE;
        }
        let held = lock(&self.held);
        held.keys
            .iter()
            .map(|(key, with)| modifier_of(*key).unwrap_or(Modifiers::NONE).union(*with))
            .fold(Modifiers::NONE, Modifiers::union)
    }

    /// Record one press of a key, with the modifiers the driver pressed along with it. Every
    /// press is kept: a driver that counts presses keeps a key pressed twice down until it has
    /// been released twice.
    fn hold_key(&self, key: Key, with: Modifiers) {
        lock(&self.held).keys.push((key, with));
        self.keys_held.store(true, Ordering::Release);
    }

    /// Release every button and key pressed through the guard. Called when the kill switch
    /// trips and when the guard is dropped.
    fn release_held(&self) {
        let Held { buttons, mut keys } = {
            let mut held = lock(&self.held);
            self.keys_held.store(false, Ordering::Release);
            std::mem::take(&mut *held)
        };
        for (button, at) in buttons {
            let _ = self.inner.input.mouse_up(at, button, 1, Modifiers::NONE);
        }
        // Ordinary keys first, so no key is ever "typed" with fewer modifiers than intended.
        keys.sort_by_key(|(k, _)| modifier_of(*k).is_some());
        for (key, _) in keys {
            let _ = self.inner.input.key_up(key, Modifiers::NONE);
        }
    }

    fn cancelled(&self) -> Error {
        Error::Cancelled(self.abort_reason())
    }

    fn abort_reason(&self) -> String {
        match self.abort.reason() {
            Some(reason) => format!("aborted: {reason}"),
            None => "aborted".to_string(),
        }
    }

    fn reads(&self) -> &crate::ReadRules {
        &self.policy.policy().reads
    }

    /// Session and rate limits, and audit-log health. `Err` carries the denial reason.
    fn admit(&self, op: &Op<'_>, now: Duration) -> std::result::Result<(), String> {
        if op.is_release() {
            return Ok(());
        }
        let broken = |log: &&Arc<AuditLog>| log.options().required && log.has_failed() && !log.recover();
        if let Some(log) = self.audit.as_ref().filter(broken) {
            return Err(format!(
                "audit log is unavailable ({})",
                log.last_error().unwrap_or_else(|| "write failed".into())
            ));
        }
        if (op.is_read() || matches!(op, Op::Capture)) && self.reads().rate_limited {
            self.session.check_duration(now)?;
            return self
                .limiter
                .try_acquire(now)
                .map_err(|wait| format!("rate limit exceeded; retry in {} ms", wait.as_millis().max(1)));
        }
        if !op.is_metered() {
            return self.session.check_duration(now);
        }
        self.session.admit(now)?;
        self.limiter
            .try_acquire(now)
            .map_err(|wait| format!("rate limit exceeded; retry in {} ms", wait.as_millis().max(1)))
    }

    /// Rules that depend on the guard's own state rather than the target: modifiers held while
    /// typing, and the kill-switch watcher's stop key.
    fn check_state(&self, op: &Op<'_>) -> Decision {
        match op {
            Op::TypeText { .. } => {
                let held = self.held_modifiers();
                if held.cmd || held.ctrl || held.alt || held.function {
                    return Decision::Deny(
                        "typing text while cmd/ctrl/alt/fn is held turns every character into a shortcut; \
                         release the modifier first"
                            .to_string(),
                    );
                }
            }
            Op::Key { chord } | Op::KeyDown { chord }
                if self.abort.is_watched() && canonical_key(chord.key) == Key::Escape =>
            {
                if matches!(op, Op::KeyDown { .. }) {
                    return Decision::Deny(
                        "holding Escape would hide the user's stop key from the kill-switch watcher".into(),
                    );
                }
                if self.abort.since_synthetic_escape().is_some_and(|d| d < ESCAPE_SPACING) {
                    return Decision::Deny(format!(
                        "Escape was sent less than {} ms ago; spacing them out keeps the user's stop key working",
                        ESCAPE_SPACING.as_millis()
                    ));
                }
            }
            _ => {}
        }
        Decision::Allow
    }

    /// Evaluate the policy for `op`, recording what it targets in `resolved`. `Err` is a
    /// backend failure while looking the target up (for example a stale element).
    fn judge(&self, op: &Op<'_>, resolved: &mut Resolved, now: Duration) -> Result<Decision> {
        let policy = &self.policy;
        let decision = policy.check_static(op).and(self.check_state(op));
        if matches!(decision, Decision::Deny(_)) {
            return Ok(decision);
        }
        if let Op::Open { target } = op {
            return Ok(decision.and(self.check_open_file(target)));
        }
        let enforce = policy.needs_target_for(op);
        let pointer = matches!(
            op,
            Op::MouseMove { .. }
                | Op::Click { .. }
                | Op::MouseDown { .. }
                | Op::MouseUp { .. }
                | Op::DragTo { .. }
                | Op::Scroll { .. }
                | Op::Drag { .. }
        );
        let regions = pointer && !policy.policy().regions.deny.is_empty();
        let picks = selects_menu_item(op);
        let titles = policy.checks_element_titles()
            && (picks
                || matches!(op, Op::Click { .. } | Op::MouseUp { .. } | Op::Press { .. } | Op::Drag { .. }));
        let audited = self.audit.is_some() && (!op.is_read() || self.reads().audited);
        if !enforce && !regions && !titles && !audited {
            return Ok(decision);
        }
        match op {
            Op::KeyUp { .. } | Op::Wait { .. } | Op::Capture | Op::Unknown { .. } => return Ok(decision),
            Op::Read { target: ReadTarget::None, .. } => return Ok(decision),
            _ => {}
        }

        let (snapshot, fresh) = self.snapshot(now, false);
        if let (true, Some(error)) = (enforce, &snapshot.error) {
            return Ok(Decision::Deny(format!("cannot identify the target of {}: {error}", op.kind())));
        }
        if pointer && snapshot.displays.is_empty() && (regions || policy.has_target_rules()) {
            // Without display bounds an off-screen point cannot be told apart, and the system
            // moves such points to the nearest screen edge, into whatever region or window is
            // there.
            return Ok(Decision::Deny(format!(
                "cannot check where {} lands: the display list is unavailable",
                op.kind()
            )));
        }
        if pointer {
            let off = match op {
                Op::Drag { path, .. } => path.iter().find(|p| !snapshot.on_screen(**p)).copied(),
                Op::MouseMove { to: p }
                | Op::Click { at: p, .. }
                | Op::MouseDown { at: p, .. }
                | Op::MouseUp { at: p, .. }
                | Op::DragTo { to: p, .. }
                | Op::Scroll { at: p, .. } => (!snapshot.on_screen(*p)).then_some(*p),
                _ => None,
            };
            if let Some(p) = off {
                return Ok(Decision::Deny(format!(
                    "point ({}, {}) is off-screen; the system would move it to the nearest screen edge",
                    p.x, p.y
                )));
            }
        }
        let mut element = None;
        let mut worst = decision;
        let mut chosen: Option<Candidate> = None;
        let mut consider = |candidate: Candidate, element: Option<&Element>, worst: &mut Decision| {
            let verdict = if enforce {
                policy.check_target(op, &view_of(&snapshot, candidate, element))
            } else {
                Decision::Allow
            };
            if chosen.is_none() || verdict.severity() > worst.severity() {
                chosen = Some(candidate);
            }
            *worst = std::mem::replace(worst, Decision::Allow).and(verdict);
        };

        match op {
            Op::Click { at: p, .. } | Op::MouseUp { at: p, .. } => {
                let candidate = snapshot.at_point(*p);
                consider(candidate, None, &mut worst);
                if !matches!(worst, Decision::Deny(_)) {
                    if let Some(reason) = self.check_point_element(*p, &snapshot, candidate) {
                        worst = Decision::Deny(reason);
                    }
                }
            }
            Op::MouseMove { to: p }
            | Op::MouseDown { at: p, .. }
            | Op::DragTo { to: p, .. }
            | Op::Scroll { at: p, .. } => {
                consider(snapshot.at_point(*p), None, &mut worst);
            }
            Op::Drag { path, button } => {
                if let Some(start) = path.first().filter(|_| path.len() > 1) {
                    resolved.check_release = self.may_open_menu(&snapshot, *start, *button);
                }
                // A drag acts where it starts and where it ends; on the way it may not pass over
                // a denied window, and what it drops into a terminal is typed there.
                let ends = [path.first(), path.last().filter(|_| path.len() > 1)];
                for p in ends.into_iter().flatten() {
                    consider(snapshot.at_point(*p), None, &mut worst);
                }
                if enforce && path.len() > 1 {
                    if let Some(end) = path.last() {
                        let view = view_of(&snapshot, snapshot.at_point(*end), None);
                        worst =
                            std::mem::replace(&mut worst, Decision::Allow).and(policy.check_terminal(&view));
                    }
                }
                if enforce && policy.has_target_rules() && path.len() > 2 {
                    for p in &path[1..path.len() - 1] {
                        let candidate = snapshot.at_point(*p);
                        if let Some(reason) = policy.target_denied(&view_of(&snapshot, candidate, None)) {
                            worst = Decision::Deny(format!("drag passes over a denied window: {reason}"));
                            chosen = Some(candidate);
                            break;
                        }
                    }
                }
            }
            Op::TypeText { .. } | Op::Key { .. } | Op::KeyDown { .. } => {
                if enforce && policy.inspects_focus() {
                    // No focused element (or no permission to ask) reads as "not a password
                    // field"; the app and window rules still apply.
                    element = self.inner.accessibility.focused_element().ok();
                }
                consider(snapshot.frontmost(), element.as_ref(), &mut worst);
                if titles && picks && !matches!(worst, Decision::Deny(_)) {
                    if let Some(reason) = self.check_open_menu(&snapshot) {
                        worst = Decision::Deny(reason);
                    }
                }
            }
            Op::Press { element: id, .. } | Op::SetValue { element: id, .. } | Op::Focus { element: id } => {
                let press = matches!(op, Op::Press { .. });
                if enforce || (press && titles) {
                    let found = self.inner.accessibility.element(id)?;
                    if enforce {
                        let owned = self.consider_element(id, &found, &snapshot, &mut |candidate| {
                            consider(candidate, Some(&found), &mut worst)
                        });
                        if let Err(reason) = owned {
                            worst = Decision::Deny(reason);
                        }
                    }
                    if press && !matches!(worst, Decision::Deny(_)) {
                        if let Some(reason) =
                            self.check_element(&found, chosen.map(|c| view_of(&snapshot, c, None)))
                        {
                            worst = Decision::Deny(reason);
                        }
                    }
                    element = Some(found);
                }
            }
            Op::Launch { app } => {
                // If the app is already running its full identity (name and bundle id) is
                // known; otherwise only the string the caller gave can be matched.
                // Every running app the spec may name is judged; the strictest verdict wins.
                let spec = app.trim();
                let mut running = false;
                for (index, found) in snapshot.apps.iter().enumerate() {
                    if launch_names(found, spec) {
                        running = true;
                        consider(
                            Candidate { window: None, app: Some(index), pid: Some(found.pid) },
                            None,
                            &mut worst,
                        );
                    }
                }
                if !running && enforce {
                    worst = worst.and(policy.check_launch(op, spec));
                }
            }
            Op::Activate { pid } | Op::Quit { pid } => {
                consider(snapshot.of_pid(*pid, None), None, &mut worst)
            }
            Op::FocusWindow { id } => {
                let candidate = snapshot.window_by_id(*id).map(|w| snapshot.of_window(w)).unwrap_or_default();
                consider(candidate, None, &mut worst);
            }
            Op::Read { target, .. } => match target {
                ReadTarget::Frontmost => match snapshot.frontmost_pid() {
                    Some(pid) => snapshot.all_of(pid).into_iter().for_each(|c| consider(c, None, &mut worst)),
                    None => consider(Candidate::default(), None, &mut worst),
                },
                ReadTarget::App(pid) => {
                    snapshot.all_of(*pid).into_iter().for_each(|c| consider(c, None, &mut worst))
                }
                ReadTarget::Window(id) => {
                    let candidate =
                        snapshot.window_by_id(*id).map(|w| snapshot.of_window(w)).unwrap_or_default();
                    consider(candidate, None, &mut worst);
                }
                ReadTarget::Point(p) => consider(snapshot.at_point(*p), None, &mut worst),
                ReadTarget::Element(id) => {
                    let found = self.inner.accessibility.element(id)?;
                    if enforce {
                        let owned = self.consider_element(id, &found, &snapshot, &mut |candidate| {
                            consider(candidate, None, &mut worst)
                        });
                        if let Err(reason) = owned {
                            worst = Decision::Deny(reason);
                        }
                    }
                    element = Some(found);
                }
                ReadTarget::None => {}
            },
            _ => {}
        }
        resolved.candidate = chosen.unwrap_or_default();
        resolved.element = element;
        resolved.snapshot = Some(snapshot);
        resolved.fresh = fresh;
        Ok(worst)
    }

    /// For a click or release on a menu (any window off the normal layer, or no window at all)
    /// or on the Dock, look at the element under the pointer: menu items titled *Quit*, *Log
    /// Out*, ... are refused, and so are Dock icons of denied apps.
    fn check_point_element(&self, p: Point, snapshot: &Snapshot, candidate: Candidate) -> Option<String> {
        let window = candidate.window.map(|i| &snapshot.windows[i]);
        let view = view_of(snapshot, candidate, None);
        let dock = is_dock(&view) && self.policy.has_target_rules();
        let menu = self.policy.checks_element_titles() && window.is_none_or(|w| w.layer != 0);
        if !(dock || menu) {
            return None;
        }
        let element = self.inner.accessibility.element_at(p).ok()?;
        self.check_element(&element, Some(view))
    }

    /// Whether pressing `button` at `p` may open a menu whose items the release then picks:
    /// the menu bar or an open menu (no window, or one off the normal layer), the Dock (press
    /// and hold), or any button but the left (context menus).
    fn may_open_menu(&self, snapshot: &Snapshot, p: Point, button: MouseButton) -> bool {
        let candidate = snapshot.at_point(p);
        let dock = self.policy.has_target_rules() && is_dock(&view_of(snapshot, candidate, None));
        let window = candidate.window.map(|i| &snapshot.windows[i]);
        let menu = window.is_none_or(|w| w.layer != 0) || button != MouseButton::Left;
        dock || (self.policy.checks_element_titles() && menu)
    }

    /// For a key that picks the highlighted item of an open menu (Return, Space): the
    /// element-title rules applied to that item. Menus are reachable from the keyboard (a
    /// click on the menu bar, `ctrl+F2`, the Help menu's search), and arrow keys or type-select
    /// highlight *Log Out…* as surely as the pointer does. Relies on the backend reporting the
    /// highlighted item as selected; an app that cannot be read is not checked.
    fn check_open_menu(&self, snapshot: &Snapshot) -> Option<String> {
        let mut owners: Vec<Pid> = snapshot
            .windows
            .iter()
            .filter(|w| w.on_screen && w.layer == POPUP_MENU_LEVEL)
            .map(|w| w.pid)
            .collect();
        owners.sort_unstable();
        owners.dedup();
        for pid in owners {
            let options = TreeOptions {
                target: TreeTarget::App(pid),
                max_depth: Some(MENU_DEPTH),
                timeout_ms: MENU_TIMEOUT_MS,
                ..TreeOptions::default()
            };
            let Ok(tree) = self.inner.accessibility.tree(&options) else { continue };
            let reason = tree
                .root
                .iter()
                .map(|(e, _)| e)
                .filter(|e| e.selected && e.role == "AXMenuItem")
                .find_map(|e| self.policy.element_denied(element_label(e)));
            dismantle(tree.root);
            if let Some(reason) = reason {
                return Some(format!("{reason} (it is highlighted in an open menu)"));
            }
        }
        None
    }

    /// Element-title rules, and for Dock items the app rules applied to the item's name.
    fn check_element(&self, element: &Element, owner: Option<TargetView<'_>>) -> Option<String> {
        let label = element_label(element);
        if let Some(reason) = self.policy.element_denied(label) {
            return Some(reason);
        }
        let dock_item = element.role == "AXDockItem" || owner.as_ref().is_some_and(is_dock);
        if dock_item && self.policy.has_target_rules() {
            let name = label?;
            let view = TargetView { app_name: Some(name), ..TargetView::default() };
            if let Some(reason) = self.policy.app_denied(&view) {
                return Some(format!("Dock item {name:?} opens a denied app: {reason}"));
            }
        }
        None
    }

    /// For local files: the file-type rules applied to where the path really leads.
    fn check_open_file(&self, target: &str) -> Decision {
        let Ok(parsed) = crate::url::split(target.trim()) else { return Decision::Allow };
        let Some(path) = parsed.path.as_deref() else { return Decision::Allow };
        let mut decision = Decision::Allow;
        if let Some((resolved, executable)) = resolve_file(path) {
            decision = self.policy.check_file(path, Some(&resolved), executable);
            if crate::url::extension(&resolved).as_deref() == Some("app") {
                decision = decision.and(self.policy.check_launch(&Op::Launch { app: &resolved }, &resolved));
            }
        }
        if crate::url::extension(path).as_deref() == Some("app") {
            decision = decision.and(self.policy.check_launch(&Op::Launch { app: path }, path));
        }
        decision
    }

    /// Feed every app / window that may own `element` to `consider`. `Err` is a reason to
    /// refuse outright because ownership cannot be established while target rules exist.
    fn consider_element(
        &self,
        id: &ElementId,
        element: &Element,
        snapshot: &Snapshot,
        consider: &mut dyn FnMut(Candidate),
    ) -> std::result::Result<(), String> {
        let centre = element.frame.filter(|f| !f.is_empty()).map(|f| f.center());
        let pid = match self.owner.as_ref().and_then(|owner| owner.owner_pid(id)) {
            Some(pid) => Some(pid),
            None => self.inner.accessibility.element_pid(id).ok().flatten(),
        };
        if let Some(pid) = pid {
            let own = |w: &WindowInfo| w.pid == pid && w.on_screen;
            let window = centre
                .and_then(|c| snapshot.windows.iter().position(|w| own(w) && w.bounds.contains(c)))
                .or_else(|| snapshot.windows.iter().position(own));
            consider(snapshot.of_pid(pid, window));
            return Ok(());
        }
        let Some(centre) = centre else {
            if self.policy.has_target_rules() {
                return Err(format!("cannot determine which app owns element {id} (it has no frame)"));
            }
            consider(Candidate::default());
            return Ok(());
        };
        // Without an owner the element could belong to any window under its centre: the
        // strictest verdict among them wins.
        let mut any = false;
        for (index, _) in
            snapshot.windows.iter().enumerate().filter(|(_, w)| w.on_screen && w.bounds.contains(centre))
        {
            any = true;
            consider(snapshot.of_window(index));
        }
        if !any {
            consider(Candidate::default());
        }
        Ok(())
    }

    /// Narrow the check-then-act race: re-read what the decision depended on and, if it
    /// changed, judge again from a fresh window list. `Err` is the refusal reason.
    fn revalidate(
        &self,
        op: &Op<'_>,
        resolved: &mut Resolved,
        confirmed: bool,
        now: Duration,
    ) -> std::result::Result<(), String> {
        let policy = &self.policy;
        if !policy.policy().resolution.revalidate || !policy.needs_target_for(op) {
            return Ok(());
        }
        let Some(snapshot) = resolved.snapshot.clone() else { return Ok(()) };
        // A list fetched while judging is microseconds old, unless a human was asked meanwhile.
        if resolved.fresh && !confirmed {
            return Ok(());
        }
        let unchanged = match op {
            Op::TypeText { .. } | Op::Key { .. } | Op::KeyDown { .. } => {
                let now_pid = self.inner.apps.frontmost_app().ok().map(|a| a.pid);
                now_pid.is_some() && now_pid == resolved.candidate.pid
            }
            // Scrolls, like hovering, are frequent and change nothing outside the window under
            // the pointer; they rely on the cache.
            Op::Click { at: p, .. } | Op::MouseDown { at: p, .. } => {
                let (fresh, _) = self.snapshot(now, true);
                fresh.error.is_none() && same_window(&snapshot, &fresh, *p)
            }
            Op::Drag { path, .. } => {
                let (fresh, _) = self.snapshot(now, true);
                fresh.error.is_none() && path.iter().all(|p| same_window(&snapshot, &fresh, *p))
            }
            _ => return Ok(()),
        };
        if unchanged {
            return Ok(());
        }
        self.invalidate();
        let mut again = Resolved::default();
        match self.judge(op, &mut again, now) {
            Ok(Decision::Allow) => {
                *resolved = again;
                Ok(())
            }
            Ok(decision) => Err(format!(
                "the target changed before delivery: {}",
                decision.reason().unwrap_or("it now needs confirmation")
            )),
            Err(e) => Err(format!("the target changed before delivery and could not be re-checked: {e}")),
        }
    }

    /// After a launch: the app rules applied to the app that actually started or came to the
    /// front, which a launcher that resolves names loosely may have picked for a spec the
    /// rules did not recognise.
    fn check_launched(&self, spec: &str, pid: Pid) -> Result<()> {
        if !self.policy.has_target_rules() {
            return Ok(());
        }
        self.invalidate();
        let apps = self.inner.apps.running_apps().unwrap_or_default();
        let Some(app) = apps.iter().find(|a| a.pid == pid) else { return Ok(()) };
        match self.policy.app_denied(&TargetView::of_app(app)) {
            Some(reason) => Err(Error::Blocked(format!(
                "launching {spec:?} started or activated pid {pid}, which is off-limits ({reason}); \
                 nothing can be sent to it"
            ))),
            None => Ok(()),
        }
    }

    /// Count an outcome (reads are not counted).
    fn count(&self, op: &Op<'_>, outcome: Outcome) {
        if !op.is_read() {
            self.counters.bump(outcome);
        }
    }

    /// The single choke point: decide, confirm, revalidate, perform (or not), track held
    /// input, audit. Reads go through here too; dry-run mode still performs them.
    fn gate<T>(
        &self,
        op: &Op<'_>,
        exec: impl FnOnce(&Resolved) -> Result<T>,
        dry: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let started = self.audit.as_ref().map(|_| Instant::now());
        let elapsed = |since: Option<Instant>| since.map_or(Duration::ZERO, |t| t.elapsed());
        let mut resolved = Resolved::default();
        if self.abort.is_aborted() {
            return Err(self.reject(op, Outcome::Aborted, &self.abort_reason(), &resolved, elapsed(started)));
        }
        let now = self.clock.now();
        if let Err(reason) = self.admit(op, now) {
            return Err(self.reject(op, Outcome::Denied, &reason, &resolved, elapsed(started)));
        }
        let decision = match self.judge(op, &mut resolved, now) {
            Ok(decision) => decision,
            Err(error) => {
                // The target could not be looked up; report the backend's own error.
                let reason = format!("target lookup failed: {error}");
                self.reject(op, Outcome::Denied, &reason, &resolved, elapsed(started));
                return Err(error);
            }
        };
        let dry_run = self.dry_run && !op.is_read();
        let (outcome, reason) = match decision {
            Decision::Allow => (if dry_run { Outcome::DryRun } else { Outcome::Allowed }, None),
            Decision::Deny(reason) => (Outcome::Denied, Some(reason)),
            Decision::Confirm(reason) if dry_run => {
                (Outcome::DryRun, Some(format!("would need confirmation: {reason}")))
            }
            Decision::Confirm(reason) => {
                let request = ConfirmRequest { op, reason: &reason, target: resolved.view() };
                if self.confirmer.confirm(&request) {
                    (Outcome::Confirmed, Some(reason))
                } else {
                    (Outcome::Refused, Some(format!("confirmation required and not given: {reason}")))
                }
            }
        };
        let check = elapsed(started);
        match outcome {
            Outcome::Denied | Outcome::Refused | Outcome::Aborted => {
                Err(self.reject(op, outcome, reason.as_deref().unwrap_or("denied"), &resolved, check))
            }
            Outcome::DryRun => {
                self.count(op, outcome);
                self.audit(op, outcome, reason.as_deref(), &resolved, check, None, None);
                dry()
            }
            Outcome::Allowed | Outcome::Confirmed => {
                // A human may have taken a while to confirm; the switch may have tripped since.
                if self.abort.is_aborted() {
                    return Err(self.reject(op, Outcome::Aborted, &self.abort_reason(), &resolved, check));
                }
                let confirmed = outcome == Outcome::Confirmed;
                if let Err(why) = self.revalidate(op, &mut resolved, confirmed, self.clock.now()) {
                    return Err(self.reject(op, Outcome::Denied, &why, &resolved, elapsed(started)));
                }
                self.count(op, outcome);
                let sends_escape = matches!(
                    op,
                    Op::Key { chord: KeyChord { key, .. } } | Op::KeyDown { chord: KeyChord { key, .. } } | Op::KeyUp { key }
                        if canonical_key(*key) == Key::Escape
                );
                let mark = || {
                    if !op.is_read() {
                        self.abort.mark_synthetic_input();
                    }
                    if sends_escape {
                        self.abort.mark_synthetic_escape();
                    }
                };
                mark();
                let exec_started = started.map(|_| Instant::now());
                let result = exec(&resolved);
                let exec_time = exec_started.map(|t| t.elapsed());
                mark();
                self.after(op, result.is_ok(), &mut resolved);
                self.audit(
                    op,
                    outcome,
                    reason.as_deref(),
                    &resolved,
                    check,
                    exec_time,
                    result.as_ref().err(),
                );
                result
            }
        }
    }

    /// Count, audit and build the error for an action that will not be performed.
    fn reject(
        &self,
        op: &Op<'_>,
        outcome: Outcome,
        reason: &str,
        resolved: &Resolved,
        check: Duration,
    ) -> Error {
        self.count(op, outcome);
        let mut reason = Cow::Borrowed(reason);
        if let Op::MouseUp { button, .. } = op {
            // Never leave a button stuck because its release point was refused: let go where
            // the pointer was last allowed to be.
            let held = {
                let mut held = lock(&self.held);
                held.buttons.iter().position(|(b, _)| b == button).map(|i| held.buttons.swap_remove(i))
            };
            if let Some((button, at)) = held {
                let _ = self.inner.input.mouse_up(at, button, 1, Modifiers::NONE);
                reason =
                    Cow::Owned(format!("{reason}; the button was released at ({}, {}) instead", at.x, at.y));
            }
        }
        self.audit(op, outcome, Some(&reason), resolved, check, None, None);
        match outcome {
            Outcome::Aborted => Error::Cancelled(reason.into_owned()),
            _ => Error::Blocked(reason.into_owned()),
        }
    }

    /// Bookkeeping after an action reached the backend.
    fn after(&self, op: &Op<'_>, ok: bool, resolved: &mut Resolved) {
        match op {
            Op::MouseDown { at, button } if ok => {
                let mut held = lock(&self.held);
                held.buttons.retain(|(b, _)| b != button);
                held.buttons.push((*button, *at));
            }
            Op::MouseUp { button, .. } => lock(&self.held).buttons.retain(|(b, _)| b != button),
            Op::DragTo { to, button } if ok => {
                if let Some(entry) = lock(&self.held).buttons.iter_mut().find(|(b, _)| b == button) {
                    entry.1 = *to;
                }
            }
            // Presses are recorded by the code that delivers them, which knows the modifiers.
            Op::KeyUp { key } => {
                let mut held = lock(&self.held);
                // One release lets go of the latest press of that key.
                if let Some(i) = held.keys.iter().rposition(|(k, _)| k == key) {
                    held.keys.remove(i);
                }
                self.keys_held.store(!held.keys.is_empty(), Ordering::Release);
            }
            _ => {}
        }
        if self.invalidate_on_action && op.changes_focus() {
            self.invalidate();
        }
        if ok && op.is_keyboard_input() && self.policy.policy().resolution.verify_after {
            if let (Some(before), Ok(now)) = (resolved.candidate.pid, self.inner.apps.frontmost_app()) {
                if now.pid != before {
                    self.invalidate();
                    resolved.note = Some(format!(
                        "the frontmost app changed during delivery (pid {before} -> {} {})",
                        now.pid, now.name
                    ));
                }
            }
        }
        // If the switch tripped while the press was in flight, its release hook may already
        // have run and missed this press.
        if matches!(op, Op::MouseDown { .. } | Op::KeyDown { .. }) && self.abort.is_aborted() {
            self.release_held();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn audit(
        &self,
        op: &Op<'_>,
        outcome: Outcome,
        reason: Option<&str>,
        resolved: &Resolved,
        check: Duration,
        exec: Option<Duration>,
        error: Option<&Error>,
    ) {
        let Some(log) = &self.audit else { return };
        if op.is_read() && !self.reads().audited {
            return;
        }
        let mut record = AuditRecord::new(op.kind(), outcome);
        record.reason = reason.map(Cow::Borrowed);
        match op {
            Op::MouseMove { to: p }
            | Op::Click { at: p, .. }
            | Op::MouseDown { at: p, .. }
            | Op::MouseUp { at: p, .. }
            | Op::DragTo { to: p, .. }
            | Op::Scroll { at: p, .. } => record.points = Cow::Borrowed(std::slice::from_ref(p)),
            Op::Drag { path, .. } => record.points = Cow::Borrowed(path),
            Op::TypeText { text } => record.text = Some(log.digest(text)),
            Op::Key { chord } | Op::KeyDown { chord } => record.key = Some(Cow::Owned(chord.to_string())),
            Op::KeyUp { key } => record.key = Some(Cow::Owned(key.name())),
            Op::Wait { ms } => record.subject = Some(Cow::Owned(format!("{ms} ms"))),
            Op::Press { element, action } => {
                record.element = Some(Cow::Borrowed(element.as_str()));
                record.subject = Some(Cow::Borrowed(action));
            }
            Op::SetValue { element, value } => {
                record.element = Some(Cow::Borrowed(element.as_str()));
                record.text = Some(log.digest(value));
            }
            Op::Focus { element } => record.element = Some(Cow::Borrowed(element.as_str())),
            Op::Launch { app } => record.subject = Some(Cow::Borrowed(app)),
            Op::Activate { pid } | Op::Quit { pid } => record.pid = Some(*pid),
            Op::FocusWindow { id } => record.window_id = Some(id.0),
            Op::Open { target } => record.subject = Some(log.loggable_url(target)),
            Op::Read { target, .. } => match target {
                ReadTarget::App(pid) => record.pid = Some(*pid),
                ReadTarget::Window(id) => record.window_id = Some(id.0),
                ReadTarget::Point(p) => record.points = Cow::Borrowed(std::slice::from_ref(p)),
                ReadTarget::Element(id) => record.element = Some(Cow::Borrowed(id.as_str())),
                ReadTarget::Frontmost | ReadTarget::None => {}
            },
            Op::Capture | Op::Unknown { .. } => {}
        }
        let view = resolved.view();
        record.pid = record.pid.or(view.pid);
        record.app = view.app_name.map(Cow::Borrowed);
        record.bundle_id = view.bundle_id.map(Cow::Borrowed);
        record.window_id = record.window_id.or(view.window_id.map(|id| id.0));
        if log.options().log_window_titles {
            record.window = view.window_title.map(Cow::Borrowed);
        }
        record.role = view.element_role.map(Cow::Borrowed);
        record.check_ns = check.as_nanos() as u64;
        record.exec_us = exec.map(|d| d.as_micros() as u64);
        let error_text = match (error, &resolved.note) {
            (Some(e), Some(note)) => Some(format!("{e}; {note}")),
            (Some(e), None) => Some(e.to_string()),
            (None, Some(note)) => Some(note.clone()),
            (None, None) => None,
        };
        record.error = error_text.as_deref().map(Cow::Borrowed);
        // A failed write is remembered by the log; `admit` refuses the next action.
        let _ = log.append(&mut record);
    }

    /// Sleep that gives up as soon as the kill switch, or a [`cu_core::Interrupt`] the call
    /// runs inside (a frontend's own stop, such as the daemon's kill switch or `cancel`), trips.
    fn wait(&self, duration: Duration) -> Result<()> {
        const SLICE: Duration = Interrupt::SLICE;
        let deadline = Instant::now() + duration;
        loop {
            if self.abort.is_aborted() {
                return Err(self.cancelled());
            }
            Interrupt::check()?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(SLICE));
        }
    }

    /// A drag with its pauses taken here, so the kill switch is honoured between steps. While
    /// it runs the button is registered as held, so an abort releases it at once. With
    /// `check_release`, the element under the release point is checked once the button is
    /// down (a menu may have opened); if it is refused the button is let go where it went down.
    fn drag(
        &self,
        path: &[Point],
        button: MouseButton,
        duration: Duration,
        check_release: bool,
    ) -> Result<()> {
        let input = &self.inner.input;
        if duration.is_zero() && !check_release {
            // Nothing to interrupt: let the backend do it its own way.
            return input.drag(path, button, duration);
        }
        let (&first, rest) =
            path.split_first().ok_or_else(|| Error::InvalidArgument("drag path is empty".into()))?;
        let pause = duration.checked_div(rest.len().max(1) as u32).unwrap_or_default();
        input.mouse_move(first)?;
        input.mouse_down(first, button, 1, Modifiers::NONE)?;
        let track = |at: Point| {
            let mut held = lock(&self.held);
            held.buttons.retain(|(b, _)| *b != button);
            held.buttons.push((button, at));
        };
        track(first);
        let mut at = first;
        let moved = rest.iter().try_for_each(|&p| {
            self.wait(pause)?;
            input.mouse_drag_to(p, button)?;
            at = p;
            if let Some(entry) = lock(&self.held).buttons.iter_mut().find(|(b, _)| *b == button) {
                entry.1 = p;
            }
            Ok(())
        });
        let refused = match &moved {
            Ok(()) if check_release => {
                let (snapshot, _) = self.snapshot(self.clock.now(), true);
                self.check_point_element(at, &snapshot, snapshot.at_point(at))
            }
            _ => None,
        };
        let moved = match refused {
            Some(reason) => {
                let reason =
                    format!("{reason}; the button was released at ({}, {}) instead", first.x, first.y);
                if at != first {
                    let _ = input.mouse_drag_to(first, button);
                }
                at = first;
                Err(Error::Blocked(reason))
            }
            None => moved,
        };
        // The abort hook may already have let go; release only if the button is still ours.
        let still_held = {
            let mut held = lock(&self.held);
            let index = held.buttons.iter().position(|(b, _)| *b == button);
            index.map(|i| held.buttons.swap_remove(i)).is_some()
        };
        let released = if still_held { input.mouse_up(at, button, 1, Modifiers::NONE) } else { Ok(()) };
        moved.and(released)
    }

    /// Type text, in pieces when it is long: between pieces the kill switch is checked and,
    /// with revalidation on, so is the frontmost app the text was judged for.
    fn type_text(&self, text: &str, target: Option<Pid>) -> Result<()> {
        let input = &self.inner.input;
        if text.len() <= TEXT_CHUNK {
            return input.type_text(text);
        }
        let watch_focus =
            self.policy.policy().resolution.revalidate && self.policy.needs_target() && target.is_some();
        let total = text.chars().count();
        let (mut rest, mut typed) = (text, 0usize);
        while !rest.is_empty() {
            if typed > 0 {
                if self.abort.is_aborted() {
                    return Err(Error::Cancelled(format!(
                        "{}; {typed} of {total} characters were typed",
                        self.abort_reason()
                    )));
                }
                if Interrupt::interrupted() {
                    return Err(Error::Cancelled(format!(
                        "interrupted; {typed} of {total} characters were typed"
                    )));
                }
                if watch_focus && self.inner.apps.frontmost_app().ok().map(|a| a.pid) != target {
                    self.invalidate();
                    return Err(Error::Blocked(format!(
                        "the frontmost app changed while typing; {typed} of {total} characters were typed"
                    )));
                }
            }
            let mut cut = TEXT_CHUNK.min(rest.len());
            while !rest.is_char_boundary(cut) {
                cut -= 1;
            }
            // Keep a CR LF pair together.
            if rest.as_bytes()[cut - 1] == b'\r' && rest.as_bytes().get(cut) == Some(&b'\n') {
                cut += 1;
            }
            let (piece, tail) = rest.split_at(cut);
            input.type_text(piece)?;
            typed += piece.chars().count();
            rest = tail;
        }
        Ok(())
    }

    fn perform(&self, action: &Action) -> Result<()> {
        let held = match action {
            Action::Key { .. } | Action::KeyDown { .. } => self.held_modifiers(),
            _ => Modifiers::NONE,
        };
        let op = Op::from_action(action, held, || self.inner.input.cursor_position())?;
        let done = || Ok(());
        let input = &self.inner.input;
        // Pointer actions are delivered at the point that was checked, never re-read from the
        // cursor, which may have moved in between.
        match (action, &op) {
            (Action::Wait { ms }, _) => {
                self.gate(&op, |_| self.wait(Duration::from_millis(u64::from(*ms))), done)
            }
            (Action::Press { element, action }, _) => {
                let name = action.as_deref().unwrap_or("AXPress");
                self.gate(&op, |_| self.inner.accessibility.perform_action(element, name), done)
            }
            (Action::SetValue { element, value }, _) => {
                self.gate(&op, |_| self.inner.accessibility.set_value(element, value), done)
            }
            (Action::Focus { element }, _) => {
                self.gate(&op, |_| self.inner.accessibility.focus(element), done)
            }
            (Action::Click { button, count, modifiers, .. }, Op::Click { at, .. }) => {
                self.gate(&op, |_| input.click(*at, *button, *count, *modifiers), done)
            }
            (Action::MouseDown { at: given, button }, Op::MouseDown { at, .. }) => self.gate(
                &op,
                |_| {
                    if given.is_some() {
                        input.mouse_move(*at)?;
                    }
                    input.mouse_down(*at, *button, 1, Modifiers::NONE)
                },
                done,
            ),
            (Action::MouseUp { at: given, button }, Op::MouseUp { at, .. }) => self.gate(
                &op,
                |_| {
                    if given.is_some() {
                        input.mouse_drag_to(*at, *button)?;
                    }
                    input.mouse_up(*at, *button, 1, Modifiers::NONE)
                },
                done,
            ),
            (Action::Scroll { dx, dy, .. }, Op::Scroll { at, .. }) => {
                self.gate(&op, |_| input.scroll(Some(*at), *dx, *dy), done)
            }
            (Action::Drag { path, button, duration_ms }, _) => self.gate(
                &op,
                |r| self.drag(path, *button, Duration::from_millis(u64::from(*duration_ms)), r.check_release),
                done,
            ),
            (Action::TypeText { text }, _) => self.gate(&op, |r| self.type_text(text, r.candidate.pid), done),
            (Action::KeyDown { key }, _) => self.gate(
                &op,
                |_| {
                    input.perform(action)?;
                    self.hold_key(*key, Modifiers::NONE);
                    Ok(())
                },
                done,
            ),
            _ => self.gate(&op, |_| input.perform(action), done),
        }
    }

    /// Run a read through the gate.
    fn read<T>(
        &self,
        what: &'static str,
        target: ReadTarget<'_>,
        exec: impl FnOnce(&Resolved) -> Result<T>,
    ) -> Result<T> {
        let op = Op::Read { what, target };
        self.gate(&op, exec, || unreachable!("reads are performed in dry-run mode"))
    }

    /// After a tree read: refuse it if what came back belongs to an app other than the one
    /// that was judged and that app is not plainly allowed (focus moved during the read).
    fn check_tree_owner(&self, judged: Option<Pid>, tree: &Tree) -> Result<()> {
        if judged == Some(tree.pid)
            || !self.policy.needs_target_for(&Op::Read { what: "tree", target: ReadTarget::App(tree.pid) })
        {
            return Ok(());
        }
        let op = Op::Read { what: "tree", target: ReadTarget::App(tree.pid) };
        match self.judge(&op, &mut Resolved::default(), self.clock.now())? {
            Decision::Allow => Ok(()),
            decision => Err(Error::Blocked(format!(
                "reading the UI tree refused: focus moved to another app during the read ({})",
                decision.reason().unwrap_or("needs confirmation")
            ))),
        }
    }
}

/// Whether the window under `p` is the same in both lists.
fn same_window(before: &Snapshot, after: &Snapshot, p: Point) -> bool {
    let id = |s: &Snapshot| s.window_at(p).map(|i| (s.windows[i].id, s.windows[i].pid));
    id(before) == id(after)
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.release_held();
    }
}

struct GuardedInput(Arc<Shared>);

impl InputDriver for GuardedInput {
    fn cursor_position(&self) -> Result<Point> {
        self.0.inner.input.cursor_position()
    }

    fn mouse_move(&self, to: Point) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::MouseMove { to }, |_| s.inner.input.mouse_move(to), || Ok(()))
    }

    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> Result<()> {
        let s = &self.0;
        let exec = |_: &Resolved| s.inner.input.mouse_down(at, button, click_count, modifiers);
        s.gate(&Op::MouseDown { at, button }, exec, || Ok(()))
    }

    fn mouse_up(&self, at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers) -> Result<()> {
        let s = &self.0;
        let exec = |_: &Resolved| s.inner.input.mouse_up(at, button, click_count, modifiers);
        s.gate(&Op::MouseUp { at, button }, exec, || Ok(()))
    }

    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::DragTo { to, button }, |_| s.inner.input.mouse_drag_to(to, button), || Ok(()))
    }

    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        let s = &self.0;
        let target = match at {
            Some(p) => p,
            None => s.inner.input.cursor_position()?,
        };
        s.gate(&Op::Scroll { at: target, dx, dy }, |_| s.inner.input.scroll(Some(target), dx, dy), || Ok(()))
    }

    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        let s = &self.0;
        let chord = KeyChord::new(key, modifiers.union(s.held_modifiers()));
        let exec = |_: &Resolved| {
            s.inner.input.key_down(key, modifiers)?;
            // The driver keeps these modifiers down until the key comes up: whatever is sent
            // meanwhile is sent with them, so the guard must judge it with them.
            s.hold_key(key, modifiers);
            Ok(())
        };
        s.gate(&Op::KeyDown { chord }, exec, || Ok(()))
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::KeyUp { key }, |_| s.inner.input.key_up(key, modifiers), || Ok(()))
    }

    fn type_text(&self, text: &str) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::TypeText { text }, |r| s.type_text(text, r.candidate.pid), || Ok(()))
    }

    /// Releases what the guard holds, then whatever the backend itself still holds. Not
    /// gated: letting go is always allowed.
    fn release_all(&self) -> Result<()> {
        self.0.release_held();
        self.0.inner.input.release_all()
    }

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        let s = &self.0;
        let exec = |_: &Resolved| s.inner.input.click(at, button, count, modifiers);
        s.gate(&Op::Click { at, button, count }, exec, || Ok(()))
    }

    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        let s = &self.0;
        let effective = KeyChord::new(chord.key, chord.modifiers.union(s.held_modifiers()));
        s.gate(&Op::Key { chord: effective }, |_| s.inner.input.key_chord(chord), || Ok(()))
    }

    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Drag { path, button }, |r| s.drag(path, button, duration, r.check_release), || Ok(()))
    }

    fn perform(&self, action: &Action) -> Result<()> {
        self.0.perform(action)
    }
}

struct GuardedAccessibility(Arc<Shared>);

impl Accessibility for GuardedAccessibility {
    fn is_trusted(&self) -> bool {
        self.0.inner.accessibility.is_trusted()
    }

    fn tree(&self, options: &TreeOptions) -> Result<Tree> {
        let s = &self.0;
        let target = match options.target {
            TreeTarget::FocusedApp => ReadTarget::Frontmost,
            TreeTarget::App(pid) => ReadTarget::App(pid),
            TreeTarget::Window(id) => ReadTarget::Window(id),
        };
        s.read("tree", target, |resolved| {
            let tree = s.inner.accessibility.tree(options)?;
            // Focus may have moved between the check and the read: check what came back.
            let judged = resolved.snapshot.as_ref().map(|_| resolved.candidate.pid).unwrap_or(Some(tree.pid));
            s.check_tree_owner(judged, &tree)?;
            Ok(tree)
        })
    }

    fn element_at(&self, point: Point) -> Result<Element> {
        let s = &self.0;
        s.read("element_at", ReadTarget::Point(point), |_| s.inner.accessibility.element_at(point))
    }

    fn focused_element(&self) -> Result<Element> {
        let s = &self.0;
        s.read("focused_element", ReadTarget::Frontmost, |_| s.inner.accessibility.focused_element())
    }

    fn element(&self, id: &ElementId) -> Result<Element> {
        let s = &self.0;
        s.read("element", ReadTarget::Element(id), |resolved| match &resolved.element {
            Some(element) => Ok(element.clone()),
            None => s.inner.accessibility.element(id),
        })
    }

    fn perform_action(&self, id: &ElementId, action: &str) -> Result<()> {
        let s = &self.0;
        let exec = |_: &Resolved| s.inner.accessibility.perform_action(id, action);
        s.gate(&Op::Press { element: id, action }, exec, || Ok(()))
    }

    fn set_value(&self, id: &ElementId, value: &str) -> Result<()> {
        let s = &self.0;
        let exec = |_: &Resolved| s.inner.accessibility.set_value(id, value);
        s.gate(&Op::SetValue { element: id, value }, exec, || Ok(()))
    }

    fn focus(&self, id: &ElementId) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Focus { element: id }, |_| s.inner.accessibility.focus(id), || Ok(()))
    }

    fn element_pid(&self, id: &ElementId) -> Result<Option<Pid>> {
        self.0.inner.accessibility.element_pid(id)
    }
}

struct GuardedApps(Arc<Shared>);

impl AppControl for GuardedApps {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        self.0.inner.apps.running_apps()
    }

    fn frontmost_app(&self) -> Result<AppInfo> {
        self.0.inner.apps.frontmost_app()
    }

    /// The window list, with the titles of denied windows blanked when
    /// [`ReadRules::hide_denied_titles`](crate::ReadRules) is on.
    fn windows(&self) -> Result<Vec<WindowInfo>> {
        let s = &self.0;
        let mut windows = s.inner.apps.windows()?;
        if s.reads().hide_denied_titles && s.policy.has_target_rules() {
            let (snapshot, _) = s.snapshot(s.clock.now(), false);
            for window in &mut windows {
                let app = snapshot.apps.iter().find(|a| a.pid == window.pid);
                if s.policy.target_denied(&TargetView::of_window(window, app)).is_some() {
                    window.title.clear();
                }
            }
        }
        Ok(windows)
    }

    /// Launches the spec exactly as checked: surrounding whitespace is removed first. The
    /// launcher may still resolve a partial or misspelled name to some other app, so the app
    /// that actually came up is checked against the app rules too; if it is off-limits the
    /// call fails with `Error::Blocked` (it is running, but nothing can be sent to it).
    fn launch(&self, app: &str) -> Result<Pid> {
        let s = &self.0;
        let app = app.trim();
        let dry = || {
            // Nothing is launched in a dry run: report the pid if it is already running, else 0.
            let running = s.inner.apps.running_apps().unwrap_or_default();
            Ok(running.iter().find(|a| launch_names(a, app)).map_or(0, |a| a.pid))
        };
        let exec = |_: &Resolved| {
            let pid = s.inner.apps.launch(app)?;
            s.check_launched(app, pid)?;
            Ok(pid)
        };
        s.gate(&Op::Launch { app }, exec, dry)
    }

    fn activate(&self, pid: Pid) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Activate { pid }, |_| s.inner.apps.activate(pid), || Ok(()))
    }

    fn quit(&self, pid: Pid) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Quit { pid }, |_| s.inner.apps.quit(pid), || Ok(()))
    }

    fn focus_window(&self, id: WindowId) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::FocusWindow { id }, |_| s.inner.apps.focus_window(id), || Ok(()))
    }

    /// Opens the target exactly as checked: surrounding whitespace is removed first.
    fn open(&self, target: &str) -> Result<()> {
        let s = &self.0;
        let target = target.trim();
        s.gate(&Op::Open { target }, |_| s.inner.apps.open(target), || Ok(()))
    }

    fn hide(&self, pid: Pid) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Activate { pid }, |_| s.inner.apps.hide(pid), || Ok(()))
    }

    fn unhide(&self, pid: Pid) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Activate { pid }, |_| s.inner.apps.unhide(pid), || Ok(()))
    }
}

struct GuardedScreen(Arc<Shared>);

impl GuardedScreen {
    /// Capture and redact. `Err((outcome, error))`: the outcome says whether the guard refused.
    fn capture_checked(
        &self,
        options: &CaptureOptions,
    ) -> std::result::Result<(Frame, usize), (Outcome, Error)> {
        let s = &self.0;
        let refuse = |outcome, reason: String| (outcome, Error::Blocked(reason));
        if s.abort.is_aborted() {
            return Err((Outcome::Aborted, s.cancelled()));
        }
        if let Decision::Deny(reason) | Decision::Confirm(reason) = s.policy.check_static(&Op::Capture) {
            return Err(refuse(Outcome::Denied, reason));
        }
        if let CaptureTarget::Window(id) = options.target {
            // A window capture is a targeted read: limits, deny rules, and the sensitive
            // detector when `reads.sensitive` is on.
            s.read("capture_window", ReadTarget::Window(id), |_| Ok(())).map_err(|e| match e {
                Error::Cancelled(_) => (Outcome::Aborted, e),
                e => (Outcome::Denied, e),
            })?;
        } else if let Err(reason) = s.admit(&Op::Capture, s.clock.now()) {
            return Err(refuse(Outcome::Denied, reason));
        }
        let frame = s.inner.screen.capture(options).map_err(|e| (Outcome::Allowed, e))?;
        if !s.redacts_frames {
            return Ok((frame, 0));
        }
        // List windows after the capture, so a window that just appeared is still covered.
        let rects = s
            .current_redactions()
            .map_err(|error| refuse(Outcome::Denied, format!("cannot redact the screenshot: {error}")))?;
        Ok((redact_frame(frame, &rects), rects.len()))
    }
}

impl Shared {
    /// The rectangles screenshots must black out right now. `Err` when the window list cannot
    /// be read and target rules depend on it.
    fn current_redactions(&self) -> std::result::Result<Vec<Rect>, String> {
        let (snapshot, _) = self.snapshot(self.clock.now(), true);
        if let (true, Some(error)) = (self.policy.has_target_rules(), &snapshot.error) {
            return Err(error.to_string());
        }
        let tree = self
            .policy
            .policy()
            .screenshots
            .redact_secure_fields
            .then(|| self.inner.accessibility.tree(&TreeOptions::default()).ok())
            .flatten();
        let trees: Vec<&Element> = tree.iter().map(|t| &t.root).collect();
        let rects = redaction_rects(&self.policy, &snapshot.windows, &snapshot.apps, &trees);
        if let Some(tree) = tree {
            dismantle(tree.root);
        }
        Ok(rects)
    }
}

/// Drop a tree without recursion: it comes from another application and may be deeper than
/// `Element`'s derived (recursive) `Drop` survives.
fn dismantle(root: Element) {
    let mut stack = vec![root];
    while let Some(mut e) = stack.pop() {
        stack.append(&mut e.children);
    }
}

impl ScreenCapture for GuardedScreen {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        self.0.inner.screen.displays()
    }

    /// The wrapped backend's answer: the OS permission, not whether the policy allows capture.
    fn has_permission(&self) -> Option<bool> {
        self.0.inner.screen.has_permission()
    }

    fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        let s = &self.0;
        let started = s.audit.as_ref().map(|_| Instant::now());
        let result = self.capture_checked(options);
        if let Some(log) = &s.audit {
            let (outcome, note) = match &result {
                Ok((_, 0)) => (Outcome::Allowed, None),
                Ok((_, n)) => (Outcome::Allowed, Some(format!("{n} region(s) blacked out"))),
                Err((outcome, error)) => (*outcome, Some(error.to_string())),
            };
            let mut record = AuditRecord::new("capture", outcome);
            match (&result, note.as_deref()) {
                (Ok(_), note) => record.subject = note.map(Cow::Borrowed),
                (Err((Outcome::Allowed, _)), note) => record.error = note.map(Cow::Borrowed),
                (Err(_), note) => record.reason = note.map(Cow::Borrowed),
            }
            record.exec_us = started.map(|t| t.elapsed().as_micros() as u64);
            let _ = log.append(&mut record);
        }
        result.map(|(frame, _)| frame).map_err(|(_, error)| error)
    }
}

/// OCR through the guard: the kill switch, and the read rate limit and audit when
/// configured. Frames from the guarded capture are already redacted; text found where a
/// screenshot would be blacked out is dropped as well, because the frame being read may not
/// have come through the guard (an older capture, an upload, another backend) and a
/// recognizer is free to read through or around the black boxes.
struct GuardedOcr(Arc<Shared>, Arc<dyn TextRecognizer>);

impl TextRecognizer for GuardedOcr {
    fn recognize(&self, frame: &Frame) -> Result<Vec<TextRegion>> {
        let s = &self.0;
        s.read("ocr", ReadTarget::None, |_| {
            let mut regions = self.1.recognize(frame)?;
            if s.redacts_frames && !regions.is_empty() {
                let rects = s
                    .current_redactions()
                    .map_err(|e| Error::Blocked(format!("cannot redact OCR text: {e}")))?;
                regions.retain(|r| !rects.iter().any(|rect| covers(rect, &r.bounds)));
            }
            Ok(regions)
        })
    }
}

/// Whether text at `bounds` falls under the redaction `rect`. Non-finite bounds count as
/// covered (fail closed), like the pixels of such a rectangle.
fn covers(rect: &Rect, bounds: &Rect) -> bool {
    let finite = [bounds.x, bounds.y, bounds.width, bounds.height].iter().all(|v| v.is_finite());
    !finite || rect.intersects(bounds) || rect.contains(bounds.center())
}

/// Configures a [`GuardedBackend`].
pub struct GuardBuilder {
    inner: Backend,
    policy: Policy,
    dry_run: Option<bool>,
    abort: Option<AbortHandle>,
    clock: Option<Arc<dyn Clock>>,
    confirmer: Option<Arc<dyn Confirmer>>,
    owner: Option<Arc<dyn ElementOwner>>,
    audit: Option<Arc<AuditLog>>,
}

impl GuardBuilder {
    /// Ask this confirmer whenever the policy says an action needs approval. Without one,
    /// such actions are refused.
    pub fn confirmer(mut self, confirmer: impl Confirmer + 'static) -> Self {
        self.confirmer = Some(Arc::new(confirmer));
        self
    }

    /// Use an existing kill switch (for example one a hotkey watcher already holds).
    pub fn abort_handle(mut self, abort: AbortHandle) -> Self {
        self.abort = Some(abort);
        self
    }

    /// Write to this audit log, overriding `policy.audit.path`.
    pub fn audit_log(mut self, log: Arc<AuditLog>) -> Self {
        self.audit = Some(log);
        self
    }

    /// Override `policy.dry_run`.
    pub fn dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = Some(dry_run);
        self
    }

    /// Replace the clock behind rate limits, session duration and cache expiry.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Supply element ownership so element actions are attributed to the right app exactly.
    /// Takes precedence over the backend's own `element_pid`.
    pub fn element_owner(mut self, owner: impl ElementOwner + 'static) -> Self {
        self.owner = Some(Arc::new(owner));
        self
    }

    /// Validate the policy, open the audit log if the policy names one, and build the guard.
    pub fn build(self) -> Result<GuardedBackend> {
        let audit = match self.audit {
            Some(log) => Some(log),
            None => AuditLog::from_options(&self.policy.audit)?.map(Arc::new),
        };
        let policy = CompiledPolicy::new(self.policy)?;
        let clock = self.clock.unwrap_or_else(|| Arc::new(SystemClock::default()));
        let now = clock.now();
        let raw = policy.policy();
        let shots = &raw.screenshots;
        let redacts_frames = (shots.redact_denied_windows && policy.has_target_rules())
            || (shots.redact_sensitive_windows && policy.detects_sensitive())
            || (shots.redact_denied_regions && !raw.regions.deny.is_empty())
            || shots.redact_secure_fields;
        let shared = Arc::new(Shared {
            dry_run: self.dry_run.unwrap_or(raw.dry_run),
            limiter: RateLimiter::new(raw.limits.actions_per_second, raw.limits.burst, now),
            session: SessionLimits::new(raw.limits.max_session_secs, raw.limits.max_actions, now),
            cache_ttl: Duration::from_millis(u64::from(raw.resolution.cache_ms)),
            invalidate_on_action: raw.resolution.invalidate_on_action,
            redacts_frames,
            inner: self.inner,
            policy,
            abort: self.abort.unwrap_or_default(),
            clock,
            confirmer: self.confirmer.unwrap_or_else(|| Arc::new(DenyAll)),
            owner: self.owner,
            audit,
            cache: Mutex::new(None),
            held: Mutex::new(Held::default()),
            keys_held: std::sync::atomic::AtomicBool::new(false),
            counters: Counters::default(),
        });
        let weak = Arc::downgrade(&shared);
        shared.abort.on_abort(move |reason| {
            let Some(shared) = weak.upgrade() else { return };
            shared.release_held();
            // Whatever the backend holds that the guard did not see (a press inside a composite
            // action in flight on another thread).
            let _ = shared.inner.input.release_all();
            if let Some(log) = &shared.audit {
                let mut record = AuditRecord::new("abort", Outcome::Aborted);
                record.reason = Some(Cow::Borrowed(reason));
                let _ = log.append(&mut record);
            }
        });
        let ocr = shared
            .inner
            .ocr
            .clone()
            .map(|ocr| Arc::new(GuardedOcr(shared.clone(), ocr)) as Arc<dyn TextRecognizer>);
        let backend = Backend {
            screen: Arc::new(GuardedScreen(shared.clone())),
            input: Arc::new(GuardedInput(shared.clone())),
            accessibility: Arc::new(GuardedAccessibility(shared.clone())),
            apps: Arc::new(GuardedApps(shared.clone())),
            ocr,
        };
        Ok(GuardedBackend { shared, backend })
    }
}

/// A [`Backend`] wrapped in a safety policy.
///
/// Build one around the real backend and hand [`backend`](Self::backend) to the frontend:
/// every call through its trait objects is checked against the policy, rate-limited, optionally
/// confirmed by a human, written to the audit log, and stopped dead once the
/// [`AbortHandle`] trips. Refusals surface as `Error::Blocked` with the reason; actions stopped
/// by the kill switch as `Error::Cancelled`.
///
/// ```
/// use cu_core::{mock::MockComputer, Action, Error, Point};
/// use cu_safety::{GuardedBackend, Policy};
///
/// let mock = MockComputer::new();
/// let guard = GuardedBackend::new(mock.backend(), Policy::default()).unwrap();
/// let backend = guard.backend();
///
/// backend.perform(&Action::click(Point::new(320.0, 410.0))).unwrap();
/// let quit = Action::key("cmd+q".parse::<cu_core::KeyChord>().unwrap());
/// assert!(matches!(backend.perform(&quit), Err(Error::Blocked(_))));
///
/// guard.abort_handle().abort("user took over");
/// let stopped = backend.perform(&Action::click(Point::new(320.0, 410.0)));
/// assert!(matches!(stopped, Err(Error::Cancelled(_))));
/// ```
#[derive(Clone)]
pub struct GuardedBackend {
    shared: Arc<Shared>,
    backend: Backend,
}

impl std::fmt::Debug for GuardedBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuardedBackend")
            .field("dry_run", &self.shared.dry_run)
            .field("aborted", &self.shared.abort.is_aborted())
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl GuardedBackend {
    /// Wrap `inner` with `policy`, the default (refusing) confirmer, a fresh kill switch, the
    /// system clock, and the audit log named by `policy.audit.path`, if any.
    pub fn new(inner: Backend, policy: Policy) -> Result<Self> {
        Self::builder(inner, policy).build()
    }

    pub fn builder(inner: Backend, policy: Policy) -> GuardBuilder {
        GuardBuilder {
            inner,
            policy,
            dry_run: None,
            abort: None,
            clock: None,
            confirmer: None,
            owner: None,
            audit: None,
        }
    }

    /// The guarded backend to hand to a frontend. Clones share the same limits and state.
    pub fn backend(&self) -> Backend {
        self.backend.clone()
    }

    /// The kill switch.
    pub fn abort_handle(&self) -> AbortHandle {
        self.shared.abort.clone()
    }

    pub fn policy(&self) -> &Policy {
        self.shared.policy.policy()
    }

    pub fn is_dry_run(&self) -> bool {
        self.shared.dry_run
    }

    pub fn audit_log(&self) -> Option<&Arc<AuditLog>> {
        self.shared.audit.as_ref()
    }

    /// Perform an action through the guard (same as `self.backend().perform(action)`).
    pub fn perform(&self, action: &Action) -> Result<()> {
        self.shared.perform(action)
    }

    /// What the policy would say about `action` right now, without performing it, asking the
    /// confirmer, spending a rate-limit token or writing to the audit log. Limits and the kill
    /// switch are not consulted. `Err` means the target could not be looked up.
    pub fn evaluate(&self, action: &Action) -> Result<Decision> {
        let shared = &self.shared;
        let held = shared.held_modifiers();
        let op = Op::from_action(action, held, || shared.inner.input.cursor_position())?;
        shared.judge(&op, &mut Resolved::default(), shared.clock.now())
    }

    pub fn stats(&self) -> GuardStats {
        let c = &self.shared.counters;
        let get = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        GuardStats {
            allowed: get(&c.allowed),
            confirmed: get(&c.confirmed),
            denied: get(&c.denied),
            refused: get(&c.refused),
            dry_run: get(&c.dry_run),
            aborted: get(&c.aborted),
        }
    }

    /// Release any mouse buttons and keys currently held down through the guard. Happens
    /// automatically when the kill switch trips and when the last clone of the guard (and of
    /// its backend) is dropped.
    pub fn release_held_input(&self) {
        self.shared.release_held();
    }
}
