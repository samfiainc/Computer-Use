//! Condition waits: block until something is true of the UI, with a deadline and cancellation.
//!
//! A [`Probe`] checks one condition against the backend. [`Waiter::wait_for`] runs it with
//! adaptive polling — or, when the waiter's [`ChangeHub`](crate::ChangeHub) pushes every
//! [`ChangeKind`](crate::ChangeKind) the probe depends on, only when an event arrives.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use cu_core::{
    AppInfo, Backend, CaptureOptions, CaptureTarget, Element, ElementId, Error, Frame, Pid, Rect, Result,
    TextRegion, TreeOptions, WindowId, WindowInfo,
};

use crate::diff::{DiffScope, FrameDiffer, SampledDiffer};
use crate::source::ChangeKinds;
use crate::waiter::{PollPolicy, Waiter};

/// One condition, checkable against a backend.
pub trait Probe {
    /// What the wait yields once the condition holds.
    type Output;

    /// Check now. `Ok(None)` means "not yet". Errors end the wait, so a probe should map
    /// conditions that merely mean "not yet" (an element that does not exist so far) to
    /// `Ok(None)` and reserve `Err` for things waiting cannot fix (a missing permission).
    fn check(&mut self, backend: &Backend) -> Result<Option<Self::Output>>;

    /// The kinds of change that can make the condition become true. If the waiter's hub
    /// pushes all of them, the wait re-checks on events instead of polling. The default,
    /// none, always polls.
    fn interest(&self) -> ChangeKinds {
        ChangeKinds::NONE
    }

    /// A short description for timeout errors, e.g. `element "OK" to be enabled`.
    fn describe(&self) -> String;
}

impl<P: Probe + ?Sized> Probe for &mut P {
    type Output = P::Output;

    fn check(&mut self, backend: &Backend) -> Result<Option<Self::Output>> {
        (**self).check(backend)
    }

    fn interest(&self) -> ChangeKinds {
        (**self).interest()
    }

    fn describe(&self) -> String {
        (**self).describe()
    }
}

/// Deadline and cadence for a condition wait.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaitOptions {
    /// Fail with [`Error::Timeout`] after this long (default 5 s). The condition is always
    /// checked one last time at the deadline.
    pub timeout: Duration,
    pub poll: PollPolicy,
}

impl Default for WaitOptions {
    fn default() -> Self {
        Self { timeout: Duration::from_secs(5), poll: PollPolicy::default() }
    }
}

impl WaitOptions {
    pub fn timeout(timeout: Duration) -> Self {
        Self { timeout, ..Self::default() }
    }
}

impl From<Duration> for WaitOptions {
    fn from(timeout: Duration) -> Self {
        Self::timeout(timeout)
    }
}

/// A satisfied wait.
#[derive(Debug, Clone, PartialEq)]
pub struct Waited<T> {
    /// What the probe found.
    pub value: T,
    /// How long the wait took.
    pub elapsed: Duration,
    /// How many times the condition was checked.
    pub polls: u32,
}

impl Waiter {
    /// Block until `probe` yields a value.
    ///
    /// The probe is checked immediately, so a condition that already holds returns without
    /// sleeping. Fails with [`Error::Timeout`] at the deadline, [`Error::Cancelled`] as soon
    /// as the waiter's [`AbortSignal`](crate::AbortSignal) fires, or whatever error the probe
    /// returns.
    pub fn wait_for<P: Probe>(&self, mut probe: P, options: &WaitOptions) -> Result<Waited<P::Output>> {
        let mut cursor = self.arm();
        let clock = &*self.clock;
        let start = clock.now();
        let deadline = start + options.timeout;
        let interest = probe.interest();
        let mut interval = options.poll.initial;
        let mut polls = 0u32;
        loop {
            self.abort.check()?;
            let began = clock.now();
            let found = probe.check(&self.backend)?;
            polls += 1;
            let now = clock.now();
            if let Some(value) = found {
                return Ok(Waited { value, elapsed: now.saturating_sub(start), polls });
            }
            // `began`, not `now`: a check that started before the deadline may have missed a
            // change that landed while it ran, so one more is owed.
            if began >= deadline {
                return Err(Error::Timeout(now.saturating_sub(start), probe.describe()));
            }
            let event_driven = !interest.is_empty() && self.hub.pushed().contains_all(interest);
            let pause = if event_driven {
                options.poll.event_fallback
            } else {
                interval.max(now.saturating_sub(began))
            };
            let fired = self.pause(&mut cursor, interest, pause.min(deadline.saturating_sub(now)))?;
            interval =
                if fired.intersects(interest) { options.poll.initial } else { options.poll.grow(interval) };
        }
    }

