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

fn unknown_status() -> Status {
    Status {
        screen_recording: State::Unknown,
        accessibility: State::Unknown,
        input_monitoring: State::Unknown,
        post_events: State::Unknown,
    }
}

/// Whose permissions a status describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Mock,
    /// This process (in-process backend).
    Process,
    /// The daemon commands go through: it is the process that touches the machine.
    Daemon,
    /// An explicitly selected OSWorld guest, not the host running `cu`.
    Remote,
}

impl Scope {
    fn name(self) -> &'static str {
        match self {
            Scope::Mock => "mock",
            Scope::Process => "process",
            Scope::Daemon => "daemon",
            Scope::Remote => "remote",
        }
    }
}

/// What a backend in another process can tell about its grants, without ever prompting:
/// Accessibility through `is_trusted`, Screen Recording through `has_permission` or, when the
/// backend cannot say, a tiny in-memory capture. Synthetic input and Input Monitoring have no
/// read-only probe over the daemon protocol and stay `unknown`.
fn remote_status(backend: &Backend) -> Status {
    let ax = if backend.accessibility.is_trusted() { State::Granted } else { State::Denied };
    let screen = match backend.screen.has_permission() {
        Some(true) => State::Granted,
        Some(false) => State::Denied,
        None => {
            let probe =
                CaptureOptions { max_dimension: Some(16), max_age_ms: 1000, ..CaptureOptions::default() };
            match backend.screen.capture(&probe) {
                Ok(_) => State::Granted,
                Err(Error::PermissionDenied(_)) => State::Denied,
                Err(_) => State::Unknown,
            }
        }
    };
    Status {
        screen_recording: screen,
        accessibility: ax,
        input_monitoring: State::Unknown,
        post_events: State::Unknown,
    }
}

/// The permissions that matter for the backend commands will use, and whose they are.
fn current_status(ctx: &mut Ctx) -> Result<(Status, Scope)> {
    if ctx.g.mock {
        return Ok((mock_status(ctx)?, Scope::Mock));
    }
    if ctx.g.osworld_url.is_some() {
        return Ok((unknown_status(), Scope::Remote));
    }
    // A daemon is "in use" when commands would go through it: forced, or its socket answers.
    let wants_daemon = match ctx.g.daemon {
        crate::args::DaemonMode::Never => false,
        crate::args::DaemonMode::Force => true,
        crate::args::DaemonMode::Auto => ctx.socket_path().exists(),
    };
    if wants_daemon {
        let backend = ctx.backend()?;
        if matches!(ctx.source(), Some(Source::Daemon(_))) {
            return Ok((remote_status(&backend), Scope::Daemon));
        }
    }
    if cfg!(target_os = "linux") {
        return Ok((unknown_status(), Scope::Process));
    }
    Ok((system::status()?, Scope::Process))
}

/// The executable of another process (`ps`), for saying which binary a daemon is.
#[cfg(windows)]
fn executable_of(pid: u32) -> Option<String> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(process: *mut c_void, flags: u32, name: *mut u16, len: *mut u32)
            -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    // SAFETY: plain call; a null result is checked and a handle is closed exactly once below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` u16s; `process` is a live handle with query rights.
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len) } != 0;
    // SAFETY: closing the handle opened above, once.
    unsafe { CloseHandle(process) };
    ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

#[cfg(not(windows))]
fn executable_of(pid: u32) -> Option<String> {
    let out = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !path.is_empty()).then_some(path)
}

