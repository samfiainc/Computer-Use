//! `daemon run|start|status|stop|install-launchd|uninstall`.
//!
//! On Windows the daemon listens on an `AF_UNIX` socket (Windows 10 1803 and later), and
//! `install` / `uninstall` manage a per-user login item (`HKCU\...\Run`) instead of a
//! LaunchAgent.

use std::path::Path;
#[cfg(any(unix, windows))]
use std::time::{Duration, Instant};

use cu_core::{Error, Result};
#[cfg(any(unix, windows))]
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
    #[cfg(any(unix, windows))]
    pub stats: cu_daemon::Stats,
    #[cfg(any(unix, windows))]
    pub protocol: u32,
}

/// Connect, ping and ask for version and stats. `Err(NotFound)` when nothing is listening.
#[cfg(any(unix, windows))]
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

#[cfg(not(any(unix, windows)))]
pub fn probe(_socket: &Path) -> Result<DaemonInfo> {
    Err(Error::Unsupported("the daemon needs Unix-domain sockets (Unix, or Windows 10 1803+)".into()))
}

#[cfg(not(any(unix, windows)))]
pub fn daemon(_ctx: &mut Ctx, _p: &Parsed) -> Result<Out> {
    Err(Error::Unsupported("the daemon needs Unix-domain sockets (Unix, or Windows 10 1803+)".into()))
}

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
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

#[cfg(any(unix, windows))]
fn run(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let config = server_config(ctx, p)?;
    // The daemon owns the machine; it never forwards to another daemon.
    ctx.g.daemon = crate::args::DaemonMode::Never;
    let events = !p.has("no-events");
    // On the real machine the facade hosts the daemon, so the capture stream, the
    // accessibility observer and the app monitor push changes to subscribers. The mock (and
    // `--no-events`) take the plain route.
    let hosted = if events && !ctx.g.mock && cfg!(feature = "system") {
        let policy = match &ctx.g.policy {
            Some(spec) => Some(crate::cmd::policy::load(spec)?),
            // A dry run without a policy checks nothing but performs nothing either.
            None if ctx.g.dry_run => Some(cu_safety::Policy::permissive()),
            None => None,
        };
        Some(crate::system::host_daemon(config.clone(), policy, ctx.g.dry_run)?)
    } else {
        None
    };
    let (server, how, _host) = match hosted {
        Some((host, server)) => (server, "system, change events pushed", Some(host)),
        None => {
            let backend = ctx.backend()?;
            let server = cu_daemon::Server::bind(backend.clone(), config)?;
            if events {
                watch_changes(backend, server.handle());
            }
            (server, ctx.source().map_or("?", |s| s.name()), None)
        }
    };
    let socket = server.socket_path().to_path_buf();
    if !ctx.g.quiet {
        eprintln!("cu daemon {} listening on {} ({how})", env!("CARGO_PKG_VERSION"), socket.display());
    }
    server.run()?;
    Ok(Out::new(json!({ "socket": socket, "stopped": true }), ""))
}

/// Push app and focus changes to the daemon's subscribers through [`ServerHandle::notify`], so
/// they hear about them within one tick instead of at their own next poll. This is the route
/// for backends without notifications of their own (the mock); on the real machine the facade
/// wires the real sources instead (see `run`).
///
/// The changes are found by polling the backend the daemon serves (cu-wait's
/// `PollingSource`: frontmost app and the set of running apps, two cheap calls per tick), and
/// only while somebody is subscribed. Frame events stay on the daemon's own per-subscription
/// polling: a capture per tick is too expensive to run for every daemon.
///
/// [`ServerHandle::notify`]: cu_daemon::ServerHandle::notify
#[cfg(any(unix, windows))]
fn watch_changes(backend: cu_core::Backend, handle: cu_daemon::ServerHandle) {
    use cu_wait::{ChangeKind, ChangeKinds, PollingSource};

    const TICK: Duration = Duration::from_millis(50);
    const IDLE: Duration = Duration::from_millis(250);
    let watch = move || {
        let source = PollingSource::new(backend).with_kinds(ChangeKinds::FRONTMOST_APP | ChangeKinds::APPS);
        while !handle.is_shutting_down() {
            if handle.stats().subscriptions == 0 {
                std::thread::sleep(IDLE);
                continue;
            }
            let fired = source.poll_once();
            if fired.contains(ChangeKind::FrontmostApp) {
                handle.notify(cu_daemon::Change::Focus);
            }
            if fired.contains(ChangeKind::Apps) {
                handle.notify(cu_daemon::Change::Apps);
            }
            std::thread::sleep(TICK);
        }
    };
    // Without the thread the daemon still works; subscriptions just poll for themselves.
    let _ = std::thread::Builder::new().name("cu-daemon-watch".into()).spawn(watch);
}

