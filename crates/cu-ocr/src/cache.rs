//! Result caching and dirty-region planning. Platform-free.

use std::collections::VecDeque;
use std::sync::Arc;

use cu_core::{Frame, Rect};

use crate::types::{OcrResult, TextLine};

/// Identifies a frame's pixels for caching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameKey {
    /// From `Frame::sequence` (non-zero), which capture backends guarantee identifies a frame.
    Sequence { seq: u64, geometry: [u64; 6] },
    /// From a hash of the pixels, for frames without a sequence number (`sequence == 0`).
    Content { hash: u64, geometry: [u64; 6] },
}

impl FrameKey {
    pub fn of(frame: &Frame) -> Self {
        let b = frame.bounds;
        let geometry = [
            u64::from(frame.width) << 32 | u64::from(frame.height),
            b.x.to_bits(),
            b.y.to_bits(),
            b.width.to_bits(),
            b.height.to_bits(),
            frame.format as u64,
        ];
        if frame.sequence != 0 {
            FrameKey::Sequence { seq: frame.sequence, geometry }
        } else {
            FrameKey::Content { hash: content_hash(frame), geometry }
        }
    }

    fn geometry(&self) -> &[u64; 6] {
        match self {
            FrameKey::Sequence { geometry, .. } | FrameKey::Content { geometry, .. } => geometry,
        }
    }
}

/// xxh3 of the visible pixels (row padding excluded). ~1 ms for a 2560x1600 frame.
pub fn content_hash(frame: &Frame) -> u64 {
    let row = frame.width as usize * 4;
    if frame.stride == row {
        let len = row * frame.height as usize;
        return xxhash_rust::xxh3::xxh3_64(&frame.data[..len.min(frame.data.len())]);
    }
    let mut h = xxhash_rust::xxh3::Xxh3Default::new();
    for y in 0..frame.height {
        h.update(frame.row(y));
    }
    h.digest()
}

/// A tiny most-recently-used cache of results keyed by frame and options.
#[derive(Debug)]
pub struct ResultCache {
    capacity: usize,
    entries: VecDeque<(FrameKey, u64, Arc<OcrResult>)>,
}

impl ResultCache {
    pub fn new(capacity: usize) -> Self {
        Self { capacity, entries: VecDeque::with_capacity(capacity) }
    }

    pub fn get(&mut self, key: &FrameKey, opts: u64) -> Option<Arc<OcrResult>> {
        let i = self.entries.iter().position(|(k, o, _)| k == key && *o == opts)?;
        let e = self.entries.remove(i)?;
        let r = e.2.clone();
        self.entries.push_front(e);
        Some(r)
    }

    /// The most recent result for a frame of the same geometry and options, whatever its
    /// pixels: the base for incremental (dirty-region) recognition.
    pub fn latest_like(&self, key: &FrameKey, opts: u64) -> Option<Arc<OcrResult>> {
        self.entries
            .iter()
            .find(|(k, o, _)| k.geometry() == key.geometry() && *o == opts)
            .map(|e| e.2.clone())
    }

