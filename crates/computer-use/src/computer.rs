//! [`Computer`]: the whole toolkit behind one handle.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cu_core::mock::MockComputer;
use cu_core::{
    Action, AppInfo, Backend, CaptureOptions, CaptureTarget, DisplayInfo, Element, ElementId, Error, Frame,
    Key, Modifiers, MouseButton, Permission, Pid, Point, Rect, Result, TextRegion, Tree, TreeOptions,
    TreeTarget, WindowId, WindowInfo,
};
use cu_image::EncodeOptions;
use cu_observe::{Observation, ObserveOptions};
use cu_query::Selector;

use crate::builder::ComputerBuilder;
use crate::events::{EventStatus, Events};
use crate::permissions::{PermissionScope, PermissionState, Permissions};
use crate::screenshot::Screenshot;
use crate::settle::{SettleOptions, Settled};
use crate::step::Watching;
use crate::system::System;
use crate::target::{AppRef, Found, IntoChord, Located, Target, TextHit};

/// Where a [`Computer`]'s backend lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// In-process operating-system backends (macOS, Windows, or Linux).
    System,
    /// An in-memory [`MockComputer`].
    Mock,
    /// A daemon reached over a local socket.
    Daemon,
    /// A caller-supplied [`Backend`].
    Custom,
}

pub(crate) struct Inner {
    pub(crate) backend: Backend,
    pub(crate) mode: Mode,
    pub(crate) system: Option<System>,
    pub(crate) mock: Option<MockComputer>,
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    pub(crate) client: Option<Arc<cu_daemon::Client>>,
    #[cfg(feature = "safety")]
    pub(crate) guard: Option<cu_safety::GuardedBackend>,
    #[cfg(feature = "record")]
    pub(crate) recorder: Mutex<Option<cu_record::Recorder>>,
    #[cfg(feature = "wait")]
    pub(crate) waiter: cu_wait::Waiter,
    /// Mirrors the kill switch for waits; see [`Computer::sync_events`].
    #[cfg(all(feature = "wait", feature = "safety"))]
    pub(crate) abort_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The backend below the safety guard and the recording.
    pub(crate) base: Backend,
    pub(crate) events: Arc<Events>,
    pub(crate) turns: Mutex<crate::step::Turns>,
    /// Input configuration for window-targeted delivery ([`Computer::for_window`]).
    #[cfg(not(target_os = "linux"))]
    pub(crate) background_input: cu_input::InputConfig,
    #[cfg(feature = "safety")]
    pub(crate) confirmer: Option<Arc<dyn cu_safety::Confirmer>>,
    #[cfg(feature = "kill-switch")]
    pub(crate) watcher: Mutex<Option<cu_safety::KillSwitchWatcher>>,
    #[cfg(all(feature = "ocr", not(target_os = "linux")))]
    pub(crate) text_tracker: std::sync::OnceLock<Option<cu_ocr::TextTracker>>,
    pub(crate) encoder: Mutex<cu_image::Encoder>,
    pub(crate) capture_options: CaptureOptions,
    pub(crate) encode: EncodeOptions,
    pub(crate) tree: TreeOptions,
    pub(crate) observe: ObserveOptions,
    pub(crate) settle: SettleOptions,
    pub(crate) auto_settle: bool,
    /// A fixed poll interval the caller asked for; `None` polls adaptively.
    pub(crate) poll_interval: Option<Duration>,
    /// How often an event-driven wait looks anyway, in case a notification was lost.
    #[cfg(feature = "wait")]
    pub(crate) event_fallback: Duration,
    pub(crate) drag_duration: Duration,
    pub(crate) last_observation: Mutex<Option<Arc<Observation>>>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A computer you can see and control: screenshots, input, the accessibility tree, apps and
/// windows, OCR, observations with numbered marks, selectors and waiting — one handle over
/// every crate in the toolkit.
///
/// ```
/// use computer_use::Computer;
///
/// // `Computer::new()` drives the real machine; the mock runs anywhere and touches nothing.
/// let computer = Computer::mock();
/// let shot = computer.screenshot()?;                    // frame + PNG bytes
/// println!("{}x{} {}", shot.width(), shot.height(), shot.mime());
///
/// let seen = computer.observe();                        // compact, numbered UI summary
/// println!("{}", computer.describe());
/// computer.click_mark(2)?;                              // "[2] button "OK""
///
/// computer.click(r#"textfield[description="Name"]"#)?;  // a selector
/// computer.type_text("Ada Lovelace")?;
/// computer.key("cmd+a")?;
/// # let _ = seen;
/// # Ok::<(), computer_use::core::Error>(())
/// ```
///
/// Cloning is cheap and clones share everything, including the last observation. All methods
/// take `&self` and may be called from any thread.
///
/// Coordinates are global logical points: origin at the top-left of the main display, `y`
/// down. Pixels only appear inside frames and encoded screenshots; use
/// [`Screenshot::to_point`] to go from one to the other.
#[derive(Clone)]
pub struct Computer {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Computer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Computer")
            .field("mode", &self.inner.mode)
            .field("guarded", &self.is_guarded())
            .field("recording", &self.is_recording())
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------- construction

impl Computer {
    pub(crate) fn from_inner(inner: Inner) -> Self {
        Self { inner: Arc::new(inner) }
    }

    /// The real machine with default configuration. On macOS and Windows, nothing is captured,
    /// no other app is contacted and no permission dialog appears until a method needs the OS.
    /// On Linux, connects to the local X11 helper during construction. Returns
    /// [`Error::Unsupported`] on operating systems other than macOS, Windows, and Linux, or
    /// when the Linux process has no supported X11 desktop session.
    ///
    /// ```no_run
    /// let computer = computer_use::Computer::new()?;
    /// if let Some(help) = computer.permissions().help() {
    ///     eprintln!("{help}");
    /// }
    /// # Ok::<(), computer_use::core::Error>(())
    /// ```
    pub fn new() -> Result<Self> {
        ComputerBuilder::new().build()
    }

    /// Configure the source (real machine, mock, daemon, custom backend), a safety policy,
    /// recording, and the facade's defaults.
    pub fn builder() -> ComputerBuilder {
        ComputerBuilder::new()
    }

    /// A computer backed by a fresh in-memory [`MockComputer`]: one display, one window with a
    /// text field and an OK button. For tests, examples and developing without permissions.
    pub fn mock() -> Self {
        ComputerBuilder::new().mock().build().expect("building over the mock cannot fail")
    }

    /// Wrap any [`Backend`] with default facade settings.
    pub fn from_backend(backend: Backend) -> Self {
        ComputerBuilder::new().backend(backend).build().expect("wrapping a backend cannot fail")
    }

    /// Connect to an OSWorld guest's HTTP control server.
    ///
    /// Requires the `remote` feature. Use [`connect_vnc`](Self::connect_vnc) to route screen
    /// capture and input through the guest's VNC server as well.
    #[cfg(feature = "remote")]
    pub fn connect_osworld(url: &str) -> Result<Self> {
        Ok(Self::from_backend(cu_osworld::connect(url)?))
    }

    /// Connect to an OSWorld guest, using VNC for screen capture and input.
    ///
    /// `url` is the guest's HTTP control server and `addr` is its VNC `host:port`. Requires
    /// the `remote` feature. VNC keeps a local framebuffer current and sends input directly
    /// over the socket, avoiding per-action HTTP round trips.
    #[cfg(feature = "remote")]
    pub fn connect_vnc(url: &str, addr: &str) -> Result<Self> {
        let (backend, _vnc) = cu_osworld::connect_vnc(url, addr)?;
        Ok(Self::from_backend(backend))
    }

    /// Connect to the daemon at its default socket. See [`ComputerBuilder::daemon`].
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    pub fn connect() -> Result<Self> {
        ComputerBuilder::new().daemon().build()
    }

    /// Where the backend lives.
    pub fn mode(&self) -> Mode {
        self.inner.mode
    }

    /// The [`Backend`] every call goes through, including any safety guard and recording.
    /// Hand it to anything written against `cu-core` (an MCP server, an agent executor).
    pub fn backend(&self) -> &Backend {
        &self.inner.backend
    }

