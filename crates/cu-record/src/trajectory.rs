//! Loaded trajectories: inspection, frame/tree access, saving, trimming, merging.

use std::collections::VecDeque;
use std::collections::{BTreeMap, HashSet};
use std::ops::{Range, RangeInclusive};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use cu_core::{Frame, Tree};

use crate::codec::Codecs;
use crate::delta::{self, DELTA_CODEC};
use crate::error::{RecordError, Result};
use crate::event::{
    Call, CallRecord, EndSummary, Event, EventKind, FrameRef, Header, Ret, TreeRef, FORMAT_NAME,
    FORMAT_VERSION,
};
use crate::hash::ContentHash;
use crate::store::{read_path, BlobSource, MemData, RawTrajectory, Recovery, Sink};
use crate::writer::TrajectoryWriter;

/// A trajectory loaded into memory. Events are parsed eagerly; frame and tree blobs are read and
/// decoded on demand. Cloning is cheap for blobs (shared) but copies the event list.
#[derive(Clone)]
pub struct Trajectory {
    pub header: Header,
    pub events: Vec<Event>,
    /// What was skipped while reading (empty for clean files and in-memory trajectories).
    pub recovery: Recovery,
    blobs: Vec<Arc<dyn BlobSource>>,
    codecs: Codecs,
    /// Recently decoded frames (tight pixels), so walking a chain of deltas in order decodes
    /// each blob once. Shared between clones.
    decoded: DecodedCache,
}

type DecodedCache = Arc<Mutex<VecDeque<(ContentHash, (u32, u32), Arc<[u8]>)>>>;

/// Decoded frames kept for delta reconstruction. Three full Retina frames is ~50 MB.
const DECODED_CACHE: usize = 3;

impl std::fmt::Debug for Trajectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Trajectory")
            .field("header", &self.header)
            .field("events", &self.events.len())
            .field("recovery", &self.recovery)
            .finish_non_exhaustive()
    }
}

/// One frame reference yielded by [`Trajectory::frames`].
#[derive(Debug)]
pub struct FrameItem<'a> {
    /// Index into [`Trajectory::events`] of the event that references the frame.
    pub event: usize,
    pub seq: u64,
    pub t_us: u64,
    pub frame_ref: &'a FrameRef,
    /// The decoded frame, or why it could not be produced.
    pub frame: Result<Frame>,
}

/// A sub-range of a trajectory to keep, for [`Trajectory::trim`].
#[derive(Debug, Clone, PartialEq)]
pub enum TrimRange {
    /// Events whose `seq` falls in the range.
    Seq(Range<u64>),
    /// Events whose time offset falls in the range.
    Time(Range<Duration>),
    /// From `step_begin` of the first step through `step_end` of the last (inclusive).
    Steps(RangeInclusive<u64>),
}

/// Counts and totals describing a trajectory.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub events: usize,
    pub calls: usize,
    /// Calls that change the machine (input, accessibility actions, app control).
    pub actions: usize,
    pub observations: usize,
    /// Failed calls plus `error` events.
    pub errors: usize,
    pub steps: usize,
    pub notes: usize,
    pub frames_referenced: usize,
    /// Distinct frame hashes referenced.
    pub unique_frames: usize,
    /// Distinct frames whose pixels are available.
    pub stored_frames: usize,
    pub trees: usize,
    pub duration: Duration,
    /// Call counts by op.
    pub ops: BTreeMap<String, usize>,
    pub clean_end: bool,
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "{} events over {:.3}s: {} calls ({} actions, {} observations), {} errors, {} steps, {} notes",
            self.events,
            self.duration.as_secs_f64(),
            self.calls,
            self.actions,
            self.observations,
            self.errors,
            self.steps,
            self.notes
        )?;
        writeln!(
            f,
            "frames: {} referenced, {} unique, {} stored; trees: {}; {}",
            self.frames_referenced,
            self.unique_frames,
            self.stored_frames,
            self.trees,
            if self.clean_end { "ended cleanly" } else { "no end marker (cut short?)" }
        )?;
        for (op, n) in &self.ops {
            writeln!(f, "  {op:<16} {n}")?;
        }
        Ok(())
    }
}

