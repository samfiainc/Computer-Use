//! Multi-threaded baseline JPEG.
//!
//! `jpeg-encoder` does the DCT and entropy coding; this module makes it parallel. The image is
//! cut into strips a whole number of MCU rows tall, each strip is encoded as a standalone JPEG
//! on its own thread, and the entropy-coded segments are stitched into a single scan separated
//! by restart markers. Restart markers reset the decoder's DC predictors, which is exactly the
//! state a standalone strip starts from, and all strips share the same standard Huffman and
//! quantisation tables — so the result is an ordinary baseline JPEG any decoder accepts.

use cu_core::{Error, PixelFormat, Result};
use jpeg_encoder::{Encoder as JpegEncoder, ImageBuffer, JpegColorType, SamplingFactor};
use rayon::prelude::*;

use std::cell::RefCell;

use super::source::Source;
use super::JpegOptions;

/// Feeds strided BGRA/RGBA rows to `jpeg-encoder` as Y, Cb, Cr planes.
struct Rows<'a, 't> {
    view: Source<'a>,
    /// One downscaled row for the fused 2x path (`fill_buffers` only gets `&self`).
    tmp: &'t RefCell<Vec<u8>>,
}

/// BT.601 full-range RGB → YCbCr in 16.16 fixed point (the JFIF conversion).
#[inline]
fn ycbcr_row(src: &[u8], bgra: bool, y: &mut [u8], cb: &mut [u8], cr: &mut [u8]) {
    let (ri, bi) = if bgra { (2, 0) } else { (0, 2) };
    for (((p, y), cb), cr) in src.as_chunks::<4>().0.iter().zip(y).zip(cb).zip(cr) {
        let (r, g, b) = (p[ri] as i32, p[1] as i32, p[bi] as i32);
        *y = ((19595 * r + 38470 * g + 7471 * b + 0x7FFF) >> 16) as u8;
        *cb = ((-11059 * r - 21709 * g + 32768 * b + (128 << 16) + 0x7FFF) >> 16) as u8;
        *cr = ((32768 * r - 27439 * g - 5329 * b + (128 << 16) + 0x7FFF) >> 16) as u8;
    }
}

impl ImageBuffer for Rows<'_, '_> {
    fn get_jpeg_color_type(&self) -> JpegColorType {
        JpegColorType::Ycbcr
    }

    fn width(&self) -> u16 {
        self.view.width as u16
    }

    fn height(&self) -> u16 {
        self.view.height as u16
    }

    fn fill_buffers(&self, y: u16, buffers: &mut [Vec<u8>; 4]) {
        let w = self.view.width;
        let [b0, b1, b2, _] = buffers;
        let start = b0.len();
        b0.resize(start + w, 0);
        b1.resize(start + w, 0);
        b2.resize(start + w, 0);
        let mut tmp = self.tmp.borrow_mut();
        ycbcr_row(
            self.view.row(y as usize, &mut tmp),
            self.view.format == PixelFormat::Bgra8,
            &mut b0[start..],
            &mut b1[start..],
            &mut b2[start..],
        );
    }
}

fn encode_strip(
    view: Source<'_>,
    options: &JpegOptions,
    out: &mut Vec<u8>,
    tmp: &mut Vec<u8>,
) -> std::result::Result<(), String> {
    out.clear();
    let mut enc = JpegEncoder::new(&mut *out, options.quality.clamp(1, 100));
    enc.set_sampling_factor(if options.chroma_subsampling {
        SamplingFactor::F_2_2
    } else {
        SamplingFactor::F_1_1
    });
    // Lend the reusable row buffer to `fill_buffers`, which only gets `&self`. Keeping a plain
    // `Vec` in the state (rather than a `RefCell`) keeps `Encoder` `Sync`.
    let cell = RefCell::new(std::mem::take(tmp));
    let result = enc.encode_image(Rows { view, tmp: &cell }).map_err(|e| e.to_string());
    *tmp = cell.into_inner();
    result
}

/// Offsets of interest in a baseline JPEG produced by `jpeg-encoder`.
struct Layout {
    /// Position of the 2-byte height field inside SOF0.
    height_at: usize,
    /// Position of the SOS marker.
    sos_at: usize,
    /// First byte of entropy-coded data.
    scan_at: usize,
}