    /// The concrete in-process backends, in [`Mode::System`]. Calls made through them bypass
    /// the safety guard and the recording.
    pub fn system(&self) -> Option<&System> {
        self.inner.system.as_ref()
    }

    /// The mock behind this computer, in [`Mode::Mock`]: inspect recorded input with
    /// `events()`, or change the fake screen with `set_tree`, `set_frame`, `set_text`.
    pub fn mock_computer(&self) -> Option<&MockComputer> {
        self.inner.mock.as_ref()
    }

    /// The daemon connection, in [`Mode::Daemon`]: pipelining, subscriptions, zero-copy
    /// frames, the daemon's kill switch.
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    pub fn daemon_client(&self) -> Option<&Arc<cu_daemon::Client>> {
        self.inner.client.as_ref()
    }
}

// ------------------------------------------------------------------ permissions

impl Computer {
    /// What this computer is allowed to do. Never prompts.
    ///
    /// For the real machine these are the OS's answers for this process (on Windows: all
    /// granted, plus elevation and session-lock limits). A mock grants
    /// everything (minus Accessibility if it was told to revoke it). For a daemon or custom
    /// backend the Accessibility answer is the backend's, Screen Recording is whatever its
    /// capturer reports ([`can_capture`](Self::can_capture)), and the rest is
    /// [`PermissionState::Unknown`].
    pub fn permissions(&self) -> Permissions {
        let scope = match self.inner.mode {
            Mode::System => return Permissions::of_this_process(),
            Mode::Mock => PermissionScope::Mock,
            Mode::Daemon | Mode::Custom => PermissionScope::Delegated,
        };
        let mut report = Permissions::delegated(scope, self.inner.backend.accessibility.is_trusted());
        match self.can_capture() {
            Some(true) => report.screen_recording = PermissionState::Granted,
            Some(false) => report.screen_recording = PermissionState::Denied,
            None => {}
        }
        report
    }

    /// Whether the backend may capture the screen, as its capturer reports it
    /// ([`core::ScreenCapture::has_permission`](cu_core::ScreenCapture::has_permission)),
    /// without prompting and without capturing. `None` when the backend cannot tell — a
    /// daemon client, or a capturer that does not implement the check. Settles use this to
    /// skip straight to a blind pause instead of attempting a capture that must fail.
    pub fn can_capture(&self) -> Option<bool> {
        self.inner.backend.screen.has_permission()
    }

    /// Ask macOS for a permission on behalf of this process. **This can show a system
    /// dialog** (at most once per process, and only if the user has never decided), so call it
    /// in response to a user action, never in a loop. A new grant usually applies only after
    /// the responsible app restarts. Returns the state right after asking; in every mode but
    /// [`Mode::System`] nothing is asked and the current state is returned. On Windows and
    /// Linux there is no permission prompt; the current state is returned unchanged.
    pub fn request_permission(&self, permission: Permission) -> PermissionState {
        // Windows and Linux have no permission prompt: report the current state unchanged.
        if self.inner.mode != Mode::System || cfg!(windows) || cfg!(target_os = "linux") {
            let report = self.permissions();
            return match permission {
                Permission::ScreenRecording => report.screen_recording,
                Permission::Accessibility => report.accessibility,
                Permission::InputMonitoring => report.input_monitoring,
                Permission::Automation => PermissionState::Unknown,
            };
        }
        cu_apps::permissions::request(permission)
    }
}

// --------------------------------------------------------------------- screen

impl Computer {
    /// The attached displays. Needs no permission.
    pub fn displays(&self) -> Result<Vec<DisplayInfo>> {
        self.inner.backend.screen.displays()
    }

    /// Capture a frame without encoding it. Needs Screen Recording.
    pub fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        self.inner.backend.screen.capture(options)
    }

    /// Capture the screen (see [`ComputerBuilder::capture_options`]) and encode it (see
    /// [`ComputerBuilder::encode`]; PNG by default). Needs Screen Recording.
    pub fn screenshot(&self) -> Result<Screenshot> {
        self.screenshot_with(&self.inner.capture_options, &self.inner.encode)
    }

    /// Capture one window alone, encoded with the default encode options.
    pub fn screenshot_window(&self, window: WindowId) -> Result<Screenshot> {
        let options = CaptureOptions { target: CaptureTarget::Window(window), ..self.inner.capture_options };
        self.screenshot_with(&options, &self.inner.encode)
    }

    /// Capture a region given in global points, encoded with the default encode options.
    pub fn screenshot_region(&self, region: Rect) -> Result<Screenshot> {
        let options = CaptureOptions { target: CaptureTarget::Region(region), ..self.inner.capture_options };
        self.screenshot_with(&options, &self.inner.encode)
    }

    /// Capture and encode with explicit options.
    pub fn screenshot_with(&self, capture: &CaptureOptions, encode: &EncodeOptions) -> Result<Screenshot> {
        let frame = self.capture(capture)?;
        self.encode(frame, encode)
    }

    /// Encode a frame you already have (from [`capture`](Self::capture) or a
    /// [`Settled`]) with explicit options, reusing this computer's encoder buffers.
    pub fn encode(&self, frame: Frame, options: &EncodeOptions) -> Result<Screenshot> {
        let mut encoder = lock(&self.inner.encoder);
        let encoded = encoder.encode(&frame, options)?;
        let (bytes, info) = (encoded.bytes.to_vec(), encoded.info);
        drop(encoder);
        Ok(Screenshot { frame, bytes, info })
    }
}

// ---------------------------------------------------------------------- input

impl Computer {
    /// Execute any [`Action`]. Every other input method funnels through here, so the safety
    /// guard, the recording and [auto-settle](ComputerBuilder::auto_settle) apply uniformly.
    pub fn perform(&self, action: &Action) -> Result<()> {
        self.inner.backend.perform(action)?;
        self.settle_after_action();
        Ok(())
    }

    /// Current cursor location in global points.
    pub fn cursor(&self) -> Result<Point> {
        self.inner.backend.input.cursor_position()
    }

    /// Left-click a [`Target`]: a point, a selector, a mark, an element or on-screen text.
    ///
    /// Points, selectors, elements and text are clicked with the mouse at their centre. A
    /// mark is clicked the way the observation recommends — an accessibility press when the
    /// element supports it (no pointer movement, works when occluded), a mouse click
    /// otherwise. Use [`press`](Self::press) to force the accessibility route.
    pub fn click(&self, target: impl Into<Target>) -> Result<()> {
        match target.into() {
            Target::Mark(index) => self.click_mark(index),
            other => self.click_with(other, MouseButton::Left, 1, Modifiers::NONE),
        }
    }

    /// Double-click a target with the mouse.
    pub fn double_click(&self, target: impl Into<Target>) -> Result<()> {
        self.click_with(target, MouseButton::Left, 2, Modifiers::NONE)
    }

    /// Right-click a target with the mouse.
    pub fn right_click(&self, target: impl Into<Target>) -> Result<()> {
        self.click_with(target, MouseButton::Right, 1, Modifiers::NONE)
    }

    /// Click a target with the mouse: any button, `count` clicks (2 = double, 3 = triple),
    /// with modifiers held.
    pub fn click_with(
        &self,
        target: impl Into<Target>,
        button: MouseButton,
        count: u8,
        modifiers: Modifiers,
    ) -> Result<()> {
        let at = self.point_of(target.into())?;
        self.perform(&Action::Click { at: Some(at), button, count: count.max(1), modifiers })
    }

    /// Move the pointer to a target without clicking.
    pub fn move_to(&self, target: impl Into<Target>) -> Result<()> {
        let to = self.point_of(target.into())?;
        self.perform(&Action::MouseMove { to })
    }

    /// Press at `from`, move to `to`, release. See [`ComputerBuilder::drag_duration`].
    pub fn drag(&self, from: impl Into<Target>, to: impl Into<Target>) -> Result<()> {
        let from = self.point_of(from.into())?;
        let to = self.point_of(to.into())?;
        self.drag_path(&[from, to], self.inner.drag_duration)
    }