    /// Wait for an element matching `matcher` to reach `state`. Yields the element (without
    /// children), or `None` for [`ElementState::Gone`].
    pub fn wait_for_element(
        &self,
        matcher: ElementMatcher,
        state: ElementState,
        options: &WaitOptions,
    ) -> Result<Waited<Option<Element>>> {
        self.wait_for(ElementProbe::new(matcher, state), options)
    }

    /// Wait for a window matching `matcher` to reach `state`. Yields the window, or `None`
    /// for [`WindowState::Gone`].
    pub fn wait_for_window(
        &self,
        matcher: WindowMatch,
        state: WindowState,
        options: &WaitOptions,
    ) -> Result<Waited<Option<WindowInfo>>> {
        self.wait_for(WindowProbe { matcher, state }, options)
    }

    /// Wait for an application to reach `state`. Yields the app, or `None` for
    /// [`AppState::Gone`].
    pub fn wait_for_app(
        &self,
        matcher: AppMatch,
        state: AppState,
        options: &WaitOptions,
    ) -> Result<Waited<Option<AppInfo>>> {
        self.wait_for(AppProbe { matcher, state }, options)
    }

    /// Wait for text matching `text` to be on screen (by OCR), optionally only inside
    /// `region`. Yields the matching text run. Needs a text recognizer in the backend.
    pub fn wait_for_text(
        &self,
        text: TextMatch,
        region: Option<Rect>,
        options: &WaitOptions,
    ) -> Result<Waited<TextRegion>> {
        self.wait_for(Present(TextProbe::new(text, region)), options)
    }

    /// Wait for no on-screen text to match `text` any more.
    pub fn wait_for_text_gone(
        &self,
        text: TextMatch,
        region: Option<Rect>,
        options: &WaitOptions,
    ) -> Result<Waited<()>> {
        self.wait_for(TextProbe::new(text, region).gone(), options).map(|w| Waited {
            value: (),
            elapsed: w.elapsed,
            polls: w.polls,
        })
    }

    /// Wait for the screen (or `region` of it) to differ from how it looks now. Yields where
    /// it changed, in global points. To compare against an earlier frame instead, use
    /// [`ScreenChangeProbe::since`] with [`wait_for`](Waiter::wait_for). For the opposite —
    /// waiting for the screen to *stop* changing — use [`settle`](Waiter::settle).
    pub fn wait_for_screen_change(
        &self,
        region: Option<Rect>,
        options: &WaitOptions,
    ) -> Result<Waited<Vec<Rect>>> {
        let mut probe = ScreenChangeProbe::new(region);
        probe.differ = (self.differ)();
        self.wait_for(probe, options)
    }

    /// Wait for keyboard focus to move to a different element than it is on now. Yields the
    /// newly focused element, or `None` if focus went away entirely. To compare against a
    /// focus read earlier (before an action), use [`FocusChangeProbe::since`].
    pub fn wait_for_focus_change(&self, options: &WaitOptions) -> Result<Waited<Option<Element>>> {
        self.wait_for(FocusChangeProbe::new(), options)
    }