/// Open the daemon's log for appending, next to its socket. The directory is created
/// owner-only like the daemon's own socket directory; the log is owner-only too (it can name
/// apps, windows and errors), and on Unix a symlink planted at its predictable name is refused
/// rather than followed.
#[cfg(any(unix, windows))]
fn open_log(log: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.create(true).append(true);
    if let Some(dir) = log.parent().filter(|d| !d.as_os_str().is_empty()) {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(dir)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    o.open(log)
}

#[cfg(any(unix, windows))]
fn start(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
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
    if p.has("no-events") {
        cmd.arg("--no-events");
    }
    let log = socket.with_extension("log");
    let stderr = open_log(&log)?;
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(stderr);
    // Detach from this terminal's job control (Unix) / console and Ctrl+C group (Windows).
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        // CreateProcess hands the daemon every inheritable handle, not just the three set
        // above, and this process's own stdio usually is inheritable (it came from a parent
        // that captured it). A daemon holding the write end of our caller's stdout pipe would
        // keep anyone reading it to the end — `cu daemon start | ...`, `Command::output()` —
        // waiting until the daemon exits.
        stdio_not_inherited();
    }
    let mut child = cmd.spawn()?;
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

/// Stop this process's standard handles from being inherited by children it spawns. Their
/// own stdio is passed explicitly, so this only keeps stray copies out of them.
#[cfg(windows)]
fn stdio_not_inherited() {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn SetHandleInformation(handle: *mut c_void, mask: u32, flags: u32) -> i32;
    }
    const STD_INPUT_HANDLE: u32 = -10i32 as u32;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const HANDLE_FLAG_INHERIT: u32 = 1;
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle has no preconditions; SetHandleInformation only changes the
        // inherit flag of a handle this process owns, and fails harmlessly on a null or
        // invalid one (no console, pseudo-handles).
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() && handle as isize != -1 {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

#[cfg(any(unix, windows))]
fn status(ctx: &mut Ctx) -> Result<Out> {
    let socket = ctx.socket_path();
    let info = probe(&socket)?;
    let s = &info.stats;
    // Read the counters through their serialized form, so fields a newer cu-daemon adds (and
    // ones this build does not know by name) still show up.
    let stats = serde_json::to_value(s).map_err(|e| Error::other(e.to_string()))?;
    let count = |key: &str| stats.get(key).and_then(serde_json::Value::as_u64);
    let dropped = ["dropped_events", "events_dropped"].iter().find_map(|k| count(k));
    let mut text = format!(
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
    text.push_str(&format!(
        "\nconnections: {} now, {} since start; busy {:.1} ms in handlers",
        s.connections,
        s.connections_total,
        s.busy_us as f64 / 1000.0
    ));
    text.push_str(&format!(
        "\nevents: {} subscription(s), {} sent, {}",
        s.subscriptions,
        s.events_sent,
        match dropped {
            Some(n) => format!("{n} dropped"),
            None => "dropped count not reported by this daemon".to_string(),
        }
    ));
    text.push_str(&format!(
        "\nframes: {} via shared memory ({} reused), {} inline",
        s.frames_shm, s.frames_shm_reused, s.frames_inline
    ));
    Ok(Out::new(
        json!({
            "running": true,
            "socket": socket,
            "pid": info.pid,
            "version": info.version,
            "protocol": info.protocol,
            "ping_us": info.ping_us,
            "stats": stats,
            "connections": { "current": s.connections, "total": s.connections_total },
            "events": { "subscriptions": s.subscriptions, "sent": s.events_sent, "dropped": dropped },
        }),
        text,
    ))
}

#[cfg(any(unix, windows))]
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
        // A preset travels by name; a file by absolute path (launchd starts in `/`).
        let policy = if crate::cmd::policy::is_preset(policy) {
            policy.clone()
        } else {
            std::fs::canonicalize(policy)?
        };
        agent.args.extend(["--policy".into(), policy.display().to_string()]);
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

#[cfg(windows)]
fn login_item(p: &Parsed) -> cu_daemon::login_item::LoginItem {
    let exe = std::env::current_exe().unwrap_or_else(|_| "cu.exe".into());
    let mut item = cu_daemon::login_item::LoginItem::new(exe);
    if let Some(label) = p.get("label") {
        item.name = label.to_string();
    }
    item
}

/// Windows: register `cu daemon start` to run at every login of this user (a value under
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`), and start the daemon now unless
/// `--no-load`. `start` spawns the daemon without a console window and returns, so the console
/// Windows opens for a login item closes at once. With `--dir`, only a `.cmd` script with the
/// same command is written there.
#[cfg(windows)]
fn install(ctx: &mut Ctx, p: &Parsed) -> Result<Out> {
    let mut item = login_item(p);
    item.args =
        vec!["daemon".into(), "start".into(), "--socket".into(), ctx.socket_path().display().to_string()];
    if let Some(policy) = &ctx.g.policy {
        // A preset travels by name; a file by absolute path (the login item starts elsewhere).
        let policy = if crate::cmd::policy::is_preset(policy) {
            policy.clone()
        } else {
            std::fs::canonicalize(policy)?
        };
        item.args.extend(["--policy".into(), policy.display().to_string()]);
    }
    if let Some(dir) = p.get("dir") {
        let path = item.write_script(Path::new(dir))?;
        return Ok(Out::new(
            json!({ "script": path, "label": item.name, "command": item.command_line(), "loaded": false }),
            format!("wrote {}", path.display()),
        ));
    }
    item.install()?;
    let load = !p.has("no-load");
    if load {
        start(ctx, p)?;
    }
    Ok(Out::new(
        json!({
            "registry": format!("HKCU\\{}\\{}", cu_daemon::login_item::RUN_KEY, item.name),
            "label": item.name,
            "command": item.command_line(),
            "loaded": load,
        }),
        format!(
            "{} login item {:?}: {}",
            if load { "installed and started" } else { "installed" },
            item.name,
            item.command_line()
        ),
    ))
}

/// Windows: remove the login item (or, with `--dir`, the `.cmd` script). A running daemon
/// keeps running; `cu daemon stop` stops it.
#[cfg(windows)]
fn uninstall(p: &Parsed) -> Result<Out> {
    let item = login_item(p);
    let removed = match p.get("dir") {
        Some(dir) => item.remove_script(Path::new(dir))?,
        None => item.uninstall()?,
    };
    Ok(Out::new(
        json!({ "removed": removed, "label": item.name }),
        if removed {
            format!("removed login item {:?}", item.name)
        } else {
            format!("no login item {:?}", item.name)
        },
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn log_is_owner_only_and_never_a_symlink() {
        let root = std::env::temp_dir().join(format!("cucli-daemonlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        let log = root.join("run/daemon.log");
        drop(super::open_log(&log).unwrap());
        assert_eq!((mode(&root.join("run")), mode(&log)), (0o700, 0o600));

        let victim = root.join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        let planted = root.join("run/planted.log");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();
        assert!(super::open_log(&planted).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        let _ = std::fs::remove_dir_all(&root);
    }
}