    /// Press at the first point, move through the rest over `duration`, release at the last.
    pub fn drag_path(&self, path: &[Point], duration: Duration) -> Result<()> {
        if path.len() < 2 {
            return Err(Error::InvalidArgument("a drag needs at least two points".into()));
        }
        let duration_ms = u32::try_from(duration.as_millis()).unwrap_or(u32::MAX);
        self.perform(&Action::Drag { path: path.to_vec(), button: MouseButton::Left, duration_ms })
    }

    /// Scroll under the cursor by a delta in points. Positive `dy` reveals content further
    /// down; positive `dx` reveals content further right.
    pub fn scroll(&self, dx: f64, dy: f64) -> Result<()> {
        self.perform(&Action::Scroll { at: None, dx, dy })
    }

    /// Scroll with the pointer over a target.
    pub fn scroll_at(&self, target: impl Into<Target>, dx: f64, dy: f64) -> Result<()> {
        let at = self.point_of(target.into())?;
        self.perform(&Action::Scroll { at: Some(at), dx, dy })
    }

    /// Type text into whatever has keyboard focus, as Unicode, independent of the keyboard
    /// layout.
    pub fn type_text(&self, text: &str) -> Result<()> {
        self.perform(&Action::TypeText { text: text.to_string() })
    }

    /// Click a target, then type into it.
    pub fn type_into(&self, target: impl Into<Target>, text: &str) -> Result<()> {
        self.click(target)?;
        self.type_text(text)
    }

    /// Press and release a key or chord: `"return"`, `"cmd+shift+t"`, `Key::Escape`.
    pub fn key(&self, chord: impl IntoChord) -> Result<()> {
        self.perform(&Action::Key { chord: chord.into_chord()? })
    }

    /// Hold a key down until [`key_up`](Self::key_up) or [`release_all`](Self::release_all).
    pub fn key_down(&self, key: Key) -> Result<()> {
        self.perform(&Action::KeyDown { key })
    }

    /// Release a key held with [`key_down`](Self::key_down).
    pub fn key_up(&self, key: Key) -> Result<()> {
        self.perform(&Action::KeyUp { key })
    }

    /// Release every key and mouse button this computer is holding.
    pub fn release_all(&self) -> Result<()> {
        self.inner.backend.input.release_all()
    }
}

// ------------------------------------------------------------- element actions

impl Computer {
    /// Perform `AXPress` on an element through accessibility: no pointer movement, and it
    /// works on occluded elements. The target must be an element — a selector, a mark, an
    /// element id, or a point (the element under it).
    pub fn press(&self, target: impl Into<Target>) -> Result<()> {
        let element = self.element_id(target.into())?;
        self.perform(&Action::Press { element, action: None })
    }

    /// Perform a named accessibility action (`AXShowMenu`, `AXIncrement`, ...) on an element.
    pub fn press_action(&self, target: impl Into<Target>, action: &str) -> Result<()> {
        let element = self.element_id(target.into())?;
        self.perform(&Action::Press { element, action: Some(action.to_string()) })
    }

    /// Set an element's value through accessibility — the fastest way to fill a text field.
    pub fn set_value(&self, target: impl Into<Target>, value: &str) -> Result<()> {
        let element = self.element_id(target.into())?;
        self.perform(&Action::SetValue { element, value: value.to_string() })
    }

    /// Give an element keyboard focus through accessibility.
    pub fn focus(&self, target: impl Into<Target>) -> Result<()> {
        let element = self.element_id(target.into())?;
        self.perform(&Action::Focus { element })
    }

    /// Where a pointer action on `target` goes. Points skip resolution entirely.
    fn point_of(&self, target: Target) -> Result<Point> {
        match target {
            Target::Point(p) => Ok(p),
            other => self.locate(other)?.require_point(),
        }
    }

    fn element_id(&self, target: Target) -> Result<ElementId> {
        match target {
            Target::Element(id) => Ok(id),
            Target::Point(p) => {
                let element = self.inner.backend.accessibility.element_at(p)?;
                element.id.ok_or_else(|| {
                    Error::NotFound(format!("the element at ({}, {}) has no handle", p.x, p.y))
                })
            }
            other => self.locate(other)?.require_element().cloned(),
        }
    }
}

// ---------------------------------------------------------- accessibility tree

impl Computer {
    /// The accessibility tree of the default target (the frontmost app unless
    /// [`ComputerBuilder::tree_options`] says otherwise). Needs Accessibility.
    pub fn tree(&self) -> Result<Tree> {
        self.inner.backend.accessibility.tree(&self.inner.tree)
    }

    /// The accessibility tree of a specific app or window.
    pub fn tree_of(&self, target: TreeTarget) -> Result<Tree> {
        self.inner.backend.accessibility.tree(&TreeOptions { target, ..self.inner.tree })
    }

    /// The deepest element at a point (without its children).
    pub fn element_at(&self, point: impl Into<Point>) -> Result<Element> {
        self.inner.backend.accessibility.element_at(point.into())
    }

    /// The element with keyboard focus (without its children).
    pub fn focused_element(&self) -> Result<Element> {
        self.inner.backend.accessibility.focused_element()
    }

    /// The first element matching a selector, in document order.
    ///
    /// Selectors are `cu-query`'s: role names (`button`, `textfield`, `AXSlider`),
    /// `#identifier`, `"Label"`, attribute tests (`[title^="Sa"]`), pseudo-classes
    /// (`:enabled`, `:has(...)`, `:nth(2)`, `:below(...)`) and the combinators ` `, `>`, `+`,
    /// `~`, `,`. A malformed selector is [`Error::InvalidArgument`] with a caret diagnostic;
    /// no match is [`Error::NotFound`], with a hint when the selector looks misspelled.
    pub fn find(&self, selector: &str) -> Result<Found> {
        let selector = Selector::parse(selector)?;
        let tree = self.tree()?;
        match selector.select_first(&tree) {
            Some(m) => Ok(Found::new(m.element, m.path, tree.pid)),
            // `select_one` builds the helpful not-found error (closest role name and so on).
            None => Err(selector
                .select_one(&tree)
                .err()
                .map_or_else(|| Error::NotFound(format!("no element matches `{selector}`")), Error::from)),
        }
    }

    /// The only element matching a selector. Like [`find`](Self::find), but more than one
    /// match is an [`Error::InvalidArgument`] listing the candidates and a selector for each.
    /// This is what actions use: a click must never land on "one of several".
    pub fn find_one(&self, selector: &str) -> Result<Found> {
        let selector = Selector::parse(selector)?;
        let tree = self.tree()?;
        let m = selector.select_one(&tree)?;
        Ok(Found::new(m.element, m.path, tree.pid))
    }

    /// Every element matching a selector, in document order (possibly none).
    pub fn find_all(&self, selector: &str) -> Result<Vec<Found>> {
        let selector = Selector::parse(selector)?;
        let tree = self.tree()?;
        Ok(selector.select_all(&tree).into_iter().map(|m| Found::new(m.element, m.path, tree.pid)).collect())
    }

    /// Whether anything matches a selector right now.
    pub fn exists(&self, selector: &str) -> Result<bool> {
        let selector = Selector::parse(selector)?;
        Ok(selector.select_first(&self.tree()?).is_some())
    }

    /// The elements that best fit a loose description such as `"ok button"` or
    /// `"search field"`, best first, each with a confidence in `0.0..=1.0`. Empty when
    /// nothing is plausible.
    pub fn find_like(&self, description: &str) -> Result<Vec<(Found, f32)>> {
        let tree = self.tree()?;
        Ok(cu_query::find_best(&tree, description)
            .into_iter()
            .map(|c| (Found::new(c.element, c.path, tree.pid), c.score))
            .collect())
    }
}

// ---------------------------------------------------------------- observation

impl Computer {
    /// Observe the UI: a pruned accessibility tree, OCR for what the tree misses, window and
    /// focus context, and numbered **marks** on everything actionable. Remembered as the
    /// "last observation" that [`click_mark`](Self::click_mark) and [`Target::Mark`] refer to.
    ///
    /// Never fails: a missing permission becomes a note on a partial observation
    /// ([`Observation::notes`]).
    pub fn observe(&self) -> Arc<Observation> {
        self.observe_with(&self.inner.observe)
    }

