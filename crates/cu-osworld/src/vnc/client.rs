//! A VNC connection that keeps a local copy of the remote framebuffer current.
//!
//! [`VncClient`] owns one background thread. The thread connects, asks for the whole screen
//! once and from then on for incremental updates, and applies every update to a framebuffer
//! in memory. Readers never talk to the server for pixels: [`VncClient::frame`] hands out the
//! local copy.
//!
//! # Damage
//!
//! Every update is compared with what is already there (servers resend unchanged pixels).
//! Only a real difference advances [`VncClient::sequence`], records the time, and adds the
//! changed bounding rectangle to a short history ([`VncClient::damage_since`]). Two frames
//! with the same sequence are pixel-identical.
//!
//! # Freshness
//!
//! A VNC server answers an incremental request only when something changed, and QEMU looks
//! at its display on a timer that backs off from 30 ms to 3 s while nothing happens. "No
//! update arrived" therefore says nothing by itself. The client turns it into a statement by
//! *probing*: a non-incremental request for a single pixel, which the server must answer at
//! its next refresh together with all damage found by that refresh, preceded (on QEMU) by a
//! no-op message that resets the refresh timer to its 30 ms base. When the answer to a probe
//! sent at time `t` has arrived, the local framebuffer is known to include everything the
//! server had seen by `t`. `frame`, `wait_stable` and `wait_change` probe as needed; a probe
//! costs 22 bytes out and about 80 bytes back.

use std::collections::VecDeque;
use std::io::{self, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cu_core::{Error, Frame, PixelFormat, Rect, Result};

use super::proto::{self, ServerMessage, Update};

/// How recently the framebuffer must have been confirmed current for [`VncClient::frame`] to
/// return without waiting for a probe. Polling callers stay inside this window and never block.
pub const HOT_WINDOW: Duration = Duration::from_millis(100);
/// Minimum spacing of probes while something is polling or waiting.
const PROBE_SPACING: Duration = Duration::from_millis(8);
/// How long `frame` waits for a probe to be answered before serving what it has.
const SYNC_TIMEOUT: Duration = Duration::from_millis(400);
/// How long `frame` and input wait for a connection before failing: restoring the VM from
/// its snapshot takes 3 to 11 s.
const CONNECT_WAIT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const RECONNECT_DELAY: Duration = Duration::from_millis(200);
/// Probes cycle through this many pixels along the bottom row, one 16-pixel tile apart, so the
/// answer to one probe is not mistaken for the answer to the next.
const PROBE_SLOTS: u32 = 8;
const HISTORY: usize = 64;

const ENCODINGS: [i32; 3] = [proto::ENCODING_RAW, proto::ENCODING_DESKTOP_SIZE, proto::ENCODING_LED_STATE];

/// A rectangle in framebuffer pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Area {
    x0: u32,
    y0: u32,
    /// Exclusive.
    x1: u32,
    y1: u32,
}

impl Area {
    fn union(self, o: Area) -> Area {
        Area { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }

    fn rect(self) -> Rect {
        Rect::new(
            f64::from(self.x0),
            f64::from(self.y0),
            f64::from(self.x1 - self.x0),
            f64::from(self.y1 - self.y0),
        )
    }
}

/// The most recent change to the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Damage {
    /// The framebuffer's sequence number; it advances only when pixels change.
    pub sequence: u64,
    /// How long ago the last change arrived; `None` before the first frame.
    pub age: Option<Duration>,
    /// Bounding rectangle of the last change, in screen points.
    pub rect: Option<Rect>,
}

/// What [`VncClient::wait_stable`] saw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settle {
    /// True if the screen went `quiet` without a change; false if `max` ran out first (or the
    /// connection was down).
    pub stable: bool,
    /// The sequence number at return.
    pub sequence: u64,
    /// How long the call took.
    pub waited: Duration,
    /// How many updates changed pixels during the call.
    pub changes: u64,
    /// Bounding rectangle of everything that changed during the call.
    pub damage: Option<Rect>,
}

