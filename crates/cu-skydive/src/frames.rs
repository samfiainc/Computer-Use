//! Bounded, platform-free frame encoding and delivery.
//!
//! A host supplies captured [`Frame`] values; this module never captures the screen itself.
//! [`LatestFrameSlot`] holds at most one frame, and [`FrameWorker`] encodes and sends the newest
//! available frame without creating an intermediate command queue.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use cu_core::{Frame, Rect};
use cu_image::{EncodeOptions, Encoder, Fit};

use crate::{Error, ProviderCommand, RealtimeConnection, Result};

const JPEG_QUALITY: u8 = 80;

/// An owned JPEG frame ready for a realtime provider.
///
/// Both representations contain the same JPEG. `jpeg_base64` uses the standard padded alphabet
/// and has no data-URL prefix. Dimensions describe the encoded image, after any downscaling, and
/// `sequence` is copied from the source [`Frame`].
#[derive(Clone, PartialEq)]
pub struct FramePacket {
    /// Complete JPEG file bytes.
    pub jpeg: Vec<u8>,
    /// The same JPEG as standard padded base64, without a data-URL prefix.
    pub jpeg_base64: String,
    /// Encoded image width in pixels.
    pub width: u32,
    /// Encoded image height in pixels.
    pub height: u32,
    /// Capture backend sequence associated with this image.
    pub sequence: u64,
    /// Global logical rectangle represented by the encoded image.
    pub bounds: Rect,
}

impl FramePacket {
    /// Convert this packet into the provider's image command without cloning the base64 payload.
    pub fn into_command(self) -> ProviderCommand {
        ProviderCommand::Image {
            jpeg_base64: self.jpeg_base64,
            width: self.width,
            height: self.height,
            sequence: self.sequence,
            bounds: self.bounds,
        }
    }
}

impl From<FramePacket> for ProviderCommand {
    fn from(packet: FramePacket) -> Self {
        packet.into_command()
    }
}

impl fmt::Debug for FramePacket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FramePacket")
            .field("jpeg_bytes", &self.jpeg.len())
            .field("base64_bytes", &self.jpeg_base64.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("sequence", &self.sequence)
            .field("bounds", &self.bounds)
            .finish()
    }
}

/// A reusable JPEG encoder for supplied frames.
///
/// The default is JPEG quality 80 with [`Fit::POINTS`], which undoes Retina backing scale and
/// makes encoded image coordinates correspond to point offsets. The underlying
/// [`cu_image::Encoder`] retains its scratch buffers across calls. Returned packets own their
/// payloads, so they remain valid when this encoder is reused.
#[derive(Debug)]
pub struct FrameEncoder {
    encoder: Encoder,
    options: EncodeOptions,
}

impl Default for FrameEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameEncoder {
    /// Create a quality-80 JPEG encoder using [`Fit::POINTS`].
    pub fn new() -> Self {
        Self::with_fit(Fit::POINTS)
    }

    /// Create a quality-80 JPEG encoder with a different size policy.
    ///
    /// For example, [`Fit::CLAUDE`] can be appropriate when the selected provider has a fixed
    /// vision-pixel budget rather than a preference for point-resolution images.
    pub fn with_fit(fit: Fit) -> Self {
        Self { encoder: Encoder::new(), options: EncodeOptions::jpeg(JPEG_QUALITY).with_fit(fit) }
    }

    /// Encode one supplied frame into an owned JPEG/base64 packet.
    ///
    /// Equal sequence numbers are not filtered here; use [`FrameWorker`] when duplicate capture
    /// sequences should be suppressed automatically.
    pub fn encode(&mut self, frame: &Frame) -> Result<FramePacket> {
        let (jpeg_base64, width, height) = {
            let encoded = self.encoder.encode_base64(frame, &self.options)?;
            (encoded.text.to_owned(), encoded.info.width, encoded.info.height)
        };
        let jpeg = self.encoder.bytes().to_vec();
        Ok(FramePacket { jpeg, jpeg_base64, width, height, sequence: frame.sequence, bounds: frame.bounds })
    }
}

#[derive(Default)]
struct SlotState {
    latest: Option<Frame>,
    closed: bool,
}

/// A blocking, newest-wins frame slot with capacity one.
///
/// Producers replace an unconsumed frame instead of accumulating a queue. Consumers can use
/// [`take`](Self::take) to sleep until a frame arrives or [`close`](Self::close) is called.
/// Closing wakes every waiter, discards any unconsumed frame, and rejects later pushes. All
/// cloneable handles refer to the same slot.
pub struct LatestFrameSlot {
    state: Mutex<SlotState>,
    ready: Condvar,
}