    /// Wait for an arbitrary condition, polled. `check` returns `Ok(Some(value))` to finish.
    pub fn wait_until<T>(
        &self,
        description: impl Into<String>,
        check: impl FnMut(&Backend) -> Result<Option<T>>,
        options: &WaitOptions,
    ) -> Result<Waited<T>> {
        self.wait_for(
            FnProbe { description: description.into(), interest: ChangeKinds::NONE, check },
            options,
        )
    }
}

/// A [`Probe`] made from a closure.
pub struct FnProbe<F> {
    pub description: String,
    /// Kinds of change that can satisfy the closure; see [`Probe::interest`].
    pub interest: ChangeKinds,
    pub check: F,
}

impl<T, F: FnMut(&Backend) -> Result<Option<T>>> Probe for FnProbe<F> {
    type Output = T;

    fn check(&mut self, backend: &Backend) -> Result<Option<T>> {
        (self.check)(backend)
    }

    fn interest(&self) -> ChangeKinds {
        self.interest
    }

    fn describe(&self) -> String {
        self.description.clone()
    }
}

type StrPredicate = Arc<dyn Fn(&str) -> bool + Send + Sync>;
type ElementPredicate = Arc<dyn Fn(&Element) -> bool + Send + Sync>;

/// How to compare a string: an element's value, a window title, recognised text.
#[derive(Clone)]
pub enum TextMatch {
    /// Equal, byte for byte.
    Exact(String),
    /// Contains the needle, case-sensitively.
    Contains(String),
    /// Contains the needle, ignoring case (Unicode lowercase per character, final sigma folded;
    /// the same comparison as cu-query's `~=`).
    ContainsIgnoreCase(String),
    /// Anything a function accepts; the string describes it in errors.
    Predicate(String, StrPredicate),
}

impl TextMatch {
    pub fn exact(text: impl Into<String>) -> Self {
        TextMatch::Exact(text.into())
    }

    pub fn contains(text: impl Into<String>) -> Self {
        TextMatch::Contains(text.into())
    }

    /// Case-insensitive containment — the right default for OCR output.
    pub fn contains_ignore_case(text: impl Into<String>) -> Self {
        TextMatch::ContainsIgnoreCase(text.into().to_lowercase())
    }

    pub fn predicate(
        description: impl Into<String>,
        test: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        TextMatch::Predicate(description.into(), Arc::new(test))
    }

    pub fn matches(&self, text: &str) -> bool {
        match self {
            TextMatch::Exact(want) => text == want,
            TextMatch::Contains(needle) => text.contains(needle.as_str()),
            TextMatch::ContainsIgnoreCase(needle) => fold_lower(text).contains(&fold_lower(needle)),
            TextMatch::Predicate(_, test) => test(text),
        }
    }
}

impl fmt::Debug for TextMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TextMatch::Exact(s) => write!(f, "{s:?}"),
            TextMatch::Contains(s) => write!(f, "containing {s:?}"),
            TextMatch::ContainsIgnoreCase(s) => write!(f, "containing {s:?} (any case)"),
            TextMatch::Predicate(description, _) => f.write_str(description),
        }
    }
}

/// Lowercase `s` for case-insensitive comparison the way cu-query's `~=` does: per character
/// (`str::to_lowercase` lowercases a word-final `Σ` to `ς`, so "ΔΟΣ" would not be found in
/// "ΟΔΟΣΑ"), with final sigma folded to `σ`.
fn fold_lower(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).map(|c| if c == 'ς' { 'σ' } else { c }).collect()
}

/// Which element a wait is about.
#[derive(Clone)]
#[non_exhaustive]
pub enum ElementMatcher {
    /// A known handle. The cheapest to poll: one element is re-read, not the tree.
    Id(ElementId),
    /// The first element in the tree (depth-first) that a function accepts; the string
    /// describes it in errors.
    Predicate(String, ElementPredicate),
    /// The elements a cu-query selector matches.
    #[cfg(feature = "query")]
    Selector(cu_query::Selector),
}

