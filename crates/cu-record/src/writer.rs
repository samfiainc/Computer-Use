//! Synchronous trajectory writer: assigns sequence numbers, hashes and deduplicates frames and
//! trees, encodes new frames, and appends records to a [`Sink`].
//!
//! [`RecordingBackend`](crate::RecordingBackend) drives one of these on a background thread;
//! use it directly to build trajectories programmatically (converters, tests, synthetic data).

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::UNIX_EPOCH;

use cu_core::{Frame, Tree};

use crate::codec::{FrameEncoder, QoiEncoder};
use crate::delta::{self, DeltaOptions, DELTA_CODEC};
use crate::error::{RecordError, Result};
use crate::event::{EndSummary, Event, EventKind, FrameRef, Header, TreeRef};
use crate::hash::ContentHash;
use crate::store::{open_writer, Sink, StoreWriter};
use crate::trajectory::Trajectory;

/// Counters kept while writing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteStats {
    pub events: u64,
    pub calls: u64,
    /// Frames passed to [`TrajectoryWriter::add_frame`], duplicates included.
    pub frames_referenced: u64,
    /// Unique frames written.
    pub frames_stored: u64,
    /// Encoded bytes of unique frames written.
    pub frame_bytes: u64,
    /// Raw (decoded) bytes of unique frames written, for compression ratios.
    pub frame_raw_bytes: u64,
    pub trees_stored: u64,
    pub tree_bytes: u64,
    pub dropped_frames: u64,
    /// Of `frames_stored`, how many were written as deltas against the previous frame.
    pub delta_frames: u64,
}

/// How a [`TrajectoryWriter`] encodes frames.
#[derive(Clone)]
pub struct WriterOptions {
    /// Codec for keyframes and for the changed tiles of delta frames.
    pub encoder: Arc<dyn FrameEncoder>,
    /// Store frames as deltas against the previous stored frame where that is smaller
    /// (see [`crate::delta`]). `None` stores every frame whole, as format 1.0 did.
    pub delta: Option<DeltaOptions>,
    /// Encode frames on this many worker threads. Records are still committed in order: an
    /// event is never written before the frames it references. 0 encodes on the calling thread.
    pub encode_threads: usize,
}

impl Default for WriterOptions {
    /// QOI, delta encoding on, no worker threads.
    fn default() -> Self {
        WriterOptions {
            encoder: Arc::new(QoiEncoder),
            delta: Some(DeltaOptions::default()),
            encode_threads: 0,
        }
    }
}

impl std::fmt::Debug for WriterOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriterOptions")
            .field("encoder", &self.encoder.name())
            .field("delta", &self.delta)
            .field("encode_threads", &self.encode_threads)
            .finish()
    }
}

type Job = Box<dyn FnOnce() + Send>;

/// A few threads that run encode jobs. Dropping it finishes queued jobs and joins the threads.
struct EncodePool {
    tx: Option<Sender<Job>>,
    workers: Vec<JoinHandle<()>>,
}

impl EncodePool {
    fn new(threads: usize) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        let mut workers = Vec::with_capacity(threads);
        for i in 0..threads {
            let rx = rx.clone();
            workers.push(std::thread::Builder::new().name(format!("cu-record-encode-{i}")).spawn(
                move || {
                    loop {
                        // Hold the lock only while waiting for a job, not while running it.
                        let job = rx.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        match job {
                            // A panicking encoder must not take the worker down with it; the job's
                            // result channel closes and the writer reports the failure.
                            Ok(job) => drop(std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))),
                            Err(_) => break,
                        }
                    }
                },
            )?);
        }
        Ok(EncodePool { tx: Some(tx), workers })
    }

    fn submit(&self, job: Job) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(job);
        }
    }
}

