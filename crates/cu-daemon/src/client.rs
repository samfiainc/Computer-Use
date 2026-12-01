//! A blocking client for the daemon.
//!
//! [`Client`] implements every `cu-core` backend trait, so [`Client::backend`] yields a
//! [`Backend`] that is indistinguishable from an in-process one: code written against
//! `cu_core::Backend` does not know whether the machine is driven locally or through the
//! daemon.
//!
//! One `Client` is one connection, shared safely between threads (calls are serialized).
//! Event subscriptions get a connection of their own, see [`Client::subscribe`].

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use cu_core::{
    Accessibility, Action, AppControl, AppInfo, Backend, CaptureOptions, DisplayInfo, Element, ElementId,
    Error, Frame, InputDriver, Key, KeyChord, Modifiers, MouseButton, Pid, Point, Result, ScreenCapture,
    TextRecognizer, TextRegion, Tree, TreeOptions, WindowId, WindowInfo,
};

use crate::codec::{decode, encode, Encoding};
use crate::framing::{begin_frame, finish_frame, FrameError, FrameReader, Limits};
use crate::net::{default_socket_path, write_all_vectored, Stream, UnixStream};
use crate::proto::{
    capability, code, ActAndObserve, BatchReport, Call, ClientMessage, Event, FrameData, FrameInfo, Hello,
    HelloOk, Observation, OcrSource, Permissions, Reply, ServerMessage, ShmRef, Stats, Subscribe, Transport,
    VersionInfo, WireError,
};
use crate::server::frame_from_parts;
use crate::shm::ShmReader;
use crate::sys::{self, PeerUser, PollFd};

/// Where the daemon is.
#[derive(Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// The daemon's Unix socket.
    Unix(PathBuf),
    /// A daemon with its TCP listener enabled.
    Tcp { addr: SocketAddr, token: String },
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Endpoint::Unix(path) => f.debug_tuple("Unix").field(path).finish(),
            Endpoint::Tcp { addr, .. } => f.debug_struct("Tcp").field("addr", addr).finish_non_exhaustive(),
        }
    }
}

/// Client settings.
#[derive(Debug, Clone)]
pub struct ClientOptions {
    pub endpoint: Endpoint,
    /// Payload encoding for requests (the server answers in kind). Binary by default; JSON is
    /// there for debugging with a packet dump.
    pub encoding: Encoding,
    /// Name reported in the hello.
    pub name: String,
    /// Ask for frames through shared memory (ignored over TCP).
    pub shm: bool,
    /// Reconnect transparently when the daemon restarts. A call that failed before any byte
    /// was sent, or one that cannot do harm twice ([`Call::is_idempotent`]), is retried once on
    /// the new connection; a call that may already have clicked or typed is reported as failed.
    pub reconnect: bool,
    /// How long to wait for a response before giving up and dropping the connection. Batches
    /// and drags get their own declared duration on top.
    pub timeout: Option<Duration>,
    /// How long connecting and the handshake may take.
    pub connect_timeout: Duration,
}

impl ClientOptions {
    pub fn new(endpoint: Endpoint) -> Self {
        ClientOptions {
            endpoint,
            encoding: Encoding::Binary,
            name: format!("cu-daemon-client/{}", env!("CARGO_PKG_VERSION")),
            shm: true,
            reconnect: true,
            timeout: Some(Duration::from_secs(60)),
            connect_timeout: Duration::from_secs(5),
        }
    }

    pub fn unix(path: impl Into<PathBuf>) -> Self {
        Self::new(Endpoint::Unix(path.into()))
    }

    pub fn tcp(addr: SocketAddr, token: impl Into<String>) -> Self {
        Self::new(Endpoint::Tcp { addr, token: token.into() })
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn unexpected(method: &str, reply: &Reply) -> Error {
    Error::Other(format!("daemon answered {method} with an unexpected {} reply", reply.kind()))
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

/// Judge the daemon's answer to our hello. `verified` says whether the peer's identity was
/// established (its uid on a local socket; TCP relies on the token). An unverified peer is
/// believed only when it refuses: a `hello_ok` from it could come from an impostor that
/// grabbed the socket path, so it is rejected rather than trusted by default.
fn accept_hello(verified: bool, answer: Result<(ServerMessage, Option<Arc<[u8]>>)>) -> Result<HelloOk> {
    match answer? {
        (ServerMessage::HelloOk(ok), _) if verified => Ok(ok),
        (ServerMessage::HelloOk(_), _) => Err(Error::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cannot tell which user the process listening on the daemon socket runs as",
        ))),
        (ServerMessage::Fatal { error }, _) => Err(error.into_error()),
        _ => Err(Error::other("daemon did not answer the hello")),
    }
}

/// What the client accepts from the daemon: trees can be large, frames larger.
pub(crate) const CLIENT_LIMITS: Limits = Limits { max_payload: 256 << 20, max_blob: u32::MAX };

type Answer = std::result::Result<(Reply, Option<Arc<[u8]>>), WireError>;

/// An established, handshaken connection.
pub(crate) struct Connection {
    pub(crate) stream: Arc<Stream>,
    pub(crate) reader: FrameReader,
    pub(crate) out: Vec<u8>,
    pub(crate) encoding: Encoding,
    pub(crate) hello: HelloOk,
}

impl Connection {
    pub(crate) fn open(options: &ClientOptions) -> Result<Connection> {
        let (stream, token) = match &options.endpoint {
            Endpoint::Unix(path) => (Stream::Unix(UnixStream::connect(path)?), None),
            Endpoint::Tcp { addr, token } => {
                (Stream::Tcp(TcpStream::connect_timeout(addr, options.connect_timeout)?), Some(token.clone()))
            }
        };
        // The server half of the peer check: whoever is listening on the socket path must be
        // this user. Otherwise anyone able to create the path first (a shared /tmp, a planted
        // directory) could pose as the daemon and receive our input or feed us fake screens.
        // TCP daemons are authenticated by the token instead.
        let mut verified = !stream.is_unix();
        if stream.is_unix() {
            match stream.peer_user() {
                Ok(PeerUser::Same) => verified = true,
                Ok(PeerUser::Other(who)) => {
                    return Err(Error::Io(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("the process listening on the daemon socket runs as {who}, not as this user"),
                    )))
                }
                // The daemon may already have closed its end to refuse us; it says why below.
                // Its identity is unknown, so a refusal is the only answer believed.
                Err(_) => {}
            }
        }
        // Best effort: on macOS these fail with EINVAL once the daemon has closed its end, and
        // a daemon that refuses the connection does exactly that right after saying why.
        let _ = stream.tune();
        let _ = stream.set_read_timeout(Some(options.connect_timeout));
        let _ = stream.set_write_timeout(Some(options.connect_timeout));
        let mut hello = Hello::new(options.name.clone());
        hello.token = token;
        if !options.shm || !stream.is_unix() {
            hello.capabilities.retain(|c| c != capability::SHM);
        }
        let mut conn = Connection {
            stream: Arc::new(stream),
            reader: FrameReader::new(),
            out: Vec::with_capacity(4096),
            encoding: options.encoding,
            hello: HelloOk {
                protocol: 0,
                server: String::new(),
                capabilities: Vec::new(),
                session: 0,
                pid: 0,
                max_payload_len: 0,
                max_blob_len: 0,
            },
        };
        conn.queue(&ClientMessage::Hello(hello), 0);
        if let Err(e) = conn.flush(None) {
            // A daemon that refuses the connection (limit reached, wrong user) says why and
            // closes at once, possibly before our hello lands: prefer its reason to EPIPE.
            return Err(match conn.recv() {
                Ok((ServerMessage::Fatal { error }, _)) => error.into_error(),
                _ => e.into(),
            });
        }
        conn.hello = accept_hello(verified, conn.recv()).map_err(|e| match e {
            Error::Io(e) if is_timeout(&e) => {
                Error::Timeout(options.connect_timeout, "waiting for the daemon's hello".into())
            }
            e => e,
        })?;
        let _ = conn.stream.set_read_timeout(options.timeout);
        let _ = conn.stream.set_write_timeout(options.timeout);
        Ok(conn)
    }

