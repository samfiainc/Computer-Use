//! Resampling.
//!
//! * [`downscale_2x`] — exact 2×2 box average, the common Retina → point-resolution step.
//! * [`resize`] — separable resampling with a choice of [`Filter`]. Filters widen with the
//!   downscale ratio, so every source pixel contributes (no aliasing from skipped pixels).
//! * [`fit`] / [`Fit`] — shrink to a model's vision limits and report the scale factors.
//!
//! Channels are filtered independently (no alpha premultiplication); screen captures are opaque.
//! Scaled frames keep the source's `bounds`, so [`Frame::pixel_to_point`] on the scaled frame
//! maps model coordinates straight back to global points.

use cu_core::{Error, Frame, Point, Result};
use rayon::prelude::*;

use crate::util::{arc_bytes, check_frame, derive_frame, set_len, View, PAR_MIN_PIXELS};

/// Resampling kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum Filter {
    /// The fastest good-looking path, and the default: while the image is more than twice
    /// the target size it is halved with an exact 2×2 box; what remains is done with
    /// [`Filter::Box`] if it is a whole factor, otherwise [`Filter::CatmullRom`]. (When a
    /// halving step meets an odd dimension, the last source row/column is dropped.)
    #[default]
    Auto,
    /// Area average. Exact for integer factors; slightly soft otherwise.
    Box,
    /// Triangle filter: cheap and smooth.
    Bilinear,
    /// Catmull-Rom cubic: sharp text with little ringing. The best general choice.
    CatmullRom,
    /// Lanczos with three lobes: sharpest, slowest, rings a little on hard edges.
    Lanczos3,
}

impl Filter {
    fn support(self) -> f64 {
        match self {
            Filter::Box => 0.5,
            Filter::Bilinear => 1.0,
            Filter::Auto | Filter::CatmullRom => 2.0,
            Filter::Lanczos3 => 3.0,
        }
    }

    fn eval(self, x: f64) -> f64 {
        let a = x.abs();
        match self {
            Filter::Box => {
                if x > -0.5 && x <= 0.5 {
                    1.0
                } else {
                    0.0
                }
            }
            Filter::Bilinear => (1.0 - a).max(0.0),
            Filter::Auto | Filter::CatmullRom => {
                if a < 1.0 {
                    1.5 * a * a * a - 2.5 * a * a + 1.0
                } else if a < 2.0 {
                    -0.5 * a * a * a + 2.5 * a * a - 4.0 * a + 2.0
                } else {
                    0.0
                }
            }
            Filter::Lanczos3 => {
                if a < 1e-9 {
                    1.0
                } else if a < 3.0 {
                    let px = std::f64::consts::PI * a;
                    3.0 * px.sin() * (px / 3.0).sin() / (px * px)
                } else {
                    0.0
                }
            }
        }
    }

    fn resolve(self, sw: usize, sh: usize, dw: usize, dh: usize) -> Filter {
        match self {
            Filter::Auto if dw <= sw && dh <= sh && sw.is_multiple_of(dw) && sh.is_multiple_of(dh) => {
                Filter::Box
            }
            Filter::Auto => Filter::CatmullRom,
            f => f,
        }
    }
}

const PRECISION: u32 = 14;
const ONE: i32 = 1 << PRECISION;
const ROUND: i32 = 1 << (PRECISION - 1);

/// Fixed-point filter taps for one axis: output `i` reads `taps` inputs starting at
/// `starts[i]`, weighted by `weights[i * taps..][..taps]` (which sum to exactly `ONE`).
struct Coeffs {
    starts: Vec<u32>,
    weights: Vec<i16>,
    taps: usize,
}

impl Coeffs {
    fn new(src: usize, dst: usize, filter: Filter) -> Self {
        let ratio = src as f64 / dst as f64;
        let scale = ratio.max(1.0);
        let radius = filter.support() * scale;
        let taps = ((radius * 2.0).ceil() as usize + 1).min(src);
        let mut starts = Vec::with_capacity(dst);
        let mut weights = vec![0i16; dst * taps];
        let mut tmp = vec![0f64; taps];
        for i in 0..dst {
            let center = (i as f64 + 0.5) * ratio;
            let lo = ((center - radius + 0.5).floor().max(0.0) as usize).min(src - 1);
            let hi = ((center + radius + 0.5).floor() as usize).clamp(lo + 1, src).min(lo + taps);
            let n = hi - lo;
            let mut sum = 0.0;
            for (j, t) in tmp[..n].iter_mut().enumerate() {
                *t = filter.eval(((lo + j) as f64 + 0.5 - center) / scale);
                sum += *t;
            }
            if sum.abs() < 1e-12 {
                // Degenerate window (can only happen at extreme ratios): take the nearest pixel.
                tmp[..n].fill(0.0);
                tmp[((center as usize).clamp(lo, hi - 1)) - lo] = 1.0;
                sum = 1.0;
            }
            // Keep every window `taps` wide and in bounds by sliding it left and zero-padding.
            let start = lo.min(src - taps);
            let shift = lo - start;
            let w = &mut weights[i * taps..(i + 1) * taps];
            let mut total = 0i32;
            let mut largest = shift;
            for j in 0..n {
                let v = (tmp[j] / sum * ONE as f64).round() as i32;
                w[shift + j] = v as i16;
                total += v;
                if v > w[largest] as i32 {
                    largest = shift + j;
                }
            }
            // Rounding must not change overall brightness: push the error into the main tap.
            w[largest] = (w[largest] as i32 + ONE - total) as i16;
            starts.push(start as u32);
        }
        Self { starts, weights, taps }
    }

