//! A non-blocking client for event loops, with no runtime dependency.
//!
//! [`NonBlockingClient`] owns one connection whose socket is in non-blocking mode. It never
//! waits: [`submit`](NonBlockingClient::submit) only queues a request, and the caller drives
//! I/O when its own event loop says the descriptor is ready:
//!
//! * register [`as_raw_fd`](std::os::fd::AsRawFd::as_raw_fd) with whatever the loop uses
//!   (`poll`, `kqueue`, tokio's `AsyncFd`, glib, CFRunLoop...), for reading always and for
//!   writing while [`wants_write`](NonBlockingClient::wants_write) is true;
//! * on readiness call [`on_writable`](NonBlockingClient::on_writable) /
//!   [`on_readable`](NonBlockingClient::on_readable);
//! * take answers and events with [`next_message`](NonBlockingClient::next_message).
//!
//! Requests, responses and events share the connection; responses carry the id `submit`
//! returned. For a loop-less program, [`wait`](NonBlockingClient::wait) does the `poll(2)`
//! itself. With tokio, wrapping the client in `tokio::io::unix::AsyncFd` gives an async API in
//! a dozen lines without this crate depending on tokio.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cu_core::{Error, Result};

use crate::client::{missing_capability, view, ClientOptions, Connection, FrameView, CLIENT_LIMITS};
use crate::codec::decode;
use crate::framing::FrameError;
use crate::net::Stream;
use crate::proto::{Call, ClientMessage, Event, FrameInfo, HelloOk, Reply, ServerMessage, WireError};
use crate::shm::ShmReader;

/// Something the daemon sent.
#[derive(Debug)]
pub enum Incoming {
    /// The answer to the request `submit` numbered `id`.
    Response {
        id: u64,
        result: std::result::Result<Reply, WireError>,
        /// The pixels of a `frame` reply (or of an `observation` that captured), when they
        /// were delivered.
        frame: Option<FrameView>,
    },
    /// An event for one of this connection's subscriptions (`subscription` 0 is the
    /// daemon-wide `shutdown` broadcast).
    Event { subscription: u64, seq: u64, event: Event, frame: Option<FrameView> },
}

/// A connection driven by the caller's event loop. See the [module docs](self).
pub struct NonBlockingClient {
    stream: Arc<Stream>,
    reader: crate::framing::FrameReader,
    encoding: crate::codec::Encoding,
    hello: HelloOk,
    /// Framed requests not yet accepted by the kernel, from `written` on.
    out: Vec<u8>,
    written: usize,
    next_id: u64,
    ready: VecDeque<Incoming>,
    maps: HashMap<String, Arc<ShmReader>>,
    closed: bool,
}

impl std::fmt::Debug for NonBlockingClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NonBlockingClient").field("session", &self.hello.session).finish_non_exhaustive()
    }
}

impl AsRawFd for NonBlockingClient {
    fn as_raw_fd(&self) -> RawFd {
        self.stream.fd()
    }
}

impl NonBlockingClient {
    /// Connect and complete the handshake (this one step blocks, bounded by
    /// `options.connect_timeout`), then switch the socket to non-blocking mode.
    /// `options.reconnect` and `options.timeout` do not apply: the caller owns the loop.
    pub fn connect(options: &ClientOptions) -> Result<NonBlockingClient> {
        let conn = Connection::open(options)?;
        let Connection { stream, reader, encoding, hello, .. } = conn;
        let _ = stream.set_read_timeout(None);
        let _ = stream.set_write_timeout(None);
        set_nonblocking(stream.fd())?;
        Ok(NonBlockingClient {
            stream,
            reader,
            encoding,
            hello,
            out: Vec::with_capacity(4096),
            written: 0,
            next_id: 1,
            ready: VecDeque::new(),
            maps: HashMap::new(),
            closed: false,
        })
    }

    /// What the daemon said in the handshake.
    pub fn server(&self) -> &HelloOk {
        &self.hello
    }

