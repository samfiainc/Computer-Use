//! The agent step: act, settle, observe — one call, with the time each phase took.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cu_core::{Action, CaptureOptions, CaptureTarget, Error, Rect, Result, WindowId};
use cu_observe::{Format, Observation, Observer, RenderOptions, TurnText};

use crate::computer::{lock, Computer};
use crate::screenshot::Screenshot;
use crate::settle::{SettleOptions, Settled};

/// What [`Computer::step`] returns about the UI after acting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum ObserveMode {
    /// Nothing: act and settle only.
    None,
    /// The whole UI as a numbered outline, every step.
    Tree,
    /// What changed since the previous step, when that is the smaller message; the whole
    /// outline on the first step, after an app switch, or when nearly everything changed.
    /// A step that left the screen exactly as the previous step saw it costs one line and no
    /// tree walk.
    #[default]
    Diff,
    /// The settled screen, encoded with the computer's
    /// [encode options](crate::ComputerBuilder::encode).
    Screenshot,
    /// [`Tree`](Self::Tree) and [`Screenshot`](Self::Screenshot).
    TreeAndScreenshot,
    /// [`Diff`](Self::Diff) and [`Screenshot`](Self::Screenshot).
    DiffAndScreenshot,
}

impl ObserveMode {
    /// Whether the step returns text, and if so whether a delta may stand in for it.
    fn text(self) -> Option<bool> {
        match self {
            ObserveMode::None | ObserveMode::Screenshot => None,
            ObserveMode::Tree | ObserveMode::TreeAndScreenshot => Some(false),
            ObserveMode::Diff | ObserveMode::DiffAndScreenshot => Some(true),
        }
    }

    fn screenshot(self) -> bool {
        matches!(
            self,
            ObserveMode::Screenshot | ObserveMode::TreeAndScreenshot | ObserveMode::DiffAndScreenshot
        )
    }
}

/// What a step did to the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StepEffect {
    /// The UI changed and then went quiet.
    Changed,
    /// Nothing changed. The actions probably had no effect: retrying them blindly is
    /// unlikely to help.
    NoChange,
    /// The UI changed and was still changing when the settle timeout ran out (a video, a
    /// spinner, a long load).
    Unsettled,
    /// The kill switch stopped the step. The observation was skipped.
    Cancelled,
    /// It could not be told: the screen cannot be watched (no Screen Recording permission, or
    /// a daemon that only reports "stable") and no text observation was asked for to compare.
    Unknown,
}

/// Where the time of a step went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StepTimings {
    /// Before acting: bringing event sources up to date and capturing the reference frame.
    pub prepare: Duration,
    /// Performing the actions. Inside a daemon, the sum it reports per action.
    pub act: Duration,
    /// Waiting for the UI to settle.
    pub settle: Duration,
    /// Reading the accessibility tree (and OCR, when the observation needs it), numbering
    /// and rendering.
    pub observe: Duration,
    /// Capturing (when the settle left no frame) and encoding the screenshot.
    pub encode: Duration,
    /// For a step run inside a daemon: the part of the round trip that was not acting or
    /// waiting — the socket, the capture, and getting the pixels across. Zero otherwise.
    pub transport: Duration,
    /// The whole step.
    pub total: Duration,
}

/// The action of a step that failed, and why.
#[derive(Debug)]
pub struct StepFailure {
    /// Index of the failed action in the batch. Later actions were not attempted.
    pub index: usize,
    /// What went wrong: the backend's error, or the policy's refusal.
    pub error: Error,
}

