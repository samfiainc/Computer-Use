//! [`GuardedBackend`]: a [`Backend`] whose every capability enforces a [`Policy`].

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cu_core::{
    Accessibility, Action, AppControl, AppInfo, Backend, CaptureOptions, CaptureTarget, DisplayInfo, Element,
    ElementId, Error, Frame, InputDriver, Key, KeyChord, Modifiers, MouseButton, Pid, Point, Result,
    ScreenCapture, Tree, TreeOptions, TreeTarget, WindowId, WindowInfo,
};

use crate::abort::AbortHandle;
use crate::audit::{AuditLog, AuditRecord, Outcome};
use crate::policy::Policy;
use crate::rate::{Clock, RateLimiter, SessionLimits, SystemClock};
use crate::redact::{redact_frame, redaction_rects};
use crate::rules::{CompiledPolicy, Decision, Op, TargetView};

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
/// crate, so without one the guard attributes an element to whichever windows contain its
/// frame and applies the strictest verdict among them.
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

/// Counters since the guard was created.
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

/// One fetch of the window and app lists.
struct Snapshot {
    at: Duration,
    windows: Vec<WindowInfo>,
    apps: Vec<AppInfo>,
    error: Option<String>,
}

impl Snapshot {
    fn window_at(&self, p: Point) -> Option<usize> {
        self.windows.iter().position(|w| w.on_screen && w.bounds.contains(p))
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
}

/// Indices into a [`Snapshot`] naming one possible target.
#[derive(Debug, Clone, Copy, Default)]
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

/// What an operation was found to target; kept for the confirmer and the audit record.
#[derive(Default)]
struct Resolved {
    snapshot: Option<Arc<Snapshot>>,
    candidate: Candidate,
    element: Option<Element>,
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
    keys: Vec<Key>,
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
    counters: Counters,
    redacts_frames: bool,
}

/// `Foo` for `/Applications/Foo.app`; the input itself when it is not a path.
fn launch_stem(app: &str) -> &str {
    let name = app.trim_end_matches('/').rsplit('/').next().unwrap_or(app);
    name.strip_suffix(".app").unwrap_or(name)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn snapshot(&self, now: Duration, fresh: bool) -> Arc<Snapshot> {
        let mut slot = lock(&self.cache);
        if let Some(cached) = slot.as_ref().filter(|_| !fresh) {
            if now.saturating_sub(cached.at) < self.cache_ttl {
                return cached.clone();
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
        let snapshot = Arc::new(Snapshot { at: now, windows, apps, error: window_error.or(app_error) });
        *slot = Some(snapshot.clone());
        snapshot
    }

    fn invalidate(&self) {
        *lock(&self.cache) = None;
    }

    fn held_modifiers(&self) -> Modifiers {
        let held = lock(&self.held);
        let mut modifiers = Modifiers::NONE;
        for key in &held.keys {
            match key {
                Key::Command => modifiers.cmd = true,
                Key::Shift => modifiers.shift = true,
                Key::Alt => modifiers.alt = true,
                Key::Control => modifiers.ctrl = true,
                Key::Function => modifiers.function = true,
                _ => {}
            }
        }
        modifiers
    }

    /// Release every button and key pressed through the guard. Called when the kill switch
    /// trips and when the guard is dropped.
    fn release_held(&self) {
        let Held { buttons, mut keys } = std::mem::take(&mut *lock(&self.held));
        for (button, at) in buttons {
            let _ = self.inner.input.mouse_up(at, button, 1, Modifiers::NONE);
        }
        // Ordinary keys first, so no key is ever "typed" with fewer modifiers than intended.
        keys.sort_by_key(|k| k.is_modifier());
        for key in keys {
            let _ = self.inner.input.key_up(key, Modifiers::NONE);
        }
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
        if !op.is_metered() {
            return self.session.check_duration(now);
        }
        self.session.admit(now)?;
        self.limiter
            .try_acquire(now)
            .map_err(|wait| format!("rate limit exceeded; retry in {} ms", wait.as_millis().max(1)))
    }

    /// Evaluate the policy for `op`, recording what it targets in `resolved`. `Err` is a
    /// backend failure while looking the target up (for example a stale element).
    fn judge(&self, op: &Op<'_>, resolved: &mut Resolved, now: Duration) -> Result<Decision> {
        let policy = &self.policy;
        let decision = policy.check_static(op);
        if matches!(decision, Decision::Deny(_)) {
            return Ok(decision);
        }
        let enforce = policy.needs_target();
        if !enforce && self.audit.is_none() {
            return Ok(decision);
        }
        match op {
            Op::KeyUp { .. } | Op::Wait { .. } | Op::Open { .. } | Op::Capture | Op::Unknown { .. } => {
                return Ok(decision)
            }
            _ => {}
        }

        let snapshot = self.snapshot(now, false);
        if let (true, Some(error)) = (enforce, &snapshot.error) {
            return Ok(Decision::Deny(format!("cannot identify the target of {}: {error}", op.kind())));
        }
        let mut element = None;
        let mut worst = decision;
        let mut chosen: Option<Candidate> = None;
        let mut consider = |candidate: Candidate, element: Option<&Element>, worst: &mut Decision| {
            let verdict = policy.check_target(op, &view_of(&snapshot, candidate, element));
            if chosen.is_none() || verdict.severity() > worst.severity() {
                chosen = Some(candidate);
            }
            *worst = std::mem::replace(worst, Decision::Allow).and(verdict);
        };

        match op {
            Op::MouseMove { to: p }
            | Op::Click { at: p, .. }
            | Op::MouseDown { at: p, .. }
            | Op::MouseUp { at: p, .. }
            | Op::DragTo { to: p, .. }
            | Op::Scroll { at: p, .. } => {
                let candidate = snapshot.window_at(*p).map(|w| snapshot.of_window(w)).unwrap_or_default();
                consider(candidate, None, &mut worst);
            }
            Op::Drag { path, .. } => {
                // A drag acts where it starts and where it ends.
                let ends = [path.first(), path.last().filter(|_| path.len() > 1)];
                for p in ends.into_iter().flatten() {
                    let candidate = snapshot.window_at(*p).map(|w| snapshot.of_window(w)).unwrap_or_default();
                    consider(candidate, None, &mut worst);
                }
            }
            Op::TypeText { .. } | Op::Key { .. } | Op::KeyDown { .. } => {
                if policy.inspects_focus() {
                    // No focused element (or no permission to ask) reads as "not a password
                    // field"; the app and window rules still apply.
                    element = self.inner.accessibility.focused_element().ok();
                }
                consider(snapshot.frontmost(), element.as_ref(), &mut worst);
            }
            Op::Press { element: id, .. } | Op::SetValue { element: id, .. } | Op::Focus { element: id } => {
                if enforce {
                    let found = self.inner.accessibility.element(id)?;
                    let owned = self.consider_element(id, &found, &snapshot, &mut |candidate| {
                        consider(candidate, Some(&found), &mut worst)
                    });
                    if let Err(reason) = owned {
                        worst = Decision::Deny(reason);
                    }
                    element = Some(found);
                }
            }
            Op::Launch { app } => {
                // If the app is already running its full identity (name and bundle id) is
                // known; otherwise only the string the caller gave can be matched.
                let stem = launch_stem(app);
                let running = snapshot.apps.iter().position(|a| {
                    a.name == *app
                        || a.name == stem
                        || a.bundle_id.as_deref() == Some(*app)
                        || a.path.as_deref() == Some(*app)
                });
                match running {
                    Some(index) => {
                        let candidate =
                            Candidate { window: None, app: Some(index), pid: Some(snapshot.apps[index].pid) };
                        consider(candidate, None, &mut worst);
                    }
                    None => worst = worst.and(policy.check_launch(op, app)),
                }
            }
            Op::Activate { pid } | Op::Quit { pid } => {
                consider(snapshot.of_pid(*pid, None), None, &mut worst)
            }
            Op::FocusWindow { id } => {
                let candidate = snapshot
                    .windows
                    .iter()
                    .position(|w| w.id == *id)
                    .map(|w| snapshot.of_window(w))
                    .unwrap_or_default();
                consider(candidate, None, &mut worst);
            }
            _ => {}
        }
        resolved.candidate = chosen.unwrap_or_default();
        resolved.element = element;
        resolved.snapshot = Some(snapshot);
        Ok(worst)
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
        if let Some(pid) = self.owner.as_ref().and_then(|owner| owner.owner_pid(id)) {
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

    fn blocked(&self, reason: &str) -> Error {
        Error::Blocked(reason.to_string())
    }

    fn abort_reason(&self) -> String {
        match self.abort.reason() {
            Some(reason) => format!("aborted: {reason}"),
            None => "aborted".to_string(),
        }
    }

    /// The single choke point: decide, confirm, perform (or not), track held input, audit.
    fn gate<T>(
        &self,
        op: &Op<'_>,
        exec: impl FnOnce() -> Result<T>,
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
        let (outcome, reason) = match decision {
            Decision::Allow => (if self.dry_run { Outcome::DryRun } else { Outcome::Allowed }, None),
            Decision::Deny(reason) => (Outcome::Denied, Some(reason)),
            Decision::Confirm(reason) if self.dry_run => {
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
                self.counters.bump(outcome);
                self.audit(op, outcome, reason.as_deref(), &resolved, check, None, None);
                dry()
            }
            Outcome::Allowed | Outcome::Confirmed => {
                // A human may have taken a while to confirm; the switch may have tripped since.
                if self.abort.is_aborted() {
                    return Err(self.reject(op, Outcome::Aborted, &self.abort_reason(), &resolved, check));
                }
                self.counters.bump(outcome);
                let sends_escape = matches!(
                    op,
                    Op::Key { chord: KeyChord { key: Key::Escape, .. } }
                        | Op::KeyDown { chord: KeyChord { key: Key::Escape, .. } }
                        | Op::KeyUp { key: Key::Escape }
                );
                let mark = || {
                    self.abort.mark_synthetic_input();
                    if sends_escape {
                        self.abort.mark_synthetic_escape();
                    }
                };
                mark();
                let exec_started = started.map(|_| Instant::now());
                let result = exec();
                let exec_time = exec_started.map(|t| t.elapsed());
                mark();
                self.after(op, result.is_ok());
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
        self.counters.bump(outcome);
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
        self.blocked(&reason)
    }

    /// Bookkeeping after an action reached the backend.
    fn after(&self, op: &Op<'_>, ok: bool) {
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
            Op::KeyDown { chord } if ok => {
                let mut held = lock(&self.held);
                if !held.keys.contains(&chord.key) {
                    held.keys.push(chord.key);
                }
            }
            Op::KeyUp { key } => lock(&self.held).keys.retain(|k| k != key),
            _ => {}
        }
        if self.invalidate_on_action && op.changes_focus() {
            self.invalidate();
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
        let error_text = error.map(|e| e.to_string());
        record.error = error_text.as_deref().map(Cow::Borrowed);
        // A failed write is remembered by the log; `admit` refuses the next action.
        let _ = log.append(&mut record);
    }

    /// Sleep that gives up as soon as the kill switch trips.
    fn wait(&self, ms: u32) -> Result<()> {
        const SLICE: Duration = Duration::from_millis(10);
        let deadline = Instant::now() + Duration::from_millis(u64::from(ms));
        loop {
            if self.abort.is_aborted() {
                return Err(self.blocked(&self.abort_reason()));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(SLICE));
        }
    }

    fn perform(&self, action: &Action) -> Result<()> {
        let held = match action {
            Action::Key { .. } | Action::KeyDown { .. } => self.held_modifiers(),
            _ => Modifiers::NONE,
        };
        let op = Op::from_action(action, held, || self.inner.input.cursor_position())?;
        let done = || Ok(());
        match action {
            Action::Wait { ms } => self.gate(&op, || self.wait(*ms), done),
            Action::Press { element, action } => {
                let name = action.as_deref().unwrap_or("AXPress");
                self.gate(&op, || self.inner.accessibility.perform_action(element, name), done)
            }
            Action::SetValue { element, value } => {
                self.gate(&op, || self.inner.accessibility.set_value(element, value), done)
            }
            Action::Focus { element } => self.gate(&op, || self.inner.accessibility.focus(element), done),
            _ => self.gate(&op, || self.inner.input.perform(action), done),
        }
    }

    /// Deny rules (not the sensitive detector) for reading UI content of a target.
    fn check_read(&self, what: &str, candidate: impl FnOnce(&Snapshot) -> Candidate) -> Result<()> {
        if self.abort.is_aborted() {
            return Err(self.blocked(&self.abort_reason()));
        }
        if !self.policy.has_target_rules() {
            return Ok(());
        }
        let snapshot = self.snapshot(self.clock.now(), false);
        if let Some(error) = &snapshot.error {
            return Err(Error::Blocked(format!("cannot identify the target of {what}: {error}")));
        }
        match self.policy.target_denied(&view_of(&snapshot, candidate(&snapshot), None)) {
            Some(reason) => Err(Error::Blocked(format!("{what} refused: {reason}"))),
            None => Ok(()),
        }
    }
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
        s.gate(&Op::MouseMove { to }, || s.inner.input.mouse_move(to), || Ok(()))
    }

    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> Result<()> {
        let s = &self.0;
        let exec = || s.inner.input.mouse_down(at, button, click_count, modifiers);
        s.gate(&Op::MouseDown { at, button }, exec, || Ok(()))
    }

    fn mouse_up(&self, at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers) -> Result<()> {
        let s = &self.0;
        let exec = || s.inner.input.mouse_up(at, button, click_count, modifiers);
        s.gate(&Op::MouseUp { at, button }, exec, || Ok(()))
    }

    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::DragTo { to, button }, || s.inner.input.mouse_drag_to(to, button), || Ok(()))
    }

    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        let s = &self.0;
        let target = match at {
            Some(p) => p,
            None => s.inner.input.cursor_position()?,
        };
        s.gate(&Op::Scroll { at: target, dx, dy }, || s.inner.input.scroll(at, dx, dy), || Ok(()))
    }

    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        let s = &self.0;
        let chord = KeyChord::new(key, modifiers.union(s.held_modifiers()));
        s.gate(&Op::KeyDown { chord }, || s.inner.input.key_down(key, modifiers), || Ok(()))
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::KeyUp { key }, || s.inner.input.key_up(key, modifiers), || Ok(()))
    }

    fn type_text(&self, text: &str) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::TypeText { text }, || s.inner.input.type_text(text), || Ok(()))
    }

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        let s = &self.0;
        let exec = || s.inner.input.click(at, button, count, modifiers);
        s.gate(&Op::Click { at, button, count }, exec, || Ok(()))
    }

    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        let s = &self.0;
        let effective = KeyChord::new(chord.key, chord.modifiers.union(s.held_modifiers()));
        s.gate(&Op::Key { chord: effective }, || s.inner.input.key_chord(chord), || Ok(()))
    }

    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Drag { path, button }, || s.inner.input.drag(path, button, duration), || Ok(()))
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
        s.check_read("reading the UI tree", |snapshot| match options.target {
            TreeTarget::FocusedApp => snapshot.frontmost(),
            TreeTarget::App(pid) => snapshot.of_pid(pid, None),
            TreeTarget::Window(id) => snapshot
                .windows
                .iter()
                .position(|w| w.id == id)
                .map(|w| snapshot.of_window(w))
                .unwrap_or_default(),
        })?;
        let tree = s.inner.accessibility.tree(options)?;
        // Focus may have moved between the check and the read: check what actually came back.
        s.check_read("reading the UI tree", |snapshot| snapshot.of_pid(tree.pid, None))?;
        Ok(tree)
    }

    fn element_at(&self, point: Point) -> Result<Element> {
        let s = &self.0;
        s.check_read("reading the element at a point", |snapshot| {
            snapshot.window_at(point).map(|w| snapshot.of_window(w)).unwrap_or_default()
        })?;
        s.inner.accessibility.element_at(point)
    }

    fn focused_element(&self) -> Result<Element> {
        let s = &self.0;
        s.check_read("reading the focused element", Snapshot::frontmost)?;
        s.inner.accessibility.focused_element()
    }

    fn element(&self, id: &ElementId) -> Result<Element> {
        let s = &self.0;
        if s.abort.is_aborted() {
            return Err(s.blocked(&s.abort_reason()));
        }
        let element = s.inner.accessibility.element(id)?;
        if s.policy.has_target_rules() {
            let snapshot = s.snapshot(s.clock.now(), false);
            if let Some(error) = &snapshot.error {
                return Err(Error::Blocked(format!("cannot identify the owner of element {id}: {error}")));
            }
            let mut denied = None;
            s.consider_element(id, &element, &snapshot, &mut |candidate| {
                denied =
                    denied.take().or_else(|| s.policy.target_denied(&view_of(&snapshot, candidate, None)));
            })
            .map_err(Error::Blocked)?;
            if let Some(reason) = denied {
                return Err(Error::Blocked(format!("reading element {id} refused: {reason}")));
            }
        }
        Ok(element)
    }

    fn perform_action(&self, id: &ElementId, action: &str) -> Result<()> {
        let s = &self.0;
        let exec = || s.inner.accessibility.perform_action(id, action);
        s.gate(&Op::Press { element: id, action }, exec, || Ok(()))
    }

    fn set_value(&self, id: &ElementId, value: &str) -> Result<()> {
        let s = &self.0;
        let exec = || s.inner.accessibility.set_value(id, value);
        s.gate(&Op::SetValue { element: id, value }, exec, || Ok(()))
    }

    fn focus(&self, id: &ElementId) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Focus { element: id }, || s.inner.accessibility.focus(id), || Ok(()))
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

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        self.0.inner.apps.windows()
    }

    fn launch(&self, app: &str) -> Result<Pid> {
        let s = &self.0;
        let dry = || {
            // Nothing is launched in a dry run: report the pid if it is already running, else 0.
            let running = s.inner.apps.running_apps().unwrap_or_default();
            let found = running.iter().find(|a| {
                a.name == app || a.bundle_id.as_deref() == Some(app) || a.path.as_deref() == Some(app)
            });
            Ok(found.map_or(0, |a| a.pid))
        };
        s.gate(&Op::Launch { app }, || s.inner.apps.launch(app), dry)
    }

    fn activate(&self, pid: Pid) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Activate { pid }, || s.inner.apps.activate(pid), || Ok(()))
    }

    fn quit(&self, pid: Pid) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Quit { pid }, || s.inner.apps.quit(pid), || Ok(()))
    }

    fn focus_window(&self, id: WindowId) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::FocusWindow { id }, || s.inner.apps.focus_window(id), || Ok(()))
    }

    fn open(&self, target: &str) -> Result<()> {
        let s = &self.0;
        s.gate(&Op::Open { target }, || s.inner.apps.open(target), || Ok(()))
    }
}

