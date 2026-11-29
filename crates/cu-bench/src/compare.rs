//! `cu-bench compare BASE NEW`: case-by-case comparison of two runs with regression thresholds.
//!
//! A case **regresses** when its median got slower by more than the threshold *and* the
//! difference is real: the bootstrap 95% CI of `median(new) / median(base)` lies entirely
//! above 1.0 (when raw samples are available) and the absolute change exceeds a noise floor.
//! A drop in success rate or a rise in stale rate is a regression regardless of speed —
//! fast-but-wrong is not an improvement. The p99 is only compared when both sides have at
//! least 1,000 samples, below which it is "indicative".

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::report::fmt_ns;
use crate::schema::{load_samples, Key, Sample, Summary};
use crate::stats::{bootstrap_ratio_of_medians, mann_whitney, Interval};

/// Regression thresholds.
#[derive(Debug, Clone, Serialize)]
pub struct CompareOptions {
    /// Allowed slowdown of the median, as a fraction (0.10 = 10%).
    pub max_p50_regression: f64,
    /// Allowed slowdown of the p99 (only checked with ≥1,000 samples per side).
    pub max_p99_regression: f64,
    /// Changes smaller than this many nanoseconds are never regressions.
    pub noise_floor_ns: f64,
    /// Allowed drop in ok rate / rise in stale rate, as a fraction (0.01 = one percentage point).
    pub max_rate_change: f64,
    /// Bootstrap resamples for the ratio CI.
    pub resamples: usize,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            max_p50_regression: 0.10,
            max_p99_regression: 0.25,
            noise_floor_ns: 500.0,
            max_rate_change: 0.01,
            resamples: 2000,
        }
    }
}

/// Outcome for one case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Regressed,
    Improved,
    Unchanged,
    OnlyInBase,
    OnlyInNew,
}

/// Comparison of one case.
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub key: Key,
    pub verdict: Verdict,
    pub base_p50: Option<f64>,
    pub new_p50: Option<f64>,
    /// `new_p50 / base_p50`.
    pub ratio: Option<f64>,
    pub ratio_ci: Option<Interval>,
    pub mann_whitney_p: Option<f64>,
    pub p99_ratio: Option<f64>,
    /// Why the verdict is what it is.
    pub reasons: Vec<String>,
}

/// The whole comparison.
#[derive(Debug, Clone, Serialize)]
pub struct Comparison {
    pub base: String,
    pub new: String,
    pub options: CompareOptions,
    pub rows: Vec<Row>,
}

impl Comparison {
    /// Number of regressed cases; a CI job fails when this is non-zero.
    pub fn regressions(&self) -> usize {
        self.rows.iter().filter(|r| r.verdict == Verdict::Regressed).count()
    }

    /// Markdown table of every case, regressions first.
    pub fn to_markdown(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "# cu-bench comparison\n");
        let _ = writeln!(s, "- base: `{}`\n- new: `{}`", self.base, self.new);
        let _ = writeln!(
            s,
            "- thresholds: p50 +{:.0}%, p99 +{:.0}% (n ≥ 1000), noise floor {}, rate change {:.1} pp\n",
            self.options.max_p50_regression * 100.0,
            self.options.max_p99_regression * 100.0,
            fmt_ns(self.options.noise_floor_ns),
            self.options.max_rate_change * 100.0
        );
        let _ = writeln!(
            s,
            "**{} regressed, {} improved, {} unchanged, {} only in base, {} only in new.**\n",
            self.count(Verdict::Regressed),
            self.count(Verdict::Improved),
            self.count(Verdict::Unchanged),
            self.count(Verdict::OnlyInBase),
            self.count(Verdict::OnlyInNew)
        );
        s.push_str("| verdict | case | base p50 | new p50 | ratio | 95% CI | MW p | notes |\n");
        s.push_str("|---|---|---:|---:|---:|---|---:|---|\n");
        let mut rows: Vec<&Row> = self.rows.iter().collect();
        rows.sort_by_key(|r| {
            (r.verdict != Verdict::Regressed, r.verdict != Verdict::Improved, r.key.clone())
        });
        for r in rows {
            let _ = writeln!(
                s,
                "| {} | `{}` | {} | {} | {} | {} | {} | {} |",
                match r.verdict {
                    Verdict::Regressed => "**REGRESSED**",
                    Verdict::Improved => "improved",
                    Verdict::Unchanged => "unchanged",
                    Verdict::OnlyInBase => "only in base",
                    Verdict::OnlyInNew => "only in new",
                },
                r.key,
                r.base_p50.map_or("-".into(), fmt_ns),
                r.new_p50.map_or("-".into(), fmt_ns),
                r.ratio.map_or("-".into(), |x| format!("{x:.3}×")),
                r.ratio_ci.map_or("-".into(), |c| format!("{:.3}–{:.3}", c.lo, c.hi)),
                r.mann_whitney_p.map_or("-".into(), |p| format!("{p:.3}")),
                r.reasons.join("; ")
            );
        }
        s
    }

    fn count(&self, v: Verdict) -> usize {
        self.rows.iter().filter(|r| r.verdict == v).count()
    }
}

