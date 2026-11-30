//! Runs lowered tool calls against a [`Backend`] and produces observations.
//!
//! The provider modules add the `execute_*` entry points that parse a provider tool call, run
//! it here, and shape the result the way that provider expects.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cu_core::{
    Action, Backend, CaptureOptions, CaptureTarget, DisplayId, Error, Frame, Key, MouseButton, Result,
};

use crate::image::{self, EncodedImage, ImageEncoder, PixelRect, PngEncoder, RgbImage};
use crate::keys::{modifiers_of, KeyOptions};
use crate::ops::{InputTuning, Op};
use crate::scale::{CoordMap, ImageSize, ScalePolicy};

/// How long to let the UI react after input before taking the screenshot the model will see.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Settle {
    /// Capture immediately.
    None,
    /// Sleep a fixed time.
    Fixed(Duration),
    /// Poll small captures until the screen stops changing.
    UntilStable {
        /// Time between polls.
        poll: Duration,
        /// Consecutive unchanged comparisons required.
        quiet_polls: u32,
        /// Give up waiting after this long and capture anyway.
        timeout: Duration,
        /// Fraction of sampled pixels allowed to differ and still count as unchanged (a
        /// blinking caret or a clock should not hold the agent up).
        threshold: f32,
    },
    /// Return the moment the screen has been quiet for `quiet` (with the `wait` feature,
    /// through cu-wait: adaptive polling, carets and spinners written off as noise,
    /// event-driven with a [`Executor::with_change_hub`] hub). Input is compared against a
    /// frame captured just before it, so the settle can say whether the action had any visible
    /// effect at all ([`Effect`], on [`Observation::effect`]); if nothing changes within
    /// `reaction` it stops waiting and reports [`Effect::NoChange`].
    ///
    /// Without the `wait` feature this runs the [`UntilStable`](Settle::UntilStable) loop with
    /// polls of `quiet / 2` and reports no effect.
    Adaptive {
        /// How long the screen must show no change.
        quiet: Duration,
        /// How long to wait for a change to begin before concluding there will be none.
        reaction: Duration,
        /// Give up after this long and capture anyway.
        timeout: Duration,
    },
}

impl Settle {
    /// The default with the `wait` feature: quiet for 100 ms, 250 ms to start reacting, at most
    /// 2.5 s.
    pub const ADAPTIVE: Settle = Settle::Adaptive {
        quiet: Duration::from_millis(100),
        reaction: Duration::from_millis(250),
        timeout: Duration::from_millis(2500),
    };

    /// The fixed-interval poll this crate used before cu-wait (and still uses without the
    /// `wait` feature): 60 ms polls, two quiet polls in a row, at most 2.5 s.
    pub const POLL: Settle = Settle::UntilStable {
        poll: Duration::from_millis(60),
        quiet_polls: 2,
        timeout: Duration::from_millis(2500),
        threshold: 0.002,
    };
}

impl Default for Settle {
    /// [`Settle::ADAPTIVE`] with the `wait` feature, [`Settle::POLL`] without it.
    fn default() -> Self {
        if cfg!(feature = "wait") {
            Settle::ADAPTIVE
        } else {
            Settle::POLL
        }
    }
}

/// What the input since the previous observation did to the screen, as judged by an
/// [`Settle::Adaptive`] settle (`wait` feature).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Effect {
    /// Nothing visibly changed within the reaction window: the action probably had no effect,
    /// and repeating it blindly is unlikely to help.
    NoChange,
    /// The screen changed and then went quiet.
    Settled,
    /// The screen changed and was still changing at the settle's timeout.
    Unsettled,
}

impl Effect {
    /// The short sentence shown to the model where the provider allows text.
    pub fn text(self) -> &'static str {
        match self {
            Effect::NoChange => "No visible change.",
            Effect::Settled => "Screen changed.",
            Effect::Unsettled => "Screen still changing.",
        }
    }
}

/// Executor settings. `Default` suits Anthropic's current models on the main display; use
/// the provider constructors for the others.
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutorConfig {
    /// Image constraints of the model that will see the screenshots.
    pub policy: ScalePolicy,
    /// What to capture. Model coordinates are relative to this target.
    pub target: CaptureTarget,
    /// Draw the cursor into screenshots.
    pub show_cursor: bool,
    pub settle: Settle,
    /// Upper bound on any single model-requested wait or key hold.
    pub max_wait: Duration,
    /// Keep an in-memory thumbnail (this long edge) with each observation so an agent loop can
    /// later swap old screenshots for small ones without decoding PNGs.
    pub thumbnail_long_edge: Option<u32>,
    /// Attach a fresh screenshot to the last result of a turn that did not end with one
    /// (Anthropic: saves the model a round trip, as its docs suggest).
    pub screenshot_after_actions: bool,
    pub tuning: InputTuning,
    pub keys: KeyOptions,
    /// Largest base64 payload any one image may have. A screenshot or zoom image that encodes
    /// larger is shrunk and re-encoded (and the coordinate map follows), so a request is never
    /// rejected for one oversized image. The default, 5 MiB, is the strictest documented
    /// per-image limit (Anthropic on Amazon Bedrock); see `PROVIDERS.md`.
    pub max_image_base64_bytes: usize,
    /// When a screenshot is pixel-identical to the previous one sent, say so instead of sending
    /// it again, where the provider allows a text answer (Anthropic, Gemini; OpenAI always
    /// needs the image). Saves the image tokens, the encode, and the upload of the same image
    /// on every later turn. On by default.
    pub skip_unchanged: bool,
    /// When only part of the screen changed since the previous screenshot, send just that
    /// region (with a note giving its position in full-screenshot pixels) to providers whose
    /// coordinates stay in full-screenshot space after a partial image (Anthropic). Opt-in:
    /// the model then has to combine the crop with its memory of the earlier screenshot.
    pub send_changed_region: bool,
    /// The largest changed region, as a fraction of the screenshot's area, still sent as a crop
    /// under [`send_changed_region`](Self::send_changed_region).
    pub max_region_fraction: f32,
    /// End a model-requested wait as soon as it has served its purpose (`wait` feature, with
    /// [`Settle::Adaptive`]): the moment the screen has changed and gone quiet again. A wait
    /// during which nothing changes, or the screen never stops changing, still lasts its full
    /// duration. Models ask for generous fixed waits; most of that time is spent looking at a
    /// screen that finished loading long ago. Key holds and pauses inside gestures are never
    /// shortened. On by default.
    pub adaptive_waits: bool,
    /// Capture and encode the observation while the last part of the settle's quiet period
    /// is still running, and keep it if the screen is the same when the period ends (`wait`
    /// feature, with [`Settle::Adaptive`]). The screenshot is identical to the one a serial
    /// settle-then-capture would produce; the turn is shorter by the capture and encode time.
    /// On by default.
    pub overlap_observation: bool,
    /// The longest gap between two looks at the screen while a settle waits for the UI to
    /// start reacting (the gap grows from a few milliseconds while nothing happens). Shorter
    /// notices a reaction sooner at the cost of more small captures.
    pub settle_poll_max: Duration,
}

impl Default for ExecutorConfig {
    fn default() -> Self {
        Self {
            policy: ScalePolicy::anthropic_high_res(),
            target: CaptureTarget::MainDisplay,
            show_cursor: true,
            settle: Settle::default(),
            max_wait: Duration::from_secs(30),
            thumbnail_long_edge: None,
            screenshot_after_actions: true,
            tuning: InputTuning::default(),
            keys: KeyOptions::default(),
            max_image_base64_bytes: DEFAULT_MAX_IMAGE_BASE64_BYTES,
            skip_unchanged: true,
            send_changed_region: false,
            max_region_fraction: 0.4,
            adaptive_waits: true,
            overlap_observation: true,
            settle_poll_max: Duration::from_millis(24),
        }
    }
}