    /// Append one framed message to the output buffer.
    pub(crate) fn queue(&mut self, msg: &ClientMessage, blob_len: usize) {
        let start = begin_frame(&mut self.out);
        encode(self.encoding, msg, &mut self.out);
        finish_frame(&mut self.out, start, self.encoding, blob_len);
    }

    fn flush(&mut self, blob: Option<&[u8]>) -> io::Result<()> {
        let result = write_all_vectored(&*self.stream, &[&self.out, blob.unwrap_or_default()]);
        self.out.clear();
        result
    }

    fn recv(&mut self) -> Result<(ServerMessage, Option<Arc<[u8]>>)> {
        match self.reader.read_frame(&mut &*self.stream, &CLIENT_LIMITS) {
            Ok(Some(frame)) => {
                let msg = decode::<ServerMessage>(frame.encoding, frame.payload)
                    .map_err(|e| Error::Other(format!("undecodable message from the daemon: {e}")))?;
                Ok((msg, frame.blob))
            }
            Ok(None) => Err(Error::Io(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the daemon closed the connection",
            ))),
            Err(FrameError::Io(e)) => Err(Error::Io(e)),
            Err(FrameError::Protocol(m)) => Err(Error::Other(format!("protocol error: {m}"))),
        }
    }

    /// Read until the response to request `id` arrives. Anything else on a request
    /// connection (a stale response, the shutdown broadcast) is skipped.
    fn wait_for(&mut self, id: u64) -> Result<Answer> {
        loop {
            match self.recv()? {
                (ServerMessage::Response { id: got, reply }, blob) if got == id => {
                    return Ok(Ok((reply, blob)))
                }
                (ServerMessage::Error { id: got, error }, _) if got == id => return Ok(Err(error)),
                (ServerMessage::Fatal { error }, _) => return Err(error.into_error()),
                _ => {}
            }
        }
    }
}

/// A frame the daemon served, remembered so OCR can refer to it by id instead of uploading it.
struct Recent {
    data: usize,
    len: usize,
    sequence: u64,
    captured_at: SystemTime,
    frame_id: u64,
}

struct State {
    conn: Option<Connection>,
    next_id: u64,
    maps: HashMap<String, Arc<ShmReader>>,
    recent: VecDeque<Recent>,
}

struct InFlight {
    stream: Arc<Stream>,
    encoding: Encoding,
    id: u64,
}

/// A connection to the daemon. See the [module docs](self).
pub struct Client {
    options: ClientOptions,
    state: Mutex<State>,
    in_flight: Mutex<Option<InFlight>>,
    hello: Mutex<HelloOk>,
    shm_broken: AtomicBool,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("endpoint", &self.options.endpoint).finish_non_exhaustive()
    }
}

/// Pixels the daemon handed over, wherever they live.
#[derive(Clone)]
enum Pixels {
    None,
    Owned(Arc<[u8]>),
    Shared { reader: Arc<ShmReader>, shm: ShmRef },
}

/// A captured frame whose pixels may still be in the daemon's shared memory.
///
/// This is the zero-copy path: [`with_bytes`](FrameView::with_bytes) runs directly on the
/// shared mapping. The daemon recycles slots, so a view is only good for a short while —
/// every accessor reports when the pixels are gone, and [`Client::capture_view`] is cheap to
/// call again.
#[derive(Clone)]
pub struct FrameView {
    /// Dimensions, format, bounds, timestamps.
    pub info: FrameInfo,
    pixels: Pixels,
}

impl std::fmt::Debug for FrameView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameView").field("info", &self.info).finish_non_exhaustive()
    }
}

