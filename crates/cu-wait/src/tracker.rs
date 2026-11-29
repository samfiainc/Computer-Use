//! The settle state machine: fed frame deltas with timestamps, it decides when the screen has
//! been quiet for long enough, separating real change from background noise.
//!
//! It owns no clock and captures nothing, so it can be driven by a polling loop (as
//! [`Waiter::settle`](crate::Waiter::settle) does) or directly by a platform frame stream.

use std::time::Duration;

use cu_core::Rect;

use crate::diff::FrameDelta;

/// Recognising change that never stops and should not hold up a settle: spinners, blinking
/// carets, clocks, small looping animations.
///
/// A grid cell is treated as noise once it has changed in at least `min_repeats` samples
/// spread over at least `min_span`. A one-off transition (a button highlight fading over
/// 200 ms) does not last long enough to qualify; a spinner does after `min_span`. Noise is
/// only suppressed while it covers at most `max_fraction` of the watched area, so a video or
/// a full-page animation is never mistaken for it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseOptions {
    /// How many samples must show the cell changing (default 3).
    pub min_repeats: u16,
    /// Minimum time between the cell's first and latest change (default 500 ms).
    pub min_span: Duration,
    /// Largest share of the watched area that may be written off as noise (default 0.02).
    pub max_fraction: f64,
}

impl Default for NoiseOptions {
    fn default() -> Self {
        Self { min_repeats: 3, min_span: Duration::from_millis(500), max_fraction: 0.02 }
    }
}

/// Which changes do not count.
#[derive(Debug, Clone, PartialEq)]
pub struct Tolerance {
    /// Rectangles (global points) whose contents are ignored entirely, e.g. the menu-bar
    /// clock.
    pub masks: Vec<Rect>,
    /// A sample whose total changed area is at most this many square points is ignored
    /// (default 0: every change counts). Note the differ reports whole grid cells, 256 pt²
    /// each with the defaults on a 2x display.
    pub ignore_area: f64,
    /// Automatic detection of perpetual small-area change; `None` disables it.
    pub noise: Option<NoiseOptions>,
}

impl Default for Tolerance {
    fn default() -> Self {
        Self { masks: Vec::new(), ignore_area: 0.0, noise: Some(NoiseOptions::default()) }
    }
}

impl Tolerance {
    /// Every unmasked pixel change counts and nothing is written off as noise.
    pub fn strict() -> Self {
        Self { masks: Vec::new(), ignore_area: 0.0, noise: None }
    }
}

/// Timing rules for [`SettleTracker`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackerTiming {
    /// The screen must go this long without significant change.
    pub quiet: Duration,
    /// Never stable before this much time has passed since the start.
    pub min_wait: Duration,
    /// While no change at all has been seen, keep waiting this long for one to begin.
    pub reaction_window: Duration,
}

const MAX_CELLS: usize = 1 << 16;
const MAX_REPORTED_RECTS: usize = 8;

/// Tracks where and when the watched area changed and answers "is it stable yet?".
#[derive(Debug, Clone)]
pub struct SettleTracker {
    area: Rect,
    cell: f64,
    cols: usize,
    rows: usize,
    start: Duration,
    timing: TrackerTiming,
    ignore_area: f64,
    noise: Option<NoiseOptions>,
    hits: Vec<u16>,
    first: Vec<Duration>,
    last: Vec<Duration>,
    /// Cells with at least one hit, in first-hit order.
    touched: Vec<u32>,
    noisy: Vec<bool>,
    /// Cells that meet the noise criteria (whether or not noise is currently suppressed).
    qualified: Vec<bool>,
    candidates: usize,
    any_noisy: bool,
    first_change: Option<Duration>,
    last_change: Option<Duration>,
    last_observed: Duration,
}

impl SettleTracker {
    /// Track `area` (global points) from time `start`. `cell` is the bookkeeping grid's cell
    /// edge in points; 16 matches [`SampledDiffer`](crate::SampledDiffer)'s default on a 2x
    /// display. The grid is coarsened automatically for very large areas.
    pub fn new(area: Rect, cell: f64, start: Duration, timing: TrackerTiming, tolerance: &Tolerance) -> Self {
        let mut cell = if cell.is_finite() && cell > 0.0 { cell } else { 16.0 };
        let dims = |cell: f64| {
            (((area.width / cell).ceil() as usize).max(1), ((area.height / cell).ceil() as usize).max(1))
        };
        while dims(cell).0.saturating_mul(dims(cell).1) > MAX_CELLS {
            cell *= 2.0;
        }
        let (cols, rows) = dims(cell);
        let n = cols * rows;
        Self {
            area,
            cell,
            cols,
            rows,
            start,
            timing,
            ignore_area: tolerance.ignore_area,
            noise: tolerance.noise,
            hits: vec![0; n],
            first: vec![Duration::ZERO; n],
            last: vec![Duration::ZERO; n],
            touched: Vec::new(),
            noisy: vec![false; n],
            qualified: vec![false; n],
            candidates: 0,
            any_noisy: false,
            first_change: None,
            last_change: None,
            last_observed: start,
        }
    }