/// Default for [`ExecutorConfig::max_image_base64_bytes`]: 5 MiB.
pub const DEFAULT_MAX_IMAGE_BASE64_BYTES: usize = 5 * 1024 * 1024;

impl ExecutorConfig {
    /// Defaults with a specific image policy.
    pub fn with_policy(policy: ScalePolicy) -> Self {
        Self { policy, ..Self::default() }
    }

    /// Drive a specific display instead of the main one.
    pub fn on_display(mut self, display: DisplayId) -> Self {
        self.target = CaptureTarget::Display(display);
        self
    }
}

/// A screenshot as sent to the model, with the mapping needed to interpret its answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    /// The full screenshot. Always present, even when [`change`](Self::change) says the screen
    /// did not change (it is then the previous image again, without re-encoding).
    pub image: EncodedImage,
    pub map: CoordMap,
    /// Present when [`ExecutorConfig::thumbnail_long_edge`] is set.
    pub thumbnail: Option<Arc<RgbImage>>,
    /// How this screenshot compares with the previous one this executor produced.
    pub change: ScreenChange,
    /// What the input before this screenshot did to the screen, when an
    /// [`Settle::Adaptive`] settle judged it (`None` when no input preceded it, settling is
    /// another strategy, or the `wait` feature is off).
    pub effect: Option<Effect>,
}

/// How a screenshot compares with the previous one sent to the model.
#[derive(Debug, Clone, PartialEq)]
pub enum ScreenChange {
    /// No earlier screenshot to compare with, or a different size or region.
    New,
    /// Something changed; `region` is the bounding box of the changed pixels (in screenshot
    /// pixels) and `image` holds just that region when
    /// [`ExecutorConfig::send_changed_region`] is on and the region is small enough.
    Changed { region: PixelRect, image: Option<EncodedImage> },
    /// Pixel-identical to the previous screenshot.
    Unchanged,
}

impl ScreenChange {
    pub fn is_unchanged(&self) -> bool {
        matches!(self, ScreenChange::Unchanged)
    }
}

/// Text sent instead of an image when [`ExecutorConfig::skip_unchanged`] applies.
pub const UNCHANGED_TEXT: &str = "The screen has not changed since the previous screenshot.";

/// The note sent with a changed-region crop.
pub fn region_text(region: &PixelRect) -> String {
    format!(
        "Only the region from ({}, {}) to ({}, {}) changed since the previous screenshot; the image \
         shows just that region at the same scale. Coordinates are still in full-screenshot pixels.",
        region.x,
        region.y,
        region.x + region.width,
        region.y + region.height
    )
}

/// Something an [`Op`] produced for the model.
#[derive(Debug, Clone, PartialEq)]
pub enum Produced {
    Screenshot(Observation),
    Zoom(EncodedImage),
    /// Cursor position in model coordinates.
    Cursor {
        x: u32,
        y: u32,
    },
}

type Sleeper = Arc<dyn Fn(Duration) + Send + Sync>;

/// A screenshot scaled, compared and encoded, not yet adopted as the current one.
struct Prepared {
    bounds: cu_core::Rect,
    rgb: Arc<RgbImage>,
    encoded: EncodedImage,
    /// Against the previous screenshot sent; a changed region carries no crop yet.
    change: ScreenChange,
}

/// Executes tool calls against a backend. One executor drives one capture target; keep it for
/// the whole conversation so coordinates are interpreted against the screenshot the model saw.
#[derive(Clone)]
pub struct Executor {
    backend: Backend,
    pub(crate) config: ExecutorConfig,
    encoder: Arc<dyn ImageEncoder>,
    sleeper: Sleeper,
    map: Option<CoordMap>,
    /// Input has happened since the last settle.
    dirty: bool,
    /// Keys pressed by `KeyDown` actions and not yet released (Gemini `key_down`).
    held_keys: Vec<Key>,
    /// Buttons pressed by `MouseDown` actions and not yet released (`left_mouse_down`).
    held_buttons: Vec<MouseButton>,
    /// Checked during sleeps; set by an agent's interrupt handle.
    interrupt: Option<Arc<AtomicBool>>,
    /// The last screenshot sent, for change detection.
    last_sent: Option<(Arc<RgbImage>, EncodedImage, CoordMap)>,
    /// Inside a turn whose screenshot is taken once at the end ([`Executor::begin_turn`]).
    pub(crate) batching: bool,
    /// Call ids of results built without their screenshot during this turn.
    pub(crate) pending_screenshots: Vec<String>,
    /// `with_sleeper` was used: settles then run on a clock that sleeps through it.
    custom_sleeper: bool,
    /// A host-supplied waiter (event sources, clock) for settles and condition waits.
    #[cfg(feature = "wait")]
    waiter: Option<cu_wait::Waiter>,
    /// The screen just before the first input since the last settle.
    #[cfg(feature = "wait")]
    baseline: Option<Frame>,
    /// The effect the last settle found, until an observation takes it.
    last_effect: Option<Effect>,
    /// Vetoes, confirms and audits model-chosen actions.
    pub(crate) gate: Option<Arc<dyn crate::gate::ActionGate>>,
    /// Name of the tool call being executed, for the gate.
    pub(crate) call_name: String,
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor")
            .field("config", &self.config)
            .field("map", &self.map)
            .finish_non_exhaustive()
    }
}

impl Executor {
    pub fn new(backend: Backend, config: ExecutorConfig) -> Self {
        Self {
            backend,
            config,
            encoder: Arc::new(PngEncoder::default()),
            sleeper: Arc::new(std::thread::sleep),
            map: None,
            dirty: false,
            held_keys: Vec::new(),
            held_buttons: Vec::new(),
            interrupt: None,
            last_sent: None,
            batching: false,
            pending_screenshots: Vec::new(),
            custom_sleeper: false,
            #[cfg(feature = "wait")]
            waiter: None,
            #[cfg(feature = "wait")]
            baseline: None,
            last_effect: None,
            gate: None,
            call_name: String::new(),
        }
    }

    /// Run settles and condition waits through `waiter` (its event sources and clock)
    /// instead of a polling one over this executor's backend. The executor's interrupt flag,
    /// when set, replaces the waiter's abort signal.
    #[cfg(feature = "wait")]
    pub fn with_waiter(mut self, waiter: cu_wait::Waiter) -> Self {
        self.waiter = Some(waiter);
        self
    }

    /// Like [`with_waiter`](Self::with_waiter) with a waiter over this executor's backend
    /// that watches `hub`, making settles event-driven for the kinds of change its sources
    /// push.
    #[cfg(feature = "wait")]
    pub fn with_change_hub(self, hub: Arc<cu_wait::ChangeHub>) -> Self {
        let waiter = cu_wait::Waiter::new(self.backend.clone()).with_hub(hub);
        self.with_waiter(waiter)
    }

    /// The waiter settles and waits run through: the host's, or a polling one over the
    /// backend (on a clock driven by the sleeper when [`with_sleeper`](Self::with_sleeper)
    /// replaced it), aborted by the interrupt flag.
    #[cfg(feature = "wait")]
    pub fn waiter(&self) -> cu_wait::Waiter {
        let mut waiter = match &self.waiter {
            Some(w) => w.clone(),
            None => {
                let w = cu_wait::Waiter::new(self.backend.clone());
                if self.custom_sleeper {
                    w.with_clock(Arc::new(crate::wait::SleeperClock::new(self.sleeper.clone())))
                } else {
                    w
                }
            }
        };
        if let Some(flag) = &self.interrupt {
            waiter = waiter.with_abort(cu_wait::AbortSignal::from_flag(flag.clone()));
        }
        waiter
    }