impl Trajectory {
    /// Open a directory trajectory, its `events.jsonl`, or a packed file, recovering whatever is
    /// readable from damaged or partially written files (see [`Trajectory::recovery`]).
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, Codecs::default())
    }

    /// [`open`](Self::open) with extra codecs registered.
    pub fn open_with(path: impl AsRef<Path>, codecs: Codecs) -> Result<Self> {
        let raw = read_path(path.as_ref(), &codecs)?;
        Self::from_raw(raw, codecs)
    }

    pub(crate) fn from_mem(mem: Arc<MemData>) -> Result<Self> {
        let header = mem.header.clone().ok_or_else(|| RecordError::NotATrajectory("no header".into()))?;
        let events = mem.events.iter().enumerate().map(|(i, l)| (i as u64 + 2, l.clone())).collect();
        let raw = RawTrajectory { header, events, blobs: mem, recovery: Recovery::default() };
        Self::from_raw(raw, Codecs::default())
    }

    fn from_raw(raw: RawTrajectory, codecs: Codecs) -> Result<Self> {
        let header: Header = serde_json::from_slice(&raw.header)
            .map_err(|e| RecordError::NotATrajectory(format!("bad header: {e}")))?;
        if header.format != FORMAT_NAME {
            return Err(RecordError::NotATrajectory(format!("format is {:?}", header.format)));
        }
        if header.version > FORMAT_VERSION {
            return Err(RecordError::UnsupportedVersion { found: header.version, supported: FORMAT_VERSION });
        }
        let mut recovery = raw.recovery;
        let mut events = Vec::with_capacity(raw.events.len());
        for (pos, line) in raw.events {
            match std::str::from_utf8(&line).ok().and_then(|s| Event::from_json(s).ok()) {
                Some(e) => events.push(e),
                None => recovery.skipped.push(pos),
            }
        }
        recovery.clean_end = matches!(events.last(), Some(Event { kind: EventKind::End(_), .. }));
        Ok(Trajectory {
            header,
            events,
            recovery,
            blobs: vec![raw.blobs],
            codecs,
            decoded: Default::default(),
        })
    }

    /// An empty in-memory trajectory (useful as a merge or construction starting point).
    pub fn empty(header: Header) -> Self {
        Trajectory {
            header,
            events: Vec::new(),
            recovery: Recovery { clean_end: false, ..Recovery::default() },
            blobs: Vec::new(),
            codecs: Codecs::default(),
            decoded: Default::default(),
        }
    }

    /// The codec registry used to decode frames.
    pub fn codecs_mut(&mut self) -> &mut Codecs {
        &mut self.codecs
    }

    /// The codec registry used to decode frames.
    pub fn codecs(&self) -> &Codecs {
        &self.codecs
    }

    pub(crate) fn set_codecs(&mut self, codecs: Codecs) {
        self.codecs = codecs;
    }

    /// All call events, in order.
    pub fn calls(&self) -> impl Iterator<Item = (&Event, &CallRecord)> {
        self.events.iter().filter_map(|e| e.as_call().map(|c| (e, c)))
    }

    /// Time from the start to the end of the last event (including the last call's duration).
    pub fn duration(&self) -> Duration {
        let end = self.events.iter().map(Event::end_us).max().unwrap_or(0);
        Duration::from_micros(end)
    }

    /// Whether the pixels for `hash` are available.
    pub fn has_frame(&self, hash: &ContentHash) -> bool {
        self.blobs.iter().any(|b| b.has_frame(hash))
    }

    /// Whether the tree blob for `hash` is available.
    pub fn has_tree(&self, hash: &ContentHash) -> bool {
        self.blobs.iter().any(|b| b.has_tree(hash))
    }

    fn frame_blob(&self, hash: &ContentHash) -> Result<(String, Arc<[u8]>)> {
        self.blobs
            .iter()
            .find_map(|b| b.frame(hash))
            .unwrap_or_else(|| Err(RecordError::MissingBlob(format!("frame {hash}"))))
    }

    fn tree_blob(&self, hash: &ContentHash) -> Result<Arc<[u8]>> {
        self.blobs
            .iter()
            .find_map(|b| b.tree(hash))
            .unwrap_or_else(|| Err(RecordError::MissingBlob(format!("tree {hash}"))))
    }

    fn cached(&self, hash: ContentHash, dims: (u32, u32)) -> Option<Arc<[u8]>> {
        let cache = self.decoded.lock().unwrap_or_else(|e| e.into_inner());
        cache.iter().find(|(h, d, _)| *h == hash && *d == dims).map(|(_, _, data)| data.clone())
    }

    fn remember(&self, hash: ContentHash, dims: (u32, u32), data: &Arc<[u8]>) {
        let mut cache = self.decoded.lock().unwrap_or_else(|e| e.into_inner());
        if cache.iter().any(|(h, d, _)| *h == hash && *d == dims) {
            return;
        }
        if cache.len() >= DECODED_CACHE {
            cache.pop_front();
        }
        cache.push_back((hash, dims, data.clone()));
    }

    /// The tight pixels of the frame stored under `hash`, which must be `dims` in size.
    /// Delta blobs are resolved by walking back to their keyframe (iteratively, with a depth
    /// limit, so a hostile chain or cycle cannot recurse or loop forever).
    fn pixels(&self, hash: ContentHash, dims: (u32, u32), format: cu_core::PixelFormat) -> Result<Arc<[u8]>> {
        if u64::from(dims.0) * u64::from(dims.1) > self.codecs.max_pixels() {
            return Err(RecordError::Corrupt(format!(
                "{}x{} exceeds the {} pixel limit",
                dims.0,
                dims.1,
                self.codecs.max_pixels()
            )));
        }
        // Walk back until something decodable without a base: a cached frame or a keyframe.
        let mut chain: Vec<(ContentHash, Arc<[u8]>)> = Vec::new();
        let mut at = hash;
        let mut data = loop {
            if let Some(hit) = self.cached(at, dims) {
                break hit;
            }
            let (codec, bytes) = self.frame_blob(&at)?;
            if codec != DELTA_CODEC {
                let img = self.codecs.decode_checked(&codec, &bytes, Some(dims), format)?;
                let data: Arc<[u8]> = img.data.into();
                self.remember(at, dims, &data);
                break data;
            }
            let head = delta::parse(&bytes)?;
            if (head.width, head.height) != dims {
                return Err(RecordError::Corrupt(format!(
                    "delta frame is {}x{}, expected {}x{}",
                    head.width, head.height, dims.0, dims.1
                )));
            }
            if chain.len() >= delta::MAX_CHAIN
                || head.base == at
                || chain.iter().any(|(h, _)| *h == head.base)
            {
                return Err(RecordError::Corrupt("delta chain is cyclic or too long".into()));
            }
            let base = head.base;
            chain.push((at, bytes));
            at = base;
        };
        for (h, bytes) in chain.into_iter().rev() {
            data = delta::apply(&data, &delta::parse(&bytes)?, &self.codecs, format)?;
            self.remember(h, dims, &data);
        }
        Ok(data)
    }

    /// The blobs needed to rebuild frame `hash`, base first, ending with `hash` itself: one
    /// entry for a keyframe, the whole chain for a delta.
    pub(crate) fn frame_chain(&self, hash: ContentHash) -> Vec<(ContentHash, String, Arc<[u8]>)> {
        let mut chain = Vec::new();
        let mut at = hash;
        while let Ok((codec, bytes)) = self.frame_blob(&at) {
            let base = if codec == DELTA_CODEC { delta::parse(&bytes).ok().map(|h| h.base) } else { None };
            chain.push((at, codec, bytes));
            match base {
                Some(b) if chain.len() < delta::MAX_CHAIN && !chain.iter().any(|(h, _, _)| *h == b) => at = b,
                _ => break,
            }
        }
        chain.reverse();
        chain
    }

    /// Decode a recorded frame, restoring its bounds, sequence, and capture time.
    pub fn frame(&self, r: &FrameRef) -> Result<Frame> {
        let hash = r.hash.ok_or_else(|| RecordError::MissingBlob("frame was not recorded".into()))?;
        let data = self.pixels(hash, (r.width, r.height), r.format).map_err(|e| match e {
            RecordError::Corrupt(m) => RecordError::Corrupt(format!("frame {hash}: {m}")),
            other => other,
        })?;
        let mut f = Frame::new(r.width, r.height, r.width as usize * 4, r.format, r.bounds, data);
        f.sequence = r.sequence;
        f.captured_at =
            UNIX_EPOCH.checked_add(Duration::from_micros(r.captured_unix_us)).unwrap_or(UNIX_EPOCH);
        Ok(f)
    }

    /// Every frame reference in event order, each decoded lazily as the iterator advances, so
    /// walking a long recording holds one decoded frame at a time (plus the small delta cache)
    /// rather than all of them. References whose pixels were not stored yield
    /// [`RecordError::MissingBlob`].
    pub fn frames(&self) -> impl Iterator<Item = FrameItem<'_>> {
        self.events.iter().enumerate().flat_map(move |(index, ev)| {
            refs(ev).0.into_iter().map(move |r| FrameItem {
                event: index,
                seq: ev.seq,
                t_us: ev.t_us,
                frame_ref: r,
                frame: self.frame(r),
            })
        })
    }

    /// Load a recorded accessibility tree.
    pub fn tree(&self, r: &TreeRef) -> Result<Tree> {
        let hash = r.hash.ok_or_else(|| RecordError::MissingBlob("tree was not recorded".into()))?;
        let bytes = self.tree_blob(&hash)?;
        crate::depth::tree_from_json(&bytes).map_err(|e| RecordError::Corrupt(format!("tree {hash}: {e}")))
    }

    /// Write this trajectory to `sink`, copying only the blobs its events reference (encoded
    /// bytes are copied as-is, never re-encoded). Returns the copy for [`Sink::Memory`].
    pub fn save(&self, sink: &Sink) -> Result<Option<Trajectory>> {
        let mut w = TrajectoryWriter::with_encoder(
            sink,
            self.header.clone(),
            self.codecs
                .get(&self.header.encoder)
                .cloned()
                .unwrap_or_else(|_| Arc::new(crate::codec::QoiEncoder)),
        )?;
        for ev in &self.events {
            let (frames, trees) = refs(ev);
            for hash in frames.into_iter().filter_map(|f| f.hash) {
                if w.has_frame(&hash) {
                    continue;
                }
                // Delta frames need their bases, whether or not an event still references them.
                for (h, codec, bytes) in self.frame_chain(hash) {
                    let ext =
                        self.codecs.get(&codec).map(|c| c.extension().to_string()).unwrap_or(codec.clone());
                    w.copy_frame_blob(h, &codec, &ext, &bytes)?;
                }
            }
            for hash in trees.into_iter().filter_map(|t| t.hash) {
                if let Ok(bytes) = self.tree_blob(&hash) {
                    w.copy_tree_blob(hash, &bytes)?;
                }
            }
            w.write_event(ev)?;
        }
        let mut out = w.finish_raw()?;
        if let Some(t) = &mut out {
            t.codecs = self.codecs.clone();
        }
        Ok(out)
    }

    /// Counts and totals.
    pub fn summary(&self) -> Summary {
        let mut s = Summary { events: self.events.len(), duration: self.duration(), ..Summary::default() };
        let mut unique = HashSet::new();
        let mut trees = HashSet::new();
        for ev in &self.events {
            match &ev.kind {
                EventKind::Call(c) => {
                    s.calls += 1;
                    if c.call.is_action() {
                        s.actions += 1;
                    } else {
                        s.observations += 1;
                    }
                    if !c.result.is_ok() {
                        s.errors += 1;
                    }
                    *s.ops.entry(c.call.op().to_string()).or_default() += 1;
                }
                EventKind::Error { .. } => s.errors += 1,
                EventKind::StepBegin { .. } => s.steps += 1,
                EventKind::Note { .. } | EventKind::Reasoning { .. } => s.notes += 1,
                EventKind::End(_) => s.clean_end = true,
                _ => {}
            }
            let (frames, tree_refs) = refs(ev);
            s.frames_referenced += frames.len();
            unique.extend(frames.iter().filter_map(|f| f.hash));
            trees.extend(tree_refs.iter().filter_map(|t| t.hash));
        }
        s.unique_frames = unique.len();
        s.stored_frames = unique.iter().filter(|h| self.has_frame(h)).count();
        s.trees = trees.len();
        s
    }

    /// Keep a sub-range of events. Times are rebased so the first kept event is at 0, sequence
    /// numbers are kept, and a fresh `end` marker is appended. Blobs stay shared with `self`.
    pub fn trim(&self, range: TrimRange) -> Trajectory {
        let keep: Vec<&Event> = match &range {
            TrimRange::Seq(r) => self.events.iter().filter(|e| r.contains(&e.seq)).collect(),
            TrimRange::Time(r) => {
                self.events.iter().filter(|e| r.contains(&Duration::from_micros(e.t_us))).collect()
            }
            TrimRange::Steps(r) => {
                let start = self
                    .events
                    .iter()
                    .position(|e| matches!(e.kind, EventKind::StepBegin { step, .. } if step == *r.start()));
                let end = self.events.iter().rposition(|e| match e.kind {
                    EventKind::StepEnd { step, .. } => step == *r.end(),
                    EventKind::StepBegin { step, .. } => step == *r.end(),
                    _ => false,
                });
                match (start, end) {
                    (Some(s), Some(mut e)) if s <= e => {
                        // If the last step never ended, run to the next step's start.
                        if matches!(self.events[e].kind, EventKind::StepBegin { .. }) {
                            e = self.events[e + 1..]
                                .iter()
                                .position(|x| matches!(x.kind, EventKind::StepBegin { .. }))
                                .map_or(self.events.len() - 1, |p| e + p);
                        }
                        self.events[s..=e].iter().collect()
                    }
                    _ => Vec::new(),
                }
            }
        };
        let base = keep.first().map_or(0, |e| e.t_us);
        let mut events: Vec<Event> = keep
            .into_iter()
            .filter(|e| !matches!(e.kind, EventKind::End(_)))
            .map(|e| Event { t_us: e.t_us.saturating_sub(base), ..e.clone() })
            .collect();
        append_end(&mut events);
        let mut header = self.header.clone();
        header.meta.insert("trimmed".into(), serde_json::Value::String(format!("{range:?}")));
        Trajectory {
            header,
            events,
            recovery: Recovery { clean_end: true, ..Recovery::default() },
            blobs: self.blobs.clone(),
            codecs: self.codecs.clone(),
            decoded: self.decoded.clone(),
        }
    }

    /// Concatenate trajectories, placing each after the previous one's end plus `gap`.
    /// Sequence numbers, call ids, and step numbers are renumbered so they stay unique; the
    /// header comes from the first part.
    pub fn merge(parts: &[Trajectory], gap: Duration) -> Result<Trajectory> {
        let first = parts.first().ok_or_else(|| RecordError::InvalidArgument("nothing to merge".into()))?;
        let mut header = first.header.clone();
        header.meta.insert("merged_parts".into(), parts.len().into());
        let mut out = Trajectory::empty(header);
        let (mut t_off, mut seq, mut id_off, mut step_off) = (0u64, 0u64, 0u64, 0u64);
        for part in parts {
            let (mut max_id, mut max_step) = (0u64, 0u64);
            for ev in &part.events {
                let mut kind = ev.kind.clone();
                match &mut kind {
                    EventKind::End(_) => continue,
                    EventKind::Call(c) => {
                        max_id = max_id.max(c.id.saturating_add(1));
                        c.id = c.id.saturating_add(id_off);
                    }
                    EventKind::Frame(f) => {
                        if let Some(id) = &mut f.call {
                            max_id = max_id.max(id.saturating_add(1));
                            *id = id.saturating_add(id_off);
                        }
                    }
                    EventKind::StepBegin { step, .. } | EventKind::StepEnd { step, .. } => {
                        max_step = max_step.max(step.saturating_add(1));
                        *step = step.saturating_add(step_off);
                    }
                    _ => {}
                }
                out.events.push(Event { seq, t_us: ev.t_us.saturating_add(t_off), kind });
                seq += 1;
            }
            let span = (part.duration().as_micros() as u64).saturating_add(gap.as_micros() as u64);
            t_off = t_off.saturating_add(span);
            id_off = id_off.saturating_add(max_id);
            step_off = step_off.saturating_add(max_step);
            out.blobs.extend(part.blobs.iter().cloned());
            for c in part.codecs.all() {
                out.codecs.register(c.clone());
            }
        }
        append_end(&mut out.events);
        out.recovery.clean_end = true;
        Ok(out)
    }
}