    /// The column and row ranges of the grid cells `rect` touches.
    fn cells(&self, rect: &Rect) -> Option<(usize, usize, usize, usize)> {
        let r = rect.intersection(&self.area)?;
        let lo = |v: f64, max: usize| ((v / self.cell + 1e-6).floor().max(0.0) as usize).min(max);
        let hi = |v: f64, max: usize| ((v / self.cell - 1e-6).ceil().max(0.0) as usize).min(max);
        let (c0, c1) = (lo(r.x - self.area.x, self.cols), hi(r.right() - self.area.x, self.cols));
        let (r0, r1) = (lo(r.y - self.area.y, self.rows), hi(r.bottom() - self.area.y, self.rows));
        (c0 < c1 && r0 < r1).then_some((c0, c1, r0, r1))
    }

    /// Record the difference between the previous sample and the one taken at `at` (same
    /// clock as `start`; samples must be fed in time order). Returns whether the sample
    /// contained change that counts — not ignored for size, not noise.
    pub fn observe(&mut self, at: Duration, delta: &FrameDelta) -> bool {
        self.last_observed = at;
        if delta.is_empty() {
            return false;
        }
        let in_area: f64 =
            delta.rects.iter().filter_map(|r| r.intersection(&self.area)).map(|r| r.area()).sum();
        if in_area <= self.ignore_area {
            return false;
        }
        let mut any_hit = false;
        for rect in &delta.rects {
            let Some((c0, c1, r0, r1)) = self.cells(rect) else { continue };
            for row in r0..r1 {
                for col in c0..c1 {
                    let i = row * self.cols + col;
                    // Overlapping rectangles in one delta count once.
                    if self.hits[i] > 0 && self.last[i] == at {
                        continue;
                    }
                    if self.hits[i] == 0 {
                        self.first[i] = at;
                        self.touched.push(i as u32);
                    }
                    self.hits[i] = self.hits[i].saturating_add(1);
                    self.last[i] = at;
                    any_hit = true;
                    // Qualifying as noise is permanent: hits and span only grow.
                    if let (false, Some(noise)) = (self.qualified[i], &self.noise) {
                        if self.hits[i] >= noise.min_repeats
                            && at.saturating_sub(self.first[i]) >= noise.min_span
                        {
                            self.qualified[i] = true;
                            self.candidates += 1;
                        }
                    }
                }
            }
        }
        if !any_hit {
            return false;
        }
        let allowed = self.candidates > 0
            && self.noise.is_some_and(|noise| {
                self.candidates as f64 <= noise.max_fraction * (self.cols * self.rows) as f64
            });
        if !allowed && !self.any_noisy {
            // The common case: nothing is or was noise, so every hit is significant.
            self.first_change.get_or_insert(at);
            self.last_change = Some(at);
            return true;
        }
        // Classification is retroactive: once a cell is noise, none of its history counts,
        // so the change times are recomputed from the cells that are left.
        let (mut first, mut last, mut significant_hit) = (None::<Duration>, None::<Duration>, false);
        for &i in &self.touched {
            let i = i as usize;
            self.noisy[i] = allowed && self.qualified[i];
            if !self.noisy[i] {
                first = Some(first.map_or(self.first[i], |f| f.min(self.first[i])));
                last = Some(last.map_or(self.last[i], |l| l.max(self.last[i])));
                significant_hit |= self.last[i] == at;
            }
        }
        self.any_noisy = allowed;
        self.first_change = first;
        self.last_change = last;
        significant_hit
    }

    /// Whether `delta` touches anything that is not noise (and is large enough to count),
    /// without recording it. Used to compare a final frame against a baseline.
    pub fn is_significant(&self, delta: &FrameDelta) -> bool {
        let in_area: f64 =
            delta.rects.iter().filter_map(|r| r.intersection(&self.area)).map(|r| r.area()).sum();
        if delta.is_empty() || in_area <= self.ignore_area {
            return false;
        }
        delta.rects.iter().filter_map(|r| self.cells(r)).any(|(c0, c1, r0, r1)| {
            (r0..r1).any(|row| (c0..c1).any(|col| !self.noisy[row * self.cols + col]))
        })
    }

