//! Latency and phase statistics.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use crate::event::EventKind;
use crate::trajectory::Trajectory;

/// Distribution of call durations.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LatencyStats {
    pub count: usize,
    pub errors: usize,
    pub total: Duration,
    pub mean: Duration,
    pub min: Duration,
    pub p50: Duration,
    pub p90: Duration,
    pub p99: Duration,
    pub max: Duration,
}

impl LatencyStats {
    /// Compute from durations in microseconds (nearest-rank percentiles).
    pub fn from_micros(mut samples: Vec<u64>, errors: usize) -> Self {
        if samples.is_empty() {
            return LatencyStats { errors, ..Default::default() };
        }
        samples.sort_unstable();
        let n = samples.len();
        let pct = |p: f64| {
            let rank = ((p / 100.0) * n as f64).ceil() as usize;
            Duration::from_micros(samples[rank.clamp(1, n) - 1])
        };
        let total: u64 = samples.iter().fold(0u64, |a, &b| a.saturating_add(b));
        LatencyStats {
            count: n,
            errors,
            total: Duration::from_micros(total),
            mean: Duration::from_micros(total / n as u64),
            min: Duration::from_micros(samples[0]),
            p50: pct(50.0),
            p90: pct(90.0),
            p99: pct(99.0),
            max: Duration::from_micros(samples[n - 1]),
        }
    }
}

/// Time accounting for one step (or for the events outside any step).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PhaseStats {
    /// `None` for activity outside any step.
    pub step: Option<u64>,
    pub label: Option<String>,
    pub success: Option<bool>,
    pub start: Duration,
    pub duration: Duration,
    pub calls: usize,
    pub actions: usize,
    pub errors: usize,
    /// Time inside action calls.
    pub action_time: Duration,
    /// Time inside observation calls.
    pub observation_time: Duration,
    /// Time between calls: the agent thinking, network round trips, sleeps.
    pub idle_time: Duration,
}

/// Statistics over a whole trajectory.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub per_op: BTreeMap<String, LatencyStats>,
    pub actions: LatencyStats,
    pub observations: LatencyStats,
    pub total: Duration,
    pub action_time: Duration,
    pub observation_time: Duration,
    /// `total` minus time inside calls (clamped at zero if calls overlapped).
    pub idle_time: Duration,
    pub phases: Vec<PhaseStats>,
}

impl Trajectory {
    /// Per-op latency percentiles and per-step time accounting.
    pub fn stats(&self) -> Stats {
        let mut per_op: BTreeMap<&str, (Vec<u64>, usize)> = BTreeMap::new();
        let (mut act, mut obs) = ((Vec::new(), 0), (Vec::new(), 0));
        let mut phases: Vec<PhaseStats> = Vec::new();
        let mut current: Option<PhaseStats> = None;
        let mut loose: Option<PhaseStats> = None;
        let close = |p: &mut PhaseStats, end_us: u64| {
            p.duration = Duration::from_micros(end_us).saturating_sub(p.start);
            p.idle_time = p.duration.saturating_sub(p.action_time.saturating_add(p.observation_time));
        };
        let mut last_end = 0u64;
        for e in &self.events {
            match &e.kind {
                EventKind::StepBegin { step, label } => {
                    if let Some(mut p) = current.take() {
                        close(&mut p, e.t_us);
                        phases.push(p);
                    }
                    current = Some(PhaseStats {
                        step: Some(*step),
                        label: label.clone(),
                        start: Duration::from_micros(e.t_us),
                        ..Default::default()
                    });
                }
                EventKind::StepEnd { step, success, .. } => {
                    if let Some(mut p) = current.take_if_step(*step) {
                        p.success = *success;
                        close(&mut p, e.t_us);
                        phases.push(p);
                    }
                }
                EventKind::Call(c) => {
                    let d = Duration::from_micros(c.dur_us);
                    let failed = !c.result.is_ok();
                    let entry = per_op.entry(c.call.op()).or_default();
                    entry.0.push(c.dur_us);
                    entry.1 += usize::from(failed);
                    let bucket = if c.call.is_action() { &mut act } else { &mut obs };
                    bucket.0.push(c.dur_us);
                    bucket.1 += usize::from(failed);
                    let p = match current.as_mut() {
                        Some(p) => p,
                        None => loose.get_or_insert_with(|| PhaseStats {
                            start: Duration::from_micros(e.t_us),
                            ..Default::default()
                        }),
                    };
                    p.calls += 1;
                    p.errors += usize::from(failed);
                    if c.call.is_action() {
                        p.actions += 1;
                        p.action_time = p.action_time.saturating_add(d);
                    } else {
                        p.observation_time = p.observation_time.saturating_add(d);
                    }
                    last_end = last_end.max(e.end_us());
                }
                _ => {}
            }
            last_end = last_end.max(e.t_us);
        }
        if let Some(mut p) = current.take() {
            close(&mut p, last_end);
            phases.push(p);
        }
        if let Some(mut p) = loose {
            close(&mut p, last_end);
            phases.push(p);
        }
        let actions = LatencyStats::from_micros(act.0, act.1);
        let observations = LatencyStats::from_micros(obs.0, obs.1);
        let total = self.duration();
        Stats {
            per_op: per_op
                .into_iter()
                .map(|(k, (v, e))| (k.to_string(), LatencyStats::from_micros(v, e)))
                .collect(),
            idle_time: total.saturating_sub(actions.total.saturating_add(observations.total)),
            action_time: actions.total,
            observation_time: observations.total,
            actions,
            observations,
            total,
            phases,
        }
    }
}

