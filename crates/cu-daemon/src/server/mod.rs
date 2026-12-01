//! The daemon: a small thread-per-connection server in front of a [`cu_core::Backend`].
//!
//! * One thread accepts (Unix socket, optionally loopback TCP) using `poll` (`WSAPoll` on
//!   Windows, where the local socket is `AF_UNIX`).
//! * Each connection gets one thread that reads, executes and answers requests in order, so
//!   the cost of a call is two context switches and no cross-thread hand-off. The same thread
//!   writes the connection's events, which other threads queue for it (see `conn`).
//! * One watcher thread serves event subscriptions by polling the backend, and immediately
//!   when the hosting process reports a change through [`ServerHandle::notify`].
//!
//! Requests that change the machine take a daemon-wide input lock, which is what makes a
//! `batch` atomic with respect to every other client.

mod conn;
mod session;
mod watch;

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::net::{Shutdown, SocketAddr, TcpListener};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(windows)]
use std::os::windows::io::AsRawSocket;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use cu_core::{Backend, Error, Frame, Interrupt, Result};

use crate::codec::{encode, Encoding};
use crate::framing::{begin_frame, finish_frame, Limits};
use crate::net::{
    bind_private_socket, prepare_socket_dir, read_private_file, sibling, write_private_file, InstanceLock,
    Stream, UnixListener,
};
use crate::proto::{code, Event, FrameData, FrameInfo, ServerMessage, Stats, Transport, WireError};
use crate::shm::{self, ShmRing};
use crate::sys::{self, PeerUser, PollFd, Wake};

use conn::{Conn, OutboxLimits};
pub use watch::Change;
use watch::{Sub, TOPIC_KILL};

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
    /// How many of `max_connections` TCP clients may hold at once, so that unauthenticated
    /// TCP connections (each may idle for `handshake_timeout`) cannot lock out local clients.
    pub max_tcp_connections: usize,
    /// Subscriptions one connection may hold.
    pub max_subscriptions: usize,
    /// Shortest poll interval a subscription may ask for.
    pub min_event_interval: Duration,
    /// Once the host reports changes for every topic a subscription polls (see
    /// [`ServerHandle::notify`]), polling for it relaxes to this safety-net interval.
    pub push_fallback_interval: Duration,
    /// Events that may wait for one slow client before the oldest frame events are dropped.
    pub max_queued_events: usize,
    /// Inline pixel bytes that may wait for one slow client (frame events with `inline`
    /// transport); beyond this, the oldest frame events are dropped.
    pub max_queued_blob_bytes: usize,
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
            max_tcp_connections: 8,
            max_subscriptions: 16,
            min_event_interval: Duration::from_millis(2),
            push_fallback_interval: Duration::from_secs(1),
            max_queued_events: 256,
            max_queued_blob_bytes: 128 << 20,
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
    /// Events dropped on connections that have since closed.
    events_dropped_closed: AtomicU64,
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
    /// The interrupt of the long input call (a timed drag) running under the input lock, if
    /// any: the kill switch and shutdown trip it so the call stops part way.
    in_flight: Mutex<Option<Interrupt>>,
    counters: Counters,
    conns: Mutex<HashMap<u64, Arc<Conn>>>,
    next_session: AtomicU64,
    next_frame_id: AtomicU64,
    next_sub_id: AtomicU64,
    ring: OnceLock<Option<ShmRing>>,
    frames: Mutex<VecDeque<(u64, Frame)>>,
    subs: Mutex<Vec<Arc<Sub>>>,
    subs_changed: Condvar,
    /// Topics the host reported as changed since the watcher last looked.
    dirty: AtomicU8,
    /// Topics the host has ever reported: their polling relaxes to the fallback interval.
    pushed: AtomicU8,
    /// Serializes kill-switch transitions so their events go out in state order.
    kill_transition: Mutex<()>,
    wake: Arc<Wake>,
}

impl Shared {
    /// Nudge the accept loop out of `poll`.
    fn wake(&self) {
        self.wake.poke();
    }

    /// Stop the long input call in flight, if there is one, before its next step.
    fn interrupt_in_flight(&self) {
        if let Some(interrupt) = lock(&self.in_flight).as_ref() {
            interrupt.trip();
        }
    }

    fn request_shutdown(&self, reason: &str) {
        if !self.shutdown.swap(true, Ordering::SeqCst) {
            *lock(&self.shutdown_reason) = reason.to_string();
        }
        self.interrupt_in_flight();
        self.wake();
        let _subs = lock(&self.subs);
        self.subs_changed.notify_all();
    }