struct GuardedScreen(Arc<Shared>);

impl GuardedScreen {
    /// Capture and redact. `Err((reason, error))`: `reason` is set when the guard refused.
    fn capture_checked(
        &self,
        options: &CaptureOptions,
    ) -> std::result::Result<(Frame, usize), (Outcome, Error)> {
        let s = &self.0;
        let refuse = |outcome, reason: String| (outcome, Error::Blocked(reason));
        if s.abort.is_aborted() {
            return Err(refuse(Outcome::Aborted, s.abort_reason()));
        }
        if let Err(reason) = s.admit(&Op::Capture, s.clock.now()) {
            return Err(refuse(Outcome::Denied, reason));
        }
        if let Decision::Deny(reason) | Decision::Confirm(reason) = s.policy.check_static(&Op::Capture) {
            return Err(refuse(Outcome::Denied, reason));
        }
        if let CaptureTarget::Window(id) = options.target {
            s.check_read("capturing the window", |snapshot| {
                snapshot
                    .windows
                    .iter()
                    .position(|w| w.id == id)
                    .map(|w| snapshot.of_window(w))
                    .unwrap_or_default()
            })
            .map_err(|e| (Outcome::Denied, e))?;
        }
        let frame = s.inner.screen.capture(options).map_err(|e| (Outcome::Allowed, e))?;
        if !s.redacts_frames {
            return Ok((frame, 0));
        }
        // List windows after the capture, so a window that just appeared is still covered.
        let snapshot = s.snapshot(s.clock.now(), true);
        if let (true, Some(error)) = (s.policy.has_target_rules(), &snapshot.error) {
            return Err(refuse(Outcome::Denied, format!("cannot redact the screenshot: {error}")));
        }
        let tree = s
            .policy
            .policy()
            .screenshots
            .redact_secure_fields
            .then(|| s.inner.accessibility.tree(&TreeOptions::default()).ok())
            .flatten();
        let trees: Vec<&Element> = tree.iter().map(|t| &t.root).collect();
        let rects = redaction_rects(&s.policy, &snapshot.windows, &snapshot.apps, &trees);
        Ok((redact_frame(frame, &rects), rects.len()))
    }
}

