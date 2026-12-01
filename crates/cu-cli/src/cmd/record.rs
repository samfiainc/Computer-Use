//! `record`, `replay` and `report` (trajectories via cu-record).

use std::path::Path;
use std::sync::Arc;

use cu_core::{Error, Result};
use cu_record::{
    describe_call, Assertions, At, Check, DiffOptions, RecordOptions, RecordingBackend, Redaction,
    ReplayerOptions, ReportOptions, ScrubOptions, Sink, StepOutcome, StepStatus, Trajectory, TreeCapture,
    Verdict, ViewerOptions,
};
use serde_json::{json, Value};

use crate::args::{self, Parsed};
use crate::cmd::replay_gate::{self, ReplayPlan};
use crate::ctx::Ctx;
use crate::output::Out;

fn summary_value(s: &cu_record::Summary) -> Value {
    json!({
        "events": s.events,
        "calls": s.calls,
        "actions": s.actions,
        "observations": s.observations,
        "errors": s.errors,
        "steps": s.steps,
        "notes": s.notes,
        "unique_frames": s.unique_frames,
        "stored_frames": s.stored_frames,
        "trees": s.trees,
        "duration_ms": s.duration.as_millis() as u64,
        "ops": s.ops,
        "clean_end": s.clean_end,
    })
}

pub fn record(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let path = p.arg(0).to_string();
    let inner_argv = &p.pos[1..];
    let (name, rest) =
        inner_argv.split_first().ok_or_else(|| Error::InvalidArgument("record needs a command".into()))?;
    let cmd = args::find_command(name)
        .ok_or_else(|| Error::InvalidArgument(format!("unknown command {name:?}")))?;
    if matches!(cmd.name, "record" | "mcp" | "daemon" | "help" | "version" | "completions" | "report") {
        return Err(Error::InvalidArgument(format!("`{}` cannot be recorded", cmd.name)));
    }
    let inner = args::parse_command(cmd, rest, &mut ctx.g)?;
    let sink =
        if p.has("packed") { Sink::Packed(path.clone().into()) } else { Sink::Dir(path.clone().into()) };
    let mut options = RecordOptions::default();
    if p.has("no-frames") {
        options.capture_frames = false;
        options.frames_before_actions = false;
        options.frames_after_actions = false;
    }
    options.redaction = redaction(p, if p.has("keep-text") { "keep-text" } else { "default" })?;
    if p.has("action-frames") {
        if p.has("no-frames") {
            return Err(Error::InvalidArgument("--action-frames and --no-frames contradict".into()));
        }
        options.frames_before_actions = true;
        options.frames_after_actions = true;
    }
    if p.has("no-trees") {
        options.trees = TreeCapture::Off;
    }
    if p.has("no-delta") {
        options.delta = None;
    } else if p.get("keyframe-interval").is_some() || p.get("delta-tile").is_some() {
        let mut delta = options.delta.unwrap_or_default();
        if let Some(n) = p.num::<u32>("keyframe-interval")? {
            delta.keyframe_interval = n.max(1);
        }
        if let Some(px) = p.num::<u16>("delta-tile")? {
            if px < 8 {
                return Err(Error::InvalidArgument("--delta-tile must be at least 8 pixels".into()));
            }
            delta.tile = px;
        }
        options.delta = Some(delta);
    }
    if let Some(title) = p.get("title") {
        options.title = Some(title.to_string());
    }
    ctx.record_into(sink, options)?;
    let result = crate::cmd::dispatch(ctx, &inner);
    let summary = ctx.finish_recording()?;
    let out = result?;
    let stats = summary.as_ref().map(|s| {
        json!({
            "events": s.stats.events,
            "calls": s.stats.calls,
            "frames_stored": s.stats.frames_stored,
            "trees_stored": s.stats.trees_stored,
            "dropped_frames": s.stats.dropped_frames,
            "duration_ms": s.duration.as_millis() as u64,
        })
    });
    let note = summary
        .map(|s| format!("recorded {} call(s), {} frame(s) to {path}", s.stats.calls, s.stats.frames_stored))
        .unwrap_or_default();
    let text = if out.text.is_empty() { note } else { format!("{}\n{note}", out.text) };
    Ok(Out {
        value: json!({ "path": path, "command": cmd.name, "result": out.value, "recording": stats }),
        text,
        raw: None,
    })
}

