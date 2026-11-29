//! Inter-frame delta encoding.
//!
//! Consecutive screenshots are mostly identical: a caret blinks, a button highlights, a line of
//! text appears. A **delta blob** stores only the tiles that differ from a base frame (the
//! previous stored frame of the same size), encoded with the trajectory's ordinary frame codec.
//! Every [`DeltaOptions::keyframe_interval`] frames, or when too much of the screen changed, a
//! full **keyframe** is stored instead, which bounds how many blobs a reader must touch to
//! rebuild any frame.
//!
//! Blob layout (codec name `delta`, format 1.1), all integers little-endian:
//!
//! ```text
//! "CUD1" | base hash:16 | width:u32 | height:u32 | tile:u16
//!        | codec name len:u8 | codec name | tile count:u32 | tile index:u32 × count
//!        | the changed tiles stacked top to bottom as one `tile` × (`tile` × count) image,
//!          encoded with the named codec (tiles on the right/bottom edge are zero-padded)
//! ```
//!
//! Tile indices are row-major and strictly increasing. The content hash that names the blob is
//! still the hash of the full frame's pixels, so deduplication and references are unaffected.

use std::sync::Arc;

use cu_core::{Frame, PixelFormat, Rect};

use crate::codec::{Codecs, FrameEncoder};
use crate::error::{RecordError, Result};
use crate::hash::ContentHash;

/// Codec name under which delta blobs are stored.
pub const DELTA_CODEC: &str = "delta";
const MAGIC: &[u8; 4] = b"CUD1";
/// Longest chain of deltas a reader will follow before declaring the file corrupt.
pub(crate) const MAX_CHAIN: usize = 1024;

/// Delta-encoding settings for a writer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeltaOptions {
    /// Tile edge in pixels. Smaller tiles isolate changes better; larger ones compress better.
    pub tile: u16,
    /// Store a full frame at least this often (1 = every frame is a keyframe).
    pub keyframe_interval: u32,
    /// Store a full frame when more than this fraction of the tiles changed.
    pub max_changed_fraction: f64,
}

impl Default for DeltaOptions {
    fn default() -> Self {
        DeltaOptions { tile: 64, keyframe_interval: 30, max_changed_fraction: 0.4 }
    }
}

fn tiles_across(len: u32, tile: u32) -> u32 {
    len.div_ceil(tile)
}

/// Row-major indices of the `tile`-sized tiles in which `a` and `b` differ. Both frames must
/// have the same dimensions.
pub(crate) fn changed_tiles(a: &Frame, b: &Frame, tile: u16) -> Vec<u32> {
    debug_assert_eq!((a.width, a.height), (b.width, b.height));
    let tile = u32::from(tile.max(1));
    let cols = tiles_across(a.width, tile);
    let mut out = Vec::new();
    let mut dirty = vec![false; cols as usize];
    let step = tile as usize * 4;
    for ty in 0..tiles_across(a.height, tile) {
        dirty.fill(false);
        for y in ty * tile..((ty + 1) * tile).min(a.height) {
            let (ra, rb) = (a.row(y), b.row(y));
            // Identical rows (the common case) cost one memcmp.
            if ra == rb {
                continue;
            }
            for (tx, (ca, cb)) in ra.chunks(step).zip(rb.chunks(step)).enumerate() {
                if !dirty[tx] && ca != cb {
                    dirty[tx] = true;
                }
            }
        }
        out.extend(dirty.iter().enumerate().filter(|(_, d)| **d).map(|(tx, _)| ty * cols + tx as u32));
    }
    out
}

/// Encode the listed tiles of `frame` as a delta against the frame named `base`.
pub(crate) fn encode(
    frame: &Frame,
    base: ContentHash,
    tiles: &[u32],
    tile: u16,
    inner: &dyn FrameEncoder,
    out: &mut Vec<u8>,
) -> Result<()> {
    let t = u32::from(tile.max(1));
    let cols = tiles_across(frame.width, t);
    let name = inner.name().as_bytes();
    let name_len = u8::try_from(name.len())
        .map_err(|_| RecordError::InvalidArgument("codec name longer than 255 bytes".into()))?;
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&base.to_bytes());
    out.extend_from_slice(&frame.width.to_le_bytes());
    out.extend_from_slice(&frame.height.to_le_bytes());
    out.extend_from_slice(&(t as u16).to_le_bytes());
    out.push(name_len);
    out.extend_from_slice(name);
    out.extend_from_slice(&(tiles.len() as u32).to_le_bytes());
    for i in tiles {
        out.extend_from_slice(&i.to_le_bytes());
    }
    // Stack the tiles into one strip image for the inner codec.
    let (ts, row) = (t as usize, t as usize * 4);
    let mut strip = vec![0u8; row * ts * tiles.len()];
    for (k, &i) in tiles.iter().enumerate() {
        let (tx, ty) = (i % cols, i / cols);
        let x0 = (tx * t) as usize * 4;
        let w = ((tx + 1) * t).min(frame.width) as usize * 4 - x0;
        for dy in 0..t.min(frame.height.saturating_sub(ty * t)) {
            let src = &frame.row(ty * t + dy)[x0..x0 + w];
            let at = (k * ts + dy as usize) * row;
            strip[at..at + w].copy_from_slice(src);
        }
    }
    let strip = Frame::new(t, t * tiles.len() as u32, row, frame.format, Rect::default(), strip);
    inner.encode(&strip, out)
}

