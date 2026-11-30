//! [`WindowScope`]: non-disruptive input for one window.
//!
//! Everything a scope does is aimed at a single window and is meant to leave the person at the
//! machine alone: their cursor stays where it is, their frontmost application stays
//! frontmost. Element targets are acted on through accessibility; whatever has no element
//! behind it is delivered as events addressed to the window's process, and refused when it
//! could land anywhere else.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cu_core::{
    Action, Backend, CaptureOptions, CaptureTarget, Error, InputDriver, Key, KeyChord, Modifiers,
    MouseButton, Point, Rect, Result, Tree, TreeOptions, TreeTarget, WindowId, WindowInfo,
};
use cu_observe::{Observation, ObserveOptions};
use cu_query::Selector;

use crate::computer::{located_element, lock, search_text, Computer, Mode};
use crate::screenshot::Screenshot;
use crate::settle::{SettleOptions, Settled};
use crate::step::{ObserveMode, StepPlan, StepResult, Turns, Watching};
use crate::target::{Found, IntoChord, Located, Target, TextHit};

/// Which window a [`WindowScope`] is for.
///
/// ```
/// use computer_use::{Computer, WindowId, WindowRef};
/// let computer = Computer::mock();
/// let by_id = computer.for_window(WindowId(1))?;
/// let by_title = computer.for_window("Mock Window")?;
/// assert_eq!(by_id.window().id, by_title.window().id);
/// let listed = computer.windows()?.remove(0);
/// assert!(computer.for_window(WindowRef::from(&listed)).is_ok());
/// # Ok::<(), computer_use::core::Error>(())
/// ```
#[derive(Debug, Clone, PartialEq)]
pub enum WindowRef {
    /// A window id, as listed by [`Computer::windows`]. The window may be covered or
    /// off-screen; it must exist.
    Id(WindowId),
    /// The frontmost on-screen window whose title or app name contains this text.
    Title(String),
    /// A window from a listing. It is looked up again by its id.
    Info(WindowInfo),
}

impl From<WindowId> for WindowRef {
    fn from(id: WindowId) -> Self {
        WindowRef::Id(id)
    }
}

impl From<&str> for WindowRef {
    fn from(title: &str) -> Self {
        WindowRef::Title(title.to_string())
    }
}

impl From<String> for WindowRef {
    fn from(title: String) -> Self {
        WindowRef::Title(title)
    }
}

impl From<WindowInfo> for WindowRef {
    fn from(info: WindowInfo) -> Self {
        WindowRef::Info(info)
    }
}

impl From<&WindowInfo> for WindowRef {
    fn from(info: &WindowInfo) -> Self {
        WindowRef::Info(info.clone())
    }
}

/// How a [`WindowScope`] delivered an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Delivery {
    /// An accessibility action on the element (`AXPress`, set-value, focus): no events at
    /// all, and it works on covered windows.
    Accessibility,
    /// Mouse or keyboard events addressed to the window's process.
    WindowEvents,
}

/// Refuses located events outside the window, then hands them to the driver that delivers to
/// the window's process.
struct ScopedInput {
    inner: Arc<dyn InputDriver>,
    window: WindowId,
    bounds: Mutex<Rect>,
}

impl ScopedInput {
    /// Refuse rather than misdeliver: a point outside the window would land in whatever the
    /// application has there, or nowhere.
    fn admit(&self, at: Point, what: &str) -> Result<()> {
        let bounds = *lock(&self.bounds);
        if bounds.is_empty() {
            return Err(Error::Blocked(format!(
                "{what} refused: window {} has no frame on screen (minimised or hidden)",
                self.window.0
            )));
        }
        if !bounds.contains(at) {
            return Err(Error::Blocked(format!(
                "{what} at ({}, {}) refused: it is outside window {} ({}, {}, {}x{})",
                at.x, at.y, self.window.0, bounds.x, bounds.y, bounds.width, bounds.height
            )));
        }
        Ok(())
    }
}

impl InputDriver for ScopedInput {
    fn cursor_position(&self) -> Result<Point> {
        self.inner.cursor_position()
    }

    fn mouse_move(&self, to: Point) -> Result<()> {
        self.admit(to, "pointer move")?;
        self.inner.mouse_move(to)
    }

    fn mouse_down(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        self.admit(at, "press")?;
        self.inner.mouse_down(at, button, count, modifiers)
    }