    fn set_kill_switch(&self, engaged: bool, reason: Option<String>) {
        let _transition = lock(&self.kill_transition);
        let reason = if engaged { reason } else { None };
        *lock(&self.kill_reason) = reason.clone();
        if self.kill.swap(engaged, Ordering::SeqCst) == engaged {
            return;
        }
        if engaged {
            // A drag in progress stops before its next move and lets go of its button, and
            // then whatever a client was holding down is let go. The input lock is not taken:
            // a running batch holds it, and stops at its next step anyway.
            self.interrupt_in_flight();
            let _ = self.backend.input.release_all();
        }
        let listeners: Vec<Arc<Sub>> =
            lock(&self.subs).iter().filter(|s| s.topics & TOPIC_KILL != 0).cloned().collect();
        for sub in listeners {
            self.send_event(&sub, Event::KillSwitch { engaged, reason: reason.clone() }, None);
        }
    }

    fn outbox_limits(&self) -> OutboxLimits {
        OutboxLimits {
            events: self.config.max_queued_events.max(1),
            blob_bytes: self.config.max_queued_blob_bytes,
        }
    }

    /// Wake the watcher because the set of active subscriptions changed. The flag makes sure
    /// a change made while the watcher is busy (not waiting) is not missed.
    fn subscriptions_changed(&self) {
        self.dirty.fetch_or(watch::SUBS_CHANGED, Ordering::Release);
        let _subs = lock(&self.subs);
        self.subs_changed.notify_all();
    }

    fn notify(&self, change: Change) {
        self.pushed.fetch_or(change.bit(), Ordering::Relaxed);
        self.dirty.fetch_or(change.bit(), Ordering::Release);
        let _subs = lock(&self.subs);
        self.subs_changed.notify_all();
    }

