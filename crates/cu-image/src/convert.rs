//! Pixel format conversion: BGRA↔RGBA, 4-channel → RGB, RGB → 4-channel.
//!
//! The slice functions pick the best implementation for the running CPU (NEON on aarch64;
//! AVX2 or SSSE3 on x86_64, detected at run time; scalar otherwise). [`scalar`] holds the
//! reference implementations every SIMD path is tested against. The frame functions are
//! stride-aware and spread large frames over the thread pool.

use cu_core::{Frame, PixelFormat};
use rayon::prelude::*;

use crate::util::{arc_bytes, derive_frame, set_len, View, PAR_MIN_PIXELS};

/// Reference implementations. Slow paths and the tail of every SIMD loop use these.
pub mod scalar {
    /// Swap bytes 0 and 2 of every 4-byte pixel (BGRA↔RGBA).
    pub fn swap_rb(src: &[u8], dst: &mut [u8]) {
        assert_eq!(src.len(), dst.len());
        for (s, d) in src.as_chunks::<4>().0.iter().zip(dst.as_chunks_mut::<4>().0.iter_mut()) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    }

    /// In-place [`swap_rb`].
    pub fn swap_rb_in_place(buf: &mut [u8]) {
        for p in buf.as_chunks_mut::<4>().0.iter_mut() {
            p.swap(0, 2);
        }
    }

    /// BGRA → RGB, dropping alpha.
    pub fn bgra_to_rgb(src: &[u8], dst: &mut [u8]) {
        assert_eq!(src.len() / 4 * 3, dst.len());
        for (s, d) in src.as_chunks::<4>().0.iter().zip(dst.as_chunks_mut::<3>().0.iter_mut()) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
        }
    }

    /// RGBA → RGB, dropping alpha.
    pub fn rgba_to_rgb(src: &[u8], dst: &mut [u8]) {
        assert_eq!(src.len() / 4 * 3, dst.len());
        for (s, d) in src.as_chunks::<4>().0.iter().zip(dst.as_chunks_mut::<3>().0.iter_mut()) {
            d[0] = s[0];
            d[1] = s[1];
            d[2] = s[2];
        }
    }

    /// RGB → RGBA with opaque alpha.
    pub fn rgb_to_rgba(src: &[u8], dst: &mut [u8]) {
        assert_eq!(src.len() / 3 * 4, dst.len());
        for (s, d) in src.as_chunks::<3>().0.iter().zip(dst.as_chunks_mut::<4>().0.iter_mut()) {
            d[0] = s[0];
            d[1] = s[1];
            d[2] = s[2];
            d[3] = 255;
        }
    }

    /// RGB → BGRA with opaque alpha.
    pub fn rgb_to_bgra(src: &[u8], dst: &mut [u8]) {
        assert_eq!(src.len() / 3 * 4, dst.len());
        for (s, d) in src.as_chunks::<3>().0.iter().zip(dst.as_chunks_mut::<4>().0.iter_mut()) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = 255;
        }
    }
}

#[cfg(target_arch = "aarch64")]
mod neon {
    use std::arch::aarch64::*;

    const SWAP: [u8; 16] = [2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15];

    /// Swap R and B for `n` pixels. `src` and `dst` may be the same pointer.
    ///
    /// # Safety
    /// `src` must be readable and `dst` writable for `n * 4` bytes; they must be either
    /// identical or non-overlapping.
    pub unsafe fn swap_rb(src: *const u8, dst: *mut u8, n: usize) -> usize {
        let idx = vld1q_u8(SWAP.as_ptr());
        let mut i = 0;
        while i + 16 <= n {
            let s = src.add(i * 4);
            let d = dst.add(i * 4);
            let a = vqtbl1q_u8(vld1q_u8(s), idx);
            let b = vqtbl1q_u8(vld1q_u8(s.add(16)), idx);
            let c = vqtbl1q_u8(vld1q_u8(s.add(32)), idx);
            let e = vqtbl1q_u8(vld1q_u8(s.add(48)), idx);
            vst1q_u8(d, a);
            vst1q_u8(d.add(16), b);
            vst1q_u8(d.add(32), c);
            vst1q_u8(d.add(48), e);
            i += 16;
        }
        while i + 4 <= n {
            vst1q_u8(dst.add(i * 4), vqtbl1q_u8(vld1q_u8(src.add(i * 4)), idx));
            i += 4;
        }
        i
    }