impl FrameView {
    /// True when the pixels sit in shared memory rather than in this process.
    pub fn is_shared(&self) -> bool {
        matches!(self.pixels, Pixels::Shared { .. })
    }

    /// True while the pixels are still available.
    pub fn is_current(&self) -> bool {
        match &self.pixels {
            Pixels::None => false,
            Pixels::Owned(_) => true,
            Pixels::Shared { reader, shm } => reader.is_current(shm),
        }
    }

    /// Run `f` on the pixel bytes without copying them. `None` means the pixels were not
    /// delivered, or the shared slot was recycled before `f` finished (its result came from
    /// torn data and was discarded).
    pub fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        match &self.pixels {
            Pixels::None => None,
            Pixels::Owned(data) => Some(f(data)),
            Pixels::Shared { reader, shm } => reader.with_bytes(shm, f),
        }
    }

    /// Copy the pixels into an owned [`Frame`]. `Ok(None)` means they are no longer available.
    pub fn to_frame(&self) -> Result<Option<Frame>> {
        let data: Arc<[u8]> = match &self.pixels {
            Pixels::None => return Ok(None),
            Pixels::Owned(data) => data.clone(),
            Pixels::Shared { reader, shm } => {
                match reader.with_bytes(shm, |bytes| Arc::<[u8]>::from(bytes)) {
                    Some(data) => data,
                    None => return Ok(None),
                }
            }
        };
        frame_from_parts(&self.info, data).map(Some)
    }
}

impl Client {
    /// Connect to the daemon at `socket`.
    pub fn connect(socket: impl Into<PathBuf>) -> Result<Client> {
        Self::with_options(ClientOptions::unix(socket))
    }

    /// Connect to the daemon at [`default_socket_path`].
    pub fn connect_default() -> Result<Client> {
        Self::connect(default_socket_path())
    }

    /// Connect to a daemon's TCP listener.
    pub fn connect_tcp(addr: SocketAddr, token: impl Into<String>) -> Result<Client> {
        Self::with_options(ClientOptions::tcp(addr, token))
    }

    /// Connect and complete the handshake.
    pub fn with_options(options: ClientOptions) -> Result<Client> {
        let conn = Connection::open(&options)?;
        let hello = conn.hello.clone();
        Ok(Client {
            options,
            state: Mutex::new(State {
                conn: Some(conn),
                next_id: 1,
                maps: HashMap::new(),
                recent: VecDeque::new(),
            }),
            in_flight: Mutex::new(None),
            hello: Mutex::new(hello),
            shm_broken: AtomicBool::new(false),
        })
    }

    /// A [`Backend`] served entirely by the daemon. OCR is present when the daemon has it.
    pub fn backend(self: &Arc<Self>) -> Backend {
        let ocr: Option<Arc<dyn TextRecognizer>> =
            if self.has_capability(capability::OCR) { Some(self.clone()) } else { None };
        Backend {
            screen: self.clone(),
            input: self.clone(),
            accessibility: self.clone(),
            apps: self.clone(),
            ocr,
        }
    }

    /// Consume the client and return a [`Backend`] served by the daemon.
    pub fn into_backend(self) -> Backend {
        Arc::new(self).backend()
    }

    /// What the daemon said in its most recent handshake.
    pub fn server(&self) -> HelloOk {
        lock(&self.hello).clone()
    }

    /// Whether `cap` (see [`capability`]) was granted on the current connection.
    pub fn has_capability(&self, cap: &str) -> bool {
        lock(&self.hello).capabilities.iter().any(|c| c == cap)
    }