    /// The earliest time at which the area can be called stable, provided no further
    /// significant change is observed. Stability at time `t` additionally needs a sample
    /// taken at or after `t`; see [`is_stable`](SettleTracker::is_stable).
    pub fn ready_at(&self) -> Duration {
        let quiet_from = self.last_change.unwrap_or(self.start);
        let mut ready = (quiet_from + self.timing.quiet).max(self.start + self.timing.min_wait);
        if self.last_change.is_none() {
            ready = ready.max(self.start + self.timing.reaction_window);
        }
        ready
    }

    /// True when the latest sample was taken late enough to prove the quiet period.
    pub fn is_stable(&self) -> bool {
        self.last_observed >= self.ready_at()
    }

    /// Whether any significant change has been observed.
    pub fn changed(&self) -> bool {
        self.last_change.is_some()
    }

    /// When the first significant change was observed.
    pub fn first_change(&self) -> Option<Duration> {
        self.first_change
    }

    /// When the latest significant change was observed.
    pub fn last_change(&self) -> Option<Duration> {
        self.last_change
    }

    /// Time of the latest sample.
    pub fn last_observed(&self) -> Duration {
        self.last_observed
    }

    /// How long the area had been quiet as of the latest sample.
    pub fn quiet_for(&self) -> Duration {
        self.last_observed.saturating_sub(self.last_change.unwrap_or(self.start))
    }

    /// The tracked area.
    pub fn area(&self) -> Rect {
        self.area
    }

    /// The share of the area that changed significantly at some point, 0.0..=1.0.
    pub fn changed_fraction(&self) -> f64 {
        let n = self.touched.iter().filter(|&&i| !self.noisy[i as usize]).count();
        n as f64 / (self.cols * self.rows) as f64
    }

    /// Where significant change happened, as at most eight rectangles in global points.
    pub fn changed_rects(&self) -> Vec<Rect> {
        self.regions(false)
    }

    /// The bounding box of all significant change.
    pub fn changed_bounds(&self) -> Option<Rect> {
        self.changed_rects().into_iter().reduce(|a, b| a.union(&b))
    }

    /// Where change was written off as noise, as at most eight rectangles in global points.
    pub fn noise_rects(&self) -> Vec<Rect> {
        self.regions(true)
    }

    fn regions(&self, noisy: bool) -> Vec<Rect> {
        // One box per cell, in grid units; then merge boxes that touch, widening the notion
        // of "touch" until few enough remain.
        let mut boxes: Vec<[usize; 4]> = self
            .touched
            .iter()
            .map(|&i| i as usize)
            .filter(|&i| self.noisy[i] == noisy)
            .map(|i| [i % self.cols, i / self.cols, i % self.cols + 1, i / self.cols + 1])
            .collect();
        boxes.sort_unstable_by_key(|b| (b[1], b[0]));
        // Cheap first pass: join horizontal runs so the quadratic merge sees far fewer boxes.
        let mut runs: Vec<[usize; 4]> = Vec::new();
        for b in boxes {
            match runs.last_mut() {
                Some(last) if last[1] == b[1] && last[2] == b[0] => last[2] = b[2],
                _ => runs.push(b),
            }
        }
        let mut gap = 0;
        loop {
            merge_touching(&mut runs, gap);
            if runs.len() <= MAX_REPORTED_RECTS {
                break;
            }
            gap = (gap * 2).max(1);
        }
        runs.sort_unstable_by_key(|b| (b[1], b[0]));
        runs.iter()
            .filter_map(|b| {
                Rect::new(
                    self.area.x + b[0] as f64 * self.cell,
                    self.area.y + b[1] as f64 * self.cell,
                    (b[2] - b[0]) as f64 * self.cell,
                    (b[3] - b[1]) as f64 * self.cell,
                )
                .intersection(&self.area)
            })
            .collect()
    }
}