    /// Whether `cap` (see [`capability`](crate::capability)) was granted.
    pub fn has_capability(&self, cap: &str) -> bool {
        self.hello.capabilities.iter().any(|c| c == cap)
    }

    /// Queue a request and return its id. Nothing is written until
    /// [`on_writable`](Self::on_writable) (or [`flush`](Self::flush)).
    pub fn submit(&mut self, call: Call) -> Result<u64> {
        self.submit_with_blob(call, &[])
    }

    /// Queue a request with a blob (only `recognize` with an inline frame takes one).
    pub fn submit_with_blob(&mut self, call: Call, blob: &[u8]) -> Result<u64> {
        if let Some(missing) = missing_capability(&call, &self.hello) {
            return Err(missing.into_error());
        }
        let id = self.next_id;
        self.next_id += 1;
        self.queue(&ClientMessage::Request { id, call }, blob);
        Ok(id)
    }

    /// Ask the daemon to abandon request `id` (see `PROTOCOL.md`, "Cancellation").
    pub fn cancel(&mut self, id: u64) {
        self.queue(&ClientMessage::Cancel { id }, &[]);
    }

    fn queue(&mut self, msg: &ClientMessage, blob: &[u8]) {
        if self.written == self.out.len() {
            self.out.clear();
            self.written = 0;
        }
        let start = crate::framing::begin_frame(&mut self.out);
        crate::codec::encode(self.encoding, msg, &mut self.out);
        crate::framing::finish_frame(&mut self.out, start, self.encoding, blob.len());
        self.out.extend_from_slice(blob);
    }

    /// True while queued requests are waiting to be written: register for writability.
    pub fn wants_write(&self) -> bool {
        self.written < self.out.len()
    }

    /// The `poll(2)` events to wait for right now.
    pub fn poll_events(&self) -> libc::c_short {
        if self.wants_write() {
            libc::POLLIN | libc::POLLOUT
        } else {
            libc::POLLIN
        }
    }

