//! Synchronous trajectory writer: assigns sequence numbers, hashes and deduplicates frames and
//! trees, encodes new frames, and appends records to a [`Sink`].
//!
//! [`RecordingBackend`](crate::RecordingBackend) drives one of these on a background thread;
//! use it directly to build trajectories programmatically (converters, tests, synthetic data).

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use cu_core::{Frame, Tree};

use crate::codec::{FrameEncoder, QoiEncoder};
use crate::error::Result;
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
    /// Start a trajectory with the default [`QoiEncoder`].
    pub fn create(sink: &Sink, header: Header) -> Result<Self> {
        Self::with_encoder(sink, header, Arc::new(QoiEncoder))
    }

    /// Start a trajectory. `header.encoder` is overwritten with the encoder's name.
    pub fn with_encoder(sink: &Sink, mut header: Header, encoder: Arc<dyn FrameEncoder>) -> Result<Self> {
        let mut store = open_writer(sink)?;
        header.encoder = encoder.name().to_string();
        store.header(&serde_json::to_vec(&header)?)?;
        Ok(TrajectoryWriter {
            store,
            encoder,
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
            self.buf.clear();
            self.encoder.encode(frame, &mut self.buf)?;
            self.store.frame_blob(hash, self.encoder.name(), self.encoder.extension(), &self.buf)?;
            self.frames.insert(hash);
            self.stats.frames_stored += 1;
            self.stats.frame_bytes += self.buf.len() as u64;
            self.stats.frame_raw_bytes += u64::from(frame.width) * u64::from(frame.height) * 4;
            stored = true;
        }
        Ok(frame_ref(frame, Some(hash), stored))
    }

    /// Hash a tree's canonical JSON and, if `store` and new, write it.
    pub fn add_tree(&mut self, tree: &Tree, store: bool) -> Result<TreeRef> {
        let json = serde_json::to_vec(tree)?;
        let hash = ContentHash::of_bytes(&json);
        let mut stored = self.trees.contains(&hash);
        if store && !stored {
            self.store.tree_blob(hash, &json)?;
            self.trees.insert(hash);
            self.stats.trees_stored += 1;
            self.stats.tree_bytes += json.len() as u64;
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
        self.store.event(line.as_bytes())?;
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
            self.store.frame_blob(hash, codec, ext, bytes)?;
            self.stats.frames_stored += 1;
            self.stats.frame_bytes += bytes.len() as u64;
        }
        Ok(())
    }

    pub(crate) fn copy_tree_blob(&mut self, hash: ContentHash, json: &[u8]) -> Result<()> {
        if self.trees.insert(hash) {
            self.store.tree_blob(hash, json)?;
            self.stats.trees_stored += 1;
            self.stats.tree_bytes += json.len() as u64;
        }
        Ok(())
    }

    /// Flush buffered records to the OS.
    pub fn flush(&mut self) -> Result<()> {
        Ok(self.store.flush()?)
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
    pub(crate) fn finish_raw(self) -> Result<Option<Trajectory>> {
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