/// The result of [`Computer::step`]: what the actions did, what the UI looks like now, and
/// how long each phase took.
#[derive(Debug)]
#[non_exhaustive]
pub struct StepResult {
    /// What the actions did to the UI, judged from the moment before they ran.
    /// [`nothing_changed`](Self::nothing_changed) is the case worth branching on. (`text`, in
    /// a diff mode, is relative to the previous step's observation instead, so it can list
    /// changes that happened between the steps even when this step caused none.)
    pub effect: StepEffect,
    /// How many actions were performed.
    pub performed: usize,
    /// The action that failed, if one did. The step still settles and observes, so the
    /// caller sees the state the failure left behind.
    pub failure: Option<StepFailure>,
    /// The UI as text, per the [`ObserveMode`]: `text.full` says whether it is the whole
    /// outline or a delta. For a step that changed nothing in a diff mode it is the single
    /// line `no changes`.
    pub text: Option<TurnText>,
    /// The observation behind `text`, with marks whose numbers are stable across steps:
    /// an element keeps its number for as long as it stays on screen, and
    /// [`Computer::click_mark`] refers to these numbers.
    pub observation: Option<Arc<Observation>>,
    /// The settled screen, when the mode asks for one and it could be captured.
    pub screenshot: Option<Screenshot>,
    /// Bounding box of what changed on screen, in global points, as far as the settle saw.
    pub changed_bounds: Option<Rect>,
    /// Bounding box of what the window server reported as redrawn since the actions began,
    /// when frame notifications are live and carried dirty rectangles.
    pub dirty_bounds: Option<Rect>,
    /// Frames sampled while settling.
    pub frames: u32,
    /// The settle slept on frame notifications instead of polling the screen.
    pub event_driven: bool,
    /// The actions, the wait and the capture ran inside a daemon, in one round trip.
    pub server_side: bool,
    /// What could not be done, and why (a missing permission, a frame that went away).
    pub notes: Vec<String>,
    /// Where the time went.
    pub timings: StepTimings,
}

impl StepResult {
    /// The actions had no effect on the UI: the screen did not change, or (when the screen
    /// cannot be watched) the observation is identical to the previous one.
    pub fn nothing_changed(&self) -> bool {
        self.effect == StepEffect::NoChange
    }

    /// Every action was performed.
    pub fn is_ok(&self) -> bool {
        self.failure.is_none() && self.effect != StepEffect::Cancelled
    }
}

/// What a settle looks at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Watching {
    /// Whatever the computer captures by default.
    Screen,
    /// One rectangle of it.
    Region(Rect),
    /// One window's own contents, visible or covered.
    Window(WindowId),
}

/// Everything that distinguishes one kind of step from another.
pub(crate) struct StepPlan<'a> {
    pub actions: &'a [Action],
    pub mode: ObserveMode,
    pub settle: &'a SettleOptions,
    pub watching: Watching,
    /// Keeps the marks stable from step to step.
    pub turns: &'a Mutex<Turns>,
    /// Performs one action.
    pub perform: &'a dyn Fn(&Action) -> Result<()>,
    /// Remember the observation as the computer's "last observation".
    pub remember: bool,
}

const NO_CHANGES: &str = "no changes\n";

/// The memory between steps: the observer that keeps mark numbers stable, and the latest
/// observation ready to hand out again.
pub(crate) struct Turns {
    observer: Observer,
    latest: Option<Arc<Observation>>,
    /// The screen as it was when `latest` was observed, when it could be captured.
    seen: Option<cu_core::Frame>,
}

/// Whether two frames show exactly the same pixels in the same place.
fn same_pixels(a: &cu_core::Frame, b: &cu_core::Frame) -> bool {
    (a.width, a.height, a.stride, a.format) == (b.width, b.height, b.stride, b.format)
        && a.bounds == b.bounds
        && (Arc::ptr_eq(&a.data, &b.data) || a.data == b.data)
}

impl Turns {
    pub(crate) fn new(options: cu_observe::ObserveOptions) -> Self {
        Self { observer: Observer::new(options), latest: None, seen: None }
    }

    /// The observation of the most recent step.
    pub(crate) fn latest(&self) -> Option<Arc<Observation>> {
        self.latest.clone()
    }

    fn reset(&mut self) {
        self.observer.reset();
        self.latest = None;
        self.seen = None;
    }
}

