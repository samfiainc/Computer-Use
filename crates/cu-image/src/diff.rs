//! Telling frames apart cheaply, so an agent can skip or shrink redundant screenshots.
//!
//! * [`frames_equal`], [`content_hash`] — exact comparison.
//! * [`perceptual_hash`] / [`hamming_distance`] — a 64-bit gradient hash that survives
//!   rescaling and small rendering differences.
//! * [`diff`] — which tiles changed, merged into a few dirty rectangles.
//! * [`crop_to_changes`] — just the part of the new frame that differs.
//! * [`SettleDetector`] — has the screen stopped changing?

use std::sync::Arc;
use std::time::Duration;

use cu_core::{Error, Frame, Result};
use rayon::prelude::*;

use crate::util::{check_frame, crop_pixels, PixelRect, PAR_MIN_PIXELS};

/// Whether two frames show exactly the same pixels: same size, same format, identical bytes
/// (row padding is ignored). Runs at memory speed and returns early at the first difference.
pub fn frames_equal(a: &Frame, b: &Frame) -> bool {
    if a.width != b.width || a.height != b.height || a.format != b.format {
        return false;
    }
    if Arc::ptr_eq(&a.data, &b.data) && a.stride == b.stride {
        return true;
    }
    let rows = a.height as usize;
    let row_eq = |y: usize| a.row(y as u32) == b.row(y as u32);
    if a.width as usize * rows >= PAR_MIN_PIXELS {
        (0..rows).into_par_iter().with_min_len(32).all(row_eq)
    } else {
        (0..rows).all(row_eq)
    }
}

#[inline]
fn mix(mut h: u64) -> u64 {
    h ^= h >> 32;
    h = h.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    h ^= h >> 32;
    h = h.wrapping_mul(0xD6E8_FEB8_6659_FD93);
    h ^ (h >> 32)
}

/// Hash one row with four independent multiply lanes so the CPU can overlap them.
fn hash_row(row: &[u8], seed: u64) -> u64 {
    const K: [u64; 4] =
        [0x9E37_79B1_85EB_CA87, 0xC2B2_AE3D_27D4_EB4F, 0x1656_67B1_9E37_79F9, 0x27D4_EB2F_1656_67C5];
    let mut lanes = [seed ^ K[0], seed ^ K[1], seed ^ K[2], seed ^ K[3]];
    let mut chunks = row.chunks_exact(32);
    for c in &mut chunks {
        for (i, lane) in lanes.iter_mut().enumerate() {
            let w = u64::from_le_bytes(c[i * 8..i * 8 + 8].try_into().unwrap());
            *lane = (*lane ^ w).wrapping_mul(K[i]).rotate_left(29);
        }
    }
    let mut h = lanes[0] ^ lanes[1].rotate_left(17) ^ lanes[2].rotate_left(31) ^ lanes[3].rotate_left(47);
    for c in chunks.remainder().chunks(8) {
        let mut buf = [0u8; 8];
        buf[..c.len()].copy_from_slice(c);
        h = (h ^ u64::from_le_bytes(buf)).wrapping_mul(K[0]).rotate_left(29);
    }
    mix(h ^ row.len() as u64)
}

/// A 64-bit hash of the frame's exact pixel content, size and format (row padding is ignored;
/// `bounds`, timestamps and sequence numbers are not hashed). Equal frames hash equal; it is
/// not cryptographic. Stable within a process and across thread counts, but not guaranteed
/// across crate versions.
pub fn content_hash(frame: &Frame) -> u64 {
    const BAND: usize = 64;
    let rows = frame.height as usize;
    let band_hash = |b: usize| {
        let mut h = b as u64;
        for y in b * BAND..((b + 1) * BAND).min(rows) {
            h = hash_row(frame.row(y as u32), h);
        }
        h
    };
    let bands = rows.div_ceil(BAND);
    let hashes: Vec<u64> = if frame.width as usize * rows >= PAR_MIN_PIXELS {
        (0..bands).into_par_iter().map(band_hash).collect()
    } else {
        (0..bands).map(band_hash).collect()
    };
    let header = (frame.width as u64) << 32
        | (frame.height as u64) << 1
        | (frame.format == cu_core::PixelFormat::Rgba8) as u64;
    hashes.iter().fold(mix(header), |acc, h| mix(acc ^ h).wrapping_add(*h))
}

