//! `version`, `permissions` and `doctor`.

use std::time::Instant;

use cu_core::{Backend, CaptureOptions, Error, Permission, Result, TreeOptions};
use serde_json::{json, Value};

use crate::args::Parsed;
use crate::ctx::{Ctx, Source};
use crate::output::{permission_slug, Out};
use crate::system::{self, State, Status};

pub fn version(_ctx: &mut Ctx) -> Result<Out> {
    let value = json!({
        "name": "cu",
        "version": env!("CARGO_PKG_VERSION"),
        "daemon_protocol": cu_daemon::PROTOCOL_VERSION,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
    });
    let text =
        format!("cu {} ({}-{})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH);
    Ok(Out::new(value, text))
}

/// What the CLI calls each permission. `post-events` is the "send synthetic input" half of
/// Accessibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Perm {
    Core(Permission),
    PostEvents,
}

fn perm(v: &str) -> Result<Perm> {
    Ok(match v.to_ascii_lowercase().replace('_', "-").as_str() {
        "screen-recording" | "screen" | "screen-capture" | "capture" => {
            Perm::Core(Permission::ScreenRecording)
        }
        "accessibility" | "ax" => Perm::Core(Permission::Accessibility),
        "input-monitoring" | "input" | "listen" => Perm::Core(Permission::InputMonitoring),
        "automation" => Perm::Core(Permission::Automation),
        "post-events" | "post" => Perm::PostEvents,
        _ => {
            return Err(Error::InvalidArgument(format!(
                "unknown permission {v:?} (screen-recording, accessibility, input-monitoring, post-events)"
            )))
        }
    })
}

fn mock_status(ctx: &mut Ctx) -> Result<Status> {
    let trusted = ctx.backend()?.accessibility.is_trusted();
    let ax = if trusted { State::Granted } else { State::Denied };
    Ok(Status {
        screen_recording: State::Granted,
        accessibility: ax,
        input_monitoring: State::Granted,
        post_events: ax,
    })
}

fn current_status(ctx: &mut Ctx) -> Result<Status> {
    if ctx.g.mock {
        mock_status(ctx)
    } else {
        system::status()
    }
}

fn status_value(s: &Status) -> Value {
    json!({
        "screen_recording": s.screen_recording.name(),
        "accessibility": s.accessibility.name(),
        "input_monitoring": s.input_monitoring.name(),
        "post_events": s.post_events.name(),
        "all_granted": s.all_granted(),
        "missing": s.missing().into_iter().map(permission_slug).collect::<Vec<_>>(),
    })
}

fn status_text(s: &Status) -> String {
    let rows = [
        ("screen-recording", s.screen_recording, "screenshots, OCR, other apps' window titles"),
        ("accessibility", s.accessibility, "reading and pressing UI elements, focusing windows"),
        ("post-events", s.post_events, "synthetic mouse and keyboard input"),
        ("input-monitoring", s.input_monitoring, "kill-switch hotkey (optional)"),
    ];
    rows.iter()
        .map(|(name, st, what)| format!("{:<17} {:<15} {what}", name, st.name()))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn permissions(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let mock = ctx.g.mock;
    let action = p.pos.first().map_or("status", String::as_str);
    let target = p.pos.get(1).map(|v| perm(v)).transpose()?;
    match action {
        "status" | "check" => {
            let status = current_status(ctx)?;
            let mut value = status_value(&status);
            value["responsible_process_note"] =
                json!("permissions belong to the app that launched cu (your terminal or agent host)");
            Ok(Out::new(value, status_text(&status)))
        }
        "request" => {
            let target = target
                .ok_or_else(|| Error::InvalidArgument("usage: cu permissions request PERMISSION".into()))?;
            let state = if mock {
                State::Granted
            } else {
                system::request(match target {
                    Perm::Core(p) => Some(p),
                    Perm::PostEvents => None,
                })?
            };
            Ok(Out::new(json!({ "state": state.name() }), state.name()))
        }
        "open" | "settings" => {
            let p = match target {
                Some(Perm::Core(p)) => p,
                Some(Perm::PostEvents) | None => Permission::Accessibility,
            };
            let url = system::settings_url(p);
            if !mock {
                system::open_settings(p)?;
            }
            Ok(Out::new(json!({ "opened": url }), format!("opened {url}")))
        }
        other => Err(Error::InvalidArgument(format!(
            "unknown permissions action {other:?} (status, request, open)"
        ))),
    }
}

/// Latency statistics of one primitive, in microseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub name: &'static str,
    pub ok: usize,
    pub min_us: f64,
    pub median_us: f64,
    pub p90_us: f64,
    pub error: Option<String>,
}

/// Run `f` `n` times and summarise; stops at the first error.
pub fn measure(name: &'static str, n: usize, mut f: impl FnMut() -> Result<()>) -> Sample {
    let mut times = Vec::with_capacity(n);
    let mut error = None;
    for _ in 0..n.max(1) {
        let t = Instant::now();
        match f() {
            Ok(()) => times.push(t.elapsed().as_secs_f64() * 1e6),
            Err(e) => {
                error = Some(e.to_string());
                break;
            }
        }
    }
    times.sort_by(f64::total_cmp);
    let at = |q: f64| times.get(((times.len() as f64 - 1.0) * q).round() as usize).copied().unwrap_or(0.0);
    Sample {
        name,
        ok: times.len(),
        min_us: times.first().copied().unwrap_or(0.0),
        median_us: at(0.5),
        p90_us: at(0.9),
        error,
    }
}

