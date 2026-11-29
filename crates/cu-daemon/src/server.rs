//! The daemon: a small thread-per-connection server in front of a [`cu_core::Backend`].
//!
//! * One thread accepts (Unix socket, optionally loopback TCP) using `poll`.
//! * Each connection gets one thread that reads, executes and answers requests in order, so
//!   the cost of a call is two context switches and no cross-thread hand-off.
//! * One watcher thread serves all event subscriptions by polling the backend.
//!
//! Requests that change the machine take a daemon-wide input lock, which is what makes a
//! `batch` atomic with respect to every other client.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::net::{Shutdown, SocketAddr, TcpListener};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use cu_core::{Action, AppInfo, Backend, CaptureOptions, Error, Frame, Pid, Result};

use crate::codec::{cancel_id_hint, decode_client, encode, request_id_hint, Encoding};
use crate::framing::{begin_frame, finish_frame, FrameError, FrameReader, Limits};
use crate::net::{constant_time_eq, prepare_socket_dir, sibling, InstanceLock, Stream};
use crate::proto::{
    capability, code, BatchReport, Call, ClientMessage, Event, FrameData, FrameInfo, HelloOk, OcrSource,
    Reply, ServerMessage, Stats, StepResult, StepStatus, Subscribe, Topic, Transport, VersionInfo, WireError,
    MIN_PROTOCOL_VERSION, PROTOCOL_VERSION,
};
use crate::shm::{self, ShmRing};

/// Shared-memory frame ring settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShmConfig {
    /// Offer the `shm` capability on Unix-socket connections.
    pub enabled: bool,
    /// Number of frame slots. A frame stays readable until this many newer frames have been
    /// published.
    pub slots: usize,
    /// Largest frame a slot holds, in bytes; larger frames go inline. Address space only —
    /// memory is committed as frames touch it.
    pub slot_capacity: usize,
}

impl Default for ShmConfig {
    /// 4 slots of 64 MiB: room for a 5K display (5120x2880 BGRA is 59 MB).
    fn default() -> Self {
        ShmConfig { enabled: true, slots: 4, slot_capacity: 64 << 20 }
    }
}

/// Optional TCP listener, for clients that cannot reach the Unix socket (another VM, a
/// container). Every connection must present `token` in its hello.
#[derive(Clone, PartialEq, Eq)]
pub struct TcpConfig {
    /// Address to bind; port 0 picks a free port (see [`Server::tcp_addr`]).
    pub addr: SocketAddr,
    /// Shared secret, at least 16 bytes.
    pub token: String,
    /// Permit binding a non-loopback address. The protocol is not encrypted: only do this on
    /// a network you trust, such as a host-only VM bridge.
    pub allow_non_loopback: bool,
}

impl std::fmt::Debug for TcpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TcpConfig")
            .field("addr", &self.addr)
            .field("token", &"<redacted>")
            .field("allow_non_loopback", &self.allow_non_loopback)
            .finish()
    }
}

/// Daemon settings. `ServerConfig::default()` is a Unix-socket-only daemon at
/// [`default_socket_path`](crate::default_socket_path).
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Where to listen; `None` means [`default_socket_path`](crate::default_socket_path).
    pub socket_path: Option<PathBuf>,
    /// Also listen on TCP. Off by default.
    pub tcp: Option<TcpConfig>,
    /// Exit after this long with no client connected. `None` runs until told to stop.
    pub idle_timeout: Option<Duration>,
    pub shm: ShmConfig,
    /// Size limits for incoming messages, advertised in the handshake.
    pub limits: Limits,
    /// Connections beyond this are refused with `too_many_connections`.
    pub max_connections: usize,
    /// How many recently served frames stay addressable by `frame_id` for `recognize`.
    pub frame_cache: usize,
    /// Poll interval for subscriptions that do not name one.
    pub default_event_interval: Duration,
    /// Honour the `shutdown` method (Unix-socket clients only).
    pub allow_client_shutdown: bool,
    /// Let clients release the kill switch. Off by default: any client may engage it, but only
    /// the hosting process ([`ServerHandle::set_kill_switch`]) may clear it.
    pub allow_client_kill_release: bool,
    /// How long a new connection may take to send its hello.
    pub handshake_timeout: Duration,
    /// A client that does not drain its socket for this long is disconnected.
    pub write_timeout: Duration,
    /// How long shutdown waits for in-flight requests before closing connections under them.
    pub shutdown_grace: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            socket_path: None,
            tcp: None,
            idle_timeout: None,
            shm: ShmConfig::default(),
            limits: Limits::DEFAULT,
            max_connections: 64,
            frame_cache: 2,
            default_event_interval: Duration::from_millis(100),
            allow_client_shutdown: true,
            allow_client_kill_release: false,
            handshake_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
            shutdown_grace: Duration::from_secs(5),
        }
    }
}

impl ServerConfig {
    /// A default configuration listening at `path`.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        ServerConfig { socket_path: Some(path.into()), ..Default::default() }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_us() -> u64 {
    micros(SystemTime::now())
}

fn micros(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_micros().min(u128::from(u64::MAX)) as u64)
}

#[derive(Default)]
struct Counters {
    connections_total: AtomicU64,
    requests: AtomicU64,
    errors: AtomicU64,
    events_sent: AtomicU64,
    busy_us: AtomicU64,
    frames_shm: AtomicU64,
    frames_shm_reused: AtomicU64,
    frames_inline: AtomicU64,
}

/// One client connection. Writes from the connection's own thread (responses) and from other
/// threads (events) are serialized by `write`.
struct Conn {
    id: u64,
    stream: Stream,
    /// Guards the socket's write side; the buffer is scratch space for event encoding.
    write: Mutex<Vec<u8>>,
    /// Encoding of the client's hello, used for events.
    encoding: AtomicU8,
    shm: AtomicBool,
    events: AtomicBool,
    capabilities: OnceLock<Vec<String>>,
}

impl Conn {
    fn encoding(&self) -> Encoding {
        Encoding::from_u8(self.encoding.load(Ordering::Relaxed)).unwrap_or(Encoding::Json)
    }

    /// Write pre-framed bytes, then the blob.
    fn write(&self, framed: &[u8], blob: Option<&[u8]>) -> io::Result<()> {
        let _guard = lock(&self.write);
        let mut w = &self.stream;
        w.write_all(framed)?;
        if let Some(blob) = blob {
            w.write_all(blob)?;
        }
        Ok(())
    }

    /// Encode and write one message from any thread.
    fn send(&self, encoding: Encoding, msg: &ServerMessage, blob: Option<&[u8]>) -> io::Result<()> {
        let mut scratch = lock(&self.write);
        self.send_locked(&mut scratch, encoding, msg, blob)
    }

