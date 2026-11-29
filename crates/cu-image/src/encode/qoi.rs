//! QOI ("Quite OK Image") encoder and decoder.
//!
//! QOI is a byte-oriented lossless format that needs no entropy coding, which makes it by far
//! the cheapest lossless option. The encoder here reads BGRA/RGBA rows directly (no
//! conversion pass) and is multi-threaded: the image is cut into horizontal strips that are
//! encoded independently and concatenated. That stays within the format because each strip
//! begins with an explicit full-colour pixel and only refers to index slots it filled
//! itself — a standard decoder cannot tell, the file is just a few bytes larger.

use cu_core::{Error, PixelFormat, Result};
use rayon::prelude::*;

use super::source::Source;

const OP_INDEX: u8 = 0x00;
const OP_DIFF: u8 = 0x40;
const OP_LUMA: u8 = 0x80;
const OP_RUN: u8 = 0xC0;
const OP_RGB: u8 = 0xFE;
const OP_RGBA: u8 = 0xFF;
const END: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];
pub(crate) const MAGIC: &[u8; 4] = b"qoif";

/// Slot in the 64-entry colour index for a pixel packed as `r | g << 8 | b << 16 | a << 24`.
#[inline(always)]
fn slot(px: u32) -> usize {
    let [r, g, b, a] = px.to_le_bytes();
    (r as usize * 3 + g as usize * 5 + b as usize * 7 + a as usize * 11) & 63
}

/// Load a pixel as `r | g << 8 | b << 16 | a << 24`.
#[inline(always)]
fn load(p: &[u8], bgra: bool, keep_alpha: bool) -> u32 {
    let mut v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
    if bgra {
        v = (v & 0xFF00_FF00) | ((v >> 16) & 0xFF) | ((v & 0xFF) << 16);
    }
    if !keep_alpha {
        v |= 0xFF00_0000;
    }
    v
}

/// Append-only byte sink over the spare capacity of a `Vec<u8>`: the hot loop emits one to
/// five bytes per pixel, and a capacity check on each would cost more than the encoding.
struct Out {
    ptr: *mut u8,
    len: usize,
    capacity: usize,
}

impl Out {
    #[inline(always)]
    fn push<const N: usize>(&mut self, bytes: [u8; N]) {
        debug_assert!(self.len + N <= self.capacity, "QOI strip overran its buffer");
        // SAFETY: `encode_strip` reserves 5 bytes per pixel plus 8, and no pixel emits more
        // than 5 bytes (an RGBA op) — a pending run byte is always paid for by the at least
        // one pixel it covers, which emitted nothing itself.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.ptr.add(self.len), N) };
        self.len += N;
    }
}

/// Encode rows of `view` into `out` (cleared first). `first` is true for the strip that
/// starts the image, which may rely on the decoder's initial state.
fn encode_strip(view: Source<'_>, keep_alpha: bool, first: bool, buf: &mut Vec<u8>, tmp: &mut Vec<u8>) {
    let bgra = view.format == PixelFormat::Bgra8;
    buf.clear();
    // Worst case is one 5-byte op per pixel.
    buf.reserve(view.pixels() * 5 + 8);
    let mut out = Out { ptr: buf.as_mut_ptr(), len: 0, capacity: buf.capacity() };
    let mut prev: u32 = 0xFF00_0000;
    // Later strips start with slots no pixel can match: an entry is only ever compared with
    // pixels that hash to its slot, so store a value that hashes elsewhere.
    let mut index = [0u32; 64];
    let mut skip_first = false;
    if !first && view.pixels() > 0 {
        index[0] = 0x0100_0000; // hashes to slot 11, so it can never be found in slot 0
        let px = load(view.row(0, tmp), bgra, keep_alpha);
        let [r, g, b, a] = px.to_le_bytes();
        if keep_alpha {
            out.push([OP_RGBA, r, g, b, a]);
        } else {
            out.push([OP_RGB, r, g, b]);
        }
        index[slot(px)] = px;
        prev = px;
        skip_first = true;
    }
    let mut run = 0u8;
    for y in 0..view.height {
        let row = view.row(y, tmp);
        let row = if skip_first && y == 0 { &row[4..] } else { row };
        for p in row.as_chunks::<4>().0.iter() {
            let px = load(p, bgra, keep_alpha);
            if px == prev {
                run += 1;
                if run == 62 {
                    out.push([OP_RUN | (run - 1)]);
                    run = 0;
                }
                continue;
            }
            if run > 0 {
                out.push([OP_RUN | (run - 1)]);
                run = 0;
            }
            let s = slot(px);
            if index[s] == px {
                out.push([OP_INDEX | s as u8]);
            } else {
                index[s] = px;
                let [r, g, b, a] = px.to_le_bytes();
                let [pr, pg, pb, pa] = prev.to_le_bytes();
                if a == pa {
                    let (dr, dg, db) =
                        (r.wrapping_sub(pr) as i8, g.wrapping_sub(pg) as i8, b.wrapping_sub(pb) as i8);
                    let (dr_dg, db_dg) = (dr.wrapping_sub(dg), db.wrapping_sub(dg));
                    if (-2..=1).contains(&dr) && (-2..=1).contains(&dg) && (-2..=1).contains(&db) {
                        out.push([OP_DIFF | ((dr + 2) as u8) << 4 | ((dg + 2) as u8) << 2 | (db + 2) as u8]);
                    } else if (-32..=31).contains(&dg)
                        && (-8..=7).contains(&dr_dg)
                        && (-8..=7).contains(&db_dg)
                    {
                        out.push([OP_LUMA | (dg + 32) as u8, ((dr_dg + 8) as u8) << 4 | (db_dg + 8) as u8]);
                    } else {
                        out.push([OP_RGB, r, g, b]);
                    }
                } else {
                    out.push([OP_RGBA, r, g, b, a]);
                }
            }
            prev = px;
        }
    }
    if run > 0 {
        out.push([OP_RUN | (run - 1)]);
    }
    let len = out.len;
    assert!(len <= buf.capacity());
    // SAFETY: `Out` initialised exactly the first `len` bytes of the allocation.
    unsafe { buf.set_len(len) };
}