impl Drop for EncodePool {
    fn drop(&mut self) {
        self.tx = None;
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

/// How one frame is to be encoded.
enum Plan {
    Key,
    Delta { base: ContentHash, tiles: Vec<u32>, tile: u16 },
}

fn run_plan(frame: &Frame, plan: &Plan, encoder: &dyn FrameEncoder, out: &mut Vec<u8>) -> Result<()> {
    match plan {
        Plan::Key => encoder.encode(frame, out),
        Plan::Delta { base, tiles, tile } => delta::encode(frame, *base, tiles, *tile, encoder, out),
    }
}

/// A record waiting for its turn to be written.
enum Queued {
    Event(Vec<u8>),
    Frame { hash: ContentHash, delta: bool, result: Receiver<Result<Vec<u8>>> },
    Tree { hash: ContentHash, json: Vec<u8> },
}

/// Remembers the hashes of recently seen pixel buffers by identity, so the same shared
/// `Arc<[u8]>` (common with cached captures) is hashed once. Holding the `Arc` keeps its address
/// from being reused by a different buffer.
struct HashCache {
    entries: VecDeque<CacheEntry>,
}

struct CacheEntry {
    data: Arc<[u8]>,
    shape: (u32, u32, usize, cu_core::PixelFormat),
    hash: ContentHash,
}

impl HashCache {
    const CAP: usize = 4;

    fn hash(&mut self, f: &Frame) -> ContentHash {
        let shape = (f.width, f.height, f.stride, f.format);
        if let Some(e) = self.entries.iter().find(|e| Arc::ptr_eq(&e.data, &f.data) && e.shape == shape) {
            return e.hash;
        }
        let h = ContentHash::of_frame(f);
        if self.entries.len() == Self::CAP {
            self.entries.pop_front();
        }
        self.entries.push_back(CacheEntry { data: f.data.clone(), shape, hash: h });
        h
    }
}

/// Writes one trajectory. Records are appended immediately (buffered); call
/// [`finish`](Self::finish) to write the end marker and flush.
pub struct TrajectoryWriter {
    store: Box<dyn StoreWriter>,
    encoder: Arc<dyn FrameEncoder>,
    delta: Option<DeltaOptions>,
    /// The last stored frame and how many deltas deep it is.
    prev: Option<(Frame, ContentHash, u32)>,
    pool: Option<EncodePool>,
    /// Records queued behind frames still being encoded, oldest first.
    queue: VecDeque<Queued>,
    queued_frames: usize,
    header: Header,
    next_seq: u64,
    frames: HashSet<ContentHash>,
    trees: HashSet<ContentHash>,
    cache: HashCache,
    buf: Vec<u8>,
    stats: WriteStats,
}

impl std::fmt::Debug for TrajectoryWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrajectoryWriter")
            .field("encoder", &self.encoder.name())
            .field("stats", &self.stats)
            .finish()
    }
}

impl TrajectoryWriter {
    /// Start a trajectory with the default [`QoiEncoder`], every frame stored whole.
    pub fn create(sink: &Sink, header: Header) -> Result<Self> {
        Self::with_encoder(sink, header, Arc::new(QoiEncoder))
    }

    /// Start a trajectory with `encoder`, every frame stored whole. `header.encoder` is
    /// overwritten with the encoder's name.
    pub fn with_encoder(sink: &Sink, header: Header, encoder: Arc<dyn FrameEncoder>) -> Result<Self> {
        Self::with_options(sink, header, WriterOptions { encoder, delta: None, encode_threads: 0 })
    }

    /// Start a trajectory with full control over frame encoding. `header.encoder` is
    /// overwritten with the encoder's name.
    pub fn with_options(sink: &Sink, mut header: Header, opts: WriterOptions) -> Result<Self> {
        let WriterOptions { encoder, delta, encode_threads } = opts;
        if encoder.name() == DELTA_CODEC {
            return Err(RecordError::InvalidArgument("the codec name \"delta\" is reserved".into()));
        }
        let pool = if encode_threads > 0 { Some(EncodePool::new(encode_threads.min(64))?) } else { None };
        let mut store = open_writer(sink)?;
        header.encoder = encoder.name().to_string();
        store.header(&serde_json::to_vec(&header)?)?;
        // The header reaches the OS at once: a recording that dies early is still a trajectory.
        store.flush()?;
        Ok(TrajectoryWriter {
            store,
            encoder,
            delta: delta.filter(|d| d.tile > 0 && d.keyframe_interval > 1),
            prev: None,
            pool,
            queue: VecDeque::new(),
            queued_frames: 0,
            header,
            next_seq: 0,
            frames: HashSet::new(),
            trees: HashSet::new(),
            cache: HashCache { entries: VecDeque::new() },
            buf: Vec::new(),
            stats: WriteStats::default(),
        })
    }

    /// The header as written.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Counters so far.
    pub fn stats(&self) -> &WriteStats {
        &self.stats
    }

