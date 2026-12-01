//! Policy evaluation: pure functions from (operation, target) to a [`Decision`].
//!
//! Nothing here touches a backend, a clock or a file, so every rule can be tested with a table.

use std::borrow::Cow;

use cu_core::{
    Action, AppInfo, ElementId, Error, Key, KeyChord, Modifiers, MouseButton, Pid, Point, Rect, Result,
    WindowId, WindowInfo,
};

use crate::glob::{Folded, Pattern, PatternSet};
use crate::keys::{canonical_key, chord_forms, DeniedChord};
use crate::policy::{KeyRules, Policy, SensitiveMode};
use crate::url;

/// The outcome of evaluating one operation against the policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Allowed only if the [`Confirmer`](crate::Confirmer) approves. Carries why confirmation
    /// is needed.
    Confirm(String),
    /// Refused. Carries the reason shown to the caller in `Error::Blocked`.
    Deny(String),
}

impl Decision {
    pub fn is_allow(&self) -> bool {
        matches!(self, Decision::Allow)
    }

    /// The reason attached to a `Confirm` or `Deny`.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Decision::Allow => None,
            Decision::Confirm(r) | Decision::Deny(r) => Some(r),
        }
    }

    pub(crate) fn severity(&self) -> u8 {
        match self {
            Decision::Allow => 0,
            Decision::Confirm(_) => 1,
            Decision::Deny(_) => 2,
        }
    }

    /// The stricter of two decisions; the first wins a tie.
    pub fn and(self, other: Decision) -> Decision {
        if other.severity() > self.severity() {
            other
        } else {
            self
        }
    }
}

/// The broad kind of an operation, matching the toggles in [`ActionToggles`](crate::ActionToggles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionClass {
    Mouse,
    Keyboard,
    Element,
    Launch,
    Activate,
    Quit,
    Open,
    Wait,
    Screenshot,
    /// An action kind this version of the guard does not know; always refused.
    Unknown,
    /// Reading UI content (accessibility tree, elements, OCR). Never switched off by the
    /// action toggles; see [`ReadRules`](crate::ReadRules).
    Read,
}

/// What a read of UI content is aimed at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ReadTarget<'a> {
    /// The frontmost app (every window of it).
    Frontmost,
    App(Pid),
    Window(WindowId),
    /// Whatever window is under a point.
    Point(Point),
    Element(&'a ElementId),
    /// No on-screen target, e.g. OCR of a frame the caller already holds.
    None,
}

/// One requested operation in the form the guard evaluates: every pointer position resolved,
/// borrowed from the caller's arguments.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op<'a> {
    MouseMove {
        to: Point,
    },
    Click {
        at: Point,
        button: MouseButton,
        count: u8,
    },
    MouseDown {
        at: Point,
        button: MouseButton,
    },
    MouseUp {
        at: Point,
        button: MouseButton,
    },
    /// One step of a drag performed through the low-level driver calls.
    DragTo {
        to: Point,
        button: MouseButton,
    },
    Drag {
        path: &'a [Point],
        button: MouseButton,
    },
    Scroll {
        at: Point,
        dx: f64,
        dy: f64,
    },
    TypeText {
        text: &'a str,
    },
    /// Press and release. The chord includes modifiers already held down.
    Key {
        chord: KeyChord,
    },
    /// Press only. The chord includes modifiers already held down.
    KeyDown {
        chord: KeyChord,
    },
    KeyUp {
        key: Key,
    },
    Wait {
        ms: u32,
    },
    Press {
        element: &'a ElementId,
        action: &'a str,
    },
    SetValue {
        element: &'a ElementId,
        value: &'a str,
    },
    Focus {
        element: &'a ElementId,
    },
    Launch {
        app: &'a str,
    },
    Activate {
        pid: Pid,
    },
    Quit {
        pid: Pid,
    },
    FocusWindow {
        id: WindowId,
    },
    Open {
        target: &'a str,
    },
    Capture,
    /// An [`Action`] variant newer than this crate.
    Unknown {
        kind: &'static str,
    },
    /// Reading UI content: `what` is `tree`, `element`, `element_at`, `focused_element` or
    /// `ocr`.
    Read {
        what: &'static str,
        target: ReadTarget<'a>,
    },
}

impl<'a> Op<'a> {
    /// Lower an [`Action`]. `cursor` supplies the pointer position for actions that say "at the
    /// current location"; `held` is the set of modifier keys currently held down.
    pub fn from_action(
        action: &'a Action,
        held: Modifiers,
        cursor: impl FnOnce() -> Result<Point>,
    ) -> Result<Self> {
        let here = |at: &Option<Point>| at.map_or_else(cursor, Ok);
        Ok(match action {
            Action::MouseMove { to } => Op::MouseMove { to: *to },
            Action::Click { at, button, count, .. } => {
                Op::Click { at: here(at)?, button: *button, count: *count }
            }
            Action::MouseDown { at, button } => Op::MouseDown { at: here(at)?, button: *button },
            Action::MouseUp { at, button } => Op::MouseUp { at: here(at)?, button: *button },
            Action::Drag { path, button, .. } => Op::Drag { path, button: *button },
            Action::Scroll { at, dx, dy } => Op::Scroll { at: here(at)?, dx: *dx, dy: *dy },
            Action::TypeText { text } => Op::TypeText { text },
            Action::Key { chord } => Op::Key { chord: KeyChord::new(chord.key, chord.modifiers.union(held)) },
            Action::KeyDown { key } => Op::KeyDown { chord: KeyChord::new(*key, held) },
            Action::KeyUp { key } => Op::KeyUp { key: *key },
            Action::Wait { ms } => Op::Wait { ms: *ms },
            Action::Press { element, action } => {
                Op::Press { element, action: action.as_deref().unwrap_or("AXPress") }
            }
            Action::SetValue { element, value } => Op::SetValue { element, value },
            Action::Focus { element } => Op::Focus { element },
            other => Op::Unknown { kind: other.kind() },
        })
    }

    /// The snake_case name used in reasons and the audit log.
    pub fn kind(&self) -> &'static str {
        match self {
            Op::MouseMove { .. } => "mouse_move",
            Op::Click { .. } => "click",
            Op::MouseDown { .. } => "mouse_down",
            Op::MouseUp { .. } => "mouse_up",
            Op::DragTo { .. } => "drag_to",
            Op::Drag { .. } => "drag",
            Op::Scroll { .. } => "scroll",
            Op::TypeText { .. } => "type_text",
            Op::Key { .. } => "key",
            Op::KeyDown { .. } => "key_down",
            Op::KeyUp { .. } => "key_up",
            Op::Wait { .. } => "wait",
            Op::Press { .. } => "press",
            Op::SetValue { .. } => "set_value",
            Op::Focus { .. } => "focus",
            Op::Launch { .. } => "launch",
            Op::Activate { .. } => "activate",
            Op::Quit { .. } => "quit",
            Op::FocusWindow { .. } => "focus_window",
            Op::Open { .. } => "open",
            Op::Capture => "capture",
            Op::Unknown { kind } => kind,
            Op::Read { what, .. } => what,
        }
    }

    pub fn class(&self) -> ActionClass {
        match self {
            Op::MouseMove { .. }
            | Op::Click { .. }
            | Op::MouseDown { .. }
            | Op::MouseUp { .. }
            | Op::DragTo { .. }
            | Op::Drag { .. }
            | Op::Scroll { .. } => ActionClass::Mouse,
            Op::TypeText { .. } | Op::Key { .. } | Op::KeyDown { .. } | Op::KeyUp { .. } => {
                ActionClass::Keyboard
            }
            Op::Press { .. } | Op::SetValue { .. } | Op::Focus { .. } => ActionClass::Element,
            Op::Launch { .. } => ActionClass::Launch,
            Op::Activate { .. } | Op::FocusWindow { .. } => ActionClass::Activate,
            Op::Quit { .. } => ActionClass::Quit,
            Op::Open { .. } => ActionClass::Open,
            Op::Wait { .. } => ActionClass::Wait,
            Op::Capture => ActionClass::Screenshot,
            Op::Unknown { .. } => ActionClass::Unknown,
            Op::Read { .. } => ActionClass::Read,
        }
    }

    /// Releasing held input. Releases are never rate-limited or counted, so a limit can never
    /// leave a button or key stuck down.
    pub fn is_release(&self) -> bool {
        matches!(self, Op::MouseUp { .. } | Op::KeyUp { .. })
    }

    /// Whether the operation spends a rate-limit token and counts toward the session total.
    /// Reads are metered separately, when [`ReadRules::rate_limited`](crate::ReadRules) asks.
    pub fn is_metered(&self) -> bool {
        !matches!(
            self,
            Op::MouseUp { .. }
                | Op::KeyUp { .. }
                | Op::DragTo { .. }
                | Op::Wait { .. }
                | Op::Capture
                | Op::Read { .. }
        )
    }

    /// True for reads of UI content.
    pub fn is_read(&self) -> bool {
        matches!(self, Op::Read { .. })
    }

    /// Whether performing it can change focus, window stacking or the set of windows, which
    /// invalidates cached target information. Releasing a modifier counts: letting go of
    /// `cmd` is what completes a `cmd+tab` switch.
    pub fn changes_focus(&self) -> bool {
        match self {
            Op::KeyUp { key } => crate::keys::modifier_of(*key).is_some(),
            _ => !matches!(
                self,
                Op::MouseMove { .. }
                    | Op::DragTo { .. }
                    | Op::Scroll { .. }
                    | Op::TypeText { .. }
                    | Op::Wait { .. }
                    | Op::Capture
                    | Op::Read { .. }
            ),
        }
    }

    /// Keyboard input aimed at the frontmost app.
    pub(crate) fn is_keyboard_input(&self) -> bool {
        matches!(self, Op::TypeText { .. } | Op::Key { .. } | Op::KeyDown { .. })
    }
}