    /// 4-channel → RGB for `n` pixels; `swap` reverses the first three channels.
    ///
    /// # Safety
    /// `src` readable for `n * 4` bytes, `dst` writable for `n * 3`, non-overlapping.
    pub unsafe fn to_rgb(src: *const u8, dst: *mut u8, n: usize, swap: bool) -> usize {
        let mut i = 0;
        while i + 16 <= n {
            let p = vld4q_u8(src.add(i * 4));
            let out = if swap { uint8x16x3_t(p.2, p.1, p.0) } else { uint8x16x3_t(p.0, p.1, p.2) };
            vst3q_u8(dst.add(i * 3), out);
            i += 16;
        }
        i
    }

    /// RGB → 4-channel with opaque alpha for `n` pixels.
    ///
    /// # Safety
    /// `src` readable for `n * 3` bytes, `dst` writable for `n * 4`, non-overlapping.
    pub unsafe fn from_rgb(src: *const u8, dst: *mut u8, n: usize, swap: bool) -> usize {
        let alpha = vdupq_n_u8(255);
        let mut i = 0;
        while i + 16 <= n {
            let p = vld3q_u8(src.add(i * 3));
            let out =
                if swap { uint8x16x4_t(p.2, p.1, p.0, alpha) } else { uint8x16x4_t(p.0, p.1, p.2, alpha) };
            vst4q_u8(dst.add(i * 4), out);
            i += 16;
        }
        i
    }
}

/// `pshufb` control masks. They live outside the x86 module so a portable test can check
/// them against the scalar reference on any machine.
#[cfg(any(target_arch = "x86_64", test))]
mod masks {
    /// BGRA↔RGBA: swap bytes 0 and 2 of each pixel.
    pub const SWAP: [i8; 16] = [2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15];
    /// Four BGRA pixels → 12 bytes of RGB (then 4 zero bytes).
    pub const TO_RGB_SWAP: [i8; 16] = [2, 1, 0, 6, 5, 4, 10, 9, 8, 14, 13, 12, -1, -1, -1, -1];
    /// Four RGBA pixels → 12 bytes of RGB (then 4 zero bytes).
    pub const TO_RGB_KEEP: [i8; 16] = [0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1];
    /// 12 bytes of RGB → four BGRx pixels (alpha is OR-ed in afterwards).
    pub const FROM_RGB_SWAP: [i8; 16] = [2, 1, 0, -1, 5, 4, 3, -1, 8, 7, 6, -1, 11, 10, 9, -1];
    /// 12 bytes of RGB → four RGBx pixels.
    pub const FROM_RGB_KEEP: [i8; 16] = [0, 1, 2, -1, 3, 4, 5, -1, 6, 7, 8, -1, 9, 10, 11, -1];
    /// `vpermd` control packing two 12-byte lanes together: dwords 0,1,2 then 4,5,6.
    pub const PACK_LANES: [i32; 8] = [0, 1, 2, 4, 5, 6, 3, 7];
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::masks;
    use std::arch::x86_64::*;

    #[inline(always)]
    unsafe fn mask128(m: &[i8; 16]) -> __m128i {
        _mm_loadu_si128(m.as_ptr() as *const __m128i)
    }

    /// The same 16-byte mask in both 128-bit lanes.
    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn mask256(m: &[i8; 16]) -> __m256i {
        _mm256_broadcastsi128_si256(mask128(m))
    }

    /// # Safety
    /// Requires SSSE3. Pointer contract as for the NEON `swap_rb`.
    #[target_feature(enable = "ssse3")]
    pub unsafe fn swap_rb_ssse3(src: *const u8, dst: *mut u8, n: usize) -> usize {
        let idx = mask128(&masks::SWAP);
        let mut i = 0;
        while i + 4 <= n {
            let v = _mm_loadu_si128(src.add(i * 4) as *const __m128i);
            _mm_storeu_si128(dst.add(i * 4) as *mut __m128i, _mm_shuffle_epi8(v, idx));
            i += 4;
        }
        i
    }