    /// [`send`](Self::send) for a caller that already holds the write lock.
    fn send_locked(
        &self,
        scratch: &mut Vec<u8>,
        encoding: Encoding,
        msg: &ServerMessage,
        blob: Option<&[u8]>,
    ) -> io::Result<()> {
        scratch.clear();
        let start = begin_frame(scratch);
        encode(encoding, msg, scratch);
        finish_frame(scratch, start, encoding, blob.map_or(0, <[u8]>::len));
        let mut w = &self.stream;
        w.write_all(scratch)?;
        if let Some(blob) = blob {
            w.write_all(blob)?;
        }
        Ok(())
    }

    fn kill(&self) {
        self.stream.shutdown(Shutdown::Both);
    }
}

const TOPIC_FRAMES: u8 = 1;
const TOPIC_FOCUS: u8 = 2;
const TOPIC_APPS: u8 = 4;
const TOPIC_KILL: u8 = 8;
const TOPICS_POLLED: u8 = TOPIC_FRAMES | TOPIC_FOCUS | TOPIC_APPS;

fn topic_bit(topic: Topic) -> u8 {
    match topic {
        Topic::Frames => TOPIC_FRAMES,
        Topic::Focus => TOPIC_FOCUS,
        Topic::Apps => TOPIC_APPS,
        Topic::KillSwitch => TOPIC_KILL,
    }
}

struct SubState {
    next_due: Instant,
    last_frame: Option<(u64, SystemTime)>,
    front: Option<Pid>,
    apps: Option<Vec<AppInfo>>,
}

struct Sub {
    id: u64,
    conn: Arc<Conn>,
    topics: u8,
    interval: Duration,
    capture: CaptureOptions,
    transport: Transport,
    seq: AtomicU64,
    active: AtomicBool,
    state: Mutex<SubState>,
}

struct Shared {
    backend: Backend,
    config: ServerConfig,
    socket_path: PathBuf,
    tcp_addr: Option<SocketAddr>,
    started: Instant,
    shutdown: AtomicBool,
    shutdown_reason: Mutex<String>,
    kill: AtomicBool,
    kill_reason: Mutex<Option<String>>,
    /// Serializes everything that changes the machine.
    input: Mutex<()>,
    counters: Counters,
    conns: Mutex<HashMap<u64, Arc<Conn>>>,
    next_session: AtomicU64,
    next_frame_id: AtomicU64,
    next_sub_id: AtomicU64,
    ring: OnceLock<Option<ShmRing>>,
    frames: Mutex<VecDeque<(u64, Frame)>>,
    subs: Mutex<Vec<Arc<Sub>>>,
    subs_changed: Condvar,
    wake: OwnedFd,
}

impl Shared {
    /// Nudge the accept loop out of `poll`.
    fn wake(&self) {
        // SAFETY: writing one byte from a live buffer to a pipe we own; the pipe is
        // non-blocking, and a full pipe already guarantees a wake-up.
        unsafe { libc::write(self.wake.as_raw_fd(), [1u8].as_ptr().cast(), 1) };
    }

    fn request_shutdown(&self, reason: &str) {
        if !self.shutdown.swap(true, Ordering::SeqCst) {
            *lock(&self.shutdown_reason) = reason.to_string();
        }
        self.wake();
        let _subs = lock(&self.subs);
        self.subs_changed.notify_all();
    }

    fn set_kill_switch(&self, engaged: bool, reason: Option<String>) {
        let reason = if engaged { reason } else { None };
        *lock(&self.kill_reason) = reason.clone();
        if self.kill.swap(engaged, Ordering::SeqCst) == engaged {
            return;
        }
        let listeners: Vec<Arc<Sub>> =
            lock(&self.subs).iter().filter(|s| s.topics & TOPIC_KILL != 0).cloned().collect();
        for sub in listeners {
            self.send_event(&sub, Event::KillSwitch { engaged, reason: reason.clone() }, None);
        }
    }

    fn blocked_by_kill_switch(&self) -> WireError {
        let reason = lock(&self.kill_reason).clone();
        WireError::from(&Error::Blocked(match reason {
            Some(r) => format!("kill switch engaged: {r}"),
            None => "kill switch engaged".to_string(),
        }))
    }

    fn send_event(&self, sub: &Sub, event: Event, blob: Option<&[u8]>) {
        // The activity check, the sequence number and the write happen under the connection's
        // write lock, which is also where `unsubscribe` clears `active`: so no event can reach
        // the wire after the unsubscribe answer, and sequence numbers go out in order even when
        // the watcher and a kill-switch notification race.
        let mut scratch = lock(&sub.conn.write);
        if !sub.active.load(Ordering::Acquire) {
            return;
        }
        let seq = sub.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let msg = ServerMessage::Event { subscription: sub.id, seq, event };
        match sub.conn.send_locked(&mut scratch, sub.conn.encoding(), &msg, blob) {
            Ok(()) => {
                self.counters.events_sent.fetch_add(1, Ordering::Relaxed);
            }
            // A client that stopped reading (write timeout) or went away: cut it loose so its
            // own thread cleans up.
            Err(_) => sub.conn.kill(),
        }
    }

    /// The frame ring, created on first use.
    fn ring(&self) -> Option<&ShmRing> {
        self.ring
            .get_or_init(|| {
                if !self.config.shm.enabled {
                    return None;
                }
                let ring = ShmRing::create(self.config.shm.slots, self.config.shm.slot_capacity).ok()?;
                // Remember the name so a later daemon can unlink it if this one is killed.
                let _ = std::fs::write(sibling(&self.socket_path, "shm"), ring.name());
                Some(ring)
            })
            .as_ref()
    }