#[derive(Debug)]
struct State {
    width: u32,
    height: u32,
    /// `width * height` pixels, `B G R 255`, tightly packed.
    pixels: Vec<u8>,
    /// The framebuffer has been filled at its current size.
    have_frame: bool,
    /// A connection came up with a different screen size; the next frame is a change even if
    /// it happens to be blank.
    new_size: bool,
    connected: bool,
    qemu: bool,
    connections: u64,
    last_error: Option<String>,
    sequence: u64,
    changed_at: Option<Instant>,
    history: VecDeque<(u64, Area)>,
    /// An immutable copy of `pixels` as of the sequence it is stored with.
    snapshot: Option<(u64, Arc<[u8]>)>,
    /// Unanswered probes: when each was sent and the pixel it asked for.
    probes: VecDeque<(Instant, (u32, u32))>,
    probe_count: u32,
    last_probe: Option<Instant>,
    /// Send time of the newest answered probe.
    fresh_at: Option<Instant>,
}

struct Shared {
    addr: String,
    state: Mutex<State>,
    changed: Condvar,
    writer: Mutex<Option<TcpStream>>,
    stop: AtomicBool,
}

/// A live view of a VNC server's screen, and a channel for input events to it.
pub struct VncClient {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for VncClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VncClient").field("addr", &self.shared.addr).finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.pixels.clear();
        self.pixels.resize(width as usize * height as usize * 4, 0);
        self.pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
        self.have_frame = false;
        self.snapshot = None;
        self.probes.clear();
        self.fresh_at = None;
    }

    fn record_change(&mut self, area: Area, now: Instant) {
        self.sequence += 1;
        self.changed_at = Some(now);
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back((self.sequence, area));
    }

    fn full(&self) -> Area {
        Area { x0: 0, y0: 0, x1: self.width, y1: self.height }
    }

    /// Apply one update message. Returns whether the framebuffer changed size.
    fn apply(&mut self, update: &mut Update, now: Instant) -> bool {
        // The server leaves the fourth byte undefined; frames promise an opaque alpha.
        update.pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
        let mut damage: Option<Area> = None;
        let mut resized = false;
        let mut painted = false;
        for rect in &update.rects {
            let (x, y, w, h) = (u32::from(rect.x), u32::from(rect.y), u32::from(rect.w), u32::from(rect.h));
            match rect.encoding {
                proto::ENCODING_DESKTOP_SIZE => {
                    if (w, h) != (self.width, self.height) {
                        self.resize(w, h);
                        damage = Some(self.full());
                        resized = true;
                    }
                }
                proto::ENCODING_RAW => {
                    painted = true;
                    // Clip to the framebuffer: a rectangle from before a resize may overhang.
                    let cols = w.min(self.width.saturating_sub(x)) as usize;
                    let rows = h.min(self.height.saturating_sub(y));
                    if cols == 0 {
                        continue;
                    }
                    for row in 0..rows {
                        let from = rect.offset + row as usize * w as usize * 4;
                        let src = &update.pixels[from..from + cols * 4];
                        let to = ((y + row) as usize * self.width as usize + x as usize) * 4;
                        let dst = &mut self.pixels[to..to + cols * 4];
                        if src == dst {
                            continue;
                        }
                        let first = src.iter().zip(dst.iter()).position(|(a, b)| a != b).unwrap_or(0) / 4;
                        let last =
                            src.iter().zip(dst.iter()).rposition(|(a, b)| a != b).unwrap_or(cols * 4 - 1) / 4;
                        let changed_bytes = first * 4..(last + 1) * 4;
                        dst[changed_bytes.clone()].copy_from_slice(&src[changed_bytes]);
                        let changed = Area {
                            x0: x + first as u32,
                            y0: y + row,
                            x1: x + last as u32 + 1,
                            y1: y + row + 1,
                        };
                        damage = Some(damage.map_or(changed, |d| d.union(changed)));
                    }
                    // Which probes does this rectangle answer?
                    let covers = |&(_, (px, py)): &(Instant, (u32, u32))| {
                        px >= x && px < x + w && py >= y && py < y + h
                    };
                    if let Some(newest) = self.probes.iter().filter(|p| covers(p)).map(|p| p.0).max() {
                        self.fresh_at = Some(self.fresh_at.map_or(newest, |f| f.max(newest)));
                        self.probes.retain(|p| !covers(p));
                    }
                }
                _ => {}
            }
        }
        if painted && !resized {
            self.have_frame = true;
            if std::mem::take(&mut self.new_size) {
                damage = Some(self.full());
            }
        }
        if let Some(area) = damage {
            self.record_change(area, now);
        }
        resized
    }

    fn damage_since(&self, sequence: u64) -> Option<Area> {
        if sequence >= self.sequence {
            return None;
        }
        // Changes older than the history are not known individually: report the whole screen.
        match self.history.front() {
            Some(&(oldest, _)) if oldest <= sequence + 1 => {
                self.history.iter().filter(|(s, _)| *s > sequence).map(|(_, a)| *a).reduce(Area::union)
            }
            _ => Some(self.full()),
        }
    }
}