    /// # Safety
    /// Requires AVX2. Pointer contract as for the NEON `swap_rb`.
    #[target_feature(enable = "avx2")]
    pub unsafe fn swap_rb_avx2(src: *const u8, dst: *mut u8, n: usize) -> usize {
        let idx = mask256(&masks::SWAP);
        let mut i = 0;
        while i + 8 <= n {
            let v = _mm256_loadu_si256(src.add(i * 4) as *const __m256i);
            _mm256_storeu_si256(dst.add(i * 4) as *mut __m256i, _mm256_shuffle_epi8(v, idx));
            i += 8;
        }
        i
    }

    /// # Safety
    /// Requires SSSE3. `src` readable for `n * 4` bytes, `dst` writable for `n * 3`.
    #[target_feature(enable = "ssse3")]
    pub unsafe fn to_rgb_ssse3(src: *const u8, dst: *mut u8, n: usize, swap: bool) -> usize {
        let idx = mask128(if swap { &masks::TO_RGB_SWAP } else { &masks::TO_RGB_KEEP });
        let mut i = 0;
        // Each step stores 16 bytes but only 12 are payload, so stop while 16 still fit.
        while (n - i) * 3 >= 16 {
            let v = _mm_loadu_si128(src.add(i * 4) as *const __m128i);
            _mm_storeu_si128(dst.add(i * 3) as *mut __m128i, _mm_shuffle_epi8(v, idx));
            i += 4;
        }
        i
    }

    /// # Safety
    /// Requires AVX2. `src` readable for `n * 4` bytes, `dst` writable for `n * 3`.
    #[target_feature(enable = "avx2")]
    pub unsafe fn to_rgb_avx2(src: *const u8, dst: *mut u8, n: usize, swap: bool) -> usize {
        let idx = mask256(if swap { &masks::TO_RGB_SWAP } else { &masks::TO_RGB_KEEP });
        let pack = _mm256_loadu_si256(masks::PACK_LANES.as_ptr() as *const __m256i);
        let mut i = 0;
        // Each step stores 32 bytes but only 24 are payload.
        while (n - i) * 3 >= 32 {
            let v = _mm256_loadu_si256(src.add(i * 4) as *const __m256i);
            let v = _mm256_permutevar8x32_epi32(_mm256_shuffle_epi8(v, idx), pack);
            _mm256_storeu_si256(dst.add(i * 3) as *mut __m256i, v);
            i += 8;
        }
        i
    }

    /// # Safety
    /// Requires SSSE3. `src` readable for `n * 3` bytes, `dst` writable for `n * 4`.
    #[target_feature(enable = "ssse3")]
    pub unsafe fn from_rgb_ssse3(src: *const u8, dst: *mut u8, n: usize, swap: bool) -> usize {
        let idx = mask128(if swap { &masks::FROM_RGB_SWAP } else { &masks::FROM_RGB_KEEP });
        let alpha = _mm_set1_epi32(0xFF00_0000u32 as i32);
        let mut i = 0;
        // Each step loads 16 bytes but only consumes 12.
        while (n - i) * 3 >= 16 {
            let v = _mm_loadu_si128(src.add(i * 3) as *const __m128i);
            _mm_storeu_si128(dst.add(i * 4) as *mut __m128i, _mm_or_si128(_mm_shuffle_epi8(v, idx), alpha));
            i += 4;
        }
        i
    }
}

/// Which implementation the dispatching functions use on this CPU: `"neon"`, `"avx2"`,
/// `"ssse3"` or `"scalar"`.
pub fn implementation() -> &'static str {
    #[cfg(target_arch = "aarch64")]
    {
        "neon"
    }
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("avx2") {
            "avx2"
        } else if is_x86_feature_detected!("ssse3") {
            "ssse3"
        } else {
            "scalar"
        }
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        "scalar"
    }
}

