//! [`TextTracker`]: change-driven recognition over a stream of frames of one screen.
//!
//! Recognition is by far the slowest primitive in the toolkit, and consecutive screenshots
//! are mostly identical. The tracker hashes each frame in tiles, compares them with the
//! previous frame's, and sends only what changed to Vision:
//!
//! * nothing changed → the previous result is returned without calling Vision at all
//!   (about a millisecond for a 2560x1600 frame, all of it hashing);
//! * a few tiles changed → the changed rectangles are grown to whole lines, recognised as
//!   regions of interest in one Vision call, and merged into the previous result;
//! * the changed pixels have been seen before in that place (a blinking caret, a hover
//!   highlight toggling, a spinner cycling) → the lines are taken from a per-region cache
//!   keyed by a hash of the region's pixels, again without calling Vision;
//! * most of the screen changed → one full pass.
//!
//! Every line carries a [`RegionId`] that is stable across frames, and each update reports a
//! [`TextDiff`].

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cu_core::{Frame, Rect, Result};
use xxhash_rust::xxh3::{xxh3_64, Xxh3Default};

use crate::cache::merge_dirty;
use crate::geometry::region_to_pixels;
use crate::identity::{RegionId, RegionTracker, TextDiff};
use crate::recognizer::VisionOcr;
use crate::types::{OcrOptions, OcrResult, TextLine};

/// Tuning for a [`TextTracker`].
#[derive(Debug, Clone, PartialEq)]
pub struct TrackerOptions {
    /// Recognition options; `None` uses the recogniser's own.
    pub ocr: Option<OcrOptions>,
    /// Size of the change-detection tiles in pixels (width, height). Smaller tiles localise
    /// changes more tightly but cost a little more to hash.
    pub tile_px: (u32, u32),
    /// When more than this fraction of the tiles changed, recognise the whole frame instead
    /// of regions.
    pub full_pass_fraction: f64,
    /// How many recognised dirty-region states to remember (0 disables the region cache).
    pub region_cache: usize,
    /// Before recognising a changed area that had no text in the previous frame, ask
    /// `VNDetectTextRectanglesRequest` whether it contains text at all, and skip it if not
    /// (video, animations, images). Off by default: on current macOS the detector costs a
    /// large fraction of a fast recognition pass and misses text below about 13 px, so it
    /// only pays for itself on the accurate level with large textless areas changing.
    pub detect_first: bool,
}

impl Default for TrackerOptions {
    fn default() -> Self {
        Self { ocr: None, tile_px: (128, 32), full_pass_fraction: 0.5, region_cache: 64, detect_first: false }
    }
}

/// What one [`TextTracker::update`] did.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TrackerStats {
    /// Calls into Vision (`performRequests:`), counting recognition rounds and detections.
    pub vision_calls: usize,
    /// Regions recognised (0 for an unchanged frame or a full pass).
    pub regions: usize,
    /// Lines carried over from the previous frame.
    pub lines_reused: usize,
    /// Lines read by Vision in this update.
    pub lines_recognized: usize,
    /// Lines taken from the region cache.
    pub lines_cached: usize,
    /// Fraction of tiles whose pixels changed.
    pub dirty_fraction: f64,
    /// The whole frame was recognised.
    pub full_pass: bool,
    /// Time spent hashing and comparing tiles.
    pub diff_time: Duration,
}

/// The text of one frame, relative to the frames before it.
#[derive(Debug, Clone)]
pub struct TextUpdate {
    /// The full, merged result for this frame (reading order).
    pub result: Arc<OcrResult>,
    /// One stable id per line of `result`.
    pub ids: Vec<RegionId>,
    /// What changed since the previous update.
    pub diff: TextDiff,
    /// The rectangles (global points) whose pixels changed, before growing to whole lines.
    pub dirty: Vec<Rect>,
    pub stats: TrackerStats,
}

impl TextUpdate {
    /// The line with id `id`, if it is on screen.
    pub fn line(&self, id: RegionId) -> Option<&TextLine> {
        self.ids.iter().position(|&i| i == id).map(|i| &self.result.lines[i])
    }
}

/// Per-tile content hashes of one frame.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TileGrid {
    tile: (u32, u32),
    cols: u32,
    rows: u32,
    hashes: Vec<u64>,
}