    /// Never refused: a button that went down must come up.
    fn mouse_up(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        self.inner.mouse_up(at, button, count, modifiers)
    }

    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()> {
        self.admit(to, "drag")?;
        self.inner.mouse_drag_to(to, button)
    }

    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        if let Some(at) = at {
            self.admit(at, "scroll")?;
        }
        self.inner.scroll(at, dx, dy)
    }

    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.inner.key_down(key, modifiers)
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.inner.key_up(key, modifiers)
    }

    fn type_text(&self, text: &str) -> Result<()> {
        self.inner.type_text(text)
    }

    fn release_all(&self) -> Result<()> {
        self.inner.release_all()
    }

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        self.admit(at, "click")?;
        self.inner.click(at, button, count, modifiers)
    }

    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        self.inner.key_chord(chord)
    }

    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        // All of it or none of it: a drag must not stop half way at the window's edge.
        path.iter().try_for_each(|&p| self.admit(p, "drag"))?;
        self.inner.drag(path, button, duration)
    }
}

struct Shared {
    window: Mutex<WindowInfo>,
    /// The bounds check, when this kind of backend can deliver events to a window at all.
    input: Option<Arc<ScopedInput>>,
    /// The scope's own stack for events: the window driver under the computer's policy.
    backend: Option<Backend>,
    /// The real driver, re-aimed when the window moves.
    #[cfg(any(target_os = "macos", windows))]
    system_input: Option<Arc<cu_input::SystemInput>>,
    /// Kept so its held-input release runs when the scope goes away.
    #[cfg(feature = "safety")]
    _guard: Option<cu_safety::GuardedBackend>,
    turns: Mutex<Turns>,
}

/// One window, driven without disturbing the person using the machine. Made by
/// [`Computer::for_window`]; cheap to clone, and clones share the window and the step memory.
///
/// # What a scope does
///
/// * **Elements first.** A target that resolves to an element is acted on through
///   accessibility — `AXPress` for clicks, set-value for text — which posts no events, moves
///   nothing and works on windows that are covered. This is the reliable background route.
/// * **Then events for the window's process.** Points, on-screen text, typing and key chords
///   are delivered to the process that owns the window (`CGEventPostToPid` with the window
///   stamped on mouse events; posted window messages on Windows). The user's cursor does not
///   move and the application is not activated; the scope keeps a virtual cursor of its own ([`cursor`](Self::cursor)).
/// * **Or nothing.** The window is looked up again before every event. If it is gone, or the
///   point lies outside its frame, or it has no frame (minimised, hidden), the action fails
///   with [`Error::NotFound`] or [`Error::Blocked`] rather than landing somewhere else.
///   Releases are never refused, so nothing sticks.
///
/// Selectors, trees, screenshots, settles and steps are all scoped to the window too: the
/// tree is the window's, the screenshot is the window's own contents (covered or not), and a
/// step's marks number that window's elements.
///
/// # What is verified, and what is not
///
/// Verified, by tests that never touch a real application: which route is chosen, the
/// refusal rules, that the computer's safety policy and kill switch apply to both routes, and
/// (in `cu-input`) how each event is addressed and stamped.
///
/// **Not verified: that real applications act on the events.** No automated test in this
/// project posts an event. Per-process delivery is known to be application-dependent: some
/// applications ignore per-process mouse events entirely or act only on their key window,
/// some activate themselves when clicked, keyboard events go to the application's key window
/// (which may not be this one), and Chromium and Mac Catalyst applications reportedly need
/// the private SkyLight route (`cu-input`'s `skylight` feature, off by default and not
/// enabled here).
///
/// On Windows the element route is UI Automation (Invoke, Value, Toggle, ... patterns) and the
/// event route posts window messages (`PostMessage`: `WM_LBUTTONDOWN`, `WM_MOUSEWHEEL`,
/// `WM_KEYDOWN`, `WM_CHAR`) to the window under the point or the window's focused control.
/// Posted modifiers do not change the target's keyboard state, so chords such as `ctrl+s`
/// usually do nothing in the background there; typed text arrives as characters and works.
/// Apps that read raw input or poll the key state ignore posted messages, and elevated windows
/// refuse them (UIPI, [`Error::PermissionDenied`]). Treat [`Delivery::WindowEvents`] as best effort, check the result (a
/// [`step`](Self::step) says whether the window changed), and prefer element targets.
///
/// # Limits of this handle
///
/// * Event delivery needs the in-process system backend. Over a mock the same routing and
///   refusals run against the mock's input (there is no cursor to preserve); through a daemon
///   or a custom backend only the accessibility route exists and event actions fail with
///   [`Error::Unsupported`].
/// * The safety policy guards both routes, with the same kill switch, but the event route has
///   its own rate-limit counters, and the policy judges a point by what is frontmost there —
///   which, for a covered window, is another window.
/// * [Auto-settle](crate::ComputerBuilder::auto_settle) does not apply to a scope; use
///   [`settle`](Self::settle) or [`step`](Self::step).
/// * In a recording, accessibility actions are recorded as calls; event actions appear as
///   notes naming the kind of action and the window, not as replayable calls.
#[derive(Clone)]
pub struct WindowScope {
    computer: Computer,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for WindowScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let window = self.window();
        f.debug_struct("WindowScope")
            .field("window", &window.id)
            .field("pid", &window.pid)
            .field("events", &self.delivers_events())
            .finish_non_exhaustive()
    }
}

