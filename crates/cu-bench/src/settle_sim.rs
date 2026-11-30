//! The settle experiment: event-driven settling (`cu-wait`) against the fixed post-action
//! sleeps competing stacks use, on scripted UI response profiles.
//!
//! **This is a simulation.** No real app, display or input is involved. The screen is a
//! [`cu_wait::testing::ScriptedScreen`] whose contents follow a per-trial script on a
//! [`cu_wait::ManualClock`]; the settle code under test is the real `cu-wait`
//! [`Waiter::act_and_settle_with`] and [`Waiter::settle`], unmodified, so its sampling
//! cadence, quiet-period and reaction-window logic and noise detection are exercised exactly as
//! shipped. What the simulation cannot tell us — how real apps time their redraws, what a real
//! capture costs, how often real UIs pause mid-animation — is stated as an assumption and has
//! to come from the live harness (`cu-bench live`, scenarios `S2/*`).
//!
//! # Design
//!
//! * **World.** After the action at `t_act`, the app commits its visual change(s) at times
//!   drawn per trial from the profile (log-normal around the nominal delay, median = nominal),
//!   and the compositor shows each commit from the next vsync tick (60 Hz, random phase).
//! * **Paired trials.** Trial *i* of a profile uses the same drawn world for every strategy
//!   (common random numbers), so strategy differences are not sampling noise between worlds.
//! * **Correctness.** An observation is *correct* when the frame it returns shows the UI's
//!   final content (spinner phase ignored); otherwise it is *stale*.
//! * **Metrics per (profile, strategy):** time from the action until the observation is in
//!   hand (`return`), stale rate with a Wilson 95% interval, and time to the first *correct*
//!   observation (`TTCO`) when the harness re-observes with the same strategy after a stale one
//!   (no model turn is counted here; [`crate::model`] prices a stale observation as a wasted
//!   model turn). `overhead` is return time minus the moment the final content became visible.
//!
//! Fixed sleeps are modelled as: act, sleep *S*, capture once.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{CaptureOptions, Frame, Rect, ScreenCapture};
use cu_wait::testing::{paint, solid, ScriptedScreen};
use cu_wait::{Clock, ManualClock, SettleOptions, Waiter};
use serde::{Deserialize, Serialize};

use crate::stats::{bootstrap_quantile_ci, mean, quantile_sorted, wilson_interval, Interval, Rng};

const MS: u64 = 1_000_000;

/// How the UI responds to the action.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Response {
    /// One visual change, committed `delay_ms` (median; jittered per trial) after the action.
    /// `delay_ms == 0` is "instant": the change shows on the next vsync.
    Step { delay_ms: f64 },
    /// A transition: starts after `start_ms`, then a new frame every vsync for `duration_ms`
    /// (a sheet sliding in), ending on the final content. Both medians, jittered per trial.
    Animated { start_ms: f64, duration_ms: f64 },
    /// The action has no visible effect.
    Never,
}

/// A scripted UI response profile.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Profile {
    pub name: &'static str,
    pub describe: &'static str,
    pub response: Response,
    /// A perpetual small spinner (one grid cell, a new phase every vsync) on screen throughout.
    pub spinner: bool,
}

/// The six profiles of the experiment, plus one robustness profile (`120ms+spinner`).
pub const PROFILES: &[Profile] = &[
    Profile {
        name: "instant",
        describe: "change committed at once; visible on the next vsync",
        response: Response::Step { delay_ms: 0.0 },
        spinner: false,
    },
    Profile {
        name: "30ms",
        describe: "one change ~30 ms after the action (a button highlight, a checkbox)",
        response: Response::Step { delay_ms: 30.0 },
        spinner: false,
    },
    Profile {
        name: "120ms",
        describe: "one change ~120 ms after the action (a menu, a popover, a list refresh)",
        response: Response::Step { delay_ms: 120.0 },
        spinner: false,
    },
    Profile {
        name: "400ms",
        describe: "one change ~400 ms after the action (a sheet after work, a network-backed view)",
        response: Response::Step { delay_ms: 400.0 },
        spinner: false,
    },
    Profile {
        name: "animated",
        describe: "starts ~40 ms after the action, then ~250 ms of per-frame animation (a sheet sliding in)",
        response: Response::Animated { start_ms: 40.0, duration_ms: 250.0 },
        spinner: false,
    },
    Profile {
        name: "never",
        describe: "the action has no visible effect",
        response: Response::Never,
        spinner: false,
    },
    Profile {
        name: "120ms+spinner",
        describe:
            "as 120ms, with a perpetual one-cell spinner elsewhere on screen (extra robustness profile)",
        response: Response::Step { delay_ms: 120.0 },
        spinner: true,
    },
];

/// How the harness decides when to observe after acting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Strategy {
    /// Sleep a fixed time, then capture once.
    Sleep { ms: u64, source: String },
    /// `cu-wait` `act_and_settle_with`, then (when stale) `settle` again.
    Settle { quiet_ms: u64, reaction_ms: u64, max_wait_ms: u64 },
}