/// The redaction named by `--redact MODE` (with `--redact-region` rectangles painted out).
fn redaction(p: &Parsed, default: &str) -> Result<Redaction> {
    let mut redaction = match p.get("redact").unwrap_or(default) {
        "default" | "hash" => Redaction::default(),
        "strict" => Redaction::strict(),
        "keep-text" | "keep_text" => Redaction::keep_text(),
        "none" | "off" => Redaction::none(),
        other => {
            return Err(Error::InvalidArgument(format!(
                "--redact: unknown mode {other:?} (default, strict, keep-text, none)"
            )))
        }
    };
    let regions = p.all("redact-region").into_iter().map(crate::parse::rect).collect::<Result<Vec<_>>>()?;
    if !regions.is_empty() {
        redaction = redaction.with_frame_regions(move |_frame| regions.clone());
    }
    Ok(redaction)
}

fn open(path: &str) -> Result<Trajectory> {
    Ok(Trajectory::open(Path::new(path))?)
}

fn outcome_row(o: &StepOutcome, lines: &mut Vec<String>) -> Value {
    let call = o.executed.as_ref().map(describe_call).unwrap_or_default();
    let (status, error) = match &o.status {
        StepStatus::Ok => ("ok", None),
        StepStatus::Failed(e) => ("failed", Some(format!("{}: {}", e.code, e.message))),
        StepStatus::Skipped(why) => ("skipped", Some(why.clone())),
        StepStatus::VerifyFailed => ("verify_failed", None),
    };
    lines.push(format!(
        "{:>4} {:<13} {call}{}",
        o.index,
        status,
        error.as_deref().map(|e| format!("  ({e})")).unwrap_or_default()
    ));
    json!({ "index": o.index, "call": call, "status": status, "error": error,
            "elapsed_us": o.elapsed.as_micros() as u64 })
}

/// What the assertions need to see after action `index` (`None`: after the last one).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Looks {
    tree: bool,
    screen: bool,
    text: bool,
}

fn looks_at(assertions: &Assertions, index: Option<usize>) -> Looks {
    let mut looks = Looks::default();
    for a in &assertions.items {
        let here = match (a.at, index) {
            (At::Action(n), Some(i)) => n == i,
            (At::End, None) => true,
            _ => false,
        };
        if here {
            match a.check {
                Check::Exists(_) | Check::Absent(_) | Check::Count(..) => looks.tree = true,
                Check::Screen { .. } => looks.screen = true,
                Check::Text(_) => looks.text = true,
                _ => {}
            }
        }
    }
    looks
}

/// Observe through the recording backend, so the look lands in the re-recording right after
/// the action it follows. Failures are recorded too and make the assertion inconclusive.
fn look(backend: &cu_core::Backend, looks: Looks) {
    if looks.tree {
        let _ = backend.accessibility.tree(&cu_core::TreeOptions::default());
    }
    if looks.screen || looks.text {
        if let Ok(frame) = backend.screenshot() {
            if looks.text {
                let _ = backend.recognize_text(&frame);
            }
        }
    }
}

fn read_assertions(path: &str) -> Result<Assertions> {
    let text = if path == "-" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
        s
    } else {
        std::fs::read_to_string(path)?
    };
    Assertions::parse(&text).map_err(|e| Error::InvalidArgument(format!("{path}: {e}")))
}