    /// Hash a frame and, if `store` and not already stored, encode and write its pixels.
    pub fn add_frame(&mut self, frame: &Frame, store: bool) -> Result<FrameRef> {
        self.stats.frames_referenced += 1;
        let hash = self.cache.hash(frame);
        let mut stored = self.frames.contains(&hash);
        if store && !stored {
            let plan = self.plan(frame);
            let is_delta = matches!(plan, Plan::Delta { .. });
            match &self.pool {
                None => {
                    self.buf.clear();
                    run_plan(frame, &plan, &*self.encoder, &mut self.buf)?;
                    let bytes = std::mem::take(&mut self.buf);
                    self.commit_frame(hash, is_delta, &bytes)?;
                    self.buf = bytes;
                }
                Some(pool) => {
                    let (tx, rx) = mpsc::sync_channel(1);
                    let (frame, encoder) = (frame.clone(), self.encoder.clone());
                    pool.submit(Box::new(move || {
                        let mut out = Vec::new();
                        let r = run_plan(&frame, &plan, &*encoder, &mut out).map(|()| out);
                        let _ = tx.send(r);
                    }));
                    self.queue.push_back(Queued::Frame { hash, delta: is_delta, result: rx });
                    self.queued_frames += 1;
                }
            }
            self.frames.insert(hash);
            self.stats.frames_stored += 1;
            self.stats.delta_frames += u64::from(is_delta);
            self.stats.frame_raw_bytes += u64::from(frame.width) * u64::from(frame.height) * 4;
            let depth = match (is_delta, &self.prev) {
                (true, Some((_, _, d))) => d + 1,
                _ => 0,
            };
            self.prev = Some((frame.clone(), hash, depth));
            stored = true;
            self.drain(false)?;
        }
        Ok(frame_ref(frame, Some(hash), stored))
    }

    /// Decide between a keyframe and a delta against the previous stored frame.
    fn plan(&self, frame: &Frame) -> Plan {
        let (Some(cfg), Some((prev, base, depth))) = (&self.delta, &self.prev) else { return Plan::Key };
        let same_shape = (prev.width, prev.height, prev.format) == (frame.width, frame.height, frame.format);
        if !same_shape || depth + 1 >= cfg.keyframe_interval || frame.width == 0 || frame.height == 0 {
            return Plan::Key;
        }
        let tiles = delta::changed_tiles(prev, frame, cfg.tile);
        let t = u64::from(cfg.tile);
        let total = u64::from(frame.width).div_ceil(t) * u64::from(frame.height).div_ceil(t);
        if tiles.len() as f64 > cfg.max_changed_fraction * total as f64 {
            return Plan::Key;
        }
        Plan::Delta { base: *base, tiles, tile: cfg.tile }
    }

    fn commit_frame(&mut self, hash: ContentHash, is_delta: bool, bytes: &[u8]) -> Result<()> {
        let (codec, ext) = if is_delta {
            (DELTA_CODEC, DELTA_CODEC)
        } else {
            (self.encoder.name(), self.encoder.extension())
        };
        self.store.frame_blob(hash, codec, ext, bytes)?;
        self.stats.frame_bytes += bytes.len() as u64;
        Ok(())
    }

    /// Write queued records in order. Stops at the first frame still being encoded unless
    /// `block`, or unless more frames are queued than the workers can keep up with.
    fn drain(&mut self, block: bool) -> Result<()> {
        let limit = self.pool.as_ref().map_or(0, |p| p.workers.len() * 2);
        while let Some(front) = self.queue.front() {
            let ready = match front {
                Queued::Frame { result, .. } => {
                    if block || self.queued_frames > limit {
                        Some(result.recv().map_err(|_| ()))
                    } else {
                        match result.try_recv() {
                            Ok(r) => Some(Ok(r)),
                            Err(mpsc::TryRecvError::Empty) => return Ok(()),
                            Err(mpsc::TryRecvError::Disconnected) => Some(Err(())),
                        }
                    }
                }
                _ => None,
            };
            match (self.queue.pop_front().expect("front exists"), ready) {
                (Queued::Frame { hash, delta, .. }, Some(encoded)) => {
                    self.queued_frames -= 1;
                    let bytes = encoded
                        .map_err(|()| RecordError::Io(std::io::Error::other("frame encoder panicked")))??;
                    self.commit_frame(hash, delta, &bytes)?;
                }
                (Queued::Event(line), _) => self.store.event(&line)?,
                (Queued::Tree { hash, json }, _) => self.store.tree_blob(hash, &json)?,
                (Queued::Frame { .. }, None) => unreachable!("frames always resolve to a result"),
            }
        }
        Ok(())
    }