    /// [`observe`](Self::observe) with explicit options.
    pub fn observe_with(&self, options: &ObserveOptions) -> Arc<Observation> {
        let observation = Arc::new(cu_observe::observe(&self.inner.backend, options));
        *lock(&self.inner.last_observation) = Some(observation.clone());
        observation
    }

    /// Observe and also return a screenshot with the marks drawn on it (set-of-marks
    /// prompting): numbered boxes that match the observation's indices. Fails only if the
    /// screen cannot be captured.
    pub fn observe_with_screenshot(&self) -> Result<(Arc<Observation>, Screenshot)> {
        let options = ObserveOptions {
            screenshot: true,
            capture: self.inner.capture_options,
            ..self.inner.observe.clone()
        };
        let (observation, frame) = cu_observe::observe_with_frame(&self.inner.backend, &options);
        let observation = Arc::new(observation);
        *lock(&self.inner.last_observation) = Some(observation.clone());
        let frame = match frame {
            Some(frame) => frame,
            // Capture again to surface the real error (a missing permission, usually).
            None => self.capture(&self.inner.capture_options)?,
        };
        let marks: Vec<cu_image::Mark> =
            observation.overlay().into_iter().map(|b| cu_image::Mark::new(b.rect, b.label)).collect();
        let annotated = cu_image::annotate::draw_marks(&frame, &marks, &cu_image::MarkStyle::default());
        Ok((observation, self.encode(annotated, &self.inner.encode)?))
    }

    /// The most recent observation, if [`observe`](Self::observe) has been called.
    pub fn last_observation(&self) -> Option<Arc<Observation>> {
        lock(&self.inner.last_observation).clone()
    }

    /// Observe and render the result as a compact text outline — a few hundred tokens of
    /// `[n] role "label"` lines to show a model or print while debugging.
    pub fn describe(&self) -> String {
        self.observe().render(&cu_observe::RenderOptions::new(cu_observe::Format::Outline)).text
    }

    /// A mark of the last observation by its number.
    pub fn mark(&self, index: u32) -> Result<cu_observe::Mark> {
        let observation = self.last_observation().ok_or_else(|| {
            Error::InvalidArgument(format!(
                "mark {index} refers to an observation, but observe() has not been called yet"
            ))
        })?;
        observation.mark(index).cloned().ok_or_else(|| {
            let range = match (observation.marks.first(), observation.marks.last()) {
                (Some(first), Some(last)) => format!("marks run from {} to {}", first.index, last.index),
                _ => "it has no marks".to_string(),
            };
            Error::NotFound(format!("mark {index} is not in the last observation ({range}); observe() again"))
        })
    }

    /// "Click" a mark of the last observation the best available way: an accessibility press
    /// when the element supports it, otherwise a mouse click at its centre, otherwise a focus
    /// for text inputs.
    pub fn click_mark(&self, index: u32) -> Result<()> {
        let mark = self.mark(index)?;
        let action = mark.click_action().ok_or_else(|| {
            Error::NotFound(format!("mark {index} ({}) has nothing to click", mark.describe()))
        })?;
        self.perform(&action)
    }
}

// ----------------------------------------------------------------------- text

impl Computer {
    /// Capture the screen and recognise all text on it, in reading order. Needs Screen
    /// Recording and a backend with OCR.
    pub fn read_text(&self) -> Result<Vec<TextRegion>> {
        let frame = self.capture(&self.inner.capture_options)?;
        self.inner.backend.recognize_text(&frame)
    }

    /// The best match for `query` among the text on screen, or `None`. Matching ignores case
    /// and (with the `ocr` feature) tolerates small recognition errors.
    pub fn find_text(&self, query: &str) -> Result<Option<TextHit>> {
        Ok(self.find_all_text(query)?.into_iter().next())
    }

    /// Every match for `query` among the text on screen, best first.
    ///
    /// On the real machine (unguarded and unrecorded) the text comes from a
    /// [`TextTracker`](cu_ocr::TextTracker): the first call recognises the whole screen, later
    /// calls re-read only the tiles whose pixels changed, and a hit's bounds are those of the
    /// matched words as Vision measured them rather than a share of the line box. With a
    /// safety guard or a recording, and for every other backend, the text is read through the
    /// backend (so read rules and the trajectory see it) and word boxes are interpolated.
    pub fn find_all_text(&self, query: &str) -> Result<Vec<TextHit>> {
        #[cfg(feature = "ocr")]
        if let Some(tracker) = self.text_tracker() {
            let frame = self.capture(&self.inner.capture_options)?;
            let update = tracker.update(&frame)?;
            return Ok(search_lines(&update.result.lines, query));
        }
        Ok(search_text(&self.read_text()?, query))
    }

    /// The incremental recogniser behind [`find_text`](Self::find_text) on the real machine,
    /// created on first use: `latest()` is the text of the last frame searched, `reset()`
    /// forces a full pass. `None` for other backends, without OCR, and while a safety guard
    /// or a recording wraps the backend (text is then read through them).
    #[cfg(feature = "ocr")]
    pub fn text_tracker(&self) -> Option<&cu_ocr::TextTracker> {
        #[cfg(target_os = "linux")]
        return None;
        #[cfg(not(target_os = "linux"))]
        {
            if self.is_guarded() || self.is_recording() {
                return None;
            }
            self.inner
                .text_tracker
                .get_or_init(|| {
                    let ocr = self.inner.system.as_ref()?.ocr.clone()?;
                    // Measured word boxes are what make a hit's bounds exact.
                    let options = cu_ocr::OcrOptions { word_boxes: true, ..ocr.options().clone() };
                    Some(cu_ocr::TextTracker::new(
                        ocr,
                        cu_ocr::TrackerOptions { ocr: Some(options), ..cu_ocr::TrackerOptions::default() },
                    ))
                })
                .as_ref()
        }
    }

    /// Click text on screen. Shorthand for `click(Target::text(query))`.
    pub fn click_text(&self, query: &str) -> Result<()> {
        self.click(Target::text(query))
    }
}

#[cfg(feature = "ocr")]
pub(crate) fn search_text(regions: &[TextRegion], query: &str) -> Vec<TextHit> {
    let lines: Vec<cu_ocr::TextLine> =
        regions.iter().map(|r| cu_ocr::TextLine::new(r.text.as_str(), r.bounds, r.confidence)).collect();
    search_lines(&lines, query)
}

/// Fuzzy search over recognised lines; a hit's bounds span the word boxes it covers.
#[cfg(feature = "ocr")]
fn search_lines(lines: &[cu_ocr::TextLine], query: &str) -> Vec<TextHit> {
    cu_ocr::find_in_lines(lines, query, &cu_ocr::FindOptions::fuzzy())
        .into_iter()
        .map(|m| TextHit {
            text: m.text,
            line: m.line_text,
            bounds: m.bounds,
            point: m.click_point,
            confidence: m.confidence,
        })
        .collect()
}

/// Without `cu-ocr`'s matcher: case-insensitive substring search over whole regions, lines
/// that are exactly the query first.
#[cfg(not(feature = "ocr"))]
pub(crate) fn search_text(regions: &[TextRegion], query: &str) -> Vec<TextHit> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(bool, TextHit)> = regions
        .iter()
        .filter_map(|r| {
            let text = r.text.to_lowercase();
            text.contains(&needle).then(|| {
                let hit = TextHit {
                    text: r.text.clone(),
                    line: r.text.clone(),
                    bounds: r.bounds,
                    point: r.bounds.center(),
                    confidence: r.confidence,
                };
                (text.trim() != needle, hit)
            })
        })
        .collect();
    hits.sort_by_key(|(partial, _)| *partial);
    hits.into_iter().map(|(_, hit)| hit).collect()
}

// ------------------------------------------------------------------- locating