/// What an operation is aimed at, as far as the guard could tell. Every field is optional;
/// an all-`None` view means "nothing identifiable" (for example a point over no window).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TargetView<'a> {
    pub pid: Option<Pid>,
    pub app_name: Option<&'a str>,
    pub bundle_id: Option<&'a str>,
    pub window_id: Option<WindowId>,
    pub window_title: Option<&'a str>,
    pub element_role: Option<&'a str>,
    pub element_subrole: Option<&'a str>,
}

impl<'a> TargetView<'a> {
    pub fn of_window(window: &'a WindowInfo, app: Option<&'a AppInfo>) -> Self {
        Self {
            pid: Some(window.pid),
            app_name: Some(app.map_or(window.app_name.as_str(), |a| a.name.as_str())),
            bundle_id: app.and_then(|a| a.bundle_id.as_deref()),
            window_id: Some(window.id),
            window_title: Some(window.title.as_str()),
            ..Self::default()
        }
    }

    pub fn of_app(app: &'a AppInfo) -> Self {
        Self {
            pid: Some(app.pid),
            app_name: Some(app.name.as_str()),
            bundle_id: app.bundle_id.as_deref(),
            ..Self::default()
        }
    }

    /// True when no app could be identified.
    pub fn is_unknown(&self) -> bool {
        self.app_name.is_none() && self.bundle_id.is_none()
    }

    /// True when the element is a password field.
    pub fn is_secure_field(&self) -> bool {
        const SECURE: &str = "AXSecureTextField";
        self.element_role == Some(SECURE) || self.element_subrole == Some(SECURE)
    }

    fn describe_app(&self) -> Cow<'a, str> {
        match (self.app_name, self.bundle_id) {
            (Some(name), Some(bundle)) => Cow::Owned(format!("{name} ({bundle})")),
            (Some(one), None) | (None, Some(one)) => Cow::Borrowed(one),
            (None, None) => Cow::Borrowed("unknown app"),
        }
    }
}

#[derive(Debug, Clone)]
struct DomainPattern {
    pattern: Pattern,
    /// `.example.com`, precomputed for literal patterns so subdomains match without allocating.
    suffix: Option<String>,
}

impl DomainPattern {
    fn new(source: &str) -> Self {
        let source = url::canonical_pattern(source);
        let pattern = Pattern::new(&source);
        let suffix = pattern.is_literal().then(|| format!(".{source}"));
        Self { pattern, suffix }
    }

    fn matches(&self, host: &str) -> bool {
        if self.pattern.matches(host) {
            return true;
        }
        self.suffix.as_deref().is_some_and(|suffix| {
            host.len() > suffix.len()
                && host.is_char_boundary(host.len() - suffix.len())
                && host[host.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        })
    }
}

/// A [`Policy`] with its patterns compiled, ready for repeated evaluation.
#[derive(Debug, Clone)]
pub struct CompiledPolicy {
    policy: Policy,
    app_allow: PatternSet,
    app_deny: PatternSet,
    title_deny: PatternSet,
    sensitive_apps: PatternSet,
    settings_apps: PatternSet,
    settings_panes: PatternSet,
    sensitive_titles: PatternSet,
    allow_domains: Vec<DomainPattern>,
    deny_domains: Vec<DomainPattern>,
    /// `keys.deny_chords` plus the built-in lists in force, with all their spellings.
    denied_chords: Vec<DeniedChord>,
    /// The wildcard-free entries of `apps.allow`.
    explicit_allow: PatternSet,
    terminal_apps: PatternSet,
    element_titles: PatternSet,
    /// `urls.deny_file_types`, lower-cased, without dots.
    file_types: Vec<String>,
}

/// The target's names, case-folded once for all the pattern sets.
struct Names<'a> {
    bundle: Option<Folded<'a>>,
    app: Option<Folded<'a>>,
    title: Option<Folded<'a>>,
}

impl<'a> Names<'a> {
    fn of(target: &TargetView<'a>) -> Self {
        Self {
            bundle: target.bundle_id.map(Folded::new),
            app: target.app_name.map(Folded::new),
            title: target.window_title.map(Folded::new),
        }
    }

    /// Whether the bundle id or the app name matches a pattern of `set`.
    fn app_in(&self, set: &PatternSet) -> bool {
        !set.is_empty()
            && [&self.bundle, &self.app].into_iter().flatten().any(|n| set.find(n.as_str()).is_some())
    }

    fn title_in<'s>(&self, set: &'s PatternSet) -> Option<&'s Pattern> {
        set.find(self.title.as_ref()?.as_str())
    }
}

/// True if the segment `a`–`b` touches `rect`.
fn segment_hits_rect(a: Point, b: Point, rect: &Rect) -> bool {
    if rect.is_empty() {
        return false;
    }
    if rect.contains(a) || rect.contains(b) {
        return true;
    }
    // Liang–Barsky clipping of the parametric segment against the four edges.
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in
        [(-dx, a.x - rect.x), (dx, rect.right() - a.x), (-dy, a.y - rect.y), (dy, rect.bottom() - a.y)]
    {
        if p == 0.0 {
            if q < 0.0 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                t0 = t0.max(r);
            } else {
                t1 = t1.min(r);
            }
            if t0 > t1 {
                return false;
            }
        }
    }
    true
}