    #[inline]
    fn window(&self, i: usize) -> (usize, &[i16]) {
        (self.starts[i] as usize, &self.weights[i * self.taps..(i + 1) * self.taps])
    }
}

#[inline]
fn clamp_u8(v: i32) -> u8 {
    (v >> PRECISION).clamp(0, 255) as u8
}

/// Horizontal pass over one row of 4-byte pixels.
#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
fn hpass_scalar(src: &[u8], dst: &mut [u8], c: &Coeffs) {
    for (i, out) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (start, w) = c.window(i);
        let mut acc = [ROUND; 4];
        for (px, &w) in src[start * 4..].as_chunks::<4>().0.iter().zip(w) {
            let w = w as i32;
            acc[0] += px[0] as i32 * w;
            acc[1] += px[1] as i32 * w;
            acc[2] += px[2] as i32 * w;
            acc[3] += px[3] as i32 * w;
        }
        out[0] = clamp_u8(acc[0]);
        out[1] = clamp_u8(acc[1]);
        out[2] = clamp_u8(acc[2]);
        out[3] = clamp_u8(acc[3]);
    }
}

/// Vertical pass: blend `rows` (all the same length as `dst`) with `weights`.
fn vpass_scalar(rows: &[&[u8]], weights: &[i16], dst: &mut [u8], from: usize) {
    for (i, out) in dst.iter_mut().enumerate().skip(from) {
        let mut acc = ROUND;
        for (row, &w) in rows.iter().zip(weights) {
            acc += row[i] as i32 * w as i32;
        }
        *out = clamp_u8(acc);
    }
}

#[cfg(target_arch = "aarch64")]
mod neon {
    use super::{Coeffs, ROUND};
    use std::arch::aarch64::*;

    pub fn hpass(src: &[u8], dst: &mut [u8], c: &Coeffs) {
        let n = dst.len() / 4;
        for i in 0..n {
            let (start, w) = c.window(i);
            // Bounds are checked here once; the loop below then reads `taps` whole pixels.
            let px = &src[start * 4..(start + w.len()) * 4];
            // SAFETY: `px` holds `w.len()` 4-byte pixels and `dst` holds pixel `i`.
            unsafe {
                let mut acc = vdupq_n_s32(ROUND);
                for (j, &w) in w.iter().enumerate() {
                    let p = (px.as_ptr().add(j * 4) as *const u32).read_unaligned();
                    let p16 = vmovl_u8(vcreate_u8(p as u64));
                    acc = vmlal_n_s16(acc, vreinterpret_s16_u16(vget_low_u16(p16)), w);
                }
                let narrow = vqshrn_n_s32::<14>(acc);
                let bytes = vqmovun_s16(vcombine_s16(narrow, narrow));
                let out = vget_lane_u32::<0>(vreinterpret_u32_u8(bytes));
                (dst.as_mut_ptr().add(i * 4) as *mut u32).write_unaligned(out);
            }
        }
    }

    /// Returns how many leading bytes of `dst` were written.
    pub fn vpass(rows: &[&[u8]], weights: &[i16], dst: &mut [u8]) -> usize {
        let len = dst.len();
        assert!(rows.iter().all(|r| r.len() >= len));
        let mut i = 0;
        // SAFETY: every row and `dst` hold at least `len` bytes (asserted above) and the loop
        // only touches `i..i + 16` while `i + 16 <= len`.
        unsafe {
            while i + 16 <= len {
                let mut a0 = vdupq_n_s32(ROUND);
                let mut a1 = a0;
                let mut a2 = a0;
                let mut a3 = a0;
                for (row, &w) in rows.iter().zip(weights) {
                    let v = vld1q_u8(row.as_ptr().add(i));
                    let lo = vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(v)));
                    let hi = vreinterpretq_s16_u16(vmovl_u8(vget_high_u8(v)));
                    a0 = vmlal_n_s16(a0, vget_low_s16(lo), w);
                    a1 = vmlal_n_s16(a1, vget_high_s16(lo), w);
                    a2 = vmlal_n_s16(a2, vget_low_s16(hi), w);
                    a3 = vmlal_n_s16(a3, vget_high_s16(hi), w);
                }
                let lo = vcombine_s16(vqshrn_n_s32::<14>(a0), vqshrn_n_s32::<14>(a1));
                let hi = vcombine_s16(vqshrn_n_s32::<14>(a2), vqshrn_n_s32::<14>(a3));
                vst1q_u8(dst.as_mut_ptr().add(i), vcombine_u8(vqmovun_s16(lo), vqmovun_s16(hi)));
                i += 16;
            }
        }
        i
    }

    /// 2×2 box average of two source rows into `dst`; returns output pixels written.
    pub fn box2_row(r0: &[u8], r1: &[u8], dst: &mut [u8]) -> usize {
        let n = dst.len() / 4;
        assert!(r0.len() >= n * 8 && r1.len() >= n * 8);
        let mut i = 0;
        // SAFETY: each step reads 32 bytes at `i * 8` from both rows and writes 16 at `i * 4`,
        // all in bounds while `i + 4 <= n` (asserted above).
        unsafe {
            while i + 4 <= n {
                let a = vld1q_u32(r0.as_ptr().add(i * 8) as *const u32);
                let b = vld1q_u32(r0.as_ptr().add(i * 8 + 16) as *const u32);
                let c = vld1q_u32(r1.as_ptr().add(i * 8) as *const u32);
                let d = vld1q_u32(r1.as_ptr().add(i * 8 + 16) as *const u32);
                let e0 = vreinterpretq_u8_u32(vuzp1q_u32(a, b));
                let o0 = vreinterpretq_u8_u32(vuzp2q_u32(a, b));
                let e1 = vreinterpretq_u8_u32(vuzp1q_u32(c, d));
                let o1 = vreinterpretq_u8_u32(vuzp2q_u32(c, d));
                let lo = vaddq_u16(
                    vaddl_u8(vget_low_u8(e0), vget_low_u8(o0)),
                    vaddl_u8(vget_low_u8(e1), vget_low_u8(o1)),
                );
                let hi = vaddq_u16(vaddl_high_u8(e0, o0), vaddl_high_u8(e1, o1));
                let out = vcombine_u8(vrshrn_n_u16::<2>(lo), vrshrn_n_u16::<2>(hi));
                vst1q_u8(dst.as_mut_ptr().add(i * 4), out);
                i += 4;
            }
        }
        i
    }
}