/// The fixed part of a delta blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeltaHeader<'a> {
    pub base: ContentHash,
    pub width: u32,
    pub height: u32,
    pub tile: u32,
    pub codec: &'a str,
    pub tiles: Vec<u32>,
    pub body: &'a [u8],
}

fn corrupt(m: &str) -> RecordError {
    RecordError::Corrupt(format!("delta frame: {m}"))
}

/// Parse and validate a delta blob's header. Everything a later step indexes with is checked
/// here: tile size, tile count against the frame's tile grid, strictly increasing indices.
pub(crate) fn parse(bytes: &[u8]) -> Result<DeltaHeader<'_>> {
    let take = |at: usize, n: usize| bytes.get(at..at.checked_add(n)?);
    let u32_at = |at: usize| take(at, 4).map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")));
    if take(0, 4) != Some(MAGIC) {
        return Err(corrupt("bad magic"));
    }
    let short = || corrupt("truncated header");
    let base = ContentHash::from_bytes(take(4, 16).ok_or_else(short)?.try_into().expect("16 bytes"));
    let width = u32_at(20).ok_or_else(short)?;
    let height = u32_at(24).ok_or_else(short)?;
    let tile = u32::from(u16::from_le_bytes(take(28, 2).ok_or_else(short)?.try_into().expect("2 bytes")));
    let name_len = *bytes.get(30).ok_or_else(short)? as usize;
    let codec = std::str::from_utf8(take(31, name_len).ok_or_else(short)?)
        .map_err(|_| corrupt("codec name is not UTF-8"))?;
    if codec == DELTA_CODEC {
        return Err(corrupt("nested delta codec"));
    }
    let mut at = 31 + name_len;
    let count = u32_at(at).ok_or_else(short)?;
    at += 4;
    if tile == 0 {
        return Err(corrupt("zero tile size"));
    }
    let total = u64::from(tiles_across(width, tile)) * u64::from(tiles_across(height, tile));
    if u64::from(count) > total {
        return Err(corrupt("more tiles than the frame has"));
    }
    let index_bytes = take(at, count as usize * 4).ok_or_else(short)?;
    let mut tiles = Vec::with_capacity(count as usize);
    for c in index_bytes.chunks_exact(4) {
        let i = u32::from_le_bytes(c.try_into().expect("4 bytes"));
        if u64::from(i) >= total || tiles.last().is_some_and(|&p| p >= i) {
            return Err(corrupt("tile index out of order or out of range"));
        }
        tiles.push(i);
    }
    at += count as usize * 4;
    Ok(DeltaHeader { base, width, height, tile, codec, tiles, body: &bytes[at..] })
}