impl Computer {
    /// Resolve a [`Target`] to where it is right now: its click point, frame and element
    /// handle, as far as each applies.
    ///
    /// * A selector must match exactly one element ([`find_one`](Self::find_one)).
    /// * A mark is looked up in the last observation; it is not re-read from the screen.
    /// * An element id is re-read through accessibility ([`Error::StaleElement`] if it is gone).
    /// * Text is searched by OCR on a fresh capture.
    pub fn locate(&self, target: impl Into<Target>) -> Result<Located> {
        match target.into() {
            Target::Point(p) => Ok(Located {
                point: Some(p),
                frame: None,
                element: None,
                pressable: false,
                description: format!("point ({}, {})", p.x, p.y),
            }),
            Target::Selector(selector) => Ok(located_element(&self.find_one(&selector)?.element, None)),
            Target::Mark(index) => {
                let mark = self.mark(index)?;
                Ok(Located {
                    point: mark.point,
                    frame: mark.frame,
                    element: mark.id.clone(),
                    pressable: mark.pressable,
                    description: format!("mark {index} ({})", mark.describe()),
                })
            }
            Target::Element(id) => {
                let element = self.inner.backend.accessibility.element(&id)?;
                Ok(located_element(&element, Some(id)))
            }
            Target::Text(query) => {
                let hit = self
                    .find_text(&query)?
                    .ok_or_else(|| Error::NotFound(format!("the text {query:?} is not on screen")))?;
                Ok(Located {
                    point: Some(hit.point),
                    frame: Some(hit.bounds),
                    element: None,
                    pressable: false,
                    description: format!("text {:?}", hit.text),
                })
            }
        }
    }
}

pub(crate) fn located_element(element: &Element, id: Option<ElementId>) -> Located {
    let frame = element.frame.filter(|f| !f.is_empty());
    Located {
        point: frame.map(|f| f.center()),
        frame,
        element: id.or_else(|| element.id.clone()),
        pressable: element.actions.iter().any(|a| a == "AXPress"),
        description: cu_query::describe(element),
    }
}

// -------------------------------------------------------------------- waiting

/// What a facade wait depends on: which change events can make it come true.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Watch {
    /// Nothing that announces itself: poll.
    Nothing,
    /// The accessibility tree of the frontmost application, and whatever replaces it.
    Ui,
    /// Pixels.
    Screen,
    /// The window list.
    Windows,
}

impl Watch {
    fn of(target: &Target) -> Self {
        match target {
            Target::Selector(_) | Target::Element(_) => Watch::Ui,
            Target::Text(_) => Watch::Screen,
            // A point is always there, and a mark belongs to an observation already made.
            Target::Point(_) | Target::Mark(_) => Watch::Nothing,
        }
    }
}

impl Computer {
    /// Which change notifications are live, and how many have arrived.
    ///
    /// On the real machine the sources are subscribed by the first wait, settle or step (never
    /// by construction): the capture stream's frame notifications need Screen Recording, the
    /// accessibility observer needs Accessibility, and the app and window monitor needs
    /// nothing. Whatever is missing, and every other kind of backend, falls back to polling.
    pub fn event_status(&self) -> EventStatus {
        self.inner.events.status()
    }

    /// Subscribe to the real machine's change notifications now instead of at the first wait,
    /// and report what came up. The first subscription costs on the order of 100 ms (the app
    /// and window monitor takes its first snapshot); call this while nothing is waiting for
    /// you, or not at all. Does nothing for a mock, a daemon client or a custom backend, or
    /// when [`ComputerBuilder::event_driven`] is off.
    pub fn connect_events(&self) -> EventStatus {
        self.sync_events();
        self.event_status()
    }

    /// A handle for pushing change events into this computer from outside — how a custom
    /// backend or a test makes these waits event-driven. See [`ChangeFeed`](crate::ChangeFeed).
    #[cfg(feature = "wait")]
    pub fn change_feed(&self) -> crate::events::ChangeFeed {
        crate::events::ChangeFeed::new(self.inner.events.clone())
    }

    /// Bring the real machine's event sources up to date before a wait: subscribe what is not
    /// subscribed, restart a stream that stopped, follow the frontmost application. Does
    /// nothing for a mock, a daemon client or a custom backend.
    ///
    /// Also brings the waits' view of the kill switch up to date: tripping it reaches them at
    /// once, re-arming it is noticed here.
    pub(crate) fn sync_events(&self) {
        #[cfg(all(feature = "wait", feature = "safety"))]
        if let (Some(flag), Some(guard)) = (&self.inner.abort_flag, &self.inner.guard) {
            flag.store(guard.abort_handle().is_aborted(), std::sync::atomic::Ordering::SeqCst);
        }
        if let Some(system) = &self.inner.system {
            self.inner.events.connect(system, &self.inner.capture_options);
        }
    }

    /// Wait until a target can be located, and return where it is.
    ///
    /// The wait sleeps until something relevant changes — an accessibility notification, a
    /// new frame, a window appearing — when the backend announces such changes (the real
    /// machine, with its permissions granted), and polls with adaptive back-off otherwise.
    /// It ends early with [`Error::Cancelled`] when the kill switch trips.
    ///
    /// "Not there yet" ([`Error::NotFound`], [`Error::StaleElement`]) keeps waiting; anything
    /// else — a malformed or ambiguous selector, a missing permission — fails immediately.
    /// After `timeout` the result is [`Error::Timeout`] carrying the last reason.
    pub fn wait_for(&self, target: impl Into<Target>, timeout: Duration) -> Result<Located> {
        let target = target.into();
        let reason = std::cell::RefCell::new(String::new());
        self.wait_on(
            timeout,
            Watch::of(&target),
            || format!("waiting for {target}: {}", reason.borrow()),
            || match self.locate(&target) {
                Ok(located) => Ok(Some(located)),
                Err(e @ (Error::NotFound(_) | Error::StaleElement(_))) => {
                    *reason.borrow_mut() = e.to_string();
                    Ok(None)
                }
                Err(e) => Err(e),
            },
        )
    }

    /// Wait until a target can no longer be located (a dialog closed, a spinner went away).
    pub fn wait_gone(&self, target: impl Into<Target>, timeout: Duration) -> Result<()> {
        let target = target.into();
        self.wait_on(
            timeout,
            Watch::of(&target),
            || format!("waiting for {target} to disappear"),
            || match self.locate(&target) {
                Err(Error::NotFound(_) | Error::StaleElement(_)) => Ok(Some(())),
                Err(e) => Err(e),
                Ok(_) => Ok(None),
            },
        )
    }

    /// Wait until text appears on screen (by OCR) and return where it is. Event-driven waits
    /// recognise again only when a new frame arrives.
    pub fn wait_for_text(&self, query: &str, timeout: Duration) -> Result<Located> {
        self.wait_for(Target::text(query), timeout)
    }

    /// Wait until a window whose title or app name contains `title` is on screen.
    pub fn wait_for_window(&self, title: &str, timeout: Duration) -> Result<WindowInfo> {
        let reason = std::cell::RefCell::new(String::new());
        self.wait_on(
            timeout,
            Watch::Windows,
            || format!("waiting for a window: {}", reason.borrow()),
            || match self.window(title) {
                Ok(window) => Ok(Some(window)),
                Err(e @ Error::NotFound(_)) => {
                    *reason.borrow_mut() = e.to_string();
                    Ok(None)
                }
                Err(e) => Err(e),
            },
        )
    }

    /// Wait until `condition` returns `Ok(true)`. An error from the condition ends the wait.
    /// An arbitrary condition cannot say what would make it true, so it is polled (with
    /// adaptive back-off, or at the [fixed interval](ComputerBuilder::poll_interval)).
    ///
    /// ```
    /// use std::time::Duration;
    /// let computer = computer_use::Computer::mock();
    /// computer.wait_until(Duration::from_secs(1), |c| Ok(c.frontmost_app()?.name == "MockApp"))?;
    /// # Ok::<(), computer_use::core::Error>(())
    /// ```
    pub fn wait_until(
        &self,
        timeout: Duration,
        mut condition: impl FnMut(&Computer) -> Result<bool>,
    ) -> Result<()> {
        self.wait_on(
            timeout,
            Watch::Nothing,
            || "waiting for a condition".to_string(),
            || Ok(condition(self)?.then_some(())),
        )
    }

