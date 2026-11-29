//! Order statistics, bootstrap confidence intervals and two-sample comparisons.
//!
//! Everything is deterministic: resampling uses a seeded [`Rng`], so the same samples always
//! produce the same intervals. Percentiles use linear interpolation between closest ranks
//! (Hyndman & Fan type 7, the default in R and NumPy).

use serde::{Deserialize, Serialize};

/// A small, fast, seedable PRNG (xoshiro256**, seeded through SplitMix64).
///
/// Not cryptographic; used for bootstrap resampling and for shuffling the interleaving order.
#[derive(Debug, Clone)]
pub struct Rng {
    s: [u64; 4],
}

impl Rng {
    /// A generator whose output depends only on `seed`.
    pub fn new(seed: u64) -> Self {
        let mut x = seed;
        let mut next = || {
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        Self { s: [next(), next(), next(), next()] }
    }

    /// The next 64 random bits.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let result = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    /// A uniform integer in `0..n` (`n > 0`), via Lemire's multiply-shift reduction.
    #[inline]
    pub fn below(&mut self, n: usize) -> usize {
        ((u128::from(self.next_u64()) * n as u128) >> 64) as usize
    }

    /// Fisher-Yates shuffle.
    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.below(i + 1);
            items.swap(i, j);
        }
    }

    /// A uniform float in `[0, 1)` with 53 bits of precision.
    #[inline]
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// A standard normal deviate (Box-Muller; one of the pair is discarded so the stream
    /// stays a pure function of the seed and the call count).
    pub fn normal(&mut self) -> f64 {
        // 1 - unit() is in (0, 1], so the logarithm is finite.
        let u1 = 1.0 - self.unit();
        let u2 = self.unit();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    /// A log-normal deviate with the given **median** and log-space standard deviation
    /// `sigma` (0 returns the median exactly). Used for jittered UI response times, whose
    /// distributions are right-skewed.
    pub fn lognormal(&mut self, median: f64, sigma: f64) -> f64 {
        if sigma <= 0.0 {
            return median;
        }
        median * (sigma * self.normal()).exp()
    }
}

/// Wilson score interval for a binomial proportion: `successes` out of `n` at normal quantile
/// `z` (1.96 for 95%). Unlike the normal approximation it stays inside `[0, 1]` and is
/// informative at 0 or `n` successes, which is exactly where stale rates usually sit.
/// Returns `None` for `n == 0`.
pub fn wilson_interval(successes: usize, n: usize, z: f64) -> Option<Interval> {
    if n == 0 {
        return None;
    }
    let (k, n) = (successes.min(n) as f64, n as f64);
    let p = k / n;
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let centre = (p + z2 / (2.0 * n)) / denom;
    let half = z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt() / denom;
    // At the boundaries the bound is exactly 0 or 1; avoid rounding residue there.
    let lo = if k == 0.0 { 0.0 } else { (centre - half).max(0.0) };
    let hi = if k == n { 1.0 } else { (centre + half).min(1.0) };
    Some(Interval { lo, hi })
}

/// Arithmetic mean; `NaN` for empty input.
pub fn mean(data: &[f64]) -> f64 {
    if data.is_empty() {
        f64::NAN
    } else {
        data.iter().sum::<f64>() / data.len() as f64
    }
}

/// Indices of a deterministic, order-preserving subsample of `k` out of `n` items (all of
/// them when `k >= n`), chosen by a seeded selection sample (Knuth's algorithm S). Every
/// item has the same `k / n` chance of being kept, so quantiles of the subsample are unbiased
/// estimates of the full sample's.
pub fn subsample_indices(n: usize, k: usize, seed: u64) -> Vec<usize> {
    if k >= n {
        return (0..n).collect();
    }
    let mut rng = Rng::new(seed);
    let mut out = Vec::with_capacity(k);
    for i in 0..n {
        let remaining = n - i;
        let needed = k - out.len();
        if needed == 0 {
            break;
        }
        if rng.below(remaining) < needed {
            out.push(i);
        }
    }
    out
}

/// The `q`-quantile (`0.0..=1.0`) of already **sorted** data, linearly interpolated.
/// Returns `NaN` for empty input.
pub fn quantile_sorted(sorted: &[f64], q: f64) -> f64 {
    match sorted.len() {
        0 => f64::NAN,
        1 => sorted[0],
        n => {
            let h = (n - 1) as f64 * q.clamp(0.0, 1.0);
            let lo = h.floor() as usize;
            let hi = (lo + 1).min(n - 1);
            sorted[lo] + (h - lo as f64) * (sorted[hi] - sorted[lo])
        }
    }
}