trait TakeIfStep {
    fn take_if_step(&mut self, step: u64) -> Option<PhaseStats>;
}

impl TakeIfStep for Option<PhaseStats> {
    fn take_if_step(&mut self, step: u64) -> Option<PhaseStats> {
        if self.as_ref().is_some_and(|p| p.step == Some(step)) {
            self.take()
        } else {
            None
        }
    }
}

pub(crate) fn fmt_dur(d: Duration) -> String {
    let us = d.as_micros();
    if us < 1_000 {
        format!("{us}µs")
    } else if us < 1_000_000 {
        format!("{:.2}ms", us as f64 / 1e3)
    } else {
        format!("{:.3}s", us as f64 / 1e6)
    }
}

impl fmt::Display for Stats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "total {}  actions {}  observations {}  idle {}",
            fmt_dur(self.total),
            fmt_dur(self.action_time),
            fmt_dur(self.observation_time),
            fmt_dur(self.idle_time)
        )?;
        writeln!(
            f,
            "{:<16} {:>6} {:>6} {:>10} {:>10} {:>10} {:>10}",
            "op", "count", "errors", "p50", "p90", "p99", "max"
        )?;
        for (op, s) in &self.per_op {
            writeln!(
                f,
                "{:<16} {:>6} {:>6} {:>10} {:>10} {:>10} {:>10}",
                op,
                s.count,
                s.errors,
                fmt_dur(s.p50),
                fmt_dur(s.p90),
                fmt_dur(s.p99),
                fmt_dur(s.max)
            )?;
        }
        for p in &self.phases {
            let name = match (p.step, &p.label) {
                (Some(s), Some(l)) => format!("step {s} ({l})"),
                (Some(s), None) => format!("step {s}"),
                (None, _) => "outside steps".to_string(),
            };
            writeln!(
                f,
                "{name}: {} — {} calls ({} actions, {} errors), action {} / observe {} / idle {}",
                fmt_dur(p.duration),
                p.calls,
                p.actions,
                p.errors,
                fmt_dur(p.action_time),
                fmt_dur(p.observation_time),
                fmt_dur(p.idle_time)
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles() {
        let s = LatencyStats::from_micros((1..=100).collect(), 2);
        assert_eq!(s.p50, Duration::from_micros(50));
        assert_eq!(s.p90, Duration::from_micros(90));
        assert_eq!(s.p99, Duration::from_micros(99));
        assert_eq!(s.max, Duration::from_micros(100));
        assert_eq!(s.min, Duration::from_micros(1));
        assert_eq!(s.mean, Duration::from_micros(50));
        assert_eq!(s.errors, 2);
        let one = LatencyStats::from_micros(vec![7], 0);
        assert_eq!((one.p50, one.p99), (Duration::from_micros(7), Duration::from_micros(7)));
        assert_eq!(LatencyStats::from_micros(vec![], 0).count, 0);
    }
}