    /// What the last settle found the input before it did to the screen, if it was judged.
    pub fn last_effect(&self) -> Option<Effect> {
        self.last_effect
    }

    /// Abort model-requested waits and holds (with [`Error::Cancelled`]) as soon as `flag` is
    /// set. [`crate::Agent`] passes its interrupt handle here.
    pub fn with_interrupt(mut self, flag: Arc<AtomicBool>) -> Self {
        self.interrupt = Some(flag);
        self
    }

    /// See [`with_interrupt`](Self::with_interrupt).
    pub fn set_interrupt(&mut self, flag: Option<Arc<AtomicBool>>) {
        self.interrupt = flag;
    }

    pub(crate) fn pause_for(&self, d: Duration) -> Result<()> {
        self.pause(d)
    }

    /// Sleep through the sleeper, in slices that notice an interrupt.
    fn pause(&self, d: Duration) -> Result<()> {
        let Some(flag) = &self.interrupt else {
            (self.sleeper)(d);
            return Ok(());
        };
        const SLICE: Duration = Duration::from_millis(100);
        let mut left = d;
        loop {
            if flag.load(Ordering::Relaxed) {
                return Err(Error::Cancelled("interrupted".into()));
            }
            if left.is_zero() {
                return Ok(());
            }
            let step = left.min(SLICE);
            (self.sleeper)(step);
            left -= step;
        }
    }

    /// Keys and mouse buttons a model pressed in one call and has not released yet (Gemini
    /// `key_down` / `mouse_down`, Anthropic `left_mouse_down`).
    pub fn held_input(&self) -> (&[Key], &[MouseButton]) {
        (&self.held_keys, &self.held_buttons)
    }

    /// Release everything the model left held, newest first, then ask the driver to release
    /// anything else ([`cu_core::InputDriver::release_all`]). Every release is attempted even
    /// if one fails; the first error is returned. The agent loop calls this whenever a run
    /// ends, so an interrupted or failed run never leaves a key or button down.
    pub fn release_held(&mut self) -> Result<()> {
        let mut result = Ok(());
        let input = self.backend.input.clone();
        if !self.held_buttons.is_empty() {
            let at = input.cursor_position();
            for button in std::mem::take(&mut self.held_buttons).into_iter().rev() {
                let released = match at {
                    Ok(p) => input.mouse_up(p, button, 1, cu_core::Modifiers::NONE),
                    Err(ref e) => Err(Error::other(e.to_string())),
                };
                if result.is_ok() {
                    result = released;
                }
            }
        }
        while let Some(key) = self.held_keys.pop() {
            let released = input.key_up(key, modifiers_of(&self.held_keys));
            if result.is_ok() {
                result = released;
            }
        }
        let all = input.release_all();
        if result.is_ok() {
            result = all;
        }
        result
    }

    fn track(&mut self, action: &Action) {
        match action {
            Action::KeyDown { key } if !self.held_keys.contains(key) => self.held_keys.push(*key),
            Action::KeyUp { key } => self.held_keys.retain(|k| k != key),
            Action::MouseDown { button, .. } if !self.held_buttons.contains(button) => {
                self.held_buttons.push(*button)
            }
            Action::MouseUp { button, .. } => self.held_buttons.retain(|b| b != button),
            _ => {}
        }
    }

    /// Start a turn: until [`finish_turn`](Self::finish_turn), OpenAI and Gemini results are
    /// built without a screenshot, and one screenshot taken at the end is shared by all of them
    /// (as the providers' own reference loops do). Saves a capture and an encode per extra call.
    pub fn begin_turn(&mut self) {
        self.batching = true;
    }

    /// Note that something changed the screen outside [`run`](Self::run) (fast tools, the
    /// application), so the next observation settles first.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Replace the built-in PNG encoder.
    pub fn with_encoder(mut self, encoder: Arc<dyn ImageEncoder>) -> Self {
        self.encoder = encoder;
        self
    }

    /// Replace `std::thread::sleep` (tests; cooperative runtimes).
    pub fn with_sleeper(mut self, sleeper: impl Fn(Duration) + Send + Sync + 'static) -> Self {
        self.sleeper = Arc::new(sleeper);
        self.custom_sleeper = true;
        self
    }

    pub fn backend(&self) -> &Backend {
        &self.backend
    }

    pub fn config(&self) -> &ExecutorConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut ExecutorConfig {
        &mut self.config
    }

    fn capture(&self, max_dimension: Option<u32>, show_cursor: bool) -> Result<Frame> {
        let frame = self.backend.screen.capture(&CaptureOptions {
            target: self.config.target,
            max_dimension,
            show_cursor,
            max_age_ms: 0,
        })?;
        if frame.width == 0 || frame.height == 0 || frame.bounds.is_empty() {
            return Err(Error::other("capture returned an empty frame"));
        }
        Ok(frame)
    }

    fn sent_size(&self, frame: &Frame) -> ImageSize {
        self.config.policy.target_for(ImageSize::new(frame.width, frame.height), frame.bounds)
    }

    /// The mapping for model pixel coordinates: that of the last screenshot, or — before any
    /// screenshot was taken — the one a screenshot taken now would have.
    pub fn coord_map(&mut self) -> Result<CoordMap> {
        if let Some(map) = self.map {
            return Ok(map);
        }
        let frame = self.capture(None, false)?;
        let map = CoordMap::pixels(frame.bounds, self.sent_size(&frame));
        self.map = Some(map);
        Ok(map)
    }

    /// The mapping for a normalized grid (Gemini) over the capture target.
    pub fn grid_map(&mut self, cells: u32) -> Result<CoordMap> {
        Ok(CoordMap::grid(self.coord_map()?.bounds, cells))
    }

    /// Note that input is about to happen. The first input since the last settle captures
    /// the screen as it is, so an adaptive settle can tell whether the input changed it.
    fn before_input(&mut self) {
        #[cfg(feature = "wait")]
        if !self.dirty && matches!(self.config.settle, Settle::Adaptive { .. }) {
            self.baseline = self.backend.screen.capture(&self.settle_capture()).ok();
        }
        self.dirty = true;
    }

    /// How settles sample the screen: small, and without the cursor (a pointer that moved is
    /// not a change the model asked for).
    #[cfg(feature = "wait")]
    fn settle_capture(&self) -> CaptureOptions {
        CaptureOptions {
            target: self.config.target,
            max_dimension: Some(512),
            show_cursor: false,
            max_age_ms: 0,
        }
    }

    #[cfg(feature = "wait")]
    fn settle_options(
        &self,
        quiet: Duration,
        reaction: Duration,
        timeout: Duration,
        baseline: Option<Frame>,
    ) -> cu_wait::SettleOptions {
        let poll = cu_wait::PollPolicy::default();
        cu_wait::SettleOptions {
            quiet,
            reaction_window: reaction,
            max_wait: timeout,
            capture: self.settle_capture(),
            crop_capture: false,
            baseline,
            poll: cu_wait::PollPolicy {
                max: self.config.settle_poll_max.max(poll.initial).min(poll.max),
                ..poll
            },
            ..cu_wait::SettleOptions::default()
        }
    }

