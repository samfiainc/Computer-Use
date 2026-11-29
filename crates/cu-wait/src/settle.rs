//! Settling: return at the first moment the screen has actually stopped changing.

use std::time::Duration;

use cu_core::{Action, Backend, CaptureOptions, CaptureTarget, Error, Frame, Rect, Result};
use serde::Serialize;

use crate::diff::DiffScope;
use crate::source::{ChangeKind, ChangeKinds, Cursor};
use crate::tracker::{SettleTracker, Tolerance, TrackerTiming};
use crate::waiter::{PollPolicy, Waiter};

/// How [`Waiter::settle`] decides the screen is stable.
///
/// Build with struct-update syntax, `SettleOptions { quiet: ..., ..Default::default() }`, or
/// the `with_*` helpers.
#[derive(Debug, Clone)]
pub struct SettleOptions {
    /// The screen must show no significant change for this long (default 100 ms).
    pub quiet: Duration,
    /// Never report stable before this long has passed, however calm the screen is
    /// (default zero).
    pub min_wait: Duration,
    /// Give up after this long and report [`SettleOutcome::Timeout`] (default 3 s).
    pub max_wait: Duration,
    /// While nothing at all has changed, wait at least this long for a change to begin
    /// before concluding that none will. Zero (the default) leaves that to `quiet`;
    /// [`SettleOptions::after_action`] sets 250 ms.
    pub reaction_window: Duration,
    /// Only watch this rectangle (global points). `None` watches everything captured.
    pub region: Option<Rect>,
    /// Which changes do not count: masks, a minimum area, automatic noise detection.
    pub tolerance: Tolerance,
    /// How frames are captured. Set `max_dimension` to compare downscaled frames.
    pub capture: CaptureOptions,
    /// With a `region` and the default capture target, capture just that region rather than
    /// the whole display (default true). Ignored when a `baseline` is supplied, since the
    /// baseline fixes the geometry.
    pub crop_capture: bool,
    /// Sampling cadence while no change source drives the wait.
    pub poll: PollPolicy,
    /// A frame showing the screen as it was *before* whatever is being settled, captured with
    /// the same `capture` options — typically the previous observation. With one, change
    /// that completed before the settle began is still detected (and reported) instead of
    /// being silently adopted as the starting point.
    pub baseline: Option<Frame>,
}

impl Default for SettleOptions {
    fn default() -> Self {
        Self {
            quiet: Duration::from_millis(100),
            min_wait: Duration::ZERO,
            max_wait: Duration::from_secs(3),
            reaction_window: Duration::ZERO,
            region: None,
            tolerance: Tolerance::default(),
            capture: CaptureOptions::default(),
            crop_capture: true,
            poll: PollPolicy::default(),
            baseline: None,
        }
    }
}

impl SettleOptions {
    /// Defaults for settling after an input action: as [`Default`], plus a 250 ms
    /// `reaction_window` so a UI that takes a moment to start reacting is not reported as
    /// "nothing happened".
    pub fn after_action() -> Self {
        Self { reaction_window: Duration::from_millis(250), ..Self::default() }
    }

    pub fn with_quiet(mut self, quiet: Duration) -> Self {
        self.quiet = quiet;
        self
    }

    pub fn with_max_wait(mut self, max_wait: Duration) -> Self {
        self.max_wait = max_wait;
        self
    }

    pub fn with_region(mut self, region: Rect) -> Self {
        self.region = Some(region);
        self
    }

    pub fn with_baseline(mut self, baseline: Frame) -> Self {
        self.baseline = Some(baseline);
        self
    }

    /// The capture options a settle with these options uses.
    fn effective_capture(&self, own_baseline: bool) -> CaptureOptions {
        let mut capture = self.capture;
        if let (true, true, Some(region), CaptureTarget::MainDisplay) =
            (self.crop_capture, own_baseline, self.region, capture.target)
        {
            capture.target = CaptureTarget::Region(region);
        }
        capture
    }
}

/// Why a settle returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SettleOutcome {
    /// The screen went quiet for the required period.
    Stable,
    /// `max_wait` passed while the screen was still changing (or before `min_wait` /
    /// the quiet period could complete).
    Timeout,
    /// The [`AbortSignal`](crate::AbortSignal) fired.
    Cancelled,
}

fn ms<S: serde::Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_f64(d.as_secs_f64() * 1e3)
}

fn opt_ms<S: serde::Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
    match d {
        Some(d) => ms(d, s),
        None => s.serialize_none(),
    }
}

