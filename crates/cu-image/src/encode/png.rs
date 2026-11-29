//! Multi-threaded PNG encoder tuned for screenshots.
//!
//! The image is cut into horizontal strips. Each worker converts its rows straight from the
//! frame's BGRA/RGBA into PNG's RGB(A) scanlines, filters them, and deflates the strip as an
//! independent raw-deflate segment ending in a sync flush (byte aligned, not final). The
//! segments concatenate into one valid zlib stream — the technique `pigz` and `mtpng` use —
//! and the Adler-32 / CRC-32 of the whole are combined from per-strip checksums, so nothing is
//! done serially except a final memcpy.

use cu_core::{Error, Result};
use flate2::{Compress, Compression, FlushCompress, Status};
use rayon::prelude::*;

use super::source::Source;
use super::{turbo, PngCompression, PngFilter, PngOptions};
use crate::convert::{convert_row, Layout};
use crate::util::set_len;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const ADLER_BASE: u64 = 65_521;
/// Aim for strips of about this many raw bytes: big enough that restarting the deflate
/// window (or sending a fresh Huffman table) costs well under 1% in size, small enough to
/// balance across cores and to let each strip's Huffman table fit its part of the screen.
const STRIP_BYTES: usize = 384 * 1024;

/// Adler-32 of two concatenated buffers from their separate checksums.
fn adler32_combine(a: u32, b: u32, len_b: usize) -> u32 {
    let rem = len_b as u64 % ADLER_BASE;
    let (a1, a2) = ((a & 0xFFFF) as u64, (a >> 16) as u64);
    let (b1, b2) = ((b & 0xFFFF) as u64, (b >> 16) as u64);
    let s1 = (a1 + b1 + ADLER_BASE - 1) % ADLER_BASE;
    let s2 = (rem * a1 + a2 + b2 + ADLER_BASE - rem) % ADLER_BASE;
    (s2 << 16 | s1) as u32
}

/// The Paeth predictor, written without branches so the filter loop vectorises.
#[inline(always)]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (ia, ib, ic) = (a as i16, b as i16, c as i16);
    let pa = (ib - ic).abs();
    let pb = (ia - ic).abs();
    let pc = (ia + ib - 2 * ic).abs();
    let ab = if pa <= pb { a } else { b };
    if pa.min(pb) <= pc {
        ab
    } else {
        c
    }
}

/// Apply PNG filter `kind` (1..=4) to `cur` given the previous scanline, writing `out`.
///
/// Encoding filters depend only on unfiltered neighbours, so every loop here is a plain
/// element-wise map over equally long slices — the shape LLVM turns into SIMD.
fn filter_row(kind: u8, bpp: usize, cur: &[u8], prev: &[u8], out: &mut [u8]) {
    let n = cur.len();
    assert!(prev.len() == n && out.len() == n && n >= bpp);
    let (head, body) = out.split_at_mut(bpp);
    // For byte i >= bpp: left = cur[i - bpp], up = prev[i], up-left = prev[i - bpp].
    let (left, up, up_left, x) = (&cur[..n - bpp], &prev[bpp..], &prev[..n - bpp], &cur[bpp..]);
    match kind {
        1 => {
            head.copy_from_slice(&cur[..bpp]);
            for ((o, &x), &a) in body.iter_mut().zip(x).zip(left) {
                *o = x.wrapping_sub(a);
            }
        }
        2 => {
            for ((o, &x), &b) in out.iter_mut().zip(cur).zip(prev) {
                *o = x.wrapping_sub(b);
            }
        }
        3 => {
            for ((o, &x), &b) in head.iter_mut().zip(cur).zip(prev) {
                *o = x.wrapping_sub(b >> 1);
            }
            for (((o, &x), &a), &b) in body.iter_mut().zip(x).zip(left).zip(up) {
                *o = x.wrapping_sub(((a as u16 + b as u16) >> 1) as u8);
            }
        }
        _ => {
            // With no left neighbours the Paeth predictor reduces to "up".
            for ((o, &x), &b) in head.iter_mut().zip(cur).zip(prev) {
                *o = x.wrapping_sub(b);
            }
            for ((((o, &x), &a), &b), &c) in body.iter_mut().zip(x).zip(left).zip(up).zip(up_left) {
                *o = x.wrapping_sub(paeth(a, b, c));
            }
        }
    }
}

/// The classic "minimum sum of absolute differences" score.
fn score(row: &[u8]) -> u64 {
    row.iter().map(|&b| (b as i8).unsigned_abs() as u64).sum()
}