pub fn replay(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let traj = Arc::new(open(p.arg(0))?);
    let speed = p.num::<f64>("speed")?.unwrap_or(1.0);
    if speed.is_nan() || speed < 0.0 {
        return Err(Error::InvalidArgument(format!("--speed must be 0 or more, got {speed}")));
    }
    let assertions = p.get("check").map(read_assertions).transpose()?;
    let options =
        ReplayerOptions { speed, stop_on_error: !p.has("keep-going"), ..ReplayerOptions::default() };
    let stop_on_error = options.stop_on_error;
    let skip_failed = options.skip_failed;
    let mut replayer = cu_record::Replayer::new(traj.clone(), options);
    // The file is untrusted: say what it will do and get consent before the backend exists.
    let plan = ReplayPlan::scan(&traj, replayer.steps(), skip_failed);
    replay_gate::confirm(&plan, p.arg(0), ctx.g.dry_run, p.has("yes"))?;
    let backend = ctx.backend()?;
    let total = replayer.steps().len();
    let mut lines = Vec::new();
    if ctx.g.dry_run {
        lines.extend(plan.describe(p.arg(0)).lines().map(str::to_string));
    }

    let Some(assertions) = assertions else {
        let run = replayer.run(&backend);
        let steps: Vec<Value> = run.outcomes.iter().map(|o| outcome_row(o, &mut lines)).collect();
        let failures = run.failures().count();
        if failures > 0 || !run.completed {
            let first = run
                .failures()
                .next()
                .map(|o| format!("step {}", o.index))
                .unwrap_or_else(|| "stopped".into());
            return Err(Error::other(format!(
                "replay failed: {failures} of {total} step(s) failed ({first})\n{}",
                lines.join("\n")
            )));
        }
        return Ok(Out::new(
            json!({ "steps": steps, "total": total, "completed": run.completed, "cancelled": run.cancelled,
                    "plan": plan.to_value() }),
            lines.join("\n"),
        ));
    };

    // With assertions: step through, re-recording in memory, and look where they point.
    let record = RecordOptions { redaction: Redaction::keep_text(), ..RecordOptions::default() };
    let (recording, recorder) = RecordingBackend::wrap(backend, Sink::Memory, record)?;
    let gaps: Vec<u64> = {
        let steps = replayer.steps();
        steps
            .iter()
            .enumerate()
            .map(|(i, s)| if i == 0 { 0 } else { s.t_us.saturating_sub(steps[i - 1].t_us) })
            .collect()
    };
    let mut steps = Vec::with_capacity(total);
    let mut failures = 0usize;
    let mut first_failure = None;
    let mut completed = true;
    for gap_us in gaps {
        if speed > 0.0 {
            std::thread::sleep(check_pause(gap_us, speed));
        }
        let Some(outcome) = replayer.step(&recording) else { break };
        let failed = matches!(outcome.status, StepStatus::Failed(_) | StepStatus::VerifyFailed);
        steps.push(outcome_row(&outcome, &mut lines));
        look(&recording, looks_at(&assertions, Some(outcome.index)));
        if failed {
            failures += 1;
            first_failure.get_or_insert(outcome.index);
            if stop_on_error {
                completed = false;
                break;
            }
        }
    }
    look(&recording, looks_at(&assertions, None));
    drop(recording);
    let replayed = recorder
        .finish()?
        .trajectory
        .ok_or_else(|| Error::other("the in-memory re-recording was not returned"))?;
    let report = assertions.evaluate(&replayed, Some(&traj));
    let checks: Vec<Value> = report
        .results
        .iter()
        .map(|r| {
            let (verdict, detail) = match &r.verdict {
                Verdict::Pass => ("pass", None),
                Verdict::Fail(why) => ("fail", Some(why.clone())),
                Verdict::Inconclusive(why) => ("inconclusive", Some(why.clone())),
            };
            lines.push(format!(
                "{:<13} {}{}",
                format!("[{verdict}]"),
                r.assertion,
                detail.as_deref().map(|d| format!("  ({d})")).unwrap_or_default()
            ));
            json!({ "assertion": r.assertion.to_string(), "verdict": verdict, "detail": detail })
        })
        .collect();
    let failed_checks = report.failures().count();
    if failures > 0 || !completed || failed_checks > 0 {
        let mut why = Vec::new();
        if failures > 0 || !completed {
            why.push(format!(
                "{failures} of {total} step(s) failed ({})",
                first_failure.map_or("stopped".to_string(), |i| format!("step {i}"))
            ));
        }
        if failed_checks > 0 {
            why.push(format!("{failed_checks} of {} assertion(s) did not pass", checks.len()));
        }
        return Err(Error::other(format!("replay failed: {}\n{}", why.join("; "), lines.join("\n"))));
    }
    lines.push(format!("{} assertion(s) passed", checks.len()));
    Ok(Out::new(
        json!({ "steps": steps, "total": total, "completed": completed, "cancelled": false,
                "checks": checks, "checks_passed": true, "plan": plan.to_value() }),
        lines.join("\n"),
    ))
}

/// How long `replay --check` idles before a step: the recorded gap scaled by `speed`, never
/// more than two seconds (also when a tiny speed overflows the division).
fn check_pause(gap_us: u64, speed: f64) -> std::time::Duration {
    let max = std::time::Duration::from_secs(2);
    std::time::Duration::try_from_secs_f64(gap_us as f64 / 1e6 / speed).map_or(max, |d| d.min(max))
}

pub fn report(_ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let traj = open(p.arg(0))?;
    let summary = traj.summary();
    let options = ReportOptions { thumbnails: p.has("thumbnails"), ..ReportOptions::default() };
    let (kind, body) = if p.has("html") {
        ("html", traj.to_html(&options))
    } else if p.has("markdown") {
        ("markdown", traj.to_markdown(&options))
    } else {
        ("summary", summary.to_string())
    };
    let mut value = json!({ "format": kind, "summary": summary_value(&summary) });
    match p.get("output") {
        Some(path) => {
            crate::output::write_private(path, body.as_bytes())?;
            value["path"] = json!(path);
            Ok(Out::new(value, format!("wrote {path}")))
        }
        None => {
            if kind != "summary" {
                value["report"] = json!(body);
            }
            Ok(Out::new(value, body.trim_end().to_string()))
        }
    }
}

