//! Per-process (or per-session) state: the lazily built backend and what wraps it.

use std::path::PathBuf;
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{Backend, Error, Result};
use cu_observe::Observation;
use cu_record::{RecordOptions, Recorder, RecordingBackend, Sink};
use cu_safety::{GuardedBackend, Policy};

use crate::args::{DaemonMode, Globals};

/// Where actions end up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Mock,
    Daemon(PathBuf),
    System,
}

impl Source {
    pub fn name(&self) -> &'static str {
        match self {
            Source::Mock => "mock",
            Source::Daemon(_) => "daemon",
            Source::System => "system",
        }
    }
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
                Some(path) => Policy::load(path)?,
                None => Policy::permissive(),
            };
            let guard = GuardedBackend::builder(backend, policy).dry_run(self.g.dry_run).build()?;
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
        let socket = self.socket_path();
        let (source, backend) = match (self.g.daemon, self.g.mock) {
            (DaemonMode::Force, _) => {
                let b = connect_daemon(&socket, Duration::from_secs(5), self.session)?;
                (Source::Daemon(socket), b)
            }
            (_, true) => {
                let mock = MockComputer::new();
                let b = mock.backend();
                self.mock = Some(mock);
                (Source::Mock, b)
            }
            (DaemonMode::Never, false) => (Source::System, computer_use::system_backend()?),
            (DaemonMode::Auto, false) => {
                // A stat is far cheaper than a failed connect; only try when the socket exists.
                match socket
                    .exists()
                    .then(|| connect_daemon(&socket, Duration::from_millis(300), self.session))
                {
                    Some(Ok(b)) => (Source::Daemon(socket), b),
                    _ => (Source::System, computer_use::system_backend()?),
                }
            }
        };
        self.source = Some(source);
        Ok(backend)
    }

    /// Mock events recorded since the last call, as debug strings (only with `--mock`).
    pub fn take_mock_events(&self) -> Option<Vec<String>> {
        let mock = self.mock.as_ref()?;
        Some(mock.take_events().iter().map(|e| format!("{e:?}")).collect())
    }
}

#[cfg(unix)]
fn default_socket() -> PathBuf {
    cu_daemon::default_socket_path()
}

#[cfg(not(unix))]
fn default_socket() -> PathBuf {
    PathBuf::from("cu-daemon.sock")
}

/// Connect to a daemon and return its backend.
#[cfg(unix)]
pub fn connect_daemon(socket: &std::path::Path, timeout: Duration, reconnect: bool) -> Result<Backend> {
    Ok(daemon_client(socket, timeout, reconnect)?.into_backend())
}

/// A raw daemon client.
#[cfg(unix)]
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

#[cfg(not(unix))]
pub fn connect_daemon(_socket: &std::path::Path, _timeout: Duration, _reconnect: bool) -> Result<Backend> {
    Err(Error::Unsupported("the daemon needs Unix sockets".into()))
}