fn latency(backend: &Backend, n: usize, screen_ok: bool, ax_ok: bool) -> Vec<Sample> {
    let mut out = vec![
        measure("displays", n, || backend.screen.displays().map(drop)),
        measure("cursor_position", n, || backend.input.cursor_position().map(drop)),
        measure("frontmost_app", n, || backend.apps.frontmost_app().map(drop)),
        measure("running_apps", n, || backend.apps.running_apps().map(drop)),
        measure("windows", n, || backend.apps.windows().map(drop)),
        measure("is_trusted", n, || {
            backend.accessibility.is_trusted();
            Ok(())
        }),
    ];
    if ax_ok {
        let opts = TreeOptions { max_nodes: Some(300), timeout_ms: 2000, ..TreeOptions::default() };
        out.push(measure("tree(300 nodes)", n.min(10), || backend.accessibility.tree(&opts).map(drop)));
    }
    if screen_ok {
        let opts = CaptureOptions::default();
        out.push(measure("capture(main display)", n.min(10), || backend.screen.capture(&opts).map(drop)));
    }
    out
}

fn fmt_us(us: f64) -> String {
    if us >= 1000.0 {
        format!("{:.2} ms", us / 1000.0)
    } else {
        format!("{us:.1} µs")
    }
}

pub fn doctor(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let n = p.num::<usize>("iterations")?.unwrap_or(20).clamp(1, 10_000);
    let mut checks: Vec<Value> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut check = |name: &str, ok: bool, detail: String| {
        lines.push(format!("[{}] {name}: {detail}", if ok { " ok " } else { "warn" }));
        checks.push(json!({ "name": name, "ok": ok, "detail": detail }));
    };

    check(
        "cu",
        true,
        format!("{} ({}-{})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH),
    );
    if !ctx.g.mock {
        match system::os_version() {
            Ok((v, supported)) => check("macOS", supported, v),
            Err(e) => check("macOS", false, e.to_string()),
        }
    }

    let socket = ctx.socket_path();
    let daemon = crate::cmd::daemon::probe(&socket);
    match &daemon {
        Ok(info) => check(
            "daemon",
            true,
            format!("running at {} (pid {}, ping {})", socket.display(), info.pid, fmt_us(info.ping_us)),
        ),
        Err(_) => {
            check("daemon", true, format!("not running ({}); commands run in-process", socket.display()))
        }
    }

    let status = current_status(ctx).unwrap_or(Status {
        screen_recording: State::Unknown,
        accessibility: State::Unknown,
        input_monitoring: State::Unknown,
        post_events: State::Unknown,
    });
    for (name, st) in [
        ("screen-recording", status.screen_recording),
        ("accessibility", status.accessibility),
        ("post-events", status.post_events),
    ] {
        check(&format!("permission {name}"), st.is_granted(), st.name().to_string());
    }

    let t = Instant::now();
    let backend = ctx.backend();
    let init_us = t.elapsed().as_secs_f64() * 1e6;
    let source = ctx.source().map_or("none", Source::name).to_string();
    let samples = match &backend {
        Ok(b) => {
            check("backend", true, format!("{source} (ready in {})", fmt_us(init_us)));
            let screen_ok = ctx.g.mock
                || status.screen_recording.is_granted()
                || matches!(ctx.source(), Some(Source::Daemon(_)));
            let ax_ok = b.accessibility.is_trusted();
            latency(b, n, screen_ok, ax_ok)
        }
        Err(e) => {
            check("backend", false, e.to_string());
            Vec::new()
        }
    };

    if !samples.is_empty() {
        lines.push(format!("\nlatency over {n} samples ({source}):"));
        lines.push(format!("  {:<22} {:>10} {:>10} {:>10}", "primitive", "min", "median", "p90"));
        for s in &samples {
            match &s.error {
                Some(e) => lines.push(format!("  {:<22} error: {e}", s.name)),
                None => lines.push(format!(
                    "  {:<22} {:>10} {:>10} {:>10}",
                    s.name,
                    fmt_us(s.min_us),
                    fmt_us(s.median_us),
                    fmt_us(s.p90_us)
                )),
            }
        }
    }
    let latency: Vec<Value> = samples
        .iter()
        .map(|s| {
            json!({ "name": s.name, "samples": s.ok, "min_us": s.min_us, "median_us": s.median_us,
                    "p90_us": s.p90_us, "error": s.error })
        })
        .collect();
    let value = json!({
        "checks": checks,
        "permissions": status_value(&status),
        "backend": source,
        "backend_init_us": init_us,
        "daemon": daemon.ok().map(|d| json!({ "socket": socket, "pid": d.pid, "version": d.version, "ping_us": d.ping_us })),
        "latency": latency,
    });
    Ok(Out::new(value, lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_names() {
        assert_eq!(perm("Screen-Recording").unwrap(), Perm::Core(Permission::ScreenRecording));
        assert_eq!(perm("post_events").unwrap(), Perm::PostEvents);
        assert!(perm("camera").is_err());
    }

    #[test]
    fn measuring() {
        let s = measure("noop", 5, || Ok(()));
        assert_eq!(s.ok, 5);
        assert!(s.min_us <= s.median_us && s.median_us <= s.p90_us);
        let s = measure("fails", 5, || Err(Error::other("boom")));
        assert_eq!((s.ok, s.error.as_deref()), (0, Some("boom")));
    }
}