    /// The cadence of the `wait_*` methods: adaptive unless a fixed interval was asked for.
    #[cfg(feature = "wait")]
    fn poll_policy(&self) -> cu_wait::PollPolicy {
        let base = match self.inner.poll_interval {
            Some(interval) => cu_wait::PollPolicy::fixed(interval),
            None => cu_wait::PollPolicy::default(),
        };
        cu_wait::PollPolicy { event_fallback: self.inner.event_fallback, ..base }
    }

    /// Run `check` until it yields a value: on `cu-wait`, so the wait is cancellable, backs
    /// off adaptively, and sleeps on change events whenever everything `watch` names is
    /// announced by the backend.
    #[cfg(feature = "wait")]
    fn wait_on<T>(
        &self,
        timeout: Duration,
        watch: Watch,
        describe: impl Fn() -> String,
        check: impl FnMut() -> Result<Option<T>>,
    ) -> Result<T> {
        use cu_wait::ChangeKinds as Kinds;

        struct Check<'a, C, D> {
            computer: &'a Computer,
            interest: Kinds,
            check: C,
            describe: D,
        }

        impl<T, C: FnMut() -> Result<Option<T>>, D: Fn() -> String> cu_wait::Probe for Check<'_, C, D> {
            type Output = T;

            fn check(&mut self, _: &Backend) -> Result<Option<T>> {
                // The frontmost application may have changed since the last look.
                self.computer.sync_events();
                (self.check)()
            }

            fn interest(&self) -> Kinds {
                self.interest
            }

            fn describe(&self) -> String {
                (self.describe)()
            }
        }

        let interest = match watch {
            Watch::Nothing => Kinds::NONE,
            // Applications do not announce every change through accessibility, but a change
            // worth waiting for is almost always drawn, so new frames count too.
            Watch::Ui => Kinds::ACCESSIBILITY | Kinds::SCREEN | Kinds::WINDOWS | Kinds::FRONTMOST_APP,
            Watch::Screen => Kinds::SCREEN,
            // The window monitor does not report title changes; the redraw does.
            Watch::Windows => Kinds::WINDOWS | Kinds::FRONTMOST_APP | Kinds::SCREEN,
        };
        let options = cu_wait::WaitOptions { timeout, poll: self.poll_policy() };
        match self.inner.waiter.wait_for(Check { computer: self, interest, check, describe }, &options) {
            Ok(waited) => Ok(waited.value),
            // Report the deadline that was asked for, not the time the last check ended.
            Err(Error::Timeout(_, what)) => Err(Error::Timeout(timeout, what)),
            Err(e) => Err(e),
        }
    }

    /// Without `cu-wait`: check, sleep the poll interval, check again.
    #[cfg(not(feature = "wait"))]
    fn wait_on<T>(
        &self,
        timeout: Duration,
        _watch: Watch,
        describe: impl Fn() -> String,
        mut check: impl FnMut() -> Result<Option<T>>,
    ) -> Result<T> {
        let interval = self.inner.poll_interval.unwrap_or(Duration::from_millis(50));
        let start = Instant::now();
        loop {
            if let Some(value) = check()? {
                return Ok(value);
            }
            let elapsed = start.elapsed();
            if elapsed >= timeout {
                return Err(Error::Timeout(timeout, describe()));
            }
            std::thread::sleep(interval.min(timeout - elapsed));
        }
    }

    /// Wait for the screen to stop changing, with the default
    /// [settle options](ComputerBuilder::settle).
    ///
    /// On the real machine the wait is driven by the capture stream: it sleeps until a frame
    /// with new pixels is delivered and samples only to confirm, so a still screen costs two
    /// captures and no polling. Everywhere else it samples with adaptive back-off.
    ///
    /// Returns `Ok` whether or not the screen settled — check [`Settled::settled`]. Without
    /// Screen Recording the wait is a fixed pause ([`SettleOptions::blind_wait`]).
    pub fn settle(&self) -> Result<Settled> {
        self.settle_from(None, &self.inner.settle, false, Watching::Screen)
    }

    /// [`settle`](Self::settle) with explicit options.
    pub fn settle_with(&self, options: &SettleOptions) -> Result<Settled> {
        self.settle_from(None, options, false, Watching::Screen)
    }

    /// Wait for one region of the screen (global points) to stop changing, whatever the rest
    /// of the screen does: a video playing in another window does not keep this from
    /// settling.
    ///
    /// Only the region is captured and compared. When frame notifications are live and the
    /// window server reports dirty rectangles, frames that redraw only other parts of the
    /// screen do not even wake the wait. Fails with [`Error::InvalidArgument`] when the
    /// region lies outside what is captured.
    pub fn settle_region(&self, region: Rect, options: &SettleOptions) -> Result<Settled> {
        self.settle_from(None, options, false, Watching::Region(region))
    }

    /// Act, then return the moment the screen is stable: run `action`, wait for the UI to
    /// settle, and hand back the action's value with the [`Settled`] report (whose `frame` is
    /// the settled screen and whose `changed` says whether the action had a visible effect).
    ///
    /// ```
    /// let computer = computer_use::Computer::mock();
    /// let (_, after) = computer.act(|c| c.click(r#"button[title="OK"]"#))?;
    /// assert!(after.settled);
    /// # Ok::<(), computer_use::core::Error>(())
    /// ```
    pub fn act<T>(&self, action: impl FnOnce(&Computer) -> Result<T>) -> Result<(T, Settled)> {
        self.act_with(&self.inner.settle, action)
    }

    /// [`act`](Self::act) with explicit settle options.
    pub fn act_with<T>(
        &self,
        options: &SettleOptions,
        action: impl FnOnce(&Computer) -> Result<T>,
    ) -> Result<(T, Settled)> {
        // Subscribe before the action, so the change it causes is announced.
        self.sync_events();
        let before = self.capture(&self.fresh_capture()).ok();
        let value = action(self)?;
        let settled = self.settle_from(before, options, true, Watching::Screen)?;
        Ok((value, settled))
    }

    /// The `cu-wait` waiter behind [`settle`](Self::settle) and [`act`](Self::act), for its
    /// richer waits: an element becoming enabled, a window or app appearing or going away,
    /// focus moving, the screen changing in a region. It shares this computer's backend (so
    /// the safety guard and recording apply), its kill switch and its change events.
    ///
    /// Asking for the waiter brings the real machine's event sources up to date, like any
    /// wait of this computer does, so waits run on it are event-driven where they can be.
    #[cfg(feature = "wait")]
    pub fn waiter(&self) -> &cu_wait::Waiter {
        self.sync_events();
        &self.inner.waiter
    }

    pub(crate) fn fresh_capture(&self) -> CaptureOptions {
        CaptureOptions { max_age_ms: 0, ..self.inner.capture_options }
    }

    /// Settle after an action when auto-settle is on. The action already happened, so a
    /// failure to watch the screen must not turn its success into an error.
    fn settle_after_action(&self) {
        if self.inner.auto_settle {
            let _ = self.settle_from(None, &self.inner.settle, true, Watching::Screen);
        }
    }

    /// `after_action` applies the reaction window; `baseline` is the screen before whatever
    /// is being settled, captured as `watching` is.
    pub(crate) fn settle_from(
        &self,
        baseline: Option<Frame>,
        options: &SettleOptions,
        after_action: bool,
        watching: Watching,
    ) -> Result<Settled> {
        let start = Instant::now();
        self.sync_events();
        let reaction_window = if after_action { options.reaction_window } else { Duration::ZERO };
        // A backend that knows capture is not permitted is not asked to try.
        let outcome = match self.inner.backend.screen.has_permission() {
            Some(false) => Err(Error::PermissionDenied(Permission::ScreenRecording)),
            _ => self.settle_engine(baseline, options, reaction_window, watching),
        };
        match outcome {
            // The screen cannot be watched: pause instead, and say so.
            Err(Error::PermissionDenied(_) | Error::Unsupported(_)) => {
                let pause = options.blind_wait.max(options.min_wait).saturating_sub(start.elapsed());
                std::thread::sleep(pause);
                Ok(Settled {
                    settled: false,
                    changed: false,
                    changed_bounds: None,
                    elapsed: start.elapsed(),
                    frames: 0,
                    frame: None,
                })
            }
            other => other,
        }
    }

    #[cfg(feature = "wait")]
    fn settle_engine(
        &self,
        baseline: Option<Frame>,
        options: &SettleOptions,
        reaction_window: Duration,
        watching: Watching,
    ) -> Result<Settled> {
        let region = match watching {
            Watching::Region(region) => Some(region),
            Watching::Screen | Watching::Window(_) => None,
        };
        let options = cu_wait::SettleOptions {
            quiet: options.quiet,
            min_wait: options.min_wait,
            max_wait: options.timeout,
            reaction_window,
            region,
            capture: self.capture_for(watching),
            baseline,
            ..cu_wait::SettleOptions::default()
        };
        let scoped = match watching {
            Watching::Screen => None,
            // A region settle listens only to the frames whose dirty rectangles touch it.
            Watching::Region(region) => self.inner.events.region_hub(region),
            // A window's own contents are not what the display's frames announce (it may be
            // covered), so its capture is polled: a hub that pushes nothing.
            Watching::Window(_) => Some(cu_wait::ChangeHub::new()),
        }
        .map(|hub| self.inner.waiter.clone().with_hub(hub));
        let report = scoped.as_ref().unwrap_or(&self.inner.waiter).settle(&options)?;
        Ok(Settled {
            settled: report.is_stable(),
            changed: report.changed,
            changed_bounds: report.changed_bounds,
            elapsed: report.elapsed,
            frames: report.samples,
            frame: report.frame,
        })
    }

    /// The built-in engine: capture, compare with the previous frame, stop once nothing has
    /// changed for the quiet period.
    #[cfg(not(feature = "wait"))]
    fn settle_engine(
        &self,
        baseline: Option<Frame>,
        options: &SettleOptions,
        reaction_window: Duration,
        watching: Watching,
    ) -> Result<Settled> {
        /// The share of tiles a blinking caret or a ticking clock touches.
        const NOISE: f64 = 0.001;
        let differs = |a: &Frame, b: &Frame| {
            if a.sequence == b.sequence && Arc::ptr_eq(&a.data, &b.data) {
                return false;
            }
            match cu_image::diff::diff(a, b, &cu_image::DiffOptions::default()) {
                Ok(d) => d.changed_fraction() > NOISE,
                // Frames that cannot be compared (a resolution change) are a change.
                Err(_) => true,
            }
        };
        let start = Instant::now();
        let mut capture = self.capture_for(watching);
        // A baseline fixes the geometry; without one, a region is captured on its own.
        if let (Watching::Region(region), None) = (watching, &baseline) {
            capture.target = CaptureTarget::Region(region);
        }
        let mut previous = baseline;
        let (mut frames, mut changed, mut last_change) = (0u32, false, start);
        loop {
            let frame = self.capture(&capture)?;
            frames += 1;
            if previous.as_ref().is_some_and(|p| differs(p, &frame)) {
                changed = true;
                last_change = Instant::now();
            }
            let compared = previous.is_some();
            previous = Some(frame);
            let elapsed = start.elapsed();
            let settled = compared
                && last_change.elapsed() >= options.quiet
                && (changed || elapsed >= reaction_window)
                && elapsed >= options.min_wait;
            if settled || elapsed >= options.timeout {
                return Ok(Settled {
                    settled,
                    changed,
                    changed_bounds: None,
                    elapsed,
                    frames,
                    frame: previous,
                });
            }
            std::thread::sleep(options.interval);
        }
    }
}