    /// A model-requested wait of `d`. With [`ExecutorConfig::adaptive_waits`] it ends early
    /// once the screen has changed and settled; otherwise (or when the screen cannot be
    /// watched) it sleeps.
    fn wait(&mut self, d: Duration) -> Result<()> {
        let d = d.min(self.config.max_wait);
        #[cfg(feature = "wait")]
        if let (true, Settle::Adaptive { quiet, .. }) = (self.config.adaptive_waits, self.config.settle) {
            // After input this turn, the change to wait for may already be under way: judge
            // from the frame taken before that input. Otherwise from the screen as it is now.
            let pending = self.dirty.then(|| self.baseline.clone()).flatten();
            let judged = pending.is_some();
            let baseline = pending.or_else(|| self.backend.screen.capture(&self.settle_capture()).ok());
            if let Some(baseline) = baseline {
                // Nothing changing for the whole wait is not a reason to stop early, so the
                // reaction window is the wait itself.
                let options = self.settle_options(quiet.min(d), d, d, Some(baseline));
                if let Ok(report) = self.waiter().settle(&options) {
                    return match report.outcome {
                        cu_wait::SettleOutcome::Cancelled => Err(Error::Cancelled("interrupted".into())),
                        cu_wait::SettleOutcome::Stable => {
                            // The screen is settled: the observation that follows need not
                            // settle again, and can say what the wait saw.
                            let effect = crate::wait::effect(&report);
                            if judged || !self.dirty {
                                (self.dirty, self.baseline) = (false, None);
                                self.last_effect = effect;
                            }
                            Ok(())
                        }
                        _ => Ok(()),
                    };
                }
            }
        }
        self.pause(d)
    }