impl ElementMatcher {
    pub fn id(id: ElementId) -> Self {
        ElementMatcher::Id(id)
    }

    pub fn predicate(
        description: impl Into<String>,
        test: impl Fn(&Element) -> bool + Send + Sync + 'static,
    ) -> Self {
        ElementMatcher::Predicate(description.into(), Arc::new(test))
    }

    /// Elements with exactly this accessibility role (e.g. `AXButton`) and title.
    pub fn role_title(role: impl Into<String>, title: impl Into<String>) -> Self {
        let (role, title) = (role.into(), title.into());
        let description = format!("{role} {title:?}");
        Self::predicate(description, move |e| e.role == role && e.title.as_deref() == Some(title.as_str()))
    }

    /// Elements whose [`label`](Element::label) (title, description or value) is exactly
    /// `label`.
    pub fn label(label: impl Into<String>) -> Self {
        let label = label.into();
        let description = format!("element labelled {label:?}");
        Self::predicate(description, move |e| e.label() == Some(label.as_str()))
    }

    /// Parse a cu-query selector, e.g. `window[title~="save"] button:enabled`.
    #[cfg(feature = "query")]
    pub fn selector(source: &str) -> Result<Self> {
        cu_query::Selector::parse(source)
            .map(ElementMatcher::Selector)
            .map_err(|e| Error::InvalidArgument(format!("selector {source:?}: {e}")))
    }
}

impl fmt::Debug for ElementMatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ElementMatcher::Id(id) => write!(f, "element {id}"),
            ElementMatcher::Predicate(description, _) => f.write_str(description),
            #[cfg(feature = "query")]
            ElementMatcher::Selector(selector) => write!(f, "selector `{selector}`"),
        }
    }
}

impl From<ElementId> for ElementMatcher {
    fn from(id: ElementId) -> Self {
        ElementMatcher::Id(id)
    }
}

/// What an element wait waits for.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ElementState {
    /// A matching element exists.
    Exists,
    /// No matching element exists.
    Gone,
    /// A matching element exists and is enabled.
    Enabled,
    /// A matching element exists and is disabled.
    Disabled,
    /// A matching element has keyboard focus.
    Focused,
    /// A matching element's value matches. An element without a value never matches.
    Value(TextMatch),
}

impl ElementState {
    fn holds(&self, element: &Element) -> bool {
        match self {
            ElementState::Exists => true,
            ElementState::Gone => false,
            ElementState::Enabled => element.enabled,
            ElementState::Disabled => !element.enabled,
            ElementState::Focused => element.focused,
            ElementState::Value(want) => element.value.as_deref().is_some_and(|v| want.matches(v)),
        }
    }
}

fn leaf(element: &Element) -> Element {
    Element { children: Vec::new(), ..element.clone() }
}

/// "Not there (yet)" as opposed to "cannot look".
fn absent(error: &Error) -> bool {
    matches!(error, Error::NotFound(_) | Error::StaleElement(_))
}

/// Waits on an element's existence or state. See [`Waiter::wait_for_element`].
#[derive(Debug, Clone)]
pub struct ElementProbe {
    pub matcher: ElementMatcher,
    pub state: ElementState,
    /// Which tree to search (ignored for [`ElementMatcher::Id`]). Defaults to the frontmost
    /// application's visible elements; narrow it with `max_depth` or a window target to make
    /// each poll cheaper.
    pub tree: TreeOptions,
}

impl ElementProbe {
    pub fn new(matcher: ElementMatcher, state: ElementState) -> Self {
        Self { matcher, state, tree: TreeOptions::default() }
    }

    pub fn in_tree(mut self, tree: TreeOptions) -> Self {
        self.tree = tree;
        self
    }