    fn ensure_connected<'a>(&self, state: &'a mut State) -> Result<(&'a mut Connection, bool)> {
        // Windows accepts a write to a connection whose daemon has gone and fails only the
        // read after it, too late to know whether a non-idempotent request was delivered. A
        // connection the daemon has visibly closed is replaced before anything is written.
        // Without reconnect this call fails, as the write would on Unix; the next one dials.
        #[cfg(windows)]
        if state.conn.as_ref().is_some_and(|c| c.stream.closed_by_peer()) {
            state.conn = None;
            if !self.options.reconnect {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "the daemon closed the connection",
                )));
            }
        }
        let fresh = state.conn.is_none();
        if fresh {
            let conn = Connection::open(&self.options)?;
            *lock(&self.hello) = conn.hello.clone();
            // Frame ids and shared-memory names belong to the daemon instance we just lost.
            state.recent.clear();
            state.maps.clear();
            state.conn = Some(conn);
        }
        match state.conn.as_mut() {
            Some(conn) => Ok((conn, fresh)),
            None => Err(Error::other("not connected")),
        }
    }

    fn timeout_error(&self, call: &Call, extra: Duration) -> Error {
        Error::Timeout(
            self.options.timeout.unwrap_or_default() + extra,
            format!("waiting for the daemon to answer {}", call.method()),
        )
    }

    /// Send one request and wait for its answer: `Err` is a transport failure, the inner
    /// result is the daemon's own verdict.
    fn request(&self, state: &mut State, call: Call, blob: Option<&[u8]>) -> Result<Answer> {
        let extra = declared_duration(&call);
        let mut msg = ClientMessage::Request { id: 0, call };
        let mut retried = false;
        loop {
            let id = state.next_id;
            state.next_id += 1;
            let ClientMessage::Request { id: slot, call } = &mut msg else { unreachable!() };
            *slot = id;
            let (idempotent, method_timeout) = (call.is_idempotent(), self.timeout_error(call, extra));
            let (conn, fresh) = self.ensure_connected(state)?;
            if let Some(missing) = missing_capability(call, &conn.hello) {
                return Ok(Err(missing));
            }
            let may_retry = self.options.reconnect && !fresh && !retried;

            conn.queue(&msg, blob.map_or(0, <[u8]>::len));
            if let Err(e) = conn.flush(blob) {
                // Nothing reached the daemon intact, so trying again cannot double anything.
                state.conn = None;
                if may_retry && !is_timeout(&e) {
                    retried = true;
                    continue;
                }
                return Err(e.into());
            }
            if !extra.is_zero() {
                if let Some(base) = self.options.timeout {
                    let _ = conn.stream.set_read_timeout(Some(base + extra));
                }
            }
            *lock(&self.in_flight) =
                Some(InFlight { stream: conn.stream.clone(), encoding: conn.encoding, id });
            let answer = conn.wait_for(id);
            *lock(&self.in_flight) = None;
            if !extra.is_zero() {
                let _ = conn.stream.set_read_timeout(self.options.timeout);
            }
            match answer {
                Ok(answer) => return Ok(answer),
                Err(e) => {
                    // Either the daemon went away or the stream can no longer be trusted.
                    state.conn = None;
                    return match e {
                        Error::Io(io) if is_timeout(&io) => Err(method_timeout),
                        Error::Io(_) if may_retry && idempotent => {
                            retried = true;
                            continue;
                        }
                        other => Err(other),
                    };
                }
            }
        }
    }

    /// Perform any call. This is the whole protocol surface; the trait impls and helpers
    /// below are thin wrappers over it. Frame replies come back as metadata only — use
    /// [`capture`](ScreenCapture::capture) or [`capture_view`](Client::capture_view) for pixels.
    pub fn call(&self, call: Call) -> Result<Reply> {
        let mut state = lock(&self.state);
        match self.request(&mut state, call, None)? {
            Ok((reply, _)) => Ok(reply),
            Err(wire) => Err(wire.into_error()),
        }
    }

    /// Like [`call`](Client::call), but keeps the daemon's structured error (with its `code`)
    /// instead of converting it to [`cu_core::Error`].
    pub fn call_raw(&self, call: Call) -> Result<std::result::Result<Reply, WireError>> {
        let mut state = lock(&self.state);
        Ok(self.request(&mut state, call, None)?.map(|(reply, _)| reply))
    }

    /// Send several calls in one write and collect their results in order. The daemon runs
    /// them back to back and answers with one write, so N calls cost about one round trip.
    /// Unlike `batch`, other clients' requests may interleave and a failure does not stop
    /// the rest.
    pub fn pipeline(&self, calls: Vec<Call>) -> Result<Vec<Result<Reply>>> {
        if calls.is_empty() {
            return Ok(Vec::new());
        }
        let mut state = lock(&self.state);
        let idempotent = calls.iter().all(Call::is_idempotent);
        let extra: Duration = calls.iter().map(declared_duration).sum();
        let timeout = Error::Timeout(
            self.options.timeout.unwrap_or_default() + extra,
            "waiting for the daemon to answer a pipeline".into(),
        );
        let mut messages: Vec<ClientMessage> =
            calls.into_iter().map(|call| ClientMessage::Request { id: 0, call }).collect();
        let mut retried = false;
        'attempt: loop {
            let first_id = state.next_id;
            state.next_id += messages.len() as u64;
            let (conn, fresh) = self.ensure_connected(&mut state)?;
            let may_retry = self.options.reconnect && !fresh && !retried && idempotent;
            for msg in &messages {
                if let ClientMessage::Request { call, .. } = msg {
                    if let Some(missing) = missing_capability(call, &conn.hello) {
                        return Err(missing.into_error());
                    }
                }
            }
            for (i, msg) in messages.iter_mut().enumerate() {
                if let ClientMessage::Request { id, .. } = msg {
                    *id = first_id + i as u64;
                }
                conn.queue(msg, 0);
            }
            if let Err(e) = conn.flush(None) {
                state.conn = None;
                if may_retry {
                    retried = true;
                    continue;
                }
                return Err(e.into());
            }
            if let Some(base) = self.options.timeout {
                let _ = conn.stream.set_read_timeout(Some(base + extra));
            }
            let mut results = Vec::with_capacity(messages.len());
            for i in 0..messages.len() as u64 {
                match conn.wait_for(first_id + i) {
                    Ok(Ok((reply, _))) => results.push(Ok(reply)),
                    Ok(Err(wire)) => results.push(Err(wire.into_error())),
                    Err(e) => {
                        state.conn = None;
                        match e {
                            Error::Io(io) if is_timeout(&io) => return Err(timeout),
                            Error::Io(_) if may_retry => {
                                retried = true;
                                continue 'attempt;
                            }
                            other => return Err(other),
                        }
                    }
                }
            }
            let _ = conn.stream.set_read_timeout(self.options.timeout);
            return Ok(results);
        }
    }

    /// Ask the daemon to abandon the request another thread is currently blocked in (a
    /// `batch`, a `wait`). That call then returns a partial [`BatchReport`] or a `cancelled`
    /// error. Returns false when nothing is in flight.
    pub fn cancel_in_flight(&self) -> bool {
        let guard = lock(&self.in_flight);
        let Some(target) = guard.as_ref() else { return false };
        let mut out = Vec::with_capacity(32);
        let start = begin_frame(&mut out);
        encode(target.encoding, &ClientMessage::Cancel { id: target.id }, &mut out);
        finish_frame(&mut out, start, target.encoding, 0);
        // The requesting thread only reads while `in_flight` is set, so this cannot interleave
        // with another write.
        (&mut &*target.stream).write_all(&out).is_ok()
    }

    /// Round-trip time of a `ping`.
    pub fn ping(&self) -> Result<Duration> {
        let started = Instant::now();
        match self.call(Call::Ping)? {
            Reply::Pong { .. } => Ok(started.elapsed()),
            other => Err(unexpected("ping", &other)),
        }
    }

    pub fn version(&self) -> Result<VersionInfo> {
        match self.call(Call::Version)? {
            Reply::Version(v) => Ok(v),
            other => Err(unexpected("version", &other)),
        }
    }

    pub fn stats(&self) -> Result<Stats> {
        match self.call(Call::Stats)? {
            Reply::Stats(s) => Ok(s),
            other => Err(unexpected("stats", &other)),
        }
    }

    /// Run `actions` server-side as one uninterruptible unit: no other client's input can land
    /// between the steps. Each step reports its own outcome; with `stop_on_error` the steps
    /// after the first failure are skipped.
    pub fn batch(&self, actions: Vec<Action>, stop_on_error: bool) -> Result<BatchReport> {
        match self.call(Call::Batch { actions, stop_on_error })? {
            Reply::Batch(report) => Ok(report),
            other => Err(unexpected("batch", &other)),
        }
    }

    /// Engage (or, where the daemon allows it, release) the kill switch.
    pub fn set_kill_switch(&self, engaged: bool, reason: Option<&str>) -> Result<()> {
        self.unit(Call::SetKillSwitch { engaged, reason: reason.map(str::to_owned) })
    }

    /// Ask the daemon to exit.
    pub fn shutdown_daemon(&self) -> Result<()> {
        self.unit(Call::Shutdown)
    }

    /// Open a dedicated connection that receives events for `request`.
    pub fn subscribe(&self, request: Subscribe) -> Result<Subscription> {
        Subscription::open(self.options.clone(), request)
    }

    fn unit(&self, call: Call) -> Result<()> {
        let method = call.method();
        match self.call(call)? {
            Reply::Unit => Ok(()),
            other => Err(unexpected(method, &other)),
        }
    }

    fn element_reply(&self, call: Call) -> Result<Element> {
        let method = call.method();
        match self.call(call)? {
            Reply::Element(e) => Ok(e),
            other => Err(unexpected(method, &other)),
        }
    }

    /// Capture without copying pixels out of shared memory. Falls back to an owned buffer
    /// when shared memory is unavailable (TCP, oversized frame, capability not granted).
    pub fn capture_view(&self, options: &CaptureOptions) -> Result<FrameView> {
        let transport =
            if self.shm_broken.load(Ordering::Relaxed) { Transport::Inline } else { Transport::Auto };
        self.capture_with(options, transport)
    }

    /// Capture with an explicit pixel transport.
    pub fn capture_with(&self, options: &CaptureOptions, transport: Transport) -> Result<FrameView> {
        let mut state = lock(&self.state);
        let call = Call::Capture { options: *options, transport };
        let (info, blob) = match self.request(&mut state, call, None)? {
            Ok((Reply::Frame(info), blob)) => (info, blob),
            Ok((other, _)) => return Err(unexpected("capture", &other)),
            Err(wire) => return Err(wire.into_error()),
        };
        match view(&mut state.maps, info, blob) {
            Ok(view) => Ok(view),
            Err(_) if transport == Transport::Auto => {
                // The object could not be mapped here (sandbox, exhausted address space):
                // stop asking for shared memory and take this frame inline.
                self.shm_broken.store(true, Ordering::Relaxed);
                drop(state);
                self.capture_with(options, Transport::Inline)
            }
            Err(e) => Err(e),
        }
    }

    fn remember(&self, frame: &Frame, frame_id: u64) {
        let mut state = lock(&self.state);
        if state.recent.len() >= 8 {
            state.recent.pop_front();
        }
        state.recent.push_back(Recent {
            data: frame.data.as_ptr() as usize,
            len: frame.data.len(),
            sequence: frame.sequence,
            captured_at: frame.captured_at,
            frame_id,
        });
    }

    fn text_reply(
        &self,
        source: OcrSource,
        blob: Option<&[u8]>,
    ) -> Result<std::result::Result<Vec<TextRegion>, WireError>> {
        let mut state = lock(&self.state);
        match self.request(&mut state, Call::Recognize { source }, blob)? {
            Ok((Reply::Text(text), _)) => Ok(Ok(text)),
            Ok((other, _)) => Err(unexpected("recognize", &other)),
            Err(wire) => Ok(Err(wire)),
        }
    }

    /// The common agent step in one round trip: run `step.actions` as a batch, wait inside
    /// the daemon for `step.until` (if any), then capture. The frame, when one was asked for,
    /// comes back as a [`FrameView`] (zero-copy when it is in shared memory). Needs the
    /// `act_and_observe` capability; against an older daemon this returns
    /// [`Error::Unsupported`].
    pub fn act_and_observe(&self, step: ActAndObserve) -> Result<(Observation, Option<FrameView>)> {
        let mut state = lock(&self.state);
        let (mut observation, blob) = match self.request(&mut state, Call::ActAndObserve(step), None)? {
            Ok((Reply::Observation(o), blob)) => (o, blob),
            Ok((other, _)) => return Err(unexpected("act_and_observe", &other)),
            Err(wire) => return Err(wire.into_error()),
        };
        let view = match observation.frame.take() {
            Some(info) => {
                let view = view(&mut state.maps, info, blob)?;
                observation.frame = Some(view.info.clone());
                Some(view)
            }
            None => None,
        };
        Ok((observation, view))
    }

    /// Every privacy permission the daemon's process can check, in one round trip, without
    /// prompting. Against a daemon without the `permissions` capability this is assembled
    /// from `screen_permission` (when offered) and `is_trusted`.
    pub fn permissions(&self) -> Result<Permissions> {
        if self.has_capability(capability::PERMISSIONS) {
            return match self.call(Call::Permissions)? {
                Reply::Permissions(p) => Ok(p),
                other => Err(unexpected("permissions", &other)),
            };
        }
        Ok(Permissions {
            screen_recording: ScreenCapture::has_permission(self),
            accessibility: Accessibility::is_trusted(self),
        })
    }

    /// Capture and recognize text entirely inside the daemon; no pixels cross the socket.
    pub fn recognize_screen(&self, options: &CaptureOptions) -> Result<Vec<TextRegion>> {
        self.text_reply(OcrSource::Capture(*options), None)?.map_err(WireError::into_error)
    }
}