impl Computer {
    /// One agent step: perform `actions` in order, wait for the UI to settle, and return what
    /// it looks like now — in one call, returning the moment the UI is stable.
    ///
    /// ```
    /// use computer_use::{Action, Computer, ObserveMode, Point};
    ///
    /// let computer = Computer::mock();
    /// // The first step has nothing to compare with: the text is the whole outline.
    /// let first = computer.step(&[], ObserveMode::Diff)?;
    /// assert!(first.text.as_ref().unwrap().full);
    ///
    /// // Marks keep their numbers from step to step, so "click 2" stays meaningful.
    /// let next = computer.step(&[Action::click(Point::new(340.0, 415.0))], ObserveMode::Diff)?;
    /// assert!(next.nothing_changed()); // the mock's screen does not react
    /// assert_eq!(next.text.unwrap().text, "no changes\n");
    /// println!("{:?}", next.timings);
    /// # Ok::<(), computer_use::core::Error>(())
    /// ```
    ///
    /// * **Act.** The actions go through the safety guard and the recording like any other.
    ///   If one fails the rest are skipped and the step carries on, so the result shows the
    ///   state the failure left behind ([`StepResult::failure`]).
    /// * **Settle.** As [`act`](Self::act): event-driven on the real machine, with the
    ///   computer's [settle options](crate::ComputerBuilder::settle). An empty batch just
    ///   settles — use it for the first observation, or to look again.
    /// * **Observe.** Per `mode`. Text comes from a stateful observer, so marks keep their
    ///   numbers across steps and [`ObserveMode::Diff`] sends only what changed. The
    ///   screenshot is the frame the settle ended on; nothing is captured twice.
    ///
    /// Connected to a daemon (and neither guarded nor recording locally), the actions, the
    /// wait and the capture run inside the daemon in a single round trip
    /// ([`StepResult::server_side`]); the daemon's wait is "the frame has been stable", so
    /// whether anything changed is judged from the text observation.
    ///
    /// `Err` means the step did not start (the kill switch was already tripped) or, for a
    /// step run inside a daemon, that the round trip itself failed. Everything else is
    /// reported in the result.
    pub fn step(&self, actions: &[Action], mode: ObserveMode) -> Result<StepResult> {
        self.step_with(actions, mode, &self.inner.settle)
    }

    /// [`step`](Self::step) with explicit settle options.
    pub fn step_with(
        &self,
        actions: &[Action],
        mode: ObserveMode,
        settle: &SettleOptions,
    ) -> Result<StepResult> {
        #[cfg(all(feature = "daemon", any(unix, windows)))]
        if let Some(client) = self.server_side_client() {
            return self.step_in_daemon(&client, actions, mode, settle);
        }
        let perform = |action: &Action| self.inner.backend.perform(action);
        self.run_step(StepPlan {
            actions,
            mode,
            settle,
            watching: Watching::Screen,
            turns: &self.inner.turns,
            perform: &perform,
            remember: true,
        })
    }

    /// Forget the previous step's observation: the next step's text is a full outline and
    /// numbering starts over. Call this when the agent's context is cleared, since the old
    /// numbers then mean nothing to it.
    pub fn reset_steps(&self) {
        lock(&self.inner.turns).reset();
    }

    fn kill_switch_tripped(&self) -> bool {
        #[cfg(feature = "safety")]
        if self.inner.guard.as_ref().is_some_and(|guard| guard.abort_handle().is_aborted()) {
            return true;
        }
        #[cfg(feature = "wait")]
        if self.inner.waiter.abort_signal().is_aborted() {
            return true;
        }
        false
    }

    pub(crate) fn capture_for(&self, watching: Watching) -> CaptureOptions {
        match watching {
            Watching::Window(window) => {
                CaptureOptions { target: CaptureTarget::Window(window), ..self.fresh_capture() }
            }
            Watching::Screen | Watching::Region(_) => self.fresh_capture(),
        }
    }