#[inline]
fn hpass(src: &[u8], dst: &mut [u8], c: &Coeffs) {
    #[cfg(target_arch = "aarch64")]
    neon::hpass(src, dst, c);
    #[cfg(not(target_arch = "aarch64"))]
    hpass_scalar(src, dst, c);
}

#[inline]
fn vpass(rows: &[&[u8]], weights: &[i16], dst: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    let done = neon::vpass(rows, weights, dst);
    #[cfg(not(target_arch = "aarch64"))]
    let done = 0;
    vpass_scalar(rows, weights, dst, done);
}

fn box2_row_scalar(r0: &[u8], r1: &[u8], dst: &mut [u8], from: usize) {
    for (i, out) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate().skip(from) {
        let (a, b) = (&r0[i * 8..i * 8 + 8], &r1[i * 8..i * 8 + 8]);
        for ch in 0..4 {
            out[ch] = ((a[ch] as u16 + a[ch + 4] as u16 + b[ch] as u16 + b[ch + 4] as u16 + 2) >> 2) as u8;
        }
    }
}

#[inline]
pub(crate) fn box2_row(r0: &[u8], r1: &[u8], dst: &mut [u8]) {
    #[cfg(target_arch = "aarch64")]
    let done = neon::box2_row(r0, r1, dst);
    #[cfg(not(target_arch = "aarch64"))]
    let done = 0;
    box2_row_scalar(r0, r1, dst, done);
}

/// Run `f(first_row, band)` over horizontal bands of `dst`, in parallel when it is worth it.
fn for_bands(dst: &mut [u8], row_bytes: usize, pixels: usize, f: impl Fn(usize, &mut [u8]) + Sync) {
    let rows = dst.len() / row_bytes;
    if pixels >= PAR_MIN_PIXELS {
        let band = rows.div_ceil(rayon::current_num_threads() * 4).max(8);
        dst.par_chunks_mut(band * row_bytes).enumerate().for_each(|(b, out)| f(b * band, out));
    } else {
        f(0, dst);
    }
}

fn box2_into(src: View<'_>, dst: &mut [u8]) {
    let (dw, dh) = (src.width / 2, src.height / 2);
    debug_assert_eq!(dst.len(), dw * dh * 4);
    for_bands(dst, dw * 4, src.pixels(), |y0, band| {
        for (i, out) in band.chunks_exact_mut(dw * 4).enumerate() {
            let y = (y0 + i) * 2;
            box2_row(src.row(y), src.row(y + 1), out);
        }
    });
}

/// Resample `src` into a tightly packed `dw` × `dh` buffer of the same pixel format.
/// `scratch` is working memory for [`Filter::Auto`]'s pre-halving; pass a long-lived buffer
/// to avoid reallocating it.
pub(crate) fn resize_view(
    src: View<'_>,
    dw: usize,
    dh: usize,
    filter: Filter,
    dst: &mut [u8],
    scratch: &mut Vec<u8>,
) {
    assert!(src.width > 0 && src.height > 0 && dw > 0 && dh > 0);
    assert_eq!(dst.len(), dw * dh * 4);
    if dw == src.width && dh == src.height {
        for (y, out) in dst.chunks_exact_mut(dw * 4).enumerate() {
            out.copy_from_slice(src.row(y));
        }
        return;
    }
    let exact_half = src.width == dw * 2 && src.height == dh * 2;
    if exact_half && matches!(filter, Filter::Auto | Filter::Box) {
        return box2_into(src, dst);
    }
    if filter == Filter::Auto && src.width >= dw * 2 && src.height >= dh * 2 {
        // Shrinking by more than 2x: halve with the cheap exact box first, so the expensive
        // filter runs over a quarter of the pixels with a quarter of the taps.
        let (hw, hh) = (src.width / 2, src.height / 2);
        set_len(scratch, hw * hh * 4);
        box2_into(src, scratch);
        let half = View::tight(scratch, hw, hh, src.format);
        return resize_view(half, dw, dh, Filter::Auto, dst, &mut Vec::new());
    }
    let filter = filter.resolve(src.width, src.height, dw, dh);
    let hc = Coeffs::new(src.width, dw, filter);
    let vc = Coeffs::new(src.height, dh, filter);
    let row_bytes = dw * 4;
    if dh <= src.height {
        // Shrinking vertically: blend source rows first (the vertical pass handles 16 bytes
        // per instruction straight from the frame), then run the costlier horizontal pass
        // once per *output* row instead of once per source row.
        for_bands(dst, row_bytes, src.pixels(), |y0, band| {
            let mut blended = vec![0u8; src.width * 4];
            let mut window: Vec<&[u8]> = Vec::with_capacity(vc.taps);
            for (i, out) in band.chunks_exact_mut(row_bytes).enumerate() {
                let (start, w) = vc.window(y0 + i);
                window.clear();
                window.extend((0..vc.taps).map(|k| src.row(start + k)));
                if dw == src.width {
                    vpass(&window, w, out);
                } else {
                    vpass(&window, w, &mut blended);
                    hpass(&blended, out, &hc);
                }
            }
        });
        return;
    }
    for_bands(dst, row_bytes, dw * dh, |y0, band| {
        let rows = band.len() / row_bytes;
        // Enlarging vertically: horizontally filter just the source rows this band needs,
        // then blend them.
        let first = vc.starts[y0] as usize;
        let last = vc.starts[y0 + rows - 1] as usize + vc.taps;
        let mut tmp = vec![0u8; (last - first) * row_bytes];
        for (i, out) in tmp.chunks_exact_mut(row_bytes).enumerate() {
            hpass(src.row(first + i), out, &hc);
        }
        let mut window: Vec<&[u8]> = Vec::with_capacity(vc.taps);
        for (i, out) in band.chunks_exact_mut(row_bytes).enumerate() {
            let (start, w) = vc.window(y0 + i);
            window.clear();
            window.extend((0..vc.taps).map(|k| &tmp[(start - first + k) * row_bytes..][..row_bytes]));
            vpass(&window, w, out);
        }
    });
}