    /// Wait per the settle strategy if input happened since the last wait.
    pub fn settle(&mut self) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        self.last_effect = None;
        let strategy = match self.config.settle {
            #[cfg(not(feature = "wait"))]
            Settle::Adaptive { quiet, timeout, .. } => Settle::UntilStable {
                poll: (quiet / 2).max(Duration::from_millis(10)),
                quiet_polls: 2,
                timeout,
                threshold: 0.002,
            },
            other => other,
        };
        match strategy {
            Settle::None => {}
            Settle::Fixed(d) => {
                let _ = self.pause(d);
            }
            #[cfg(feature = "wait")]
            Settle::Adaptive { quiet, reaction, timeout } => {
                let baseline = self.baseline.take();
                let judged = baseline.is_some();
                let options = self.settle_options(quiet, reaction, timeout, baseline);
                if let Ok(report) = self.waiter().settle(&options) {
                    self.last_effect = crate::wait::effect(&report).filter(|_| judged);
                }
            }
            #[cfg(not(feature = "wait"))]
            Settle::Adaptive { .. } => unreachable!("mapped to UntilStable above"),
            Settle::UntilStable { poll, quiet_polls, timeout, threshold } => {
                let started = Instant::now();
                let mut waited = Duration::ZERO;
                let mut quiet = 0;
                let Ok(mut previous) = self.capture(Some(256), false) else { return };
                // `waited` counts requested sleeps so an injected no-op sleeper still terminates.
                while quiet < quiet_polls.max(1) && waited < timeout && started.elapsed() < timeout {
                    if self.pause(poll).is_err() {
                        return;
                    }
                    waited += poll.max(Duration::from_millis(1));
                    let Ok(next) = self.capture(Some(256), false) else { return };
                    if image::changed_fraction(&previous, &next, 48) <= threshold {
                        quiet += 1;
                    } else {
                        quiet = 0;
                    }
                    previous = next;
                }
            }
        }
    }

    /// Settle if needed, then capture, resize and encode a screenshot. Updates the coordinate
    /// map used for subsequent calls and compares the result with the previous screenshot
    /// ([`Observation::change`]).
    ///
    /// With [`ExecutorConfig::overlap_observation`] the capture and encode run inside the
    /// settle's quiet period instead of after it.
    pub fn observe(&mut self) -> Result<Observation> {
        #[cfg(feature = "wait")]
        if let Some(observation) = self.observe_overlapped()? {
            return Ok(observation);
        }
        self.settle();
        let effect = self.last_effect.take();
        let frame = self.capture(None, self.config.show_cursor)?;
        let prepared = self.prepare(frame)?;
        self.commit(prepared, effect)
    }

    /// Settle and observe with the two overlapped: wait out all but the last part of the
    /// quiet period, capture and encode during that part, then check that the screen is
    /// still what it was. `None` when overlapping does not apply (nothing to settle, another
    /// settle strategy, turned off).
    #[cfg(feature = "wait")]
    fn observe_overlapped(&mut self) -> Result<Option<Observation>> {
        use cu_wait::SettleOutcome;
        let Settle::Adaptive { quiet, reaction, timeout } = self.config.settle else { return Ok(None) };
        // The part of the quiet period given to the capture and encode. More than they take
        // buys nothing; the period as a whole is never shortened.
        let lead = (quiet / 2).min(Duration::from_millis(50));
        if !self.dirty || !self.config.overlap_observation || lead.is_zero() {
            return Ok(None);
        }
        self.dirty = false;
        self.last_effect = None;
        let baseline = self.baseline.take();
        let judged = baseline.is_some();
        let options = self.settle_options(quiet - lead, reaction, timeout, baseline);
        let waiter = self.waiter();
        let first = waiter.settle(&options);
        let serial = |executor: &mut Self, effect: Option<Effect>| -> Result<Option<Observation>> {
            let frame = executor.capture(None, executor.config.show_cursor)?;
            let prepared = executor.prepare(frame)?;
            executor.commit(prepared, effect).map(Some)
        };
        let first = match first {
            Ok(report) if report.outcome == SettleOutcome::Stable => report,
            // Timed out, cancelled or unwatchable: nothing to overlap with.
            Ok(report) => return serial(self, crate::wait::effect(&report).filter(|_| judged)),
            Err(_) => return serial(self, None),
        };
        // Time on the waiter's clock, which is the one the quiet period is measured on.
        let started = waiter.clock().now();
        let frame = self.capture(None, self.config.show_cursor)?;
        let prepared = self.prepare(frame)?;
        let spent = waiter.clock().now().saturating_sub(started);
        // The rest of the quiet period, judged against the frame the first part ended on.
        let left = timeout.saturating_sub(first.elapsed);
        // (After a reaction window in which nothing changed, the quiet period is long over
        // and one look is enough.)
        let owed = quiet.saturating_sub(first.quiet_for + spent);
        let check = self.settle_options(owed, Duration::ZERO, left, first.frame.clone());
        let mut changed = first.changed;
        let mut outcome = SettleOutcome::Stable;
        let mut keep = true;
        match waiter.settle(&check) {
            Ok(second) if second.changed => {
                // It moved again while we were encoding: that screenshot is stale. Wait for a
                // whole quiet period from here and capture afresh.
                changed = true;
                keep = false;
                let again = self.settle_options(
                    quiet,
                    Duration::ZERO,
                    left.saturating_sub(second.elapsed),
                    second.frame.clone(),
                );
                outcome = waiter.settle(&again).map_or(SettleOutcome::Timeout, |r| r.outcome);
            }
            Ok(second) => outcome = second.outcome,
            Err(_) => {}
        }
        let effect = match (outcome, changed) {
            (SettleOutcome::Cancelled, _) => None,
            (_, false) => Some(Effect::NoChange),
            (SettleOutcome::Stable, true) => Some(Effect::Settled),
            (_, true) => Some(Effect::Unsettled),
        }
        .filter(|_| judged);
        if keep {
            self.commit(prepared, effect).map(Some)
        } else {
            serial(self, effect)
        }
    }

    /// Scale, compare and encode a captured frame. Changes nothing in the executor, so the
    /// result can be thrown away.
    fn prepare(&self, frame: Frame) -> Result<Prepared> {
        let size = self.sent_size(&frame);
        let rgb = image::downscale(&frame, size);
        let change = self.compare(&rgb, frame.bounds);
        let (rgb, encoded) = match (&change, &self.last_sent) {
            // Identical pixels: reuse the previous encoding.
            (ScreenChange::Unchanged, Some((previous, image, _))) => (previous.clone(), image.clone()),
            _ => self.encode_within_limit(&frame, Arc::new(rgb))?,
        };
        Ok(Prepared { bounds: frame.bounds, rgb, encoded, change })
    }

    /// Make a prepared screenshot the current one: the coordinate map follows it and the next
    /// screenshot is compared with it.
    fn commit(&mut self, prepared: Prepared, effect: Option<Effect>) -> Result<Observation> {
        let Prepared { bounds, rgb, encoded, change } = prepared;
        let size = encoded.size;
        let map = CoordMap::pixels(bounds, size);
        self.map = Some(map);
        let change = match change {
            ScreenChange::Changed { region, .. } if size == rgb.size() => {
                let image = self.region_image(&rgb, &region)?;
                ScreenChange::Changed { region, image }
            }
            ScreenChange::Changed { .. } => ScreenChange::New,
            other => other,
        };
        let thumbnail = self.config.thumbnail_long_edge.filter(|edge| *edge > 0).map(|edge| {
            let long = size.width.max(size.height);
            if long <= edge {
                rgb.clone()
            } else {
                let scale = f64::from(edge) / f64::from(long);
                let t = ImageSize::new(
                    ((f64::from(size.width) * scale).round() as u32).max(1),
                    ((f64::from(size.height) * scale).round() as u32).max(1),
                );
                Arc::new(image::downscale_rgb(&rgb, t))
            }
        });
        self.last_sent = Some((rgb, encoded.clone(), map));
        Ok(Observation { image: encoded, map, thumbnail, change, effect })
    }

    /// Compare a freshly downscaled screenshot with the previous one sent.
    fn compare(&self, rgb: &RgbImage, bounds: cu_core::Rect) -> ScreenChange {
        let Some((previous, _, map)) = &self.last_sent else { return ScreenChange::New };
        if previous.size() != rgb.size() || map.bounds != bounds {
            return ScreenChange::New;
        }
        match image::changed_region(previous, rgb) {
            None => ScreenChange::Unchanged,
            Some(region) => ScreenChange::Changed { region, image: None },
        }
    }

    /// The crop sent for a changed region, when configured and small enough.
    fn region_image(&self, rgb: &RgbImage, region: &PixelRect) -> Result<Option<EncodedImage>> {
        let area = f64::from(region.width) * f64::from(region.height);
        let total = f64::from(rgb.width) * f64::from(rgb.height);
        if !self.config.send_changed_region || area > total * f64::from(self.config.max_region_fraction) {
            return Ok(None);
        }
        let crop = image::crop_rgb(rgb, region);
        let encoded = EncodedImage::encode(&crop, self.encoder.as_ref())?;
        Ok((encoded.base64.len() <= self.config.max_image_base64_bytes).then_some(encoded))
    }

    /// Encode, shrinking and re-encoding while the payload exceeds the byte limit.
    fn encode_within_limit(
        &self,
        frame: &Frame,
        rgb: Arc<RgbImage>,
    ) -> Result<(Arc<RgbImage>, EncodedImage)> {
        let limit = self.config.max_image_base64_bytes.max(1024);
        let mut rgb = rgb;
        let mut encoded = EncodedImage::encode(&rgb, self.encoder.as_ref())?;
        for _ in 0..6 {
            if encoded.base64.len() <= limit {
                break;
            }
            // Bytes scale roughly with area; aim a little under the limit.
            let factor = ((limit as f64 / encoded.base64.len() as f64).sqrt() * 0.9).clamp(0.1, 0.95);
            let size = ImageSize::new(
                ((f64::from(rgb.width) * factor).round() as u32).max(1),
                ((f64::from(rgb.height) * factor).round() as u32).max(1),
            );
            rgb = Arc::new(image::downscale(frame, size));
            encoded = EncodedImage::encode(&rgb, self.encoder.as_ref())?;
        }
        if encoded.base64.len() > limit {
            return Err(Error::other(format!(
                "screenshot is {} bytes as base64 even after shrinking to {}x{}; the limit is {limit}",
                encoded.base64.len(),
                rgb.width,
                rgb.height
            )));
        }
        Ok((rgb, encoded))
    }

    /// The previous screenshot sent, if any: its image and coordinate map.
    pub fn last_screenshot(&self) -> Option<(&EncodedImage, &CoordMap)> {
        self.last_sent.as_ref().map(|(_, image, map)| (image, map))
    }

    /// A cheap fingerprint of the last screenshot sent (equal fingerprints mean equal pixels,
    /// with overwhelming probability). Used for stuck detection.
    pub fn last_screen_fingerprint(&self) -> Option<u64> {
        self.last_sent.as_ref().map(|(rgb, _, _)| image::fingerprint(rgb))
    }

    /// Capture `region` (global points) at up to native resolution, scaled to fit within the
    /// current screenshot size and the image policy.
    pub fn zoom(&mut self, region: cu_core::Rect) -> Result<EncodedImage> {
        self.settle();
        let limit = self.coord_map()?.space;
        let frame = self.capture(None, false)?;
        let region = region
            .intersection(&frame.bounds)
            .ok_or_else(|| Error::InvalidArgument("zoom region is outside the screen".into()))?;
        let (x0, y0) = frame.point_to_pixel(region.origin());
        let (x1, y1) = frame.point_to_pixel(cu_core::Point::new(region.right(), region.bottom()));
        let src = PixelRect {
            x: x0.floor().max(0.0) as u32,
            y: y0.floor().max(0.0) as u32,
            width: ((x1.ceil() - x0.floor()).max(1.0)) as u32,
            height: ((y1.ceil() - y0.floor()).max(1.0)) as u32,
        };
        // Never enlarge; shrink to fit inside the usual screenshot dimensions, keeping aspect.
        let scale = (f64::from(limit.width) / f64::from(src.width))
            .min(f64::from(limit.height) / f64::from(src.height))
            .min(1.0);
        let fitted = ImageSize::new(
            ((f64::from(src.width) * scale).round() as u32).max(1),
            ((f64::from(src.height) * scale).round() as u32).max(1),
        );
        let policy = ScalePolicy { cap_to_points: false, ..self.config.policy };
        let size = policy.fit(fitted.width, fitted.height);
        let mut rgb = image::resample(&frame, src, size);
        let mut encoded = EncodedImage::encode(&rgb, self.encoder.as_ref())?;
        let limit = self.config.max_image_base64_bytes.max(1024);
        for _ in 0..6 {
            if encoded.base64.len() <= limit {
                break;
            }
            let factor = ((limit as f64 / encoded.base64.len() as f64).sqrt() * 0.9).clamp(0.1, 0.95);
            let smaller = ImageSize::new(
                ((f64::from(rgb.width) * factor).round() as u32).max(1),
                ((f64::from(rgb.height) * factor).round() as u32).max(1),
            );
            rgb = image::resample(&frame, src, smaller);
            encoded = EncodedImage::encode(&rgb, self.encoder.as_ref())?;
        }
        Ok(encoded)
    }

    fn held(&mut self, keys: &[Key], body: &[Op], out: &mut Vec<Produced>) -> Result<()> {
        let mut pressed: Vec<Key> = Vec::with_capacity(keys.len());
        let mut result = Ok(());
        if !keys.is_empty() {
            self.before_input();
        }
        for &key in keys {
            // Each event carries the modifiers already held, as a real keyboard would report.
            match self.backend.input.key_down(key, modifiers_of(&pressed)) {
                Ok(()) => pressed.push(key),
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        if result.is_ok() {
            result = self.run_into(body, out);
        }
        // Always release what went down, last pressed first.
        while let Some(key) = pressed.pop() {
            let released = self.backend.input.key_up(key, modifiers_of(&pressed));
            if result.is_ok() {
                result = released;
            }
        }
        result
    }

    fn run_into(&mut self, ops: &[Op], out: &mut Vec<Produced>) -> Result<()> {
        for op in ops {
            match op {
                Op::Act(Action::Wait { ms }) => {
                    self.pause(Duration::from_millis(u64::from(*ms)).min(self.config.max_wait))?
                }
                Op::Act(action) => {
                    self.before_input();
                    self.backend.perform(action)?;
                    self.track(action);
                }
                Op::Sleep(d) => self.pause((*d).min(self.config.max_wait))?,
                Op::Held { keys, body } => self.held(keys, body, out)?,
                Op::Screenshot => out.push(Produced::Screenshot(self.observe()?)),
                Op::Zoom(region) => out.push(Produced::Zoom(self.zoom(*region)?)),
                Op::CursorPosition => {
                    let map = self.coord_map()?;
                    let (x, y) = map.to_model(self.backend.input.cursor_position()?);
                    out.push(Produced::Cursor { x, y });
                }
                Op::Open(target) => {
                    self.before_input();
                    self.backend.apps.open(target)?;
                }
                Op::Launch(app) => {
                    self.before_input();
                    self.backend.apps.launch(app)?;
                }
            }
        }
        Ok(())
    }

    /// Run ops in order, stopping at the first failure. Whatever was produced before a failure
    /// is discarded; held keys are always released.
    ///
    /// With an [`ActionGate`](crate::ActionGate) installed ([`with_gate`](Self::with_gate)),
    /// everything `ops` would do to the machine is put to it first, as one request; a refused
    /// or unconfirmed call fails with [`Error::Blocked`] before any input is sent, and every
    /// outcome is audited. Ops that only read (screenshots, zoom, cursor, sleeps) are not
    /// gated.
    pub fn run(&mut self, ops: &[Op]) -> Result<Vec<Produced>> {
        let mut out = Vec::new();
        // A call that is nothing but a pause is the model waiting for the screen.
        if let [Op::Sleep(d)] = ops {
            return self.wait(*d).map(|()| out);
        }
        let Some(gate) = self.gate.clone() else {
            self.run_into(ops, &mut out)?;
            return Ok(out);
        };
        let mut intents = Vec::new();
        collect_intents(ops, &mut intents);
        if intents.is_empty() {
            self.run_into(ops, &mut out)?;
            return Ok(out);
        }
        let tool = if self.call_name.is_empty() { "ops".to_string() } else { self.call_name.clone() };
        let request = crate::gate::GateRequest { tool: &tool, intents: &intents };
        match gate.check(&request) {
            crate::gate::Verdict::Allow => {}
            crate::gate::Verdict::Deny(reason) => {
                gate.audit(&request, &crate::gate::GateOutcome::Denied(&reason));
                return Err(crate::gate::refusal(&reason));
            }
            crate::gate::Verdict::Confirm(reason) => {
                if !gate.confirm(&request, &reason) {
                    gate.audit(&request, &crate::gate::GateOutcome::NotConfirmed(&reason));
                    return Err(crate::gate::unconfirmed(&reason));
                }
            }
        }
        let result = self.run_into(ops, &mut out);
        match &result {
            Ok(()) => gate.audit(&request, &crate::gate::GateOutcome::Performed),
            Err(e) => gate.audit(&request, &crate::gate::GateOutcome::Failed(e)),
        }
        result.map(|()| out)
    }

    /// Put every call this executor runs to `gate` first (see [`run`](Self::run)).
    pub fn with_gate(mut self, gate: Arc<dyn crate::gate::ActionGate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// See [`with_gate`](Self::with_gate); `None` removes the gate.
    pub fn set_gate(&mut self, gate: Option<Arc<dyn crate::gate::ActionGate>>) {
        self.gate = gate;
    }

    /// Name the tool call the next [`run`](Self::run)s belong to, for the gate. The
    /// provider `execute_*` methods and the fast tools set it themselves.
    pub fn set_call_name(&mut self, name: impl Into<String>) {
        self.call_name = name.into();
    }

    /// Whether input has happened since the last settle (so the screen may still be changing).
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
}

/// Everything `ops` would do to the machine, in order, for the gate.
fn collect_intents(ops: &[Op], out: &mut Vec<crate::gate::Intent>) {
    use crate::gate::Intent;
    for op in ops {
        match op {
            Op::Act(Action::Wait { .. }) => {}
            Op::Act(action) => out.push(Intent::Input(action.clone())),
            Op::Held { keys, body } => {
                out.extend(keys.iter().map(|&key| Intent::Input(Action::KeyDown { key })));
                collect_intents(body, out);
                out.extend(keys.iter().rev().map(|&key| Intent::Input(Action::KeyUp { key })));
            }
            Op::Open(target) => out.push(Intent::Open(target.clone())),
            Op::Launch(app) => out.push(Intent::Launch(app.clone())),
            Op::Screenshot | Op::Zoom(_) | Op::CursorPosition | Op::Sleep(_) => {}
        }
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use cu_core::mock::MockComputer;
    use std::sync::Mutex;

    /// An executor over a fresh mock with no real sleeping; returns the recorded sleeps too.
    pub fn mock_executor(config: ExecutorConfig) -> (MockComputer, Executor, Arc<Mutex<Vec<Duration>>>) {
        let mock = MockComputer::new();
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let log = sleeps.clone();
        let config =
            ExecutorConfig { tuning: InputTuning { drag_duration_ms: 0, ..config.tuning }, ..config };
        let exec = Executor::new(mock.backend(), config).with_sleeper(move |d| log.lock().unwrap().push(d));
        (mock, exec, sleeps)
    }

    pub fn fast_config() -> ExecutorConfig {
        ExecutorConfig { settle: Settle::None, ..ExecutorConfig::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;
    use crate::image::testutil::{base64_decode, decode_png};
    use crate::ops;
    use cu_core::mock::{InputEvent, MockComputer};
    use cu_core::{Modifiers, MouseButton, Point, Rect};

    #[test]
    fn observe_downscales_retina_and_maps_back() {
        let (_mock, mut exec, _) = mock_executor(fast_config());
        let obs = exec.observe().unwrap();
        // The mock is 1280x800 points at 2x; the model gets point-sized pixels.
        assert_eq!(obs.image.size, ImageSize::new(1280, 800));
        assert_eq!(obs.map, CoordMap::pixels(MockComputer::DISPLAY, ImageSize::new(1280, 800)));
        let png = decode_png(&base64_decode(&obs.image.base64));
        assert_eq!(png.size(), ImageSize::new(1280, 800));
        // Box-filtered 2x2 block of the gradient at model pixel (10, 20): b=x, g=y, r=x+y.
        assert_eq!(png.pixel(10, 20), [61, 41, 21]);
        assert!(obs.thumbnail.is_none());
        assert_eq!(obs.map.to_point(640.0, 400.0), Point::new(640.5, 400.5));
    }

    #[test]
    fn thumbnails_and_standard_tier() {
        let config = ExecutorConfig {
            thumbnail_long_edge: Some(320),
            policy: ScalePolicy { max_long_edge: 1000, ..ScalePolicy::anthropic_standard() },
            ..fast_config()
        };
        let (_mock, mut exec, _) = mock_executor(config);
        let obs = exec.observe().unwrap();
        assert_eq!(obs.image.size, ImageSize::new(980, 612));
        assert_eq!(obs.thumbnail.unwrap().size(), ImageSize::new(320, 200));
        // One model pixel is now 1280/980 points wide.
        let p = exec.coord_map().unwrap().to_point(979.0, 612.0);
        assert!(MockComputer::DISPLAY.contains(p) && p.x > 1278.0 && p.y > 798.0);
    }

    #[test]
    fn held_keys_are_released_even_on_failure() {
        let (mock, mut exec, sleeps) = mock_executor(fast_config());
        let ops = [Op::Held {
            keys: vec![Key::Control, Key::Shift],
            body: vec![
                Op::Sleep(Duration::from_secs(90)),
                ops::click(Some(Point::new(5.0, 6.0)), MouseButton::Left, 1, Modifiers::NONE),
            ],
        }];
        exec.run(&ops).unwrap();
        let events = mock.take_events();
        assert_eq!(events[0], InputEvent::KeyDown { key: Key::Control, modifiers: Modifiers::NONE });
        assert_eq!(events[1], InputEvent::KeyDown { key: Key::Shift, modifiers: Modifiers::CTRL });
        assert_eq!(
            events[events.len() - 2],
            InputEvent::KeyUp { key: Key::Shift, modifiers: Modifiers::CTRL }
        );
        assert_eq!(
            events[events.len() - 1],
            InputEvent::KeyUp { key: Key::Control, modifiers: Modifiers::NONE }
        );
        // The hold was capped at max_wait.
        assert_eq!(*sleeps.lock().unwrap(), [Duration::from_secs(30)]);

        // A failing body (stale element) still releases.
        let failing = [Op::Held {
            keys: vec![Key::Alt],
            body: vec![Op::Act(Action::Press { element: cu_core::ElementId::new("gone"), action: None })],
        }];
        assert!(matches!(exec.run(&failing), Err(Error::StaleElement(_))));
        assert_eq!(
            mock.take_events(),
            [
                InputEvent::KeyDown { key: Key::Alt, modifiers: Modifiers::NONE },
                InputEvent::KeyUp { key: Key::Alt, modifiers: Modifiers::NONE }
            ]
        );
    }

    #[test]
    fn cursor_zoom_open_and_launch() {
        let (mock, mut exec, _) = mock_executor(fast_config());
        let out = exec
            .run(&[
                Op::Act(Action::MouseMove { to: Point::new(100.5, 200.5) }),
                Op::CursorPosition,
                Op::Zoom(Rect::new(100.0, 100.0, 200.0, 100.0)),
                Op::Open("https://example.com".into()),
                Op::Launch("MockApp".into()),
            ])
            .unwrap();
        assert_eq!(out[0], Produced::Cursor { x: 100, y: 200 });
        // 200x100 points is 400x200 native pixels: returned at native resolution.
        let Produced::Zoom(zoom) = &out[1] else { panic!() };
        assert_eq!(zoom.size, ImageSize::new(400, 200));
        let png = decode_png(&base64_decode(&zoom.base64));
        assert_eq!(png.pixel(0, 0), [144, 200, 200]);
        assert_eq!(
            mock.events()[1..],
            [InputEvent::Open("https://example.com".into()), InputEvent::Launch("MockApp".into())]
        );
        assert!(matches!(exec.zoom(Rect::new(5000.0, 0.0, 10.0, 10.0)), Err(Error::InvalidArgument(_))));
        // A region larger than the screenshot is shrunk to fit inside it.
        assert_eq!(exec.zoom(MockComputer::DISPLAY).unwrap().size, ImageSize::new(1280, 800));
    }

    #[test]
    fn settle_strategies() {
        // Fixed: one sleep, only when something happened.
        let (_mock, mut exec, sleeps) = mock_executor(ExecutorConfig {
            settle: Settle::Fixed(Duration::from_millis(300)),
            ..fast_config()
        });
        exec.observe().unwrap();
        assert!(sleeps.lock().unwrap().is_empty());
        exec.run(&[Op::Act(Action::type_text("hi"))]).unwrap();
        assert!(exec.is_dirty());
        exec.observe().unwrap();
        exec.observe().unwrap();
        assert_eq!(*sleeps.lock().unwrap(), [Duration::from_millis(300)]);

        // UntilStable on a static screen: exactly `quiet_polls` polls.
        let stable = Settle::UntilStable {
            poll: Duration::from_millis(10),
            quiet_polls: 3,
            timeout: Duration::from_secs(5),
            threshold: 0.0,
        };
        let (_mock, mut exec, sleeps) = mock_executor(ExecutorConfig { settle: stable, ..fast_config() });
        exec.run(&[Op::Act(Action::type_text("hi"))]).unwrap();
        exec.settle();
        assert_eq!(sleeps.lock().unwrap().len(), 3);

        // A screen that keeps changing: polls until the timeout, then gives up.
        let (mock, exec, sleeps) = mock_executor(ExecutorConfig {
            settle: Settle::UntilStable {
                poll: Duration::from_millis(100),
                quiet_polls: 2,
                timeout: Duration::from_millis(450),
                threshold: 0.0,
            },
            ..fast_config()
        });
        let flip = std::sync::atomic::AtomicBool::new(false);
        let animating = mock.clone();
        let mut exec = exec.with_sleeper({
            let sleeps = sleeps.clone();
            move |d| {
                sleeps.lock().unwrap().push(d);
                let on = !flip.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                let (w, h) = if on { (64, 64) } else { (64, 32) };
                animating.set_frame(MockComputer::test_pattern(w, h, MockComputer::DISPLAY));
            }
        });
        exec.run(&[Op::Act(Action::type_text("hi"))]).unwrap();
        exec.settle();
        assert_eq!(sleeps.lock().unwrap().len(), 5);
        assert!(!exec.is_dirty());
    }

    #[test]
    fn waits_go_through_the_sleeper_and_errors_propagate() {
        let (mock, mut exec, sleeps) = mock_executor(fast_config());
        exec.run(&[Op::Act(Action::Wait { ms: 1500 }), Op::Sleep(Duration::from_secs(2))]).unwrap();
        assert_eq!(*sleeps.lock().unwrap(), [Duration::from_millis(1500), Duration::from_secs(2)]);
        assert!(mock.events().is_empty());
        mock.set_frame(Frame::new(0, 0, 0, cu_core::PixelFormat::Bgra8, Rect::default(), Vec::new()));
        assert!(exec.observe().is_err());
        assert!(matches!(exec.run(&[Op::Launch("Nope".into())]), Err(Error::NotFound(_))));
    }

    /// Wraps the mock's input driver to record `release_all` calls.
    struct Releasing {
        inner: MockComputer,
        releases: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl cu_core::InputDriver for Releasing {
        fn cursor_position(&self) -> Result<Point> {
            self.inner.cursor_position()
        }
        fn mouse_move(&self, to: Point) -> Result<()> {
            self.inner.mouse_move(to)
        }
        fn mouse_down(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> Result<()> {
            self.inner.mouse_down(at, b, n, m)
        }
        fn mouse_up(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> Result<()> {
            self.inner.mouse_up(at, b, n, m)
        }
        fn mouse_drag_to(&self, to: Point, b: MouseButton) -> Result<()> {
            self.inner.mouse_drag_to(to, b)
        }
        fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
            self.inner.scroll(at, dx, dy)
        }
        fn key_down(&self, key: Key, m: Modifiers) -> Result<()> {
            self.inner.key_down(key, m)
        }
        fn key_up(&self, key: Key, m: Modifiers) -> Result<()> {
            self.inner.key_up(key, m)
        }
        fn type_text(&self, text: &str) -> Result<()> {
            self.inner.type_text(text)
        }
        fn release_all(&self) -> Result<()> {
            self.releases.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }
    }

    #[test]
    fn input_held_across_calls_is_tracked_and_released() {
        let mock = MockComputer::new();
        let releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut backend = mock.backend();
        backend.input = Arc::new(Releasing { inner: mock.clone(), releases: releases.clone() });
        let mut exec = Executor::new(backend, fast_config()).with_sleeper(|_| {});
        // Two separate "tool calls": a key down and a mouse down, never released by the model.
        exec.run(&[Op::Act(Action::KeyDown { key: Key::Shift })]).unwrap();
        exec.run(&[Op::Act(Action::MouseDown {
            at: Some(Point::new(10.0, 20.0)),
            button: MouseButton::Left,
        })])
        .unwrap();
        exec.run(&[Op::Act(Action::KeyDown { key: Key::Alt })]).unwrap();
        assert_eq!(exec.held_input(), (&[Key::Shift, Key::Alt][..], &[MouseButton::Left][..]));
        mock.take_events();
        exec.release_held().unwrap();
        assert_eq!(
            mock.take_events(),
            [
                InputEvent::MouseUp {
                    at: Point::new(10.0, 20.0),
                    button: MouseButton::Left,
                    click_count: 1,
                    modifiers: Modifiers::NONE
                },
                InputEvent::KeyUp { key: Key::Alt, modifiers: Modifiers::SHIFT },
                InputEvent::KeyUp { key: Key::Shift, modifiers: Modifiers::NONE },
            ]
        );
        assert_eq!(releases.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(exec.held_input(), (&[][..], &[][..]));
        // A matching release in a later call clears the tracking.
        exec.run(&[Op::Act(Action::KeyDown { key: Key::Shift }), Op::Act(Action::KeyUp { key: Key::Shift })])
            .unwrap();
        assert!(exec.held_input().0.is_empty());
    }

    #[test]
    fn interrupt_cuts_waits_short() {
        let (_mock, exec, sleeps) = mock_executor(fast_config());
        let flag = Arc::new(AtomicBool::new(false));
        let mut exec = exec.with_interrupt(flag.clone());
        exec.run(&[Op::Sleep(Duration::from_millis(250))]).unwrap();
        // Sliced into 100 ms steps so an interrupt is noticed quickly.
        assert_eq!(sleeps.lock().unwrap().len(), 3);
        flag.store(true, Ordering::Relaxed);
        let held = [Op::Held { keys: vec![Key::Shift], body: vec![Op::Sleep(Duration::from_secs(10))] }];
        assert!(matches!(exec.run(&held), Err(Error::Cancelled(_))));
        // The hold still released its key.
        assert!(exec.held_input().0.is_empty());
    }

    #[test]
    fn oversized_screenshots_are_shrunk_until_they_fit() {
        // Noise compresses badly: a 256x160 noise frame is ~160 KB of base64 as PNG.
        let mock = MockComputer::new();
        let (w, h) = (256u32, 160u32);
        let mut state = 0x1234_5678u32;
        let data: Vec<u8> = (0..w * h * 4)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        mock.set_frame(Frame::new(
            w,
            h,
            w as usize * 4,
            cu_core::PixelFormat::Bgra8,
            Rect::new(0.0, 0.0, 256.0, 160.0),
            data,
        ));
        let config = ExecutorConfig { max_image_base64_bytes: 40_000, ..fast_config() };
        let mut exec = Executor::new(mock.backend(), config).with_sleeper(|_| {});
        let obs = exec.observe().unwrap();
        assert!(obs.image.base64.len() <= 40_000, "{}", obs.image.base64.len());
        assert!(obs.image.size.width < 256 && obs.image.size.width > 64);
        // The coordinate map describes the image actually sent.
        assert_eq!(obs.map.space, obs.image.size);
        assert_eq!(exec.coord_map().unwrap().space, obs.image.size);
        let zoom = exec.zoom(Rect::new(0.0, 0.0, 256.0, 160.0)).unwrap();
        assert!(zoom.base64.len() <= 40_000);
        // Absurdly small limits are floored at 1 KiB and still met by shrinking further.
        exec.config_mut().max_image_base64_bytes = 10;
        let tiny = exec.observe().unwrap();
        assert!(tiny.image.base64.len() <= 1024 && tiny.image.size.width >= 1);
    }

    #[test]
    fn screen_changes_are_detected_and_cropped() {
        let mock = MockComputer::new();
        mock.set_frame(MockComputer::test_pattern(320, 200, Rect::new(0.0, 0.0, 320.0, 200.0)));
        let config = ExecutorConfig { send_changed_region: true, ..fast_config() };
        let mut exec = Executor::new(mock.backend(), config).with_sleeper(|_| {});
        let first = exec.observe().unwrap();
        assert_eq!(first.change, ScreenChange::New);
        let fingerprint = exec.last_screen_fingerprint();
        let again = exec.observe().unwrap();
        assert!(again.change.is_unchanged());
        assert_eq!(again.image, first.image);
        assert_eq!(exec.last_screen_fingerprint(), fingerprint);
        // Repaint a 20x10 block at (100, 50).
        let mut pixels =
            MockComputer::test_pattern(320, 200, Rect::new(0.0, 0.0, 320.0, 200.0)).data.to_vec();
        for y in 50..60 {
            for x in 100..120 {
                let i = (y * 320 + x) * 4;
                pixels[i..i + 4].copy_from_slice(&[1, 2, 3, 255]);
            }
        }
        mock.set_frame(Frame::new(
            320,
            200,
            1280,
            cu_core::PixelFormat::Bgra8,
            Rect::new(0.0, 0.0, 320.0, 200.0),
            pixels,
        ));
        let changed = exec.observe().unwrap();
        let ScreenChange::Changed { region, image: Some(crop) } = &changed.change else {
            panic!("expected a cropped change, got {:?}", changed.change)
        };
        assert_eq!(*region, PixelRect { x: 100, y: 50, width: 20, height: 10 });
        assert_eq!(crop.size, ImageSize::new(20, 10));
        assert!(region_text(region).contains("(100, 50) to (120, 60)"));
        assert_ne!(exec.last_screen_fingerprint(), fingerprint);
        // A whole-screen change is not cropped.
        mock.set_frame(MockComputer::test_pattern(320, 200, Rect::new(0.0, 0.0, 320.0, 200.0)));
        let ScreenChange::Changed { image, .. } = exec.observe().unwrap().change else { panic!() };
        assert!(image.is_some(), "the repaint back is the same small region");
        mock.set_frame(MockComputer::test_pattern(320, 200, Rect::new(5.0, 0.0, 320.0, 200.0)));
        assert_eq!(exec.observe().unwrap().change, ScreenChange::New);
    }
}