/// Run the widest available SIMD kernel over a prefix of the pixels; returns how many pixels
/// it handled (the caller finishes the rest with scalar code).
mod accel {
    /// # Safety
    /// `src` readable and `dst` writable for `n * 4` bytes; identical or non-overlapping.
    #[inline]
    pub unsafe fn swap_rb(src: *const u8, dst: *mut u8, n: usize) -> usize {
        #[cfg(target_arch = "aarch64")]
        return super::neon::swap_rb(src, dst, n);
        #[cfg(target_arch = "x86_64")]
        return if is_x86_feature_detected!("avx2") {
            super::x86::swap_rb_avx2(src, dst, n)
        } else if is_x86_feature_detected!("ssse3") {
            super::x86::swap_rb_ssse3(src, dst, n)
        } else {
            0
        };
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            let _ = (src, dst, n);
            0
        }
    }

    /// # Safety
    /// `src` readable for `n * 4` bytes, `dst` writable for `n * 3`, non-overlapping.
    #[inline]
    pub unsafe fn to_rgb(src: *const u8, dst: *mut u8, n: usize, swap: bool) -> usize {
        #[cfg(target_arch = "aarch64")]
        return super::neon::to_rgb(src, dst, n, swap);
        #[cfg(target_arch = "x86_64")]
        return if is_x86_feature_detected!("avx2") {
            super::x86::to_rgb_avx2(src, dst, n, swap)
        } else if is_x86_feature_detected!("ssse3") {
            super::x86::to_rgb_ssse3(src, dst, n, swap)
        } else {
            0
        };
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            let _ = (src, dst, n, swap);
            0
        }
    }

    /// # Safety
    /// `src` readable for `n * 3` bytes, `dst` writable for `n * 4`, non-overlapping.
    #[inline]
    pub unsafe fn from_rgb(src: *const u8, dst: *mut u8, n: usize, swap: bool) -> usize {
        #[cfg(target_arch = "aarch64")]
        return super::neon::from_rgb(src, dst, n, swap);
        #[cfg(target_arch = "x86_64")]
        return if is_x86_feature_detected!("ssse3") {
            super::x86::from_rgb_ssse3(src, dst, n, swap)
        } else {
            0
        };
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            let _ = (src, dst, n, swap);
            0
        }
    }
}

/// Swap bytes 0 and 2 of every 4-byte pixel (BGRA↔RGBA). Panics if the lengths differ.
pub fn swap_rb(src: &[u8], dst: &mut [u8]) {
    assert_eq!(src.len(), dst.len());
    let n = src.len() / 4;
    // SAFETY: both slices hold `n * 4` bytes and, being `&` and `&mut`, cannot overlap.
    let done = unsafe { accel::swap_rb(src.as_ptr(), dst.as_mut_ptr(), n) };
    scalar::swap_rb(&src[done * 4..n * 4], &mut dst[done * 4..n * 4]);
}

/// In-place [`swap_rb`].
pub fn swap_rb_in_place(buf: &mut [u8]) {
    let n = buf.len() / 4;
    let p = buf.as_mut_ptr();
    // SAFETY: `p` is valid for `n * 4` bytes and the kernels allow src == dst (each vector
    // is fully loaded before it is stored).
    let done = unsafe { accel::swap_rb(p, p, n) };
    scalar::swap_rb_in_place(&mut buf[done * 4..n * 4]);
}

#[inline]
fn to_rgb(src: &[u8], dst: &mut [u8], swap: bool) {
    let n = src.len() / 4;
    assert_eq!(n * 3, dst.len());
    // SAFETY: `src` holds `n * 4` bytes, `dst` holds `n * 3`, and they cannot overlap.
    let done = unsafe { accel::to_rgb(src.as_ptr(), dst.as_mut_ptr(), n, swap) };
    let (s, d) = (&src[done * 4..n * 4], &mut dst[done * 3..]);
    if swap {
        scalar::bgra_to_rgb(s, d)
    } else {
        scalar::rgba_to_rgb(s, d)
    }
}