/// Like [`resize_view`] but sizing (and reusing) `out`.
pub(crate) fn resize_view_into(
    src: View<'_>,
    dw: usize,
    dh: usize,
    filter: Filter,
    out: &mut Vec<u8>,
    scratch: &mut Vec<u8>,
) {
    set_len(out, dw * dh * 4);
    resize_view(src, dw, dh, filter, out, scratch);
}

fn scaled_frame(frame: &Frame, width: u32, height: u32, data: std::sync::Arc<[u8]>) -> Frame {
    derive_frame(frame, width, height, frame.format, frame.bounds, data)
}

/// Resample to exactly `width` × `height` pixels. The result covers the same `bounds`.
///
/// Errors if either the source or the target has a zero dimension.
pub fn resize(frame: &Frame, width: u32, height: u32, filter: Filter) -> Result<Frame> {
    check_frame(frame)?;
    if frame.width == 0 || frame.height == 0 || width == 0 || height == 0 {
        return Err(Error::InvalidArgument(format!(
            "cannot resize {}x{} to {width}x{height}",
            frame.width, frame.height
        )));
    }
    if width == frame.width && height == frame.height && frame.stride == width as usize * 4 {
        return Ok(frame.clone());
    }
    let data = arc_bytes(width as usize * height as usize * 4, |dst| {
        resize_view(View::of(frame), width as usize, height as usize, filter, dst, &mut Vec::new())
    });
    Ok(scaled_frame(frame, width, height, data))
}

/// Halve both dimensions with an exact 2×2 box average (odd trailing rows/columns are dropped).
/// This is the fastest way to turn a Retina capture into a point-resolution image.
pub fn downscale_2x(frame: &Frame) -> Result<Frame> {
    check_frame(frame)?;
    let (w, h) = (frame.width / 2, frame.height / 2);
    if w == 0 || h == 0 {
        return Err(Error::InvalidArgument(format!(
            "{}x{} is too small to halve",
            frame.width, frame.height
        )));
    }
    let data = arc_bytes(w as usize * h as usize * 4, |dst| box2_into(View::of(frame), dst));
    Ok(scaled_frame(frame, w, h, data))
}

/// Size limits to shrink a frame to. Unset limits do not apply; a frame is never enlarged.
///
/// The provider presets ([`Fit::CLAUDE`] and friends) encode limits published at the time of
/// writing. Providers change them; check current documentation before relying on one.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Fit {
    /// Neither dimension may exceed this many pixels.
    pub max_long_edge: Option<u32>,
    /// The shorter dimension may not exceed this many pixels.
    pub max_short_edge: Option<u32>,
    /// `width * height` may not exceed this.
    pub max_pixels: Option<u64>,
    /// Cap on pixels per point. `Some(1.0)` yields at most point resolution, which makes model
    /// coordinates equal to point offsets from the frame's origin.
    pub max_pixels_per_point: Option<f64>,
}

impl Fit {
    /// No limits: the frame is left alone.
    pub const NONE: Fit =
        Fit { max_long_edge: None, max_short_edge: None, max_pixels: None, max_pixels_per_point: None };

    /// Anthropic's standard vision budget: long edge ≤ 1568 px and ≤ 1.15 megapixels. Larger
    /// images are downscaled server-side anyway, which costs latency and blurs coordinates.
    pub const CLAUDE: Fit = Fit { max_long_edge: Some(1568), max_pixels: Some(1_150_000), ..Fit::NONE };

    /// The high-resolution budget of newer Claude models: long edge ≤ 2576 px, ≤ 3.75 megapixels.
    pub const CLAUDE_HIGH_RES: Fit =
        Fit { max_long_edge: Some(2576), max_pixels: Some(3_750_000), ..Fit::NONE };

    /// OpenAI "high detail" vision: short side ≤ 768 px, long side ≤ 2048 px.
    pub const OPENAI_HIGH: Fit = Fit { max_long_edge: Some(2048), max_short_edge: Some(768), ..Fit::NONE };

    /// One pixel per point (undo Retina scaling) and nothing else.
    pub const POINTS: Fit = Fit { max_pixels_per_point: Some(1.0), ..Fit::NONE };

    /// Limit both dimensions to `max` pixels.
    pub const fn max_dimension(max: u32) -> Fit {
        Fit { max_long_edge: Some(max), ..Fit::NONE }
    }

    /// Limit the total pixel count to `megapixels` × 10⁶.
    pub fn megapixels(megapixels: f64) -> Fit {
        Fit { max_pixels: Some((megapixels * 1e6) as u64), ..Fit::NONE }
    }