impl Default for LatestFrameSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl LatestFrameSlot {
    /// Create an empty, open slot.
    pub fn new() -> Self {
        Self { state: Mutex::new(SlotState::default()), ready: Condvar::new() }
    }

    /// Publish a frame, returning `Ok(true)` if an unconsumed frame was replaced.
    ///
    /// Returns [`Error::Disconnected`] if the slot is closed. This method never blocks on an
    /// encoder or provider and never grows beyond one stored frame.
    pub fn push(&self, frame: Frame) -> Result<bool> {
        let mut state = lock(&self.state);
        if state.closed {
            return Err(Error::Disconnected);
        }
        let replaced = state.latest.replace(frame).is_some();
        drop(state);
        self.ready.notify_one();
        Ok(replaced)
    }

    /// Take the newest frame, waiting while the slot is empty.
    ///
    /// Returns `None` once closed. A frame replaced while waiting is never returned; only the
    /// latest one is observed.
    pub fn take(&self) -> Option<Frame> {
        let mut state = lock(&self.state);
        loop {
            if state.closed {
                state.latest = None;
                return None;
            }
            if let Some(frame) = state.latest.take() {
                return Some(frame);
            }
            state = self.ready.wait(state).unwrap_or_else(|error| error.into_inner());
        }
    }

    /// Take the currently stored frame without waiting.
    ///
    /// Returns `None` when empty or closed. Closing discards any frame that was not yet taken.
    pub fn try_take(&self) -> Option<Frame> {
        let mut state = lock(&self.state);
        if state.closed {
            state.latest = None;
            return None;
        }
        state.latest.take()
    }

    /// Close the slot, discard an unconsumed frame, and wake all blocked consumers.
    ///
    /// This operation is idempotent. A consumer that already took a frame may finish handling it.
    pub fn close(&self) {
        let mut state = lock(&self.state);
        state.closed = true;
        state.latest = None;
        drop(state);
        self.ready.notify_all();
    }

    /// Whether [`close`](Self::close) has been called.
    pub fn is_closed(&self) -> bool {
        lock(&self.state).closed
    }

    /// Whether no frame is currently waiting to be taken.
    pub fn is_empty(&self) -> bool {
        lock(&self.state).latest.is_none()
    }

    /// Number of stored frames, always zero or one.
    pub fn len(&self) -> usize {
        usize::from(!self.is_empty())
    }
}

impl fmt::Debug for LatestFrameSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = lock(&self.state);
        f.debug_struct("LatestFrameSlot")
            .field("occupied", &state.latest.is_some())
            .field("closed", &state.closed)
            .finish()
    }
}

/// A bounded snapshot of frame-worker counters.
///
/// Counters cover the entire worker lifetime. There is no event history or growable statistics
/// collection. A snapshot can be internally inconsistent by one operation while the worker is
/// running because counters are sampled independently.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameWorkerStats {
    /// Frames successfully published to the worker's slot.
    pub published: u64,
    /// Published frames that replaced an older, unconsumed frame.
    pub coalesced: u64,
    /// Frames skipped because their sequence equalled the last successfully sent sequence.
    pub duplicates: u64,
    /// Frames encoded successfully, including frames whose provider send later failed.
    pub encoded: u64,
    /// Image commands accepted by the provider connection.
    pub sent: u64,
    /// Frames that could not be encoded.
    pub encode_errors: u64,
    /// Image commands rejected by the provider connection.
    pub send_errors: u64,
}

#[derive(Default)]
struct StatsCounters {
    published: AtomicU64,
    coalesced: AtomicU64,
    duplicates: AtomicU64,
    encoded: AtomicU64,
    sent: AtomicU64,
    encode_errors: AtomicU64,
    send_errors: AtomicU64,
}

impl StatsCounters {
    fn snapshot(&self) -> FrameWorkerStats {
        FrameWorkerStats {
            published: self.published.load(Ordering::Relaxed),
            coalesced: self.coalesced.load(Ordering::Relaxed),
            duplicates: self.duplicates.load(Ordering::Relaxed),
            encoded: self.encoded.load(Ordering::Relaxed),
            sent: self.sent.load(Ordering::Relaxed),
            encode_errors: self.encode_errors.load(Ordering::Relaxed),
            send_errors: self.send_errors.load(Ordering::Relaxed),
        }
    }
}