/// What a settle saw. Serializes with durations as fractional milliseconds (`*_ms` keys);
/// the frame is not serialized.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct SettleReport {
    pub outcome: SettleOutcome,
    /// Wall time from the call to the return.
    #[serde(rename = "elapsed_ms", serialize_with = "ms")]
    pub elapsed: Duration,
    /// Significant change was observed at some point (relative to the baseline, if one was
    /// given). Noise and masked or ignored change do not count.
    pub changed: bool,
    /// The final frame differs significantly from the first one (the baseline, if given).
    /// `changed && !net_changed` means the screen changed and changed back.
    pub net_changed: bool,
    /// When the first significant change was seen, measured from the start.
    #[serde(rename = "first_change_after_ms", serialize_with = "opt_ms")]
    pub first_change_after: Option<Duration>,
    /// When the latest significant change was seen, measured from the start.
    #[serde(rename = "last_change_after_ms", serialize_with = "opt_ms")]
    pub last_change_after: Option<Duration>,
    /// How long the screen had been quiet at the final sample.
    #[serde(rename = "quiet_for_ms", serialize_with = "ms")]
    pub quiet_for: Duration,
    /// Bounding box of all significant change, in global points.
    pub changed_bounds: Option<Rect>,
    /// Where significant change happened: up to eight rectangles in global points.
    pub changed_rects: Vec<Rect>,
    /// Share of the watched area that changed, 0.0..=1.0.
    pub changed_fraction: f64,
    /// Regions written off as perpetual noise (spinners, carets), in global points.
    pub noise_rects: Vec<Rect>,
    /// Frames captured, including a baseline captured by the settle itself.
    pub samples: u32,
    /// The last frame captured. After [`SettleOutcome::Stable`] this *is* the settled
    /// screen, so the caller need not capture again.
    #[serde(skip)]
    pub frame: Option<Frame>,
}

impl SettleReport {
    fn cancelled_before_start() -> Self {
        Self {
            outcome: SettleOutcome::Cancelled,
            elapsed: Duration::ZERO,
            changed: false,
            net_changed: false,
            first_change_after: None,
            last_change_after: None,
            quiet_for: Duration::ZERO,
            changed_bounds: None,
            changed_rects: Vec::new(),
            changed_fraction: 0.0,
            noise_rects: Vec::new(),
            samples: 0,
            frame: None,
        }
    }

    pub fn is_stable(&self) -> bool {
        self.outcome == SettleOutcome::Stable
    }

    /// Turn the non-stable outcomes into errors: [`Error::Cancelled`] and [`Error::Timeout`].
    pub fn ok(self) -> Result<Self> {
        match self.outcome {
            SettleOutcome::Stable => Ok(self),
            SettleOutcome::Cancelled => Err(Error::Cancelled("settle aborted".into())),
            SettleOutcome::Timeout => Err(Error::Timeout(self.elapsed, "screen did not settle".into())),
        }
    }
}

/// What an action did to the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ActEffect {
    /// Nothing visibly changed. The action probably had no effect — retrying blindly is
    /// unlikely to help; re-observe or try something else.
    NoChange,
    /// The screen changed and then went quiet.
    Settled,
    /// The screen changed and was still changing at `max_wait`.
    Unsettled,
    /// Aborted after at least one action had been performed.
    Cancelled,
}

/// The result of [`Waiter::act_and_settle`].
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct ActReport {
    pub effect: ActEffect,
    /// How many of the batch's actions were performed (all of them unless cancelled).
    pub performed: usize,
    /// Time spent performing the actions.
    #[serde(rename = "action_ms", serialize_with = "ms")]
    pub action_time: Duration,
    /// Total time: baseline capture, actions and settle.
    #[serde(rename = "elapsed_ms", serialize_with = "ms")]
    pub elapsed: Duration,
    /// The settle that followed; `None` when cancelled before it began.
    pub settle: Option<SettleReport>,
}

impl Waiter {
    /// Wait until the screen is stable and say what happened meanwhile.
    ///
    /// Returns `Ok` for all three [`SettleOutcome`]s — a timeout or cancellation still
    /// carries what was seen; use [`SettleReport::ok`] to turn those into errors. `Err` means
    /// the screen could not be watched at all (for example [`Error::PermissionDenied`] for
    /// Screen Recording) or `region` lies outside the captured frame.
    pub fn settle(&self, options: &SettleOptions) -> Result<SettleReport> {
        let cursor = self.arm();
        let capture = options.effective_capture(options.baseline.is_none());
        self.run_settle(options, &capture, options.baseline.clone(), cursor)
    }