/// The `unsupported` error for a call the connected daemon never granted the capability for
/// (an older daemon would answer it with `invalid_request`).
pub(crate) fn missing_capability(call: &Call, hello: &HelloOk) -> Option<WireError> {
    let cap = call.required_capability()?;
    if hello.capabilities.iter().any(|c| c == cap) {
        return None;
    }
    Some(WireError::from(&Error::Unsupported(format!(
        "{} needs the daemon capability {cap:?}, which {} does not offer",
        call.method(),
        hello.server
    ))))
}

/// Extra time a call is entitled to beyond the base timeout: what its own waits and drags
/// declare.
fn declared_duration(call: &Call) -> Duration {
    fn of(action: &Action) -> u64 {
        match action {
            Action::Wait { ms } => u64::from(*ms),
            Action::Drag { duration_ms, .. } => u64::from(*duration_ms),
            _ => 0,
        }
    }
    Duration::from_millis(match call {
        Call::Batch { actions, .. } => actions.iter().map(of).sum(),
        Call::Perform { action } => of(action),
        Call::Drag { duration_ms, .. } => u64::from(*duration_ms),
        Call::ActAndObserve(step) => {
            let wait = match step.until {
                Some(_) if step.timeout_ms == 0 => 5000,
                Some(_) => u64::from(step.timeout_ms),
                None => 0,
            };
            step.actions.iter().map(of).sum::<u64>() + wait
        }
        _ => 0,
    })
}

