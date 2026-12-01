//! Per-process (or per-session) state: the lazily built backend and what wraps it.

use std::path::PathBuf;
use std::time::Duration;

use std::sync::{Arc, Mutex};

use cu_core::mock::MockComputer;
use cu_core::{
    Action, Backend, Error, Frame, InputDriver, Key, KeyChord, Modifiers, MouseButton, Point, Result,
};
use cu_observe::Observation;
use cu_record::{RecordOptions, Recorder, RecordingBackend, Sink};
use cu_safety::GuardedBackend;

use crate::args::{DaemonMode, Globals};

/// Where actions end up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Mock,
    Daemon(PathBuf),
    OsWorld,
    System,
}

impl Source {
    pub fn name(&self) -> &'static str {
        match self {
            Source::Mock => "mock",
            Source::Daemon(_) => "daemon",
            Source::OsWorld => "osworld",
            Source::System => "system",
        }
    }
}

/// An [`InputDriver`] that forwards to an override when one is set, else to the default driver.
/// It sits *under* the safety guard and the recorder, so background delivery (`--window`,
/// `--app` on input commands) is still checked by the policy and still recorded.
struct SwitchInput {
    default: Arc<dyn InputDriver>,
    active: Mutex<Option<Arc<dyn InputDriver>>>,
}

impl SwitchInput {
    fn now(&self) -> Arc<dyn InputDriver> {
        let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        active.clone().unwrap_or_else(|| self.default.clone())
    }
}

impl InputDriver for SwitchInput {
    fn cursor_position(&self) -> Result<Point> {
        self.now().cursor_position()
    }
    fn mouse_move(&self, to: Point) -> Result<()> {
        self.now().mouse_move(to)
    }
    fn mouse_down(&self, at: Point, button: MouseButton, n: u8, m: Modifiers) -> Result<()> {
        self.now().mouse_down(at, button, n, m)
    }
    fn mouse_up(&self, at: Point, button: MouseButton, n: u8, m: Modifiers) -> Result<()> {
        self.now().mouse_up(at, button, n, m)
    }
    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()> {
        self.now().mouse_drag_to(to, button)
    }
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        self.now().scroll(at, dx, dy)
    }
    fn key_down(&self, key: Key, m: Modifiers) -> Result<()> {
        self.now().key_down(key, m)
    }
    fn key_up(&self, key: Key, m: Modifiers) -> Result<()> {
        self.now().key_up(key, m)
    }
    fn type_text(&self, text: &str) -> Result<()> {
        self.now().type_text(text)
    }
    fn release_all(&self) -> Result<()> {
        self.now().release_all()
    }
    fn click(&self, at: Point, button: MouseButton, count: u8, m: Modifiers) -> Result<()> {
        self.now().click(at, button, count, m)
    }
    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        self.now().key_chord(chord)
    }
    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        self.now().drag(path, button, duration)
    }
    fn perform(&self, action: &Action) -> Result<()> {
        self.now().perform(action)
    }
}

/// One app (and optionally one of its windows) that input is delivered to in the background.
#[derive(Debug, Clone, PartialEq)]
pub struct Background {
    pub pid: cu_core::Pid,
    pub app: String,
    pub window: Option<cu_core::WindowId>,
    pub bounds: Option<cu_core::Rect>,
}

/// Everything a command may need. The backend is built on first use, so commands that never
/// touch the machine (help, completions, report, daemon status) pay nothing for it.
pub struct Ctx {
    pub g: Globals,
    /// True inside `run` / session mode (affects reconnect behaviour and output).
    pub session: bool,
    backend: Option<Backend>,
    source: Option<Source>,
    mock: Option<MockComputer>,
    guard: Option<GuardedBackend>,
    pending_record: Option<(Sink, RecordOptions)>,
    recorder: Option<Recorder>,
    /// The most recent observation (from `tree` / `observe`), for resolving mark indices.
    pub last_obs: Option<Observation>,
    /// The command already wrote its own output (MCP stdio, sessions); print nothing more.
    pub output_done: bool,
    /// The raw daemon connection when the backend is a daemon (for `act_and_observe`, stats).
    #[cfg(any(unix, windows))]
    daemon: Option<Arc<cu_daemon::Client>>,
    switch: Option<Arc<SwitchInput>>,
    background: Option<(Background, Arc<dyn InputDriver>)>,
    /// `run --settle` / `run --observe MODE`: applied to every acting step that does not say.
    pub default_after: Option<crate::cmd::act::After>,
    /// The frame the last settle ended on: the baseline "did anything change" is judged
    /// against when the next step of a session goes through the daemon.
    pub settled_frame: Option<Frame>,
}