impl Computer {
    /// A handle that drives one window without disturbing the user: input goes to that window
    /// alone, the cursor is not moved and the application is not brought forward. Opt-in, and
    /// separate from this computer's ordinary input, which keeps working as before.
    ///
    /// ```
    /// use computer_use::{Computer, Delivery, ObserveMode};
    ///
    /// let computer = Computer::mock();
    /// let window = computer.for_window("Mock Window")?;
    /// // An element is pressed through accessibility: no events, no cursor.
    /// assert_eq!(window.click(r#"button[title="OK"]"#)?, Delivery::Accessibility);
    /// // A point has no element behind it: events for the window's process.
    /// assert_eq!(window.click((340.0, 415.0))?, Delivery::WindowEvents);
    /// // A point outside the window is refused, not delivered somewhere else.
    /// assert!(window.click((5.0, 5.0)).is_err());
    /// let seen = window.step(&[], ObserveMode::Diff)?;
    /// # let _ = seen;
    /// # Ok::<(), computer_use::core::Error>(())
    /// ```
    ///
    /// Fails with [`Error::NotFound`] when the window cannot be resolved — a scope is never
    /// created for "probably that window". See [`WindowScope`] for the delivery rules and,
    /// plainly, for what about background delivery is unverified.
    pub fn for_window(&self, window: impl Into<WindowRef>) -> Result<WindowScope> {
        let info = self.resolve_window(window.into())?;
        let inner = &self.inner;

        #[cfg(any(target_os = "macos", windows))]
        let mut system_input = None;
        let driver: Option<Arc<dyn InputDriver>> = match inner.mode {
            #[cfg(any(target_os = "macos", windows))]
            Mode::System => {
                let target = cu_input::WindowTarget::from_info(&info);
                let driver = Arc::new(cu_input::SystemInput::for_window(target, inner.background_input)?);
                system_input = Some(driver.clone());
                Some(driver)
            }
            #[cfg(not(any(target_os = "macos", windows)))]
            Mode::System => None,
            Mode::Mock => Some(inner.base.input.clone()),
            Mode::Daemon | Mode::Custom => None,
        };
        let input = driver
            .map(|inner| Arc::new(ScopedInput { inner, window: info.id, bounds: Mutex::new(info.bounds) }));
        // Reassigned when a guard is compiled in and present.
        #[allow(unused_mut)]
        let mut backend = input.clone().map(|input| Backend { input, ..inner.base.clone() });

        // The same policy, kill switch, confirmer and audit log as the computer's own guard.
        #[cfg(feature = "safety")]
        let guard = match (&inner.guard, backend.take()) {
            (Some(outer), Some(unguarded)) => {
                let accessibility = unguarded.accessibility.clone();
                let mut builder = cu_safety::GuardedBackend::builder(unguarded, outer.policy().clone())
                    .abort_handle(outer.abort_handle())
                    .dry_run(outer.is_dry_run())
                    .element_owner(move |id: &cu_core::ElementId| {
                        accessibility.element_pid(id).ok().flatten()
                    });
                if let Some(log) = outer.audit_log() {
                    builder = builder.audit_log(log.clone());
                }
                if let Some(confirmer) = &inner.confirmer {
                    builder = builder.confirmer(SharedConfirmer(confirmer.clone()));
                }
                let guard = builder.build()?;
                backend = Some(guard.backend());
                Some(guard)
            }
            (_, unguarded) => {
                backend = unguarded;
                None
            }
        };

        let observe = ObserveOptions {
            tree: TreeOptions { target: TreeTarget::Window(info.id), ..inner.tree },
            capture: CaptureOptions { target: CaptureTarget::Window(info.id), ..inner.capture_options },
            ..inner.observe.clone()
        };
        Ok(WindowScope {
            computer: self.clone(),
            shared: Arc::new(Shared {
                window: Mutex::new(info),
                input,
                backend,
                #[cfg(any(target_os = "macos", windows))]
                system_input,
                #[cfg(feature = "safety")]
                _guard: guard,
                turns: Mutex::new(Turns::new(observe)),
            }),
        })
    }