    fn blocked_by_kill_switch(&self) -> WireError {
        let reason = lock(&self.kill_reason).clone();
        WireError::kill_switch(reason.as_deref())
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
                let _ = write_private_file(&sibling(&self.socket_path, "shm"), ring.name().as_bytes());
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
            events_dropped: None,
        }
    }

    /// Events dropped across all connections, open and closed.
    fn events_dropped(&self) -> u64 {
        let live: u64 = lock(&self.conns).values().map(|c| c.dropped_events.load(Ordering::Relaxed)).sum();
        self.counters.events_dropped_closed.load(Ordering::Relaxed).saturating_add(live)
    }

    /// Forget a closed connection, keeping its dropped-event count in the total.
    fn retire(&self, conn: &Conn) {
        if lock(&self.conns).remove(&conn.id).is_some() {
            let dropped = conn.dropped_events.load(Ordering::Relaxed);
            self.counters.events_dropped_closed.fetch_add(dropped, Ordering::Relaxed);
        }
    }

    /// End `conn`'s subscriptions (all of them, or just `only`); returns how many ended.
    fn drop_subscriptions(&self, conn: &Conn, only: Option<u64>) -> usize {
        let mut subs = lock(&self.subs);
        let before = subs.len();
        subs.retain(|s| {
            let gone = s.conn.id == conn.id && only.is_none_or(|id| s.id == id);
            if gone {
                conn.deactivate(s.id, &s.active);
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
    /// machine fails with `blocked`, running batches stop at the next step, a drag in progress
    /// stops before its next move with its button released, and `kill_switch` subscribers are
    /// notified. Wire this to a global hotkey.
    pub fn set_kill_switch(&self, engaged: bool, reason: Option<&str>) {
        self.shared.set_kill_switch(engaged, reason.map(str::to_owned));
    }

    /// Tell the daemon that something changed, so subscribers hear about it now instead of at
    /// their next poll. Wire this to whatever already observes the change in the hosting
    /// process: a capture stream's frame callback ([`Change::Frame`]), an `NSWorkspace`
    /// activation or launch notification ([`Change::Focus`], [`Change::Apps`]). Cheap enough
    /// to call at 60 Hz from any thread; it never blocks on clients. Once a topic has been
    /// reported, its polling relaxes to [`ServerConfig::push_fallback_interval`].
    pub fn notify(&self, change: Change) {
        self.shared.notify(change);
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
    wake_rx: Arc<Wake>,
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
        // Read without following links or blocking; a note that is not ours is left alone.
        if let Ok(name) = read_private_file(&shm_note, 64) {
            if is_ring_name(name.trim()) {
                shm::unlink(name.trim());
            }
            let _ = std::fs::remove_file(&shm_note);
        }
        let unix = bind_private_socket(&socket_path)?;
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
        let wake = Arc::new(Wake::new()?);
        let wake_rx = wake.clone();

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
            in_flight: Mutex::new(None),
            counters: Counters::default(),
            conns: Mutex::new(HashMap::new()),
            next_session: AtomicU64::new(0),
            next_frame_id: AtomicU64::new(0),
            next_sub_id: AtomicU64::new(0),
            ring: OnceLock::new(),
            frames: Mutex::new(VecDeque::new()),
            subs: Mutex::new(Vec::new()),
            subs_changed: Condvar::new(),
            dirty: AtomicU8::new(0),
            pushed: AtomicU8::new(0),
            kill_transition: Mutex::new(()),
            wake,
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
            thread::Builder::new().name("cu-daemon-watch".into()).spawn(move || watch::watch(&shared))?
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
            let timeout_ms: i32 = match shared.config.idle_timeout {
                Some(limit) if !busy => {
                    let left = limit.saturating_sub(idle_since.elapsed());
                    if left.is_zero() {
                        shared.request_shutdown("idle timeout");
                        break;
                    }
                    left.as_millis().clamp(1, 60_000) as i32
                }
                _ => -1,
            };
            #[cfg(unix)]
            let (unix, tcp) = (self.unix.as_raw_fd(), self.tcp.as_ref().map(|l| l.as_raw_fd()));
            #[cfg(windows)]
            let (unix, tcp) = (self.unix.raw(), self.tcp.as_ref().map(|l| l.as_raw_socket()));
            let mut fds = [
                PollFd::new(Some(self.wake_rx.raw()), sys::POLLIN),
                PollFd::new(Some(unix), sys::POLLIN),
                PollFd::new(tcp, sys::POLLIN),
            ];
            if let Err(e) = sys::poll(&mut fds, timeout_ms) {
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                shared.request_shutdown("poll failed");
                self.finish(watcher, threads);
                return Err(e.into());
            }
            if fds[0].ready() {
                self.wake_rx.drain();
            }
            if fds[1].ready() {
                while let Ok((stream, _)) = self.unix.accept() {
                    self.admit(Stream::Unix(stream), &mut threads);
                }
            }
            if fds[2].ready() {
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
            // getpeereid / SO_PEERCRED (Windows: SIO_AF_UNIX_GETPEERPID, then the token of
            // that process) report who the peer was when it called connect(2); the peer cannot
            // forge them.
            if !matches!(stream.peer_user(), Ok(PeerUser::Same)) {
                refuse(&stream, code::UNAUTHORIZED, "only the daemon's own user may connect");
                return;
            }
        }
        {
            let conns = lock(&shared.conns);
            let tcp = conns.values().filter(|c| !c.stream.is_unix()).count();
            let full = conns.len() >= shared.config.max_connections
                || (!stream.is_unix() && tcp >= shared.config.max_tcp_connections);
            drop(conns);
            if full {
                refuse(&stream, code::BUSY, "connection limit reached");
                return;
            }
        }
        let _ = stream.set_write_timeout(Some(shared.config.write_timeout));
        let conn = Arc::new(Conn::new(shared.next_session.fetch_add(1, Ordering::Relaxed) + 1, stream));
        lock(&shared.conns).insert(conn.id, conn.clone());
        shared.counters.connections_total.fetch_add(1, Ordering::Relaxed);
        let session_shared = shared.clone();
        let session_conn = conn.clone();
        let spawned = thread::Builder::new()
            .name(format!("cu-daemon-conn-{}", conn.id))
            .spawn(move || session::Session::new(session_shared, session_conn).run());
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
            // Wake the reader with EOF; a request already running still gets to answer. A
            // connection waiting for its client or for events is nudged too (Windows' WSAPoll
            // does not report a local read shutdown).
            conn.stream.shutdown(Shutdown::Read);
            conn.poke();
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
        // Nothing a client pressed stays pressed after the daemon is gone.
        let _ = shared.backend.input.release_all();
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

/// Frame metadata plus the blob to send with it, if the pixels travel inline.
type Delivery = std::result::Result<(FrameInfo, Option<Arc<[u8]>>), WireError>;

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