/// Pair frame metadata with its pixels, mapping the daemon's ring on first use.
pub(crate) fn view(
    maps: &mut HashMap<String, Arc<ShmReader>>,
    info: FrameInfo,
    blob: Option<Arc<[u8]>>,
) -> Result<FrameView> {
    let pixels = match &info.data {
        FrameData::None => Pixels::None,
        FrameData::Inline { len } => match blob {
            Some(data) if data.len() as u64 == *len => Pixels::Owned(data),
            _ => return Err(Error::other("inline frame arrived without its pixels")),
        },
        FrameData::Shm(shm) => {
            let reader = match maps.get(&shm.name) {
                Some(reader) => reader.clone(),
                None => {
                    let reader = Arc::new(ShmReader::open(&shm.name)?);
                    // One daemon, one ring: older mappings belong to a daemon that is gone.
                    maps.clear();
                    maps.insert(shm.name.clone(), reader.clone());
                    reader
                }
            };
            Pixels::Shared { reader, shm: shm.clone() }
        }
    };
    Ok(FrameView { info, pixels })
}

impl ScreenCapture for Client {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        match self.call(Call::Displays)? {
            Reply::Displays(d) => Ok(d),
            other => Err(unexpected("displays", &other)),
        }
    }

    /// Copies the pixels at most once, which is the minimum for an owned [`Frame`]:
    ///
    /// * shared memory (the default on the Unix socket): one `memcpy` from the daemon's ring
    ///   straight into the frame's final `Arc<[u8]>` allocation. The copy cannot be avoided —
    ///   the slot is recycled once the ring wraps, and a `Frame` must stay valid for as long
    ///   as the caller holds it. Use [`Client::capture_view`] to work on the shared pixels
    ///   with no copy at all;
    /// * inline (TCP, or no shared memory): the socket read lands directly in the frame's
    ///   allocation; there is no copy in user space beyond the kernel's.
    ///
    /// If the slot is recycled between the reply and the copy (a burst of other captures),
    /// the copy is discarded and this one frame is fetched inline.
    fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        let mut view = self.capture_view(options)?;
        let frame = match view.to_frame()? {
            Some(frame) => frame,
            None => {
                // The slot was recycled between the reply and the copy; take this one inline.
                view = self.capture_with(options, Transport::Inline)?;
                view.to_frame()?.ok_or_else(|| Error::other("daemon sent a frame without pixels"))?
            }
        };
        self.remember(&frame, view.info.frame_id);
        Ok(frame)
    }

    /// The daemon backend's answer. `None` when it cannot tell, when the daemon predates the
    /// method, or when the daemon cannot be reached.
    fn has_permission(&self) -> Option<bool> {
        if !self.has_capability(capability::SCREEN_PERMISSION) {
            return None;
        }
        match self.call(Call::ScreenPermission) {
            Ok(Reply::MaybeBool(answer)) => answer,
            _ => None,
        }
    }
}

impl InputDriver for Client {
    fn cursor_position(&self) -> Result<Point> {
        match self.call(Call::CursorPosition)? {
            Reply::Point(p) => Ok(p),
            other => Err(unexpected("cursor_position", &other)),
        }
    }

    fn mouse_move(&self, to: Point) -> Result<()> {
        self.unit(Call::MouseMove { to })
    }

    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> Result<()> {
        self.unit(Call::MouseDown { at, button, click_count, modifiers })
    }

    fn mouse_up(&self, at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers) -> Result<()> {
        self.unit(Call::MouseUp { at, button, click_count, modifiers })
    }

    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()> {
        self.unit(Call::MouseDragTo { to, button })
    }

    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        self.unit(Call::Scroll { at, dx, dy })
    }

    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.unit(Call::KeyDown { key, modifiers })
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.unit(Call::KeyUp { key, modifiers })
    }

    fn type_text(&self, text: &str) -> Result<()> {
        self.unit(Call::TypeText { text: text.to_owned() })
    }

    // The composite operations are overridden so each is one request, executed by the
    // daemon's own backend without other clients' input landing in the middle.

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        self.unit(Call::Click { at, button, count, modifiers })
    }

    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        self.unit(Call::KeyChord { chord })
    }

    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        let duration_ms = duration.as_millis().min(u128::from(u32::MAX)) as u32;
        self.unit(Call::Drag { path: path.to_vec(), button, duration_ms })
    }

    fn perform(&self, action: &Action) -> Result<()> {
        self.unit(Call::Perform { action: action.clone() })
    }

    /// Asks the daemon to release everything its input driver holds. Allowed while the kill
    /// switch is engaged. [`Error::Unsupported`] from a daemon that predates the method.
    fn release_all(&self) -> Result<()> {
        self.unit(Call::ReleaseAll)
    }
}