impl Strategy {
    /// Short name used in tables and JSON.
    pub fn name(&self) -> String {
        match self {
            Strategy::Sleep { ms, .. } if ms % 1000 == 0 => format!("sleep {} s", ms / 1000),
            Strategy::Sleep { ms, .. } => format!("sleep {ms} ms"),
            Strategy::Settle { quiet_ms, reaction_ms, .. } => {
                format!("cu-wait settle (quiet {quiet_ms} ms, reaction {reaction_ms} ms)")
            }
        }
    }

    fn settle_options(&self) -> Option<SettleOptions> {
        match *self {
            Strategy::Settle { quiet_ms, reaction_ms, max_wait_ms } => Some(SettleOptions {
                quiet: Duration::from_millis(quiet_ms),
                reaction_window: Duration::from_millis(reaction_ms),
                max_wait: Duration::from_millis(max_wait_ms),
                ..SettleOptions::after_action()
            }),
            Strategy::Sleep { .. } => None,
        }
    }
}

/// The strategies compared: the fixed waits the landscape survey found
/// (`docs/research/landscape.md`, "Where others are slow") and three `cu-wait` settings —
/// the shipped `SettleOptions::after_action()` defaults and one variation of each knob.
pub fn strategies() -> Vec<Strategy> {
    let sleep = |ms: u64, source: &str| Strategy::Sleep { ms, source: source.into() };
    vec![
        sleep(150, "Ghost OS sleeps 150–300 ms around most actions (landscape.md, verified in source)"),
        sleep(300, "Synara's fixed 300 ms settle (landscape.md, vendor doc)"),
        sleep(
            1000,
            "cua-driver's window-change poll, up to 1,000 ms (landscape.md; used here as a fixed wait)",
        ),
        sleep(
            2000,
            "Anthropic reference demo: 2.0 s before each screenshot (landscape.md, verified in source)",
        ),
        Strategy::Settle { quiet_ms: 100, reaction_ms: 250, max_wait_ms: 3000 },
        Strategy::Settle { quiet_ms: 50, reaction_ms: 250, max_wait_ms: 3000 },
        Strategy::Settle { quiet_ms: 100, reaction_ms: 1000, max_wait_ms: 3000 },
    ]
}

/// Knobs of the experiment. Everything that is an assumption about the real world is here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimOptions {
    /// Trials per (profile, strategy).
    pub trials: usize,
    pub seed: u64,
    /// Virtual time one capture takes (the frame shows the screen as of the capture start).
    pub capture_ms: f64,
    /// Log-space standard deviation of the per-trial response-time jitter.
    pub jitter_sigma: f64,
    /// Display refresh rate.
    pub refresh_hz: f64,
    /// Give up re-observing after this many observations in one trial (TTCO then missing).
    pub max_observations: u32,
    /// Screen size in points (2x pixels).
    pub screen_pt: (f64, f64),
}

impl Default for SimOptions {
    fn default() -> Self {
        Self {
            trials: 1000,
            seed: 0x005E_771E,
            capture_ms: 5.0,
            jitter_sigma: 0.3,
            refresh_hz: 60.0,
            max_observations: 20,
            screen_pt: (320.0, 200.0),
        }
    }
}

/// The pre-rendered frames of one profile: `frames[content][spinner_phase]`.
pub struct Scene {
    frames: Vec<Vec<Frame>>,
    /// Frame data pointer → content state.
    content_of: HashMap<usize, usize>,
    /// The final content state.
    final_state: usize,
    /// Animation steps (content states 1..=steps; `steps` is final). 1 for a step change.
    steps: usize,
}

const SPINNER_PHASES: usize = 8;
const ANIMATION_STEPS: usize = 16;

fn data_key(frame: &Frame) -> usize {
    Arc::as_ptr(&frame.data) as *const u8 as usize
}

impl Scene {
    /// Render the frames for `profile` on a `w`×`h` point screen at 2x.
    pub fn new(profile: &Profile, (w, h): (f64, f64)) -> Scene {
        let bounds = Rect::new(0.0, 0.0, w, h);
        let base = solid((w * 2.0) as u32, (h * 2.0) as u32, bounds, [52, 52, 52, 255]);
        // A static window so the frame is not trivially uniform.
        let base = paint(&base, Rect::new(w * 0.1, h * 0.1, w * 0.8, h * 0.8), [236, 236, 236, 255]);
        let label = Rect::new(w * 0.2, h * 0.3, 40.0, 20.0);
        let (steps, contents): (usize, Vec<Frame>) = match profile.response {
            Response::Never => (1, vec![base.clone()]),
            Response::Step { .. } => (1, vec![base.clone(), paint(&base, label, [40, 120, 220, 255])]),
            Response::Animated { .. } => {
                let sheet_h = h * 0.5;
                let mut v = vec![base.clone()];
                for k in 1..=ANIMATION_STEPS {
                    let y = h * 0.1 - sheet_h + sheet_h * k as f64 / ANIMATION_STEPS as f64;
                    let r = Rect::new(w * 0.25, y.max(0.0), w * 0.5, (y + sheet_h - y.max(0.0)).max(1.0));
                    v.push(paint(&base, r, [200, 210, 230, 255]));
                }
                (ANIMATION_STEPS, v)
            }
        };
        let spinner = Rect::new(w - 20.0, h - 20.0, 12.0, 12.0);
        let frames: Vec<Vec<Frame>> = contents
            .iter()
            .map(|f| {
                if profile.spinner {
                    (0..SPINNER_PHASES)
                        .map(|p| {
                            let g = 60 + 20 * p as u8;
                            paint(f, spinner, [g, g, g, 255])
                        })
                        .collect()
                } else {
                    vec![f.clone()]
                }
            })
            .collect();
        let mut content_of = HashMap::new();
        for (c, row) in frames.iter().enumerate() {
            for f in row {
                content_of.insert(data_key(f), c);
            }
        }
        let final_state = if matches!(profile.response, Response::Never) { 0 } else { steps };
        Scene { frames, content_of, final_state, steps }
    }

