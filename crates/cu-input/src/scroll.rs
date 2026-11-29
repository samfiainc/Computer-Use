//! Scroll math: sign conversion, sub-pixel accumulation, and chunking.
//!
//! [`cu_core::Action::Scroll`] says positive `dy` reveals content further *down* and positive
//! `dx` reveals content further *right* (the "move the viewport" convention). Quartz wheel
//! deltas use the opposite sense — positive `wheel1` scrolls content *up*, positive `wheel2`
//! scrolls *left* — so both axes are negated. Synthetic events are not subject to the user's
//! "natural scrolling" preference (that inversion happens in the HID driver, before events are
//! created), so this mapping is stable regardless of that setting.

/// Convert an `Action::Scroll` delta (points) to CG wheel deltas `(wheel_y, wheel_x)` in pixels.
#[inline]
pub fn to_wheel(dx: f64, dy: f64) -> (f64, f64) {
    (-dy, -dx)
}

/// Carries fractional pixels between calls so many small scrolls add up exactly.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ScrollAccumulator {
    rem_y: f64,
    rem_x: f64,
}

impl ScrollAccumulator {
    /// Add a wheel-space delta and take the whole pixels, keeping the fraction for next time.
    pub fn take(&mut self, wheel_y: f64, wheel_x: f64) -> (i64, i64) {
        fn split(rem: &mut f64, v: f64) -> i64 {
            let total = *rem + v;
            let whole = total.trunc();
            *rem = total - whole;
            whole as i64
        }
        (split(&mut self.rem_y, wheel_y), split(&mut self.rem_x, wheel_x))
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Split a whole-pixel delta into per-event chunks no larger than `max` pixels on either axis
/// (and never beyond `i32`). Chunks are as even as possible and sum exactly to the input. An
/// all-zero delta yields nothing.
pub fn chunks(wheel_y: i64, wheel_x: i64, max: Option<u32>) -> ScrollChunks {
    let limit = i64::from(max.unwrap_or(u32::MAX).clamp(1, i32::MAX as u32));
    let biggest = wheel_y.unsigned_abs().max(wheel_x.unsigned_abs());
    let n = biggest.div_ceil(limit as u64) as i64;
    ScrollChunks { y: wheel_y, x: wheel_x, n, i: 0 }
}

/// Iterator returned by [`chunks`], yielding `(wheel_y, wheel_x)` pixel deltas.
#[derive(Debug, Clone)]
pub struct ScrollChunks {
    y: i64,
    x: i64,
    n: i64,
    i: i64,
}

impl Iterator for ScrollChunks {
    type Item = (i32, i32);

    fn next(&mut self) -> Option<(i32, i32)> {
        if self.i >= self.n {
            return None;
        }
        // Cumulative split: the i-th chunk is floor((i+1)·v/n) − floor(i·v/n), which is even
        // and sums exactly to v. i128 avoids overflow for extreme inputs.
        let part = |v: i64, i: i64, n: i64| -> i32 {
            let at = |k: i64| (i128::from(v) * i128::from(k)).div_euclid(i128::from(n));
            (at(i + 1) - at(i)) as i32
        };
        let item = (part(self.y, self.i, self.n), part(self.x, self.i, self.n));
        self.i += 1;
        Some(item)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = (self.n - self.i).max(0) as usize;
        (left, Some(left))
    }
}

impl ExactSizeIterator for ScrollChunks {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_convention() {
        // Positive dy (reveal content below) → negative wheel1 (CG "scroll down").
        assert_eq!(to_wheel(0.0, 120.0), (-120.0, 0.0));
        // Positive dx (reveal content to the right) → negative wheel2.
        assert_eq!(to_wheel(30.0, 0.0), (0.0, -30.0));
        assert_eq!(to_wheel(-5.0, -7.0), (7.0, 5.0));
    }

    #[test]
    fn accumulator_carries_fractions() {
        let mut acc = ScrollAccumulator::default();
        assert_eq!(acc.take(0.4, -0.6), (0, 0));
        assert_eq!(acc.take(0.4, -0.6), (0, -1));
        assert_eq!(acc.take(0.4, 0.0), (1, 0));
        let mut acc = ScrollAccumulator::default();
        let total: i64 = (0..10).map(|_| acc.take(1.25, 0.0).0).sum();
        assert_eq!(total, 12);
        acc.reset();
        assert_eq!(acc, ScrollAccumulator::default());
    }

    #[test]
    fn chunking_is_even_and_exact() {
        assert_eq!(chunks(0, 0, Some(10)).count(), 0);
        assert_eq!(chunks(-37, 5, None).collect::<Vec<_>>(), [(-37, 5)]);
        let c: Vec<_> = chunks(-1000, 250, Some(300)).collect();
        assert_eq!(c.len(), 4);
        assert_eq!(c.iter().map(|p| p.0 as i64).sum::<i64>(), -1000);
        assert_eq!(c.iter().map(|p| p.1 as i64).sum::<i64>(), 250);
        assert!(c.iter().all(|p| p.0.abs() <= 300 && p.1.abs() <= 300));
        assert!(c.iter().all(|p| p.0 == -250));
        // Never exceeds i32 even without a configured limit.
        let big = i64::from(i32::MAX) * 3 + 7;
        let c: Vec<_> = chunks(big, -big, None).collect();
        assert_eq!(c.len(), 4);
        assert_eq!(c.iter().map(|p| p.0 as i64).sum::<i64>(), big);
        assert_eq!(c.iter().map(|p| p.1 as i64).sum::<i64>(), -big);
        assert_eq!(chunks(5, 0, Some(0)).len(), 5, "a zero limit is treated as 1");
    }
}