impl Ctx {
    pub fn new(g: Globals) -> Self {
        Ctx {
            g,
            session: false,
            backend: None,
            source: None,
            mock: None,
            guard: None,
            pending_record: None,
            recorder: None,
            last_obs: None,
            output_done: false,
            #[cfg(any(unix, windows))]
            daemon: None,
            switch: None,
            background: None,
            default_after: None,
            settled_frame: None,
        }
    }

    /// Record every backend call of the command(s) that follow into `sink`.
    pub fn record_into(&mut self, sink: Sink, options: RecordOptions) -> Result<()> {
        if self.backend.is_some() {
            return Err(Error::InvalidArgument("record must wrap the backend before first use".into()));
        }
        self.pending_record = Some((sink, options));
        Ok(())
    }

    /// Stop recording and flush the trajectory.
    pub fn finish_recording(&mut self) -> Result<Option<cu_record::RecordSummary>> {
        // Drop our handle on the recording backend first so the writer sees every call.
        self.backend = None;
        match self.recorder.take() {
            Some(r) => Ok(Some(r.finish()?)),
            None => Ok(None),
        }
    }

    /// Which backend is (or would be) in use, without building it.
    pub fn source(&self) -> Option<&Source> {
        self.source.as_ref()
    }

    pub fn socket_path(&self) -> PathBuf {
        self.g.socket.clone().unwrap_or_else(default_socket)
    }

    /// The backend, built on first call: mock, daemon or in-process system backend, then
    /// wrapped by the safety guard (`--policy`, `--dry-run`) and the recorder (`record`).
    pub fn backend(&mut self) -> Result<Backend> {
        if let Some(b) = &self.backend {
            return Ok(b.clone());
        }
        let mut backend = self.base_backend()?;
        if self.g.policy.is_some() || self.g.dry_run {
            let policy = match &self.g.policy {
                Some(spec) => {
                    let policy = crate::cmd::policy::load(spec)?;
                    // A policy that leaves a real path to harm open says so when it is loaded;
                    // `cu policy lint` shows the rest.
                    if !self.g.quiet {
                        for lint in policy.lint() {
                            if lint.level == cu_safety::LintLevel::Danger {
                                eprintln!("cu: policy {}: {lint}", spec.display());
                            }
                        }
                    }
                    policy
                }
                None => cu_safety::Policy::permissive(),
            };
            let guard = GuardedBackend::builder(backend, policy)
                .dry_run(self.g.dry_run)
                .confirmer(crate::cmd::policy::TtyConfirmer)
                .build()?;
            backend = guard.backend();
            self.guard = Some(guard);
        }
        if let Some((sink, options)) = self.pending_record.take() {
            let (wrapped, recorder) = RecordingBackend::wrap(backend, sink, options)?;
            backend = wrapped;
            self.recorder = Some(recorder);
        }
        self.backend = Some(backend.clone());
        Ok(backend)
    }

    fn base_backend(&mut self) -> Result<Backend> {
        if let Some(url) = &self.g.osworld_url {
            let backend = match &self.g.osworld_vnc {
                Some(addr) => cu_osworld::connect_vnc(url, addr)?.0,
                None => cu_osworld::connect(url)?,
            };
            self.source = Some(Source::OsWorld);
            return Ok(backend);
        }
        let socket = self.socket_path();
        let (source, backend) = match (self.g.daemon, self.g.mock) {
            (DaemonMode::Force, _) => {
                let b = self.connect(&socket, Duration::from_secs(5))?;
                (Source::Daemon(socket), b)
            }
            (_, true) => {
                let mock = MockComputer::new();
                let b = mock.backend();
                self.mock = Some(mock);
                (Source::Mock, b)
            }
            (DaemonMode::Never, false) => (Source::System, self.system()?),
            (DaemonMode::Auto, false) => {
                // A stat is far cheaper than a failed connect; only try when the socket exists.
                match socket.exists().then(|| self.connect(&socket, Duration::from_millis(300))) {
                    Some(Ok(b)) => (Source::Daemon(socket), b),
                    _ => (Source::System, self.system()?),
                }
            }
        };
        self.source = Some(source);
        Ok(backend)
    }

    /// The in-process backend, with its input behind a [`SwitchInput`].
    fn system(&mut self) -> Result<Backend> {
        let mut backend = crate::system::backend()?;
        let switch = Arc::new(SwitchInput { default: backend.input.clone(), active: Mutex::new(None) });
        backend.input = switch.clone();
        self.switch = Some(switch);
        Ok(backend)
    }

    #[cfg(any(unix, windows))]
    fn connect(&mut self, socket: &std::path::Path, timeout: Duration) -> Result<Backend> {
        let client = Arc::new(daemon_client(socket, timeout, self.session)?);
        let backend = client.backend();
        self.daemon = Some(client);
        Ok(backend)
    }