/// `trajectory diff A B`, `trajectory scrub IN OUT`, `trajectory view PATH`.
pub fn trajectory(_ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let arity = |n: usize, usage: &str| {
        if p.pos.len() == n {
            Ok(())
        } else {
            Err(Error::InvalidArgument(format!("usage: cu trajectory {usage}")))
        }
    };
    match p.arg(0) {
        "diff" => {
            arity(3, "diff A B")?;
            let (a, b) = (open(p.arg(1))?, open(p.arg(2))?);
            let mut options = DiffOptions::default();
            if let Some(pt) = p.num::<f64>("point-tolerance")? {
                options.point_tolerance = pt.max(0.0);
            }
            if p.has("no-observations") {
                options.compare_observations = false;
            }
            let diff = a.diff(&b, &options);
            let equivalent = diff.is_equivalent();
            let value = json!({
                "equivalent": equivalent,
                "actions_a": diff.actions_a,
                "actions_b": diff.actions_b,
                "matched": diff.matched,
                "structural": diff.structural.len(),
                "results": diff.results.len(),
                "observations": diff.observations.len(),
                "timing": diff.timing.len(),
                "regressions": diff.regressions().count(),
                "improvements": diff.improvements().count(),
                "total_a_ms": diff.total_a.as_secs_f64() * 1e3,
                "total_b_ms": diff.total_b.as_secs_f64() * 1e3,
                "report": diff.to_string(),
            });
            if !equivalent && p.has("exit-code") {
                return Err(Error::other(format!("trajectories differ\n{}", diff.to_string().trim_end())));
            }
            Ok(Out::new(value, diff.to_string().trim_end().to_string()))
        }
        "scrub" => {
            arity(3, "scrub IN OUT")?;
            let (input, output) = (p.arg(1), p.arg(2));
            // `symlink_metadata`, not `exists`: a dangling symlink "does not exist" but would
            // still be written through.
            if std::fs::symlink_metadata(output).is_ok() {
                return Err(Error::InvalidArgument(format!(
                    "{output} already exists; scrub writes a new copy and never overwrites"
                )));
            }
            let traj = open(input)?;
            let options = ScrubOptions {
                redaction: redaction(p, "default")?,
                literals: p.all("literal").into_iter().map(str::to_string).collect(),
                drop_frames: p.has("drop-frames"),
                drop_trees: p.has("drop-trees"),
                drop_annotations: p.has("drop-annotations"),
            };
            let sink = if p.has("packed") { Sink::Packed(output.into()) } else { Sink::Dir(output.into()) };
            traj.scrub(&options, &sink)?;
            let summary = open(output)?.summary();
            Ok(Out::new(
                json!({ "input": input, "output": output, "literals": options.literals.len(),
                        "drop_frames": options.drop_frames, "drop_trees": options.drop_trees,
                        "drop_annotations": options.drop_annotations, "summary": summary_value(&summary) }),
                format!("wrote {output} (the original {input} is untouched)"),
            ))
        }
        "view" => {
            arity(2, "view PATH [-o OUT.html]")?;
            let traj = open(p.arg(1))?;
            let mut options = ViewerOptions::default();
            if let Some(title) = p.get("title") {
                options.title = Some(title.to_string());
            }
            if let Some(px) = p.num::<u32>("max-dim")? {
                options.max_frame_dimension = px.max(1);
            }
            if p.has("no-observations") {
                options.include_observations = false;
            }
            match p.get("output") {
                Some(path) => {
                    traj.write_viewer(path, &options)?;
                    Ok(Out::new(json!({ "format": "viewer", "path": path }), format!("wrote {path}")))
                }
                None => {
                    let html = traj.to_viewer_html(&options);
                    Ok(Out::new(json!({ "format": "viewer", "html": html }), html))
                }
            }
        }
        other => {
            Err(Error::InvalidArgument(format!("unknown trajectory action {other:?} (diff, scrub, view)")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn check_pause_is_capped_and_never_panics() {
        assert_eq!(check_pause(1_000_000, 2.0), Duration::from_millis(500));
        assert_eq!(check_pause(60_000_000, 1.0), Duration::from_secs(2));
        assert_eq!(check_pause(1, 1e-300), Duration::from_secs(2));
        assert_eq!(check_pause(1_000_000, f64::INFINITY), Duration::ZERO);
    }
}