    /// Content state shown by a frame this scene produced (`None` for a foreign frame).
    pub fn content(&self, frame: &Frame) -> Option<usize> {
        self.content_of.get(&data_key(frame)).copied()
    }

    /// Whether `frame` shows the final content.
    pub fn is_final(&self, frame: &Frame) -> bool {
        self.content(frame) == Some(self.final_state)
    }
}

/// One drawn world: when the app commits its change(s), and the vsync phase.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct World {
    pub response: WorldResponse,
    /// Vsync phase in ns (`0..period`).
    pub phase_ns: u64,
    pub period_ns: u64,
    pub spinner: bool,
}

/// The drawn timing of a [`Response`], in ns after the action.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WorldResponse {
    Step { at_ns: u64 },
    Animated { start_ns: u64, duration_ns: u64 },
    Never,
}

impl World {
    /// Draw a world for `profile`.
    pub fn draw(profile: &Profile, opts: &SimOptions, rng: &mut Rng) -> World {
        let period_ns = (1e9 / opts.refresh_hz).round() as u64;
        let jitter = |rng: &mut Rng, median_ms: f64, sigma: f64| -> u64 {
            (rng.lognormal(median_ms, sigma) * MS as f64).round().max(0.0) as u64
        };
        let response = match profile.response {
            Response::Step { delay_ms } => {
                WorldResponse::Step { at_ns: jitter(rng, delay_ms, opts.jitter_sigma) }
            }
            Response::Animated { start_ms, duration_ms } => WorldResponse::Animated {
                start_ns: jitter(rng, start_ms, opts.jitter_sigma),
                duration_ns: jitter(rng, duration_ms, opts.jitter_sigma * 0.5).max(period_ns),
            },
            Response::Never => WorldResponse::Never,
        };
        let phase_ns = (rng.unit() * period_ns as f64) as u64;
        World { response, phase_ns, period_ns, spinner: profile.spinner }
    }

    /// The last vsync tick at or before `t` (ns, may precede the phase origin).
    pub fn tick_at_or_before(&self, t: u64) -> i128 {
        let (t, p, per) = (t as i128, self.phase_ns as i128, self.period_ns as i128);
        p + (t - p).div_euclid(per) * per
    }

    /// The first vsync tick at or after `t`.
    pub fn tick_at_or_after(&self, t: u64) -> u64 {
        let before = self.tick_at_or_before(t);
        if before == t as i128 {
            t
        } else {
            (before + self.period_ns as i128) as u64
        }
    }

    /// Content state committed by the app `rel_ns` after the action.
    pub fn state_at(&self, rel_ns: i128, steps: usize) -> usize {
        if rel_ns < 0 {
            return 0;
        }
        let rel = rel_ns as u64;
        match self.response {
            WorldResponse::Never => 0,
            WorldResponse::Step { at_ns } => usize::from(rel >= at_ns),
            WorldResponse::Animated { start_ns, duration_ns } => {
                if rel < start_ns {
                    0
                } else if rel >= start_ns + duration_ns {
                    steps
                } else {
                    let k = ((rel - start_ns) as u128 * (steps as u128 - 1) / duration_ns as u128) as usize;
                    1 + k.min(steps - 2)
                }
            }
        }
    }

    /// Content state on screen at absolute time `now` for an action at `act` (`None` = not
    /// acted yet), and the spinner phase.
    pub fn visible(&self, now: u64, act: Option<u64>, steps: usize) -> (usize, usize) {
        let tick = self.tick_at_or_before(now);
        let state = act.map_or(0, |a| self.state_at(tick - a as i128, steps));
        let phase = if self.spinner {
            (tick.div_euclid(self.period_ns as i128).rem_euclid(SPINNER_PHASES as i128)) as usize
        } else {
            0
        };
        (state, phase)
    }

    /// When the final content first becomes visible, in ns after an action at `act`.
    pub fn completion_after(&self, act: u64) -> u64 {
        let last_commit = match self.response {
            WorldResponse::Never => return 0,
            WorldResponse::Step { at_ns } => at_ns,
            WorldResponse::Animated { start_ns, duration_ns } => start_ns + duration_ns,
        };
        self.tick_at_or_after(act + last_commit) - act
    }
}