    /// Also cap pixels per point (see [`Fit::max_pixels_per_point`]).
    pub const fn with_max_pixels_per_point(mut self, scale: f64) -> Fit {
        self.max_pixels_per_point = Some(scale);
        self
    }

    /// The largest size within the limits that keeps a `width` × `height` image's aspect ratio.
    /// `pixels_per_point` is the source's backing scale (only used by `max_pixels_per_point`).
    pub fn size(&self, width: u32, height: u32, pixels_per_point: f64) -> (u32, u32) {
        if width == 0 || height == 0 {
            return (width, height);
        }
        let (w, h) = (width as f64, height as f64);
        let mut s = 1.0f64;
        if let Some(m) = self.max_long_edge {
            s = s.min(m as f64 / w.max(h));
        }
        if let Some(m) = self.max_short_edge {
            s = s.min(m as f64 / w.min(h));
        }
        if let Some(m) = self.max_pixels {
            s = s.min((m as f64 / (w * h)).sqrt());
        }
        if let Some(m) = self.max_pixels_per_point {
            if pixels_per_point > 0.0 {
                s = s.min(m / pixels_per_point);
            }
        }
        if s >= 1.0 {
            return (width, height);
        }
        let mut ow = ((w * s).round() as u32).clamp(1, width);
        let mut oh = ((h * s).round() as u32).clamp(1, height);
        // Rounding up may have crossed a limit by a pixel; step back down if so.
        if let Some(m) = self.max_pixels {
            while ow as u64 * oh as u64 > m && (ow > 1 || oh > 1) {
                if ow >= oh {
                    ow -= 1;
                    oh = ((ow as f64 * h / w).round() as u32).clamp(1, oh);
                } else {
                    oh -= 1;
                    ow = ((oh as f64 * w / h).round() as u32).clamp(1, ow);
                }
            }
        }
        (ow, oh)
    }

    /// The size [`fit`] would produce for `frame`.
    pub fn size_for(&self, frame: &Frame) -> (u32, u32) {
        self.size(frame.width, frame.height, frame.scale_x().max(frame.scale_y()))
    }
}

/// A scaled frame plus what is needed to map coordinates back.
#[derive(Debug, Clone)]
pub struct Scaled {
    /// The scaled image. It keeps the source's `bounds`, so `frame.pixel_to_point` and
    /// `frame.point_to_pixel` already account for the scaling.
    pub frame: Frame,
    /// Scaled width / source width (≤ 1).
    pub scale_x: f64,
    /// Scaled height / source height (≤ 1).
    pub scale_y: f64,
}

impl Scaled {
    /// Map a coordinate the model produced on the scaled image to a global point.
    #[inline]
    pub fn to_point(&self, x: f64, y: f64) -> Point {
        self.frame.pixel_to_point(x, y)
    }

    /// Map a coordinate on the scaled image to a pixel coordinate of the source frame.
    #[inline]
    pub fn to_source_pixel(&self, x: f64, y: f64) -> (f64, f64) {
        (x / self.scale_x, y / self.scale_y)
    }

    /// Map a global point to a coordinate on the scaled image.
    #[inline]
    pub fn from_point(&self, p: Point) -> (f64, f64) {
        self.frame.point_to_pixel(p)
    }
}

/// Shrink `frame` to satisfy `limits`. If it already does, the frame is returned as a cheap
/// clone with scale factors of 1.
pub fn fit(frame: &Frame, limits: &Fit, filter: Filter) -> Result<Scaled> {
    let (w, h) = limits.size_for(frame);
    let scaled =
        if (w, h) == (frame.width, frame.height) { frame.clone() } else { resize(frame, w, h, filter)? };
    Ok(Scaled {
        scale_x: if frame.width > 0 { w as f64 / frame.width as f64 } else { 1.0 },
        scale_y: if frame.height > 0 { h as f64 / frame.height as f64 } else { 1.0 },
        frame: scaled,
    })
}

/// Shrink so neither dimension exceeds `max` pixels. Shorthand for [`fit`] with
/// [`Fit::max_dimension`].
pub fn fit_max_dimension(frame: &Frame, max: u32, filter: Filter) -> Result<Scaled> {
    fit(frame, &Fit::max_dimension(max), filter)
}