    /// Hash a tree's canonical JSON and, if `store` and new, write it.
    pub fn add_tree(&mut self, tree: &Tree, store: bool) -> Result<TreeRef> {
        // Trees are stored at most MAX_TREE_DEPTH levels deep (and marked truncated beyond).
        let json = if crate::depth::depth_of(&tree.root) > crate::MAX_TREE_DEPTH {
            let copy = crate::depth::bounded_copy(tree);
            let json = serde_json::to_vec(&copy);
            crate::depth::dismantle(vec![copy.root]);
            json?
        } else {
            serde_json::to_vec(tree)?
        };
        let hash = ContentHash::of_bytes(&json);
        let mut stored = self.trees.contains(&hash);
        if store && !stored {
            self.trees.insert(hash);
            self.stats.trees_stored += 1;
            self.stats.tree_bytes += json.len() as u64;
            if self.queue.is_empty() {
                self.store.tree_blob(hash, &json)?;
            } else {
                self.queue.push_back(Queued::Tree { hash, json });
            }
            stored = true;
        }
        Ok(tree_ref(tree, Some(hash), stored))
    }

    /// Append an event at `t_us` and return its sequence number.
    pub fn push(&mut self, t_us: u64, kind: EventKind) -> Result<u64> {
        let seq = self.next_seq;
        self.write_event(&Event { seq, t_us, kind })?;
        Ok(seq)
    }

    /// Append an event keeping its sequence number (must exceed every previous one).
    pub(crate) fn write_event(&mut self, ev: &Event) -> Result<()> {
        match &ev.kind {
            EventKind::Call(_) => self.stats.calls += 1,
            EventKind::Dropped { frames } => {
                self.stats.dropped_frames = self.stats.dropped_frames.saturating_add(*frames)
            }
            _ => {}
        }
        let line = ev.to_json()?;
        self.drain(false)?;
        if self.queue.is_empty() {
            self.store.event(line.as_bytes())?;
        } else {
            self.queue.push_back(Queued::Event(line.into_bytes()));
        }
        self.next_seq = self.next_seq.max(ev.seq.saturating_add(1));
        self.stats.events += 1;
        Ok(())
    }

    /// Copy an already-encoded frame blob (used when saving or merging trajectories).
    pub(crate) fn copy_frame_blob(
        &mut self,
        hash: ContentHash,
        codec: &str,
        ext: &str,
        bytes: &[u8],
    ) -> Result<()> {
        if self.frames.insert(hash) {
            self.drain(true)?;
            self.store.frame_blob(hash, codec, ext, bytes)?;
            self.stats.frames_stored += 1;
            self.stats.frame_bytes += bytes.len() as u64;
        }
        Ok(())
    }

    pub(crate) fn copy_tree_blob(&mut self, hash: ContentHash, json: &[u8]) -> Result<()> {
        if self.trees.insert(hash) {
            self.drain(true)?;
            self.store.tree_blob(hash, json)?;
            self.stats.trees_stored += 1;
            self.stats.tree_bytes += json.len() as u64;
        }
        Ok(())
    }

    /// Wait for frames still being encoded, then flush buffered records to the OS.
    pub fn flush(&mut self) -> Result<()> {
        self.drain(true)?;
        Ok(self.store.flush()?)
    }

    /// Whether a frame with this content hash has been stored.
    pub fn has_frame(&self, hash: &ContentHash) -> bool {
        self.frames.contains(hash)
    }

    /// Write the [`EventKind::End`] marker at `t_us` and close. For [`Sink::Memory`] returns the
    /// finished trajectory.
    pub fn finish(mut self, t_us: u64) -> Result<Option<Trajectory>> {
        let end = EndSummary {
            calls: self.stats.calls,
            frames: self.stats.frames_referenced,
            unique_frames: self.stats.frames_stored,
            dropped_frames: self.stats.dropped_frames,
        };
        self.push(t_us, EventKind::End(end))?;
        self.finish_raw()
    }

    /// Close without writing an end marker (for copies of existing trajectories).
    pub(crate) fn finish_raw(mut self) -> Result<Option<Trajectory>> {
        self.drain(true)?;
        self.pool = None;
        match self.store.finish()? {
            Some(mem) => Ok(Some(Trajectory::from_mem(mem)?)),
            None => Ok(None),
        }
    }
}

pub(crate) fn frame_ref(frame: &Frame, hash: Option<ContentHash>, stored: bool) -> FrameRef {
    FrameRef {
        hash,
        width: frame.width,
        height: frame.height,
        format: frame.format,
        bounds: frame.bounds,
        sequence: frame.sequence,
        captured_unix_us: frame
            .captured_at
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0),
        stored,
    }
}

pub(crate) fn tree_ref(tree: &Tree, hash: Option<ContentHash>, stored: bool) -> TreeRef {
    TreeRef {
        hash,
        pid: tree.pid,
        app_name: tree.app_name.clone(),
        nodes: tree.root.count().min(u32::MAX as usize) as u32,
        truncated: tree.truncated,
        stored,
    }
}
