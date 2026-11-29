//! Pointer motion: instant (default) or eased, human-like paths for apps that react to real
//! movement (hover menus, drag-and-drop thresholds, canvas tools).

use std::time::Duration;

use cu_core::Point;

/// How the pointer travels to a target.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Motion {
    /// Jump straight there with one event. Fastest; right for nearly every app.
    #[default]
    Instant,
    /// Travel along a gently curved path with minimum-jerk timing (slow-fast-slow, the
    /// velocity profile of human reaching movements).
    Eased(EasedMotion),
}

/// Parameters for [`Motion::Eased`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EasedMotion {
    /// Average speed in points per second; sets the duration from the distance.
    pub speed: f64,
    /// Lower bound on travel time (ignored for zero-length moves).
    pub min_duration: Duration,
    /// Upper bound on travel time.
    pub max_duration: Duration,
    /// Events per second along the path.
    pub rate_hz: f64,
    /// Sideways bow as a fraction of the distance (0 = straight line). The bow is
    /// deterministic, always to the same side of the direction of travel.
    pub curvature: f64,
}

impl Default for EasedMotion {
    fn default() -> Self {
        Self {
            speed: 2500.0,
            min_duration: Duration::from_millis(60),
            max_duration: Duration::from_millis(400),
            rate_hz: 120.0,
            curvature: 0.08,
        }
    }
}

impl EasedMotion {
    /// Travel time and number of steps for a move of `distance` points.
    pub fn plan(&self, distance: f64) -> (Duration, usize) {
        if distance.is_nan() || distance <= 0.0 {
            return (Duration::ZERO, 1);
        }
        let speed = if self.speed > 0.0 { self.speed } else { f64::INFINITY };
        let secs = (distance / speed).clamp(
            self.min_duration.as_secs_f64(),
            self.max_duration.as_secs_f64().max(self.min_duration.as_secs_f64()),
        );
        let rate = if self.rate_hz > 0.0 { self.rate_hz } else { 120.0 };
        let steps = (secs * rate).ceil().max(1.0) as usize;
        (Duration::from_secs_f64(secs), steps)
    }
}

/// Minimum-jerk position profile: maps time fraction `t` in `0..=1` to path fraction.
#[inline]
pub fn min_jerk(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (10.0 + t * (-15.0 + 6.0 * t))
}

/// Points along an eased path from `from` to `to`, excluding `from` and ending exactly at `to`.
pub fn eased_path(from: Point, to: Point, steps: usize, curvature: f64) -> impl Iterator<Item = Point> {
    let steps = steps.max(1);
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    // Quadratic Bézier control point: midpoint pushed sideways by `curvature × distance`.
    // The perpendicular (−dy, dx) has the same length as the distance.
    let ctrl = Point::new(from.x + dx / 2.0 - dy * curvature, from.y + dy / 2.0 + dx * curvature);
    (1..=steps).map(move |i| {
        if i == steps {
            return to;
        }
        let s = min_jerk(i as f64 / steps as f64);
        let a = from.lerp(ctrl, s);
        let b = ctrl.lerp(to, s);
        a.lerp(b, s)
    })
}

/// Resample a polyline into `count` points evenly spaced by arc length, excluding the first
/// vertex and ending exactly at the last. Used to give timed drags a steady stream of events.
pub fn resample(path: &[Point], count: usize) -> Vec<Point> {
    let Some(&last) = path.last() else { return Vec::new() };
    let count = count.max(1);
    let lengths: Vec<f64> = path.windows(2).map(|w| w[0].distance(w[1])).collect();
    let total: f64 = lengths.iter().sum();
    if total.is_nan() || total <= 0.0 {
        return vec![last];
    }
    let mut out = Vec::with_capacity(count);
    let (mut seg, mut seg_start) = (0usize, 0.0f64);
    for i in 1..=count {
        if i == count {
            out.push(last);
            break;
        }
        let target = total * i as f64 / count as f64;
        while seg + 1 < lengths.len() && seg_start + lengths[seg] < target {
            seg_start += lengths[seg];
            seg += 1;
        }
        let t = if lengths[seg] > 0.0 { (target - seg_start) / lengths[seg] } else { 0.0 };
        out.push(path[seg].lerp(path[seg + 1], t.clamp(0.0, 1.0)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_jerk_profile() {
        assert_eq!(min_jerk(0.0), 0.0);
        assert_eq!(min_jerk(1.0), 1.0);
        assert!((min_jerk(0.5) - 0.5).abs() < 1e-12);
        // Slow start: covers less than linear early on.
        assert!(min_jerk(0.1) < 0.1);
        let mut prev = 0.0;
        for i in 1..=100 {
            let v = min_jerk(i as f64 / 100.0);
            assert!(v >= prev);
            prev = v;
        }
    }

    #[test]
    fn eased_path_ends_exactly_and_stays_near_line() {
        let from = Point::new(0.0, 0.0);
        let to = Point::new(300.0, 0.0);
        let pts: Vec<_> = eased_path(from, to, 30, 0.1).collect();
        assert_eq!(pts.len(), 30);
        assert_eq!(*pts.last().unwrap(), to);
        assert!(pts.iter().all(|p| p.y.abs() <= 300.0 * 0.1 + 1e-9));
        assert!(pts.windows(2).all(|w| w[1].x >= w[0].x), "monotonic along the axis");
        // Straight when curvature is 0.
        assert!(eased_path(from, to, 10, 0.0).all(|p| p.y == 0.0));
        assert_eq!(eased_path(from, to, 0, 0.0).collect::<Vec<_>>(), [to]);
    }

    #[test]
    fn plan_scales_with_distance() {
        let m = EasedMotion::default();
        assert_eq!(m.plan(0.0), (Duration::ZERO, 1));
        let (short, short_steps) = m.plan(10.0);
        assert_eq!(short, m.min_duration);
        let (long, long_steps) = m.plan(10_000.0);
        assert_eq!(long, m.max_duration);
        assert!(long_steps > short_steps);
        assert_eq!(long_steps, (0.4f64 * 120.0).ceil() as usize);
    }

    #[test]
    fn resample_even_spacing() {
        let path = [Point::new(0.0, 0.0), Point::new(100.0, 0.0), Point::new(100.0, 100.0)];
        let pts = resample(&path, 4);
        assert_eq!(
            pts,
            [
                Point::new(50.0, 0.0),
                Point::new(100.0, 0.0),
                Point::new(100.0, 50.0),
                Point::new(100.0, 100.0)
            ]
        );
        assert_eq!(resample(&[Point::new(1.0, 1.0)], 5), [Point::new(1.0, 1.0)]);
        assert!(resample(&[], 3).is_empty());
    }
}