/// The `q`-quantile of unsorted data, reordering `data` in place (O(n) selection, no full sort).
pub fn quantile_select(data: &mut [f64], q: f64) -> f64 {
    let n = data.len();
    if n == 0 {
        return f64::NAN;
    }
    let h = (n - 1) as f64 * q.clamp(0.0, 1.0);
    let lo = h.floor() as usize;
    let (_, &mut a, rest) = data.select_nth_unstable_by(lo, f64::total_cmp);
    if lo + 1 >= n || h == lo as f64 {
        return a;
    }
    // The next order statistic is the minimum of the upper partition.
    let b = rest.iter().copied().fold(f64::INFINITY, f64::min);
    a + (h - lo as f64) * (b - a)
}

/// Number of leading warm-up samples to discard from a run of `n`: `max(5, 1%)`, capped so at
/// least one sample always remains.
pub fn warmup_discard(n: usize) -> usize {
    (n / 100).max(5).min(n.saturating_sub(1))
}

/// A two-sided confidence interval.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Interval {
    pub lo: f64,
    pub hi: f64,
}

impl Interval {
    /// Whether `x` lies inside the closed interval.
    pub fn contains(&self, x: f64) -> bool {
        self.lo <= x && x <= self.hi
    }
}

/// Percentile bootstrap confidence interval for the `q`-quantile of `data`.
///
/// `level` is the coverage (0.95 for a 95% interval). Uses `resamples` resamples drawn with a
/// generator seeded by `seed`. Returns `None` for fewer than two samples.
pub fn bootstrap_quantile_ci(
    data: &[f64],
    q: f64,
    resamples: usize,
    level: f64,
    seed: u64,
) -> Option<Interval> {
    if data.len() < 2 || resamples == 0 {
        return None;
    }
    let mut rng = Rng::new(seed);
    let mut buf = vec![0.0; data.len()];
    let mut stats = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        for slot in buf.iter_mut() {
            *slot = data[rng.below(data.len())];
        }
        stats.push(quantile_select(&mut buf, q));
    }
    stats.sort_unstable_by(f64::total_cmp);
    let alpha = (1.0 - level.clamp(0.0, 1.0)) / 2.0;
    Some(Interval { lo: quantile_sorted(&stats, alpha), hi: quantile_sorted(&stats, 1.0 - alpha) })
}

/// Bootstrap interval for `median(b) / median(a)`; a value above 1 means `b` is slower.
/// Returns `None` when either side has fewer than two samples or a resampled median of `a`
/// is zero.
pub fn bootstrap_ratio_of_medians(
    a: &[f64],
    b: &[f64],
    resamples: usize,
    level: f64,
    seed: u64,
) -> Option<Interval> {
    if a.len() < 2 || b.len() < 2 || resamples == 0 {
        return None;
    }
    let mut rng = Rng::new(seed);
    let (mut ba, mut bb) = (vec![0.0; a.len()], vec![0.0; b.len()]);
    let mut ratios = Vec::with_capacity(resamples);
    for _ in 0..resamples {
        for slot in ba.iter_mut() {
            *slot = a[rng.below(a.len())];
        }
        for slot in bb.iter_mut() {
            *slot = b[rng.below(b.len())];
        }
        let ma = quantile_select(&mut ba, 0.5);
        if ma == 0.0 {
            return None;
        }
        ratios.push(quantile_select(&mut bb, 0.5) / ma);
    }
    ratios.sort_unstable_by(f64::total_cmp);
    let alpha = (1.0 - level.clamp(0.0, 1.0)) / 2.0;
    Some(Interval { lo: quantile_sorted(&ratios, alpha), hi: quantile_sorted(&ratios, 1.0 - alpha) })
}

/// Result of a Mann-Whitney U test.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MannWhitney {
    /// U statistic of the first sample.
    pub u: f64,
    /// Normal-approximation z score, tie-corrected and continuity-corrected.
    pub z: f64,
    /// Two-sided p-value from the normal approximation (fine for n ≥ ~20 per side).
    pub p: f64,
}