impl Shared {
    fn send(&self, bytes: &[u8]) -> io::Result<()> {
        match lock(&self.writer).as_mut() {
            Some(stream) => stream.write_all(bytes),
            None => Err(io::Error::new(io::ErrorKind::NotConnected, "VNC connection is down")),
        }
    }

    /// Send a probe unless one went out within `spacing`.
    fn probe(&self, state: &mut State, spacing: Duration) {
        let now = Instant::now();
        if !state.connected || state.last_probe.is_some_and(|t| now.duration_since(t) < spacing) {
            return;
        }
        let slot = state.probe_count % PROBE_SLOTS;
        state.probe_count = state.probe_count.wrapping_add(1);
        let pixel =
            ((state.width.saturating_sub(1)).saturating_sub(16 * slot), state.height.saturating_sub(1));
        let mut message = [0u8; 22];
        let request = proto::update_request(false, pixel.0 as u16, pixel.1 as u16, 1, 1);
        let bytes: &[u8] = if state.qemu {
            message[..12].copy_from_slice(&proto::qemu_kick());
            message[12..].copy_from_slice(&request);
            &message
        } else {
            &request
        };
        if self.send(bytes).is_ok() {
            state.last_probe = Some(now);
            if state.probes.len() == 4 * PROBE_SLOTS as usize {
                state.probes.pop_front();
            }
            state.probes.push_back((now, pixel));
        }
    }

    fn sleep_unless_stopped(&self, total: Duration) {
        let until = Instant::now() + total;
        while !self.stop.load(Ordering::Relaxed) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn run(&self) {
        while !self.stop.load(Ordering::Relaxed) {
            let error = self.session().err();
            *lock(&self.writer) = None;
            {
                let mut state = lock(&self.state);
                state.connected = false;
                state.probes.clear();
                state.fresh_at = None;
                if let Some(e) = error {
                    state.last_error = Some(e.to_string());
                }
            }
            self.changed.notify_all();
            self.sleep_unless_stopped(RECONNECT_DELAY);
        }
    }

    fn session(&self) -> io::Result<()> {
        let addr = self
            .addr
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "VNC address did not resolve"))?;
        let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        let init = proto::handshake(&mut stream, &ENCODINGS)?;
        stream.set_read_timeout(None)?;
        let (width, height) = (u32::from(init.width), u32::from(init.height));
        *lock(&self.writer) = Some(stream.try_clone()?);
        {
            let mut state = lock(&self.state);
            if (state.width, state.height) != (width, height) {
                // Counted as a change when the first frame at this size arrives.
                state.resize(width, height);
                state.new_size = true;
            }
            state.qemu = init.name.starts_with("QEMU");
            state.connected = true;
            state.connections += 1;
            state.last_error = None;
            // The full-screen request below doubles as the first probe.
            let now = Instant::now();
            state.last_probe = Some(now);
            state.probes.push_back((now, (width.saturating_sub(1), height.saturating_sub(1))));
        }
        self.changed.notify_all();
        self.send(&proto::update_request(false, 0, 0, init.width, init.height))?;

        let mut reader = BufReader::with_capacity(64 * 1024, stream);
        let mut update = Update::default();
        loop {
            let mut kind = [0u8; 1];
            reader.read_exact(&mut kind)?;
            if self.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            if proto::read_message(&mut reader, kind[0], &mut update)? != ServerMessage::Update {
                continue;
            }
            let (resized, width, height) = {
                let mut state = lock(&self.state);
                let resized = state.apply(&mut update, Instant::now());
                (resized, state.width as u16, state.height as u16)
            };
            self.changed.notify_all();
            // One request is answered by at most one update, so ask again after each.
            self.send(&proto::update_request(!resized, 0, 0, width, height))?;
        }
    }
}