    /// Find the window a reference names, in the backend's own listing (below any guard or
    /// recording: this is bookkeeping, not something the agent asked to see).
    fn resolve_window(&self, window: WindowRef) -> Result<WindowInfo> {
        let by_id = |id: WindowId| -> Result<WindowInfo> {
            self.inner.base.apps.windows()?.into_iter().find(|w| w.id == id).ok_or_else(|| {
                Error::NotFound(format!("window {} is not in the window list (it may have closed)", id.0))
            })
        };
        match window {
            WindowRef::Id(id) => by_id(id),
            WindowRef::Info(info) => by_id(info.id),
            WindowRef::Title(title) => self.window(&title),
        }
    }
}

#[cfg(feature = "safety")]
struct SharedConfirmer(Arc<dyn cu_safety::Confirmer>);

#[cfg(feature = "safety")]
impl cu_safety::Confirmer for SharedConfirmer {
    fn confirm(&self, request: &cu_safety::ConfirmRequest<'_>) -> bool {
        self.0.confirm(request)
    }
}

/// An error that must not be answered by trying another route.
fn final_refusal(error: &Error) -> bool {
    matches!(error, Error::Blocked(_) | Error::Cancelled(_) | Error::PermissionDenied(_))
}

impl WindowScope {
    /// The window, as of the last time it was looked up.
    pub fn window(&self) -> WindowInfo {
        lock(&self.shared.window).clone()
    }

    /// The computer this scope belongs to.
    pub fn computer(&self) -> &Computer {
        &self.computer
    }

    /// Whether this scope can deliver mouse and keyboard events to the window (the system
    /// backend, or a mock). Without it only element targets work.
    pub fn delivers_events(&self) -> bool {
        self.shared.backend.is_some()
    }

    /// Look the window up again: it may have moved, been resized, or closed. Done before
    /// every event action; call it yourself before reading [`window`](Self::window) for
    /// coordinates. [`Error::NotFound`] once the window is gone.
    pub fn refresh(&self) -> Result<WindowInfo> {
        let id = lock(&self.shared.window).id;
        let fresh =
            self.computer.inner.base.apps.windows()?.into_iter().find(|w| w.id == id).ok_or_else(|| {
                Error::NotFound(format!(
                    "window {} is gone; its input is refused rather than delivered elsewhere",
                    id.0
                ))
            })?;
        let mut window = lock(&self.shared.window);
        let moved = window.bounds != fresh.bounds || window.pid != fresh.pid;
        *window = fresh.clone();
        drop(window);
        if moved {
            if let Some(input) = &self.shared.input {
                *lock(&input.bounds) = fresh.bounds;
            }
            // Releases whatever is held before aiming at the new frame.
            #[cfg(any(target_os = "macos", windows))]
            if let Some(driver) = &self.shared.system_input {
                driver.retarget(Some(cu_input::WindowTarget::from_info(&fresh)))?;
            }
        }
        Ok(fresh)
    }

    // ------------------------------------------------------------------ looking

    /// The window's accessibility tree.
    pub fn tree(&self) -> Result<Tree> {
        self.computer.tree_of(TreeTarget::Window(self.window().id))
    }

    /// The only element in the window matching a selector.
    pub fn find(&self, selector: &str) -> Result<Found> {
        let selector = Selector::parse(selector)?;
        let tree = self.tree()?;
        let m = selector.select_one(&tree)?;
        Ok(Found::new(m.element, m.path, tree.pid))
    }

    /// The window's own contents, encoded with the computer's encode options. Works while
    /// the window is covered.
    pub fn screenshot(&self) -> Result<Screenshot> {
        self.computer.screenshot_window(self.window().id)
    }