/// Outcome of one trial of one strategy.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Trial {
    /// Action → first observation in hand.
    pub return_ns: u64,
    /// The first observation did not show the final content.
    pub stale: bool,
    /// Action → first correct observation (re-observing with the same strategy); `None` when
    /// no correct observation came within `max_observations`.
    pub ttco_ns: Option<u64>,
    /// Observations taken until the first correct one (or the cap).
    pub observations: u32,
    /// Action → final content first visible (the oracle; 0 for `never`).
    pub completion_ns: u64,
    /// Frames captured (cost proxy: each is a real capture in a live system).
    pub captures: u64,
}

const NOT_ACTED: u64 = u64::MAX;

/// Run one trial of `strategy` in `world`. `mock` provides the non-screen parts of the
/// backend and may be shared between trials.
pub fn run_trial(
    scene: &Arc<Scene>,
    world: World,
    strategy: &Strategy,
    opts: &SimOptions,
    mock: &MockComputer,
) -> cu_core::Result<Trial> {
    let clock = ManualClock::new();
    let act = Arc::new(AtomicU64::new(NOT_ACTED));
    let (sc, act_r) = (scene.clone(), act.clone());
    let screen = Arc::new(
        ScriptedScreen::new(&clock, move |now| {
            let a = act_r.load(Ordering::SeqCst);
            let (state, phase) =
                world.visible(now.as_nanos() as u64, (a != NOT_ACTED).then_some(a), sc.steps);
            sc.frames[state][phase].clone()
        })
        .with_capture_cost(Duration::from_secs_f64(opts.capture_ms / 1e3)),
    );
    let now_ns = |c: &ManualClock| c.now().as_nanos() as u64;
    let mut observations = 0u32;
    let t_act: u64;
    let first_frame: Frame;
    let mut last_frame: Frame;
    match strategy {
        Strategy::Sleep { ms, .. } => {
            t_act = now_ns(&clock);
            act.store(t_act, Ordering::SeqCst);
            clock.advance(Duration::from_millis(*ms));
            first_frame = screen.capture(&CaptureOptions::default())?;
            observations += 1;
            last_frame = first_frame.clone();
        }
        Strategy::Settle { .. } => {
            let options = strategy.settle_options().expect("settle strategy");
            let waiter =
                Waiter::new(ScriptedScreen::backend(&screen, mock)).with_clock(Arc::new(clock.clone()));
            let (t, report) = waiter.act_and_settle_with(
                |_| {
                    let t = now_ns(&clock);
                    act.store(t, Ordering::SeqCst);
                    Ok(t)
                },
                &options,
            )?;
            t_act = t;
            observations += 1;
            first_frame = report
                .settle
                .and_then(|s| s.frame)
                .ok_or_else(|| cu_core::Error::NotFound("settle returned no frame".into()))?;
            last_frame = first_frame.clone();
        }
    }
    let return_ns = now_ns(&clock) - t_act;
    let stale = !scene.is_final(&first_frame);
    let mut ttco_ns = (!stale).then_some(return_ns);
    while ttco_ns.is_none() && observations < opts.max_observations {
        last_frame = match strategy {
            Strategy::Sleep { ms, .. } => {
                clock.advance(Duration::from_millis(*ms));
                screen.capture(&CaptureOptions::default())?
            }
            Strategy::Settle { .. } => {
                let options = strategy.settle_options().expect("settle strategy");
                let waiter =
                    Waiter::new(ScriptedScreen::backend(&screen, mock)).with_clock(Arc::new(clock.clone()));
                waiter.settle(&options)?.frame.unwrap_or(last_frame)
            }
        };
        observations += 1;
        if scene.is_final(&last_frame) {
            ttco_ns = Some(now_ns(&clock) - t_act);
        }
    }
    Ok(Trial {
        return_ns,
        stale,
        ttco_ns,
        observations,
        completion_ns: world.completion_after(t_act),
        captures: screen.captures(),
    })
}

/// p50 / p90 / p99 of a set of durations, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Quantiles {
    pub p50: f64,
    pub p90: f64,
    pub p99: f64,
    pub mean: f64,
    /// Bootstrap 95% CI of the median.
    pub p50_ci: Option<Interval>,
}

impl Quantiles {
    /// Of nanosecond values; `None` when empty.
    pub fn of_ns(values: &[u64], seed: u64) -> Option<Quantiles> {
        if values.is_empty() {
            return None;
        }
        let mut v: Vec<f64> = values.iter().map(|&x| x as f64 / 1e6).collect();
        v.sort_unstable_by(f64::total_cmp);
        Some(Quantiles {
            p50: quantile_sorted(&v, 0.5),
            p90: quantile_sorted(&v, 0.9),
            p99: quantile_sorted(&v, 0.99),
            mean: mean(&v),
            p50_ci: bootstrap_quantile_ci(&v, 0.5, 2000, 0.95, seed),
        })
    }
}

