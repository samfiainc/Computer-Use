//! `daemon run|start|status|stop|install-launchd|uninstall`.

use std::path::Path;
#[cfg(unix)]
use std::time::{Duration, Instant};

use cu_core::{Error, Result};
#[cfg(unix)]
use serde_json::json;

use crate::args::Parsed;
use crate::ctx::Ctx;
use crate::output::Out;

/// What a live daemon says about itself.
#[derive(Debug, Clone)]
pub struct DaemonInfo {
    pub pid: u32,
    pub version: String,
    pub ping_us: f64,
    #[cfg(unix)]
    pub stats: cu_daemon::Stats,
    #[cfg(unix)]
    pub protocol: u32,
}

/// Connect, ping and ask for version and stats. `Err(NotFound)` when nothing is listening.
#[cfg(unix)]
pub fn probe(socket: &Path) -> Result<DaemonInfo> {
    if !socket.exists() {
        return Err(Error::NotFound(format!("no daemon at {}", socket.display())));
    }
    let client = crate::ctx::daemon_client(socket, Duration::from_millis(500), false)
        .map_err(|e| Error::NotFound(format!("no daemon at {} ({e})", socket.display())))?;
    let ping = client.ping()?;
    let version = client.version()?;
    let stats = client.stats()?;
    Ok(DaemonInfo {
        pid: version.pid,
        version: version.version,
        ping_us: ping.as_secs_f64() * 1e6,
        stats,
        protocol: version.protocol,
    })
}

#[cfg(not(unix))]
pub fn probe(_socket: &Path) -> Result<DaemonInfo> {
    Err(Error::Unsupported("the daemon needs Unix sockets".into()))
}

#[cfg(not(unix))]
pub fn daemon(_ctx: &mut Ctx, _p: &Parsed) -> Result<Out> {
    Err(Error::Unsupported("the daemon needs Unix sockets".into()))
}

#[cfg(unix)]
pub fn daemon(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    match p.arg(0) {
        "run" => run(ctx, p),
        "start" => start(ctx, p),
        "status" => status(ctx),
        "stop" => stop(ctx),
        "install-launchd" | "install" => install(ctx, p),
        "uninstall" | "uninstall-launchd" => uninstall(p),
        other => Err(Error::InvalidArgument(format!(
            "unknown daemon action {other:?} (run, start, status, stop, install-launchd, uninstall)"
        ))),
    }
}

#[cfg(unix)]
fn server_config(ctx: &Ctx, p: &Parsed) -> Result<cu_daemon::ServerConfig> {
    let mut config = cu_daemon::ServerConfig::at(ctx.socket_path());
    if let Some(secs) = p.num::<f64>("idle-timeout")? {
        config.idle_timeout = Some(Duration::from_secs_f64(secs.max(0.0)));
    }
    if let Some(addr) = p.get("tcp") {
        let addr =
            addr.parse().map_err(|_| Error::InvalidArgument(format!("--tcp: {addr:?} is not HOST:PORT")))?;
        let token = p
            .get("token")
            .map(str::to_string)
            .or_else(|| std::env::var("CU_DAEMON_TOKEN").ok())
            .ok_or_else(|| Error::InvalidArgument("--tcp needs --token (or CU_DAEMON_TOKEN)".into()))?;
        config.tcp = Some(cu_daemon::TcpConfig { addr, token, allow_non_loopback: false });
    }
    Ok(config)
}

#[cfg(unix)]
fn run(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let config = server_config(ctx, p)?;
    // The daemon owns the machine; it never forwards to another daemon.
    ctx.g.daemon = crate::args::DaemonMode::Never;
    let backend = ctx.backend()?;
    let server = cu_daemon::Server::bind(backend, config)?;
    let socket = server.socket_path().to_path_buf();
    if !ctx.g.quiet {
        eprintln!(
            "cu daemon {} listening on {} ({})",
            env!("CARGO_PKG_VERSION"),
            socket.display(),
            ctx.source().map_or("?", |s| s.name())
        );
    }
    server.run()?;
    Ok(Out::new(json!({ "socket": socket, "stopped": true }), ""))
}