    /// The best match for `query` among the text in the window, by OCR on the window's own
    /// contents.
    pub fn find_text(&self, query: &str) -> Result<Option<TextHit>> {
        let id = self.window().id;
        let options = CaptureOptions { target: CaptureTarget::Window(id), ..self.computer.fresh_capture() };
        let frame = self.computer.capture(&options)?;
        let regions = self.computer.backend().recognize_text(&frame)?;
        Ok(search_text(&regions, query).into_iter().next())
    }

    /// The observation of the scope's most recent [`step`](Self::step), whose marks
    /// [`Target::Mark`] refers to here.
    pub fn last_observation(&self) -> Option<Arc<Observation>> {
        lock(&self.shared.turns).latest()
    }

    /// Resolve a target inside the window. Selectors run against the window's tree, marks
    /// refer to the scope's last step, and text is searched in the window's own contents.
    pub fn locate(&self, target: impl Into<Target>) -> Result<Located> {
        match target.into() {
            Target::Selector(selector) => Ok(located_element(&self.find(&selector)?.element, None)),
            Target::Mark(index) => {
                let seen = self.last_observation().ok_or_else(|| {
                    Error::InvalidArgument(format!(
                        "mark {index} refers to this window's last step, but step() has not been called yet"
                    ))
                })?;
                let mark = seen.mark(index).ok_or_else(|| {
                    Error::NotFound(format!("mark {index} is not in this window's last step; step() again"))
                })?;
                Ok(Located {
                    point: mark.point,
                    frame: mark.frame,
                    element: mark.id.clone(),
                    pressable: mark.pressable,
                    description: format!("mark {index} ({})", mark.describe()),
                })
            }
            Target::Text(query) => {
                let hit = self.find_text(&query)?.ok_or_else(|| {
                    Error::NotFound(format!("the text {query:?} is not in window {}", self.window().id.0))
                })?;
                Ok(Located {
                    point: Some(hit.point),
                    frame: Some(hit.bounds),
                    element: None,
                    pressable: false,
                    description: format!("text {:?}", hit.text),
                })
            }
            other => self.computer.locate(other),
        }
    }

    // ------------------------------------------------------------------- acting

    /// Click a target in the window, the least disruptive way that can work: `AXPress` when
    /// the target is an element that supports it, otherwise a click delivered to the window's
    /// process at the target's point. Returns which it was.
    ///
    /// If the press is refused by the application (not by the policy or the kill switch) and
    /// the element has a position, the click falls back to events.
    pub fn click(&self, target: impl Into<Target>) -> Result<Delivery> {
        let located = self.locate(target)?;
        if let (Some(element), true) = (&located.element, located.pressable) {
            match self.element_action(&Action::Press { element: element.clone(), action: None }) {
                Ok(()) => return Ok(Delivery::Accessibility),
                Err(e) if final_refusal(&e) || located.point.is_none() || !self.delivers_events() => {
                    return Err(e)
                }
                Err(_) => {}
            }
        }
        let at = located.require_point()?;
        self.events(&Action::click(at))?;
        Ok(Delivery::WindowEvents)
    }

    /// Perform `AXPress` (or another named accessibility action) on an element in the window.
    /// Never falls back to events.
    pub fn press(&self, target: impl Into<Target>, action: Option<&str>) -> Result<()> {
        let element = self.locate(target)?.require_element()?.clone();
        self.element_action(&Action::Press { element, action: action.map(str::to_string) })
    }

    /// Set an element's value through accessibility. Never falls back to events.
    pub fn set_value(&self, target: impl Into<Target>, value: &str) -> Result<()> {
        let element = self.locate(target)?.require_element()?.clone();
        self.element_action(&Action::SetValue { element, value: value.to_string() })
    }

    /// Put text into a target: by setting the element's value when the target is an element
    /// that accepts it, otherwise by focusing it (through accessibility if it is an element,
    /// with a click if not) and typing into the window's process.
    pub fn type_into(&self, target: impl Into<Target>, text: &str) -> Result<Delivery> {
        let located = self.locate(target)?;
        match &located.element {
            Some(element) => {
                let set = Action::SetValue { element: element.clone(), value: text.to_string() };
                match self.element_action(&set) {
                    Ok(()) => return Ok(Delivery::Accessibility),
                    Err(e) if final_refusal(&e) || !self.delivers_events() => return Err(e),
                    Err(_) => {}
                }
                // Not settable: give it the keyboard, then type.
                self.element_action(&Action::Focus { element: element.clone() })?;
            }
            None => self.events(&Action::click(located.require_point()?))?,
        }
        self.events(&Action::TypeText { text: text.to_string() })?;
        Ok(Delivery::WindowEvents)
    }