impl CompiledPolicy {
    /// Validate and compile a policy.
    pub fn new(policy: Policy) -> Result<Self> {
        let limits = &policy.limits;
        if !limits.actions_per_second.is_finite() || limits.actions_per_second < 0.0 {
            return Err(Error::InvalidArgument(format!(
                "limits.actions_per_second must be a non-negative number, got {}",
                limits.actions_per_second
            )));
        }
        if let Some(bad) = policy.regions.deny.iter().find(|r| {
            ![r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) || r.width < 0.0 || r.height < 0.0
        }) {
            return Err(Error::InvalidArgument(format!("regions.deny has an invalid rectangle: {bad:?}")));
        }
        for (name, list) in [
            ("apps.allow", &policy.apps.allow),
            ("apps.deny", &policy.apps.deny),
            ("windows.deny_titles", &policy.windows.deny_titles),
            ("sensitive.apps", &policy.sensitive.apps),
            ("sensitive.settings_apps", &policy.sensitive.settings_apps),
            ("sensitive.settings_panes", &policy.sensitive.settings_panes),
            ("sensitive.titles", &policy.sensitive.titles),
            ("urls.allow_domains", &policy.urls.allow_domains),
            ("urls.deny_domains", &policy.urls.deny_domains),
        ] {
            if list.iter().any(|p| p.trim().is_empty()) {
                return Err(Error::InvalidArgument(format!("{name} contains an empty pattern")));
            }
        }
        for (name, list) in [
            ("terminals.apps", &policy.terminals.apps),
            ("elements.deny_titles", &policy.elements.deny_titles),
        ] {
            if list.iter().any(|p| p.trim().is_empty()) {
                return Err(Error::InvalidArgument(format!("{name} contains an empty pattern")));
            }
        }
        let keys = &policy.keys;
        let mut denied_chords: Vec<DeniedChord> =
            keys.deny_chords.iter().map(|c| DeniedChord::new(*c, None)).collect();
        let launchers = keys.deny_launchers.unwrap_or(!policy.apps.allow.is_empty());
        let builtin =
            [(keys.deny_system_shortcuts, KeyRules::system_shortcuts()), (launchers, KeyRules::launchers())];
        for (_, list) in builtin.iter().filter(|(on, _)| *on) {
            for (text, what) in list.iter() {
                let chord: KeyChord = text.parse()?;
                if !denied_chords.iter().any(|d| d.is(chord)) {
                    denied_chords.push(DeniedChord::new(chord, Some(what)));
                }
            }
        }
        // App names and bundle ids never start or end with spaces, and menu labels are compared
        // trimmed, so a stray space in the policy must not make an entry match nothing.
        let names = |list: &[String]| PatternSet::new(&trimmed(list), Pattern::new);
        let literal: Vec<String> =
            trimmed(&policy.apps.allow).into_iter().filter(|p| !p.contains(['*', '?'])).collect();
        Ok(Self {
            denied_chords,
            explicit_allow: PatternSet::new(&literal, Pattern::new),
            terminal_apps: names(&policy.terminals.apps),
            element_titles: names(&policy.elements.deny_titles),
            file_types: policy
                .urls
                .deny_file_types
                .iter()
                .map(|t| t.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect(),
            app_allow: names(&policy.apps.allow),
            app_deny: names(&policy.apps.deny),
            title_deny: PatternSet::new(&policy.windows.deny_titles, Pattern::substring),
            sensitive_apps: names(&policy.sensitive.apps),
            settings_apps: names(&policy.sensitive.settings_apps),
            settings_panes: PatternSet::new(&policy.sensitive.settings_panes, Pattern::substring),
            sensitive_titles: PatternSet::new(&policy.sensitive.titles, Pattern::substring),
            allow_domains: policy.urls.allow_domains.iter().map(|d| DomainPattern::new(d)).collect(),
            deny_domains: policy.urls.deny_domains.iter().map(|d| DomainPattern::new(d)).collect(),
            policy,
        })
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// True when app or window-title rules exist, i.e. when failing to identify a target must
    /// fail closed.
    pub fn has_target_rules(&self) -> bool {
        !self.app_allow.is_empty() || !self.app_deny.is_empty() || !self.title_deny.is_empty()
    }

    /// True when sensitive-context detection is on.
    pub fn detects_sensitive(&self) -> bool {
        self.policy.sensitive.mode != SensitiveMode::Allow
    }

    /// True when evaluating an operation needs to know which app / window it targets.
    pub fn needs_target(&self) -> bool {
        self.has_target_rules() || self.detects_sensitive() || self.checks_terminals()
    }

    /// True when the terminal rule is in force.
    pub fn checks_terminals(&self) -> bool {
        self.policy.terminals.mode != SensitiveMode::Allow && !self.terminal_apps.is_empty()
    }

    /// Whether `op` needs its target resolved to be judged.
    pub fn needs_target_for(&self, op: &Op<'_>) -> bool {
        match op {
            Op::Read { .. } => {
                self.has_target_rules() || (self.detects_sensitive() && self.policy.reads.sensitive)
            }
            _ => self.needs_target(),
        }
    }

    /// True when keyboard actions should look up the focused element (password-field check).
    pub fn inspects_focus(&self) -> bool {
        self.detects_sensitive() && self.policy.sensitive.secure_text_fields
    }

    fn class_enabled(&self, class: ActionClass) -> bool {
        let t = &self.policy.actions;
        match class {
            ActionClass::Mouse => t.mouse,
            ActionClass::Keyboard => t.keyboard,
            ActionClass::Element => t.element,
            ActionClass::Launch => t.launch,
            ActionClass::Activate => t.activate,
            ActionClass::Quit => t.quit,
            ActionClass::Open => t.open,
            ActionClass::Screenshot => t.screenshot,
            ActionClass::Wait | ActionClass::Read => true,
            ActionClass::Unknown => false,
        }
    }

    /// Whether [`ConfirmRules`](crate::ConfirmRules) want this operation confirmed.
    fn confirm_wanted(&self, op: &Op<'_>) -> bool {
        let c = &self.policy.confirm;
        match op {
            Op::Click { .. } | Op::MouseDown { .. } | Op::Drag { .. } => c.clicks,
            Op::Scroll { .. } => c.scroll,
            Op::TypeText { .. } | Op::Key { .. } | Op::KeyDown { .. } => c.keyboard,
            Op::Press { .. } | Op::SetValue { .. } | Op::Focus { .. } => c.element,
            Op::Launch { .. } => c.launch,
            Op::Activate { .. } | Op::FocusWindow { .. } => c.activate,
            Op::Quit { .. } => c.quit,
            Op::Open { .. } => c.open,
            _ => false,
        }
    }

    fn check_text(&self, what: &str, text: &str) -> Decision {
        let max = self.policy.limits.max_text_len;
        // Byte length bounds character count from above, so the common case needs no scan.
        if max != 0 && text.len() > max {
            let chars = text.chars().count();
            if chars > max {
                return Decision::Deny(format!("{what} is {chars} characters, over the limit of {max}"));
            }
        }
        if !self.policy.keys.allow_text_control_chars {
            if let Some(c) = text.chars().find(|&c| hidden_key_press(c)) {
                return Decision::Deny(format!(
                    "{what} contains control character U+{:04X}; send keys as key actions",
                    u32::from(c)
                ));
            }
        }
        Decision::Allow
    }

    fn check_chord(&self, chord: KeyChord) -> Decision {
        let keys = &self.policy.keys;
        if matches!(chord.key, Key::Raw(_)) && !keys.allow_raw_keycodes {
            return Decision::Deny(format!("raw keycode {} is not allowed", chord.key));
        }
        if crate::keys::is_windows_key(chord.key) {
            return Decision::Deny(format!(
                "key {} is the Windows key: it opens the Start menu and Win+R runs any command, \
                 and chords held with it cannot be matched",
                chord.key
            ));
        }
        let key = canonical_key(chord.key);
        if key.is_modifier() {
            return Decision::Allow;
        }
        let m = chord.modifiers;
        if keys.deny_non_ascii_shortcuts && (m.cmd || m.ctrl) {
            if let Key::Char(c) = key {
                if c.is_control() {
                    // Not on any layout: the driver sends it on another key's keycode.
                    return Decision::Deny(format!(
                        "key chord {chord} uses control character U+{:04X} as its key; send the named key",
                        u32::from(c)
                    ));
                }
                if !c.is_ascii() {
                    return Decision::Deny(format!(
                        "key chord {chord} uses a non-ASCII key with cmd/ctrl, which macOS may match to a different shortcut"
                    ));
                }
            }
        }
        if self.denied_chords.is_empty() {
            return Decision::Allow;
        }
        let forms = chord_forms(chord);
        let Some(first) = self.denied_chords.iter().find(|d| d.matches(&forms)) else {
            return Decision::Allow;
        };
        // Name the entry that is exactly this chord when there is one.
        match self.denied_chords.iter().find(|d| d.is(chord)) {
            Some(exact) => Decision::Deny(format!("key chord {} is denied", exact.label)),
            None => Decision::Deny(format!("key chord {chord} is denied (matches {})", first.label)),
        }
    }

    fn check_point(&self, p: Point) -> Decision {
        if !finite(p) {
            // Backends clamp such points to a screen edge, where an off-limits region may be.
            return Decision::Deny(format!("point ({}, {}) is not finite", p.x, p.y));
        }
        match self.policy.regions.deny.iter().find(|r| r.contains(p)) {
            Some(r) => Decision::Deny(format!(
                "point ({}, {}) is inside off-limits region {}x{} at ({}, {})",
                p.x, p.y, r.width, r.height, r.x, r.y
            )),
            None => Decision::Allow,
        }
    }

    fn check_path(&self, path: &[Point]) -> Decision {
        let regions = &self.policy.regions.deny;
        if regions.is_empty() {
            return Decision::Allow;
        }
        if let [only] = path {
            return self.check_point(*only);
        }
        for pair in path.windows(2) {
            if let Some(r) = regions.iter().find(|r| segment_hits_rect(pair[0], pair[1], r)) {
                return Decision::Deny(format!(
                    "drag path crosses off-limits region {}x{} at ({}, {})",
                    r.width, r.height, r.x, r.y
                ));
            }
        }
        Decision::Allow
    }

    /// Rules for [`AppControl::open`](cu_core::AppControl::open) targets: scheme, host and,
    /// for files, the file type as written. The guard additionally resolves files on disk
    /// (symlinks, execute permission) with [`check_file`](Self::check_file).
    pub fn check_open(&self, target: &str) -> Decision {
        let parsed = match url::split(target.trim()) {
            Ok(parsed) => parsed,
            Err(why) => return Decision::Deny(format!("refusing to open target: {why}")),
        };
        let scheme = parsed.scheme.as_str();
        let urls = &self.policy.urls;
        let listed = |list: &[String]| list.iter().any(|s| s.trim().eq_ignore_ascii_case(scheme));
        if listed(&urls.deny_schemes) {
            return Decision::Deny(format!("URL scheme {scheme:?} is denied"));
        }
        if !urls.allow_schemes.is_empty() && !listed(&urls.allow_schemes) {
            return Decision::Deny(format!("URL scheme {scheme:?} is not in the allowed schemes"));
        }
        if urls.deny_risky_schemes
            && crate::UrlRules::RISKY_SCHEMES.contains(&scheme)
            && !listed(&urls.allow_schemes)
        {
            return Decision::Deny(format!(
                "URL scheme {scheme:?} can run code or change the system; list it in urls.allow_schemes to allow it"
            ));
        }
        if let Some(host) = parsed.host.as_deref() {
            if self.deny_domains.iter().any(|d| d.matches(host)) {
                return Decision::Deny(format!("domain {host:?} is denied"));
            }
            let allowed = self.allow_domains.iter().any(|d| d.matches(host));
            if !self.allow_domains.is_empty() && !allowed {
                return Decision::Deny(format!("domain {host:?} is not in the allowed domains"));
            }
            if parsed.idn && urls.deny_idn && !allowed {
                return Decision::Deny(format!(
                    "internationalized domain {host:?} is refused (look-alike risk); add it to urls.allow_domains"
                ));
            }
        }
        match parsed.path.as_deref() {
            Some(path) => self.check_file(path, None, false),
            None => Decision::Allow,
        }
    }

    /// File-type rules for a file about to be opened: `path` as given, `resolved` the file it
    /// names after following symlinks (when it exists), `executable` whether that file has an
    /// execute permission bit.
    pub fn check_file(&self, path: &str, resolved: Option<&str>, executable: bool) -> Decision {
        let urls = &self.policy.urls;
        for candidate in std::iter::once(path).chain(resolved) {
            if let Some(ext) = url::extension(candidate) {
                if self.file_types.contains(&ext) {
                    return Decision::Deny(format!(
                        "opening .{ext} files is refused (they run code or open other targets): {candidate}"
                    ));
                }
            }
        }
        if executable && !urls.allow_executable_files {
            return Decision::Deny(format!("{path} is executable; opening it would run it"));
        }
        Decision::Allow
    }

    /// Everything that can be decided from the operation alone, without knowing its target:
    /// action toggles, key chords, text length, off-limits regions, URL rules.
    pub fn check_static(&self, op: &Op<'_>) -> Decision {
        let class = op.class();
        // Releases stay possible even when a whole class is switched off.
        if !op.is_release() && !self.class_enabled(class) {
            return Decision::Deny(match class {
                ActionClass::Unknown => format!("unsupported action kind {:?}", op.kind()),
                _ => format!("{} actions are disabled by policy ({})", class_name(class), op.kind()),
            });
        }
        let decision = match op {
            Op::Click { at, count, .. } => {
                let max = self.policy.limits.max_click_count;
                if max != 0 && *count > max {
                    return Decision::Deny(format!("click count {count} is over the limit of {max}"));
                }
                self.check_point(*at)
            }
            Op::Scroll { at, dx, dy } => {
                if !(dx.is_finite() && dy.is_finite()) {
                    return Decision::Deny("scroll delta is not a finite number".to_string());
                }
                self.check_point(*at)
            }
            Op::MouseMove { to: p }
            | Op::MouseDown { at: p, .. }
            | Op::MouseUp { at: p, .. }
            | Op::DragTo { to: p, .. } => self.check_point(*p),
            Op::Drag { path, .. } => {
                let max = self.policy.limits.max_path_points;
                if max != 0 && path.len() > max {
                    return Decision::Deny(format!(
                        "drag path has {} points, over the limit of {max}",
                        path.len()
                    ));
                }
                if let Some(p) = path.iter().find(|p| !finite(**p)) {
                    return Decision::Deny(format!("drag path has a non-finite point ({}, {})", p.x, p.y));
                }
                self.check_path(path)
            }
            Op::TypeText { text } => self.check_text("text", text),
            Op::SetValue { value, .. } => self.check_text("value", value),
            Op::Key { chord } | Op::KeyDown { chord } => self.check_chord(*chord),
            Op::Wait { ms } => {
                let max = self.policy.limits.max_wait_ms;
                if max != 0 && *ms > max {
                    Decision::Deny(format!("wait of {ms} ms is over the limit of {max} ms"))
                } else {
                    Decision::Allow
                }
            }
            Op::Open { target } => self.check_open(target),
            _ => Decision::Allow,
        };
        if decision.is_allow() && self.confirm_wanted(op) {
            return Decision::Confirm(format!("policy asks for confirmation of every {} action", op.kind()));
        }
        decision
    }

    /// App allow / deny rules. Returns the reason when the app is off-limits. The bundle id
    /// and the app name are each tried against every pattern.
    pub fn app_denied(&self, target: &TargetView<'_>) -> Option<String> {
        if self.app_allow.is_empty() && self.app_deny.is_empty() {
            return None;
        }
        self.app_denied_in(target, &Names::of(target))
    }

    fn app_denied_in(&self, target: &TargetView<'_>, names: &Names<'_>) -> Option<String> {
        if names.app_in(&self.app_deny) {
            return Some(format!("app {} is on the deny list", target.describe_app()));
        }
        if !self.app_allow.is_empty() && !names.app_in(&self.app_allow) {
            return Some(if target.is_unknown() {
                "target is not a window of an allowed app".to_string()
            } else {
                format!("app {} is not on the allow list", target.describe_app())
            });
        }
        None
    }

    /// App and window-title rules. Returns the reason when the target is off-limits.
    pub fn target_denied(&self, target: &TargetView<'_>) -> Option<String> {
        if !self.has_target_rules() {
            return None;
        }
        self.target_denied_in(target, &Names::of(target))
    }

    fn target_denied_in(&self, target: &TargetView<'_>, names: &Names<'_>) -> Option<String> {
        if let Some(reason) = self.app_denied_in(target, names) {
            return Some(reason);
        }
        let pattern = names.title_in(&self.title_deny)?;
        let title = target.window_title.unwrap_or_default();
        Some(format!("window title {title:?} matches denied pattern {:?}", pattern.as_str()))
    }

    /// Why the target counts as a sensitive context, if it does. Ignores
    /// [`SensitiveMode`]; callers decide what to do with the answer.
    pub fn sensitive_reason(&self, target: &TargetView<'_>) -> Option<String> {
        self.sensitive_reason_in(target, &Names::of(target))
    }

    fn sensitive_reason_in(&self, target: &TargetView<'_>, names: &Names<'_>) -> Option<String> {
        if self.policy.sensitive.secure_text_fields && target.is_secure_field() {
            return Some("target is a secure text field (password entry)".to_string());
        }
        if names.app_in(&self.sensitive_apps) {
            return Some(format!("{} is a sensitive app", target.describe_app()));
        }
        let title = target.window_title?;
        if names.app_in(&self.settings_apps) {
            if let Some(p) = names.title_in(&self.settings_panes) {
                return Some(format!("settings pane {title:?} is sensitive (matches {:?})", p.as_str()));
            }
        }
        names
            .title_in(&self.sensitive_titles)
            .map(|p| format!("window title {title:?} looks sensitive (matches {:?})", p.as_str()))
    }

    /// Target-dependent rules for an operation: app lists, window titles, then the
    /// sensitive-context detector. Hovering (`mouse_move`) and releases are exempt from the
    /// sensitive check but not from deny rules.
    pub fn check_target(&self, op: &Op<'_>, target: &TargetView<'_>) -> Decision {
        let mode = self.policy.sensitive.mode;
        let detect = mode != SensitiveMode::Allow
            && !op.is_release()
            && !matches!(op, Op::MouseMove { .. } | Op::DragTo { .. })
            && (!op.is_read() || self.policy.reads.sensitive);
        let terminal = self.policy.terminals.mode != SensitiveMode::Allow
            && !self.terminal_apps.is_empty()
            && (op.is_keyboard_input() || matches!(op, Op::Press { .. } | Op::SetValue { .. }));
        if !detect && !terminal && !self.has_target_rules() {
            return Decision::Allow;
        }
        let names = Names::of(target);
        if let Some(reason) = self.target_denied_in(target, &names) {
            return Decision::Deny(reason);
        }
        let mut decision = Decision::Allow;
        if terminal {
            decision = self.terminal_in(target, &names);
            if matches!(decision, Decision::Deny(_)) {
                return decision;
            }
        }
        if !detect {
            return decision;
        }
        decision.and(match self.sensitive_reason_in(target, &names) {
            Some(reason) if mode == SensitiveMode::Deny => Decision::Deny(reason),
            Some(reason) => Decision::Confirm(reason),
            None => Decision::Allow,
        })
    }

    /// The terminal rule alone: what [`TerminalRules::mode`](crate::TerminalRules) says about
    /// input that lands in `target` (keyboard input, pastes, drops), `Allow` when the target is
    /// not a terminal-style app or is literally allow-listed.
    pub fn check_terminal(&self, target: &TargetView<'_>) -> Decision {
        if self.policy.terminals.mode == SensitiveMode::Allow || self.terminal_apps.is_empty() {
            return Decision::Allow;
        }
        self.terminal_in(target, &Names::of(target))
    }

    fn terminal_in(&self, target: &TargetView<'_>, names: &Names<'_>) -> Decision {
        if !names.app_in(&self.terminal_apps) || names.app_in(&self.explicit_allow) {
            return Decision::Allow;
        }
        let reason = format!("input to {} runs as code (terminal-style app)", target.describe_app());
        match self.policy.terminals.mode {
            SensitiveMode::Deny => Decision::Deny(reason),
            _ => Decision::Confirm(reason),
        }
    }

    /// [`ElementRules::deny_titles`](crate::ElementRules): why pressing an element with this
    /// label (title, else description) is refused, if it is.
    pub fn element_denied(&self, label: Option<&str>) -> Option<String> {
        let label = label?.trim();
        if self.element_titles.is_empty() || label.is_empty() {
            return None;
        }
        let folded = Folded::new(label);
        self.element_titles
            .find(folded.as_str())
            .map(|p| format!("element {label:?} matches denied element title {:?}", p.as_str()))
    }

    /// True when element titles are checked.
    pub fn checks_element_titles(&self) -> bool {
        !self.element_titles.is_empty()
    }

    /// Rules for launching an app named by bundle id, name or path. A path such as
    /// `/Applications/Foo.app` is also checked as `Foo`: a deny entry matching either spelling
    /// refuses it, and an allow entry matching either spelling permits it.
    ///
    /// The spelling is read the way app launchers read it: surrounding whitespace is ignored
    /// and the `.app` suffix is matched in any case (`" Terminal.APP "` is `Terminal`).
    pub fn check_launch(&self, op: &Op<'_>, app: &str) -> Decision {
        let app = app.trim();
        self.check_target(
            op,
            &TargetView { app_name: Some(launch_stem(app)), bundle_id: Some(app), ..TargetView::default() },
        )
    }
}

/// The app a launch spec names, as launchers read it: `Foo` for `/Applications/Foo.app/`,
/// ` Foo.APP ` or `Foo`; the spec itself (trimmed) when it is a bundle id or plain name.
pub(crate) fn launch_stem(app: &str) -> &str {
    let app = app.trim();
    let name = app.trim_end_matches('/').rsplit('/').next().unwrap_or(app);
    let name = match name.len().checked_sub(4) {
        Some(cut) if name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(".app") => &name[..cut],
        _ => name,
    };
    match name.trim() {
        "" => app,
        stem => stem,
    }
}

/// Whether two app names are the same to a launcher that matches names loosely: equal
/// ignoring case, or equal once only letters and digits are kept (`Ter-minal`, `TERMINAL`,
/// `terminal ` all name `Terminal`).
pub(crate) fn same_app_name(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    let mut x = a.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase);
    let mut y = b.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase);
    let mut any = false;
    loop {
        match (x.next(), y.next()) {
            (None, None) => return any,
            (Some(p), Some(q)) if p == q => any = true,
            _ => return false,
        }
    }
}