    pub(crate) fn run_step(&self, plan: StepPlan<'_>) -> Result<StepResult> {
        let started = Instant::now();
        // Subscribe before acting, so the change the actions cause is announced.
        self.sync_events();
        if self.kill_switch_tripped() {
            return Err(Error::Cancelled("the kill switch is tripped".into()));
        }
        let mut timings = StepTimings::default();
        let mut notes = Vec::new();
        let capture = self.capture_for(plan.watching);
        let baseline = if plan.actions.is_empty() { None } else { self.capture(&capture).ok() };
        self.inner.events.dirty_mark();
        timings.prepare = started.elapsed();

        let acting = Instant::now();
        let mut performed = 0;
        let mut failure = None;
        for (index, action) in plan.actions.iter().enumerate() {
            match (plan.perform)(action) {
                Ok(()) => performed += 1,
                Err(error) => {
                    failure = Some(StepFailure { index, error });
                    break;
                }
            }
        }
        timings.act = acting.elapsed();

        let cancelled = self.kill_switch_tripped()
            || matches!(&failure, Some(StepFailure { error: Error::Cancelled(_), .. }));
        if cancelled {
            timings.total = started.elapsed();
            return Ok(StepResult {
                effect: StepEffect::Cancelled,
                performed,
                failure,
                text: None,
                observation: None,
                screenshot: None,
                changed_bounds: None,
                dirty_bounds: None,
                frames: 0,
                event_driven: false,
                server_side: false,
                notes,
                timings,
            });
        }

        let settling = Instant::now();
        // A window is watched through its own capture, which is polled.
        let event_driven = !matches!(plan.watching, Watching::Window(_)) && self.inner.events.screen_live();
        let settled = self.settle_from(baseline, plan.settle, performed > 0, plan.watching);
        timings.settle = settling.elapsed();
        let settled = match settled {
            Ok(settled) => Some(settled),
            Err(e) => {
                notes.push(format!("the screen could not be watched while settling: {e}"));
                None
            }
        };
        let dirty = self.inner.events.dirty_since_mark();
        let mut effect = match &settled {
            _ if self.kill_switch_tripped() => StepEffect::Cancelled,
            Some(Settled { frame: None, .. }) | None => StepEffect::Unknown,
            Some(s) if !s.changed => StepEffect::NoChange,
            Some(s) if s.settled => StepEffect::Changed,
            Some(_) => StepEffect::Unsettled,
        };

        let mut text = None;
        let mut observation = None;
        if effect != StepEffect::Cancelled {
            if let Some(diff) = plan.mode.text() {
                let observing = Instant::now();
                let frame = settled.as_ref().and_then(|s| s.frame.as_ref());
                let (turn, seen) = self.observe_step(plan.turns, plan.remember, diff, &mut effect, frame);
                text = Some(turn);
                observation = Some(seen);
                timings.observe = observing.elapsed();
            }
        }

        let mut screenshot = None;
        if plan.mode.screenshot() && effect != StepEffect::Cancelled {
            let encoding = Instant::now();
            let frame = match settled.as_ref().and_then(|s| s.frame.clone()) {
                Some(frame) => Ok(frame),
                None => self.capture(&capture),
            };
            match frame.and_then(|frame| self.encode(frame, &self.inner.encode)) {
                Ok(shot) => screenshot = Some(shot),
                Err(e) => notes.push(format!("no screenshot: {e}")),
            }
            timings.encode = encoding.elapsed();
        }

        timings.total = started.elapsed();
        Ok(StepResult {
            effect,
            performed,
            failure,
            text,
            observation,
            screenshot,
            changed_bounds: settled.as_ref().and_then(|s| s.changed_bounds),
            dirty_bounds: dirty.bounds,
            frames: settled.as_ref().map_or(0, |s| s.frames),
            event_driven,
            server_side: false,
            notes,
            timings,
        })
    }

    /// The text half of a step. Refines an [`StepEffect::Unknown`] from what the observation
    /// shows, and skips the observation altogether when a one-line delta is all that was
    /// asked for and the screen is pixel for pixel what it was at the previous observation.
    /// `frame` is the screen the step settled on.
    fn observe_step(
        &self,
        turns: &Mutex<Turns>,
        remember: bool,
        diff: bool,
        effect: &mut StepEffect,
        frame: Option<&cu_core::Frame>,
    ) -> (TurnText, Arc<Observation>) {
        let render = RenderOptions::new(Format::Outline);
        let mut turns = lock(turns);
        // "Nothing changed during this step" is not enough: something may have changed
        // between the steps. The outline the agent holds is still right only if the screen
        // now is the screen it was read from.
        let unchanged_since_seen = *effect == StepEffect::NoChange
            && matches!((frame, &turns.seen), (Some(now), Some(then)) if same_pixels(now, then));
        if let (true, true, Some(previous)) = (diff, unchanged_since_seen, turns.latest()) {
            let turn = TurnText {
                tokens: render.estimator.estimate(NO_CHANGES),
                text: NO_CHANGES.to_string(),
                full: false,
            };
            return (turn, previous);
        }
        turns.observer.observe(&self.inner.backend);
        if *effect == StepEffect::Unknown {
            // The screen could not be watched; the observation can still tell.
            if let Some(delta) = turns.observer.delta() {
                *effect = if delta.is_empty() { StepEffect::NoChange } else { StepEffect::Changed };
            }
        }
        let turn = if diff {
            turns.observer.render_last(&render)
        } else {
            let full = turns.observer.last().map(|seen| seen.render(&render));
            full.map_or_else(
                || TurnText { text: String::new(), tokens: 0, full: true },
                |full| TurnText { text: full.text, tokens: full.tokens, full: true },
            )
        };
        let seen = Arc::new(turns.observer.last().cloned().unwrap_or_default());
        turns.latest = Some(seen.clone());
        turns.seen = frame.cloned();
        if remember {
            *lock(&self.inner.last_observation) = Some(seen.clone());
        }
        (turn, seen)
    }
}

