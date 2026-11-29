//! `record`, `replay` and `report` (trajectories via cu-record).

use std::path::Path;
use std::sync::Arc;

use cu_core::{Error, Result};
use cu_record::{describe_call, RecordOptions, ReplayerOptions, ReportOptions, Sink, StepStatus, Trajectory};
use serde_json::{json, Value};

use crate::args::{self, Parsed};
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
    if p.has("keep-text") {
        options.redaction = cu_record::Redaction::keep_text();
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

fn open(path: &str) -> Result<Trajectory> {
    Ok(Trajectory::open(Path::new(path))?)
}

pub fn replay(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let traj = Arc::new(open(p.arg(0))?);
    let speed = p.num::<f64>("speed")?.unwrap_or(1.0);
    let options =
        ReplayerOptions { speed, stop_on_error: !p.has("keep-going"), ..ReplayerOptions::default() };
    let backend = ctx.backend()?;
    let mut replayer = cu_record::Replayer::new(traj, options);
    let total = replayer.steps().len();
    let run = replayer.run(&backend);
    let mut lines = Vec::new();
    let steps: Vec<Value> = run
        .outcomes
        .iter()
        .map(|o| {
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
        })
        .collect();
    let failures = run.failures().count();
    if failures > 0 || !run.completed {
        let first =
            run.failures().next().map(|o| format!("step {}", o.index)).unwrap_or_else(|| "stopped".into());
        return Err(Error::other(format!(
            "replay failed: {failures} of {total} step(s) failed ({first})\n{}",
            lines.join("\n")
        )));
    }
    Ok(Out::new(
        json!({ "steps": steps, "total": total, "completed": run.completed, "cancelled": run.cancelled }),
        lines.join("\n"),
    ))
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
            std::fs::write(path, body.as_bytes())?;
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