    fn run_settle(
        &self,
        options: &SettleOptions,
        capture: &CaptureOptions,
        baseline: Option<Frame>,
        mut cursor: Cursor,
    ) -> Result<SettleReport> {
        let clock = &*self.clock;
        let start = clock.now();
        if self.abort.is_aborted() {
            return Ok(SettleReport::cancelled_before_start());
        }
        let mut samples = 0u32;
        // With a baseline the first comparison happens immediately; without one the first
        // capture is the reference and quiet time counts from when it was taken.
        let (first, mut need_sample) = match baseline {
            Some(frame) => (frame, true),
            None => {
                samples += 1;
                (self.backend.screen.capture(capture)?, false)
            }
        };
        let area = match options.region {
            Some(region) => region.intersection(&first.bounds).ok_or_else(|| {
                Error::InvalidArgument(format!(
                    "settle region {region:?} is outside the captured frame {:?}",
                    first.bounds
                ))
            })?,
            None => first.bounds,
        };
        let timing = TrackerTiming {
            quiet: options.quiet,
            min_wait: options.min_wait,
            reaction_window: options.reaction_window,
        };
        // Quiet time counts from when the reference frame was in hand, not from the call.
        let origin = if need_sample { start } else { clock.now() };
        let mut tracker = SettleTracker::new(area, 16.0, origin, timing, &options.tolerance);
        let mut differ = (self.differ)();
        let scope = DiffScope { region: options.region, masks: &options.tolerance.masks };
        let deadline = start + options.max_wait;
        let mut prev = first.clone();
        let mut interval = options.poll.initial;
        let mut cost = Duration::ZERO;

        let outcome = loop {
            if need_sample {
                // The sample is stamped with the time the capture began: the frame shows the
                // screen no earlier than that, so quiet proven up to the stamp is real.
                let began = clock.now();
                let frame = self.backend.screen.capture(capture)?;
                samples += 1;
                let delta = differ.diff(&prev, &frame, &scope);
                let changed = tracker.observe(began, &delta);
                prev = frame;
                cost = clock.now().saturating_sub(began);
                interval = if changed { options.poll.initial } else { options.poll.grow(interval) };
            }
            need_sample = true;
            if tracker.is_stable() {
                break SettleOutcome::Stable;
            }
            if tracker.last_observed() >= deadline {
                break SettleOutcome::Timeout;
            }
            // Next sample: when stability could first be proven, or sooner to keep track of
            // activity — unless a change source will tell us about activity.
            let now = clock.now();
            let event_driven = self.hub.pushed().contains(ChangeKind::Screen);
            let mut target = tracker.ready_at().min(deadline);
            if !event_driven {
                target = target.min(now + interval.max(cost));
            }
            let fired = self.hub.wait(
                clock,
                &mut cursor,
                ChangeKinds::SCREEN,
                target.saturating_sub(now),
                &self.abort,
            );
            if event_driven && fired.contains(ChangeKind::Screen) {
                // A burst of frame events must not turn into back-to-back captures.
                let since = clock.now().saturating_sub(tracker.last_observed());
                if let Some(rest) = options.poll.initial.checked_sub(since).filter(|d| !d.is_zero()) {
                    self.hub.wait(clock, &mut cursor, ChangeKinds::NONE, rest, &self.abort);
                }
            }
            if self.abort.is_aborted() {
                break SettleOutcome::Cancelled;
            }
        };

        let changed = tracker.changed();
        let net_changed =
            changed && samples > 1 && tracker.is_significant(&differ.diff(&first, &prev, &scope));
        let changed_rects = tracker.changed_rects();
        Ok(SettleReport {
            outcome,
            elapsed: clock.now().saturating_sub(start),
            changed,
            net_changed,
            first_change_after: tracker.first_change().map(|t| t.saturating_sub(start)),
            last_change_after: tracker.last_change().map(|t| t.saturating_sub(start)),
            quiet_for: tracker.quiet_for(),
            changed_bounds: changed_rects.iter().copied().reduce(|a, b| a.union(&b)),
            changed_rects,
            changed_fraction: tracker.changed_fraction(),
            noise_rects: tracker.noise_rects(),
            samples,
            frame: Some(prev),
        })
    }

    /// Perform `actions` in order, then settle, and say whether anything happened.
    ///
    /// A reference frame is taken before the first action (or `options.baseline` is used), so
    /// change that completes while the actions are still being sent is not missed. Prefer
    /// [`SettleOptions::after_action`] for `options`.
    ///
    /// * `Err` before any input is sent: already aborted ([`Error::Cancelled`]), or the
    ///   screen cannot be captured.
    /// * `Err` from an action: returned as is; earlier actions in the batch were performed.
    /// * Aborted after input was sent: `Ok` with [`ActEffect::Cancelled`] and the number of
    ///   actions performed. [`Action::Wait`] inside the batch is interruptible.
    pub fn act_and_settle(&self, actions: &[Action], options: &SettleOptions) -> Result<ActReport> {
        let run = |waiter: &Waiter, cursor: &mut Cursor| -> Result<((), usize, bool)> {
            for (i, action) in actions.iter().enumerate() {
                if waiter.abort.is_aborted() {
                    return Ok(((), i, true));
                }
                match action {
                    Action::Wait { ms } => {
                        let pause = Duration::from_millis(u64::from(*ms));
                        if waiter.pause(cursor, ChangeKinds::NONE, pause).is_err() {
                            return Ok(((), i, true));
                        }
                    }
                    other => waiter.backend.perform(other)?,
                }
            }
            Ok(((), actions.len(), false))
        };
        self.act_core(options, run).map(|((), report)| report)
    }