/// Shrink so the frame has at most `megapixels` × 10⁶ pixels.
pub fn fit_megapixels(frame: &Frame, megapixels: f64, filter: Filter) -> Result<Scaled> {
    fit(frame, &Fit::megapixels(megapixels), filter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::{PixelFormat, Rect};
    use proptest::prelude::*;

    fn frame_from(w: u32, h: u32, pad: usize, f: impl Fn(u32, u32) -> [u8; 4]) -> Frame {
        let stride = w as usize * 4 + pad;
        let mut data = vec![0xEEu8; stride * h as usize];
        for y in 0..h {
            for x in 0..w {
                let i = y as usize * stride + x as usize * 4;
                data[i..i + 4].copy_from_slice(&f(x, y));
            }
        }
        Frame::new(
            w,
            h,
            stride,
            PixelFormat::Bgra8,
            Rect::new(10.0, 20.0, w as f64 / 2.0, h as f64 / 2.0),
            data,
        )
    }

    fn noise(x: u32, y: u32) -> [u8; 4] {
        let v = (x.wrapping_mul(2654435761) ^ y.wrapping_mul(40503)).wrapping_mul(2246822519);
        [(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, 255]
    }

    const FILTERS: [Filter; 5] =
        [Filter::Auto, Filter::Box, Filter::Bilinear, Filter::CatmullRom, Filter::Lanczos3];

    #[test]
    fn coefficients_sum_to_one_and_stay_in_bounds() {
        for filter in FILTERS {
            for (src, dst) in
                [(1, 1), (2, 1), (3, 2), (10, 3), (100, 37), (37, 100), (5120, 1568), (7, 7), (1, 5)]
            {
                let c = Coeffs::new(src, dst, filter);
                assert_eq!(c.starts.len(), dst);
                for i in 0..dst {
                    let (start, w) = c.window(i);
                    assert!(start + w.len() <= src, "{filter:?} {src}->{dst}");
                    assert_eq!(w.iter().map(|&v| v as i32).sum::<i32>(), ONE, "{filter:?} {src}->{dst} @{i}");
                }
            }
        }
    }

    #[test]
    fn flat_images_stay_flat_under_every_filter() {
        let f = frame_from(61, 47, 12, |_, _| [200, 100, 7, 255]);
        for filter in FILTERS {
            for (w, h) in [(30, 23), (61, 20), (17, 47), (100, 90), (1, 1), (61, 47)] {
                let r = resize(&f, w, h, filter).unwrap();
                assert_eq!((r.width, r.height, r.stride), (w, h, w as usize * 4));
                assert!(
                    r.data.as_chunks::<4>().0.iter().all(|p| *p == [200, 100, 7, 255]),
                    "{filter:?} {w}x{h}"
                );
                assert_eq!(r.bounds, f.bounds);
            }
        }
    }

    #[test]
    fn box_2x_is_the_exact_rounded_average() {
        // Odd width and height: the trailing column/row is dropped. Width 23 leaves a scalar tail.
        let f = frame_from(23, 9, 8, noise);
        let d = downscale_2x(&f).unwrap();
        assert_eq!((d.width, d.height), (11, 4));
        for y in 0..4 {
            for x in 0..11 {
                let mut want = [0u8; 4];
                for (c, w) in want.iter_mut().enumerate() {
                    let s: u32 = [(0, 0), (1, 0), (0, 1), (1, 1)]
                        .iter()
                        .map(|&(dx, dy)| f.rgba(x * 2 + dx, y * 2 + dy)[c] as u32)
                        .sum();
                    *w = ((s + 2) / 4) as u8;
                }
                assert_eq!(d.rgba(x, y), want, "({x},{y})");
            }
        }
        // `resize` with Auto on an exact 2x takes the same path.
        let even = frame_from(24, 10, 0, noise);
        assert_eq!(resize(&even, 12, 5, Filter::Auto).unwrap().data, downscale_2x(&even).unwrap().data);
    }

    #[test]
    fn general_box_matches_area_average_for_integer_factors() {
        let f = frame_from(30, 12, 4, noise);
        let d = resize(&f, 10, 4, Filter::Box).unwrap();
        for y in 0..4 {
            for x in 0..10 {
                for c in 0..4 {
                    let mut s = 0u32;
                    for dy in 0..3 {
                        for dx in 0..3 {
                            s += f.rgba(x * 3 + dx, y * 3 + dy)[c] as u32;
                        }
                    }
                    let want = s as f64 / 9.0;
                    // Two fixed-point passes each round once.
                    assert!((d.rgba(x, y)[c] as f64 - want).abs() <= 1.01, "({x},{y})[{c}]");
                }
            }
        }
    }

    #[test]
    fn neon_and_scalar_passes_agree() {
        let f = frame_from(97, 53, 0, noise);
        for filter in [Filter::Box, Filter::Bilinear, Filter::CatmullRom, Filter::Lanczos3] {
            let c = Coeffs::new(97, 41, filter);
            let (mut a, mut b) = (vec![0u8; 41 * 4], vec![0u8; 41 * 4]);
            hpass(f.row(3), &mut a, &c);
            hpass_scalar(f.row(3), &mut b, &c);
            assert_eq!(a, b, "{filter:?} hpass");

            let vc = Coeffs::new(53, 19, filter);
            let (start, w) = vc.window(7);
            let rows: Vec<&[u8]> = (0..vc.taps).map(|k| f.row((start + k) as u32)).collect();
            let (mut a, mut b) = (vec![0u8; 97 * 4], vec![0u8; 97 * 4]);
            vpass(&rows, w, &mut a);
            vpass_scalar(&rows, w, &mut b, 0);
            assert_eq!(a, b, "{filter:?} vpass");
        }
        let (r0, r1) = (f.row(0), f.row(1));
        let (mut a, mut b) = (vec![0u8; 48 * 4], vec![0u8; 48 * 4]);
        box2_row(r0, r1, &mut a);
        box2_row_scalar(r0, r1, &mut b, 0);
        assert_eq!(a, b);
    }

    #[test]
    fn parallel_bands_match_a_row_by_row_reference() {
        // Large enough to split into bands. Downscaling blends rows first, then filters
        // horizontally; upscaling does it the other way round.
        let f = frame_from(900, 700, 0, noise);
        for filter in [Filter::Bilinear, Filter::CatmullRom] {
            let r = resize(&f, 411, 333, filter).unwrap();
            let hc = Coeffs::new(900, 411, filter);
            let vc = Coeffs::new(700, 333, filter);
            for y in [0usize, 1, 150, 332] {
                let (start, w) = vc.window(y);
                let rows: Vec<&[u8]> = (0..vc.taps).map(|k| f.row((start + k) as u32)).collect();
                let mut blended = vec![0u8; 900 * 4];
                vpass_scalar(&rows, w, &mut blended, 0);
                let mut want = vec![0u8; 411 * 4];
                hpass_scalar(&blended, &mut want, &hc);
                assert_eq!(r.row(y as u32), &want[..], "{filter:?} down row {y}");
            }

            let small = frame_from(300, 200, 8, noise);
            let r = resize(&small, 700, 610, filter).unwrap();
            let hc = Coeffs::new(300, 700, filter);
            let vc = Coeffs::new(200, 610, filter);
            let tmp: Vec<Vec<u8>> = (0..200)
                .map(|y| {
                    let mut o = vec![0u8; 700 * 4];
                    hpass_scalar(small.row(y), &mut o, &hc);
                    o
                })
                .collect();
            for y in [0usize, 1, 305, 609] {
                let (start, w) = vc.window(y);
                let rows: Vec<&[u8]> = (0..vc.taps).map(|k| tmp[start + k].as_slice()).collect();
                let mut want = vec![0u8; 700 * 4];
                vpass_scalar(&rows, w, &mut want, 0);
                assert_eq!(r.row(y as u32), &want[..], "{filter:?} up row {y}");
            }
        }
        let big = frame_from(1024, 600, 0, noise);
        let d = downscale_2x(&big).unwrap();
        let mut want = vec![0u8; 512 * 4];
        box2_row_scalar(big.row(598), big.row(599), &mut want, 0);
        assert_eq!(d.row(299), &want[..]);
    }

    #[test]
    fn downscaling_a_gradient_preserves_it() {
        let f = frame_from(256, 64, 0, |x, _| [x as u8, x as u8, x as u8, 255]);
        for filter in [Filter::Box, Filter::Bilinear, Filter::CatmullRom, Filter::Lanczos3] {
            let r = resize(&f, 100, 25, filter).unwrap();
            for x in 5..95u32 {
                let want = (x as f64 + 0.5) * 2.56 - 0.5;
                let got = r.rgba(x, 12)[0] as f64;
                assert!((got - want).abs() <= 1.6, "{filter:?} x={x}: {got} vs {want}");
            }
        }
    }

    #[test]
    fn auto_pre_halves_large_reductions() {
        // 4x in both axes: two exact halvings, i.e. a 4x4 box average.
        let f = frame_from(64, 32, 4, noise);
        let auto = resize(&f, 16, 8, Filter::Auto).unwrap();
        let twice = downscale_2x(&downscale_2x(&f).unwrap()).unwrap();
        assert_eq!(auto.data, twice.data);
        // 3.3x: one halving, then Catmull-Rom over the half-size image.
        let g = frame_from(330, 198, 0, |x, y| [(x / 2) as u8, y as u8, ((x + y) / 3) as u8, 255]);
        let auto = resize(&g, 100, 60, Filter::Auto).unwrap();
        let manual = resize(&downscale_2x(&g).unwrap(), 100, 60, Filter::CatmullRom).unwrap();
        assert_eq!(auto.data, manual.data);
        // ...which on smooth content is indistinguishable from the single-pass filter.
        let single = resize(&g, 100, 60, Filter::CatmullRom).unwrap();
        let worst = auto.data.iter().zip(single.data.iter()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 3, "pre-halving drifted by {worst}");
        // Odd sizes and anisotropic reductions stay in bounds.
        let odd = frame_from(101, 37, 0, noise);
        for (w, h) in [(50, 18), (33, 37), (10, 3), (1, 1), (50, 5)] {
            let r = resize(&odd, w, h, Filter::Auto).unwrap();
            assert_eq!((r.width, r.height), (w, h));
        }
    }

    #[test]
    fn upscaling_works_and_interpolates() {
        let f = frame_from(2, 1, 0, |x, _| if x == 0 { [0, 0, 0, 255] } else { [200, 200, 200, 255] });
        let r = resize(&f, 8, 1, Filter::Bilinear).unwrap();
        let v: Vec<u8> = (0..8).map(|x| r.rgba(x, 0)[0]).collect();
        assert!(v.windows(2).all(|w| w[0] <= w[1]), "{v:?}");
        assert_eq!((v[0], v[7]), (0, 200));
    }

    #[test]
    fn fit_sizes_respect_every_limit() {
        // 16:10 Retina display.
        assert_eq!(Fit::max_dimension(1568).size(2560, 1600, 2.0), (1568, 980));
        assert_eq!(Fit::max_dimension(4000).size(2560, 1600, 2.0), (2560, 1600));
        assert_eq!(Fit::POINTS.size(2560, 1600, 2.0), (1280, 800));
        assert_eq!(Fit::POINTS.size(1280, 800, 1.0), (1280, 800));
        assert_eq!(Fit::OPENAI_HIGH.size(5120, 2880, 2.0), (1365, 768));
        assert_eq!(Fit::NONE.size(5120, 2880, 2.0), (5120, 2880));
        assert_eq!(Fit::max_dimension(10).size(0, 5, 1.0), (0, 5));
        // Portrait: the long edge is the height.
        assert_eq!(Fit::max_dimension(100).size(50, 400, 1.0), (13, 100));
        for (w, h) in [(2560u32, 1600u32), (5120, 2880), (3024, 1964), (1000, 3000), (1151, 1000), (1, 4000)]
        {
            for limits in [Fit::CLAUDE, Fit::CLAUDE_HIGH_RES, Fit::megapixels(0.5)] {
                let (ow, oh) = limits.size(w, h, 2.0);
                assert!(ow >= 1 && oh >= 1 && ow <= w && oh <= h);
                assert!(ow as u64 * oh as u64 <= limits.max_pixels.unwrap(), "{w}x{h} -> {ow}x{oh}");
                if let Some(m) = limits.max_long_edge {
                    assert!(ow.max(oh) <= m);
                }
                // Aspect ratio survives to within a pixel.
                assert!(
                    (ow as f64 / oh as f64 - w as f64 / h as f64).abs() * (oh as f64)
                        <= 1.0 + w as f64 / h as f64
                );
            }
        }
    }

    #[test]
    fn scaled_coordinates_map_back_to_points() {
        // 2x frame covering points (10,20)..(110,70).
        let f = frame_from(200, 100, 0, noise);
        let s = fit(&f, &Fit::max_dimension(50), Filter::Auto).unwrap();
        assert_eq!((s.frame.width, s.frame.height), (50, 25));
        assert_eq!((s.scale_x, s.scale_y), (0.25, 0.25));
        // Model clicks at the centre of the scaled image.
        assert_eq!(s.to_point(25.0, 12.5), Point::new(60.0, 45.0));
        assert_eq!(s.to_source_pixel(25.0, 12.5), (100.0, 50.0));
        assert_eq!(s.from_point(Point::new(60.0, 45.0)), (25.0, 12.5));

        let same = fit(&f, &Fit::CLAUDE, Filter::Auto).unwrap();
        assert!(std::sync::Arc::ptr_eq(&same.frame.data, &f.data));
        assert_eq!(same.scale_x, 1.0);
        assert_eq!(fit_max_dimension(&f, 100, Filter::Box).unwrap().frame.width, 100);
        assert_eq!(fit_megapixels(&f, 0.005, Filter::Box).unwrap().frame.width, 100);
    }

    #[test]
    fn zero_sized_inputs_are_rejected() {
        let f = frame_from(4, 4, 0, noise);
        assert!(resize(&f, 0, 4, Filter::Box).is_err());
        let empty = Frame::new(0, 0, 0, PixelFormat::Bgra8, Rect::default(), Vec::new());
        assert!(resize(&empty, 4, 4, Filter::Box).is_err());
        assert!(downscale_2x(&frame_from(1, 5, 0, noise)).is_err());
    }

    fn random_bytes(n: usize, seed: u32) -> Vec<u8> {
        let mut s = seed.wrapping_mul(2654435761) | 1;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s >> 7) as u8
            })
            .collect()
    }

    /// The SIMD kernels against the scalar reference at every length from 0 up past several
    /// vector widths, with random data, random (including negative and saturating) weights
    /// and every tap count, so main loops and tails are both covered.
    #[test]
    fn simd_kernels_match_scalar_at_every_length() {
        for n in 0..=70usize {
            // box2_row: n output pixels from two rows of 2n (plus slack the kernel must ignore).
            let r0 = random_bytes(n * 8 + 12, n as u32 + 1);
            let r1 = random_bytes(n * 8 + 12, n as u32 + 99);
            let mut a = vec![0x5Au8; n * 4 + 8];
            let mut b = a.clone();
            box2_row(&r0, &r1, &mut a[..n * 4]);
            box2_row_scalar(&r0, &r1, &mut b[..n * 4], 0);
            assert_eq!(a, b, "box2_row n={n}");

            for taps in 1..=7usize {
                let len = n * 4 + n % 4; // byte lengths that are not multiples of 16
                let rows_data: Vec<Vec<u8>> =
                    (0..taps).map(|k| random_bytes(len + 3, (n * 7 + k) as u32 + 5)).collect();
                let rows: Vec<&[u8]> = rows_data.iter().map(|r| &r[..]).collect();
                let w = random_bytes(taps * 2, (n + taps) as u32);
                let weights: Vec<i16> =
                    w.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes([c[0], c[1]]) / 3).collect();
                let mut a = vec![0u8; len];
                let mut b = vec![0u8; len];
                vpass(&rows, &weights, &mut a);
                vpass_scalar(&rows, &weights, &mut b, 0);
                assert_eq!(a, b, "vpass n={n} taps={taps}");

                // hpass with hand-made coefficients: arbitrary starts and weights.
                let src_px = n + taps + 2;
                let src = random_bytes(src_px * 4, (n * 13 + taps) as u32);
                let dst_px = n;
                let starts: Vec<u32> =
                    (0..dst_px).map(|i| ((i * 5 + taps) % (src_px - taps + 1)) as u32).collect();
                let wts = random_bytes(dst_px * taps * 2, (n * 3 + taps) as u32 + 17);
                let weights: Vec<i16> =
                    wts.as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes([c[0], c[1]]) / 2).collect();
                let c = Coeffs { starts, weights, taps };
                let mut a = vec![0u8; dst_px * 4];
                let mut b = vec![0u8; dst_px * 4];
                hpass(&src, &mut a, &c);
                hpass_scalar(&src, &mut b, &c);
                assert_eq!(a, b, "hpass n={n} taps={taps}");
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn resize_output_stays_within_the_input_range_for_non_ringing_filters(
            sw in 1u32..40, sh in 1u32..40, dw in 1u32..40, dh in 1u32..40, lo in 0u8..200, span in 0u8..55, seed in any::<u32>()
        ) {
            let f = frame_from(sw, sh, 0, |x, y| {
                let n = noise(x ^ seed, y);
                [lo + n[0] % (span + 1), lo + n[1] % (span + 1), lo + n[2] % (span + 1), 255]
            });
            for filter in [Filter::Box, Filter::Bilinear] {
                let r = resize(&f, dw, dh, filter).unwrap();
                for p in r.data.as_chunks::<4>().0.iter() {
                    prop_assert!(p[0] >= lo && p[0] <= lo + span);
                    prop_assert_eq!(p[3], 255);
                }
            }
            // The ringing filters must at least not panic or go out of bounds.
            resize(&f, dw, dh, Filter::Lanczos3).unwrap();
            resize(&f, dw, dh, Filter::CatmullRom).unwrap();
        }
    }
}