    /// `Some(Some(e))`: a matching element satisfies the state. `Some(None)`: matching
    /// elements exist but none satisfies it. `None`: no matching element.
    fn look(&self, backend: &Backend) -> Result<Option<Option<Element>>> {
        fn pick<'a>(
            state: &ElementState,
            candidates: impl Iterator<Item = &'a Element>,
        ) -> Option<Option<Element>> {
            let mut any = false;
            for element in candidates {
                if state.holds(element) {
                    return Some(Some(leaf(element)));
                }
                any = true;
            }
            any.then_some(None)
        }
        if let ElementMatcher::Id(id) = &self.matcher {
            return match backend.accessibility.element(id) {
                Ok(element) => Ok(pick(&self.state, std::iter::once(&element))),
                Err(e) if absent(&e) => Ok(None),
                Err(e) => Err(e),
            };
        }
        let tree = match backend.accessibility.tree(&self.tree) {
            Ok(tree) => tree,
            Err(e) if absent(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let found = match &self.matcher {
            ElementMatcher::Id(_) => unreachable!("handled above"),
            ElementMatcher::Predicate(_, test) => {
                pick(&self.state, tree.root.iter().map(|(e, _)| e).filter(|e| test(e)))
            }
            #[cfg(feature = "query")]
            ElementMatcher::Selector(selector) => {
                pick(&self.state, selector.select_all(&tree).into_iter().map(|m| m.element))
            }
        };
        dismantle(tree.root);
        Ok(found)
    }
}

/// Drop a tree without recursion: trees come from other applications and can be deeper than
/// `Element`'s derived (recursive) `Drop` survives — every poll of a wait drops one.
fn dismantle(root: Element) {
    let mut stack = vec![root];
    while let Some(mut e) = stack.pop() {
        stack.append(&mut e.children);
    }
}

impl Probe for ElementProbe {
    type Output = Option<Element>;

    fn check(&mut self, backend: &Backend) -> Result<Option<Option<Element>>> {
        let found = self.look(backend)?;
        Ok(match (&self.state, found) {
            (ElementState::Gone, None) => Some(None),
            (ElementState::Gone, Some(_)) => None,
            (_, Some(Some(element))) => Some(Some(element)),
            (_, _) => None,
        })
    }

    fn interest(&self) -> ChangeKinds {
        match self.state {
            ElementState::Focused => ChangeKinds::ACCESSIBILITY | ChangeKinds::FOCUS,
            _ => ChangeKinds::ACCESSIBILITY,
        }
    }

    fn describe(&self) -> String {
        let matcher = &self.matcher;
        match &self.state {
            ElementState::Exists => format!("{matcher:?} to appear"),
            ElementState::Gone => format!("{matcher:?} to disappear"),
            ElementState::Enabled => format!("{matcher:?} to be enabled"),
            ElementState::Disabled => format!("{matcher:?} to be disabled"),
            ElementState::Focused => format!("{matcher:?} to be focused"),
            ElementState::Value(want) => format!("{matcher:?} to have value {want:?}"),
        }
    }
}

/// Which window a wait is about. Every set field must match; the default matches any
/// on-screen window.
#[derive(Debug, Clone, Default)]
pub struct WindowMatch {
    pub id: Option<WindowId>,
    pub pid: Option<Pid>,
    /// Owning application's name, compared ignoring ASCII case.
    pub app: Option<String>,
    pub title: Option<TextMatch>,
    /// Also consider windows that are not on screen (minimised, on another Space).
    pub include_offscreen: bool,
}

impl WindowMatch {
    /// Any on-screen window.
    pub fn any() -> Self {
        Self::default()
    }

    pub fn id(id: WindowId) -> Self {
        Self { id: Some(id), ..Self::default() }
    }

    pub fn titled(title: TextMatch) -> Self {
        Self { title: Some(title), ..Self::default() }
    }

    pub fn of_app(app: impl Into<String>) -> Self {
        Self { app: Some(app.into()), ..Self::default() }
    }

    pub fn of_pid(pid: Pid) -> Self {
        Self { pid: Some(pid), ..Self::default() }
    }