    /// Like [`act_and_settle`](Waiter::act_and_settle) for an arbitrary action: run `act`,
    /// then settle. Returns `act`'s value alongside the report.
    pub fn act_and_settle_with<T>(
        &self,
        act: impl FnOnce(&Backend) -> Result<T>,
        options: &SettleOptions,
    ) -> Result<(T, ActReport)> {
        self.act_core(options, |waiter, _| act(&waiter.backend).map(|value| (value, 1, false)))
    }

    fn act_core<T>(
        &self,
        options: &SettleOptions,
        act: impl FnOnce(&Waiter, &mut Cursor) -> Result<(T, usize, bool)>,
    ) -> Result<(T, ActReport)> {
        let mut cursor = self.arm();
        self.abort.check()?;
        let start = self.clock.now();
        let capture = options.effective_capture(options.baseline.is_none());
        let baseline = match &options.baseline {
            Some(frame) => frame.clone(),
            None => self.backend.screen.capture(&capture)?,
        };
        let acting = self.clock.now();
        let (value, performed, cancelled) = act(self, &mut cursor)?;
        let action_time = self.clock.now().saturating_sub(acting);
        let settle = if cancelled {
            None
        } else {
            let mut report = self.run_settle(options, &capture, Some(baseline), cursor)?;
            if options.baseline.is_none() {
                report.samples += 1;
            }
            Some(report)
        };
        let effect = match &settle {
            None => ActEffect::Cancelled,
            Some(r) if r.outcome == SettleOutcome::Cancelled => ActEffect::Cancelled,
            Some(r) if !r.changed => ActEffect::NoChange,
            Some(r) if r.outcome == SettleOutcome::Stable => ActEffect::Settled,
            Some(_) => ActEffect::Unsettled,
        };
        let elapsed = self.clock.now().saturating_sub(start);
        Ok((value, ActReport { effect, performed, action_time, elapsed, settle }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{AbortSignal, Clock, ManualClock};
    use crate::source::ChangeHub;
    use crate::testing::{paint, solid, ScriptedScreen};
    use cu_core::mock::{InputEvent, MockComputer};
    use cu_core::{DisplayInfo, Point, ScreenCapture};
    use std::sync::Arc;

    const MS: Duration = Duration::from_millis(1);
    const SCREEN: Rect = Rect::new(0.0, 0.0, 160.0, 96.0);
    const WHITE: [u8; 4] = [255, 255, 255, 255];
    const RED: [u8; 4] = [0, 0, 255, 255];

    fn blank() -> Frame {
        solid(320, 192, SCREEN, [40, 40, 40, 255])
    }

    struct Rig {
        clock: ManualClock,
        screen: Arc<ScriptedScreen>,
        mock: MockComputer,
        waiter: Waiter,
    }

    fn rig_with(make: impl FnOnce(&ManualClock) -> ScriptedScreen) -> Rig {
        let clock = ManualClock::new();
        let screen = Arc::new(make(&clock));
        let mock = MockComputer::new();
        let waiter = Waiter::new(ScriptedScreen::backend(&screen, &mock)).with_clock(Arc::new(clock.clone()));
        Rig { clock, screen, mock, waiter }
    }

    fn rig(timeline: Vec<(u32, Frame)>) -> Rig {
        rig_with(|clock| {
            ScriptedScreen::timeline(clock, timeline.into_iter().map(|(t, f)| (t * MS, f)).collect())
        })
    }

    #[test]
    fn a_static_screen_settles_after_exactly_the_quiet_period() {
        let r = rig(vec![(0, blank())]);
        let report = r.waiter.settle(&SettleOptions::default()).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Stable);
        assert_eq!(report.elapsed, 100 * MS);
        assert!(!report.changed && !report.net_changed);
        assert!(report.changed_rects.is_empty() && report.changed_bounds.is_none());
        assert_eq!(report.quiet_for, 100 * MS);
        // Backing off: 0, 8, 20, 38, 65, 100.
        assert_eq!((report.samples, r.screen.captures()), (6, 6));
        assert!(report.frame.is_some());
        assert!(report.ok().is_ok());
    }

    #[test]
    fn change_then_quiet_is_reported_with_where_and_when() {
        let a = blank();
        let b = paint(&a, Rect::new(16.0, 16.0, 32.0, 16.0), WHITE);
        let c = paint(&b, Rect::new(96.0, 64.0, 16.0, 16.0), RED);
        let r = rig(vec![(0, a), (30, b), (70, c)]);
        let report = r.waiter.settle(&SettleOptions::default()).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Stable);
        assert!(report.changed && report.net_changed);
        let first = report.first_change_after.unwrap();
        let last = report.last_change_after.unwrap();
        assert!(first >= 30 * MS && first < 70 * MS, "{first:?}");
        assert!(last >= 70 * MS && last <= 80 * MS, "{last:?}");
        assert_eq!(report.elapsed, last + 100 * MS);
        assert_eq!(
            report.changed_rects,
            [Rect::new(16.0, 16.0, 32.0, 16.0), Rect::new(96.0, 64.0, 16.0, 16.0)]
        );
        assert_eq!(report.changed_bounds, Some(Rect::new(16.0, 16.0, 96.0, 64.0)));
        assert_eq!(report.changed_fraction, 3.0 / 60.0);
        assert!(report.noise_rects.is_empty());
        // The returned frame is the settled screen.
        assert_eq!(report.frame.unwrap().rgba(200, 140), [255, 0, 0, 255]);
    }

    #[test]
    fn a_flicker_counts_as_change_but_not_net_change() {
        let a = blank();
        let b = paint(&a, Rect::new(0.0, 0.0, 64.0, 32.0), WHITE);
        let r = rig(vec![(0, a.clone()), (40, b), (60, a)]);
        let options = SettleOptions { poll: PollPolicy::fixed(10 * MS), ..SettleOptions::default() };
        let report = r.waiter.settle(&options).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Stable);
        assert!(report.changed && !report.net_changed);
        assert_eq!(report.last_change_after, Some(60 * MS));
        assert_eq!(report.elapsed, 160 * MS);
    }