    pub fn insert(&mut self, key: FrameKey, opts: u64, result: Arc<OcrResult>) {
        if self.capacity == 0 {
            return;
        }
        self.entries.retain(|(k, o, _)| !(k == &key && *o == opts));
        if self.entries.len() >= self.capacity {
            self.entries.pop_back();
        }
        self.entries.push_front((key, opts, result));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

fn merge_overlapping(mut rects: Vec<Rect>) -> Vec<Rect> {
    loop {
        let mut merged = false;
        let mut i = 0;
        while i < rects.len() {
            let mut j = i + 1;
            while j < rects.len() {
                if rects[i].intersects(&rects[j]) {
                    rects[i] = rects[i].union(&rects[j]);
                    rects.swap_remove(j);
                    merged = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
        if !merged {
            return rects;
        }
    }
}

/// Turn raw dirty rectangles into the regions to re-recognise: each is padded by `pad`
/// points, grown to fully contain every previous line it touches (so no line is cut in half
/// by the crop), merged with any it overlaps, and clipped to the frame.
pub fn plan_dirty(prev: &[TextLine], dirty: &[Rect], frame_bounds: Rect, pad: f64) -> Vec<Rect> {
    let mut regions: Vec<Rect> = dirty
        .iter()
        .filter(|r| !r.is_empty())
        .filter_map(|r| r.inset(-pad).intersection(&frame_bounds))
        .collect();
    loop {
        regions = merge_overlapping(regions);
        let mut grew = false;
        for r in &mut regions {
            for l in prev {
                if l.bounds.intersects(r) && !r.contains_rect(&l.bounds) {
                    *r = r.union(&l.bounds.inset(-pad)).intersection(&frame_bounds).unwrap_or(*r);
                    grew = true;
                }
            }
        }
        if !grew {
            return regions;
        }
    }
}

/// Previous lines untouched by `regions`, plus the freshly recognised ones.
pub fn merge_dirty(prev: &[TextLine], regions: &[Rect], fresh: Vec<TextLine>) -> Vec<TextLine> {
    let mut out: Vec<TextLine> =
        prev.iter().filter(|l| !regions.iter().any(|r| r.intersects(&l.bounds))).cloned().collect();
    out.extend(fresh);
    crate::layout::sort_reading_order(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::PixelFormat;
    use std::time::Duration;

    fn line(t: &str, x: f64, y: f64, w: f64, h: f64) -> TextLine {
        TextLine::new(t, Rect::new(x, y, w, h), 1.0)
    }

    #[test]
    fn keys_use_sequence_or_content() {
        let mut a = Frame::new(2, 1, 8, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 2.0, 1.0), vec![1u8; 8]);
        let b = Frame::new(2, 1, 8, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 2.0, 1.0), vec![1u8; 8]);
        let c = Frame::new(2, 1, 8, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 2.0, 1.0), vec![2u8; 8]);
        assert_eq!(FrameKey::of(&a), FrameKey::of(&b));
        assert_ne!(FrameKey::of(&a), FrameKey::of(&c));
        a.sequence = 7;
        assert!(matches!(FrameKey::of(&a), FrameKey::Sequence { seq: 7, .. }));
        // Row padding is ignored by the content hash.
        let mut padded = vec![9u8; 12];
        padded[..8].fill(1);
        let p = Frame::new(2, 1, 12, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 2.0, 1.0), padded);
        assert_eq!(content_hash(&p), content_hash(&b));
    }

    #[test]
    fn lru_behaviour() {
        let r = |s| {
            Arc::new(OcrResult {
                lines: vec![],
                frame_bounds: Rect::default(),
                sequence: s,
                elapsed: Duration::ZERO,
            })
        };
        let k = |s| FrameKey::Sequence { seq: s, geometry: [0; 6] };
        let mut c = ResultCache::new(2);
        c.insert(k(1), 0, r(1));
        c.insert(k(2), 0, r(2));
        assert_eq!(c.get(&k(1), 0).unwrap().sequence, 1); // 1 is now most recent
        c.insert(k(3), 0, r(3)); // evicts 2
        assert!(c.get(&k(2), 0).is_none());
        assert!(c.get(&k(1), 1).is_none()); // options differ
        assert_eq!(c.latest_like(&k(99), 0).unwrap().sequence, 3);
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn dirty_regions_grow_to_whole_lines() {
        let frame = Rect::new(0.0, 0.0, 1000.0, 1000.0);
        let prev = vec![line("Hello world", 10.0, 10.0, 200.0, 20.0), line("Other", 10.0, 300.0, 50.0, 20.0)];
        // A change inside "world" re-recognises the whole first line only.
        let regions = plan_dirty(&prev, &[Rect::new(150.0, 15.0, 10.0, 5.0)], frame, 2.0);
        assert_eq!(regions.len(), 1);
        assert!(regions[0].contains_rect(&prev[0].bounds));
        assert!(!regions[0].intersects(&prev[1].bounds));
        // Overlapping dirty rects merge; regions are clipped to the frame.
        let regions =
            plan_dirty(&[], &[Rect::new(0.0, 0.0, 10.0, 10.0), Rect::new(5.0, 5.0, 10.0, 10.0)], frame, 2.0);
        assert_eq!(regions, vec![Rect::new(0.0, 0.0, 17.0, 17.0)]);

        let merged = merge_dirty(
            &prev,
            &plan_dirty(&prev, &[Rect::new(150.0, 15.0, 10.0, 5.0)], frame, 2.0),
            vec![line("Hello there", 10.0, 10.0, 200.0, 20.0)],
        );
        let texts: Vec<_> = merged.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["Hello there", "Other"]);
    }
}