    pub fn with_title(mut self, title: TextMatch) -> Self {
        self.title = Some(title);
        self
    }

    pub fn matches(&self, window: &WindowInfo) -> bool {
        (self.include_offscreen || window.on_screen)
            && self.id.is_none_or(|id| id == window.id)
            && self.pid.is_none_or(|pid| pid == window.pid)
            && self.app.as_deref().is_none_or(|app| app.eq_ignore_ascii_case(&window.app_name))
            && self.title.as_ref().is_none_or(|title| title.matches(&window.title))
    }
}

/// What a window wait waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WindowState {
    /// A matching window exists.
    Exists,
    /// No matching window exists.
    Gone,
    /// The frontmost normal-layer on-screen window matches.
    Frontmost,
}

/// Waits on the window list. See [`Waiter::wait_for_window`].
#[derive(Debug, Clone)]
pub struct WindowProbe {
    pub matcher: WindowMatch,
    pub state: WindowState,
}

impl Probe for WindowProbe {
    type Output = Option<WindowInfo>;

    fn check(&mut self, backend: &Backend) -> Result<Option<Option<WindowInfo>>> {
        let windows = backend.apps.windows()?;
        Ok(match self.state {
            WindowState::Exists => windows.into_iter().find(|w| self.matcher.matches(w)).map(Some),
            WindowState::Gone => (!windows.iter().any(|w| self.matcher.matches(w))).then_some(None),
            WindowState::Frontmost => windows
                .into_iter()
                .find(|w| w.layer == 0 && w.on_screen)
                .filter(|w| self.matcher.matches(w))
                .map(Some),
        })
    }

    fn interest(&self) -> ChangeKinds {
        match self.state {
            WindowState::Frontmost => ChangeKinds::WINDOWS | ChangeKinds::FRONTMOST_APP,
            _ => ChangeKinds::WINDOWS,
        }
    }

    fn describe(&self) -> String {
        let what = match self.state {
            WindowState::Exists => "to appear",
            WindowState::Gone => "to close",
            WindowState::Frontmost => "to be frontmost",
        };
        format!("window {:?} {what}", self.matcher)
    }
}

/// Which application a wait is about.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AppMatch {
    Pid(Pid),
    /// Bundle identifier, compared ignoring ASCII case.
    BundleId(String),
    /// Application name, compared ignoring ASCII case.
    Name(String),
    /// Whatever a user might type: matches the name or the bundle identifier.
    Named(String),
}

impl AppMatch {
    /// Match by name or bundle identifier.
    pub fn named(app: impl Into<String>) -> Self {
        AppMatch::Named(app.into())
    }

    pub fn matches(&self, app: &AppInfo) -> bool {
        let bundle = |id: &str| app.bundle_id.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(id));
        match self {
            AppMatch::Pid(pid) => app.pid == *pid,
            AppMatch::BundleId(id) => bundle(id),
            AppMatch::Name(name) => app.name.eq_ignore_ascii_case(name),
            AppMatch::Named(s) => app.name.eq_ignore_ascii_case(s) || bundle(s),
        }
    }
}

/// What an application wait waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AppState {
    /// The application is running.
    Running,
    /// The application is not running.
    Gone,
    /// The application is frontmost.
    Frontmost,
}

/// Waits on running applications. See [`Waiter::wait_for_app`].
#[derive(Debug, Clone)]
pub struct AppProbe {
    pub matcher: AppMatch,
    pub state: AppState,
}

impl Probe for AppProbe {
    type Output = Option<AppInfo>;

    fn check(&mut self, backend: &Backend) -> Result<Option<Option<AppInfo>>> {
        Ok(match self.state {
            // One cheap call rather than the whole application list.
            AppState::Frontmost => match backend.apps.frontmost_app() {
                Ok(app) => self.matcher.matches(&app).then_some(Some(app)),
                Err(e) if absent(&e) => None,
                Err(e) => return Err(e),
            },
            AppState::Running => {
                backend.apps.running_apps()?.into_iter().find(|a| self.matcher.matches(a)).map(Some)
            }
            AppState::Gone => {
                (!backend.apps.running_apps()?.iter().any(|a| self.matcher.matches(a))).then_some(None)
            }
        })
    }