impl VncClient {
    /// Start a client for the server at `addr` (`host:port`) without waiting for it. The
    /// background thread connects, and reconnects whenever the connection drops.
    pub fn spawn(addr: &str) -> Arc<VncClient> {
        let shared = Arc::new(Shared {
            addr: addr.to_string(),
            state: Mutex::new(State {
                width: 0,
                height: 0,
                pixels: Vec::new(),
                have_frame: false,
                new_size: false,
                connected: false,
                qemu: false,
                connections: 0,
                last_error: None,
                sequence: 0,
                changed_at: None,
                history: VecDeque::with_capacity(HISTORY),
                snapshot: None,
                probes: VecDeque::new(),
                probe_count: 0,
                last_probe: None,
                fresh_at: None,
            }),
            changed: Condvar::new(),
            writer: Mutex::new(None),
            stop: AtomicBool::new(false),
        });
        let runner = shared.clone();
        let thread = std::thread::Builder::new()
            .name("cu-osworld-vnc".into())
            .spawn(move || runner.run())
            .expect("spawning the VNC reader thread");
        Arc::new(VncClient { shared, thread: Mutex::new(Some(thread)) })
    }

    /// [`spawn`](Self::spawn), then wait up to `timeout` for the first complete frame.
    pub fn connect(addr: &str, timeout: Duration) -> Result<Arc<VncClient>> {
        let client = Self::spawn(addr);
        let deadline = Instant::now() + timeout;
        let mut state = lock(&client.shared.state);
        while !(state.connected && state.have_frame) {
            let now = Instant::now();
            if now >= deadline {
                let why = state.last_error.clone().unwrap_or_else(|| "no frame received".into());
                return Err(Error::other(format!("VNC server at {addr} is not usable: {why}")));
            }
            state = wait(&client.shared.changed, state, deadline - now);
        }
        drop(state);
        Ok(client)
    }

    /// The server address this client was started with.
    pub fn addr(&self) -> &str {
        &self.shared.addr
    }

    /// Wait until a connection is up (it may be mid-reconnect). Returns whether one is.
    pub fn wait_connected(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = lock(&self.shared.state);
        while !state.connected {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            state = wait(&self.shared.changed, state, deadline - now);
        }
        true
    }

    /// How long callers should be prepared to wait for a reconnect.
    pub const RECONNECT_PATIENCE: Duration = CONNECT_WAIT;

    /// Whether a connection is currently up.
    pub fn is_connected(&self) -> bool {
        lock(&self.shared.state).connected
    }

    /// How many times a connection has been established (1 after the first, more after
    /// reconnects).
    pub fn connections(&self) -> u64 {
        lock(&self.shared.state).connections
    }

    /// The framebuffer size in pixels, once known.
    pub fn size(&self) -> Option<(u32, u32)> {
        let state = lock(&self.shared.state);
        (state.width > 0 && state.height > 0).then_some((state.width, state.height))
    }

    /// The framebuffer's sequence number: 0 before the first frame, then advancing by one for
    /// every update that changed at least one pixel (or the screen size).
    pub fn sequence(&self) -> u64 {
        lock(&self.shared.state).sequence
    }

    /// The most recent change.
    pub fn damage(&self) -> Damage {
        let state = lock(&self.shared.state);
        Damage {
            sequence: state.sequence,
            age: state.changed_at.map(|t| t.elapsed()),
            rect: state.history.back().map(|(_, a)| a.rect()),
        }
    }

    /// The bounding rectangle of everything that changed after `sequence`; `None` if nothing
    /// did. Changes older than the last 64 are reported as the whole screen.
    pub fn damage_since(&self, sequence: u64) -> Option<Rect> {
        lock(&self.shared.state).damage_since(sequence).map(Area::rect)
    }

    /// Send raw client messages (whole messages only), e.g. from [`proto::key_event`].
    pub fn send(&self, bytes: &[u8]) -> Result<()> {
        self.shared.send(bytes).map_err(|e| Error::other(format!("VNC send failed: {e}")))
    }