    #[cfg(not(any(unix, windows)))]
    fn connect(&mut self, socket: &std::path::Path, timeout: Duration) -> Result<Backend> {
        connect_daemon(socket, timeout, self.session)
    }

    /// The daemon connection, when commands go through a daemon.
    #[cfg(any(unix, windows))]
    pub fn daemon_client(&self) -> Option<&Arc<cu_daemon::Client>> {
        self.daemon.as_ref()
    }

    /// Whether calls reach the base backend directly: no policy guard, dry run or recorder in
    /// between. Only then may a command use a daemon shortcut that bypasses the `Backend`.
    #[cfg_attr(not(any(unix, windows)), allow(dead_code))]
    pub fn unwrapped(&self) -> bool {
        self.guard.is_none() && self.recorder.is_none() && self.pending_record.is_none()
    }

    /// Deliver the input of the following actions to `target` in the background (the user's
    /// cursor does not move, the app is not activated), or with `None` go back to ordinary
    /// input. On the mock computer this is a no-op; a daemon cannot do it.
    pub fn set_background(&mut self, target: Option<&Background>) -> Result<()> {
        self.backend()?;
        let Some(target) = target else {
            if let Some(switch) = &self.switch {
                *switch.active.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            return Ok(());
        };
        match self.source {
            Some(Source::Mock) => Ok(()),
            Some(Source::Daemon(_)) => Err(Error::Unsupported(
                "background delivery (--window / --app) is not available through the daemon; \
                 add --no-daemon to drive the machine in-process"
                    .into(),
            )),
            _ => {
                let driver = match &self.background {
                    Some((t, d)) if t == target => d.clone(),
                    _ => {
                        let d = crate::system::background_input(target)?;
                        self.background = Some((target.clone(), d.clone()));
                        d
                    }
                };
                let switch =
                    self.switch.as_ref().ok_or_else(|| Error::other("no switchable input driver"))?;
                *switch.active.lock().unwrap_or_else(|e| e.into_inner()) = Some(driver);
                Ok(())
            }
        }
    }

    /// Mock events recorded since the last call, as debug strings (only with `--mock`).
    pub fn take_mock_events(&self) -> Option<Vec<String>> {
        let mock = self.mock.as_ref()?;
        Some(mock.take_events().iter().map(|e| format!("{e:?}")).collect())
    }
}

#[cfg(test)]
mod osworld_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn fake_guest() -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for (index, stream) in listener.incoming().take(3).enumerate() {
                let mut stream = stream.unwrap();
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") {
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let headers = String::from_utf8_lossy(&request);
                let length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase().strip_prefix("content-length: ").map(str::to_string)
                    })
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let mut body = vec![0; length];
                stream.read_exact(&mut body).unwrap();
                let output = if index == 2 { "[{\"ok\":true,\"result\":null}]" } else { "" };
                let returncode = if index == 0 { 1 } else { 0 };
                let response = serde_json::json!({
                    "status": "success",
                    "output": output,
                    "error": "",
                    "returncode": returncode
                })
                .to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response.len(), response
                )
                .unwrap();
            }
        });
        (format!("http://{addr}"), server)
    }

    #[test]
    fn osworld_target_connects_once_and_is_cached_for_the_session() {
        let (url, server) = fake_guest();
        let mut ctx = Ctx::new(Globals { osworld_url: Some(url), ..Globals::default() });
        let first = ctx.backend().unwrap();
        let second = ctx.backend().unwrap();
        assert_eq!(ctx.source(), Some(&Source::OsWorld));
        assert!(std::sync::Arc::ptr_eq(&first.input, &second.input));
        server.join().unwrap();
    }
}

#[cfg(any(unix, windows))]
fn default_socket() -> PathBuf {
    cu_daemon::default_socket_path()
}

#[cfg(not(any(unix, windows)))]
fn default_socket() -> PathBuf {
    PathBuf::from("cu-daemon.sock")
}

/// A raw daemon client.
#[cfg(any(unix, windows))]
pub fn daemon_client(
    socket: &std::path::Path,
    timeout: Duration,
    reconnect: bool,
) -> Result<cu_daemon::Client> {
    let mut options = cu_daemon::ClientOptions::unix(socket);
    options.name = format!("cu/{}", env!("CARGO_PKG_VERSION"));
    options.connect_timeout = timeout;
    options.reconnect = reconnect;
    cu_daemon::Client::with_options(options)
}

#[cfg(not(any(unix, windows)))]
pub fn connect_daemon(_socket: &std::path::Path, _timeout: Duration, _reconnect: bool) -> Result<Backend> {
    Err(Error::Unsupported("the daemon needs Unix sockets".into()))
}