/// A dedicated encoder/sender thread fed by a capacity-one [`LatestFrameSlot`].
///
/// The worker coalesces frames that arrive during encoding, suppresses a frame whose sequence
/// equals the last successfully sent sequence, and calls [`RealtimeConnection::send`] directly.
/// It therefore adds no unbounded frame or provider-command queue. Encode and send failures are
/// counted and the worker continues with the next supplied frame.
///
/// Dropping the worker closes its slot and joins the thread. As with `LatestFrameSlot::close`, an
/// already-running encode/send may finish, but no queued backlog remains.
pub struct FrameWorker {
    slot: Arc<LatestFrameSlot>,
    stats: Arc<StatsCounters>,
    thread: Option<JoinHandle<()>>,
}

impl FrameWorker {
    /// Start a worker using quality-80 JPEG and [`Fit::POINTS`].
    ///
    /// This does not access the screen; frames must be supplied with [`submit`](Self::submit).
    pub fn spawn(connection: Arc<dyn RealtimeConnection>) -> Result<Self> {
        Self::spawn_with_encoder(connection, FrameEncoder::new())
    }

    /// Start a worker using quality-80 JPEG and the supplied size policy.
    pub fn spawn_with_fit(connection: Arc<dyn RealtimeConnection>, fit: Fit) -> Result<Self> {
        Self::spawn_with_encoder(connection, FrameEncoder::with_fit(fit))
    }