/// Reusable per-strip buffers: the encoded bytes and one downscaled row (fused 2x path).
#[derive(Default)]
pub(crate) struct QoiState {
    strips: Vec<(Vec<u8>, Vec<u8>)>,
}

pub(crate) fn encode(
    view: Source<'_>,
    keep_alpha: bool,
    parallel: bool,
    state: &mut QoiState,
    out: &mut Vec<u8>,
) -> Result<()> {
    if view.width == 0 || view.height == 0 {
        return Err(Error::InvalidArgument("cannot encode an empty image".into()));
    }
    // Strips of at least ~64k pixels: small enough to balance, large enough that the handful
    // of extra bytes at each strip start is noise.
    let n = if parallel {
        (view.pixels() / 65_536).clamp(1, rayon::current_num_threads() * 4).min(view.height)
    } else {
        1
    };
    let rows_per = view.height.div_ceil(n);
    let n = view.height.div_ceil(rows_per);
    if state.strips.len() < n {
        state.strips.resize_with(n, Default::default);
    }
    let strips = &mut state.strips[..n];
    let work = |(i, (buf, tmp)): (usize, &mut (Vec<u8>, Vec<u8>))| {
        let (y0, y1) = (i * rows_per, ((i + 1) * rows_per).min(view.height));
        encode_strip(view.rows(y0, y1), keep_alpha, i == 0, buf, tmp);
    };
    if n > 1 {
        strips.par_iter_mut().enumerate().for_each(work);
    } else {
        strips.iter_mut().enumerate().for_each(work);
    }
    out.clear();
    out.reserve(14 + strips.iter().map(|(s, _)| s.len()).sum::<usize>() + END.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(view.width as u32).to_be_bytes());
    out.extend_from_slice(&(view.height as u32).to_be_bytes());
    out.push(if keep_alpha { 4 } else { 3 });
    out.push(0); // sRGB with linear alpha
    for (s, _) in strips.iter() {
        out.extend_from_slice(s);
    }
    out.extend_from_slice(&END);
    Ok(())
}

/// Decode a QOI file into tightly packed RGBA. Returns `(width, height, pixels)`. Images
/// with more than `max_pixels` pixels are rejected before anything is allocated.
pub(crate) fn decode(bytes: &[u8], max_pixels: u64) -> Result<(u32, u32, Vec<u8>)> {
    let bad = |m: &str| Error::InvalidArgument(format!("invalid QOI: {m}"));
    if bytes.len() < 14 + END.len() || &bytes[..4] != MAGIC {
        return Err(bad("missing header"));
    }
    let width = u32::from_be_bytes(bytes[4..8].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[8..12].try_into().unwrap());
    let data = &bytes[14..];
    // No op byte produces more than 62 pixels, so a header claiming more than that cannot be
    // honest; checking first keeps a tiny file from forcing a huge allocation.
    let pixels = (width as u64)
        .checked_mul(height as u64)
        .filter(|&p| p > 0 && p <= max_pixels && p <= data.len() as u64 * 62)
        .ok_or_else(|| bad("bad dimensions"))?;
    let mut out = vec![0u8; pixels as usize * 4];
    let mut i = 0;
    let mut px = [0u8, 0, 0, 255];
    let mut index = [[0u8; 4]; 64];
    let mut run = 0u32;
    for o in out.as_chunks_mut::<4>().0.iter_mut() {
        if run > 0 {
            run -= 1;
        } else {
            let op = *data.get(i).ok_or_else(|| bad("truncated"))?;
            i += 1;
            let need = match op {
                OP_RGB => 3,
                OP_RGBA => 4,
                _ if op & 0xC0 == OP_LUMA => 1,
                _ => 0,
            };
            let arg = data.get(i..i + need).ok_or_else(|| bad("truncated"))?;
            i += need;
            match op {
                OP_RGB => px[..3].copy_from_slice(arg),
                OP_RGBA => px.copy_from_slice(arg),
                _ => match op & 0xC0 {
                    OP_INDEX => px = index[(op & 63) as usize],
                    OP_DIFF => {
                        px[0] = px[0].wrapping_add((op >> 4 & 3).wrapping_sub(2));
                        px[1] = px[1].wrapping_add((op >> 2 & 3).wrapping_sub(2));
                        px[2] = px[2].wrapping_add((op & 3).wrapping_sub(2));
                    }
                    OP_LUMA => {
                        let dg = (op & 63).wrapping_sub(32);
                        px[0] = px[0].wrapping_add(dg.wrapping_sub(8).wrapping_add(arg[0] >> 4));
                        px[1] = px[1].wrapping_add(dg);
                        px[2] = px[2].wrapping_add(dg.wrapping_sub(8).wrapping_add(arg[0] & 15));
                    }
                    _ => run = (op & 63) as u32,
                },
            }
            index[slot(u32::from_le_bytes(px))] = px;
        }
        o.copy_from_slice(&px);
    }
    Ok((width, height, out))
}