// ------------------------------------------------------------ apps and windows

impl Computer {
    /// Every running application.
    pub fn apps(&self) -> Result<Vec<AppInfo>> {
        self.inner.backend.apps.running_apps()
    }

    /// The application that currently has focus.
    pub fn frontmost_app(&self) -> Result<AppInfo> {
        self.inner.backend.apps.frontmost_app()
    }

    /// A running application by name (case-insensitive), bundle id or path.
    pub fn app(&self, name: &str) -> Result<AppInfo> {
        let apps = self.apps()?;
        let wanted = name.trim();
        apps.iter()
            .find(|a| {
                a.name.eq_ignore_ascii_case(wanted)
                    || a.bundle_id.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(wanted))
                    || a.path.as_deref() == Some(wanted)
            })
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("no running application is named {name:?}")))
    }

    /// All windows, front to back. Titles of other apps' windows are empty without Screen
    /// Recording.
    pub fn windows(&self) -> Result<Vec<WindowInfo>> {
        self.inner.backend.apps.windows()
    }

    /// The frontmost on-screen window whose title or app name contains `title`
    /// (case-insensitive).
    pub fn window(&self, title: &str) -> Result<WindowInfo> {
        let wanted = title.trim().to_lowercase();
        self.windows()?
            .into_iter()
            .filter(|w| w.on_screen)
            .find(|w| w.title.to_lowercase().contains(&wanted) || w.app_name.to_lowercase().contains(&wanted))
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "no on-screen window matches {title:?} (window titles of other apps need Screen Recording)"
                ))
            })
    }

    /// Launch an application (or bring it forward if it is running) by bundle id, name or
    /// path. Returns its process id.
    pub fn launch(&self, app: &str) -> Result<Pid> {
        let pid = self.inner.backend.apps.launch(app)?;
        self.after_app_change();
        Ok(pid)
    }

    /// Bring an application to the front.
    pub fn activate(&self, app: impl Into<AppRef>) -> Result<()> {
        self.inner.backend.apps.activate(self.pid_of(app.into())?)?;
        self.after_app_change();
        Ok(())
    }

    /// Ask an application to quit.
    pub fn quit(&self, app: impl Into<AppRef>) -> Result<()> {
        self.inner.backend.apps.quit(self.pid_of(app.into())?)?;
        self.after_app_change();
        Ok(())
    }

    /// Hide an application's windows.
    pub fn hide(&self, app: impl Into<AppRef>) -> Result<()> {
        self.inner.backend.apps.hide(self.pid_of(app.into())?)?;
        self.after_app_change();
        Ok(())
    }

    /// Show a hidden application's windows again.
    pub fn unhide(&self, app: impl Into<AppRef>) -> Result<()> {
        self.inner.backend.apps.unhide(self.pid_of(app.into())?)?;
        self.after_app_change();
        Ok(())
    }

    /// Raise a window and make it key.
    pub fn focus_window(&self, window: WindowId) -> Result<()> {
        self.inner.backend.apps.focus_window(window)?;
        self.after_app_change();
        Ok(())
    }

    /// Open a URL or file path with its default handler.
    pub fn open(&self, target: &str) -> Result<()> {
        self.inner.backend.apps.open(target)?;
        self.after_app_change();
        Ok(())
    }

    fn pid_of(&self, app: AppRef) -> Result<Pid> {
        match app {
            AppRef::Pid(pid) => Ok(pid),
            AppRef::Name(name) => Ok(self.app(&name)?.pid),
        }
    }

    fn after_app_change(&self) {
        self.settle_after_action();
    }
}

// --------------------------------------------------------------------- safety

impl Computer {
    /// Whether a safety policy guards this computer.
    pub fn is_guarded(&self) -> bool {
        #[cfg(feature = "safety")]
        {
            self.inner.guard.is_some()
        }
        #[cfg(not(feature = "safety"))]
        {
            false
        }
    }

    /// The safety guard: its policy, statistics, audit log and
    /// [`evaluate`](cu_safety::GuardedBackend::evaluate) for asking "would this be allowed?".
    #[cfg(feature = "safety")]
    pub fn guard(&self) -> Option<&cu_safety::GuardedBackend> {
        self.inner.guard.as_ref()
    }

    /// The kill switch of a guarded computer. Give it to whatever lets a human stop the run.
    #[cfg(feature = "safety")]
    pub fn abort_handle(&self) -> Option<cu_safety::AbortHandle> {
        self.inner.guard.as_ref().map(|g| g.abort_handle())
    }