/// Summary of one (profile, strategy) cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cell {
    pub profile: String,
    pub strategy: String,
    pub trials: usize,
    pub return_ms: Quantiles,
    pub stale_rate: f64,
    pub stale_ci: Option<Interval>,
    /// Time to the first correct observation, over trials that reached one.
    pub ttco_ms: Option<Quantiles>,
    /// Trials that never produced a correct observation within the cap.
    pub ttco_missing: usize,
    /// UI completion (the oracle), for reference.
    pub completion_ms: Quantiles,
    /// Median of `return − completion` over trials whose first observation was correct
    /// (how long after the UI was done the observation arrived).
    pub overhead_p50_ms: Option<f64>,
    pub observations_mean: f64,
    pub captures_mean: f64,
    /// Fraction of trials in which this strategy's TTCO was strictly shorter than the
    /// reference strategy's (the shipped `cu-wait` defaults) in the same world.
    pub faster_than_reference: Option<f64>,
}

impl Cell {
    fn of(profile: &str, strategy: &str, trials: &[Trial], reference: Option<&[Trial]>, seed: u64) -> Cell {
        let n = trials.len();
        let stale = trials.iter().filter(|t| t.stale).count();
        let ttco: Vec<u64> = trials.iter().filter_map(|t| t.ttco_ns).collect();
        let mut overhead: Vec<f64> = trials
            .iter()
            .filter(|t| !t.stale)
            .map(|t| (t.return_ns as f64 - t.completion_ns as f64) / 1e6)
            .collect();
        overhead.sort_unstable_by(f64::total_cmp);
        let faster = reference.map(|r| {
            let wins = trials
                .iter()
                .zip(r)
                .filter(|(a, b)| match (a.ttco_ns, b.ttco_ns) {
                    (Some(x), Some(y)) => x < y,
                    (Some(_), None) => true,
                    _ => false,
                })
                .count();
            wins as f64 / n.max(1) as f64
        });
        Cell {
            profile: profile.into(),
            strategy: strategy.into(),
            trials: n,
            return_ms: Quantiles::of_ns(&trials.iter().map(|t| t.return_ns).collect::<Vec<_>>(), seed)
                .expect("at least one trial"),
            stale_rate: stale as f64 / n.max(1) as f64,
            stale_ci: wilson_interval(stale, n, 1.959_964),
            ttco_ms: Quantiles::of_ns(&ttco, seed ^ 1),
            ttco_missing: n - ttco.len(),
            completion_ms: Quantiles::of_ns(
                &trials.iter().map(|t| t.completion_ns).collect::<Vec<_>>(),
                seed ^ 2,
            )
            .expect("at least one trial"),
            overhead_p50_ms: (!overhead.is_empty()).then(|| quantile_sorted(&overhead, 0.5)),
            observations_mean: mean(&trials.iter().map(|t| f64::from(t.observations)).collect::<Vec<_>>()),
            captures_mean: mean(&trials.iter().map(|t| t.captures as f64).collect::<Vec<_>>()),
            faster_than_reference: faster,
        }
    }
}

/// One row of the capture-cost sensitivity table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sensitivity {
    pub capture_ms: f64,
    pub profile: String,
    pub ttco_p50_ms: Option<f64>,
    pub return_p50_ms: f64,
    pub stale_rate: f64,
    pub captures_mean: f64,
}

/// Everything the experiment produced.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SimReport {
    pub options: SimOptions,
    pub profiles: Vec<Profile>,
    pub strategies: Vec<Strategy>,
    pub cells: Vec<Cell>,
    /// The shipped `cu-wait` defaults at other capture costs.
    pub sensitivity: Vec<Sensitivity>,
}

/// Index of the reference strategy (the shipped `cu-wait` after-action defaults) in
/// [`strategies`].
pub const REFERENCE: usize = 4;