    /// Type text into the window's process. It goes to whatever has keyboard focus in the
    /// application's key window — which is this window only if it is the key one; use
    /// [`type_into`](Self::type_into) to aim at an element.
    pub fn type_text(&self, text: &str) -> Result<()> {
        self.events(&Action::TypeText { text: text.to_string() })
    }

    /// Press and release a key or chord in the window's process.
    pub fn key(&self, chord: impl IntoChord) -> Result<()> {
        self.events(&Action::Key { chord: chord.into_chord()? })
    }

    /// Scroll with the (virtual) pointer over a target in the window.
    pub fn scroll(&self, target: impl Into<Target>, dx: f64, dy: f64) -> Result<()> {
        let at = self.locate(target)?.require_point()?;
        self.events(&Action::Scroll { at: Some(at), dx, dy })
    }

    /// Run any [`Action`] in the window: element actions through accessibility, everything
    /// else as events for the window's process.
    pub fn perform(&self, action: &Action) -> Result<Delivery> {
        match action {
            Action::Press { .. } | Action::SetValue { .. } | Action::Focus { .. } => {
                self.element_action(action)?;
                Ok(Delivery::Accessibility)
            }
            other => {
                self.events(other)?;
                Ok(Delivery::WindowEvents)
            }
        }
    }

    /// Where the scope's last pointer event went. The user's real cursor is elsewhere, and
    /// stays there.
    pub fn cursor(&self) -> Result<Point> {
        self.event_backend()?.input.cursor_position()
    }

    /// Release every key and button this scope is holding in the window's process.
    pub fn release_all(&self) -> Result<()> {
        match &self.shared.backend {
            Some(backend) => backend.input.release_all(),
            None => Ok(()),
        }
    }

    /// An accessibility action, through the computer's own stack: its guard and its
    /// recording see it like any other.
    fn element_action(&self, action: &Action) -> Result<()> {
        self.computer.inner.backend.perform(action)
    }

    fn event_backend(&self) -> Result<&Backend> {
        self.shared.backend.as_ref().ok_or_else(|| {
            Error::Unsupported(
                "window-targeted events need the in-process system backend; through a daemon or a custom \
                 backend a window scope can only act on elements (accessibility)"
                    .into(),
            )
        })
    }

    /// Deliver a pointer or keyboard action to the window's process — after making sure the
    /// window is still there.
    fn events(&self, action: &Action) -> Result<()> {
        let backend = self.event_backend()?;
        let window = self.refresh()?;
        backend.perform(action)?;
        // The trajectory shows that it happened, not what was typed.
        #[cfg(feature = "record")]
        self.computer.note(&format!(
            "for_window: {} delivered to window {} of pid {} in the background",
            action.kind(),
            window.id.0,
            window.pid
        ));
        let _ = window;
        Ok(())
    }

    // ------------------------------------------------------------------ waiting

    /// Wait for the window's own contents to stop changing, with the computer's settle
    /// options. The window is watched through its own capture, so this works while it is
    /// covered; that capture is polled (with back-off), not event-driven.
    pub fn settle(&self) -> Result<Settled> {
        self.settle_with(&self.computer.inner.settle)
    }

    /// [`settle`](Self::settle) with explicit options.
    pub fn settle_with(&self, options: &SettleOptions) -> Result<Settled> {
        self.computer.settle_from(None, options, false, Watching::Window(self.window().id))
    }

    /// One agent step in this window: perform `actions` the way [`perform`](Self::perform)
    /// does, wait for the window to settle, and observe it. As [`Computer::step`], except
    /// that the tree, the marks and the screenshot are the window's, the scope keeps its own
    /// step memory, and the computer's "last observation" is left alone — pass the marks back
    /// through this scope ([`Target::Mark`]).
    pub fn step(&self, actions: &[Action], mode: ObserveMode) -> Result<StepResult> {
        self.step_with(actions, mode, &self.computer.inner.settle)
    }

    /// [`step`](Self::step) with explicit settle options.
    pub fn step_with(
        &self,
        actions: &[Action],
        mode: ObserveMode,
        settle: &SettleOptions,
    ) -> Result<StepResult> {
        let perform = |action: &Action| self.perform(action).map(|_| ());
        self.computer.run_step(StepPlan {
            actions,
            mode,
            settle,
            watching: Watching::Window(self.window().id),
            turns: &self.shared.turns,
            perform: &perform,
            remember: false,
        })
    }
}