fn parse(jpeg: &[u8]) -> Option<Layout> {
    if jpeg.len() < 4 || jpeg[..2] != [0xFF, 0xD8] || jpeg[jpeg.len() - 2..] != [0xFF, 0xD9] {
        return None;
    }
    let mut i = 2;
    let mut height_at = None;
    loop {
        if *jpeg.get(i)? != 0xFF {
            return None;
        }
        let marker = *jpeg.get(i + 1)?;
        let len = u16::from_be_bytes([*jpeg.get(i + 2)?, *jpeg.get(i + 3)?]) as usize;
        match marker {
            0xC0 => height_at = Some(i + 5),
            0xDA => return Some(Layout { height_at: height_at?, sos_at: i, scan_at: i + 2 + len }),
            _ => {}
        }
        i += 2 + len;
    }
}

/// Reusable per-strip buffers: output, error, and one downscaled row (fused 2x path).
#[derive(Default)]
pub(crate) struct JpegState {
    strips: Vec<(Vec<u8>, Option<String>, Vec<u8>)>,
}

pub(crate) fn encode(
    view: Source<'_>,
    options: &JpegOptions,
    parallel: bool,
    state: &mut JpegState,
    out: &mut Vec<u8>,
) -> Result<()> {
    if view.width == 0 || view.height == 0 {
        return Err(Error::InvalidArgument("cannot encode an empty image".into()));
    }
    if view.width > 65_535 || view.height > 65_535 {
        return Err(Error::Unsupported(format!(
            "JPEG is limited to 65535 pixels per side, got {}x{}",
            view.width, view.height
        )));
    }
    let mcu = if options.chroma_subsampling { 16 } else { 8 };
    let mcu_cols = view.width.div_ceil(mcu);
    let mcu_rows = view.height.div_ceil(mcu);
    // A restart interval is a 16-bit MCU count, which bounds how tall a strip can be.
    let max_rows = 65_535 / mcu_cols;
    let want =
        if parallel { (view.pixels() / 100_000).clamp(1, rayon::current_num_threads() * 3) } else { 1 };
    let rows_per = mcu_rows.div_ceil(want).max(1);
    let n = mcu_rows.div_ceil(rows_per);
    if state.strips.is_empty() {
        state.strips.push(Default::default());
    }
    if n == 1 || rows_per > max_rows {
        return encode_strip(view, options, out, &mut state.strips[0].2)
            .map_err(|e| Error::other(format!("JPEG encoding failed: {e}")));
    }

    if state.strips.len() < n {
        state.strips.resize_with(n, Default::default);
    }
    let strips = &mut state.strips[..n];
    strips.par_iter_mut().enumerate().for_each(|(i, (buf, err, tmp))| {
        let (y0, y1) = (i * rows_per * mcu, ((i + 1) * rows_per * mcu).min(view.height));
        *err = encode_strip(view.rows(y0, y1), options, buf, tmp).err();
    });
    if let Some(e) = strips.iter().find_map(|(_, e, _)| e.as_ref()) {
        return Err(Error::other(format!("JPEG encoding failed: {e}")));
    }

    let broken = || Error::other("unexpected JPEG structure from encoder");
    let first = parse(&strips[0].0).ok_or_else(broken)?;
    out.clear();
    out.reserve(strips.iter().map(|(b, _, _)| b.len()).sum::<usize>() + 16);
    // Headers of the first strip, with the real height and a restart interval added.
    out.extend_from_slice(&strips[0].0[..first.sos_at]);
    out[first.height_at..first.height_at + 2].copy_from_slice(&(view.height as u16).to_be_bytes());
    out.extend_from_slice(&[0xFF, 0xDD, 0x00, 0x04]);
    out.extend_from_slice(&((mcu_cols * rows_per) as u16).to_be_bytes());
    out.extend_from_slice(&strips[0].0[first.sos_at..first.scan_at]);
    for (i, (buf, _, _)) in strips.iter().enumerate() {
        let layout = parse(buf).ok_or_else(broken)?;
        if i > 0 {
            out.extend_from_slice(&[0xFF, 0xD0 + ((i - 1) % 8) as u8]);
        }
        out.extend_from_slice(&buf[layout.scan_at..buf.len() - 2]);
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(())
}