impl Accessibility for Client {
    fn is_trusted(&self) -> bool {
        matches!(self.call(Call::IsTrusted), Ok(Reply::Bool(true)))
    }

    fn tree(&self, options: &TreeOptions) -> Result<Tree> {
        match self.call(Call::Tree { options: *options })? {
            Reply::Tree(t) => Ok(t),
            other => Err(unexpected("tree", &other)),
        }
    }

    fn element_at(&self, point: Point) -> Result<Element> {
        self.element_reply(Call::ElementAt { point })
    }

    fn focused_element(&self) -> Result<Element> {
        self.element_reply(Call::FocusedElement)
    }

    fn element(&self, id: &ElementId) -> Result<Element> {
        self.element_reply(Call::Element { id: id.clone() })
    }

    fn perform_action(&self, id: &ElementId, action: &str) -> Result<()> {
        self.unit(Call::PerformAction { id: id.clone(), action: action.to_owned() })
    }

    fn set_value(&self, id: &ElementId, value: &str) -> Result<()> {
        self.unit(Call::SetValue { id: id.clone(), value: value.to_owned() })
    }

    fn focus(&self, id: &ElementId) -> Result<()> {
        self.unit(Call::Focus { id: id.clone() })
    }

    /// `None` when the daemon's backend cannot tell, or the daemon predates the method.
    fn element_pid(&self, id: &ElementId) -> Result<Option<Pid>> {
        match self.call(Call::ElementPid { id: id.clone() }) {
            Ok(Reply::MaybePid(pid)) => Ok(pid),
            Ok(other) => Err(unexpected("element_pid", &other)),
            Err(Error::Unsupported(_)) if !self.has_capability(capability::ELEMENT_PID) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl AppControl for Client {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        match self.call(Call::RunningApps)? {
            Reply::Apps(a) => Ok(a),
            other => Err(unexpected("running_apps", &other)),
        }
    }

    fn frontmost_app(&self) -> Result<AppInfo> {
        match self.call(Call::FrontmostApp)? {
            Reply::App(a) => Ok(a),
            other => Err(unexpected("frontmost_app", &other)),
        }
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        match self.call(Call::Windows)? {
            Reply::Windows(w) => Ok(w),
            other => Err(unexpected("windows", &other)),
        }
    }

    fn launch(&self, app: &str) -> Result<Pid> {
        match self.call(Call::Launch { app: app.to_owned() })? {
            Reply::Pid(pid) => Ok(pid),
            other => Err(unexpected("launch", &other)),
        }
    }

    fn activate(&self, pid: Pid) -> Result<()> {
        self.unit(Call::Activate { pid })
    }

    fn quit(&self, pid: Pid) -> Result<()> {
        self.unit(Call::Quit { pid })
    }

    fn focus_window(&self, id: WindowId) -> Result<()> {
        self.unit(Call::FocusWindow { id })
    }

    fn open(&self, target: &str) -> Result<()> {
        self.unit(Call::Open { target: target.to_owned() })
    }

    fn hide(&self, pid: Pid) -> Result<()> {
        self.unit(Call::Hide { pid })
    }

    fn unhide(&self, pid: Pid) -> Result<()> {
        self.unit(Call::Unhide { pid })
    }
}

impl TextRecognizer for Client {
    /// A frame this client captured is recognized from the daemon's own copy; any other frame
    /// is uploaded.
    fn recognize(&self, frame: &Frame) -> Result<Vec<TextRegion>> {
        let known = lock(&self.state)
            .recent
            .iter()
            .rev()
            .find(|r| {
                r.data == frame.data.as_ptr() as usize
                    && r.len == frame.data.len()
                    && r.sequence == frame.sequence
                    && r.captured_at == frame.captured_at
            })
            .map(|r| r.frame_id);
        if let Some(frame_id) = known {
            match self.text_reply(OcrSource::FrameId(frame_id), None)? {
                Ok(text) => return Ok(text),
                Err(wire) if wire.code == code::FRAME_EXPIRED => {}
                Err(wire) => return Err(wire.into_error()),
            }
        }
        let max = u64::from(self.server().max_blob_len);
        if frame.data.len() as u64 > max {
            return Err(Error::InvalidArgument(format!(
                "frame of {} bytes exceeds the daemon's {max} byte upload limit",
                frame.data.len()
            )));
        }
        let info = FrameInfo {
            frame_id: 0,
            width: frame.width,
            height: frame.height,
            stride: u32::try_from(frame.stride)
                .map_err(|_| Error::InvalidArgument("frame stride exceeds u32".into()))?,
            format: frame.format,
            bounds: frame.bounds,
            captured_at_us: frame
                .captured_at
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_micros().min(u128::from(u64::MAX)) as u64),
            sequence: frame.sequence,
            data: FrameData::Inline { len: frame.data.len() as u64 },
        };
        self.text_reply(OcrSource::Inline(info), Some(&frame.data))?.map_err(WireError::into_error)
    }
}

/// One event from a [`Subscription`].
#[derive(Debug, Clone)]
pub struct Notification {
    /// Per-subscription counter starting at 1; a gap means the daemon dropped events. Restarts
    /// after a reconnect.
    pub seq: u64,
    pub event: Event,
    /// The pixels of an [`Event::Frame`], when the subscription's transport delivers them.
    pub frame: Option<FrameView>,
}

/// A stream of server-pushed events on its own connection. Dropping it unsubscribes.
pub struct Subscription {
    options: ClientOptions,
    request: Subscribe,
    conn: Option<Connection>,
    id: u64,
    maps: HashMap<String, Arc<ShmReader>>,
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").field("id", &self.id).field("request", &self.request).finish()
    }
}