impl ScreenCapture for GuardedScreen {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        self.0.inner.screen.displays()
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
            counters: Counters::default(),
        });
        let weak = Arc::downgrade(&shared);
        shared.abort.on_abort(move |reason| {
            let Some(shared) = weak.upgrade() else { return };
            shared.release_held();
            if let Some(log) = &shared.audit {
                let mut record = AuditRecord::new("abort", Outcome::Aborted);
                record.reason = Some(Cow::Borrowed(reason));
                let _ = log.append(&mut record);
            }
        });
        let backend = Backend {
            screen: Arc::new(GuardedScreen(shared.clone())),
            input: Arc::new(GuardedInput(shared.clone())),
            accessibility: Arc::new(GuardedAccessibility(shared.clone())),
            apps: Arc::new(GuardedApps(shared.clone())),
            // Recognition only sees frames the caller already holds; captures were redacted.
            ocr: shared.inner.ocr.clone(),
        };
        Ok(GuardedBackend { shared, backend })
    }
}

/// A [`Backend`] wrapped in a safety policy.
///
/// Build one around the real backend and hand [`backend`](Self::backend) to the frontend:
/// every call through its trait objects is checked against the policy, rate-limited, optionally
/// confirmed by a human, written to the audit log, and stopped dead once the
/// [`AbortHandle`] trips. Refusals surface as `Error::Blocked` with the reason.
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
/// assert!(backend.perform(&Action::click(Point::new(320.0, 410.0))).is_err());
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