    /// Write as much of the queue as the socket takes without blocking. `Ok(true)` once
    /// everything is written.
    pub fn flush(&mut self) -> Result<bool> {
        while self.written < self.out.len() {
            match (&*self.stream).write(&self.out[self.written..]) {
                Ok(0) => return Err(Error::Io(io::ErrorKind::WriteZero.into())),
                Ok(n) => self.written += n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        self.out.clear();
        self.written = 0;
        Ok(true)
    }

    /// Call when the descriptor is writable.
    pub fn on_writable(&mut self) -> Result<()> {
        self.flush().map(drop)
    }

    /// Call when the descriptor is readable: reads everything available without blocking and
    /// decodes complete messages into the queue [`next_message`](Self::next_message) drains.
    /// Returns how many messages were added. A `fatal` from the daemon, or the daemon closing
    /// the connection, is an error; the client is unusable afterwards.
    pub fn on_readable(&mut self) -> Result<usize> {
        if self.closed {
            return Err(Error::Io(io::ErrorKind::NotConnected.into()));
        }
        let mut added = 0;
        loop {
            let (msg, blob) = {
                let mut src = &*self.stream;
                match self.reader.read_frame_nonblocking(&mut src, &CLIENT_LIMITS) {
                    Ok(Some(frame)) => {
                        let msg = decode::<ServerMessage>(frame.encoding, frame.payload)
                            .map_err(|e| Error::Other(format!("undecodable message from the daemon: {e}")))?;
                        (msg, frame.blob)
                    }
                    Ok(None) => {
                        self.closed = true;
                        return Err(Error::Io(io::Error::new(
                            io::ErrorKind::ConnectionAborted,
                            "the daemon closed the connection",
                        )));
                    }
                    Err(FrameError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => return Ok(added),
                    Err(FrameError::Io(e)) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(FrameError::Io(e)) => {
                        self.closed = true;
                        return Err(e.into());
                    }
                    Err(FrameError::Protocol(m)) => {
                        self.closed = true;
                        return Err(Error::Other(format!("protocol error: {m}")));
                    }
                }
            };
            let incoming = match msg {
                ServerMessage::Response { id, reply } => {
                    let (reply, frame) = self.attach(reply, blob);
                    Incoming::Response { id, result: Ok(reply), frame }
                }
                ServerMessage::Error { id, error } => {
                    Incoming::Response { id, result: Err(error), frame: None }
                }
                ServerMessage::Event { subscription, seq, event } => {
                    let frame = match &event {
                        Event::Frame(info) => self.pixels(info.clone(), blob),
                        _ => None,
                    };
                    Incoming::Event { subscription, seq, event, frame }
                }
                ServerMessage::Fatal { error } => {
                    self.closed = true;
                    return Err(error.into_error());
                }
                ServerMessage::HelloOk(_) => continue,
            };
            self.ready.push_back(incoming);
            added += 1;
        }
    }

    fn pixels(&mut self, info: FrameInfo, blob: Option<Arc<[u8]>>) -> Option<FrameView> {
        if info.data == crate::proto::FrameData::None {
            return None;
        }
        view(&mut self.maps, info, blob).ok()
    }

    fn attach(&mut self, reply: Reply, blob: Option<Arc<[u8]>>) -> (Reply, Option<FrameView>) {
        match reply {
            Reply::Frame(info) => {
                let frame = self.pixels(info.clone(), blob);
                (Reply::Frame(info), frame)
            }
            Reply::Observation(observation) => {
                let frame = observation.frame.clone().and_then(|info| self.pixels(info, blob));
                (Reply::Observation(observation), frame)
            }
            other => (other, None),
        }
    }

    /// The next decoded answer or event, if any.
    pub fn next_message(&mut self) -> Option<Incoming> {
        self.ready.pop_front()
    }

    /// For programs without an event loop: block in `poll(2)` until the socket is ready or
    /// `timeout` passes, then write and read whatever can be. Returns how many messages
    /// became available.
    pub fn wait(&mut self, timeout: Option<Duration>) -> Result<usize> {
        if !self.ready.is_empty() {
            return Ok(0);
        }
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            let ms = match deadline {
                Some(d) => {
                    d.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128) as i32
                }
                None => -1,
            };
            let mut fd = libc::pollfd { fd: self.stream.fd(), events: self.poll_events(), revents: 0 };
            // SAFETY: one valid pollfd for a descriptor this client owns.
            let rc = unsafe { libc::poll(&mut fd, 1, ms) };
            if rc < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e.into());
            }
            if fd.revents & libc::POLLOUT != 0 {
                self.on_writable()?;
            }
            let mut added = 0;
            if fd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                added = self.on_readable()?;
            }
            if added > 0 || rc == 0 || ms == 0 {
                return Ok(added);
            }
        }
    }

    /// Submit `call` and drive the connection until its answer arrives, queueing any events
    /// that come first. A convenience for mixing a few synchronous calls into an event-driven
    /// program; it blocks.
    pub fn call(&mut self, call: Call, timeout: Duration) -> Result<(Reply, Option<FrameView>)> {
        let id = self.submit(call)?;
        let deadline = Instant::now() + timeout;
        let mut held = VecDeque::new();
        let result = loop {
            if let Some(pos) =
                self.ready.iter().position(|m| matches!(m, Incoming::Response { id: got, .. } if *got == id))
            {
                let Some(Incoming::Response { result, frame, .. }) = self.ready.remove(pos) else {
                    unreachable!()
                };
                break result.map(|reply| (reply, frame)).map_err(WireError::into_error);
            }
            held.extend(self.ready.drain(..));
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err(Error::Timeout(timeout, format!("waiting for request {id}")));
            }
            self.wait(Some(left))?;
        };
        // Whatever arrived meanwhile stays available, in order.
        held.extend(self.ready.drain(..));
        self.ready = held;
        result
    }
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor owned by the caller.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