    /// The current screen as a frame (`Bgra8`, one pixel per point, origin at the top left).
    ///
    /// The frame is the local framebuffer; its `sequence` is [`sequence`](Self::sequence), and
    /// frames with equal sequences share one pixel buffer. If the framebuffer has not been
    /// confirmed current within `max_age` (at least [`HOT_WINDOW`]), this first waits for a
    /// probe to be answered — a few milliseconds on QEMU. A caller that polls more often
    /// than that never waits. Fails only if no connection can be had for several seconds.
    pub fn frame(&self, max_age: Duration) -> Result<Frame> {
        let called = Instant::now();
        let tolerance = max_age.max(HOT_WINDOW);
        let mut state = lock(&self.shared.state);
        loop {
            let waited = called.elapsed();
            if state.connected && state.have_frame {
                let fresh = state.fresh_at.is_some_and(|f| f + tolerance >= called);
                if fresh || waited > SYNC_TIMEOUT {
                    break;
                }
            } else if waited > CONNECT_WAIT {
                let why = state.last_error.clone().unwrap_or_else(|| "no frame received yet".into());
                return Err(Error::other(format!(
                    "VNC server at {} is not connected: {why}",
                    self.shared.addr
                )));
            }
            self.shared.probe(&mut state, PROBE_SPACING);
            state = wait(&self.shared.changed, state, Duration::from_millis(4));
        }
        // Keep the server refreshing at its base rate for whoever is polling.
        self.shared.probe(&mut state, PROBE_SPACING);
        let data = match &state.snapshot {
            Some((sequence, data)) if *sequence == state.sequence => data.clone(),
            _ => {
                let data: Arc<[u8]> = Arc::from(&state.pixels[..]);
                state.snapshot = Some((state.sequence, data.clone()));
                data
            }
        };
        let (width, height) = (state.width, state.height);
        let mut frame = Frame::new(
            width,
            height,
            width as usize * 4,
            PixelFormat::Bgra8,
            Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
            data,
        );
        frame.sequence = state.sequence;
        Ok(frame)
    }

    /// Wait until the screen has not changed for `quiet`, or until `max` has passed.
    ///
    /// The quiet period is counted from the later of the call and the last change, and is
    /// only accepted once a probe sent after it ended has been answered, so a change the
    /// server had not reported yet cannot slip through. On QEMU that costs up to one refresh
    /// (30 ms) on top of `quiet`.
    pub fn wait_stable(&self, quiet: Duration, max: Duration) -> Settle {
        let start = Instant::now();
        let mut state = lock(&self.shared.state);
        let first = state.sequence;
        let stable = loop {
            let base = state.changed_at.map_or(start, |t| t.max(start));
            if state.connected && state.have_frame && state.fresh_at.is_some_and(|f| f >= base + quiet) {
                break true;
            }
            if start.elapsed() >= max {
                break false;
            }
            self.shared.probe(&mut state, PROBE_SPACING);
            state = wait(&self.shared.changed, state, Duration::from_millis(4));
        };
        Settle {
            stable,
            sequence: state.sequence,
            waited: start.elapsed(),
            changes: state.sequence - first,
            damage: state.damage_since(first).map(Area::rect),
        }
    }

    /// Wait until the sequence number differs from `since` (pass [`sequence`](Self::sequence)
    /// as read before the action whose effect is awaited). Returns the change, or `None` if
    /// `max` passed without one.
    pub fn wait_change(&self, since: u64, max: Duration) -> Option<Damage> {
        let start = Instant::now();
        let mut state = lock(&self.shared.state);
        while state.sequence == since {
            if start.elapsed() >= max {
                return None;
            }
            self.shared.probe(&mut state, PROBE_SPACING);
            state = wait(&self.shared.changed, state, Duration::from_millis(4));
        }
        Some(Damage {
            sequence: state.sequence,
            age: state.changed_at.map(|t| t.elapsed()),
            rect: state.damage_since(since).map(Area::rect),
        })
    }
}

fn wait<'a>(cond: &Condvar, guard: MutexGuard<'a, State>, timeout: Duration) -> MutexGuard<'a, State> {
    cond.wait_timeout(guard, timeout).unwrap_or_else(|e| e.into_inner()).0
}

impl Drop for VncClient {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(stream) = lock(&self.shared.writer).as_ref() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(thread) = lock(&self.thread).take() {
            let _ = thread.join();
        }
    }
}