#[cfg(unix)]
fn start(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let socket = ctx.socket_path();
    if let Ok(info) = probe(&socket) {
        return Ok(Out::new(
            json!({ "socket": socket, "pid": info.pid, "already_running": true }),
            format!("already running (pid {}) at {}", info.pid, socket.display()),
        ));
    }
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("daemon").arg("run").arg("--socket").arg(&socket).arg("--quiet");
    if ctx.g.mock {
        cmd.arg("--mock");
    }
    if ctx.g.dry_run {
        cmd.arg("--dry-run");
    }
    if let Some(policy) = &ctx.g.policy {
        cmd.arg("--policy").arg(policy);
    }
    for key in ["idle-timeout", "tcp", "token"] {
        if let Some(v) = p.get(key) {
            cmd.arg(format!("--{key}")).arg(v);
        }
    }
    let log = socket.with_extension("log");
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let stderr = std::fs::OpenOptions::new().create(true).append(true).open(&log)?;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(stderr).process_group(0).spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(info) = probe(&socket) {
            return Ok(Out::new(
                json!({ "socket": socket, "pid": info.pid, "already_running": false, "log": log }),
                format!("started (pid {}) at {}", info.pid, socket.display()),
            ));
        }
        if let Some(status) = child.try_wait()? {
            return Err(Error::other(format!("daemon exited with {status}; see {}", log.display())));
        }
        if Instant::now() > deadline {
            return Err(Error::Timeout(
                Duration::from_secs(10),
                format!("daemon did not come up; see {}", log.display()),
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn status(ctx: &mut Ctx) -> Result<Out> {
    let socket = ctx.socket_path();
    let info = probe(&socket)?;
    let s = &info.stats;
    let text = format!(
        "running: pid {} version {} at {}\nping {:.0} µs, uptime {:.1} s, {} client(s), {} request(s), {} error(s){}",
        info.pid,
        info.version,
        socket.display(),
        info.ping_us,
        s.uptime_ms as f64 / 1000.0,
        s.connections,
        s.requests,
        s.errors,
        if s.kill_switch { ", KILL SWITCH ENGAGED" } else { "" }
    );
    Ok(Out::new(
        json!({
            "running": true,
            "socket": socket,
            "pid": info.pid,
            "version": info.version,
            "protocol": info.protocol,
            "ping_us": info.ping_us,
            "stats": s,
        }),
        text,
    ))
}

#[cfg(unix)]
fn stop(ctx: &mut Ctx) -> Result<Out> {
    let socket = ctx.socket_path();
    let info = probe(&socket)?;
    let client = crate::ctx::daemon_client(&socket, Duration::from_millis(500), false)?;
    // The daemon may close the connection before answering; either way it is going down.
    let _ = client.shutdown_daemon();
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(10);
    while probe(&socket).is_ok() {
        if Instant::now() > deadline {
            return Err(Error::Timeout(
                Duration::from_secs(10),
                format!("daemon pid {} did not stop", info.pid),
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(Out::new(json!({ "stopped": true, "pid": info.pid }), format!("stopped pid {}", info.pid)))
}

#[cfg(unix)]
fn agent(p: &Parsed) -> cu_daemon::launchd::LaunchAgent {
    let exe = std::env::current_exe().unwrap_or_else(|_| "cu".into());
    let mut agent = cu_daemon::launchd::LaunchAgent::new(exe);
    if let Some(label) = p.get("label") {
        agent.label = label.to_string();
    }
    agent
}

#[cfg(unix)]
fn install(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let mut agent = agent(p);
    agent.args =
        vec!["daemon".into(), "run".into(), "--socket".into(), ctx.socket_path().display().to_string()];
    if let Some(policy) = &ctx.g.policy {
        let abs = std::fs::canonicalize(policy)?;
        agent.args.extend(["--policy".into(), abs.display().to_string()]);
    }
    if let Some(home) = std::env::var_os("HOME") {
        let logs = Path::new(&home).join("Library/Logs/cu-daemon.log");
        agent.stdout_path = Some(logs.clone());
        agent.stderr_path = Some(logs);
    }
    let (path, load) = match p.get("dir") {
        Some(dir) => (agent.install_to(Path::new(dir))?, false),
        None => (agent.install()?, !p.has("no-load")),
    };
    if load {
        // Replace a job that is already loaded.
        let _ = agent.bootout();
        agent.bootstrap(&path)?;
    }
    Ok(Out::new(
        json!({ "plist": path, "label": agent.label, "loaded": load }),
        format!("{} {}", if load { "installed and loaded" } else { "wrote" }, path.display()),
    ))
}

#[cfg(unix)]
fn uninstall(p: &Parsed) -> Result<Out> {
    let agent = agent(p);
    let removed = match p.get("dir") {
        Some(dir) => agent.uninstall_from(Path::new(dir))?,
        None => {
            let _ = agent.bootout();
            agent.uninstall()?
        }
    };
    Ok(Out::new(
        json!({ "removed": removed, "label": agent.label }),
        if removed { "removed" } else { "not installed" },
    ))
}