/// Two-sided Mann-Whitney U test of `a` against `b`. Returns `None` if either is empty or every
/// value is tied.
pub fn mann_whitney(a: &[f64], b: &[f64]) -> Option<MannWhitney> {
    let (n1, n2) = (a.len(), b.len());
    if n1 == 0 || n2 == 0 {
        return None;
    }
    let mut all: Vec<(f64, bool)> =
        a.iter().map(|&x| (x, true)).chain(b.iter().map(|&x| (x, false))).collect();
    all.sort_unstable_by(|x, y| x.0.total_cmp(&y.0));
    let n = all.len();
    let mut rank_sum_a = 0.0;
    let mut tie_term = 0.0;
    let mut i = 0;
    while i < n {
        let mut j = i;
        while j + 1 < n && all[j + 1].0 == all[i].0 {
            j += 1;
        }
        let avg_rank = (i + j) as f64 / 2.0 + 1.0;
        let t = (j - i + 1) as f64;
        tie_term += t * t * t - t;
        for item in &all[i..=j] {
            if item.1 {
                rank_sum_a += avg_rank;
            }
        }
        i = j + 1;
    }
    let (n1f, n2f, nf) = (n1 as f64, n2 as f64, n as f64);
    let u = rank_sum_a - n1f * (n1f + 1.0) / 2.0;
    let mean = n1f * n2f / 2.0;
    let var = n1f * n2f / 12.0 * ((nf + 1.0) - tie_term / (nf * (nf - 1.0)).max(1.0));
    if var <= 0.0 {
        return None;
    }
    let diff = u - mean;
    let z = (diff.abs() - 0.5).max(0.0) / var.sqrt() * diff.signum();
    Some(MannWhitney { u, z, p: (2.0 * normal_sf(z.abs())).min(1.0) })
}

/// Upper tail of the standard normal distribution, `P(Z > z)`.
pub fn normal_sf(z: f64) -> f64 {
    0.5 * erfc(z / std::f64::consts::SQRT_2)
}

/// Complementary error function (Numerical Recipes `erfcc`, fractional error < 1.2e-7).
fn erfc(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let r = t
        * (-z * z - 1.265_512_23
            + t * (1.000_023_68
                + t * (0.374_091_96
                    + t * (0.096_784_18
                        + t * (-0.186_288_06
                            + t * (0.278_868_07
                                + t * (-1.135_203_98
                                    + t * (1.488_515_87 + t * (-0.822_152_23 + t * 0.170_872_77)))))))))
            .exp();
    if x >= 0.0 {
        r
    } else {
        2.0 - r
    }
}

/// Descriptive statistics of one sample set, in the sample unit (nanoseconds in this crate).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Distribution {
    pub n: usize,
    pub min: f64,
    pub p50: f64,
    pub p90: f64,
    pub p99: f64,
    pub p999: f64,
    pub max: f64,
    pub mean: f64,
    pub sd: f64,
    /// Bootstrap CI of the median, when computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_ci: Option<Interval>,
    /// Bootstrap CI of the 99th percentile, when computed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_ci: Option<Interval>,
    /// True when n is too small for a stable p99 (fewer than 1,000 samples).
    pub p99_indicative: bool,
}