impl Subscription {
    fn open(mut options: ClientOptions, request: Subscribe) -> Result<Subscription> {
        // Events arrive whenever they arrive; only the subscribe exchange is timed.
        let timeout = options.timeout.take();
        let mut sub = Subscription { options, request, conn: None, id: 0, maps: HashMap::new() };
        sub.establish(timeout)?;
        Ok(sub)
    }

    fn establish(&mut self, timeout: Option<Duration>) -> Result<()> {
        let mut conn = Connection::open(&self.options)?;
        let _ = conn.stream.set_read_timeout(timeout.or(Some(self.options.connect_timeout)));
        conn.queue(&ClientMessage::Request { id: 1, call: Call::Subscribe(self.request.clone()) }, 0);
        conn.flush(None)?;
        self.id = match conn.wait_for(1)? {
            Ok((Reply::Subscribed { subscription }, _)) => subscription,
            Ok((other, _)) => return Err(unexpected("subscribe", &other)),
            Err(wire) => return Err(wire.into_error()),
        };
        let _ = conn.stream.set_read_timeout(None);
        self.maps.clear();
        self.conn = Some(conn);
        Ok(())
    }

    /// The daemon-side subscription id (changes after a reconnect).
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Block until the next event.
    ///
    /// When the daemon goes away this returns its [`Event::Shutdown`] (if it said goodbye) and
    /// then an error. With [`ClientOptions::reconnect`] set, each later call tries once to
    /// reconnect and resubscribe, so a caller can simply keep calling with a pause in between.
    pub fn recv(&mut self) -> Result<Notification> {
        loop {
            if let Some(n) = self.next(None)? {
                return Ok(n);
            }
        }
    }

    /// Wait up to `timeout` for the next event; `Ok(None)` when none arrived.
    pub fn recv_timeout(&mut self, timeout: Duration) -> Result<Option<Notification>> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Some(n) = self.next(Some(left))? {
                return Ok(Some(n));
            }
            if left.is_zero() {
                return Ok(None);
            }
        }
    }

    /// One message off the wire; `Ok(None)` for a timeout or a message that is not ours.
    fn next(&mut self, timeout: Option<Duration>) -> Result<Option<Notification>> {
        if self.conn.is_none() {
            if !self.options.reconnect {
                return Err(Error::Io(io::ErrorKind::NotConnected.into()));
            }
            self.establish(None)?;
        }
        let Some(conn) = self.conn.as_mut() else { return Ok(None) };
        if let Some(timeout) = timeout {
            if !conn.reader.has_buffered_frame(&CLIENT_LIMITS) {
                let mut fd = [PollFd::new(Some(conn.stream.fd()), sys::POLLIN)];
                if matches!(sys::poll(&mut fd, sys::timeout_ms(Some(timeout))), Ok(0)) {
                    return Ok(None);
                }
            }
        }
        let (message, blob) = match conn.recv() {
            Ok(received) => received,
            Err(e) => {
                self.conn = None;
                return Err(e);
            }
        };
        match message {
            ServerMessage::Event { subscription, seq, event }
                if subscription == self.id || subscription == 0 =>
            {
                let frame = match &event {
                    Event::Frame(info) if info.data != FrameData::None => {
                        view(&mut self.maps, info.clone(), blob).ok()
                    }
                    _ => None,
                };
                Ok(Some(Notification { seq, event, frame }))
            }
            ServerMessage::Fatal { error } => {
                self.conn = None;
                Err(error.into_error())
            }
            _ => Ok(None),
        }
    }
}

/// Connect to the daemon at the default socket and return a [`Backend`] served by it.
pub fn connect() -> Result<Backend> {
    Ok(Client::connect_default()?.into_backend())
}

#[cfg(test)]
mod hello_tests {
    use super::*;

    fn hello_ok() -> ServerMessage {
        ServerMessage::HelloOk(HelloOk {
            protocol: crate::PROTOCOL_VERSION,
            server: "cu-daemon/test".into(),
            capabilities: Vec::new(),
            session: 1,
            pid: 1,
            max_payload_len: 1,
            max_blob_len: 0,
        })
    }

    #[test]
    fn a_daemon_of_unknown_identity_is_believed_only_when_it_refuses() {
        assert_eq!(accept_hello(true, Ok((hello_ok(), None))).unwrap().session, 1);
        let err = accept_hello(false, Ok((hello_ok(), None))).unwrap_err();
        assert!(matches!(&err, Error::Io(e) if e.kind() == io::ErrorKind::PermissionDenied), "{err}");
        let refusal = ServerMessage::Fatal { error: WireError::new(code::BUSY, "connection limit reached") };
        for verified in [true, false] {
            let err = accept_hello(verified, Ok((refusal.clone(), None))).unwrap_err();
            assert!(err.to_string().contains("connection limit"), "{err}");
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::{Server, ServerConfig};
    use cu_core::mock::MockComputer;

    /// An idle connection whose daemon restarted is noticed before the next request is written
    /// (Windows reports the loss only on the read after a write).
    #[test]
    fn an_idle_connection_to_a_stopped_daemon_is_replaced_before_writing() {
        let dir = std::env::temp_dir().join(format!("cu-daemon-idle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.sock");
        let start = || Server::bind(MockComputer::new().backend(), ServerConfig::at(&path)).unwrap().spawn();
        let server = start();
        let client = Client::connect(&path).unwrap();
        client.type_text("before").unwrap();
        server.stop().unwrap();
        let (closed, seen) = {
            let state = lock(&client.state);
            let stream = &state.conn.as_ref().unwrap().stream;
            (stream.closed_by_peer(), sys::probe(stream.fd()))
        };
        assert!(closed, "{seen}");
        let server = start();
        client.type_text("after").unwrap();
        server.stop().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