/// A 64-bit perceptual "difference hash": the frame is reduced to a 9×8 grid of average
/// brightness and each bit records whether a cell is darker than its right-hand neighbour.
/// Similar-looking frames (rescaled, recompressed, slightly shifted colours) differ in only a
/// few bits — compare with [`hamming_distance`]. Costs microseconds regardless of frame size
/// because it samples a fixed grid of pixels.
pub fn perceptual_hash(frame: &Frame) -> u64 {
    const SAMPLES: u32 = 12;
    let (w, h) = (frame.width, frame.height);
    if w == 0 || h == 0 {
        return 0;
    }
    let mut cells = [[0u32; 9]; 8];
    for (cy, row) in cells.iter_mut().enumerate() {
        for (cx, cell) in row.iter_mut().enumerate() {
            let mut sum = 0u32;
            for sy in 0..SAMPLES {
                // Sample centres spread evenly through the cell.
                let y =
                    ((cy as u64 * SAMPLES as u64 + sy as u64) * 2 + 1) * h as u64 / (8 * SAMPLES as u64 * 2);
                for sx in 0..SAMPLES {
                    let x = ((cx as u64 * SAMPLES as u64 + sx as u64) * 2 + 1) * w as u64
                        / (9 * SAMPLES as u64 * 2);
                    let [r, g, b, _] = frame.rgba(x as u32, y as u32);
                    sum += 77 * r as u32 + 150 * g as u32 + 29 * b as u32;
                }
            }
            *cell = sum;
        }
    }
    let mut bits = 0u64;
    for row in &cells {
        for x in 0..8 {
            bits = bits << 1 | (row[x] < row[x + 1]) as u64;
        }
    }
    bits
}

/// Number of differing bits between two [`perceptual_hash`] values (0 = same, 64 = inverse).
/// As a rule of thumb, ≤ 5 means "the same screen".
#[inline]
pub fn hamming_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

/// Parameters for [`diff`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiffOptions {
    /// Tile edge in pixels. Smaller tiles give tighter rectangles at slightly more cost.
    pub tile: u32,
    /// A pixel counts as changed if any channel differs by more than this. 0 = exact, and
    /// fastest (plain memory comparison).
    pub tolerance: u8,
    /// At most this many rectangles are reported; the closest ones are merged to get there.
    pub max_rects: usize,
    /// Two rectangles are merged when their bounding box wastes at most this fraction of
    /// extra area (0.25 = the union may be 25% larger than the two areas combined).
    pub merge_slack: f64,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self { tile: 32, tolerance: 0, max_rects: 8, merge_slack: 0.25 }
    }
}

/// The result of [`diff`].
#[derive(Debug, Clone, PartialEq)]
pub struct FrameDiff {
    /// Dirty rectangles in pixels, aligned to the tile grid and clipped to the frame. They
    /// cover every changed pixel and do not overlap each other's changed tiles.
    pub rects: Vec<PixelRect>,
    /// The bounding box of all changes, or `None` if nothing changed.
    pub bounding: Option<PixelRect>,
    /// How many tiles contained a change.
    pub changed_tiles: usize,
    /// How many tiles the frame was divided into.
    pub total_tiles: usize,
}

impl FrameDiff {
    /// No pixel changed (beyond the tolerance).
    pub fn is_identical(&self) -> bool {
        self.changed_tiles == 0
    }

    /// Fraction of tiles that changed, 0.0..=1.0.
    pub fn changed_fraction(&self) -> f64 {
        if self.total_tiles == 0 {
            0.0
        } else {
            self.changed_tiles as f64 / self.total_tiles as f64
        }
    }

    /// Total area of the dirty rectangles in pixels.
    pub fn dirty_area(&self) -> u64 {
        self.rects.iter().map(PixelRect::area).sum()
    }
}

#[inline]
fn differs(a: &[u8], b: &[u8], tolerance: u8) -> bool {
    if tolerance == 0 {
        return a != b;
    }
    if a == b {
        return false;
    }
    // Branch-free max so the loop vectorises.
    let mut max = 0u8;
    for (x, y) in a.iter().zip(b) {
        max = max.max(x.abs_diff(*y));
    }
    max > tolerance
}