/// Per-strip scratch that survives between encodes.
#[derive(Default)]
struct Strip {
    /// Filtered scanlines (filter byte + pixels per row).
    raw: Vec<u8>,
    /// Deflated bytes.
    out: Vec<u8>,
    prev: Vec<u8>,
    cur: Vec<u8>,
    trial: Vec<u8>,
    /// One on-the-fly downscaled source row (fused 2x path only).
    half: Vec<u8>,
    compress: Option<(u8, Compress)>,
    adler: u32,
    crc: u32,
    error: Option<String>,
}

impl Strip {
    fn fill(&mut self, view: Source<'_>, y0: usize, y1: usize, layout: Layout, filter: PngFilter) {
        let bpp = layout.bytes();
        let row_bytes = view.width * bpp;
        let line = row_bytes + 1;
        set_len(&mut self.raw, (y1 - y0) * line);
        if filter == PngFilter::None {
            for (i, out) in self.raw.chunks_exact_mut(line).enumerate() {
                out[0] = 0;
                convert_row(view.format, view.row(y0 + i, &mut self.half), layout, &mut out[1..]);
            }
            return;
        }
        set_len(&mut self.prev, row_bytes);
        set_len(&mut self.cur, row_bytes);
        if y0 == 0 {
            self.prev.fill(0);
        } else {
            convert_row(view.format, view.row(y0 - 1, &mut self.half), layout, &mut self.prev);
        }
        if filter == PngFilter::Adaptive {
            set_len(&mut self.trial, row_bytes);
        }
        for (i, out) in self.raw.chunks_exact_mut(line).enumerate() {
            convert_row(view.format, view.row(y0 + i, &mut self.half), layout, &mut self.cur);
            let (tag, body) = out.split_first_mut().expect("line has a filter byte");
            match filter {
                PngFilter::Adaptive => {
                    body.copy_from_slice(&self.cur);
                    let (mut best, mut best_score) = (0u8, score(body));
                    for kind in 1..=4u8 {
                        filter_row(kind, bpp, &self.cur, &self.prev, &mut self.trial);
                        let s = score(&self.trial);
                        if s < best_score {
                            best = kind;
                            best_score = s;
                            body.copy_from_slice(&self.trial);
                        }
                    }
                    *tag = best;
                }
                fixed => {
                    let kind = match fixed {
                        PngFilter::Sub => 1,
                        PngFilter::Up => 2,
                        PngFilter::Average => 3,
                        _ => 4,
                    };
                    *tag = kind;
                    filter_row(kind, bpp, &self.cur, &self.prev, body);
                }
            }
            std::mem::swap(&mut self.prev, &mut self.cur);
        }
    }

    /// Deflate `raw` into `out` as a raw segment: sync-flushed unless it is the last one.
    fn deflate(&mut self, compression: PngCompression, last: bool) {
        let level = match compression {
            PngCompression::Fastest => {
                turbo::compress(&self.raw, &mut self.out, last);
                return self.checksum();
            }
            PngCompression::Stored => 0,
            PngCompression::Level(l) => l.clamp(1, 9),
        };
        let c = match &mut self.compress {
            Some((l, c)) if *l == level => {
                c.reset();
                c
            }
            slot => &mut slot.insert((level, Compress::new(Compression::new(level as u32), false))).1,
        };
        self.out.clear();
        self.out.reserve(self.raw.len() / 3 + 4096);
        let flush = if last { FlushCompress::Finish } else { FlushCompress::Sync };
        loop {
            let consumed = c.total_in() as usize;
            match c.compress_vec(&self.raw[consumed..], &mut self.out, flush) {
                Ok(Status::StreamEnd) => break,
                Ok(_) => {
                    // A sync flush is complete once all input is consumed with room to spare.
                    if !last
                        && c.total_in() as usize == self.raw.len()
                        && self.out.len() < self.out.capacity()
                    {
                        break;
                    }
                    self.out.reserve(self.out.capacity().max(64 * 1024));
                }
                Err(e) => {
                    self.error = Some(e.to_string());
                    return;
                }
            }
        }
        self.checksum();
    }

    fn checksum(&mut self) {
        let mut adler = simd_adler32::Adler32::new();
        adler.write(&self.raw);
        self.adler = adler.finish();
        self.crc = crc32fast::hash(&self.out);
    }
}

/// Reusable encoder state: one scratch set per strip.
#[derive(Default)]
pub(crate) struct PngState {
    strips: Vec<Strip>,
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
}