#[inline]
fn from_rgb(src: &[u8], dst: &mut [u8], swap: bool) {
    let n = src.len() / 3;
    assert_eq!(n * 4, dst.len());
    // SAFETY: `src` holds `n * 3` bytes, `dst` holds `n * 4`, and they cannot overlap.
    let done = unsafe { accel::from_rgb(src.as_ptr(), dst.as_mut_ptr(), n, swap) };
    let (s, d) = (&src[done * 3..n * 3], &mut dst[done * 4..]);
    if swap {
        scalar::rgb_to_bgra(s, d)
    } else {
        scalar::rgb_to_rgba(s, d)
    }
}

/// BGRA → RGB, dropping alpha. `dst` must hold exactly 3 bytes per source pixel.
pub fn bgra_to_rgb(src: &[u8], dst: &mut [u8]) {
    to_rgb(src, dst, true)
}

/// RGBA → RGB, dropping alpha. `dst` must hold exactly 3 bytes per source pixel.
pub fn rgba_to_rgb(src: &[u8], dst: &mut [u8]) {
    to_rgb(src, dst, false)
}

/// RGB → RGBA with opaque alpha. `dst` must hold exactly 4 bytes per source pixel.
pub fn rgb_to_rgba(src: &[u8], dst: &mut [u8]) {
    from_rgb(src, dst, false)
}

/// RGB → BGRA with opaque alpha. `dst` must hold exactly 4 bytes per source pixel.
pub fn rgb_to_bgra(src: &[u8], dst: &mut [u8]) {
    from_rgb(src, dst, true)
}

/// A packed output layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    Rgb,
    Rgba,
    Bgra,
}

impl Layout {
    pub const fn bytes(self) -> usize {
        match self {
            Layout::Rgb => 3,
            _ => 4,
        }
    }
}

/// Convert one unpadded row of `format` pixels into `layout`.
#[inline]
pub(crate) fn convert_row(format: PixelFormat, src: &[u8], layout: Layout, dst: &mut [u8]) {
    match (format, layout) {
        (PixelFormat::Bgra8, Layout::Rgb) => bgra_to_rgb(src, dst),
        (PixelFormat::Rgba8, Layout::Rgb) => rgba_to_rgb(src, dst),
        (PixelFormat::Bgra8, Layout::Rgba) | (PixelFormat::Rgba8, Layout::Bgra) => swap_rb(src, dst),
        (PixelFormat::Bgra8, Layout::Bgra) | (PixelFormat::Rgba8, Layout::Rgba) => dst.copy_from_slice(src),
    }
}

/// Convert a whole view into a tightly packed `layout` buffer (`dst` must be exactly that size).
pub(crate) fn convert_view(view: View<'_>, layout: Layout, dst: &mut [u8]) {
    let row_bytes = view.width * layout.bytes();
    assert_eq!(dst.len(), row_bytes * view.height);
    if row_bytes == 0 {
        return;
    }
    if view.pixels() >= PAR_MIN_PIXELS {
        // Bands rather than single rows keep per-task overhead negligible.
        let band = (view.height / (rayon::current_num_threads() * 2)).max(16);
        dst.par_chunks_mut(row_bytes * band).enumerate().for_each(|(b, out)| {
            for (i, out_row) in out.chunks_exact_mut(row_bytes).enumerate() {
                convert_row(view.format, view.row(b * band + i), layout, out_row);
            }
        });
    } else {
        for (y, out_row) in dst.chunks_exact_mut(row_bytes).enumerate() {
            convert_row(view.format, view.row(y), layout, out_row);
        }
    }
}

fn into_vec(frame: &Frame, layout: Layout, out: &mut Vec<u8>) {
    set_len(out, frame.width as usize * frame.height as usize * layout.bytes());
    convert_view(View::of(frame), layout, out);
}

/// Tightly packed RGB (alpha dropped), whatever the frame's format and stride.
pub fn to_rgb_vec(frame: &Frame) -> Vec<u8> {
    let mut out = Vec::new();
    into_vec(frame, Layout::Rgb, &mut out);
    out
}