fn trimmed(list: &[String]) -> Vec<String> {
    list.iter().map(|s| s.trim().to_string()).collect()
}

fn finite(p: Point) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

/// A character in typed text that the backend delivers as a key press or that changes how
/// the text reads: C0 controls other than newline / carriage return / tab, DEL, C1 controls,
/// and zero-width / bidirectional-override characters.
fn hidden_key_press(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || url::is_invisible(c)
}

fn class_name(class: ActionClass) -> &'static str {
    match class {
        ActionClass::Mouse => "mouse",
        ActionClass::Keyboard => "keyboard",
        ActionClass::Element => "element",
        ActionClass::Launch => "app launch",
        ActionClass::Activate => "app / window activation",
        ActionClass::Quit => "app quit",
        ActionClass::Open => "open",
        ActionClass::Wait => "wait",
        ActionClass::Screenshot => "screenshot",
        ActionClass::Unknown => "unknown",
        ActionClass::Read => "read",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{ActionToggles, AppRules, WindowRules};

    fn compiled(edit: impl FnOnce(&mut Policy)) -> CompiledPolicy {
        let mut policy = Policy::default();
        edit(&mut policy);
        CompiledPolicy::new(policy).unwrap()
    }

    fn chord(s: &str) -> KeyChord {
        s.parse().unwrap()
    }

    fn pt(x: f64, y: f64) -> Point {
        Point::new(x, y)
    }

    #[derive(Debug, PartialEq)]
    enum Want {
        Allow,
        Confirm,
        Deny,
    }

    fn outcome(d: &Decision) -> Want {
        match d {
            Decision::Allow => Want::Allow,
            Decision::Confirm(_) => Want::Confirm,
            Decision::Deny(_) => Want::Deny,
        }
    }

    #[test]
    #[cfg(not(windows))] // the macOS defaults; Windows has its own table below
    fn key_chords_table() {
        let default = compiled(|_| {});
        let raw_ok = compiled(|p| p.keys.allow_raw_keycodes = true);
        let cases: &[(&CompiledPolicy, &str, Want)] = &[
            (&default, "cmd+q", Want::Deny),
            (&default, "cmd+Q", Want::Deny),
            (&default, "cmd+shift+q", Want::Deny),
            (&default, "ctrl+cmd+q", Want::Deny),
            (&default, "cmd+alt+shift+q", Want::Deny),
            (&default, "q", Want::Allow),
            (&default, "shift+q", Want::Allow),
            (&default, "cmd+w", Want::Allow),
            (&default, "cmd+alt+escape", Want::Deny),
            (&default, "cmd+alt+shift+escape", Want::Deny),
            (&default, "escape", Want::Allow),
            (&default, "cmd+escape", Want::Allow),
            (&default, "cmd+shift+delete", Want::Deny),
            (&default, "cmd+delete", Want::Allow),
            (&default, "cmd+c", Want::Allow),
            (&default, "raw:12", Want::Deny),
            (&default, "cmd+raw:12", Want::Deny),
            (&raw_ok, "raw:12", Want::Allow),
            (&default, "cmd", Want::Allow),
        ];
        for (policy, text, want) in cases {
            let d = policy.check_static(&Op::Key { chord: chord(text) });
            assert_eq!(outcome(&d), *want, "{text}: {d:?}");
            let d = policy.check_static(&Op::KeyDown { chord: chord(text) });
            assert_eq!(outcome(&d), *want, "key_down {text}: {d:?}");
        }
        let d = default.check_static(&Op::Key { chord: chord("cmd+shift+q") });
        assert_eq!(d.reason(), Some("key chord shift+cmd+q (log out) is denied"));
        let d = default.check_static(&Op::Key { chord: chord("cmd+alt+q") });
        assert_eq!(d.reason(), Some("key chord alt+cmd+q is denied (matches cmd+q)"));
    }

    #[test]
    #[cfg(windows)]
    fn windows_key_chords_table() {
        let default = compiled(|_| {});
        let cases: &[(&str, Want)] = &[
            ("alt+f4", Want::Deny),
            ("alt+shift+f4", Want::Deny),
            ("f4", Want::Allow),
            ("ctrl+f4", Want::Allow),
            ("cmd+q", Want::Deny),
            ("ctrl+q", Want::Deny),
            ("ctrl+shift+delete", Want::Deny),
            ("ctrl+alt+delete", Want::Deny),
            ("ctrl+shift+escape", Want::Deny),
            ("cmd+alt+escape", Want::Allow),
            ("cmd+shift+3", Want::Allow),
            ("cmd+c", Want::Allow),
            ("ctrl+tab", Want::Allow),
            ("raw:12", Want::Deny),
        ];
        for (text, want) in cases {
            let d = default.check_static(&Op::Key { chord: chord(text) });
            assert_eq!(outcome(&d), *want, "{text}: {d:?}");
        }
    }

    #[test]
    fn held_modifiers_count_toward_chords() {
        let policy = compiled(|_| {});
        let q = Action::KeyDown { key: Key::Char('q') };
        let op = Op::from_action(&q, Modifiers::CMD, || unreachable!()).unwrap();
        assert_eq!(outcome(&policy.check_static(&op)), Want::Deny);
        let op = Op::from_action(&q, Modifiers::NONE, || unreachable!()).unwrap();
        assert_eq!(outcome(&policy.check_static(&op)), Want::Allow);
        let key = Action::key(chord("shift+q"));
        let op = Op::from_action(&key, Modifiers::CMD, || unreachable!()).unwrap();
        assert_eq!(outcome(&policy.check_static(&op)), Want::Deny);
    }

    #[test]
    fn toggles_table() {
        let id = ElementId::new("e");
        type Disable = fn(&mut ActionToggles);
        let ops: Vec<(Op<'_>, Disable)> = vec![
            (Op::Click { at: pt(1.0, 1.0), button: MouseButton::Left, count: 1 }, |t| t.mouse = false),
            (Op::Scroll { at: pt(1.0, 1.0), dx: 0.0, dy: 5.0 }, |t| t.mouse = false),
            (Op::TypeText { text: "hi" }, |t| t.keyboard = false),
            (Op::Key { chord: chord("a") }, |t| t.keyboard = false),
            (Op::Press { element: &id, action: "AXPress" }, |t| t.element = false),
            (Op::SetValue { element: &id, value: "v" }, |t| t.element = false),
            (Op::Launch { app: "Safari" }, |t| t.launch = false),
            (Op::Activate { pid: 1 }, |t| t.activate = false),
            (Op::FocusWindow { id: WindowId(1) }, |t| t.activate = false),
            (Op::Open { target: "https://example.com" }, |t| t.open = false),
            (Op::Capture, |t| t.screenshot = false),
        ];
        let default = compiled(|_| {});
        for (op, disable) in &ops {
            assert_eq!(outcome(&default.check_static(op)), Want::Allow, "{op:?}");
            let off = compiled(|p| disable(&mut p.actions));
            let d = off.check_static(op);
            assert_eq!(outcome(&d), Want::Deny, "{op:?}");
            assert!(d.reason().unwrap().contains("disabled by policy"), "{d:?}");
        }
        // Quit is off by default and can be enabled.
        assert_eq!(outcome(&default.check_static(&Op::Quit { pid: 1 })), Want::Deny);
        let quit_ok = compiled(|p| p.actions.quit = true);
        assert_eq!(outcome(&quit_ok.check_static(&Op::Quit { pid: 1 })), Want::Allow);
        // Releases are possible even with the class disabled; unknown kinds never are.
        let none = compiled(|p| {
            p.actions.mouse = false;
            p.actions.keyboard = false;
        });
        assert!(none.check_static(&Op::KeyUp { key: Key::Shift }).is_allow());
        assert!(none.check_static(&Op::MouseUp { at: pt(0.0, 0.0), button: MouseButton::Left }).is_allow());
        let permissive = CompiledPolicy::new(Policy::permissive()).unwrap();
        assert_eq!(outcome(&permissive.check_static(&Op::Unknown { kind: "teleport" })), Want::Deny);
        assert!(permissive.check_static(&Op::Wait { ms: 1_000_000 }).is_allow());
    }

    #[test]
    fn text_and_wait_limits() {
        let policy = compiled(|p| {
            p.limits.max_text_len = 5;
            p.limits.max_wait_ms = 100;
        });
        let id = ElementId::new("e");
        let cases: &[(Op<'_>, Want)] = &[
            (Op::TypeText { text: "hello" }, Want::Allow),
            (Op::TypeText { text: "hello!" }, Want::Deny),
            // Five characters, ten bytes: the limit counts characters.
            (Op::TypeText { text: "ééééé" }, Want::Allow),
            (Op::TypeText { text: "éééééé" }, Want::Deny),
            (Op::SetValue { element: &id, value: "123456" }, Want::Deny),
            (Op::SetValue { element: &id, value: "" }, Want::Allow),
            (Op::Wait { ms: 100 }, Want::Allow),
            (Op::Wait { ms: 101 }, Want::Deny),
        ];
        for (op, want) in cases {
            assert_eq!(outcome(&policy.check_static(op)), *want, "{op:?}");
        }
    }

    #[test]
    fn regions_table() {
        let policy = compiled(|p| {
            p.regions.deny = vec![Rect::new(100.0, 100.0, 50.0, 50.0), Rect::new(0.0, 0.0, 1280.0, 24.0)]
        });
        let left = MouseButton::Left;
        let drag = |path: &'static [Point]| Op::Drag { path, button: left };
        const THROUGH: &[Point] = &[Point::new(50.0, 125.0), Point::new(200.0, 125.0)];
        const DIAGONAL: &[Point] = &[Point::new(90.0, 160.0), Point::new(160.0, 90.0)];
        const AROUND: &[Point] = &[Point::new(50.0, 90.0), Point::new(200.0, 90.0), Point::new(200.0, 200.0)];
        const CORNER_MISS: &[Point] = &[Point::new(90.0, 105.0), Point::new(105.0, 90.0)];
        const ENDS_INSIDE: &[Point] = &[Point::new(50.0, 50.0), Point::new(120.0, 120.0)];
        const SINGLE_INSIDE: &[Point] = &[Point::new(120.0, 120.0)];
        const VERTICAL: &[Point] = &[Point::new(125.0, 50.0), Point::new(125.0, 300.0)];
        let cases: &[(Op<'_>, Want)] = &[
            (Op::Click { at: pt(120.0, 120.0), button: left, count: 1 }, Want::Deny),
            (Op::Click { at: pt(150.0, 120.0), button: left, count: 1 }, Want::Allow),
            (Op::Click { at: pt(99.9, 120.0), button: left, count: 1 }, Want::Allow),
            (Op::MouseMove { to: pt(640.0, 10.0) }, Want::Deny),
            (Op::MouseDown { at: pt(100.0, 100.0), button: left }, Want::Deny),
            (Op::MouseUp { at: pt(100.0, 100.0), button: left }, Want::Deny),
            (Op::DragTo { to: pt(149.0, 149.0), button: left }, Want::Deny),
            (Op::Scroll { at: pt(125.0, 125.0), dx: 0.0, dy: 1.0 }, Want::Deny),
            (Op::Scroll { at: pt(300.0, 300.0), dx: 0.0, dy: 1.0 }, Want::Allow),
            (drag(THROUGH), Want::Deny),
            (drag(DIAGONAL), Want::Deny),
            (drag(AROUND), Want::Allow),
            (drag(CORNER_MISS), Want::Allow),
            (drag(ENDS_INSIDE), Want::Deny),
            (drag(SINGLE_INSIDE), Want::Deny),
            (drag(VERTICAL), Want::Deny),
            (drag(&[]), Want::Allow),
        ];
        for (op, want) in cases {
            assert_eq!(outcome(&policy.check_static(op)), *want, "{op:?}");
        }
    }

    #[test]
    fn open_targets_table() {
        let default = compiled(|_| {});
        let domains = compiled(|p| {
            p.urls.allow_domains = vec!["example.com".into(), "*.corp.test".into()];
            p.urls.deny_domains = vec!["evil.example.com".into()];
        });
        let deny_only = compiled(|p| p.urls.deny_domains = vec!["evil.test".into()]);
        let files = compiled(|p| p.urls.allow_schemes = vec!["https".into(), "file".into()]);
        let any_scheme = compiled(|p| {
            p.urls.allow_schemes.clear();
            p.urls.deny_schemes = vec!["javascript".into()];
        });
        let cases: &[(&CompiledPolicy, &str, Want)] = &[
            (&default, "https://example.com/path?q=1", Want::Allow),
            (&default, "HTTP://EXAMPLE.COM", Want::Allow),
            (&default, "ftp://example.com", Want::Deny),
            (&default, "file:///etc/passwd", Want::Deny),
            (&default, "/etc/passwd", Want::Deny),
            (&default, "~/Documents/notes.txt", Want::Deny),
            (&default, "x-apple.systempreferences:com.apple.preference.security", Want::Deny),
            (&default, "javascript:alert(1)", Want::Deny),
            (&default, "mailto:someone@example.com", Want::Deny),
            (&default, "", Want::Deny),
            (&default, "https://exa\nmple.com", Want::Deny),
            (&default, "https:example.com", Want::Deny),
            (&default, "https:/example.com", Want::Deny),
            (&default, "https:\\\\example.com", Want::Deny),
            (&domains, "https://example.com", Want::Allow),
            (&domains, "https://www.example.com/a", Want::Allow),
            (&domains, "https://example.com:8443/a", Want::Allow),
            (&domains, "https://example.com./a", Want::Allow),
            (&domains, "https://notexample.com", Want::Deny),
            (&domains, "https://example.com.evil.test", Want::Deny),
            (&domains, "https://example.com@evil.test/", Want::Deny),
            (&domains, "https://evil.test/?example.com", Want::Deny),
            (&domains, "https://evil.test#@example.com", Want::Deny),
            (&domains, "https://evil.test\\@example.com", Want::Deny),
            (&domains, "https://evil.example.com", Want::Deny),
            (&domains, "https://a.evil.example.com", Want::Deny),
            (&domains, "https://build.corp.test", Want::Allow),
            (&domains, "https://corp.test", Want::Deny),
            (&domains, "https://user:pw@example.com/", Want::Allow),
            (&domains, "https://ex%61mple.com/", Want::Deny),
            (&domains, "https://[::1]:8080/", Want::Deny),
            (&deny_only, "https://evil.test", Want::Deny),
            (&deny_only, "https://EVIL.test", Want::Deny),
            (&deny_only, "https://fine.test", Want::Allow),
            (&deny_only, "https://[::1]/", Want::Allow),
            (&files, "/Users/someone/report.pdf", Want::Allow),
            (&files, "file:///Users/someone/report.pdf", Want::Allow),
            (&files, "http://example.com", Want::Deny),
            (&any_scheme, "slack://open", Want::Allow),
            (&any_scheme, "JavaScript:alert(1)", Want::Deny),
            // With any scheme allowed, file paths still need `file` listed explicitly.
            (&any_scheme, "C:relative", Want::Deny),
        ];
        for (policy, target, want) in cases {
            let d = policy.check_static(&Op::Open { target });
            assert_eq!(outcome(&d), *want, "{target:?}: {d:?}");
        }
    }

    fn target<'a>(app: &'a str, bundle: &'a str, title: &'a str) -> TargetView<'a> {
        TargetView {
            pid: Some(1),
            app_name: Some(app),
            bundle_id: Some(bundle),
            window_id: Some(WindowId(1)),
            window_title: Some(title),
            ..TargetView::default()
        }
    }

    #[test]
    fn app_and_title_rules_table() {
        let deny = compiled(|p| {
            p.apps = AppRules { allow: vec![], deny: vec!["com.apple.Terminal".into(), "*Wallet*".into()] };
            p.windows = WindowRules { deny_titles: vec!["Private".into(), "secret-*".into()] };
        });
        let allow = compiled(|p| {
            p.apps = AppRules {
                allow: vec!["com.apple.*".into(), "Notes".into()],
                deny: vec!["com.apple.Terminal".into()],
            };
        });
        let click = Op::Click { at: pt(1.0, 1.0), button: MouseButton::Left, count: 1 };
        let cases: &[(&CompiledPolicy, TargetView<'_>, Want)] = &[
            (&deny, target("Terminal", "com.apple.Terminal", "zsh"), Want::Deny),
            (&deny, target("Terminal", "COM.APPLE.TERMINAL", "zsh"), Want::Deny),
            (&deny, target("Safari", "com.apple.Safari", "Start Page"), Want::Allow),
            (&deny, target("My Wallet Pro", "com.vendor.w", "Home"), Want::Deny),
            (&deny, target("Safari", "com.apple.Safari", "My private notes"), Want::Deny),
            (&deny, target("Safari", "com.apple.Safari", "secret-plans"), Want::Deny),
            (&deny, target("Safari", "com.apple.Safari", "top secret-plans"), Want::Allow),
            (&deny, TargetView::default(), Want::Allow),
            (&allow, target("Safari", "com.apple.Safari", "Start Page"), Want::Allow),
            (&allow, target("Notes", "org.other.notes", "Untitled"), Want::Allow),
            (&allow, target("Firefox", "org.mozilla.firefox", "Start"), Want::Deny),
            (&allow, target("Terminal", "com.apple.Terminal", "zsh"), Want::Deny),
            (&allow, TargetView::default(), Want::Deny),
        ];
        for (policy, view, want) in cases {
            let d = policy.check_target(&click, view);
            assert_eq!(outcome(&d), *want, "{view:?}: {d:?}");
        }
        let d = allow.check_target(&click, &TargetView::default());
        assert_eq!(d.reason(), Some("target is not a window of an allowed app"));
        let d = deny.check_target(&click, &target("Terminal", "com.apple.Terminal", "zsh"));
        assert_eq!(d.reason(), Some("app Terminal (com.apple.Terminal) is on the deny list"));
    }

    #[test]
    fn sensitive_contexts_table() {
        let confirm = compiled(|_| {});
        let deny = compiled(|p| p.sensitive.mode = SensitiveMode::Deny);
        let off = compiled(|p| p.sensitive.mode = SensitiveMode::Allow);
        let no_fields = compiled(|p| p.sensitive.secure_text_fields = false);
        let secure = TargetView {
            element_role: Some("AXTextField"),
            element_subrole: Some("AXSecureTextField"),
            ..target("Safari", "com.apple.Safari", "Example")
        };
        let secure_role = TargetView {
            element_role: Some("AXSecureTextField"),
            ..target("Safari", "com.apple.Safari", "Example")
        };
        let plain = TargetView {
            element_role: Some("AXTextField"),
            ..target("Safari", "com.apple.Safari", "Example")
        };
        let click = Op::Click { at: pt(1.0, 1.0), button: MouseButton::Left, count: 1 };
        let typing = Op::TypeText { text: "x" };
        let cases: &[(&CompiledPolicy, Op<'_>, TargetView<'_>, Want)] = &[
            (&confirm, typing, secure, Want::Confirm),
            (&confirm, typing, secure_role, Want::Confirm),
            (&confirm, typing, plain, Want::Allow),
            (&deny, typing, secure, Want::Deny),
            (&off, typing, secure, Want::Allow),
            (&no_fields, typing, secure, Want::Allow),
            (
                &confirm,
                click,
                target("Keychain Access", "com.apple.keychainaccess", "Keychain Access"),
                Want::Confirm,
            ),
            (&confirm, click, target("1Password", "com.1password.1password", "Vault"), Want::Confirm),
            (&confirm, click, target("SecurityAgent", "com.apple.SecurityAgent", ""), Want::Confirm),
            (
                &confirm,
                click,
                target("System Settings", "com.apple.systempreferences", "Privacy & Security"),
                Want::Confirm,
            ),
            (
                &confirm,
                click,
                target("System Settings", "com.apple.systempreferences", "Touch ID & Password"),
                Want::Confirm,
            ),
            (
                &confirm,
                click,
                target("System Settings", "com.apple.systempreferences", "Displays"),
                Want::Allow,
            ),
            // Pane names only count inside the settings app.
            (&confirm, click, target("TextEdit", "com.apple.TextEdit", "Sharing ideas.txt"), Want::Allow),
            (
                &confirm,
                click,
                target("Safari", "com.apple.Safari", "Riverside Bank – Accounts"),
                Want::Confirm,
            ),
            (&confirm, click, target("Safari", "com.apple.Safari", "Sign in – Example"), Want::Confirm),
            (&confirm, click, target("Safari", "com.apple.Safari", "PayPal: Send Money"), Want::Confirm),
            (&confirm, click, target("Safari", "com.apple.Safari", "Rust documentation"), Want::Allow),
            (&deny, click, target("Safari", "com.apple.Safari", "Riverside Bank"), Want::Deny),
            (&off, click, target("Safari", "com.apple.Safari", "Riverside Bank"), Want::Allow),
            // Hovering and releasing never need confirmation.
            (
                &confirm,
                Op::MouseMove { to: pt(1.0, 1.0) },
                target("Safari", "com.apple.Safari", "Riverside Bank"),
                Want::Allow,
            ),
            (
                &deny,
                Op::MouseUp { at: pt(1.0, 1.0), button: MouseButton::Left },
                target("Safari", "com.apple.Safari", "Riverside Bank"),
                Want::Allow,
            ),
            (&deny, Op::KeyUp { key: Key::Shift }, secure, Want::Allow),
            (&confirm, click, TargetView::default(), Want::Allow),
        ];
        for (policy, op, view, want) in cases {
            let d = policy.check_target(op, view);
            assert_eq!(outcome(&d), *want, "{op:?} on {view:?}: {d:?}");
        }
    }

    #[test]
    fn deny_rules_beat_sensitive_confirmation() {
        let policy = compiled(|p| p.apps.deny = vec!["com.apple.keychainaccess".into()]);
        let d = policy.check_target(
            &Op::TypeText { text: "x" },
            &target("Keychain Access", "com.apple.keychainaccess", "Keychain Access"),
        );
        assert_eq!(outcome(&d), Want::Deny);
    }

    #[test]
    fn launch_rules_table() {
        let deny = compiled(|p| p.apps.deny = vec!["Terminal".into(), "com.apple.Terminal".into()]);
        let allow = compiled(|p| p.apps.allow = vec!["Safari".into(), "com.apple.Safari".into()]);
        let default = compiled(|_| {});
        let cases: &[(&CompiledPolicy, &str, Want)] = &[
            (&deny, "Terminal", Want::Deny),
            (&deny, "com.apple.Terminal", Want::Deny),
            (&deny, "/System/Applications/Utilities/Terminal.app", Want::Deny),
            (&deny, "Safari", Want::Allow),
            (&allow, "Safari", Want::Allow),
            (&allow, "com.apple.Safari", Want::Allow),
            (&allow, "/Applications/Safari.app", Want::Allow),
            (&allow, "/Applications/Firefox.app", Want::Deny),
            (&allow, "Firefox", Want::Deny),
            (&default, "Keychain Access", Want::Confirm),
            (&default, "/System/Applications/Utilities/Keychain Access.app", Want::Confirm),
            (&default, "TextEdit", Want::Allow),
            // Spellings a launcher reads as the same app.
            (&deny, " Terminal ", Want::Deny),
            (&deny, "Terminal.APP", Want::Deny),
            (&deny, "/System/Applications/Utilities/Terminal.App/", Want::Deny),
            (&allow, " Safari.APP", Want::Allow),
        ];
        for (policy, app, want) in cases {
            let op = Op::Launch { app };
            let d = policy.check_launch(&op, app);
            assert_eq!(outcome(&d), *want, "{app:?}: {d:?}");
        }
    }

    #[test]
    fn stray_spaces_in_name_lists_still_match() {
        let policy = compiled(|p| {
            p.apps.deny = vec![" Terminal ".into()];
            p.terminals.apps = vec!["\tcom.example.Shell".into()];
            p.elements.deny_titles = vec!["Quit ".into()];
        });
        let terminal = TargetView { app_name: Some("Terminal"), ..TargetView::default() };
        assert!(policy.app_denied(&terminal).is_some());
        let shell = TargetView { bundle_id: Some("com.example.Shell"), ..TargetView::default() };
        assert_eq!(outcome(&policy.check_terminal(&shell)), Want::Confirm);
        assert!(policy.element_denied(Some("Quit")).is_some());
        let allow = compiled(|p| p.apps.allow = vec!["Safari ".into()]);
        let safari = TargetView { app_name: Some("Safari"), ..TargetView::default() };
        assert!(allow.app_denied(&safari).is_none());
    }

    #[test]
    fn launch_spellings() {
        for (spec, stem) in [
            ("Terminal", "Terminal"),
            ("  Terminal.app ", "Terminal"),
            ("Terminal.APP", "Terminal"),
            ("/Applications/Utilities/Terminal.App/", "Terminal"),
            ("com.apple.Terminal", "com.apple.Terminal"),
            (".app", ".app"),
            ("/", "/"),
            ("é.APP", "é"),
        ] {
            assert_eq!(launch_stem(spec), stem, "{spec:?}");
        }
        for (a, b, same) in [
            ("Terminal", "terminal", true),
            ("Terminal", " TERMINAL ", true),
            ("Terminal", "Ter-minal", true),
            ("Visual Studio Code", "visualstudiocode", true),
            ("Terminal", "Termin", false),
            ("Terminal", "", false),
            ("-", "", false),
            ("Ärger", "ärger", true),
        ] {
            assert_eq!(same_app_name(a, b), same, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn decision_combination() {
        let (c, d) = (Decision::Confirm("c".into()), Decision::Deny("d".into()));
        assert_eq!(Decision::Allow.and(c.clone()), c);
        assert_eq!(c.clone().and(d.clone()), d);
        assert_eq!(d.clone().and(c.clone()), d);
        assert_eq!(c.clone().and(Decision::Confirm("other".into())), c);
        assert_eq!(Decision::Allow.and(Decision::Allow), Decision::Allow);
    }

    #[test]
    fn invalid_policies_are_rejected() {
        for edit in [
            (|p: &mut Policy| p.limits.actions_per_second = -1.0) as fn(&mut Policy),
            |p| p.limits.actions_per_second = f64::NAN,
            |p| p.regions.deny = vec![Rect::new(0.0, 0.0, -5.0, 5.0)],
            |p| p.regions.deny = vec![Rect::new(f64::INFINITY, 0.0, 5.0, 5.0)],
            |p| p.apps.deny = vec!["  ".into()],
            |p| p.sensitive.titles.push(String::new()),
            |p| p.urls.deny_domains = vec!["".into()],
        ] {
            let mut policy = Policy::default();
            edit(&mut policy);
            assert!(matches!(CompiledPolicy::new(policy), Err(Error::InvalidArgument(_))));
        }
    }

    #[test]
    fn op_lowering() {
        let cursor = || Ok(pt(7.0, 8.0));
        let click =
            Action::Click { at: None, button: MouseButton::Right, count: 2, modifiers: Modifiers::NONE };
        assert_eq!(
            Op::from_action(&click, Modifiers::NONE, cursor).unwrap(),
            Op::Click { at: pt(7.0, 8.0), button: MouseButton::Right, count: 2 }
        );
        let failing = || Err(Error::other("no cursor"));
        assert!(Op::from_action(&click, Modifiers::NONE, failing).is_err());
        let press = Action::Press { element: ElementId::new("e"), action: None };
        let op = Op::from_action(&press, Modifiers::NONE, cursor).unwrap();
        assert!(matches!(op, Op::Press { action: "AXPress", .. }));
        assert_eq!(op.class(), ActionClass::Element);
        assert!(Op::MouseUp { at: pt(0.0, 0.0), button: MouseButton::Left }.is_release());
        assert!(!Op::KeyUp { key: Key::Shift }.is_metered());
        assert!(Op::TypeText { text: "" }.is_metered());
        assert!(!Op::TypeText { text: "" }.changes_focus());
        assert!(Op::Key { chord: chord("tab") }.changes_focus());
    }
}