/// Rebuild a frame's pixels from its base's pixels (`width * height * 4` bytes) and a delta.
pub(crate) fn apply(
    base: &[u8],
    delta: &DeltaHeader<'_>,
    codecs: &Codecs,
    format: PixelFormat,
) -> Result<Arc<[u8]>> {
    let (w, h, t) = (delta.width, delta.height, delta.tile);
    if base.len() as u64 != u64::from(w) * u64::from(h) * 4 {
        return Err(corrupt("base frame has different dimensions"));
    }
    let mut out = base.to_vec();
    if !delta.tiles.is_empty() {
        let strip_h = u32::try_from(u64::from(t) * delta.tiles.len() as u64)
            .map_err(|_| corrupt("tile strip too tall"))?;
        let strip = codecs.decode_checked(delta.codec, delta.body, Some((t, strip_h)), format)?;
        let cols = tiles_across(w, t);
        let (ts, row, frame_row) = (t as usize, t as usize * 4, w as usize * 4);
        for (k, &i) in delta.tiles.iter().enumerate() {
            let (tx, ty) = (i % cols, i / cols);
            let x0 = (tx * t) as usize * 4;
            let tw = ((tx + 1) * t).min(w) as usize * 4 - x0;
            for dy in 0..t.min(h - ty * t) as usize {
                let src = (k * ts + dy) * row;
                let dst = (ty as usize * ts + dy) * frame_row + x0;
                out[dst..dst + tw].copy_from_slice(&strip.data[src..src + tw]);
            }
        }
    }
    Ok(out.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::QoiEncoder;
    use cu_core::mock::MockComputer;

    fn tight(f: &Frame) -> Vec<u8> {
        (0..f.height).flat_map(|y| f.row(y).to_vec()).collect()
    }

    fn with_change(base: &Frame, x: u32, y: u32, w: u32, h: u32, stride_pad: usize) -> Frame {
        let stride = base.width as usize * 4 + stride_pad;
        let mut data = vec![0xAAu8; stride * base.height as usize];
        for yy in 0..base.height {
            let row = base.row(yy);
            data[yy as usize * stride..yy as usize * stride + row.len()].copy_from_slice(row);
        }
        for yy in y..(y + h).min(base.height) {
            for xx in x..(x + w).min(base.width) {
                let i = yy as usize * stride + xx as usize * 4;
                data[i..i + 4].copy_from_slice(&[9, 8, 7, 255]);
            }
        }
        Frame::new(base.width, base.height, stride, base.format, base.bounds, data)
    }

    #[test]
    fn round_trips_changed_tiles_including_ragged_edges() {
        // 150x70 with 64px tiles: a 3x2 grid whose last column and row are partial.
        let base = MockComputer::test_pattern(150, 70, Rect::default());
        let cases = [
            (0, 0, 1, 1, vec![0]),
            (63, 63, 2, 2, vec![0, 1, 3, 4]),
            (140, 66, 10, 4, vec![5]),
            (0, 0, 150, 70, vec![0, 1, 2, 3, 4, 5]),
            (200, 200, 5, 5, vec![]),
        ];
        for (x, y, w, h, expect) in cases {
            for pad in [0, 12] {
                let next = with_change(&base, x, y, w, h, pad);
                let tiles = changed_tiles(&base, &next, 64);
                assert_eq!(tiles, expect, "change at {x},{y}");
                let mut blob = Vec::new();
                encode(&next, ContentHash(1), &tiles, 64, &QoiEncoder, &mut blob).unwrap();
                let head = parse(&blob).unwrap();
                assert_eq!((head.base, head.width, head.height, head.tile), (ContentHash(1), 150, 70, 64));
                assert_eq!(head.codec, "qoi");
                let out = apply(&tight(&base), &head, &Codecs::default(), next.format).unwrap();
                assert_eq!(&out[..], &tight(&next)[..]);
            }
        }
    }

    #[test]
    fn small_changes_make_small_blobs() {
        let base = MockComputer::test_pattern(1280, 800, Rect::default());
        let next = with_change(&base, 600, 400, 12, 20, 0);
        let tiles = changed_tiles(&base, &next, 64);
        assert_eq!(tiles.len(), 1);
        let (mut delta, mut full) = (Vec::new(), Vec::new());
        encode(&next, ContentHash(1), &tiles, 64, &QoiEncoder, &mut delta).unwrap();
        QoiEncoder.encode(&next, &mut full).unwrap();
        assert!(delta.len() * 50 < full.len(), "{} vs {}", delta.len(), full.len());
    }

    #[test]
    fn rejects_malformed_blobs() {
        let base = MockComputer::test_pattern(150, 70, Rect::default());
        let next = with_change(&base, 10, 10, 100, 5, 0);
        let tiles = changed_tiles(&base, &next, 64);
        let mut blob = Vec::new();
        encode(&next, ContentHash(1), &tiles, 64, &QoiEncoder, &mut blob).unwrap();
        let codecs = Codecs::default();
        // Every truncation fails cleanly at parse or apply.
        // (Every header byte, then a sample of the encoded tiles.)
        for cut in (0..64).chain((64..blob.len()).step_by(37)) {
            let ok = parse(&blob[..cut]).and_then(|h| apply(&tight(&base), &h, &codecs, next.format));
            assert!(ok.is_err(), "truncation at {cut} accepted");
        }
        let mutate = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = blob.clone();
            f(&mut b);
            parse(&b).and_then(|h| apply(&tight(&base), &h, &codecs, next.format).map(drop))
        };
        assert!(mutate(&|b| b[0] = b'X').is_err());
        assert!(mutate(&|b| b[28..30].copy_from_slice(&0u16.to_le_bytes())).is_err(), "zero tile");
        assert!(mutate(&|b| b[20..24].copy_from_slice(&9999u32.to_le_bytes())).is_err(), "wrong width");
        assert!(mutate(&|b| b[34..38].copy_from_slice(&u32::MAX.to_le_bytes())).is_err(), "tile count");
        assert!(mutate(&|b| b[38..42].copy_from_slice(&77u32.to_le_bytes())).is_err(), "tile index");
        // A tiny tile size with a huge claimed frame cannot make the reader allocate: the base
        // (which must already exist at that size) is what bounds the output.
        assert!(mutate(&|b| b[24..28].copy_from_slice(&u32::MAX.to_le_bytes())).is_err());
        // Base of the wrong size.
        let head = parse(&blob).unwrap();
        assert!(apply(&[0u8; 16], &head, &codecs, next.format).is_err());
        // Self-describing as a delta of deltas is refused.
        let mut nested = blob.clone();
        nested.splice(30..34, [5u8].into_iter().chain(*b"delta"));
        assert!(parse(&nested).is_err());
    }
}