impl TileGrid {
    /// Hash `frame` in tiles of `tile` pixels (edge tiles are smaller). Row padding is skipped.
    pub(crate) fn of(frame: &Frame, tile: (u32, u32)) -> Self {
        let (tw, th) = (tile.0.max(8), tile.1.max(4));
        let cols = frame.width.div_ceil(tw);
        let rows = frame.height.div_ceil(th);
        let mut hashes = vec![0u64; (cols * rows) as usize];
        for y in 0..frame.height {
            let row = frame.row(y);
            let out = &mut hashes[((y / th) * cols) as usize..][..cols as usize];
            for (h, seg) in out.iter_mut().zip(row.chunks(tw as usize * 4)) {
                *h = (h.rotate_left(27) ^ xxh3_64(seg)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            }
        }
        Self { tile: (tw, th), cols, rows, hashes }
    }

    /// Rectangles (pixels: x, y, w, h) covering the tiles that differ from `other`, merged
    /// along rows and then down columns, plus the fraction of tiles that differ.
    pub(crate) fn diff(&self, other: &TileGrid, width: u32, height: u32) -> (Vec<(u32, u32, u32, u32)>, f64) {
        debug_assert_eq!((self.cols, self.rows, self.tile), (other.cols, other.rows, other.tile));
        let (tw, th) = self.tile;
        let mut rects: Vec<(u32, u32, u32, u32)> = Vec::new();
        let mut dirty = 0usize;
        for r in 0..self.rows {
            let mut c = 0;
            while c < self.cols {
                let at = |c: u32| (r * self.cols + c) as usize;
                if self.hashes[at(c)] == other.hashes[at(c)] {
                    c += 1;
                    continue;
                }
                let start = c;
                while c < self.cols && self.hashes[at(c)] != other.hashes[at(c)] {
                    c += 1;
                }
                dirty += (c - start) as usize;
                let (x, y) = (start * tw, r * th);
                let (w, h) = ((c * tw).min(width) - x, ((r + 1) * th).min(height) - y);
                // Extend the run directly above when it spans the same columns.
                match rects.iter_mut().rev().find(|p| p.0 == x && p.2 == w && p.1 + p.3 == y) {
                    Some(above) => above.3 += h,
                    None => rects.push((x, y, w, h)),
                }
            }
        }
        (rects, dirty as f64 / self.hashes.len().max(1) as f64)
    }
}

/// A remembered dirty-region state: what Vision read in `regions` when their pixels hashed
/// to `pixels`.
struct CachedRegions {
    key: u64,
    regions: Vec<Rect>,
    pixels: u64,
    lines: Vec<TextLine>,
}

struct State {
    geometry: (u32, u32, [u64; 4], u8),
    sequence: u64,
    tiles: TileGrid,
    result: Arc<OcrResult>,
    ids: Vec<RegionId>,
    cache: VecDeque<CachedRegions>,
}

fn geometry(frame: &Frame) -> (u32, u32, [u64; 4], u8) {
    let b = frame.bounds;
    (frame.width, frame.height, [b.x, b.y, b.width, b.height].map(f64::to_bits), frame.format as u8)
}

/// Hash of the pixels of `regions` of `frame`, with the region geometry mixed in.
fn pixels_hash(frame: &Frame, regions: &[Rect]) -> u64 {
    let mut h = Xxh3Default::new();
    for r in regions {
        let Some(p) = region_to_pixels(frame.bounds, frame.width, frame.height, *r) else { continue };
        h.update(&[p.x, p.y, p.width, p.height].map(u32::to_le_bytes).concat());
        for y in p.y..p.bottom() {
            h.update(&frame.row(y)[p.x as usize * 4..p.right() as usize * 4]);
        }
    }
    h.digest()
}

/// Recognises a stream of frames of the same screen, re-reading only what changed.
///
/// One tracker follows one capture target: feed it successive frames with the same pixel size
/// and bounds (a frame with a different geometry simply starts over). `update` may be called
/// from any thread; calls are serialised.
pub struct TextTracker {
    ocr: Arc<VisionOcr>,
    options: TrackerOptions,
    state: Mutex<(Option<State>, RegionTracker)>,
}

impl std::fmt::Debug for TextTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextTracker").field("options", &self.options).finish_non_exhaustive()
    }
}

impl TextTracker {
    pub fn new(ocr: Arc<VisionOcr>, options: TrackerOptions) -> Self {
        Self { ocr, options, state: Mutex::new((None, RegionTracker::new())) }
    }

    pub fn options(&self) -> &TrackerOptions {
        &self.options
    }

    /// Forget the previous frame: the next update is a full pass and all its lines are new.
    pub fn reset(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.0 = None;
        guard.1.reset();
    }