/// Mark which tiles of one tile-row differ.
fn scan_tile_row(a: &Frame, b: &Frame, ty: usize, tile: usize, tolerance: u8, flags: &mut [bool]) {
    let (w, h) = (a.width as usize, a.height as usize);
    let (y0, y1) = (ty * tile, ((ty + 1) * tile).min(h));
    let mut remaining = flags.len();
    for y in y0..y1 {
        let (ra, rb) = (a.row(y as u32), b.row(y as u32));
        // Unchanged rows (the common case) cost one memcmp.
        if ra == rb {
            continue;
        }
        for (tx, flag) in flags.iter_mut().enumerate() {
            if *flag {
                continue;
            }
            let (x0, x1) = (tx * tile * 4, ((tx + 1) * tile).min(w) * 4);
            if differs(&ra[x0..x1], &rb[x0..x1], tolerance) {
                *flag = true;
                remaining -= 1;
            }
        }
        if remaining == 0 {
            break;
        }
    }
}

fn waste(a: &PixelRect, b: &PixelRect) -> (u64, u64) {
    (a.union(b).area(), a.area() + b.area())
}

/// Turn a grid of changed tiles into merged pixel rectangles.
fn merge_tiles(
    flags: &[bool],
    cols: usize,
    tile: u32,
    width: u32,
    height: u32,
    opts: &DiffOptions,
) -> Vec<PixelRect> {
    // 1. Horizontal runs per tile row, extended downward while the run repeats exactly.
    let mut rects: Vec<PixelRect> = Vec::new();
    let mut open: Vec<usize> = Vec::new(); // indices into `rects` still growing
    for (ty, row) in flags.chunks_exact(cols).enumerate() {
        let mut next_open = Vec::new();
        let mut tx = 0;
        while tx < cols {
            if !row[tx] {
                tx += 1;
                continue;
            }
            let start = tx;
            while tx < cols && row[tx] {
                tx += 1;
            }
            let (x, w) = (start as u32, (tx - start) as u32);
            match open.iter().find(|&&i| rects[i].x == x && rects[i].width == w) {
                Some(&i) => {
                    rects[i].height += 1;
                    next_open.push(i);
                }
                None => {
                    rects.push(PixelRect::new(x, ty as u32, w, 1));
                    next_open.push(rects.len() - 1);
                }
            }
        }
        open = next_open;
    }
    // Tile units → pixels, clipped to the frame.
    for r in &mut rects {
        // Saturating: a tile size near u32::MAX must clip, not wrap.
        let (x, y) = (r.x.saturating_mul(tile), r.y.saturating_mul(tile));
        *r = PixelRect::new(
            x,
            y,
            r.width.saturating_mul(tile).min(width - x),
            r.height.saturating_mul(tile).min(height - y),
        );
    }
    // 2. Pathologically fragmented diffs are not worth describing piecewise.
    if rects.len() > 512 {
        let all = rects.iter().fold(PixelRect::default(), |acc, r| acc.union(r));
        return vec![all];
    }
    // 3. Merge pairs whose bounding box wastes little area. A rectangle that grew is checked
    //    again against everything before moving on, and passes repeat until nothing merges,
    //    so this costs O(n²) per pass rather than restarting from scratch after every merge.
    let mergeable = |a: &PixelRect, b: &PixelRect| {
        let (union, sum) = waste(a, b);
        union as f64 <= sum as f64 * (1.0 + opts.merge_slack)
    };
    let mut merged = true;
    while merged {
        merged = false;
        let mut i = 0;
        while i < rects.len() {
            let mut j = i + 1;
            while j < rects.len() {
                if mergeable(&rects[i], &rects[j]) {
                    rects[i] = rects[i].union(&rects[j]);
                    rects.swap_remove(j);
                    merged = true;
                    j = i + 1;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
    }
    // 4. Still too many: repeatedly merge the pair whose union wastes the least area. Each
    //    rectangle caches its cheapest partner, so a merge only rescans the rectangles whose
    //    partner just changed: about O(n²) overall instead of O(n³) (a few hundred fragments
    //    took tens of milliseconds the naive way).
    let max = opts.max_rects.max(1);
    if rects.len() > max {
        let extra = |a: &PixelRect, b: &PixelRect| {
            let (union, sum) = waste(a, b);
            union.saturating_sub(sum)
        };
        let n = rects.len();
        let mut alive = vec![true; n];
        let best_partner = |k: usize, rects: &[PixelRect], alive: &[bool]| {
            let mut best = (u64::MAX, usize::MAX);
            for (m, r) in rects.iter().enumerate() {
                if m != k && alive[m] {
                    let c = extra(&rects[k], r);
                    if c < best.0 {
                        best = (c, m);
                    }
                }
            }
            best
        };
        let mut best: Vec<(u64, usize)> = (0..n).map(|k| best_partner(k, &rects, &alive)).collect();
        let mut count = n;
        while count > max {
            let i = (0..n).filter(|&k| alive[k]).min_by_key(|&k| (best[k].0, k)).expect("count > max >= 1");
            let j = best[i].1;
            rects[i] = rects[i].union(&rects[j]);
            alive[j] = false;
            count -= 1;
            best[i] = best_partner(i, &rects, &alive);
            for k in 0..n {
                if !alive[k] || k == i {
                    continue;
                }
                if best[k].1 == i || best[k].1 == j {
                    best[k] = best_partner(k, &rects, &alive);
                } else {
                    let c = extra(&rects[k], &rects[i]);
                    if c < best[k].0 || (c == best[k].0 && i < best[k].1) {
                        best[k] = (c, i);
                    }
                }
            }
        }
        let mut k = 0;
        rects.retain(|_| {
            k += 1;
            alive[k - 1]
        });
    }
    rects.sort_by_key(|r| (r.y, r.x));
    rects
}

/// Find what changed between two frames of the same size and format.
///
/// The frames are compared tile by tile; changed tiles are merged into at most
/// `options.max_rects` rectangles. Errors if the frames differ in size or pixel format.
pub fn diff(a: &Frame, b: &Frame, options: &DiffOptions) -> Result<FrameDiff> {
    check_frame(a)?;
    check_frame(b)?;
    if a.width != b.width || a.height != b.height || a.format != b.format {
        return Err(Error::InvalidArgument(format!(
            "cannot diff {}x{} {:?} against {}x{} {:?}",
            a.width, a.height, a.format, b.width, b.height, b.format
        )));
    }
    let tile = options.tile.max(1) as usize;
    let (w, h) = (a.width as usize, a.height as usize);
    let (cols, rows) = (w.div_ceil(tile), h.div_ceil(tile));
    let total = cols * rows;
    if total == 0 || (Arc::ptr_eq(&a.data, &b.data) && a.stride == b.stride) {
        return Ok(FrameDiff { rects: Vec::new(), bounding: None, changed_tiles: 0, total_tiles: total });
    }
    let mut flags = vec![false; total];
    let scan = |(ty, row): (usize, &mut [bool])| scan_tile_row(a, b, ty, tile, options.tolerance, row);
    if w * h >= PAR_MIN_PIXELS {
        flags.par_chunks_mut(cols).enumerate().for_each(scan);
    } else {
        flags.chunks_mut(cols).enumerate().for_each(scan);
    }
    let changed_tiles = flags.iter().filter(|f| **f).count();
    let rects = if changed_tiles == 0 {
        Vec::new()
    } else {
        merge_tiles(&flags, cols, tile as u32, a.width, a.height, options)
    };
    let bounding = rects.iter().copied().reduce(|acc, r| acc.union(&r));
    Ok(FrameDiff { rects, bounding, changed_tiles, total_tiles: total })
}

/// The part of `current` that differs from `previous`: the bounding box of all changes, grown
/// by `padding` pixels for context, as a cropped frame whose `bounds` say where it sits on
/// screen. Returns `None` when nothing changed.
///
/// Errors if the frames differ in size or format (send the whole frame in that case).
pub fn crop_to_changes(
    previous: &Frame,
    current: &Frame,
    options: &DiffOptions,
    padding: u32,
) -> Result<Option<Frame>> {
    let d = diff(previous, current, options)?;
    match d.bounding {
        None => Ok(None),
        Some(r) => crop_pixels(current, r.expand(padding, current.width, current.height)).map(Some),
    }
}

/// Parameters for [`SettleDetector`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SettleOptions {
    /// How many consecutive frames must match their predecessor.
    pub stable_frames: u32,
    /// Additionally require the calm to have lasted this long, measured between the frames'
    /// `captured_at` timestamps.
    pub stable_for: Option<Duration>,
    /// Frames count as matching while at most this fraction of tiles changed. The default
    /// tolerates a blinking caret or a ticking clock.
    pub max_changed_fraction: f64,
    /// How frames are compared.
    pub diff: DiffOptions,
}

impl Default for SettleOptions {
    fn default() -> Self {
        Self { stable_frames: 2, stable_for: None, max_changed_fraction: 0.001, diff: DiffOptions::default() }
    }
}

/// What [`SettleDetector::push`] learned from one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SettleStatus {
    /// The screen has been calm for long enough.
    pub settled: bool,
    /// Fraction of tiles that differed from the previous frame (1.0 for the first frame or
    /// after a size change).
    pub changed_fraction: f64,
    /// Consecutive calm frames so far.
    pub stable_frames: u32,
}

/// Decides when the screen has stopped changing — e.g. after a click, feed it frames until
/// [`SettleStatus::settled`] before taking the screenshot the model will see.
///
/// It holds a clone of the last frame (cheap: pixel buffers are shared).
#[derive(Debug, Clone)]
pub struct SettleDetector {
    options: SettleOptions,
    last: Option<Frame>,
    calm_since: Option<std::time::SystemTime>,
    stable: u32,
}

impl SettleDetector {
    /// A detector with nothing pushed yet (so not settled).
    pub fn new(options: SettleOptions) -> Self {
        Self { options, last: None, calm_since: None, stable: 0 }
    }

    /// Feed the next frame in capture order.
    pub fn push(&mut self, frame: &Frame) -> SettleStatus {
        let changed_fraction = match &self.last {
            Some(prev) if prev.sequence == frame.sequence && Arc::ptr_eq(&prev.data, &frame.data) => 0.0,
            Some(prev) => diff(prev, frame, &self.options.diff).map(|d| d.changed_fraction()).unwrap_or(1.0),
            None => 1.0,
        };
        if self.last.is_some() && changed_fraction <= self.options.max_changed_fraction {
            self.stable += 1;
            // The calm began with the previous frame.
            if self.calm_since.is_none() {
                self.calm_since = self.last.as_ref().map(|f| f.captured_at);
            }
        } else {
            self.stable = 0;
            self.calm_since = None;
        }
        self.last = Some(frame.clone());
        SettleStatus { settled: self.is_settled(), changed_fraction, stable_frames: self.stable }
    }

    /// Whether the frames pushed so far end in a long enough calm stretch.
    pub fn is_settled(&self) -> bool {
        if self.stable < self.options.stable_frames.max(1) {
            return false;
        }
        match (self.options.stable_for, self.calm_since, &self.last) {
            (Some(need), Some(since), Some(last)) => {
                last.captured_at.duration_since(since).is_ok_and(|d| d >= need)
            }
            (Some(_), _, _) => false,
            (None, _, _) => true,
        }
    }

    /// The most recently pushed frame.
    pub fn last_frame(&self) -> Option<&Frame> {
        self.last.as_ref()
    }

    /// Forget everything, e.g. after issuing a new action.
    pub fn reset(&mut self) {
        self.last = None;
        self.calm_since = None;
        self.stable = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth;
    use cu_core::{PixelFormat, Rect};
    use proptest::prelude::*;

    fn solid(w: u32, h: u32, pad: usize, v: u8) -> Frame {
        let stride = w as usize * 4 + pad;
        Frame::new(
            w,
            h,
            stride,
            PixelFormat::Bgra8,
            Rect::new(0.0, 0.0, w as f64, h as f64),
            vec![v; stride * h as usize],
        )
    }

    fn with_pixel(f: &Frame, x: u32, y: u32, delta: u8) -> Frame {
        let mut data = f.data.to_vec();
        let i = y as usize * f.stride + x as usize * 4;
        data[i] = data[i].wrapping_add(delta);
        Frame { data: data.into(), ..f.clone() }
    }

    #[test]
    fn equality_ignores_padding_but_not_pixels_or_shape() {
        let a = solid(50, 20, 0, 7);
        assert!(frames_equal(&a, &a.clone()));
        // Same pixels, different stride and garbage padding.
        let mut padded = vec![0x55u8; (50 * 4 + 16) * 20];
        for y in 0..20 {
            padded[y * 216..y * 216 + 200].fill(7);
        }
        let b = Frame::new(50, 20, 216, PixelFormat::Bgra8, a.bounds, padded);
        assert!(frames_equal(&a, &b));
        assert_eq!(content_hash(&a), content_hash(&b));
        assert!(!frames_equal(&a, &with_pixel(&a, 49, 19, 1)));
        assert_ne!(content_hash(&a), content_hash(&with_pixel(&a, 49, 19, 1)));
        assert!(!frames_equal(&a, &solid(20, 50, 0, 7)));
        assert_ne!(content_hash(&a), content_hash(&solid(20, 50, 0, 7)));
        assert!(!frames_equal(&a, &Frame { format: PixelFormat::Rgba8, ..a.clone() }));
        assert_ne!(content_hash(&a), content_hash(&Frame { format: PixelFormat::Rgba8, ..a.clone() }));
    }

    #[test]
    fn content_hash_sees_every_byte_and_row_order() {
        let f = synth::noise(67, 131, 1);
        let base = content_hash(&f);
        for (x, y) in [(0, 0), (66, 0), (0, 130), (66, 130), (33, 64), (5, 63), (5, 65)] {
            for ch in 0..4 {
                let mut data = f.data.to_vec();
                data[y * f.stride + x * 4 + ch] ^= 1;
                assert_ne!(content_hash(&Frame { data: data.into(), ..f.clone() }), base, "({x},{y})[{ch}]");
            }
        }
        // Swapping two rows changes the hash.
        let mut data = f.data.to_vec();
        let (a, b) = data.split_at_mut(f.stride);
        a.swap_with_slice(&mut b[..f.stride]);
        assert_ne!(content_hash(&Frame { data: data.into(), ..f.clone() }), base);
        // Large frames take the parallel path and agree with themselves.
        let big = synth::noise(800, 600, 2);
        assert_eq!(content_hash(&big), content_hash(&big.clone()));
        assert!(frames_equal(&big, &Frame { data: big.data.to_vec().into(), ..big.clone() }));
        assert!(!frames_equal(&big, &with_pixel(&big, 799, 599, 1)));
    }

    #[test]
    fn perceptual_hash_survives_scaling_and_spots_real_change() {
        let f = synth::desktop(1280, 800);
        let h = perceptual_hash(&f);
        let small = crate::scale::resize(&f, 640, 400, crate::scale::Filter::Box).unwrap();
        assert!(hamming_distance(h, perceptual_hash(&small)) <= 4);
        let rgba = crate::convert::to_format(&f, PixelFormat::Rgba8);
        assert_eq!(h, perceptual_hash(&rgba));
        // A tiny change does not move it; a different picture does.
        assert!(hamming_distance(h, perceptual_hash(&with_pixel(&f, 10, 10, 9))) <= 1);
        let other = synth::repaint(&f, PixelRect::new(0, 0, 1280, 800), 3);
        assert!(hamming_distance(h, perceptual_hash(&other)) >= 12);
        assert_eq!(perceptual_hash(&solid(0, 0, 0, 0)), 0);
        assert_eq!(perceptual_hash(&solid(3, 2, 0, 9)), 0);
    }

    #[test]
    fn diff_reports_tile_aligned_rects() {
        let a = solid(200, 100, 8, 10);
        let opts = DiffOptions { tile: 16, ..DiffOptions::default() };
        let same = diff(&a, &a.clone(), &opts).unwrap();
        assert!(same.is_identical() && same.rects.is_empty() && same.bounding.is_none());
        assert_eq!(same.total_tiles, 13 * 7);
        // Deep copy, no change.
        assert!(diff(&a, &with_pixel(&a, 0, 0, 0), &opts).unwrap().is_identical());

        let d = diff(&a, &with_pixel(&a, 37, 50, 1), &opts).unwrap();
        assert_eq!(d.rects, vec![PixelRect::new(32, 48, 16, 16)]);
        assert_eq!((d.changed_tiles, d.bounding), (1, Some(PixelRect::new(32, 48, 16, 16))));
        assert!((d.changed_fraction() - 1.0 / 91.0).abs() < 1e-12);

        // The last column/row of tiles is clipped to the frame (200 = 12*16 + 8, 100 = 6*16 + 4).
        let d = diff(&a, &with_pixel(&a, 199, 99, 1), &opts).unwrap();
        assert_eq!(d.rects, vec![PixelRect::new(192, 96, 8, 4)]);
    }

    #[test]
    fn nearby_changes_merge_and_distant_ones_stay_apart() {
        let a = solid(640, 480, 0, 0);
        let opts = DiffOptions { tile: 16, ..DiffOptions::default() };
        // A 3x2-tile block: one rect.
        let mut b = a.clone();
        for (x, y) in [(100, 100), (116, 100), (132, 100), (100, 116), (116, 116), (132, 116)] {
            b = with_pixel(&b, x, y, 1);
        }
        let d = diff(&a, &b, &opts).unwrap();
        assert_eq!(d.rects, vec![PixelRect::new(96, 96, 48, 32)]);
        assert_eq!(d.changed_tiles, 6);

        // Two far-apart changes: two rects, bounding box spans both.
        let b = with_pixel(&with_pixel(&a, 5, 5, 1), 600, 470, 1);
        let d = diff(&a, &b, &opts).unwrap();
        assert_eq!(d.rects, vec![PixelRect::new(0, 0, 16, 16), PixelRect::new(592, 464, 16, 16)]);
        assert_eq!(d.bounding, Some(PixelRect::new(0, 0, 608, 480)));
        assert_eq!(d.dirty_area(), 512);

        // An L shape merges into its bounding box when slack allows, not when it does not.
        let mut b = a.clone();
        for (x, y) in [(0, 0), (16, 0), (32, 0), (0, 16)] {
            b = with_pixel(&b, x, y, 1);
        }
        let loose =
            diff(&a, &b, &DiffOptions { tile: 16, merge_slack: 0.6, ..DiffOptions::default() }).unwrap();
        assert_eq!(loose.rects, vec![PixelRect::new(0, 0, 48, 32)]);
        let tight =
            diff(&a, &b, &DiffOptions { tile: 16, merge_slack: 0.0, ..DiffOptions::default() }).unwrap();
        assert_eq!(tight.rects, vec![PixelRect::new(0, 0, 48, 16), PixelRect::new(0, 16, 16, 16)]);
    }

    #[test]
    fn max_rects_is_enforced_and_coverage_is_kept() {
        let a = solid(640, 480, 0, 0);
        let mut b = a.clone();
        let spots: Vec<(u32, u32)> = (0..12).map(|i| (i * 53 % 640, i * 97 % 480)).collect();
        for &(x, y) in &spots {
            b = with_pixel(&b, x, y, 1);
        }
        for max in [1usize, 3, 8, 100] {
            let d = diff(
                &a,
                &b,
                &DiffOptions { tile: 16, max_rects: max, merge_slack: 0.0, ..DiffOptions::default() },
            )
            .unwrap();
            assert!(d.rects.len() <= max);
            for &(x, y) in &spots {
                assert!(
                    d.rects.iter().any(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom()),
                    "({x},{y}) lost at max={max}"
                );
            }
        }
    }

    #[test]
    fn tolerance_ignores_small_differences() {
        let a = solid(64, 64, 0, 100);
        let b = with_pixel(&a, 10, 10, 3);
        assert!(!diff(&a, &b, &DiffOptions::default()).unwrap().is_identical());
        assert!(diff(&a, &b, &DiffOptions { tolerance: 3, ..DiffOptions::default() })
            .unwrap()
            .is_identical());
        assert!(!diff(&a, &b, &DiffOptions { tolerance: 2, ..DiffOptions::default() })
            .unwrap()
            .is_identical());
    }

    #[test]
    fn mismatched_frames_are_an_error() {
        let a = solid(8, 8, 0, 0);
        // Absurd tile sizes clip to the frame instead of overflowing.
        for tile in [0, 7, 9, u32::MAX / 2, u32::MAX] {
            let d =
                diff(&a, &with_pixel(&a, 7, 7, 1), &DiffOptions { tile, ..DiffOptions::default() }).unwrap();
            let r = d.bounding.unwrap();
            assert!(r.right() <= 8 && r.bottom() <= 8 && r.x <= 7 && r.y <= 7, "tile {tile}: {r:?}");
        }
        assert!(diff(&a, &solid(8, 9, 0, 0), &DiffOptions::default()).is_err());
        assert!(
            diff(&a, &Frame { format: PixelFormat::Rgba8, ..a.clone() }, &DiffOptions::default()).is_err()
        );
        assert!(crop_to_changes(&a, &solid(9, 8, 0, 0), &DiffOptions::default(), 0).is_err());
        let empty = solid(0, 0, 0, 0);
        assert!(diff(&empty, &empty, &DiffOptions::default()).unwrap().is_identical());
    }

    #[test]
    fn large_frame_diff_finds_a_repainted_region() {
        let a = synth::desktop(1280, 800);
        let r = PixelRect::new(300, 200, 100, 60);
        let b = synth::repaint(&a, r, 9);
        let d = diff(&a, &b, &DiffOptions::default()).unwrap();
        // 32 px tiles: x 288..416, y 192..288.
        assert_eq!(d.rects, vec![PixelRect::new(288, 192, 128, 96)]);
        let c = crop_to_changes(&a, &b, &DiffOptions::default(), 0).unwrap().unwrap();
        assert_eq!((c.width, c.height), (128, 96));
        assert_eq!(c.bounds, Rect::new(144.0, 96.0, 64.0, 48.0));
        assert_eq!(c.rgba(12, 8), b.rgba(300, 200));
        let padded = crop_to_changes(&a, &b, &DiffOptions::default(), 10_000).unwrap().unwrap();
        assert_eq!((padded.width, padded.height), (1280, 800));
        assert!(crop_to_changes(&a, &a.clone(), &DiffOptions::default(), 4).unwrap().is_none());
    }

    #[test]
    fn settle_detector_waits_for_calm() {
        let a = solid(320, 320, 0, 0);
        let b = with_pixel(&a, 5, 5, 1);
        let mut d =
            SettleDetector::new(SettleOptions { max_changed_fraction: 0.0, ..SettleOptions::default() });
        assert!(!d.is_settled());
        let s = d.push(&a);
        assert_eq!((s.settled, s.changed_fraction, s.stable_frames), (false, 1.0, 0));
        assert!(!d.push(&b).settled); // changed
        assert_eq!(d.push(&b).stable_frames, 1);
        let s = d.push(&b);
        assert_eq!((s.settled, s.stable_frames, s.changed_fraction), (true, 2, 0.0));
        assert!(!d.push(&a).settled); // any change resets
        assert!(d.last_frame().is_some());
        d.reset();
        assert!(d.last_frame().is_none() && !d.is_settled());
        // A size change counts as a full change.
        d.push(&a);
        assert_eq!(d.push(&solid(100, 100, 0, 0)).changed_fraction, 1.0);
    }

    #[test]
    fn settle_detector_tolerates_a_blinking_caret_and_honours_durations() {
        let a = solid(640, 640, 0, 0); // 400 tiles
        let caret = with_pixel(&a, 5, 5, 1);
        let mut d =
            SettleDetector::new(SettleOptions { max_changed_fraction: 0.01, ..SettleOptions::default() });
        d.push(&a);
        d.push(&caret);
        assert!(d.push(&a).settled);

        let t0 = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let at = |ms: u64| Frame { captured_at: t0 + Duration::from_millis(ms), ..a.clone() };
        let mut d = SettleDetector::new(SettleOptions {
            stable_frames: 1,
            stable_for: Some(Duration::from_millis(100)),
            ..SettleOptions::default()
        });
        assert!(!d.push(&at(0)).settled);
        assert!(!d.push(&at(40)).settled);
        assert!(!d.push(&at(80)).settled);
        assert!(d.push(&at(120)).settled);
        // A change restarts the clock.
        assert!(
            !d.push(&Frame { captured_at: t0 + Duration::from_millis(130), ..solid(640, 640, 0, 9) }).settled
        );
        assert!(
            !d.push(&Frame { captured_at: t0 + Duration::from_millis(200), ..solid(640, 640, 0, 9) }).settled
        );
        assert!(
            d.push(&Frame { captured_at: t0 + Duration::from_millis(240), ..solid(640, 640, 0, 9) }).settled
        );
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        #[test]
        fn dirty_rects_cover_every_changed_pixel(
            w in 1u32..90, h in 1u32..90, tile in 1u32..40, max_rects in 1usize..6,
            changes in proptest::collection::vec((0u32..90, 0u32..90), 0..12)
        ) {
            let a = solid(w, h, 4, 0);
            let mut b = a.clone();
            let mut pts = Vec::new();
            for (x, y) in changes {
                let (x, y) = (x % w, y % h);
                if !pts.contains(&(x, y)) {
                    b = with_pixel(&b, x, y, 1);
                    pts.push((x, y));
                }
            }
            let d = diff(&a, &b, &DiffOptions { tile, max_rects, ..DiffOptions::default() }).unwrap();
            prop_assert_eq!(d.is_identical(), pts.is_empty());
            prop_assert!(d.rects.len() <= max_rects);
            for r in &d.rects {
                prop_assert!(!r.is_empty() && r.right() <= w && r.bottom() <= h);
            }
            for (x, y) in pts {
                prop_assert!(d.rects.iter().any(|r| x >= r.x && x < r.right() && y >= r.y && y < r.bottom()));
            }
            prop_assert_eq!(frames_equal(&a, &b), d.is_identical());
        }
    }
}