    #[test]
    fn perpetual_animation_times_out() {
        // A third of the screen redraws every 10 ms, forever.
        let r = rig_with(|clock| {
            ScriptedScreen::new(clock, |now| {
                let phase = (now.as_millis() / 10 % 200) as u8;
                paint(&blank(), Rect::new(0.0, 0.0, 160.0, 32.0), [phase, 0, 0, 255])
            })
        });
        let options = SettleOptions::default().with_max_wait(1000 * MS);
        let report = r.waiter.settle(&options).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Timeout);
        assert_eq!(report.elapsed, 1000 * MS);
        assert!(report.changed && report.noise_rects.is_empty());
        assert_eq!(report.changed_rects, [Rect::new(0.0, 0.0, 160.0, 32.0)]);
        assert!(report.quiet_for < 20 * MS);
        assert!(matches!(report.ok(), Err(Error::Timeout(d, _)) if d == 1000 * MS));
    }

    #[test]
    fn a_spinner_is_written_off_as_noise() {
        // The page changes once at 50 ms; a 16 pt spinner never stops.
        let r = rig_with(|clock| {
            ScriptedScreen::new(clock, |now| {
                let mut f = blank();
                if now >= 50 * MS {
                    f = paint(&f, Rect::new(0.0, 32.0, 96.0, 48.0), WHITE);
                }
                let phase = (now.as_millis() / 10 % 200) as u8;
                paint(&f, Rect::new(128.0, 0.0, 16.0, 16.0), [phase, phase, 0, 255])
            })
        });
        let report = r.waiter.settle(&SettleOptions::default()).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Stable);
        assert!(report.changed);
        assert_eq!(report.noise_rects, [Rect::new(128.0, 0.0, 16.0, 16.0)]);
        assert_eq!(report.changed_rects, [Rect::new(0.0, 32.0, 96.0, 48.0)]);
        // Noise is recognised 500 ms after the spinner was first seen moving (at 20 ms).
        assert_eq!(report.elapsed, 520 * MS);

        // With noise detection off the same screen never settles.
        let strict =
            SettleOptions { tolerance: Tolerance::strict(), max_wait: 800 * MS, ..SettleOptions::default() };
        assert_eq!(r.waiter.settle(&strict).unwrap().outcome, SettleOutcome::Timeout);
        // And with a mask over the spinner it settles right after the quiet period.
        let masked = SettleOptions {
            tolerance: Tolerance { masks: vec![Rect::new(128.0, 0.0, 16.0, 16.0)], ..Tolerance::strict() },
            ..SettleOptions::default()
        };
        let report = r.waiter.settle(&masked).unwrap();
        assert_eq!(
            (report.outcome, report.elapsed, report.changed),
            (SettleOutcome::Stable, 100 * MS, false)
        );
    }

    #[test]
    fn change_just_before_the_deadline_is_a_timeout_not_stable() {
        let a = blank();
        let b = paint(&a, Rect::new(0.0, 0.0, 64.0, 32.0), WHITE);
        let options = SettleOptions { min_wait: 300 * MS, max_wait: 300 * MS, ..SettleOptions::default() };
        // The screen is calm until 295 ms; the deadline sample must still catch the change.
        let r = rig(vec![(0, a.clone()), (295, b.clone())]);
        let report = r.waiter.settle(&options).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Timeout);
        assert!(report.changed && report.elapsed == 300 * MS);
        assert_eq!(report.last_change_after, Some(300 * MS));

        // With no late change the same deadline sample proves stability instead.
        let r = rig(vec![(0, a.clone())]);
        assert_eq!(r.waiter.settle(&options).unwrap().outcome, SettleOutcome::Stable);

        // Stabilising in time is still stable.
        let r = rig(vec![(0, a), (60, b)]);
        let options = SettleOptions { max_wait: 300 * MS, ..SettleOptions::default() };
        let report = r.waiter.settle(&options).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Stable);
        assert!(report.changed && report.elapsed <= 300 * MS);
    }

    #[test]
    fn min_wait_holds_a_calm_screen() {
        let r = rig(vec![(0, blank())]);
        let options = SettleOptions { min_wait: 300 * MS, ..SettleOptions::default() };
        let report = r.waiter.settle(&options).unwrap();
        assert_eq!((report.outcome, report.elapsed), (SettleOutcome::Stable, 300 * MS));

        // A quiet period longer than max_wait cannot be met.
        let options = SettleOptions { quiet: 500 * MS, max_wait: 200 * MS, ..SettleOptions::default() };
        let report = r.waiter.settle(&options).unwrap();
        assert_eq!(
            (report.outcome, report.elapsed, report.changed),
            (SettleOutcome::Timeout, 200 * MS, false)
        );
    }

    #[test]
    fn abort_mid_wait_returns_at_once_as_cancelled() {
        let a = blank();
        let b = paint(&a, Rect::new(0.0, 0.0, 64.0, 32.0), WHITE);
        let r = rig(vec![(0, a), (20, b)]);
        let abort = AbortSignal::new();
        let waiter = r.waiter.clone().with_abort(abort.clone());
        let trigger = abort.clone();
        r.clock.at(50 * MS, move || trigger.abort());
        let report = waiter.settle(&SettleOptions::default()).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Cancelled);
        assert_eq!(report.elapsed, 50 * MS);
        assert!(report.changed, "what was seen before the abort is still reported");
        assert!(matches!(report.ok(), Err(Error::Cancelled(_))));
        // Already aborted: no capture at all.
        let before = r.screen.captures();
        let report = waiter.settle(&SettleOptions::default()).unwrap();
        assert_eq!((report.outcome, report.samples), (SettleOutcome::Cancelled, 0));
        assert_eq!(r.screen.captures(), before);
    }

    #[test]
    fn region_ignores_change_elsewhere() {
        let a = blank();
        let b = paint(&a, Rect::new(0.0, 0.0, 32.0, 32.0), WHITE);
        let c = paint(&b, Rect::new(100.0, 50.0, 8.0, 8.0), RED);
        let region = Rect::new(80.0, 40.0, 64.0, 48.0);
        let r = rig(vec![(0, a.clone()), (30, b.clone())]);
        let report = r.waiter.settle(&SettleOptions::default().with_region(region)).unwrap();
        assert_eq!(
            (report.outcome, report.changed, report.elapsed),
            (SettleOutcome::Stable, false, 100 * MS)
        );

        let r = rig(vec![(0, a), (30, b), (60, c)]);
        let report = r.waiter.settle(&SettleOptions::default().with_region(region)).unwrap();
        assert!(report.changed);
        assert_eq!(report.changed_rects, [Rect::new(96.0, 40.0, 16.0, 32.0)]);
        assert_eq!(report.changed_fraction, 2.0 / 12.0);

        let outside = SettleOptions::default().with_region(Rect::new(900.0, 900.0, 10.0, 10.0));
        assert!(matches!(r.waiter.settle(&outside), Err(Error::InvalidArgument(_))));
    }

    #[test]
    fn region_is_captured_cropped_unless_a_baseline_fixes_the_geometry() {
        let options = SettleOptions::default().with_region(Rect::new(1.0, 2.0, 3.0, 4.0));
        assert_eq!(
            options.effective_capture(true).target,
            CaptureTarget::Region(Rect::new(1.0, 2.0, 3.0, 4.0))
        );
        assert_eq!(options.effective_capture(false).target, CaptureTarget::MainDisplay);
        let uncropped = SettleOptions { crop_capture: false, ..options.clone() };
        assert_eq!(uncropped.effective_capture(true).target, CaptureTarget::MainDisplay);
        let mut window = options;
        window.capture.target = CaptureTarget::Window(cu_core::WindowId(3));
        assert_eq!(window.effective_capture(true).target, CaptureTarget::Window(cu_core::WindowId(3)));
    }

    #[test]
    fn a_baseline_reveals_change_that_finished_before_the_settle_began() {
        let a = blank();
        let b = paint(&a, Rect::new(0.0, 0.0, 64.0, 32.0), WHITE);
        let r = rig(vec![(0, b)]);
        let without = r.waiter.settle(&SettleOptions::default()).unwrap();
        assert!(!without.changed);
        let with = r.waiter.settle(&SettleOptions::default().with_baseline(a)).unwrap();
        assert_eq!(with.outcome, SettleOutcome::Stable);
        assert!(with.changed && with.net_changed);
        assert_eq!(with.first_change_after, Some(Duration::ZERO));
        assert_eq!(with.elapsed, 100 * MS);
    }

    #[test]
    fn with_a_screen_source_the_settle_sleeps_between_events() {
        let a = blank();
        let b = paint(&a, Rect::new(0.0, 0.0, 64.0, 32.0), WHITE);
        let r = rig(vec![(0, a), (40, b)]);
        let hub = ChangeHub::new();
        hub.declare(ChangeKinds::SCREEN);
        let sender = hub.sender();
        r.clock.at(40 * MS, move || {
            sender.send(ChangeKind::Screen);
        });
        let waiter = r.waiter.clone().with_hub(hub);
        let report = waiter.settle(&SettleOptions::default()).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Stable);
        assert_eq!(report.last_change_after, Some(40 * MS));
        assert_eq!(report.elapsed, 140 * MS);
        // Reference frame, one capture on the event, one confirming the quiet period.
        assert_eq!(report.samples, 3);
    }

    #[test]
    fn an_event_storm_is_rate_limited() {
        let r = rig_with(|clock| {
            ScriptedScreen::new(clock, |now| {
                let phase = (now.as_millis().min(100) % 200) as u8;
                paint(&blank(), Rect::new(0.0, 0.0, 160.0, 32.0), [phase, 0, 0, 255])
            })
        });
        let hub = ChangeHub::new();
        hub.declare(ChangeKinds::SCREEN);
        for t in 1..=100 {
            let sender = hub.sender();
            r.clock.at(t * MS, move || {
                sender.send(ChangeKind::Screen);
            });
        }
        let report = r.waiter.clone().with_hub(hub).settle(&SettleOptions::default()).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Stable);
        // 100 events over 100 ms at one capture per 8 ms, plus reference and confirmation.
        assert!(report.samples <= 16, "{} samples", report.samples);
        assert!(report.elapsed >= 200 * MS && report.elapsed <= 210 * MS, "{:?}", report.elapsed);
    }

    #[test]
    fn slow_captures_are_not_run_back_to_back() {
        let r = rig_with(|clock| {
            ScriptedScreen::timeline(clock, vec![(Duration::ZERO, blank())]).with_capture_cost(30 * MS)
        });
        let options = SettleOptions::default().with_quiet(300 * MS);
        let report = r.waiter.settle(&options).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Stable);
        // Each 30 ms capture is followed by at least 30 ms of sleep.
        assert!(report.samples <= 7, "{} samples", report.samples);
    }

    struct Denied;

    impl ScreenCapture for Denied {
        fn displays(&self) -> Result<Vec<DisplayInfo>> {
            Err(Error::PermissionDenied(cu_core::Permission::ScreenRecording))
        }
        fn capture(&self, _: &CaptureOptions) -> Result<Frame> {
            Err(Error::PermissionDenied(cu_core::Permission::ScreenRecording))
        }
        fn has_permission(&self) -> Option<bool> {
            Some(false)
        }
    }

    #[test]
    fn capture_errors_surface_and_no_input_is_sent() {
        let mock = MockComputer::new();
        let backend = Backend { screen: Arc::new(Denied), ..mock.backend() };
        let waiter = Waiter::new(backend).with_clock(Arc::new(ManualClock::new()));
        assert!(matches!(waiter.settle(&SettleOptions::default()), Err(Error::PermissionDenied(_))));
        let click = [Action::click(Point::new(1.0, 1.0))];
        assert!(matches!(
            waiter.act_and_settle(&click, &SettleOptions::after_action()),
            Err(Error::PermissionDenied(_))
        ));
        assert!(mock.events().is_empty());
    }

    #[test]
    fn act_distinguishes_nothing_happened_from_changed_and_settled() {
        let a = blank();
        let b = paint(&a, Rect::new(0.0, 0.0, 64.0, 32.0), WHITE);
        let click = [Action::click(Point::new(10.0, 10.0))];

        // Nothing happens: reported after the reaction window, not after max_wait.
        let r = rig(vec![(0, a.clone())]);
        let report = r.waiter.act_and_settle(&click, &SettleOptions::after_action()).unwrap();
        assert_eq!(report.effect, ActEffect::NoChange);
        assert_eq!((report.performed, report.elapsed), (1, 250 * MS));
        assert_eq!(r.mock.events().len(), 3);

        // The UI reacts 150 ms after the click — later than the quiet period, inside the
        // reaction window.
        let r = rig(vec![(0, a.clone()), (150, b.clone())]);
        let report = r.waiter.act_and_settle(&click, &SettleOptions::after_action()).unwrap();
        assert_eq!(report.effect, ActEffect::Settled);
        let settle = report.settle.unwrap();
        assert!(settle.changed && settle.elapsed <= 320 * MS);

        // The UI never stops changing.
        let r = rig_with(|clock| {
            ScriptedScreen::new(clock, |now| {
                let phase = (now.as_millis() / 10 % 200) as u8;
                paint(&blank(), Rect::new(0.0, 0.0, 160.0, 48.0), [phase, 0, 0, 255])
            })
        });
        let options = SettleOptions::after_action().with_max_wait(400 * MS);
        let report = r.waiter.act_and_settle(&click, &options).unwrap();
        assert_eq!(report.effect, ActEffect::Unsettled);
    }

    #[test]
    fn change_that_completes_during_the_action_is_still_seen() {
        let a = blank();
        let b = paint(&a, Rect::new(0.0, 0.0, 64.0, 32.0), WHITE);
        let r = rig(vec![(0, a), (10, b)]);
        let clock = r.clock.clone();
        // The action itself takes 50 ms; the screen changed 10 ms into it.
        let (value, report) = r
            .waiter
            .act_and_settle_with(
                |_| {
                    clock.advance(50 * MS);
                    Ok(7)
                },
                &SettleOptions::after_action(),
            )
            .unwrap();
        assert_eq!(value, 7);
        assert_eq!(report.effect, ActEffect::Settled);
        assert_eq!(report.action_time, 50 * MS);
        let settle = report.settle.unwrap();
        assert_eq!(settle.first_change_after, Some(Duration::ZERO));
        assert_eq!(settle.elapsed, 100 * MS);
        assert_eq!(report.elapsed, 150 * MS);
    }

    #[test]
    fn act_errors_and_cancellation() {
        let r = rig(vec![(0, blank())]);
        let abort = AbortSignal::new();
        let waiter = r.waiter.clone().with_abort(abort.clone());
        let trigger = abort.clone();
        r.clock.at(30 * MS, move || trigger.abort());
        let batch =
            [Action::click(Point::new(1.0, 1.0)), Action::Wait { ms: 100 }, Action::type_text("never")];
        let report = waiter.act_and_settle(&batch, &SettleOptions::after_action()).unwrap();
        assert_eq!((report.effect, report.performed), (ActEffect::Cancelled, 1));
        assert!(report.settle.is_none());
        assert_eq!(r.clock.now(), 30 * MS, "the wait inside the batch was interrupted");
        assert!(!r.mock.events().iter().any(|e| matches!(e, InputEvent::TypeText(_))));

        // Aborted before anything is sent: an error, and no input.
        r.mock.take_events();
        assert!(matches!(waiter.act_and_settle(&batch, &SettleOptions::default()), Err(Error::Cancelled(_))));
        assert!(r.mock.events().is_empty());

        // A failing action surfaces its error.
        let bad = [Action::Press { element: cu_core::ElementId::new("nope"), action: None }];
        assert!(matches!(
            r.waiter.act_and_settle(&bad, &SettleOptions::default()),
            Err(Error::StaleElement(_))
        ));
    }

    #[test]
    fn abort_during_the_settle_after_an_action_keeps_the_count() {
        let r = rig(vec![(0, blank())]);
        let abort = AbortSignal::new();
        let trigger = abort.clone();
        r.clock.at(40 * MS, move || trigger.abort());
        let waiter = r.waiter.clone().with_abort(abort);
        let batch = [Action::click(Point::new(1.0, 1.0)), Action::type_text("hi")];
        let report = waiter.act_and_settle(&batch, &SettleOptions::after_action()).unwrap();
        assert_eq!((report.effect, report.performed), (ActEffect::Cancelled, 2));
        assert_eq!(report.settle.unwrap().outcome, SettleOutcome::Cancelled);
        assert_eq!(report.elapsed, 40 * MS);
    }

    #[test]
    fn reports_serialize_with_millisecond_durations() {
        let a = blank();
        let b = paint(&a, Rect::new(0.0, 0.0, 64.0, 32.0), WHITE);
        let r = rig(vec![(0, a), (20, b)]);
        let click = [Action::click(Point::new(1.0, 1.0))];
        let report = r.waiter.act_and_settle(&click, &SettleOptions::after_action()).unwrap();
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["effect"], "settled");
        assert_eq!(json["performed"], 1);
        assert_eq!(json["settle"]["outcome"], "stable");
        assert_eq!(json["settle"]["elapsed_ms"], json["elapsed_ms"]);
        assert_eq!(json["settle"]["changed_rects"][0]["width"], 64.0);
        assert!(json["settle"].get("frame").is_none());
    }

    #[test]
    fn free_functions_run_on_the_real_clock() {
        let mock = MockComputer::new();
        let options = SettleOptions::default().with_quiet(20 * MS);
        let report = crate::settle(&mock.backend(), &options).unwrap();
        assert_eq!(report.outcome, SettleOutcome::Stable);
        assert!(!report.changed && report.elapsed >= 20 * MS);
        let click = [Action::click(Point::new(5.0, 5.0))];
        let report = crate::act_and_settle(&mock.backend(), &click, &options).unwrap();
        assert_eq!(report.effect, ActEffect::NoChange);
        assert_eq!(mock.events().len(), 3);
    }
}