// ------------------------------------------------------------------- in a daemon

#[cfg(all(feature = "daemon", any(unix, windows)))]
impl Computer {
    /// The daemon connection, when a step can run inside the daemon: nothing wraps the
    /// backend on this side (a guard or a recording must see every action), and the daemon
    /// offers `act_and_observe`.
    fn server_side_client(&self) -> Option<Arc<cu_daemon::Client>> {
        let client = self.inner.client.as_ref()?;
        let direct = !self.is_guarded() && !self.is_recording();
        (direct && client.has_capability(cu_daemon::proto::capability::ACT_AND_OBSERVE))
            .then(|| client.clone())
    }

    fn step_in_daemon(
        &self,
        client: &cu_daemon::Client,
        actions: &[Action],
        mode: ObserveMode,
        settle: &SettleOptions,
    ) -> Result<StepResult> {
        use cu_daemon::proto::{ActAndObserve, Condition, Transport};

        let started = Instant::now();
        let mut timings = StepTimings::default();
        let mut notes = Vec::new();
        let millis = |d: Duration| u32::try_from(d.as_millis()).unwrap_or(u32::MAX);
        let request = ActAndObserve {
            actions: actions.to_vec(),
            stop_on_error: true,
            until: Some(Condition::FrameStable {
                quiet_ms: millis(settle.quiet).max(1),
                capture: self.fresh_capture(),
            }),
            timeout_ms: millis(settle.timeout).max(1),
            poll_ms: 0,
            capture: mode.screenshot().then(|| self.fresh_capture()),
            transport: Transport::Auto,
        };
        let (reply, view) = client.act_and_observe(request)?;
        let round_trip = started.elapsed();

        let performed = reply.batch.completed as usize;
        let failure = reply
            .batch
            .first_error()
            .map(|(index, wire)| StepFailure { index, error: wire.clone().into_error() });
        timings.act = Duration::from_micros(reply.batch.steps.iter().map(|s| s.elapsed_us).sum());
        timings.settle = Duration::from_micros(reply.wait.map_or(0, |w| w.waited_us));
        timings.transport = round_trip.saturating_sub(timings.act + timings.settle);

        let stopped = matches!(reply.batch.aborted.as_deref(), Some("kill_switch" | "cancelled"));
        let mut effect = match reply.wait {
            _ if stopped => StepEffect::Cancelled,
            Some(wait) if !wait.met => StepEffect::Unsettled,
            // "Stable" does not say whether anything changed first.
            _ => StepEffect::Unknown,
        };

        let mut text = None;
        let mut observation = None;
        if effect != StepEffect::Cancelled {
            if let Some(diff) = mode.text() {
                let observing = Instant::now();
                let settled_or_not = effect;
                let (turn, seen) = self.observe_step(&self.inner.turns, true, diff, &mut effect, None);
                if settled_or_not == StepEffect::Unsettled {
                    effect = StepEffect::Unsettled;
                }
                text = Some(turn);
                observation = Some(seen);
                timings.observe = observing.elapsed();
            }
        }

        let mut screenshot = None;
        if mode.screenshot() && effect != StepEffect::Cancelled {
            let encoding = Instant::now();
            let frame: Result<cu_core::Frame> = match view.map(|view| view.to_frame()) {
                Some(Ok(Some(frame))) => Ok(frame),
                Some(Err(e)) => Err(e),
                // Not delivered, or its shared slot was recycled already: ask again.
                Some(Ok(None)) | None => self.capture(&self.fresh_capture()),
            };
            match frame.and_then(|frame| self.encode(frame, &self.inner.encode)) {
                Ok(shot) => screenshot = Some(shot),
                Err(e) => notes.push(format!("no screenshot: {e}")),
            }
            timings.encode = encoding.elapsed();
        }

        timings.total = started.elapsed();
        Ok(StepResult {
            effect,
            performed,
            failure,
            text,
            observation,
            screenshot,
            changed_bounds: None,
            dirty_bounds: None,
            frames: reply.wait.map_or(0, |w| w.checks),
            event_driven: false,
            server_side: true,
            notes,
            timings,
        })
    }
}