/// Run every profile × strategy. Deterministic for given options.
pub fn run(opts: &SimOptions) -> cu_core::Result<SimReport> {
    let strategies = strategies();
    let mock = MockComputer::new();
    let mut cells = Vec::new();
    let mut sensitivity = Vec::new();
    for (pi, profile) in PROFILES.iter().enumerate() {
        let scene = Arc::new(Scene::new(profile, opts.screen_pt));
        let mut rng = Rng::new(opts.seed ^ (pi as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let worlds: Vec<World> = (0..opts.trials).map(|_| World::draw(profile, opts, &mut rng)).collect();
        let mut per: Vec<Vec<Trial>> = Vec::with_capacity(strategies.len());
        for s in &strategies {
            let trials = worlds
                .iter()
                .map(|w| run_trial(&scene, *w, s, opts, &mock))
                .collect::<cu_core::Result<Vec<_>>>()?;
            per.push(trials);
        }
        for (si, s) in strategies.iter().enumerate() {
            let reference = (si != REFERENCE).then(|| per[REFERENCE].as_slice());
            cells.push(Cell::of(profile.name, &s.name(), &per[si], reference, opts.seed ^ si as u64));
        }
        let reference = &strategies[REFERENCE];
        for capture_ms in [0.5, 20.0] {
            let o = SimOptions { capture_ms, ..opts.clone() };
            let trials = worlds
                .iter()
                .take(opts.trials.div_ceil(2))
                .map(|w| run_trial(&scene, *w, reference, &o, &mock))
                .collect::<cu_core::Result<Vec<_>>>()?;
            let c = Cell::of(profile.name, &reference.name(), &trials, None, 7);
            sensitivity.push(Sensitivity {
                capture_ms,
                profile: profile.name.into(),
                ttco_p50_ms: c.ttco_ms.map(|q| q.p50),
                return_p50_ms: c.return_ms.p50,
                stale_rate: c.stale_rate,
                captures_mean: c.captures_mean,
            });
        }
    }
    Ok(SimReport { options: opts.clone(), profiles: PROFILES.to_vec(), strategies, cells, sensitivity })
}

fn ms(x: f64) -> String {
    if x >= 100.0 {
        format!("{x:.0}")
    } else if x >= 10.0 {
        format!("{x:.1}")
    } else {
        format!("{x:.2}")
    }
}

impl SimReport {
    /// The cell for a profile and strategy name.
    pub fn cell(&self, profile: &str, strategy: &str) -> Option<&Cell> {
        self.cells.iter().find(|c| c.profile == profile && c.strategy == strategy)
    }

    /// The assumptions, as printed at the top of the report.
    pub fn assumptions(&self) -> Vec<String> {
        let o = &self.options;
        vec![
            "SIMULATION, not a measurement of any real app: a scripted screen on a virtual clock. The settle \
             code is the real cu-wait `act_and_settle_with` / `settle`, unmodified."
                .into(),
            format!(
                "Response times are log-normal around each profile's nominal delay (median = nominal, σ = {} in \
                 log space; animation duration σ = {}), drawn per trial; trial i uses the same drawn world for \
                 every strategy.",
                o.jitter_sigma,
                o.jitter_sigma * 0.5
            ),
            format!(
                "The compositor shows a commit from the next {:.0} Hz vsync (random phase per trial).",
                o.refresh_hz
            ),
            format!(
                "Each capture costs {} ms of virtual time and shows the screen as of its start (the sensitivity \
                 table varies this). The capture cost of the real system is not measured on this machine yet.",
                o.capture_ms
            ),
            "Correct = the returned frame shows the UI's final content (spinner phase ignored). Stale = anything \
             else. TTCO re-observes with the same strategy after a stale observation and counts no model turn; \
             `cu-bench model` prices a stale observation as one wasted model turn (its best case — acting on \
             a stale screen can also cause a wrong action, which nothing here prices)."
                .into(),
            format!(
                "{} trials per cell; {} strategies × {} profiles; seed {:#x}; up to {} observations per trial.",
                o.trials,
                self.strategies.len(),
                self.profiles.len(),
                o.seed,
                o.max_observations
            ),
            "Not modelled: event-driven waking (cu-wait can sleep until a ChangeSource reports a frame; here it \
             polls), apps that pause mid-transition for longer than the quiet period, multi-step UI flows, \
             capture failures."
                .into(),
        ]
    }

    /// The Markdown write-up: assumptions, one table per profile, the sensitivity table.
    pub fn to_markdown(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "## Settle versus fixed sleeps (scripted simulation)\n");
        s.push_str("> **This is a simulation, not a live measurement.** It shows how the shipped `cu-wait` settle \
                    logic behaves against fixed post-action sleeps on scripted UI timings. Whether real apps \
                    behave like these profiles is what the live `S2` scenarios (see `RUNBOOK.md`) must confirm.\n\n");
        s.push_str("Assumptions:\n\n");
        for a in self.assumptions() {
            let _ = writeln!(s, "- {a}");
        }
        s.push_str("\nWhere the fixed waits come from:\n\n");
        for st in &self.strategies {
            if let Strategy::Sleep { source, .. } = st {
                let _ = writeln!(s, "- **{}**: {source}", st.name());
            }
        }
        let reference = self.strategies[REFERENCE].name();
        let _ = writeln!(
            s,
            "\nColumns: *return* = action → observation in hand; *stale* = first observation did not show the final \
             content (Wilson 95% CI); *TTCO* = action → first correct observation, re-observing with the same \
             strategy; *overhead* = return − moment the final content became visible (correct trials); *captures* = \
             frames grabbed per trial; *beats ref* = share of paired trials where this strategy's TTCO was \
             shorter than {reference}'s. Times in ms.\n"
        );
        for p in &self.profiles {
            let first = self.cells.iter().find(|c| c.profile == p.name);
            let _ = writeln!(
                s,
                "### `{}` — {}\n\nUI final content visible after: p50 {} ms, p90 {} ms, p99 {} ms.\n",
                p.name,
                p.describe,
                first.map_or("-".into(), |c| ms(c.completion_ms.p50)),
                first.map_or("-".into(), |c| ms(c.completion_ms.p90)),
                first.map_or("-".into(), |c| ms(c.completion_ms.p99)),
            );
            s.push_str("| strategy | return p50 | return p99 | stale | TTCO p50 (95% CI) | TTCO p99 | overhead p50 | captures | beats ref |\n");
            s.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|\n");
            for c in self.cells.iter().filter(|c| c.profile == p.name) {
                let ttco = c.ttco_ms.map_or("—".into(), |q| {
                    let ci = q.p50_ci.map_or(String::new(), |i| format!(" ({}–{})", ms(i.lo), ms(i.hi)));
                    format!("{}{ci}", ms(q.p50))
                });
                let ttco99 = c.ttco_ms.map_or("—".into(), |q| ms(q.p99));
                let missing = if c.ttco_missing > 0 {
                    format!(" ({} never correct)", c.ttco_missing)
                } else {
                    String::new()
                };
                let _ = writeln!(
                    s,
                    "| {} | {} | {} | {:.1}% [{}] | {ttco}{missing} | {ttco99} | {} | {:.1} | {} |",
                    if c.strategy == reference { format!("**{}**", c.strategy) } else { c.strategy.clone() },
                    ms(c.return_ms.p50),
                    ms(c.return_ms.p99),
                    c.stale_rate * 100.0,
                    c.stale_ci.map_or("-".into(), |i| format!("{:.1}–{:.1}", i.lo * 100.0, i.hi * 100.0)),
                    c.overhead_p50_ms.map_or("—".into(), ms),
                    c.captures_mean,
                    c.faster_than_reference.map_or("ref".into(), |f| format!("{:.0}%", f * 100.0)),
                );
            }
            s.push('\n');
        }
        let _ = writeln!(
            s,
            "### Sensitivity to capture cost ({reference})\n\n\
             | profile | capture | return p50 | TTCO p50 | stale | captures |\n|---|---:|---:|---:|---:|---:|"
        );
        for p in &self.profiles {
            let base = self.cell(p.name, &reference);
            if let Some(c) = base {
                let _ = writeln!(
                    s,
                    "| `{}` | {} ms | {} | {} | {:.1}% | {:.1} |",
                    p.name,
                    self.options.capture_ms,
                    ms(c.return_ms.p50),
                    c.ttco_ms.map_or("—".into(), |q| ms(q.p50)),
                    c.stale_rate * 100.0,
                    c.captures_mean
                );
            }
            for r in self.sensitivity.iter().filter(|r| r.profile == p.name) {
                let _ = writeln!(
                    s,
                    "| `{}` | {} ms | {} | {} | {:.1}% | {:.1} |",
                    r.profile,
                    r.capture_ms,
                    ms(r.return_p50_ms),
                    r.ttco_p50_ms.map_or("—".into(), ms),
                    r.stale_rate * 100.0,
                    r.captures_mean
                );
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(trials: usize, sigma: f64) -> SimOptions {
        SimOptions { trials, jitter_sigma: sigma, ..SimOptions::default() }
    }

    fn profile(name: &str) -> &'static Profile {
        PROFILES.iter().find(|p| p.name == name).unwrap()
    }

    fn one(name: &str, strategy: &Strategy, sigma: f64, seed: u64) -> Trial {
        let o = opts(1, sigma);
        let p = profile(name);
        let scene = Arc::new(Scene::new(p, o.screen_pt));
        let world = World::draw(p, &o, &mut Rng::new(seed));
        run_trial(&scene, world, strategy, &o, &MockComputer::new()).unwrap()
    }

    fn sleep(ms: u64) -> Strategy {
        Strategy::Sleep { ms, source: String::new() }
    }

    fn reference() -> Strategy {
        strategies()[REFERENCE].clone()
    }

    #[test]
    fn vsync_and_state_math() {
        let w = World {
            response: WorldResponse::Step { at_ns: 30 * MS },
            phase_ns: 5 * MS,
            period_ns: 16 * MS,
            spinner: false,
        };
        assert_eq!(w.tick_at_or_before(5 * MS), 5 * MS as i128);
        assert_eq!(w.tick_at_or_before(20 * MS), 5 * MS as i128);
        assert_eq!(w.tick_at_or_before(21 * MS), 21 * MS as i128);
        assert_eq!(w.tick_at_or_before(MS), -11 * MS as i128);
        assert_eq!(w.tick_at_or_after(6 * MS), 21 * MS);
        assert_eq!(w.tick_at_or_after(21 * MS), 21 * MS);
        // Act at 10 ms: commit at 40 ms, first tick at or after it is 53 ms → 43 ms after.
        assert_eq!(w.completion_after(10 * MS), 43 * MS);
        assert_eq!(w.visible(52 * MS, Some(10 * MS), 1).0, 0, "tick 37 ms is before the commit");
        assert_eq!(w.visible(53 * MS, Some(10 * MS), 1).0, 1);
        assert_eq!(w.visible(53 * MS, None, 1).0, 0);
        let a = World { response: WorldResponse::Animated { start_ns: 10 * MS, duration_ns: 100 * MS }, ..w };
        assert_eq!(a.state_at(5 * MS as i128, 16), 0);
        assert_eq!(a.state_at(10 * MS as i128, 16), 1);
        assert_eq!(a.state_at(109 * MS as i128, 16), 15);
        assert_eq!(a.state_at(110 * MS as i128, 16), 16);
        let never = World { response: WorldResponse::Never, ..w };
        assert_eq!(never.completion_after(123), 0);
    }

    #[test]
    fn scene_identifies_content_regardless_of_spinner() {
        let p = profile("120ms+spinner");
        let scene = Scene::new(p, (320.0, 200.0));
        assert_eq!(scene.frames.len(), 2);
        assert_eq!(scene.frames[0].len(), SPINNER_PHASES);
        assert!(scene.is_final(&scene.frames[1][3]));
        assert!(!scene.is_final(&scene.frames[0][3]));
        let anim = Scene::new(profile("animated"), (320.0, 200.0));
        assert_eq!(anim.frames.len(), ANIMATION_STEPS + 1);
        assert_eq!(anim.final_state, ANIMATION_STEPS);
        // Every animation frame is distinct, so the differ sees motion every vsync.
        let mut keys: Vec<_> = anim.frames.iter().map(|r| r[0].data.clone()).collect();
        keys.dedup();
        assert_eq!(keys.len(), ANIMATION_STEPS + 1);
        let never = Scene::new(profile("never"), (320.0, 200.0));
        assert!(never.is_final(&never.frames[0][0]));
    }

    #[test]
    fn fixed_sleeps_are_stale_exactly_when_too_short() {
        // No jitter: 400 ms response.
        let t = one("400ms", &sleep(150), 0.0, 1);
        assert!(t.stale);
        // Re-observing every 150 ms: 150, 300 (stale), 450 (correct) plus three captures.
        assert_eq!(t.observations, 3);
        assert_eq!(t.ttco_ns, Some(450 * MS + 15 * MS));
        let t = one("400ms", &sleep(1000), 0.0, 1);
        assert!(!t.stale);
        assert_eq!(t.return_ns, 1005 * MS);
        for p in PROFILES {
            let t = one(p.name, &sleep(2000), 0.0, 3);
            assert!(!t.stale, "{}", p.name);
        }
        // An action with no effect: any wait is "correct", the sleep is pure cost.
        let t = one("never", &sleep(300), 0.3, 9);
        assert!(!t.stale && t.return_ns == 305 * MS && t.completion_ns == 0);
    }

    #[test]
    fn settle_returns_shortly_after_the_ui_is_done() {
        for name in ["instant", "30ms", "120ms", "animated"] {
            for seed in 0..5 {
                let t = one(name, &reference(), 0.3, seed);
                assert!(!t.stale, "{name} seed {seed}: {t:?}");
                assert!(t.return_ns >= t.completion_ns, "{name}: returned before the UI was done: {t:?}");
                // Quiet period (100 ms) plus sampling granularity (≤ 64 ms poll + one capture).
                let over = t.return_ns - t.completion_ns;
                assert!((100 * MS..=190 * MS).contains(&over), "{name} seed {seed}: overhead {over}");
            }
        }
        // No effect: concluded after the 250 ms reaction window.
        let t = one("never", &reference(), 0.3, 1);
        assert!(!t.stale);
        assert!(t.return_ns >= 250 * MS && t.return_ns < 330 * MS, "{t:?}");
    }

    #[test]
    fn settle_reaction_window_bounds_slow_responses() {
        // A 400 ms response is later than the 250 ms reaction window: the default settle
        // concludes "no change" and is stale; re-observing then finds the change.
        let t = one("400ms", &reference(), 0.0, 1);
        assert!(t.stale, "{t:?}");
        assert!(t.return_ns < 400 * MS);
        let ttco = t.ttco_ns.unwrap();
        assert!(ttco > 500 * MS && ttco < 700 * MS, "{ttco}");
        // A 1 s reaction window waits for it.
        let long = Strategy::Settle { quiet_ms: 100, reaction_ms: 1000, max_wait_ms: 3000 };
        let t = one("400ms", &long, 0.0, 1);
        assert!(!t.stale && t.return_ns > 500 * MS && t.return_ns < 600 * MS, "{t:?}");
    }

    #[test]
    fn spinner_is_written_off_as_noise() {
        let t = one("120ms+spinner", &reference(), 0.0, 2);
        assert!(!t.stale, "{t:?}");
        assert!(
            t.return_ns < 3000 * MS,
            "a perpetual spinner must not hold the settle until max_wait: {t:?}"
        );
    }

    #[test]
    fn run_is_deterministic_and_complete() {
        let o = SimOptions { trials: 12, ..SimOptions::default() };
        let a = run(&o).unwrap();
        let b = run(&o).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.cells.len(), PROFILES.len() * strategies().len());
        assert_eq!(a.sensitivity.len(), PROFILES.len() * 2);
        let md = a.to_markdown();
        assert!(md.contains("simulation") && md.contains("`400ms`") && md.contains("sleep 2 s"));
        assert!(md.contains("Anthropic reference demo"));
        assert!(
            md.contains("| **cu-wait settle (quiet 100 ms, reaction 250 ms)** |"),
            "reference row bold and closed"
        );
        let c = a.cell("400ms", "sleep 150 ms").unwrap();
        assert!(c.stale_rate > 0.9);
        assert!(c.stale_ci.unwrap().contains(c.stale_rate));
        let json = serde_json::to_string(&a).unwrap();
        assert!(json.contains("\"stale_rate\""));
    }
}