/// Merge boxes (`[x0, y0, x1, y1]`, end-exclusive) that overlap or lie within `gap` cells of
/// each other, repeating until none do.
fn merge_touching(boxes: &mut Vec<[usize; 4]>, gap: usize) {
    let near = |a: &[usize; 4], b: &[usize; 4]| {
        a[0] <= b[2] + gap && b[0] <= a[2] + gap && a[1] <= b[3] + gap && b[1] <= a[3] + gap
    };
    let mut merged = true;
    while merged {
        merged = false;
        let mut i = 0;
        while i < boxes.len() {
            let mut j = i + 1;
            while j < boxes.len() {
                if near(&boxes[i], &boxes[j]) {
                    let b = boxes.swap_remove(j);
                    let a = &mut boxes[i];
                    *a = [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])];
                    merged = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);
    const AREA: Rect = Rect::new(0.0, 0.0, 320.0, 160.0);

    fn timing(quiet: u32, min_wait: u32, reaction: u32) -> TrackerTiming {
        TrackerTiming { quiet: quiet * MS, min_wait: min_wait * MS, reaction_window: reaction * MS }
    }

    fn delta(rects: &[Rect]) -> FrameDelta {
        FrameDelta { rects: rects.to_vec() }
    }

    fn tracker(t: TrackerTiming) -> SettleTracker {
        SettleTracker::new(AREA, 16.0, Duration::ZERO, t, &Tolerance::default())
    }

    #[test]
    fn quiet_screen_is_stable_after_the_quiet_period() {
        let mut t = tracker(timing(100, 0, 0));
        assert_eq!(t.ready_at(), 100 * MS);
        assert!(!t.is_stable());
        assert!(!t.observe(50 * MS, &FrameDelta::default()));
        assert!(!t.is_stable());
        t.observe(100 * MS, &FrameDelta::default());
        assert!(t.is_stable() && !t.changed());
        assert_eq!(t.quiet_for(), 100 * MS);
        assert!(t.changed_rects().is_empty() && t.changed_bounds().is_none());
    }

    #[test]
    fn change_restarts_the_quiet_period() {
        let mut t = tracker(timing(100, 0, 0));
        assert!(t.observe(60 * MS, &delta(&[Rect::new(16.0, 16.0, 32.0, 16.0)])));
        assert_eq!(t.ready_at(), 160 * MS);
        assert!(t.observe(90 * MS, &delta(&[Rect::new(160.0, 80.0, 16.0, 16.0)])));
        assert_eq!((t.first_change(), t.last_change()), (Some(60 * MS), Some(90 * MS)));
        t.observe(189 * MS, &FrameDelta::default());
        assert!(!t.is_stable());
        t.observe(190 * MS, &FrameDelta::default());
        assert!(t.is_stable() && t.changed());
        assert_eq!(
            t.changed_rects(),
            [Rect::new(16.0, 16.0, 32.0, 16.0), Rect::new(160.0, 80.0, 16.0, 16.0)]
        );
        assert_eq!(t.changed_bounds(), Some(Rect::new(16.0, 16.0, 160.0, 80.0)));
        assert_eq!(t.changed_fraction(), 3.0 / 200.0);
    }

    #[test]
    fn min_wait_and_reaction_window_hold_back_stability() {
        let mut t = tracker(timing(50, 200, 0));
        t.observe(100 * MS, &FrameDelta::default());
        assert!(!t.is_stable());
        assert_eq!(t.ready_at(), 200 * MS);

        // Reaction window applies only until something changes.
        let mut t = tracker(timing(50, 0, 300));
        assert_eq!(t.ready_at(), 300 * MS);
        t.observe(20 * MS, &delta(&[Rect::new(0.0, 0.0, 16.0, 16.0)]));
        assert_eq!(t.ready_at(), 70 * MS);
    }

    #[test]
    fn rects_outside_the_area_and_tiny_samples_are_ignored() {
        let tolerance = Tolerance { ignore_area: 256.0, ..Tolerance::default() };
        let mut t = SettleTracker::new(AREA, 16.0, Duration::ZERO, timing(100, 0, 0), &tolerance);
        assert!(!t.observe(10 * MS, &delta(&[Rect::new(1000.0, 1000.0, 50.0, 50.0)])));
        assert!(!t.observe(20 * MS, &delta(&[Rect::new(0.0, 0.0, 16.0, 16.0)])));
        assert!(!t.changed());
        assert!(!t.is_significant(&delta(&[Rect::new(0.0, 0.0, 16.0, 16.0)])));
        assert!(t.observe(30 * MS, &delta(&[Rect::new(0.0, 0.0, 32.0, 16.0)])));
        assert!(t.is_significant(&delta(&[Rect::new(0.0, 0.0, 32.0, 16.0)])));
        // A rect straddling the edge is clipped to the area.
        assert!(t.observe(40 * MS, &delta(&[Rect::new(280.0, 130.0, 100.0, 100.0)])));
        assert_eq!(t.changed_rects()[1], Rect::new(272.0, 128.0, 48.0, 32.0));
    }

    #[test]
    fn a_spinner_becomes_noise_and_stops_blocking() {
        let spinner = delta(&[Rect::new(160.0, 80.0, 16.0, 16.0)]);
        let mut t = tracker(timing(100, 0, 0));
        // A real change first, then the spinner alone, changing every sample.
        assert!(t.observe(10 * MS, &delta(&[Rect::new(0.0, 0.0, 64.0, 32.0)])));
        let mut at = 20;
        while at < 520 {
            assert!(t.observe(at * MS, &spinner), "still significant at {at} ms");
            assert!(!t.is_stable());
            at += 20;
        }
        // 500 ms after its first change the cell is written off, retroactively.
        assert!(!t.observe(520 * MS, &spinner));
        assert!(t.is_stable());
        assert_eq!(t.last_change(), Some(10 * MS));
        assert_eq!(t.noise_rects(), [Rect::new(160.0, 80.0, 16.0, 16.0)]);
        assert_eq!(t.changed_rects(), [Rect::new(0.0, 0.0, 64.0, 32.0)]);
        assert!(!t.is_significant(&spinner));
        // Change elsewhere still counts.
        assert!(t.observe(540 * MS, &delta(&[Rect::new(160.0, 80.0, 32.0, 16.0)])));
        assert!(!t.is_stable());
    }

    #[test]
    fn a_short_transition_is_not_noise() {
        let mut t = tracker(timing(100, 0, 0));
        let fade = delta(&[Rect::new(32.0, 32.0, 16.0, 16.0)]);
        for at in (0..300).step_by(10) {
            assert!(t.observe(at * MS, &fade));
        }
        t.observe(390 * MS, &FrameDelta::default());
        assert!(t.is_stable() && t.changed() && t.noise_rects().is_empty());
        assert_eq!(t.last_change(), Some(290 * MS));
    }

    #[test]
    fn a_large_animation_is_never_noise() {
        let mut t = tracker(timing(100, 0, 0));
        // 96x64 pt = 24 of 200 cells: over the 2% cap.
        let video = delta(&[Rect::new(0.0, 0.0, 96.0, 64.0)]);
        for at in (0..2000).step_by(20) {
            assert!(t.observe(at * MS, &video));
        }
        assert!(!t.is_stable() && t.noise_rects().is_empty());

        let mut strict =
            SettleTracker::new(AREA, 16.0, Duration::ZERO, timing(100, 0, 0), &Tolerance::strict());
        let spinner = delta(&[Rect::new(160.0, 80.0, 16.0, 16.0)]);
        for at in (0..2000).step_by(20) {
            assert!(strict.observe(at * MS, &spinner));
        }
    }

    #[test]
    fn a_blinking_caret_stops_counting_with_a_long_quiet_period() {
        let mut t = tracker(timing(1000, 0, 0));
        let caret = delta(&[Rect::new(48.0, 48.0, 16.0, 16.0)]);
        let nothing = FrameDelta::default();
        let mut stable_at = None;
        for at in (0..5000).step_by(10) {
            let blink = at > 0 && at % 530 == 0;
            t.observe(at * MS, if blink { &caret } else { &nothing });
            if t.is_stable() {
                stable_at = Some(at);
                break;
            }
        }
        // Blinks at 530, 1060, 1590: the third makes it noise, and the screen has otherwise
        // been quiet since the start.
        assert_eq!(stable_at, Some(1590));
        assert!(!t.changed());
    }

    #[test]
    fn scattered_changes_merge_down_to_a_few_rects() {
        let mut t = tracker(timing(100, 0, 0));
        let rects: Vec<Rect> = (0..10)
            .flat_map(|r| (0..20).filter(move |c| (r + c) % 2 == 0 && r % 2 == 0).map(move |c| (r, c)))
            .map(|(r, c)| Rect::new(c as f64 * 16.0, r as f64 * 16.0, 16.0, 16.0))
            .collect();
        t.observe(10 * MS, &delta(&rects));
        let out = t.changed_rects();
        assert!(!out.is_empty() && out.len() <= 8, "{out:?}");
        for r in &rects {
            assert!(out.iter().any(|o| o.contains_rect(r)), "{r:?} not covered");
        }
    }

    #[test]
    fn huge_areas_coarsen_the_grid() {
        let area = Rect::new(-1000.0, 0.0, 20000.0, 10000.0);
        let mut t = SettleTracker::new(area, 16.0, Duration::ZERO, timing(100, 0, 0), &Tolerance::default());
        assert!(t.cols * t.rows <= MAX_CELLS);
        assert!(t.observe(MS, &delta(&[Rect::new(-1000.0, 0.0, 10.0, 10.0)])));
        assert!(t.changed_rects()[0].contains_rect(&Rect::new(-1000.0, 0.0, 10.0, 10.0)));
    }
}