    fn interest(&self) -> ChangeKinds {
        match self.state {
            AppState::Frontmost => ChangeKinds::FRONTMOST_APP,
            _ => ChangeKinds::APPS,
        }
    }

    fn describe(&self) -> String {
        let what = match self.state {
            AppState::Running => "to be running",
            AppState::Gone => "to quit",
            AppState::Frontmost => "to be frontmost",
        };
        format!("application {:?} {what}", self.matcher)
    }
}

fn capture_for(region: Option<Rect>) -> CaptureOptions {
    CaptureOptions::target(region.map_or(CaptureTarget::MainDisplay, CaptureTarget::Region))
}

/// Waits for text to be on screen, or to leave it. See [`Waiter::wait_for_text`].
///
/// Recognition is the expensive step, so each poll first compares the new capture with the
/// one last recognised and only runs OCR again when the screen actually changed.
pub struct TextProbe {
    pub text: TextMatch,
    /// Only look inside this rectangle (global points); it is also what gets captured.
    pub region: Option<Rect>,
    /// Ignore recognised text below this confidence (default 0).
    pub min_confidence: f32,
    present: bool,
    recognised: Option<Frame>,
    differ: SampledDiffer,
    /// How many times OCR ran; exposed for tests and tuning.
    pub recognitions: u32,
}

impl TextProbe {
    pub fn new(text: TextMatch, region: Option<Rect>) -> Self {
        Self {
            text,
            region,
            min_confidence: 0.0,
            present: true,
            recognised: None,
            differ: SampledDiffer::default(),
            recognitions: 0,
        }
    }

    /// Wait for the text to be absent instead.
    pub fn gone(mut self) -> Self {
        self.present = false;
        self
    }
}

impl Probe for TextProbe {
    /// The matching text run; when waiting for absence, `None`.
    type Output = Option<TextRegion>;

    fn check(&mut self, backend: &Backend) -> Result<Option<Option<TextRegion>>> {
        if backend.ocr.is_none() {
            return Err(Error::Unsupported("no text recognizer configured".into()));
        }
        let frame = backend.screen.capture(&capture_for(self.region))?;
        if let Some(seen) = &self.recognised {
            let scope = DiffScope { region: self.region, masks: &[] };
            if self.differ.diff(seen, &frame, &scope).is_empty() {
                return Ok(None);
            }
        }
        let regions = backend.recognize_text(&frame)?;
        self.recognitions += 1;
        self.recognised = Some(frame);
        let hit = regions.into_iter().find(|r| {
            r.confidence >= self.min_confidence
                && self.region.is_none_or(|region| region.intersects(&r.bounds))
                && self.text.matches(&r.text)
        });
        Ok(match (self.present, hit) {
            (true, Some(region)) => Some(Some(region)),
            (false, None) => Some(None),
            _ => None,
        })
    }

    fn interest(&self) -> ChangeKinds {
        ChangeKinds::SCREEN
    }

    fn describe(&self) -> String {
        let what = if self.present { "to appear on screen" } else { "to leave the screen" };
        format!("text {:?} {what}", self.text)
    }
}

/// Adapter so [`Waiter::wait_for_text`] yields the region directly.
struct Present(TextProbe);

impl Probe for Present {
    type Output = TextRegion;

    fn check(&mut self, backend: &Backend) -> Result<Option<TextRegion>> {
        Ok(self.0.check(backend)?.flatten())
    }

    fn interest(&self) -> ChangeKinds {
        self.0.interest()
    }

    fn describe(&self) -> String {
        self.0.describe()
    }
}