    /// Describe `frame` for `conn` and arrange for its pixels to travel as `transport` asks.
    fn deliver(&self, frame: &Frame, transport: Transport, conn: &Conn) -> Delivery {
        let stride = u32::try_from(frame.stride)
            .map_err(|_| WireError::from(&Error::Other("frame stride exceeds u32".into())))?;
        let mut info = FrameInfo {
            frame_id: 0,
            width: frame.width,
            height: frame.height,
            stride,
            format: frame.format,
            bounds: frame.bounds,
            captured_at_us: micros(frame.captured_at),
            sequence: frame.sequence,
            data: FrameData::None,
        };
        let mut blob = None;
        let shm_ok = conn.shm.load(Ordering::Relaxed);
        if transport == Transport::Shm && !shm_ok {
            return Err(WireError::from(&Error::Unsupported(
                "shared memory was not negotiated on this connection".into(),
            )));
        }
        let published = if matches!(transport, Transport::Auto | Transport::Shm) && shm_ok {
            self.ring()
                .and_then(|ring| ring.publish(frame, self.next_frame_id.fetch_add(1, Ordering::Relaxed) + 1))
        } else {
            None
        };
        match (published, transport) {
            (Some(p), _) => {
                self.counters.frames_shm.fetch_add(1, Ordering::Relaxed);
                if p.reused {
                    self.counters.frames_shm_reused.fetch_add(1, Ordering::Relaxed);
                }
                info.frame_id = p.frame_id;
                info.data = FrameData::Shm(p.shm);
            }
            (None, Transport::Shm) => {
                return Err(WireError::from(&Error::Unsupported(format!(
                    "frame of {} bytes does not fit a shared-memory slot",
                    frame.data.len()
                ))))
            }
            (None, Transport::None) => {}
            (None, Transport::Auto | Transport::Inline) => {
                if frame.data.len() as u64 > u64::from(self.config.limits.max_blob) {
                    return Err(WireError::new(
                        code::TOO_LARGE,
                        format!("frame of {} bytes exceeds the blob limit", frame.data.len()),
                    ));
                }
                self.counters.frames_inline.fetch_add(1, Ordering::Relaxed);
                info.data = FrameData::Inline { len: frame.data.len() as u64 };
                blob = Some(frame.data.clone());
            }
        }
        if info.frame_id == 0 {
            info.frame_id = self.next_frame_id.fetch_add(1, Ordering::Relaxed) + 1;
        }
        if self.config.frame_cache > 0 {
            let mut cache = lock(&self.frames);
            if !cache.iter().any(|(id, _)| *id == info.frame_id) {
                if cache.len() >= self.config.frame_cache {
                    cache.pop_front();
                }
                cache.push_back((info.frame_id, frame.clone()));
            }
        }
        Ok((info, blob))
    }

    fn stats(&self) -> Stats {
        let c = &self.counters;
        Stats {
            uptime_ms: self.started.elapsed().as_millis() as u64,
            connections: lock(&self.conns).len() as u32,
            connections_total: c.connections_total.load(Ordering::Relaxed),
            requests: c.requests.load(Ordering::Relaxed),
            errors: c.errors.load(Ordering::Relaxed),
            events_sent: c.events_sent.load(Ordering::Relaxed),
            busy_us: c.busy_us.load(Ordering::Relaxed),
            frames_shm: c.frames_shm.load(Ordering::Relaxed),
            frames_shm_reused: c.frames_shm_reused.load(Ordering::Relaxed),
            frames_inline: c.frames_inline.load(Ordering::Relaxed),
            subscriptions: lock(&self.subs).len() as u32,
            kill_switch: self.kill.load(Ordering::Relaxed),
        }
    }

    fn drop_subscriptions(&self, conn_id: u64, only: Option<u64>) -> usize {
        let mut subs = lock(&self.subs);
        let before = subs.len();
        subs.retain(|s| {
            let gone = s.conn.id == conn_id && only.map_or(true, |id| s.id == id);
            if gone {
                // Under the write lock: an event being written right now finishes first, and
                // every later one sees the flag (see `send_event`).
                let _write = lock(&s.conn.write);
                s.active.store(false, Ordering::Release);
            }
            !gone
        });
        self.subs_changed.notify_all();
        before - subs.len()
    }
}

/// A cloneable handle for controlling a running daemon from its own process.
#[derive(Clone)]
pub struct ServerHandle {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for ServerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerHandle").field("socket", &self.shared.socket_path).finish()
    }
}

impl ServerHandle {
    /// Begin a graceful shutdown: stop accepting, let in-flight requests finish, tell
    /// subscribers, remove the socket. Returns immediately; [`Server::run`] returns when done.
    pub fn shutdown(&self) {
        self.shared.request_shutdown("stopped by host");
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shared.shutdown.load(Ordering::SeqCst)
    }

    /// Engage or release the kill switch. While engaged, every request that would change the
    /// machine fails with `blocked`, running batches stop at the next step, and `kill_switch`
    /// subscribers are notified. Wire this to a global hotkey.
    pub fn set_kill_switch(&self, engaged: bool, reason: Option<&str>) {
        self.shared.set_kill_switch(engaged, reason.map(str::to_owned));
    }

    pub fn kill_switch_engaged(&self) -> bool {
        self.shared.kill.load(Ordering::SeqCst)
    }

    pub fn stats(&self) -> Stats {
        self.shared.stats()
    }

    /// The Unix socket clients connect to.
    pub fn socket_path(&self) -> &Path {
        &self.shared.socket_path
    }

    /// The bound TCP address, if TCP is enabled.
    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.shared.tcp_addr
    }
}

/// A bound, not yet running daemon. Call [`run`](Server::run) (blocking) or
/// [`spawn`](Server::spawn).
pub struct Server {
    shared: Arc<Shared>,
    unix: UnixListener,
    tcp: Option<TcpListener>,
    wake_rx: OwnedFd,
    _lock: InstanceLock,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("socket", &self.shared.socket_path)
            .field("tcp", &self.shared.tcp_addr)
            .finish()
    }
}

fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` is a valid array of two descriptors for pipe to fill.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just created and are owned by nobody else.
    let (rx, tx) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [&rx, &tx] {
        // SAFETY: fcntl on descriptors we own.
        unsafe {
            let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    Ok((rx, tx))
}

/// A leftover ring name is only unlinked if it looks like one of ours.
fn is_ring_name(name: &str) -> bool {
    name.strip_prefix("/cu-")
        .is_some_and(|rest| rest.len() <= 27 && rest.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
}

impl Server {
    /// Take the instance lock, create the socket (mode 0600, replacing a stale one) and, if
    /// configured, the TCP listener. Fails if another daemon already serves the same path.
    pub fn bind(backend: Backend, config: ServerConfig) -> Result<Server> {
        let socket_path = config.socket_path.clone().unwrap_or_else(crate::net::default_socket_path);
        if let Some(tcp) = &config.tcp {
            if tcp.token.len() < 16 {
                return Err(Error::InvalidArgument("the TCP token must be at least 16 bytes".into()));
            }
            if !tcp.addr.ip().is_loopback() && !tcp.allow_non_loopback {
                return Err(Error::InvalidArgument(format!(
                    "refusing to listen on non-loopback address {} without allow_non_loopback",
                    tcp.addr
                )));
            }
        }
        prepare_socket_dir(&socket_path)?;
        let instance = InstanceLock::acquire(&socket_path).map_err(|e| {
            if e.kind() == io::ErrorKind::AddrInUse {
                Error::Other(e.to_string())
            } else {
                e.into()
            }
        })?;

        // We hold the lock, so anything left at these paths belongs to a dead daemon.
        let shm_note = sibling(&socket_path, "shm");
        if let Ok(name) = std::fs::read_to_string(&shm_note) {
            if is_ring_name(name.trim()) {
                shm::unlink(name.trim());
            }
            let _ = std::fs::remove_file(&shm_note);
        }
        match std::fs::remove_file(&socket_path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let unix = UnixListener::bind(&socket_path)?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
        unix.set_nonblocking(true)?;

        let tcp = match &config.tcp {
            Some(cfg) => {
                let listener = TcpListener::bind(cfg.addr)?;
                listener.set_nonblocking(true)?;
                Some(listener)
            }
            None => None,
        };
        let tcp_addr = tcp.as_ref().and_then(|l| l.local_addr().ok());
        let (wake_rx, wake_tx) = pipe()?;

        let shared = Arc::new(Shared {
            backend,
            config,
            socket_path,
            tcp_addr,
            started: Instant::now(),
            shutdown: AtomicBool::new(false),
            shutdown_reason: Mutex::new(String::new()),
            kill: AtomicBool::new(false),
            kill_reason: Mutex::new(None),
            input: Mutex::new(()),
            counters: Counters::default(),
            conns: Mutex::new(HashMap::new()),
            next_session: AtomicU64::new(0),
            next_frame_id: AtomicU64::new(0),
            next_sub_id: AtomicU64::new(0),
            ring: OnceLock::new(),
            frames: Mutex::new(VecDeque::new()),
            subs: Mutex::new(Vec::new()),
            subs_changed: Condvar::new(),
            wake: wake_tx,
        });
        Ok(Server { shared, unix, tcp, wake_rx, _lock: instance })
    }

    pub fn handle(&self) -> ServerHandle {
        ServerHandle { shared: self.shared.clone() }
    }

    /// The Unix socket clients connect to.
    pub fn socket_path(&self) -> &Path {
        &self.shared.socket_path
    }

    /// The bound TCP address, if TCP is enabled.
    pub fn tcp_addr(&self) -> Option<SocketAddr> {
        self.shared.tcp_addr
    }

    /// Run on a background thread.
    pub fn spawn(self) -> RunningServer {
        let handle = self.handle();
        let thread = thread::Builder::new()
            .name("cu-daemon-accept".into())
            .spawn(move || self.run())
            .expect("spawn accept thread");
        RunningServer { handle, thread: Some(thread) }
    }

    /// Serve until [`ServerHandle::shutdown`], a client's `shutdown` request or the idle
    /// timeout. Cleans up the socket and the shared-memory object before returning.
    pub fn run(self) -> Result<()> {
        let shared = self.shared.clone();
        let watcher = {
            let shared = shared.clone();
            thread::Builder::new().name("cu-daemon-watch".into()).spawn(move || watch(&shared))?
        };
        let mut threads: Vec<JoinHandle<()>> = Vec::new();
        let mut idle_since = Instant::now();

        let mut was_busy = false;

        while !shared.shutdown.load(Ordering::SeqCst) {
            // The idle clock runs only while nobody is connected, and restarts when the last
            // client leaves (its thread wakes this loop on the way out).
            let busy = !lock(&shared.conns).is_empty();
            if busy || was_busy {
                idle_since = Instant::now();
            }
            was_busy = busy;
            let timeout_ms = match shared.config.idle_timeout {
                Some(limit) if !busy => {
                    let left = limit.saturating_sub(idle_since.elapsed());
                    if left.is_zero() {
                        shared.request_shutdown("idle timeout");
                        break;
                    }
                    left.as_millis().clamp(1, 60_000) as libc::c_int
                }
                _ => -1,
            };
            let mut fds = [
                libc::pollfd { fd: self.wake_rx.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: self.unix.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd {
                    fd: self.tcp.as_ref().map_or(-1, |l| l.as_raw_fd()),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: `fds` is a valid array of `fds.len()` pollfd structs; a negative fd is
            // ignored by poll.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
            if ready < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                shared.request_shutdown("poll failed");
                self.finish(watcher, threads);
                return Err(e.into());
            }
            if fds[0].revents != 0 {
                let mut sink = [0u8; 64];
                // SAFETY: reading into a live buffer from a non-blocking pipe we own.
                while unsafe { libc::read(self.wake_rx.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len()) }
                    > 0
                {}
            }
            if fds[1].revents != 0 {
                while let Ok((stream, _)) = self.unix.accept() {
                    self.admit(Stream::Unix(stream), &mut threads);
                }
            }
            if fds[2].revents != 0 {
                if let Some(listener) = &self.tcp {
                    while let Ok((stream, _)) = listener.accept() {
                        self.admit(Stream::Tcp(stream), &mut threads);
                    }
                }
            }
            threads.retain(|t| !t.is_finished());
        }
        self.finish(watcher, threads);
        Ok(())
    }

    fn admit(&self, stream: Stream, threads: &mut Vec<JoinHandle<()>>) {
        let shared = &self.shared;
        let refuse = |stream: &Stream, code: &str, message: &str| {
            let mut out = Vec::new();
            let start = begin_frame(&mut out);
            encode(Encoding::Json, &ServerMessage::Fatal { error: WireError::new(code, message) }, &mut out);
            finish_frame(&mut out, start, Encoding::Json, 0);
            let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
            let _ = (&mut &*stream).write_all(&out);
        };
        if stream.tune().is_err() {
            return;
        }
        if stream.is_unix() {
            // SAFETY: geteuid has no preconditions and cannot fail.
            let me = unsafe { libc::geteuid() };
            if stream.peer_uid().ok() != Some(me) {
                refuse(&stream, code::UNAUTHORIZED, "only the daemon's own user may connect");
                return;
            }
        }
        if lock(&shared.conns).len() >= shared.config.max_connections {
            refuse(&stream, code::BUSY, "connection limit reached");
            return;
        }
        let _ = stream.set_write_timeout(Some(shared.config.write_timeout));
        let conn = Arc::new(Conn {
            id: shared.next_session.fetch_add(1, Ordering::Relaxed) + 1,
            stream,
            write: Mutex::new(Vec::new()),
            encoding: AtomicU8::new(Encoding::Json as u8),
            shm: AtomicBool::new(false),
            events: AtomicBool::new(false),
            capabilities: OnceLock::new(),
        });
        lock(&shared.conns).insert(conn.id, conn.clone());
        shared.counters.connections_total.fetch_add(1, Ordering::Relaxed);
        let session_shared = shared.clone();
        let session_conn = conn.clone();
        let spawned = thread::Builder::new()
            .name(format!("cu-daemon-conn-{}", conn.id))
            .spawn(move || Session::new(session_shared, session_conn).run());
        match spawned {
            Ok(handle) => threads.push(handle),
            Err(_) => {
                lock(&shared.conns).remove(&conn.id);
                refuse(&conn.stream, code::BUSY, "cannot start a connection thread");
            }
        }
    }

    fn finish(&self, watcher: JoinHandle<()>, threads: Vec<JoinHandle<()>>) {
        let shared = &self.shared;
        let reason = lock(&shared.shutdown_reason).clone();
        let conns: Vec<Arc<Conn>> = lock(&shared.conns).values().cloned().collect();
        for conn in &conns {
            if conn.events.load(Ordering::Relaxed) {
                let bye = ServerMessage::Event {
                    subscription: 0,
                    seq: 0,
                    event: Event::Shutdown { reason: reason.clone() },
                };
                let _ = conn.send(conn.encoding(), &bye, None);
            }
            // Wake the reader with EOF; a request already running still gets to answer.
            conn.stream.shutdown(Shutdown::Read);
        }
        let deadline = Instant::now() + shared.config.shutdown_grace;
        while threads.iter().any(|t| !t.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        for conn in &conns {
            conn.kill();
        }
        for t in threads {
            if t.is_finished() {
                let _ = t.join();
            }
        }
        let _ = watcher.join();
        let _ = std::fs::remove_file(&shared.socket_path);
        let _ = std::fs::remove_file(sibling(&shared.socket_path, "shm"));
        if let Some(Some(ring)) = shared.ring.get() {
            // Unlink now rather than whenever the last handle drops.
            shm::unlink(ring.name());
        }
    }
}

/// A daemon running on a background thread; stops it when dropped.
#[derive(Debug)]
pub struct RunningServer {
    handle: ServerHandle,
    thread: Option<JoinHandle<Result<()>>>,
}

impl RunningServer {
    pub fn handle(&self) -> &ServerHandle {
        &self.handle
    }

    /// Shut down gracefully and wait for the daemon to finish.
    pub fn stop(mut self) -> Result<()> {
        self.handle.shutdown();
        self.join_inner()
    }

    /// Wait for the daemon to stop on its own (idle timeout, client `shutdown`).
    pub fn join(mut self) -> Result<()> {
        self.join_inner()
    }

    fn join_inner(&mut self) -> Result<()> {
        match self.thread.take() {
            Some(t) => t.join().unwrap_or_else(|_| Err(Error::other("daemon thread panicked"))),
            None => Ok(()),
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.shutdown();
        let _ = self.join_inner();
    }
}

/// The watcher: serves `frames`, `focus` and `apps` subscriptions by polling the backend.
fn watch(shared: &Shared) {
    let mut subs = lock(&shared.subs);
    loop {
        if shared.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let polled: Vec<Arc<Sub>> = subs.iter().filter(|s| s.topics & TOPICS_POLLED != 0).cloned().collect();
        let Some(tick) = polled.iter().map(|s| s.interval).min() else {
            subs = shared.subs_changed.wait(subs).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        drop(subs);
        let started = Instant::now();
        for sub in &polled {
            poll_subscription(shared, sub, started);
        }
        subs = lock(&shared.subs);
        if shared.shutdown.load(Ordering::SeqCst) {
            return;
        }
        let wait = tick.saturating_sub(started.elapsed()).max(Duration::from_micros(200));
        subs = shared.subs_changed.wait_timeout(subs, wait).unwrap_or_else(|e| e.into_inner()).0;
    }
}

fn poll_subscription(shared: &Shared, sub: &Sub, now: Instant) {
    let mut state = lock(&sub.state);
    if now < state.next_due || !sub.active.load(Ordering::Acquire) {
        return;
    }
    state.next_due = now + sub.interval;
    let backend = &shared.backend;

    if sub.topics & TOPIC_FRAMES != 0 {
        if let Ok(frame) = backend.screen.capture(&sub.capture) {
            let key = (frame.sequence, frame.captured_at);
            if state.last_frame != Some(key) {
                state.last_frame = Some(key);
                let shm_ok = sub.conn.shm.load(Ordering::Relaxed);
                let transport = match sub.transport {
                    Transport::Auto if shm_ok => Transport::Shm,
                    Transport::Auto => Transport::None,
                    other => other,
                };
                // A frame too big for a slot degrades to metadata rather than going missing.
                let delivered = shared
                    .deliver(&frame, transport, &sub.conn)
                    .or_else(|_| shared.deliver(&frame, Transport::None, &sub.conn));
                if let Ok((info, blob)) = delivered {
                    shared.send_event(sub, Event::Frame(info), blob.as_deref());
                }
            }
        }
    }
    if sub.topics & TOPIC_FOCUS != 0 {
        if let Ok(app) = backend.apps.frontmost_app() {
            if state.front != Some(app.pid) {
                state.front = Some(app.pid);
                shared.send_event(sub, Event::FocusChanged { app }, None);
            }
        }
    }
    if sub.topics & TOPIC_APPS != 0 {
        if let Ok(apps) = backend.apps.running_apps() {
            if let Some(before) = &state.apps {
                for app in apps.iter().filter(|a| !before.iter().any(|b| b.pid == a.pid)) {
                    shared.send_event(sub, Event::AppLaunched { app: app.clone() }, None);
                }
                for app in before.iter().filter(|b| !apps.iter().any(|a| a.pid == b.pid)) {
                    shared.send_event(sub, Event::AppTerminated { app: app.clone() }, None);
                }
            }
            state.apps = Some(apps);
        }
    }
}

/// Frame metadata plus the blob to send with it, if the pixels travel inline.
type Delivery = std::result::Result<(FrameInfo, Option<Arc<[u8]>>), WireError>;

type Outcome = std::result::Result<(Reply, Option<Arc<[u8]>>), WireError>;

/// Why a long-running request stopped early.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Abort {
    Cancelled,
    KillSwitch,
    ShuttingDown,
}

impl Abort {
    fn name(self) -> &'static str {
        match self {
            Abort::Cancelled => "cancelled",
            Abort::KillSwitch => "kill_switch",
            Abort::ShuttingDown => "shutting_down",
        }
    }
}

/// Per-connection state, owned by the connection's thread.
struct Session {
    shared: Arc<Shared>,
    conn: Arc<Conn>,
    reader: FrameReader,
    limits: Limits,
    /// Ids named by `cancel` messages seen ahead of their turn.
    cancelled: Vec<u64>,
    /// Responses not yet written.
    out: Vec<u8>,
    protocol: u32,
    /// Subscriptions created by the request being handled, switched on once its answer is out.
    activate: Vec<Arc<Sub>>,
}

/// Flush pipelined responses once this many bytes are pending.
const FLUSH_THRESHOLD: usize = 64 * 1024;

impl Session {
    fn new(shared: Arc<Shared>, conn: Arc<Conn>) -> Session {
        let limits = shared.config.limits;
        Session {
            shared,
            conn,
            reader: FrameReader::new(),
            limits,
            cancelled: Vec::new(),
            out: Vec::with_capacity(4096),
            protocol: PROTOCOL_VERSION,
            activate: Vec::new(),
        }
    }

    fn run(mut self) {
        if self.handshake() {
            self.serve();
        }
        let _ = self.flush();
        let shared = &self.shared;
        shared.drop_subscriptions(self.conn.id, None);
        lock(&shared.conns).remove(&self.conn.id);
        self.conn.kill();
        shared.wake();
    }

    fn fatal(&mut self, encoding: Encoding, code: &str, message: impl Into<String>) {
        let _ = self.flush();
        let msg = ServerMessage::Fatal { error: WireError::new(code, message) };
        let _ = self.conn.send(encoding, &msg, None);
    }

    fn handshake(&mut self) -> bool {
        let shared = self.shared.clone();
        let conn = self.conn.clone();
        let _ = conn.stream.set_read_timeout(Some(shared.config.handshake_timeout));
        let (encoding, message) = match self.reader.read_frame(&mut &conn.stream, &Limits::HANDSHAKE) {
            Ok(Some(frame)) => (frame.encoding, decode_client(frame.encoding, frame.payload)),
            Ok(None) | Err(FrameError::Io(_)) => return false,
            Err(FrameError::Protocol(m)) => {
                self.fatal(Encoding::Json, code::PROTOCOL, m);
                return false;
            }
        };
        let hello = match message {
            Ok(ClientMessage::Hello(hello)) => hello,
            Ok(_) => {
                self.fatal(encoding, code::PROTOCOL, "the first message must be hello");
                return false;
            }
            Err(e) => {
                self.fatal(encoding, code::PROTOCOL, format!("malformed hello: {e}"));
                return false;
            }
        };
        if let (false, Some(tcp)) = (conn.stream.is_unix(), &shared.config.tcp) {
            let given = hello.token.as_deref().unwrap_or("");
            if !constant_time_eq(given.as_bytes(), tcp.token.as_bytes()) {
                self.fatal(encoding, code::UNAUTHORIZED, "missing or wrong token");
                return false;
            }
        }
        let protocol = hello.protocol_max.min(PROTOCOL_VERSION);
        if protocol < hello.protocol_min || protocol < MIN_PROTOCOL_VERSION {
            self.fatal(
                encoding,
                code::UNSUPPORTED_VERSION,
                format!(
                    "client speaks protocol {}..={}, server speaks {MIN_PROTOCOL_VERSION}..={PROTOCOL_VERSION}",
                    hello.protocol_min, hello.protocol_max
                ),
            );
            return false;
        }
        self.protocol = protocol;

        let offered = |cap: &str| match cap {
            capability::SHM => conn.stream.is_unix() && shared.config.shm.enabled,
            capability::OCR => shared.backend.ocr.is_some(),
            capability::EVENTS | capability::BATCH | capability::CANCEL | capability::KILL_SWITCH => true,
            _ => false,
        };
        let mut granted: Vec<String> = Vec::new();
        for cap in &hello.capabilities {
            if offered(cap) && !granted.contains(cap) {
                granted.push(cap.clone());
            }
        }
        conn.encoding.store(encoding as u8, Ordering::Relaxed);
        conn.shm.store(granted.iter().any(|c| c == capability::SHM), Ordering::Relaxed);
        conn.events.store(granted.iter().any(|c| c == capability::EVENTS), Ordering::Relaxed);
        let _ = conn.capabilities.set(granted.clone());

        let ok = ServerMessage::HelloOk(HelloOk {
            protocol,
            server: format!("cu-daemon/{}", env!("CARGO_PKG_VERSION")),
            capabilities: granted,
            session: conn.id,
            pid: std::process::id(),
            max_payload_len: self.limits.max_payload,
            max_blob_len: self.limits.max_blob,
        });
        let _ = conn.stream.set_read_timeout(None);
        conn.send(encoding, &ok, None).is_ok()
    }

    fn serve(&mut self) {
        let conn = self.conn.clone();
        loop {
            if self.shared.shutdown.load(Ordering::SeqCst) {
                return;
            }
            // Responses to a pipeline are held back while more of it is already buffered, and
            // go out in one write just before this thread would block.
            if !self.reader.has_buffered_frame(&self.limits) && self.flush().is_err() {
                return;
            }
            let (encoding, message, blob, hint) =
                match self.reader.read_frame(&mut &conn.stream, &self.limits) {
                    Ok(Some(frame)) => {
                        let message = decode_client(frame.encoding, frame.payload);
                        let hint = match &message {
                            Err(_) => request_id_hint(frame.encoding, frame.payload),
                            Ok(_) => None,
                        };
                        (frame.encoding, message, frame.blob, hint)
                    }
                    Ok(None) | Err(FrameError::Io(_)) => return,
                    Err(FrameError::Protocol(m)) => {
                        self.fatal(conn.encoding(), code::PROTOCOL, m);
                        return;
                    }
                };
            match message {
                Ok(ClientMessage::Request { id, call }) => {
                    if !self.handle(encoding, id, call, blob) {
                        return;
                    }
                }
                Ok(ClientMessage::Cancel { id }) => {
                    // In order, a cancel always follows its request, which has answered by
                    // now; all that is left is to forget the id.
                    self.cancelled.retain(|c| *c != id);
                }
                Ok(ClientMessage::Hello(_)) => {
                    self.fatal(encoding, code::PROTOCOL, "hello may only be sent once");
                    return;
                }
                Err(e) => match hint {
                    // The frame was intact, so the stream is still in sync: answer and go on.
                    Some(id) => {
                        self.shared.counters.requests.fetch_add(1, Ordering::Relaxed);
                        self.shared.counters.errors.fetch_add(1, Ordering::Relaxed);
                        let error = WireError::new(code::INVALID_REQUEST, e.to_string());
                        if !self.respond(encoding, &ServerMessage::Error { id, error }, None) {
                            return;
                        }
                    }
                    None => {
                        self.fatal(encoding, code::PROTOCOL, format!("malformed message: {e}"));
                        return;
                    }
                },
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.out.is_empty() {
            return Ok(());
        }
        let result = self.conn.write(&self.out, None);
        self.out.clear();
        result
    }

    /// Queue a response. The serve loop writes the queue out when no further request is
    /// already buffered, so a whole pipeline is answered with a single write.
    fn respond(&mut self, encoding: Encoding, msg: &ServerMessage, blob: Option<&[u8]>) -> bool {
        let start = begin_frame(&mut self.out);
        encode(encoding, msg, &mut self.out);
        finish_frame(&mut self.out, start, encoding, blob.map_or(0, <[u8]>::len));
        if blob.is_some() {
            let result = self.conn.write(&self.out, blob);
            self.out.clear();
            return result.is_ok();
        }
        self.out.len() < FLUSH_THRESHOLD || self.flush().is_ok()
    }

    /// Look for `cancel` messages queued behind the request being served.
    fn poll_cancels(&mut self, receive: bool) {
        let cancelled = &mut self.cancelled;
        let fd = if receive { Some(self.conn.stream.fd()) } else { None };
        self.reader.scan(fd, &self.limits, |encoding, payload| {
            if let Some(id) = cancel_id_hint(encoding, payload) {
                cancelled.push(id);
            }
        });
    }

    /// Whether request `id` should stop now.
    fn aborted(&mut self, id: u64) -> Option<Abort> {
        if self.shared.shutdown.load(Ordering::SeqCst) {
            return Some(Abort::ShuttingDown);
        }
        if self.shared.kill.load(Ordering::SeqCst) {
            return Some(Abort::KillSwitch);
        }
        self.poll_cancels(true);
        self.cancelled.contains(&id).then_some(Abort::Cancelled)
    }

    fn abort_error(&self, id: u64, why: Abort) -> WireError {
        match why {
            Abort::Cancelled => WireError::new(code::CANCELLED, format!("request {id} was cancelled")),
            Abort::KillSwitch => self.shared.blocked_by_kill_switch(),
            Abort::ShuttingDown => WireError::new(code::SHUTTING_DOWN, "the daemon is shutting down"),
        }
    }

    fn handle(&mut self, encoding: Encoding, id: u64, call: Call, blob: Option<Arc<[u8]>>) -> bool {
        let started = Instant::now();
        // A cancel may already be sitting in the buffer right behind this request.
        self.poll_cancels(false);
        let slow = matches!(call, Call::Batch { .. } | Call::Perform { .. } | Call::Drag { .. });
        if slow && self.flush().is_err() {
            return false;
        }
        let shutdown_after = matches!(call, Call::Shutdown);
        let outcome = if self.cancelled.contains(&id) {
            Err(self.abort_error(id, Abort::Cancelled))
        } else {
            self.dispatch(id, call, blob)
        };
        let counters = &self.shared.counters;
        counters.requests.fetch_add(1, Ordering::Relaxed);
        counters.busy_us.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        let ok = outcome.is_ok();
        let mut alive = match outcome {
            Ok((reply, blob)) => {
                self.respond(encoding, &ServerMessage::Response { id, reply }, blob.as_deref())
            }
            Err(error) => {
                counters.errors.fetch_add(1, Ordering::Relaxed);
                self.respond(encoding, &ServerMessage::Error { id, error }, None)
            }
        };
        if shutdown_after && ok {
            let _ = self.flush();
            self.shared.request_shutdown("requested by a client");
        }
        if !self.activate.is_empty() {
            alive = alive && self.flush().is_ok();
            for sub in self.activate.drain(..) {
                sub.active.store(alive, Ordering::Release);
            }
            let _subs = lock(&self.shared.subs);
            self.shared.subs_changed.notify_all();
        }
        alive
    }

    /// Sleep for `ms`, waking every few milliseconds to see whether to stop.
    fn wait(&mut self, id: u64, ms: u32) -> std::result::Result<(), Abort> {
        let deadline = Instant::now() + Duration::from_millis(u64::from(ms));
        loop {
            if let Some(why) = self.aborted(id) {
                return Err(why);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            thread::sleep(left.min(Duration::from_millis(5)));
        }
    }

    fn batch(&mut self, id: u64, actions: &[Action], stop_on_error: bool) -> BatchReport {
        let mut steps = Vec::with_capacity(actions.len());
        let mut completed = 0u32;
        let mut aborted: Option<&'static str> = None;
        for action in actions {
            if aborted.is_none() {
                aborted = self.aborted(id).map(Abort::name);
            }
            if aborted.is_some() {
                steps.push(StepResult { status: StepStatus::Skipped, error: None, elapsed_us: 0 });
                continue;
            }
            let started = Instant::now();
            let result = match action {
                Action::Wait { ms } => self.wait(id, *ms).map_err(|why| {
                    aborted = Some(why.name());
                    self.abort_error(id, why)
                }),
                other => self.shared.backend.perform(other).map_err(WireError::from),
            };
            let elapsed_us = started.elapsed().as_micros() as u64;
            match result {
                Ok(()) => {
                    completed += 1;
                    steps.push(StepResult { status: StepStatus::Ok, error: None, elapsed_us });
                }
                Err(error) => {
                    steps.push(StepResult { status: StepStatus::Error, error: Some(error), elapsed_us });
                    if stop_on_error && aborted.is_none() {
                        aborted = Some("error");
                    }
                }
            }
        }
        BatchReport { steps, completed, aborted: aborted.map(str::to_owned) }
    }

    fn subscribe(&mut self, request: Subscribe) -> std::result::Result<Reply, WireError> {
        let shared = &self.shared;
        let topics = request.topics.iter().fold(0u8, |bits, t| bits | topic_bit(*t));
        if topics == 0 {
            return Err(Error::InvalidArgument("subscribe needs at least one topic".into()).into());
        }
        if topics & TOPIC_FRAMES != 0 {
            if request.transport == Transport::Shm && !self.conn.shm.load(Ordering::Relaxed) {
                return Err(
                    Error::Unsupported("shared memory was not negotiated on this connection".into()).into()
                );
            }
            // Fail now, loudly, rather than deliver silence forever.
            shared.backend.screen.capture(&request.capture)?;
        }
        let interval = match request.interval_ms {
            0 => shared.config.default_event_interval,
            ms => Duration::from_millis(u64::from(ms)),
        };
        let sub = Arc::new(Sub {
            id: shared.next_sub_id.fetch_add(1, Ordering::Relaxed) + 1,
            conn: self.conn.clone(),
            topics,
            interval: interval.max(Duration::from_millis(1)),
            capture: request.capture,
            transport: request.transport,
            seq: AtomicU64::new(0),
            // Activated by `handle` once the `subscribed` answer has been written, so that no
            // event can overtake the answer that tells the client its subscription id.
            active: AtomicBool::new(false),
            state: Mutex::new(SubState {
                next_due: Instant::now(),
                last_frame: None,
                front: None,
                // The baseline is taken now, before the answer, so "launched" and "terminated"
                // mean "since the subscribe answer" rather than "since the watcher first got
                // round to this subscription".
                apps: if topics & TOPIC_APPS != 0 { shared.backend.apps.running_apps().ok() } else { None },
            }),
        });
        let id = sub.id;
        lock(&shared.subs).push(sub.clone());
        self.activate.push(sub);
        Ok(Reply::Subscribed { subscription: id })
    }

    fn recognize(
        &mut self,
        source: OcrSource,
        blob: Option<Arc<[u8]>>,
    ) -> std::result::Result<Reply, WireError> {
        let shared = &self.shared;
        let frame = match source {
            OcrSource::Capture(options) => shared.backend.screen.capture(&options)?,
            OcrSource::FrameId(id) => lock(&shared.frames)
                .iter()
                .find(|(cached, _)| *cached == id)
                .map(|(_, frame)| frame.clone())
                .ok_or_else(|| {
                    WireError::new(code::FRAME_EXPIRED, format!("frame {id} is no longer cached"))
                })?,
            OcrSource::Inline(info) => {
                let data = blob.ok_or_else(|| {
                    WireError::from(&Error::InvalidArgument("inline frame without a blob".into()))
                })?;
                frame_from_parts(&info, data)?
            }
        };
        Ok(Reply::Text(shared.backend.recognize_text(&frame)?))
    }

    fn dispatch(&mut self, id: u64, call: Call, blob: Option<Arc<[u8]>>) -> Outcome {
        let shared = self.shared.clone();
        let backend = &shared.backend;
        let _input = if call.is_mutating() {
            if shared.kill.load(Ordering::SeqCst) {
                return Err(shared.blocked_by_kill_switch());
            }
            Some(lock(&shared.input))
        } else {
            None
        };
        let done = |r: Result<()>| r.map(|()| Reply::Unit);
        let reply = match call {
            Call::Ping => Reply::Pong { time_us: now_us() },
            Call::Version => Reply::Version(VersionInfo {
                server: "cu-daemon".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                protocol: self.protocol,
                capabilities: self.conn.capabilities.get().cloned().unwrap_or_default(),
                methods: Call::METHODS.iter().map(|m| m.to_string()).collect(),
                pid: std::process::id(),
            }),
            Call::Stats => Reply::Stats(shared.stats()),
            Call::Subscribe(request) => self.subscribe(request)?,
            Call::Unsubscribe { subscription } => {
                if shared.drop_subscriptions(self.conn.id, Some(subscription)) == 0 {
                    return Err(Error::NotFound(format!("subscription {subscription}")).into());
                }
                Reply::Unit
            }
            Call::SetKillSwitch { engaged, reason } => {
                if !engaged && !shared.config.allow_client_kill_release {
                    return Err(
                        Error::Blocked("only the daemon's host may release the kill switch".into()).into()
                    );
                }
                shared.set_kill_switch(engaged, reason);
                Reply::Unit
            }
            Call::Shutdown => {
                if !shared.config.allow_client_shutdown || !self.conn.stream.is_unix() {
                    return Err(Error::Blocked("this daemon does not accept shutdown requests".into()).into());
                }
                Reply::Unit
            }

            Call::Displays => Reply::Displays(backend.screen.displays()?),
            Call::Capture { options, transport } => {
                let frame = backend.screen.capture(&options)?;
                let (info, blob) = shared.deliver(&frame, transport, &self.conn)?;
                return Ok((Reply::Frame(info), blob));
            }

            Call::CursorPosition => Reply::Point(backend.input.cursor_position()?),
            Call::MouseMove { to } => done(backend.input.mouse_move(to))?,
            Call::MouseDown { at, button, click_count, modifiers } => {
                done(backend.input.mouse_down(at, button, click_count, modifiers))?
            }
            Call::MouseUp { at, button, click_count, modifiers } => {
                done(backend.input.mouse_up(at, button, click_count, modifiers))?
            }
            Call::MouseDragTo { to, button } => done(backend.input.mouse_drag_to(to, button))?,
            Call::Scroll { at, dx, dy } => done(backend.input.scroll(at, dx, dy))?,
            Call::KeyDown { key, modifiers } => done(backend.input.key_down(key, modifiers))?,
            Call::KeyUp { key, modifiers } => done(backend.input.key_up(key, modifiers))?,
            Call::TypeText { text } => done(backend.input.type_text(&text))?,
            Call::Click { at, button, count, modifiers } => {
                done(backend.input.click(at, button, count, modifiers))?
            }
            Call::KeyChord { chord } => done(backend.input.key_chord(chord))?,
            Call::Drag { path, button, duration_ms } => {
                done(backend.input.drag(&path, button, Duration::from_millis(u64::from(duration_ms))))?
            }
            Call::Perform { action: Action::Wait { ms } } => {
                self.wait(id, ms).map_err(|why| self.abort_error(id, why))?;
                Reply::Unit
            }
            Call::Perform { action } => done(backend.perform(&action))?,
            Call::Batch { actions, stop_on_error } => Reply::Batch(self.batch(id, &actions, stop_on_error)),

            Call::IsTrusted => Reply::Bool(backend.accessibility.is_trusted()),
            Call::Tree { options } => Reply::Tree(backend.accessibility.tree(&options)?),
            Call::ElementAt { point } => Reply::Element(backend.accessibility.element_at(point)?),
            Call::FocusedElement => Reply::Element(backend.accessibility.focused_element()?),
            Call::Element { id } => Reply::Element(backend.accessibility.element(&id)?),
            Call::PerformAction { id, action } => done(backend.accessibility.perform_action(&id, &action))?,
            Call::SetValue { id, value } => done(backend.accessibility.set_value(&id, &value))?,
            Call::Focus { id } => done(backend.accessibility.focus(&id))?,

            Call::RunningApps => Reply::Apps(backend.apps.running_apps()?),
            Call::FrontmostApp => Reply::App(backend.apps.frontmost_app()?),
            Call::Windows => Reply::Windows(backend.apps.windows()?),
            Call::Launch { app } => Reply::Pid(backend.apps.launch(&app)?),
            Call::Activate { pid } => done(backend.apps.activate(pid))?,
            Call::Quit { pid } => done(backend.apps.quit(pid))?,
            Call::FocusWindow { id } => done(backend.apps.focus_window(id))?,
            Call::Open { target } => done(backend.apps.open(&target))?,

            Call::Recognize { source } => self.recognize(source, blob)?,
        };
        Ok((reply, None))
    }
}

/// Assemble a [`Frame`] from untrusted metadata and pixel bytes, checking that they agree.
pub(crate) fn frame_from_parts(info: &FrameInfo, data: Arc<[u8]>) -> Result<Frame> {
    let row = (info.width as usize)
        .checked_mul(info.format.bytes_per_pixel())
        .ok_or_else(|| Error::InvalidArgument("frame width overflows".into()))?;
    let stride = info.stride as usize;
    let needed = match info.height as usize {
        0 => Some(0),
        h => stride.checked_mul(h - 1).and_then(|n| n.checked_add(row)),
    };
    if stride < row || !needed.is_some_and(|n| data.len() >= n) {
        return Err(Error::InvalidArgument(format!(
            "{} bytes cannot hold a {}x{} frame with stride {}",
            data.len(),
            info.width,
            info.height,
            info.stride
        )));
    }
    Ok(Frame {
        width: info.width,
        height: info.height,
        stride,
        format: info.format,
        bounds: info.bounds,
        data,
        captured_at: SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_micros(info.captured_at_us))
            .unwrap_or(SystemTime::UNIX_EPOCH),
        sequence: info.sequence,
    })
}