impl Distribution {
    /// Summarise `data` (any order). `resamples == 0` skips the bootstrap. Returns `None` for an
    /// empty set.
    pub fn of(data: &[f64], resamples: usize, seed: u64) -> Option<Distribution> {
        if data.is_empty() {
            return None;
        }
        let mut sorted = data.to_vec();
        sorted.sort_unstable_by(f64::total_cmp);
        let n = sorted.len();
        let mean = sorted.iter().sum::<f64>() / n as f64;
        let sd = if n > 1 {
            (sorted.iter().map(|x| (x - mean) * (x - mean)).sum::<f64>() / (n - 1) as f64).sqrt()
        } else {
            0.0
        };
        Some(Distribution {
            n,
            min: sorted[0],
            p50: quantile_sorted(&sorted, 0.5),
            p90: quantile_sorted(&sorted, 0.9),
            p99: quantile_sorted(&sorted, 0.99),
            p999: quantile_sorted(&sorted, 0.999),
            max: sorted[n - 1],
            mean,
            sd,
            p50_ci: bootstrap_quantile_ci(&sorted, 0.5, resamples, 0.95, seed),
            p99_ci: bootstrap_quantile_ci(&sorted, 0.99, resamples, 0.95, seed ^ 0x99),
            p99_indicative: n < 1000,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_match_type7() {
        let d = [1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(quantile_sorted(&d, 0.5), 3.0);
        assert_eq!(quantile_sorted(&d, 0.0), 1.0);
        assert_eq!(quantile_sorted(&d, 1.0), 5.0);
        assert!((quantile_sorted(&d, 0.9) - 4.6).abs() < 1e-12);
        assert!((quantile_sorted(&[1.0, 2.0], 0.5) - 1.5).abs() < 1e-12);
        assert!(quantile_sorted(&[], 0.5).is_nan());
        // Selection agrees with sorting on shuffled data.
        let mut rng = Rng::new(7);
        let mut v: Vec<f64> = (0..1001).map(|i| (i * 37 % 1001) as f64).collect();
        rng.shuffle(&mut v);
        let mut sorted = v.clone();
        sorted.sort_by(f64::total_cmp);
        for q in [0.0, 0.1, 0.5, 0.9, 0.99, 0.999, 1.0] {
            let mut w = v.clone();
            assert!((quantile_select(&mut w, q) - quantile_sorted(&sorted, q)).abs() < 1e-9, "q={q}");
        }
    }

    #[test]
    fn distribution_basics() {
        let data: Vec<f64> = (1..=100).map(f64::from).collect();
        let d = Distribution::of(&data, 500, 1).unwrap();
        assert_eq!(d.n, 100);
        assert_eq!((d.min, d.max), (1.0, 100.0));
        assert!((d.p50 - 50.5).abs() < 1e-12);
        assert!((d.mean - 50.5).abs() < 1e-12);
        assert!((d.sd - 29.011_491_975_882_016).abs() < 1e-9);
        assert!(d.p99_indicative);
        let ci = d.p50_ci.unwrap();
        assert!(ci.lo < 50.5 && 50.5 < ci.hi, "{ci:?}");
        assert!(ci.lo > 35.0 && ci.hi < 66.0, "{ci:?}");
        assert!(Distribution::of(&[], 10, 1).is_none());
        let one = Distribution::of(&[3.0], 10, 1).unwrap();
        assert_eq!((one.p50, one.sd), (3.0, 0.0));
        assert!(one.p50_ci.is_none());
    }

    #[test]
    fn bootstrap_is_deterministic_and_covers() {
        let mut rng = Rng::new(42);
        let data: Vec<f64> = (0..2000).map(|_| 1000.0 + (rng.next_u64() % 100) as f64).collect();
        let a = bootstrap_quantile_ci(&data, 0.5, 1000, 0.95, 9).unwrap();
        let b = bootstrap_quantile_ci(&data, 0.5, 1000, 0.95, 9).unwrap();
        assert_eq!(a, b);
        assert!(a.contains(1049.5) || a.contains(1050.0), "{a:?}");
        assert!(a.hi - a.lo < 10.0);
    }

    #[test]
    fn ratio_and_mann_whitney_detect_shift() {
        let mut rng = Rng::new(3);
        let a: Vec<f64> = (0..300).map(|_| 100.0 + (rng.next_u64() % 20) as f64).collect();
        let b: Vec<f64> = a.iter().map(|x| x * 1.5).collect();
        let r = bootstrap_ratio_of_medians(&a, &b, 1000, 0.95, 1).unwrap();
        assert!(r.lo > 1.4 && r.hi < 1.6, "{r:?}");
        let mw = mann_whitney(&a, &b).unwrap();
        assert!(mw.p < 1e-10, "{mw:?}");
        assert!(mw.z < 0.0);
        // Same distribution: not significant.
        let c: Vec<f64> = (0..300).map(|_| 100.0 + (rng.next_u64() % 20) as f64).collect();
        assert!(mann_whitney(&a, &c).unwrap().p > 0.01);
        assert!(mann_whitney(&[1.0; 5], &[1.0; 5]).is_none());
        assert!(mann_whitney(&[], &[1.0]).is_none());
    }

    #[test]
    fn mann_whitney_small_textbook_case() {
        // U for a = [1,2,3], b = [4,5,6] is 0 (every a below every b).
        let mw = mann_whitney(&[1.0, 2.0, 3.0], &[4.0, 5.0, 6.0]).unwrap();
        assert_eq!(mw.u, 0.0);
        assert!(mw.p < 0.1);
        assert!((normal_sf(0.0) - 0.5).abs() < 1e-7);
        assert!((normal_sf(1.959_964) - 0.025).abs() < 1e-4);
    }

    #[test]
    fn wilson_matches_reference_values() {
        // Reference: 10 of 100 at 95% → [0.0552, 0.1744] (Wilson 1927; R prop.test without
        // continuity correction).
        let w = wilson_interval(10, 100, 1.959_964).unwrap();
        assert!((w.lo - 0.0552).abs() < 1e-3 && (w.hi - 0.1744).abs() < 1e-3, "{w:?}");
        // Zero successes still gives an informative upper bound (~3.7/n for large n).
        let z = wilson_interval(0, 1000, 1.959_964).unwrap();
        assert_eq!(z.lo, 0.0);
        assert!(z.hi > 0.003 && z.hi < 0.004, "{z:?}");
        let all = wilson_interval(50, 50, 1.959_964).unwrap();
        assert_eq!(all.hi, 1.0);
        assert!(all.lo > 0.92 && all.lo < 0.94, "{all:?}");
        assert!(wilson_interval(0, 0, 1.96).is_none());
        // More successes than trials are clamped rather than producing nonsense.
        assert_eq!(wilson_interval(7, 5, 1.96), wilson_interval(5, 5, 1.96));
    }

    #[test]
    fn normal_and_lognormal_have_the_right_shape() {
        let mut r = Rng::new(11);
        let xs: Vec<f64> = (0..200_000).map(|_| r.normal()).collect();
        let m = mean(&xs);
        let var = xs.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / xs.len() as f64;
        assert!(m.abs() < 0.01, "mean {m}");
        assert!((var - 1.0).abs() < 0.02, "var {var}");
        let mut ln: Vec<f64> = (0..100_001).map(|_| r.lognormal(120.0, 0.3)).collect();
        ln.sort_by(f64::total_cmp);
        let med = quantile_sorted(&ln, 0.5);
        assert!((med - 120.0).abs() < 1.5, "median {med}");
        // p84 ≈ median · e^σ for a log-normal.
        let p84 = quantile_sorted(&ln, 0.841_344_7);
        assert!((p84 / 120.0 - 0.3f64.exp()).abs() < 0.02, "p84 {p84}");
        assert!(ln[0] > 0.0);
        assert_eq!(Rng::new(1).lognormal(5.0, 0.0), 5.0);
        let u: Vec<f64> = (0..10_000).map(|_| r.unit()).collect();
        assert!(u.iter().all(|&x| (0.0..1.0).contains(&x)));
        assert!(mean(&[]).is_nan());
    }

    #[test]
    fn subsample_is_uniform_ordered_and_deterministic() {
        let idx = subsample_indices(10_000, 1000, 3);
        assert_eq!(idx.len(), 1000);
        assert!(idx.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(idx, subsample_indices(10_000, 1000, 3));
        assert_ne!(idx, subsample_indices(10_000, 1000, 4));
        // Roughly uniform: each tenth of the range holds about a tenth of the picks.
        for d in 0..10 {
            let c = idx.iter().filter(|&&i| i / 1000 == d).count();
            assert!((60..=140).contains(&c), "decile {d}: {c}");
        }
        assert_eq!(subsample_indices(5, 10, 1), vec![0, 1, 2, 3, 4]);
        assert!(subsample_indices(5, 0, 1).is_empty());
        // Quantiles of the subsample track the full data.
        let data: Vec<f64> = (0..10_000).map(|i| ((i * 7919) % 10_000) as f64).collect();
        let mut sub: Vec<f64> = idx.iter().map(|&i| data[i]).collect();
        sub.sort_by(f64::total_cmp);
        assert!((quantile_sorted(&sub, 0.5) - 5000.0).abs() < 400.0);
    }

    #[test]
    fn warmup_and_rng() {
        assert_eq!(warmup_discard(10_000), 100);
        assert_eq!(warmup_discard(200), 5);
        assert_eq!(warmup_discard(3), 2);
        assert_eq!(warmup_discard(0), 0);
        let mut r = Rng::new(1);
        for _ in 0..1000 {
            assert!(r.below(7) < 7);
        }
        let mut v: Vec<u32> = (0..50).collect();
        Rng::new(5).shuffle(&mut v);
        let mut s = v.clone();
        s.sort();
        assert_eq!(s, (0..50).collect::<Vec<_>>());
        assert_ne!(v, s);
    }
}