    /// The result of the most recent update, if any.
    pub fn latest(&self) -> Option<Arc<OcrResult>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).0.as_ref().map(|s| s.result.clone())
    }

    /// Bring the tracked text up to date with `frame`.
    pub fn update(&self, frame: &Frame) -> Result<TextUpdate> {
        let opts = self.options.ocr.as_ref().unwrap_or(self.ocr.options());
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (state, identity) = &mut *guard;
        let mut stats = TrackerStats::default();

        let geom = geometry(frame);
        let previous = state.take().filter(|s| s.geometry == geom);
        let Some(mut prev) = previous else {
            // First frame, or the capture geometry changed: start over.
            let diff_start = Instant::now();
            let tiles = TileGrid::of(frame, self.options.tile_px);
            stats.diff_time = diff_start.elapsed();
            let result = Arc::new(self.ocr.recognize_uncached(frame, opts)?);
            (stats.vision_calls, stats.full_pass, stats.dirty_fraction) = (1, true, 1.0);
            stats.lines_recognized = result.lines.len();
            let (ids, diff) = identity.assign(&result.lines);
            let dirty = vec![frame.bounds];
            *state = Some(State {
                geometry: geom,
                sequence: frame.sequence,
                tiles,
                result: result.clone(),
                ids: ids.clone(),
                cache: VecDeque::new(),
            });
            return Ok(TextUpdate { result, ids, diff, dirty, stats });
        };

        let unchanged = |prev: State, stats: TrackerStats, state: &mut Option<State>| {
            let update = TextUpdate {
                result: prev.result.clone(),
                ids: prev.ids.clone(),
                diff: TextDiff { unchanged: prev.ids.len(), ..TextDiff::default() },
                dirty: Vec::new(),
                stats: TrackerStats { lines_reused: prev.ids.len(), ..stats },
            };
            *state = Some(prev);
            update
        };

        // The same captured frame again: nothing to look at.
        if frame.sequence != 0 && frame.sequence == prev.sequence {
            return Ok(unchanged(prev, stats, state));
        }
        let diff_start = Instant::now();
        let tiles = TileGrid::of(frame, self.options.tile_px);
        let (rects, fraction) = tiles.diff(&prev.tiles, frame.width, frame.height);
        stats.diff_time = diff_start.elapsed();
        stats.dirty_fraction = fraction;
        prev.sequence = frame.sequence;
        if rects.is_empty() {
            return Ok(unchanged(prev, stats, state));
        }
        prev.tiles = tiles;
        let dirty: Vec<Rect> = rects
            .iter()
            .map(|&(x, y, w, h)| {
                let p0 = frame.pixel_to_point(x as f64, y as f64);
                let p1 = frame.pixel_to_point((x + w) as f64, (y + h) as f64);
                Rect::new(p0.x, p0.y, p1.x - p0.x, p1.y - p0.y)
            })
            .collect();

        let lines = if fraction > self.options.full_pass_fraction {
            // (On any error below the state stays cleared, so the next update starts over
            // rather than trusting tiles whose text was never read.)
            let full = self.ocr.recognize_uncached(frame, opts)?;
            (stats.vision_calls, stats.full_pass) = (1, true);
            stats.lines_recognized = full.lines.len();
            full.lines
        } else {
            self.update_regions(frame, &mut prev, &dirty, opts, &mut stats)?
        };
        let result = Arc::new(self.ocr.finish(frame, lines, diff_start, opts));
        let (ids, diff) = identity.assign(&result.lines);
        prev.result = result.clone();
        prev.ids = ids.clone();
        *state = Some(prev);
        Ok(TextUpdate { result, ids, diff, dirty, stats })
    }

    /// Re-read the dirty rectangles and merge them into the previous lines.
    fn update_regions(
        &self,
        frame: &Frame,
        prev: &mut State,
        dirty: &[Rect],
        opts: &OcrOptions,
        stats: &mut TrackerStats,
    ) -> Result<Vec<TextLine>> {
        let scope = opts.region.and_then(|r| r.intersection(&frame.bounds)).unwrap_or(frame.bounds);
        let previous = &prev.result.lines;
        let mut clipped: Vec<Rect> = dirty.iter().filter_map(|d| d.intersection(&scope)).collect();
        if self.options.detect_first {
            // Only areas without previous text can be skipped: where text was, it must be
            // re-read to learn that it changed or went away.
            let mut kept = Vec::with_capacity(clipped.len());
            for d in clipped {
                let had_text = previous.iter().any(|l| l.bounds.intersects(&d));
                if !had_text {
                    stats.vision_calls += 1;
                    if self.ocr.detect_text_boxes(frame, Some(d))?.is_empty() {
                        continue;
                    }
                }
                kept.push(d);
            }
            clipped = kept;
        }
        let planned = VisionOcr::plan_regions(previous, &clipped, scope);
        let key = pixels_hash(frame, &planned);
        let hit = prev
            .cache
            .iter()
            .position(|c| c.key == key)
            .filter(|&i| pixels_hash(frame, &prev.cache[i].regions) == prev.cache[i].pixels);
        let (regions, fresh) = match hit {
            Some(i) => {
                // Move to the front (most recently used) and reuse its lines.
                let entry = prev.cache.remove(i).expect("index from position");
                let out = (entry.regions.clone(), entry.lines.clone());
                stats.lines_cached = entry.lines.len();
                prev.cache.push_front(entry);
                out
            }
            None => {
                let grown = self.ocr.recognize_grown(frame, previous, &clipped, scope, opts)?;
                stats.vision_calls += grown.rounds;
                stats.lines_recognized = grown.fresh.len();
                if self.options.region_cache > 0 {
                    prev.cache.truncate(self.options.region_cache - 1);
                    prev.cache.push_front(CachedRegions {
                        key,
                        regions: grown.regions.clone(),
                        pixels: pixels_hash(frame, &grown.regions),
                        lines: grown.fresh.clone(),
                    });
                }
                (grown.regions, grown.fresh)
            }
        };
        stats.regions = regions.len();
        let merged = merge_dirty(previous, &regions, fresh);
        stats.lines_reused = merged.len() - stats.lines_recognized - stats.lines_cached;
        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::PixelFormat;

    fn frame(w: u32, h: u32, paint: impl Fn(u32, u32) -> u8) -> Frame {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[paint(x, y), 0, 0, 255]);
            }
        }
        Frame::new(
            w,
            h,
            w as usize * 4,
            PixelFormat::Bgra8,
            Rect::new(0.0, 0.0, w as f64 / 2.0, h as f64 / 2.0),
            data,
        )
    }

    #[test]
    fn identical_frames_have_identical_tiles() {
        let a = TileGrid::of(&frame(300, 100, |x, y| (x ^ y) as u8), (128, 32));
        let b = TileGrid::of(&frame(300, 100, |x, y| (x ^ y) as u8), (128, 32));
        assert_eq!((a.cols, a.rows), (3, 4));
        assert_eq!(a, b);
        assert_eq!(a.diff(&b, 300, 100), (vec![], 0.0));
    }

    #[test]
    fn row_padding_does_not_affect_tiles() {
        let plain = frame(64, 16, |x, _| x as u8);
        let mut padded = Vec::new();
        for y in 0..16 {
            padded.extend_from_slice(plain.row(y));
            padded.extend_from_slice(&[y as u8; 20]);
        }
        let p = Frame::new(64, 16, 64 * 4 + 20, PixelFormat::Bgra8, plain.bounds, padded);
        assert_eq!(TileGrid::of(&plain, (32, 8)), TileGrid::of(&p, (32, 8)));
    }

    #[test]
    fn diff_localises_and_merges_changes() {
        let base = frame(640, 320, |_, _| 10);
        let grid = TileGrid::of(&base, (128, 32));
        // One pixel changes: exactly its tile is dirty.
        let one = TileGrid::of(&frame(640, 320, |x, y| if (x, y) == (300, 70) { 99 } else { 10 }), (128, 32));
        let (rects, fraction) = one.diff(&grid, 640, 320);
        assert_eq!(rects, vec![(256, 64, 128, 32)]);
        assert_eq!(fraction, 1.0 / 50.0);
        // A block spanning two columns and three rows merges into one rectangle.
        let block = TileGrid::of(
            &frame(640, 320, |x, y| if (200..300).contains(&x) && (40..100).contains(&y) { 99 } else { 10 }),
            (128, 32),
        );
        assert_eq!(block.diff(&grid, 640, 320).0, vec![(128, 32, 256, 96)]);
        // Edge tiles are clipped to the frame.
        let edge = TileGrid::of(&frame(600, 300, |x, y| if x == 599 && y == 299 { 1 } else { 0 }), (128, 32));
        let flat = TileGrid::of(&frame(600, 300, |_, _| 0), (128, 32));
        assert_eq!(edge.diff(&flat, 600, 300).0, vec![(512, 288, 88, 12)]);
    }

    #[test]
    fn pixel_hash_covers_only_the_regions() {
        let a = frame(200, 100, |_, _| 5);
        let b = frame(200, 100, |x, y| if x > 150 && y > 80 { 6 } else { 5 });
        let left = [Rect::new(0.0, 0.0, 50.0, 25.0)];
        let corner = [Rect::new(70.0, 35.0, 30.0, 15.0)];
        assert_eq!(pixels_hash(&a, &left), pixels_hash(&b, &left));
        assert_ne!(pixels_hash(&a, &corner), pixels_hash(&b, &corner));
        // Geometry is part of the key: the same flat pixels elsewhere hash differently.
        assert_ne!(pixels_hash(&a, &left), pixels_hash(&a, &[Rect::new(10.0, 0.0, 50.0, 25.0)]));
    }
}