/// Waits for the screen to differ from a reference frame. See
/// [`Waiter::wait_for_screen_change`].
pub struct ScreenChangeProbe {
    /// Only this rectangle (global points) is captured and compared.
    pub region: Option<Rect>,
    /// Changes inside these rectangles do not count.
    pub masks: Vec<Rect>,
    /// A change must cover more than this many square points to count (default 0).
    pub min_area: f64,
    /// How frames are compared.
    pub differ: Box<dyn FrameDiffer>,
    reference: Option<Frame>,
}

impl ScreenChangeProbe {
    /// Compare against the screen as it is at the first check.
    pub fn new(region: Option<Rect>) -> Self {
        Self {
            region,
            masks: Vec::new(),
            min_area: 0.0,
            differ: Box::new(SampledDiffer::default()),
            reference: None,
        }
    }

    /// Compare against `reference`, a frame captured earlier with the same target (the whole
    /// main display, or `region` as a region capture). A change that has already happened by
    /// the first check satisfies the wait at once.
    pub fn since(reference: Frame, region: Option<Rect>) -> Self {
        Self { reference: Some(reference), ..Self::new(region) }
    }
}

impl Probe for ScreenChangeProbe {
    type Output = Vec<Rect>;

    fn check(&mut self, backend: &Backend) -> Result<Option<Vec<Rect>>> {
        let frame = backend.screen.capture(&capture_for(self.region))?;
        let Some(reference) = &self.reference else {
            self.reference = Some(frame);
            return Ok(None);
        };
        let scope = DiffScope { region: self.region, masks: &self.masks };
        let delta = self.differ.diff(reference, &frame, &scope);
        Ok((!delta.is_empty() && delta.area() > self.min_area).then_some(delta.rects))
    }

    fn interest(&self) -> ChangeKinds {
        ChangeKinds::SCREEN
    }

    fn describe(&self) -> String {
        match self.region {
            Some(r) => format!("screen region {r:?} to change"),
            None => "screen to change".into(),
        }
    }
}

/// What identifies "the same focused element" across two reads.
#[derive(Debug, Clone, PartialEq)]
struct FocusKey {
    id: Option<ElementId>,
    role: String,
    frame: Option<Rect>,
}

fn focus_key(element: &Element) -> FocusKey {
    match &element.id {
        // A handle is authoritative when the backend provides one.
        Some(id) => FocusKey { id: Some(id.clone()), role: String::new(), frame: None },
        None => FocusKey { id: None, role: element.role.clone(), frame: element.frame },
    }
}

fn read_focus(backend: &Backend) -> Result<Option<Element>> {
    match backend.accessibility.focused_element() {
        Ok(element) => Ok(Some(element)),
        Err(e) if absent(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Waits for keyboard focus to move. See [`Waiter::wait_for_focus_change`].
#[derive(Debug, Clone, Default)]
pub struct FocusChangeProbe {
    reference: Option<Option<FocusKey>>,
}

impl FocusChangeProbe {
    /// Compare against whatever is focused at the first check.
    pub fn new() -> Self {
        Self::default()
    }

    /// Compare against a focus read earlier — typically
    /// `backend.accessibility.focused_element().ok()` taken before an action — so a focus
    /// change that has already happened by the first check satisfies the wait at once.
    pub fn since(focused: Option<&Element>) -> Self {
        Self { reference: Some(focused.map(focus_key)) }
    }
}

impl Probe for FocusChangeProbe {
    type Output = Option<Element>;

    fn check(&mut self, backend: &Backend) -> Result<Option<Option<Element>>> {
        let now = read_focus(backend)?;
        let key = now.as_ref().map(focus_key);
        match &self.reference {
            None => {
                self.reference = Some(key);
                Ok(None)
            }
            Some(reference) => Ok((*reference != key).then_some(now)),
        }
    }

    fn interest(&self) -> ChangeKinds {
        ChangeKinds::FOCUS
    }

    fn describe(&self) -> String {
        "keyboard focus to move".into()
    }
}