/// Tightly packed RGBA. A faster equivalent of [`Frame::to_rgba`].
pub fn to_rgba_vec(frame: &Frame) -> Vec<u8> {
    let mut out = Vec::new();
    into_vec(frame, Layout::Rgba, &mut out);
    out
}

/// Tightly packed BGRA.
pub fn to_bgra_vec(frame: &Frame) -> Vec<u8> {
    let mut out = Vec::new();
    into_vec(frame, Layout::Bgra, &mut out);
    out
}

/// Like [`to_rgb_vec`], reusing `out`'s allocation (its previous contents are discarded).
pub fn to_rgb_into(frame: &Frame, out: &mut Vec<u8>) {
    into_vec(frame, Layout::Rgb, out)
}

/// Like [`to_rgba_vec`], reusing `out`'s allocation (its previous contents are discarded).
pub fn to_rgba_into(frame: &Frame, out: &mut Vec<u8>) {
    into_vec(frame, Layout::Rgba, out)
}

/// The same image in another pixel format, tightly packed. Returns a cheap clone when the
/// frame already has that format and no row padding.
pub fn to_format(frame: &Frame, format: PixelFormat) -> Frame {
    if frame.format == format && frame.stride == frame.width as usize * 4 {
        return frame.clone();
    }
    let layout = match format {
        PixelFormat::Rgba8 => Layout::Rgba,
        PixelFormat::Bgra8 => Layout::Bgra,
    };
    let len = frame.width as usize * frame.height as usize * 4;
    let data = arc_bytes(len, |dst| convert_view(View::of(frame), layout, dst));
    derive_frame(frame, frame.width, frame.height, format, frame.bounds, data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Rect;
    use proptest::prelude::*;

    fn bytes(n: usize, seed: u32) -> Vec<u8> {
        let mut s = seed.wrapping_mul(2654435761).max(1);
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s >> 8) as u8
            })
            .collect()
    }

    /// Every length from 0 to 80 pixels exercises all SIMD widths and their tails.
    #[test]
    fn dispatch_matches_scalar_for_every_small_length() {
        for n in 0..=80usize {
            let src4 = bytes(n * 4, n as u32 + 1);
            let src3 = bytes(n * 3, n as u32 + 7);

            let (mut a, mut b) = (vec![0u8; n * 4], vec![0u8; n * 4]);
            swap_rb(&src4, &mut a);
            scalar::swap_rb(&src4, &mut b);
            assert_eq!(a, b, "swap_rb n={n}");

            let mut c = src4.clone();
            swap_rb_in_place(&mut c);
            assert_eq!(c, b, "swap_rb_in_place n={n}");

            let (mut a, mut b) = (vec![0u8; n * 3], vec![0u8; n * 3]);
            bgra_to_rgb(&src4, &mut a);
            scalar::bgra_to_rgb(&src4, &mut b);
            assert_eq!(a, b, "bgra_to_rgb n={n}");
            rgba_to_rgb(&src4, &mut a);
            scalar::rgba_to_rgb(&src4, &mut b);
            assert_eq!(a, b, "rgba_to_rgb n={n}");

            let (mut a, mut b) = (vec![0u8; n * 4], vec![0u8; n * 4]);
            rgb_to_rgba(&src3, &mut a);
            scalar::rgb_to_rgba(&src3, &mut b);
            assert_eq!(a, b, "rgb_to_rgba n={n}");
            rgb_to_bgra(&src3, &mut a);
            scalar::rgb_to_bgra(&src3, &mut b);
            assert_eq!(a, b, "rgb_to_bgra n={n}");
        }
    }

    /// The narrower x86 kernels are otherwise shadowed by AVX2 in the dispatcher.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn every_x86_kernel_matches_scalar() {
        for n in 0..=80usize {
            let src4 = bytes(n * 4, n as u32 + 1);
            let src3 = bytes(n * 3, n as u32 + 7);
            for swap in [false, true] {
                let mut want = vec![0u8; n * 3];
                if swap {
                    scalar::bgra_to_rgb(&src4, &mut want)
                } else {
                    scalar::rgba_to_rgb(&src4, &mut want)
                }
                type Kernel = unsafe fn(*const u8, *mut u8, usize, bool) -> usize;
                let kernels: [(&str, bool, Kernel); 2] = [
                    ("ssse3", is_x86_feature_detected!("ssse3"), x86::to_rgb_ssse3),
                    ("avx2", is_x86_feature_detected!("avx2"), x86::to_rgb_avx2),
                ];
                for (name, ok, k) in kernels {
                    if !ok {
                        continue;
                    }
                    // Guard bytes catch over-long stores.
                    let mut got = vec![0xA5u8; n * 3 + 8];
                    let done = unsafe { k(src4.as_ptr(), got.as_mut_ptr(), n, swap) };
                    assert_eq!(&got[..done * 3], &want[..done * 3], "{name} n={n}");
                    assert!(got[n * 3..].iter().all(|&b| b == 0xA5), "{name} overran n={n}");
                }
                if is_x86_feature_detected!("ssse3") {
                    let mut want = vec![0u8; n * 4];
                    if swap {
                        scalar::rgb_to_bgra(&src3, &mut want)
                    } else {
                        scalar::rgb_to_rgba(&src3, &mut want)
                    }
                    let mut got = vec![0u8; n * 4];
                    let done = unsafe { x86::from_rgb_ssse3(src3.as_ptr(), got.as_mut_ptr(), n, swap) };
                    assert_eq!(&got[..done * 4], &want[..done * 4]);
                }
            }
            let mut want = vec![0u8; n * 4];
            scalar::swap_rb(&src4, &mut want);
            if is_x86_feature_detected!("ssse3") {
                let mut got = vec![0u8; n * 4];
                let done = unsafe { x86::swap_rb_ssse3(src4.as_ptr(), got.as_mut_ptr(), n) };
                assert_eq!(&got[..done * 4], &want[..done * 4]);
            }
            if is_x86_feature_detected!("avx2") {
                let mut got = vec![0u8; n * 4];
                let done = unsafe { x86::swap_rb_avx2(src4.as_ptr(), got.as_mut_ptr(), n) };
                assert_eq!(&got[..done * 4], &want[..done * 4]);
            }
        }
    }

    /// What `pshufb` does to one 16-byte lane.
    fn pshufb(v: &[u8], mask: &[i8; 16]) -> [u8; 16] {
        std::array::from_fn(|i| if mask[i] < 0 { 0 } else { v[(mask[i] & 15) as usize] })
    }

    /// The x86 kernels cannot run on every development machine, but their shuffle masks can
    /// be checked anywhere by emulating the instructions.
    #[test]
    fn x86_shuffle_masks_match_scalar_under_emulation() {
        let src4 = bytes(32, 11); // 8 pixels
        let src3 = bytes(16, 12); // 4 pixels + the 4 over-read bytes

        let mut want = [0u8; 16];
        scalar::swap_rb(&src4[..16], &mut want);
        assert_eq!(pshufb(&src4, &masks::SWAP), want);

        for (mask, swap) in [(&masks::TO_RGB_SWAP, true), (&masks::TO_RGB_KEEP, false)] {
            let mut want = [0u8; 24];
            if swap {
                scalar::bgra_to_rgb(&src4, &mut want)
            } else {
                scalar::rgba_to_rgb(&src4, &mut want)
            }
            // SSSE3: one lane, 12 payload bytes then zeros.
            let lane = pshufb(&src4, mask);
            assert_eq!(&lane[..12], &want[..12]);
            assert_eq!(&lane[12..], &[0; 4]);
            // AVX2: both lanes shuffled, then dwords gathered by PACK_LANES.
            let lanes = [pshufb(&src4[..16], mask), pshufb(&src4[16..], mask)].concat();
            let packed: Vec<u8> = masks::PACK_LANES
                .iter()
                .flat_map(|&d| lanes[d as usize * 4..d as usize * 4 + 4].to_vec())
                .collect();
            assert_eq!(&packed[..24], &want[..]);
        }

        for (mask, swap) in [(&masks::FROM_RGB_SWAP, true), (&masks::FROM_RGB_KEEP, false)] {
            let mut want = [0u8; 16];
            if swap {
                scalar::rgb_to_bgra(&src3[..12], &mut want)
            } else {
                scalar::rgb_to_rgba(&src3[..12], &mut want)
            }
            let mut got = pshufb(&src3, mask);
            got.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] |= 0xFF);
            assert_eq!(got, want);
        }
    }

    #[test]
    fn simd_kernels_never_write_past_the_end() {
        for n in 0..=80usize {
            let src4 = bytes(n * 4, 3);
            let mut dst = vec![0xA5u8; n * 3 + 32];
            bgra_to_rgb(&src4, &mut dst[..n * 3]);
            assert!(dst[n * 3..].iter().all(|&b| b == 0xA5));
        }
    }

    fn padded_frame(w: u32, h: u32, pad: usize, format: PixelFormat, seed: u32) -> Frame {
        let stride = w as usize * 4 + pad;
        Frame::new(
            w,
            h,
            stride,
            format,
            Rect::new(0.0, 0.0, w as f64, h as f64),
            bytes(stride * h as usize, seed),
        )
    }

    #[test]
    fn frame_conversions_respect_stride_and_format() {
        for format in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
            let f = padded_frame(37, 11, 20, format, 9);
            let rgba = to_rgba_vec(&f);
            assert_eq!(rgba, f.to_rgba());
            let rgb = to_rgb_vec(&f);
            let bgra = to_bgra_vec(&f);
            for y in 0..11u32 {
                for x in 0..37u32 {
                    let i = (y * 37 + x) as usize;
                    let p = f.rgba(x, y);
                    assert_eq!(&rgb[i * 3..i * 3 + 3], &p[..3]);
                    assert_eq!(&bgra[i * 4..i * 4 + 4], &[p[2], p[1], p[0], p[3]]);
                }
            }
            for target in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
                let g = to_format(&f, target);
                assert_eq!((g.format, g.stride), (target, 37 * 4));
                assert_eq!(g.to_rgba(), rgba);
            }
        }
    }

    #[test]
    fn large_frames_take_the_parallel_path() {
        let f = padded_frame(700, 500, 12, PixelFormat::Bgra8, 5);
        assert_eq!(to_rgba_vec(&f), f.to_rgba());
        let mut reuse = vec![1u8; 10];
        to_rgb_into(&f, &mut reuse);
        let mut want = vec![0u8; 700 * 500 * 3];
        for y in 0..500 {
            scalar::bgra_to_rgb(f.row(y), &mut want[y as usize * 2100..(y as usize + 1) * 2100]);
        }
        assert_eq!(reuse, want);
    }

    #[test]
    fn to_format_is_free_when_nothing_changes() {
        let f = padded_frame(8, 8, 0, PixelFormat::Bgra8, 1);
        let g = to_format(&f, PixelFormat::Bgra8);
        assert!(std::sync::Arc::ptr_eq(&f.data, &g.data));
    }

    proptest! {
        #[test]
        fn swap_is_an_involution_and_rgb_round_trips(data in proptest::collection::vec(any::<u8>(), 0..2000)) {
            let n = data.len() / 4;
            let src = &data[..n * 4];
            let mut once = vec![0u8; n * 4];
            let mut twice = vec![0u8; n * 4];
            swap_rb(src, &mut once);
            swap_rb(&once, &mut twice);
            prop_assert_eq!(src, &twice[..]);

            let mut rgb = vec![0u8; n * 3];
            let mut back = vec![0u8; n * 4];
            bgra_to_rgb(src, &mut rgb);
            rgb_to_bgra(&rgb, &mut back);
            for (a, b) in src.as_chunks::<4>().0.iter().zip(back.as_chunks::<4>().0.iter()) {
                prop_assert_eq!(&a[..3], &b[..3]);
                prop_assert_eq!(b[3], 255);
            }
        }
    }
}