fn group(samples: Vec<Sample>) -> BTreeMap<Key, Vec<f64>> {
    let mut m: BTreeMap<Key, Vec<f64>> = BTreeMap::new();
    for s in samples.into_iter().filter(|s| !s.warmup && s.ok) {
        m.entry(s.key()).or_default().push(s.t_ns.e2e as f64);
    }
    m
}

/// Compare two summaries; raw samples (per key) enable CIs and the Mann-Whitney test.
pub fn compare_summaries(
    base: &Summary,
    new: &Summary,
    base_samples: Option<&BTreeMap<Key, Vec<f64>>>,
    new_samples: Option<&BTreeMap<Key, Vec<f64>>>,
    options: &CompareOptions,
) -> Vec<Row> {
    let mut rows = Vec::new();
    for b in &base.cases {
        let Some(n) = new.case(&b.key) else {
            rows.push(Row {
                key: b.key.clone(),
                verdict: Verdict::OnlyInBase,
                base_p50: b.e2e.as_ref().map(|d| d.p50),
                new_p50: None,
                ratio: None,
                ratio_ci: None,
                mann_whitney_p: None,
                p99_ratio: None,
                reasons: Vec::new(),
            });
            continue;
        };
        let (bd, nd) = (b.e2e.as_ref(), n.e2e.as_ref());
        let ratio = match (bd, nd) {
            (Some(x), Some(y)) if x.p50 > 0.0 => Some(y.p50 / x.p50),
            _ => None,
        };
        let raw = base_samples.and_then(|m| m.get(&b.key)).zip(new_samples.and_then(|m| m.get(&b.key)));
        let ratio_ci =
            raw.and_then(|(x, y)| bootstrap_ratio_of_medians(x, y, options.resamples, 0.95, 0xC0FFEE));
        let mw = raw.and_then(|(x, y)| mann_whitney(x, y)).map(|m| m.p);
        let p99_ratio = match (bd, nd) {
            (Some(x), Some(y)) if x.p99 > 0.0 && x.n >= 1000 && y.n >= 1000 => Some(y.p99 / x.p99),
            _ => None,
        };
        let mut reasons = Vec::new();
        let delta = match (bd, nd) {
            (Some(x), Some(y)) => (y.p50 - x.p50).abs(),
            _ => 0.0,
        };
        let significant_up = ratio_ci.map_or(true, |c| c.lo > 1.0);
        let significant_down = ratio_ci.map_or(true, |c| c.hi < 1.0);
        let mut verdict = Verdict::Unchanged;
        if let Some(r) = ratio {
            if r > 1.0 + options.max_p50_regression && significant_up && delta > options.noise_floor_ns {
                verdict = Verdict::Regressed;
                reasons.push(format!("p50 +{:.1}%", (r - 1.0) * 100.0));
            } else if r < 1.0 / (1.0 + options.max_p50_regression)
                && significant_down
                && delta > options.noise_floor_ns
            {
                verdict = Verdict::Improved;
                reasons.push(format!("p50 −{:.1}%", (1.0 - r) * 100.0));
            }
        }
        if let Some(r) = p99_ratio {
            if r > 1.0 + options.max_p99_regression {
                verdict = Verdict::Regressed;
                reasons.push(format!("p99 +{:.1}%", (r - 1.0) * 100.0));
            }
        }
        if b.ok_rate - n.ok_rate > options.max_rate_change {
            verdict = Verdict::Regressed;
            reasons.push(format!("ok rate {:.1}% → {:.1}%", b.ok_rate * 100.0, n.ok_rate * 100.0));
        }
        if n.stale_rate - b.stale_rate > options.max_rate_change {
            verdict = Verdict::Regressed;
            reasons.push(format!("stale rate {:.1}% → {:.1}%", b.stale_rate * 100.0, n.stale_rate * 100.0));
        }
        if raw.is_none() {
            reasons.push("no raw samples: no CI".into());
        }
        rows.push(Row {
            key: b.key.clone(),
            verdict,
            base_p50: bd.map(|d| d.p50),
            new_p50: nd.map(|d| d.p50),
            ratio,
            ratio_ci,
            mann_whitney_p: mw,
            p99_ratio,
            reasons,
        });
    }
    for n in &new.cases {
        if base.case(&n.key).is_none() {
            rows.push(Row {
                key: n.key.clone(),
                verdict: Verdict::OnlyInNew,
                base_p50: None,
                new_p50: n.e2e.as_ref().map(|d| d.p50),
                ratio: None,
                ratio_ci: None,
                mann_whitney_p: None,
                p99_ratio: None,
                reasons: Vec::new(),
            });
        }
    }
    rows
}