/// Who to grant a permission to, as a sentence.
fn grant_hint(ctx: &Ctx, scope: Scope, p: Permission) -> String {
    match scope {
        Scope::Mock => format!("(mock) {p} would be granted to the app that launched cu"),
        Scope::Daemon => {
            let socket = ctx.socket_path();
            let who = match crate::cmd::daemon::probe(&socket) {
                Ok(info) => match executable_of(info.pid) {
                    Some(exe) => format!("the cu daemon (pid {}, {exe})", info.pid),
                    None => format!("the cu daemon (pid {})", info.pid),
                },
                Err(_) => "the cu daemon".to_string(),
            };
            format!(
                "Commands go through {who}, so its grants are the ones that count. macOS attributes them \
                 to the app that started the daemon (the terminal that ran `cu daemon start`), or to the \
                 cu binary itself when launchd started it (`cu daemon install-launchd`): enable that entry \
                 under System Settings > Privacy & Security > {p}, then restart the daemon \
                 (`cu daemon stop && cu daemon start`)."
            )
        }
        Scope::Process => system::explain(p).unwrap_or_else(|_| {
            format!("Enable the app that launched cu under System Settings > Privacy & Security > {p}.")
        }),
        Scope::Remote => format!("{p} is managed by the selected OSWorld guest, not by the host running cu"),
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
    if ctx.g.osworld_url.is_some() && matches!(action, "request" | "open" | "settings") {
        return Err(Error::Unsupported(
            "OSWorld guest permissions must be managed inside the guest; these commands only affect the local host".into(),
        ));
    }
    let target = p.pos.get(1).map(|v| perm(v)).transpose()?;
    match action {
        "status" | "check" => {
            let (status, scope) = current_status(ctx)?;
            let mut value = status_value(&status);
            value["responsible_process_note"] = if scope == Scope::Remote {
                json!("host permission status does not describe the selected OSWorld guest")
            } else {
                json!("permissions belong to the app that launched cu (your terminal or agent host)")
            };
            value["scope"] = json!(scope.name());
            let mut text = status_text(&status);
            match scope {
                Scope::Mock => {}
                Scope::Daemon => {
                    let socket = ctx.socket_path();
                    let info = crate::cmd::daemon::probe(&socket).ok();
                    let pid = info.as_ref().map(|i| i.pid);
                    let exe = pid.and_then(executable_of);
                    value["daemon"] = json!({ "socket": socket, "pid": pid, "executable": exe });
                    // The daemon answers for what it can be asked without prompting.
                    value["all_granted"] =
                        json!(status.screen_recording.is_granted() && status.accessibility.is_granted());
                    value["missing"] = json!([
                        (Permission::ScreenRecording, status.screen_recording),
                        (Permission::Accessibility, status.accessibility)
                    ]
                    .iter()
                    .filter(|(_, st)| *st == State::Denied || *st == State::NotDetermined)
                    .map(|(p, _)| permission_slug(*p))
                    .collect::<Vec<_>>());
                    text = format!(
                        "permissions of the daemon at {} (pid {}{}), which performs the commands:\n{text}\n\
                         post-events and input-monitoring cannot be asked of a daemon without acting",
                        socket.display(),
                        pid.map_or("?".to_string(), |p| p.to_string()),
                        exe.as_deref().map(|e| format!(", {e}")).unwrap_or_default(),
                    );
                    // This process's own grants matter only for --no-daemon; show them when known.
                    if let Ok(own) = system::status() {
                        value["process"] = status_value(&own);
                    }
                }
                Scope::Process => {}
                Scope::Remote => {}
            }
            if scope != Scope::Mock && scope != Scope::Remote {
                if let Ok(attribution) = system::attribution() {
                    let who = attribution["responsible_name"].as_str().unwrap_or("?").to_string();
                    let own = if scope == Scope::Daemon {
                        "this process's own permissions (used with --no-daemon)"
                    } else {
                        "permissions"
                    };
                    // Windows has no responsible-process attribution (and nothing to grant).
                    if cfg!(target_os = "macos") {
                        text.push_str(&format!("\nmacOS attributes {own} to: {who}"));
                    }
                    value["attribution"] = attribution;
                }
            }
            let missing: Vec<Permission> = [
                (Permission::ScreenRecording, status.screen_recording),
                (Permission::Accessibility, status.accessibility),
            ]
            .iter()
            .filter(|(_, st)| *st == State::Denied || *st == State::NotDetermined)
            .map(|(p, _)| *p)
            .collect();
            if !missing.is_empty() && scope != Scope::Mock && scope != Scope::Remote {
                let hints: Vec<Value> = missing
                    .iter()
                    .map(|p| json!({ "permission": permission_slug(*p), "how": grant_hint(ctx, scope, *p) }))
                    .collect();
                for h in &hints {
                    text.push_str(&format!("\n\n{}", h["how"].as_str().unwrap_or_default()));
                }
                value["grant"] = json!(hints);
            }
            Ok(Out::new(value, text))
        }
        "explain" | "why" => {
            let which = match target {
                Some(Perm::Core(p)) => vec![p],
                Some(Perm::PostEvents) => vec![Permission::Accessibility],
                None => vec![Permission::ScreenRecording, Permission::Accessibility],
            };
            let scope =
                if mock { Scope::Mock } else { current_status(ctx).map_or(Scope::Process, |(_, s)| s) };
            let rows: Vec<(Permission, String)> =
                which.into_iter().map(|p| (p, grant_hint(ctx, scope, p))).collect();
            let mut value = json!({
                "scope": scope.name(),
                "explanations": rows.iter().map(|(p, how)| json!({ "permission": permission_slug(*p), "how": how })).collect::<Vec<_>>(),
            });
            if !mock {
                if let Ok(attribution) = system::attribution() {
                    value["attribution"] = attribution;
                }
            }
            let text = rows.iter().map(|(_, how)| how.as_str()).collect::<Vec<_>>().join("\n\n");
            Ok(Out::new(value, text))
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
            "unknown permissions action {other:?} (status, request, open, explain)"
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

    let build = if cfg!(feature = "system") { "full" } else { "thin" };
    check(
        "cu",
        true,
        format!(
            "{} ({}-{}), {build} build{}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            if build == "thin" {
                ": local system backend is daemon-only; --mock and --osworld also work"
            } else {
                ""
            }
        ),
    );
    if ctx.g.osworld_url.is_some() {
        check("OSWorld", true, "Linux guest selected".into());
    } else if cfg!(target_os = "linux") {
        check("Linux", true, format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH));
    } else if !ctx.g.mock {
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

    let t = Instant::now();
    let backend = ctx.backend();
    let init_us = t.elapsed().as_secs_f64() * 1e6;
    let source = ctx.source().map_or("none", Source::name).to_string();
    let (status, scope) = current_status(ctx).unwrap_or((unknown_status(), Scope::Process));
    let whose = match scope {
        Scope::Daemon => " (of the daemon)",
        Scope::Mock | Scope::Process | Scope::Remote => "",
    };
    if scope != Scope::Remote && !cfg!(target_os = "linux") {
        for (name, st) in [
            ("screen-recording", status.screen_recording),
            ("accessibility", status.accessibility),
            ("post-events", status.post_events),
        ] {
            // Over a daemon, what cannot be asked without acting is not a warning.
            let ok = st.is_granted() || (scope == Scope::Daemon && st == State::Unknown);
            check(&format!("permission {name}{whose}"), ok, st.name().to_string());
        }
    }
    // The guided part: for everything that is missing, exactly what to enable and for whom.
    let mut todo: Vec<Value> = Vec::new();
    let needs = |st: State| st == State::Denied || st == State::NotDetermined;
    let ax_missing = needs(status.accessibility) || needs(status.post_events);
    for (p, missing, what) in [
        (
            Permission::ScreenRecording,
            needs(status.screen_recording),
            "screenshots, OCR and --settle / --observe",
        ),
        (Permission::Accessibility, ax_missing, "reading the UI tree, element actions and synthetic input"),
    ] {
        if missing {
            todo.push(json!({
                "permission": permission_slug(p),
                "needed_for": what,
                "how": grant_hint(ctx, scope, p),
                "open": format!("cu permissions open {}", permission_slug(p)),
            }));
        }
    }

    let samples = match &backend {
        Ok(b) if p.has("no-latency") => {
            let _ = b;
            check("backend", true, format!("{source} (ready in {})", fmt_us(init_us)));
            Vec::new()
        }
        Ok(b) => {
            check("backend", true, format!("{source} (ready in {})", fmt_us(init_us)));
            let screen_ok = ctx.g.mock
                || matches!(ctx.source(), Some(Source::OsWorld))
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

    if todo.is_empty() {
        lines.push(if scope == Scope::Remote || cfg!(target_os = "linux") {
            "\nno host permission grants are required for the selected Linux target".to_string()
        } else {
            "\nnothing to grant: cu can see and control this Mac".to_string()
        });
    } else {
        lines.push("\nwhat to grant:".to_string());
        for (i, t) in todo.iter().enumerate() {
            lines.push(format!(
                "  {}. {} (needed for {})\n     {}\n     open the pane: {}",
                i + 1,
                t["permission"].as_str().unwrap_or_default(),
                t["needed_for"].as_str().unwrap_or_default(),
                t["how"].as_str().unwrap_or_default(),
                t["open"].as_str().unwrap_or_default()
            ));
        }
    }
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
        "permission_scope": scope.name(),
        "grant": todo,
        "build": build,
        "attribution": if ctx.g.mock { None } else { system::attribution().ok() },
        "backend": source,
        "backend_init_us": init_us,
        "daemon": daemon.ok().map(|d| json!({ "socket": socket, "pid": d.pid, "version": d.version, "ping_us": d.ping_us })),
        "latency": latency,
    });
    Ok(Out::new(value, lines.join("\n")))
}

/// `bench`: hand over to the `cu-bench` binary named by `CU_BENCH`, next to this one, or on PATH.
pub fn bench(p: &Parsed) -> Result<Out> {
    let name = if cfg!(windows) { "cu-bench.exe" } else { "cu-bench" };
    let beside = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(name)));
    let on_path =
        || std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(name)).find(|c| c.is_file());
    let named = std::env::var_os("CU_BENCH").map(std::path::PathBuf::from);
    let Some(bin) = named.or_else(|| beside.filter(|c| c.is_file())).or_else(on_path) else {
        return Err(Error::NotFound(
            "cu-bench is not installed next to cu or on PATH; build it with \
             `cargo install --path crates/cu-bench`"
                .into(),
        ));
    };
    let mut command = std::process::Command::new(&bin);
    command.args(&p.pos);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Replace this process: cu-bench owns the terminal, its output and its exit code.
        Err(Error::Io(command.exec()))
    }
    #[cfg(not(unix))]
    {
        let status = command.status()?;
        std::process::exit(status.code().unwrap_or(1));
    }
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