    /// Whether a watcher is running that trips the kill switch when the user takes over
    /// ([`ComputerBuilder::watch_for_user`]).
    #[cfg(feature = "kill-switch")]
    pub fn is_watching_for_user(&self) -> bool {
        lock(&self.inner.watcher).is_some()
    }

    /// Stop the user-takeover watcher (and, in event-tap mode, remove its tap). The kill
    /// switch itself keeps working; it is just no longer tripped by the user's input.
    /// Returns whether a watcher was running.
    #[cfg(feature = "kill-switch")]
    pub fn stop_watching_for_user(&self) -> bool {
        match lock(&self.inner.watcher).take() {
            Some(watcher) => {
                watcher.stop();
                true
            }
            None => false,
        }
    }

    /// Stop now: trip the kill switch so every further action is refused, and release every
    /// held key and button. A guarded computer trips its own switch (which also cancels
    /// waits); a daemon client engages the daemon's, stopping every client of that daemon.
    /// Returns whether a kill switch was tripped; with neither, only the release happens.
    pub fn abort(&self, reason: &str) -> bool {
        // Set by whichever kill switches are compiled in and present.
        #[allow(unused_mut)]
        let mut tripped = false;
        #[cfg(feature = "safety")]
        if let Some(guard) = &self.inner.guard {
            guard.abort_handle().abort(reason);
            guard.release_held_input();
            tripped = true;
        }
        #[cfg(all(feature = "daemon", any(unix, windows)))]
        if let Some(client) = &self.inner.client {
            tripped |= client.set_kill_switch(true, Some(reason)).is_ok();
        }
        if !tripped {
            let _ = reason;
            let _ = self.inner.backend.input.release_all();
        }
        tripped
    }
}

// ------------------------------------------------------------------ recording

impl Computer {
    /// Whether calls are being recorded to a trajectory.
    pub fn is_recording(&self) -> bool {
        #[cfg(feature = "record")]
        {
            lock(&self.inner.recorder).is_some()
        }
        #[cfg(not(feature = "record"))]
        {
            false
        }
    }

    /// Add a free-form note to the recording (no-op when not recording).
    #[cfg(feature = "record")]
    pub fn note(&self, text: &str) {
        if let Some(recorder) = lock(&self.inner.recorder).as_ref() {
            recorder.note(text);
        }
    }

    /// Add the agent's reasoning for the next actions to the recording (no-op when not
    /// recording).
    #[cfg(feature = "record")]
    pub fn reasoning(&self, text: &str) {
        if let Some(recorder) = lock(&self.inner.recorder).as_ref() {
            recorder.reasoning(text);
        }
    }

    /// Run `f` with the recorder, for step boundaries, tagged notes and explicit frames.
    /// Returns `None` when not recording.
    #[cfg(feature = "record")]
    pub fn with_recorder<T>(&self, f: impl FnOnce(&cu_record::Recorder) -> T) -> Option<T> {
        lock(&self.inner.recorder).as_ref().map(f)
    }

    /// Finish the recording: flush everything to its sink and return the summary (with the
    /// trajectory itself for an in-memory sink). `None` when nothing was being recorded.
    /// Calls made afterwards still work; they are no longer written.
    #[cfg(feature = "record")]
    pub fn finish_recording(&self) -> Result<Option<cu_record::RecordSummary>> {
        let recorder = lock(&self.inner.recorder).take();
        match recorder {
            Some(recorder) => Ok(Some(recorder.finish()?)),
            None => Ok(None),
        }
    }
}

// ------------------------------------------------------------------ frontends

impl Computer {
    /// A Model Context Protocol server over this computer. Call `serve_stdio()` or
    /// `serve_http(..)` on it.
    #[cfg(feature = "mcp")]
    pub fn mcp_server(&self, config: cu_mcp::Config) -> cu_mcp::Server {
        cu_mcp::Server::new(self.inner.backend.clone(), config)
    }

    /// Serve MCP on stdin/stdout until the client disconnects, configured from the
    /// `CU_MCP_*` environment variables.
    #[cfg(feature = "mcp")]
    pub fn serve_mcp_stdio(&self) -> Result<()> {
        Ok(self.mcp_server(cu_mcp::Config::from_env()).serve_stdio()?)
    }

    /// Bind a daemon that serves this computer to other processes. Call `run()` to serve on
    /// this thread or `spawn()` to serve in the background.
    ///
    /// The server is told about changes as they happen
    /// ([`ServerHandle::notify`](cu_daemon::ServerHandle::notify)), so its subscribers hear
    /// of new frames, focus changes and app launches at once instead of at their next poll:
    /// from the capture stream and the app monitor on the real machine (subscribed here,
    /// without starting a stream), and from [`change_feed`](Self::change_feed) for any other
    /// backend. A backend that announces nothing is polled by the server, as before.
    #[cfg(all(feature = "daemon", any(unix, windows)))]
    pub fn daemon_server(&self, config: cu_daemon::ServerConfig) -> Result<cu_daemon::Server> {
        let server = cu_daemon::Server::bind(self.inner.backend.clone(), config)?;
        if let Some(system) = &self.inner.system {
            self.inner.events.connect_passive(system);
        }
        self.inner.events.add_server(server.handle());
        Ok(server)
    }

    /// An executor that runs model tool calls (Anthropic, OpenAI, Gemini schemas) against
    /// this computer and produces the provider-shaped results.
    ///
    /// With the `wait` feature its settles and waits run on this computer's
    /// [`waiter`](Self::waiter): on the real machine they sleep on frame and accessibility
    /// notifications instead of polling the screen.
    #[cfg(feature = "agent")]
    pub fn executor(&self, config: cu_agent::ExecutorConfig) -> cu_agent::Executor {
        let executor = cu_agent::Executor::new(self.inner.backend.clone(), config);
        #[cfg(feature = "wait")]
        let executor = executor.with_waiter(self.waiter().clone());
        executor
    }

    /// An agent loop driving this computer with a model client, with default executor
    /// settings. Add limits, approvals and hooks on the returned [`cu_agent::Agent`].
    #[cfg(feature = "agent")]
    pub fn agent<C: cu_agent::ModelClient>(&self, client: C) -> cu_agent::Agent<C> {
        cu_agent::Agent::new(client, self.executor(cu_agent::ExecutorConfig::default()))
    }

    /// The fastest loop this toolkit has, on Anthropic's Messages API over any
    /// [`cu_agent::Transport`]: screenshots sized for `config.model`, the accessibility-first
    /// fast tools next to the computer tool so one model turn can carry a whole scripted
    /// flow, and (with [`cu_agent::anthropic::AnthropicConfig::fast`]) a streamed reply whose
    /// tool calls run as they arrive. See [`cu_agent::fast::anthropic_agent`], and
    /// `crates/cu-agent/docs/latency.md` for what each part buys.
    ///
    /// ```
    /// use computer_use::agent::anthropic::AnthropicConfig;
    /// use computer_use::agent::scripted::{self, ScriptedTransport};
    /// use computer_use::Computer;
    ///
    /// // Offline: a scripted transport stands in for the API.
    /// let transport = ScriptedTransport::new();
    /// transport.push_stream(scripted::sse_events(&scripted::message(
    ///     "msg_1",
    ///     serde_json::json!([{"type": "text", "text": "Nothing to do."}]),
    ///     "end_turn",
    /// )));
    /// let computer = Computer::mock();
    /// let mut agent = computer.anthropic_agent(AnthropicConfig::fast("no-key", "claude-opus-5-5"), transport);
    /// assert_eq!(agent.run("Say hello.")?.final_text, "Nothing to do.");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[cfg(feature = "agent")]
    pub fn anthropic_agent<T: cu_agent::Transport>(
        &self,
        config: cu_agent::anthropic::AnthropicConfig,
        transport: T,
    ) -> cu_agent::Agent<cu_agent::anthropic::AnthropicClient<T>> {
        let policy = cu_agent::anthropic::scale_policy_for_model(&config.model);
        let executor = self.executor(cu_agent::ExecutorConfig::with_policy(policy));
        cu_agent::fast::anthropic_agent(config, transport, executor)
    }
}