fn append_end(events: &mut Vec<Event>) {
    let mut end = EndSummary::default();
    let mut unique = HashSet::new();
    for e in events.iter() {
        match &e.kind {
            EventKind::Call(_) => end.calls += 1,
            EventKind::Dropped { frames } => end.dropped_frames = end.dropped_frames.saturating_add(*frames),
            _ => {}
        }
        for f in refs(e).0 {
            end.frames += 1;
            if f.stored {
                unique.extend(f.hash);
            }
        }
    }
    end.unique_frames = unique.len() as u64;
    let seq = events.iter().map(|e| e.seq).max().map_or(0, |s| s.saturating_add(1));
    let t_us = events.iter().map(Event::end_us).max().unwrap_or(0);
    events.push(Event { seq, t_us, kind: EventKind::End(end) });
}

/// The frames and trees an event references.
pub(crate) fn refs(ev: &Event) -> (Vec<&FrameRef>, Vec<&TreeRef>) {
    let mut frames = Vec::new();
    let mut trees = Vec::new();
    match &ev.kind {
        EventKind::Call(c) => {
            if let Call::Recognize { frame } = &c.call {
                frames.push(frame);
            }
            match &c.result {
                crate::event::Outcome::Ok(Ret::Frame(f)) => frames.push(f),
                crate::event::Outcome::Ok(Ret::Tree(t)) => trees.push(t),
                _ => {}
            }
        }
        EventKind::Frame(f) => frames.push(&f.frame),
        _ => {}
    }
    (frames, trees)
}