pub(crate) fn encode(
    view: Source<'_>,
    options: &PngOptions,
    keep_alpha: bool,
    parallel: bool,
    state: &mut PngState,
    out: &mut Vec<u8>,
) -> Result<()> {
    if view.width == 0 || view.height == 0 {
        return Err(Error::InvalidArgument("cannot encode an empty image".into()));
    }
    let layout = if keep_alpha { Layout::Rgba } else { Layout::Rgb };
    let line = view.width * layout.bytes() + 1;
    // The specialised encoder is stripped even on one thread: a Huffman table per strip
    // adapts to each region of the screen and makes the file smaller. zlib keeps a single
    // stream there, since each strip would need its own compressor state.
    let n = if parallel || options.compression == PngCompression::Fastest {
        (line * view.height / STRIP_BYTES).clamp(1, 4096).min(view.height)
    } else {
        1
    };
    let rows_per = view.height.div_ceil(n);
    let n = view.height.div_ceil(rows_per);
    if state.strips.len() < n {
        state.strips.resize_with(n, Strip::default);
    }
    let strips = &mut state.strips[..n];
    let work = |(i, s): (usize, &mut Strip)| {
        let (y0, y1) = (i * rows_per, ((i + 1) * rows_per).min(view.height));
        s.error = None;
        s.fill(view, y0, y1, layout, options.filter);
        s.deflate(options.compression, i == n - 1);
    };
    if n > 1 && parallel {
        strips.par_iter_mut().enumerate().for_each(work);
    } else {
        strips.iter_mut().enumerate().for_each(work);
    }
    if let Some(e) = strips.iter().find_map(|s| s.error.as_ref()) {
        return Err(Error::other(format!("deflate failed: {e}")));
    }

    let zlib_len = 2 + strips.iter().map(|s| s.out.len()).sum::<usize>() + 4;
    if zlib_len > i32::MAX as usize {
        return Err(Error::Unsupported("PNG data larger than 2 GiB".into()));
    }
    out.clear();
    out.reserve(8 + 25 + 12 + zlib_len + 12);
    out.extend_from_slice(&SIGNATURE);
    let mut ihdr = [0u8; 13];
    ihdr[..4].copy_from_slice(&(view.width as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(view.height as u32).to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = if keep_alpha { 6 } else { 2 }; // colour type: RGBA / RGB
    chunk(out, b"IHDR", &ihdr);

    // One IDAT holding: zlib header, the strips' deflate segments, Adler-32 of all scanlines.
    const ZLIB_HEADER: [u8; 2] = [0x78, 0x01];
    out.extend_from_slice(&(zlib_len as u32).to_be_bytes());
    out.extend_from_slice(b"IDAT");
    out.extend_from_slice(&ZLIB_HEADER);
    let mut crc = crc32fast::Hasher::new();
    crc.update(b"IDAT");
    crc.update(&ZLIB_HEADER);
    let mut adler = 1u32;
    for s in strips.iter() {
        out.extend_from_slice(&s.out);
        crc.combine(&crc32fast::Hasher::new_with_initial_len(s.crc, s.out.len() as u64));
        adler = adler32_combine(adler, s.adler, s.raw.len());
    }
    let adler = adler.to_be_bytes();
    out.extend_from_slice(&adler);
    crc.update(&adler);
    out.extend_from_slice(&crc.finalize().to_be_bytes());
    chunk(out, b"IEND", &[]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adler(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u64, 0u64);
        for &x in data {
            a = (a + x as u64) % ADLER_BASE;
            b = (b + a) % ADLER_BASE;
        }
        (b << 16 | a) as u32
    }

    #[test]
    fn adler_combine_matches_direct_computation() {
        let data: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        for split in [0, 1, 5, 65_521, 100_000, 199_999, 200_000] {
            let (x, y) = data.split_at(split);
            assert_eq!(adler32_combine(adler(x), adler(y), y.len()), adler(&data), "split {split}");
        }
        let mut h = simd_adler32::Adler32::new();
        h.write(&data);
        assert_eq!(h.finish(), adler(&data));
    }

    #[test]
    fn filters_are_invertible() {
        let prev: Vec<u8> = (0..60u32).map(|i| (i * 37 + 11) as u8).collect();
        let cur: Vec<u8> = (0..60u32).map(|i| (i * 91 + 200) as u8).collect();
        for bpp in [3usize, 4] {
            for kind in 1..=4u8 {
                let mut f = vec![0u8; 60];
                filter_row(kind, bpp, &cur, &prev, &mut f);
                // Reconstruct per the PNG specification.
                let mut r = vec![0u8; 60];
                for i in 0..60 {
                    let a = if i >= bpp { r[i - bpp] } else { 0 };
                    let b = prev[i];
                    let c = if i >= bpp { prev[i - bpp] } else { 0 };
                    let pred = match kind {
                        1 => a,
                        2 => b,
                        3 => ((a as u16 + b as u16) / 2) as u8,
                        _ => paeth(a, b, c),
                    };
                    r[i] = f[i].wrapping_add(pred);
                }
                assert_eq!(r, cur, "filter {kind} bpp {bpp}");
            }
        }
    }
}