    /// Start a worker with an existing encoder, preserving any warmed scratch buffers.
    pub fn spawn_with_encoder(
        connection: Arc<dyn RealtimeConnection>,
        mut encoder: FrameEncoder,
    ) -> Result<Self> {
        let slot = Arc::new(LatestFrameSlot::new());
        let stats = Arc::new(StatsCounters::default());
        let worker_slot = Arc::clone(&slot);
        let worker_stats = Arc::clone(&stats);
        let thread = std::thread::Builder::new().name("skydive-frames".into()).spawn(move || {
            let mut last_sent_sequence = None;
            while let Some(frame) = worker_slot.take() {
                if last_sent_sequence == Some(frame.sequence) {
                    worker_stats.duplicates.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                let packet = match encoder.encode(&frame) {
                    Ok(packet) => packet,
                    Err(_) => {
                        worker_stats.encode_errors.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                };
                worker_stats.encoded.fetch_add(1, Ordering::Relaxed);
                if worker_slot.is_closed() {
                    break;
                }
                match connection.send(packet.into_command()) {
                    Ok(()) => {
                        last_sent_sequence = Some(frame.sequence);
                        worker_stats.sent.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(_) => {
                        worker_stats.send_errors.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        })?;
        Ok(Self { slot, stats, thread: Some(thread) })
    }

    /// Supply a frame to the worker.
    ///
    /// Returns [`Error::Disconnected`] after closure. At most one unsubmitted-to-provider frame is
    /// retained; a newer frame replaces it. Sequence deduplication happens on the worker thread.
    pub fn submit(&self, frame: Frame) -> Result<()> {
        let replaced = self.slot.push(frame)?;
        self.stats.published.fetch_add(1, Ordering::Relaxed);
        if replaced {
            self.stats.coalesced.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Get a bounded counter snapshot.
    pub fn stats(&self) -> FrameWorkerStats {
        self.stats.snapshot()
    }

    /// Stop accepting frames, discard the pending frame, and wake the worker.
    ///
    /// This only signals shutdown; use [`shutdown`](Self::shutdown), or drop the worker, to join
    /// its thread. This method is idempotent.
    pub fn close(&self) {
        self.slot.close();
    }

    /// Close the slot and wait for the worker thread to finish.
    pub fn shutdown(mut self) {
        self.close();
        self.join();
    }

    fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

impl fmt::Debug for FrameWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FrameWorker")
            .field("slot", &self.slot)
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl Drop for FrameWorker {
    fn drop(&mut self) {
        self.close();
        self.join();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use cu_core::mock::MockComputer;
    use cu_core::Rect;

    use super::*;

    fn frame(width: u32, height: u32, points_width: f64, points_height: f64, sequence: u64) -> Frame {
        let mut frame =
            MockComputer::test_pattern(width, height, Rect::new(10.0, 20.0, points_width, points_height));
        frame.sequence = sequence;
        frame
    }

    #[test]
    fn encoder_returns_owned_matching_jpeg_and_base64() {
        let mut encoder = FrameEncoder::new();
        let packet = encoder.encode(&frame(8, 6, 4.0, 3.0, 41)).unwrap();
        assert_eq!((packet.width, packet.height, packet.sequence), (4, 3, 41));
        assert!(packet.jpeg.starts_with(&[0xff, 0xd8]));
        assert!(!packet.jpeg_base64.starts_with("data:"));
        assert_eq!(cu_image::base64::decode(&packet.jpeg_base64).unwrap(), packet.jpeg);

        // Reusing the encoder must not invalidate or alias the first packet.
        let first_base64 = packet.jpeg_base64.clone();
        let second = encoder.encode(&frame(4, 4, 4.0, 4.0, 42)).unwrap();
        assert_eq!((second.width, second.height), (4, 4));
        assert_eq!(packet.jpeg_base64, first_base64);
        assert_ne!(packet.sequence, second.sequence);
    }

    #[test]
    fn slot_replaces_unconsumed_frames_and_wakes_on_close() {
        let slot = Arc::new(LatestFrameSlot::new());
        assert!(!slot.push(frame(2, 2, 2.0, 2.0, 1)).unwrap());
        assert!(slot.push(frame(2, 2, 2.0, 2.0, 2)).unwrap());
        assert_eq!(slot.len(), 1);
        assert_eq!(slot.try_take().unwrap().sequence, 2);
        assert!(slot.is_empty());

        let waiter_slot = Arc::clone(&slot);
        let waiter = std::thread::spawn(move || waiter_slot.take());
        slot.push(frame(2, 2, 2.0, 2.0, 3)).unwrap();
        assert_eq!(waiter.join().unwrap().unwrap().sequence, 3);

        let waiter_slot = Arc::clone(&slot);
        let waiter = std::thread::spawn(move || waiter_slot.take());
        slot.close();
        assert!(waiter.join().unwrap().is_none());
        assert!(slot.is_closed());
        assert!(matches!(slot.push(frame(2, 2, 2.0, 2.0, 4)), Err(Error::Disconnected)));
    }

    #[derive(Default)]
    struct ConnectionState {
        latest: Option<ProviderCommand>,
        sends: usize,
    }

    #[derive(Default)]
    struct TestConnection {
        state: Mutex<ConnectionState>,
        changed: Condvar,
    }

    impl TestConnection {
        fn wait_for_sends(&self, count: usize) {
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut state = lock(&self.state);
            while state.sends < count {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(!remaining.is_zero(), "timed out waiting for image send");
                let (next, timeout) = self.changed.wait_timeout(state, remaining).unwrap();
                state = next;
                assert!(!timeout.timed_out() || state.sends >= count, "timed out waiting for image send");
            }
        }

        fn latest(&self) -> Option<ProviderCommand> {
            lock(&self.state).latest.clone()
        }
    }

    impl RealtimeConnection for TestConnection {
        fn send(&self, command: ProviderCommand) -> Result<()> {
            let mut state = lock(&self.state);
            state.latest = Some(command);
            state.sends += 1;
            drop(state);
            self.changed.notify_all();
            Ok(())
        }
    }

    #[test]
    fn worker_sends_images_and_skips_duplicate_sequences() {
        let connection = Arc::new(TestConnection::default());
        let worker = FrameWorker::spawn(connection.clone()).unwrap();
        worker.submit(frame(4, 4, 4.0, 4.0, 7)).unwrap();
        connection.wait_for_sends(1);
        match connection.latest().unwrap() {
            ProviderCommand::Image { jpeg_base64, width, height, sequence, bounds } => {
                assert!(!jpeg_base64.is_empty());
                assert_eq!((width, height, sequence), (4, 4, 7));
                assert_eq!(bounds, Rect::new(10.0, 20.0, 4.0, 4.0));
            }
            other => panic!("unexpected provider command: {other:?}"),
        }

        worker.submit(frame(4, 4, 4.0, 4.0, 7)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while worker.stats().duplicates != 1 {
            assert!(Instant::now() < deadline, "duplicate was not processed");
            std::thread::yield_now();
        }
        let stats = worker.stats();
        assert_eq!(stats.published, 2);
        assert_eq!(stats.sent, 1);
        assert_eq!(stats.encoded, 1);
        assert_eq!(stats.send_errors, 0);
        worker.shutdown();
    }
}