/// Compare two result directories (or `summary.json` files).
pub fn compare_paths(base: &Path, new: &Path, options: &CompareOptions) -> std::io::Result<Comparison> {
    let (bs, ns) = (Summary::load(base)?, Summary::load(new)?);
    let raw = |p: &Path| if p.is_dir() { load_samples(p).ok().map(group) } else { None };
    let (braw, nraw) = (raw(base), raw(new));
    let rows = compare_summaries(&bs, &ns, braw.as_ref(), nraw.as_ref(), options);
    Ok(Comparison {
        base: base.display().to_string(),
        new: new.display().to_string(),
        options: options.clone(),
        rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::results::summarize;
    use crate::runner::CaseResult;
    use crate::schema::{CaseMeta, Mode, Tier};
    use crate::stats::Rng;

    fn run_of(cases: &[(&str, f64, f64)], seed: u64) -> (Summary, BTreeMap<Key, Vec<f64>>) {
        let mut rng = Rng::new(seed);
        let results: Vec<CaseResult> = cases
            .iter()
            .map(|&(name, base, ok_rate)| {
                let key = Key::new("C1", name, "cu", Tier::T0, Mode::Warm);
                let samples = (0..400)
                    .map(|i| {
                        let jitter = (rng.next_u64() % 1000) as f64 / 1000.0;
                        let mut s = Sample::ok(&key, i, (base * (1.0 + 0.05 * jitter)) as u64);
                        s.ok = (i as f64) < 400.0 * ok_rate;
                        s
                    })
                    .collect();
                CaseResult { key, meta: CaseMeta::default(), samples }
            })
            .collect();
        let summary = summarize("t", &results, Vec::new(), 200);
        let raw = group(results.into_iter().flat_map(|r| r.samples).collect());
        (summary, raw)
    }

    #[test]
    fn classifies_regressions_improvements_and_noise() {
        let (base, braw) = run_of(
            &[
                ("slow", 100_000.0, 1.0),
                ("fast", 100_000.0, 1.0),
                ("same", 100_000.0, 1.0),
                ("tiny", 100.0, 1.0),
                ("flaky", 1e5, 1.0),
                ("gone", 1e5, 1.0),
            ],
            1,
        );
        let (new, nraw) = run_of(
            &[
                ("slow", 130_000.0, 1.0),
                ("fast", 60_000.0, 1.0),
                ("same", 101_000.0, 1.0),
                ("tiny", 300.0, 1.0),
                ("flaky", 1e5, 0.9),
                ("added", 1e5, 1.0),
            ],
            2,
        );
        let rows = compare_summaries(&base, &new, Some(&braw), Some(&nraw), &CompareOptions::default());
        let v = |name: &str| rows.iter().find(|r| r.key.variant == name).unwrap().verdict;
        assert_eq!(v("slow"), Verdict::Regressed);
        assert_eq!(v("fast"), Verdict::Improved);
        assert_eq!(v("same"), Verdict::Unchanged);
        assert_eq!(v("tiny"), Verdict::Unchanged, "under the noise floor");
        assert_eq!(v("flaky"), Verdict::Regressed, "ok-rate drop is a regression");
        assert_eq!(v("gone"), Verdict::OnlyInBase);
        assert_eq!(v("added"), Verdict::OnlyInNew);
        let slow = rows.iter().find(|r| r.key.variant == "slow").unwrap();
        let ci = slow.ratio_ci.unwrap();
        assert!(ci.lo > 1.2 && ci.hi < 1.4, "{ci:?}");
        assert!(slow.mann_whitney_p.unwrap() < 1e-6);

        let cmp = Comparison { base: "a".into(), new: "b".into(), options: CompareOptions::default(), rows };
        assert_eq!(cmp.regressions(), 2);
        let md = cmp.to_markdown();
        assert!(md.contains("**2 regressed, 1 improved"), "{md}");
        let first_row = md.lines().find(|l| l.starts_with("| **REGRESSED**")).unwrap();
        assert!(md.find(first_row).unwrap() < md.find("| improved").unwrap());
    }

    #[test]
    fn without_raw_samples_ratio_alone_decides() {
        let (base, _) = run_of(&[("x", 100_000.0, 1.0)], 1);
        let (new, _) = run_of(&[("x", 150_000.0, 1.0)], 2);
        let rows = compare_summaries(&base, &new, None, None, &CompareOptions::default());
        assert_eq!(rows[0].verdict, Verdict::Regressed);
        assert!(rows[0].ratio_ci.is_none());
        assert!(rows[0].reasons.iter().any(|r| r.contains("no raw samples")));
    }
}
