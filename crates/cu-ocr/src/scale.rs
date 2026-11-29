//! Downscaling frames before recognition. Platform-free.
//!
//! Vision's cost grows with the pixels it is given, and a Retina capture has four times the
//! pixels of the same screen at 1x. [`downscale`] shrinks a frame (or a crop of one) with
//! Accelerate's vImage on macOS — SIMD, a few milliseconds for a full screen — and with a
//! portable area average ([`downscale_box`]) elsewhere. Both keep thin strokes as grey
//! instead of dropping them, which is what matters for rendered text.

use cu_core::{Frame, Rect};

use crate::geometry::PixelRect;

/// Fixed-point weight scale: the weights of one output pixel sum to exactly this per axis.
const ONE: u32 = 1 << 12;

/// The output size for feeding `area` of a frame to Vision at no more than `max_scale` pixels
/// per point, or `None` when the frame is already at or below that density (within 2%).
pub fn scaled_size(frame: &Frame, area: PixelRect, max_scale: f64) -> Option<(u32, u32)> {
    if max_scale.is_nan() || max_scale <= 0.0 || area.is_empty() {
        return None;
    }
    let f = (max_scale / frame.scale_x().max(frame.scale_y())).min(1.0);
    if f > 0.98 {
        return None;
    }
    let w = ((area.width as f64 * f).round() as u32).max(1);
    let h = ((area.height as f64 * f).round() as u32).max(1);
    Some((w, h))
}

/// For each of `dst` output pixels: the first source pixel and the fixed-point weights of the
/// run of source pixels it averages.
struct Taps {
    /// `(first source index, offset into weights, tap count)` per output pixel.
    spans: Vec<(u32, u32, u32)>,
    weights: Vec<u32>,
}

fn taps(src: u32, dst: u32) -> Taps {
    let ratio = src as f64 / dst as f64;
    let mut spans = Vec::with_capacity(dst as usize);
    let mut weights = Vec::with_capacity((dst as f64 * (ratio + 2.0)) as usize);
    for i in 0..dst {
        let (lo, hi) = (i as f64 * ratio, (i + 1) as f64 * ratio);
        let first = (lo.floor() as u32).min(src - 1);
        let last = ((hi.ceil() as u32).max(first + 1)).min(src);
        let offset = weights.len();
        let mut sum = 0u32;
        let mut largest = offset;
        for s in first..last {
            let overlap = (hi.min(s as f64 + 1.0) - lo.max(s as f64)).max(0.0);
            let w = (overlap / ratio * ONE as f64).round() as u32;
            if w > weights.get(largest).copied().unwrap_or(0) {
                largest = weights.len();
            }
            weights.push(w);
            sum += w;
        }
        // Make the weights sum to exactly ONE so flat areas stay exactly flat.
        weights[largest] = weights[largest] + ONE - sum;
        spans.push((first, offset as u32, last - first));
    }
    Taps { spans, weights }
}

/// The frame that results from scaling `area` of `frame` to `out_w` x `out_h`: tightly packed,
/// same pixel format, with `bounds` equal to the part of the global point space `area` covers.
fn scaled_frame(frame: &Frame, area: PixelRect, out_w: u32, out_h: u32, data: Vec<u8>) -> Frame {
    let p0 = frame.pixel_to_point(area.x as f64, area.y as f64);
    let p1 = frame.pixel_to_point((area.x + area.width) as f64, (area.y + area.height) as f64);
    let bounds = Rect::new(p0.x, p0.y, p1.x - p0.x, p1.y - p0.y);
    let mut scaled = Frame::new(out_w, out_h, out_w as usize * 4, frame.format, bounds, data);
    scaled.sequence = frame.sequence;
    scaled.captured_at = frame.captured_at;
    scaled
}

fn check_area(frame: &Frame, area: PixelRect) {
    assert!(
        !area.is_empty() && area.right() <= frame.width && area.bottom() <= frame.height,
        "area {area:?} outside {}x{} frame",
        frame.width,
        frame.height
    );
}

/// Shrink `area` of `frame` to `out_w` x `out_h` pixels with the fastest good filter available:
/// vImage's Lanczos resampler on macOS (an exact 2:1 reduction uses the box average, which is
/// both exact and faster), [`downscale_box`] elsewhere.
///
/// The result is a tightly packed frame in the same pixel format whose `bounds` are the part
/// of the global point space `area` covered, so anything recognised in it maps straight back
/// to global points. Sizes are clamped to `1..=area` (this never enlarges). Panics if `area`
/// is empty or outside the frame.
pub fn downscale(frame: &Frame, area: PixelRect, out_w: u32, out_h: u32) -> Frame {
    check_area(frame, area);
    let (out_w, out_h) = (out_w.clamp(1, area.width), out_h.clamp(1, area.height));
    #[cfg(target_os = "macos")]
    if !(area.width == out_w * 2 && area.height == out_h * 2) {
        if let Some(data) = crate::vision::vimage_scale(frame, area, out_w, out_h) {
            return scaled_frame(frame, area, out_w, out_h, data);
        }
    }
    downscale_box(frame, area, out_w, out_h)
}

/// Area-average `area` of `frame` down to `out_w` x `out_h` pixels: every source pixel
/// contributes to the output in proportion to its overlap. Portable and exact for flat
/// areas; see [`downscale`] for the result's geometry.
pub fn downscale_box(frame: &Frame, area: PixelRect, out_w: u32, out_h: u32) -> Frame {
    check_area(frame, area);
    let (out_w, out_h) = (out_w.clamp(1, area.width), out_h.clamp(1, area.height));
    let mut out = vec![0u8; out_w as usize * out_h as usize * 4];
    let x0 = area.x as usize * 4;
    let src_row = |y: u32| &frame.row(area.y + y)[x0..x0 + area.width as usize * 4];

    if area.width == out_w * 2 && area.height == out_h * 2 {
        // Exact 2:1 (Retina to 1x): a rounded 2x2 box average.
        for (y, dst) in out.chunks_exact_mut(out_w as usize * 4).enumerate() {
            let (a, b) = (src_row(y as u32 * 2), src_row(y as u32 * 2 + 1));
            for ((d, a), b) in
                dst.as_chunks_mut::<4>().0.iter_mut().zip(a.as_chunks::<8>().0).zip(b.as_chunks::<8>().0)
            {
                for c in 0..4 {
                    d[c] = ((a[c] as u32 + a[c + 4] as u32 + b[c] as u32 + b[c + 4] as u32 + 2) >> 2) as u8;
                }
            }
        }
    } else {
        let (tx, ty) = (taps(area.width, out_w), taps(area.height, out_h));
        let mut hrow = vec![0u32; out_w as usize * 4];
        let mut acc = vec![0u32; out_w as usize * 4];
        for (y, dst) in out.chunks_exact_mut(out_w as usize * 4).enumerate() {
            let (first, offset, n) = ty.spans[y];
            acc.fill(0);
            for k in 0..n {
                let wy = ty.weights[(offset + k) as usize];
                if wy == 0 {
                    continue;
                }
                let src = src_row(first + k);
                // Horizontal pass for this source row, then fold it into the vertical sum.
                for (h, &(sx, off, taps)) in hrow.as_chunks_mut::<4>().0.iter_mut().zip(&tx.spans) {
                    let mut s = [0u32; 4];
                    let px = &src[sx as usize * 4..(sx + taps) as usize * 4];
                    let ws = &tx.weights[off as usize..(off + taps) as usize];
                    for (p, &w) in px.as_chunks::<4>().0.iter().zip(ws) {
                        s[0] += p[0] as u32 * w;
                        s[1] += p[1] as u32 * w;
                        s[2] += p[2] as u32 * w;
                        s[3] += p[3] as u32 * w;
                    }
                    h.copy_from_slice(&s);
                }
                for (a, &h) in acc.iter_mut().zip(&hrow) {
                    *a += h * wy;
                }
            }
            // acc holds value * ONE * ONE (at most 255 << 24, which fits with the rounding bias).
            for (d, &a) in dst.iter_mut().zip(&acc) {
                *d = ((a + (1 << 23)) >> 24) as u8;
            }
        }
    }
    scaled_frame(frame, area, out_w, out_h, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::PixelFormat;

    fn frame(w: u32, h: u32, scale: f64, f: impl Fn(u32, u32) -> u8) -> Frame {
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let v = f(x, y);
                data.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let bounds = Rect::new(100.0, 50.0, w as f64 / scale, h as f64 / scale);
        Frame::new(w, h, w as usize * 4, PixelFormat::Bgra8, bounds, data)
    }

    #[test]
    fn taps_cover_source_and_sum_to_one() {
        for (src, dst) in [(10, 4), (2560, 1920), (7, 7), (9, 1), (1600, 533)] {
            let t = taps(src, dst);
            assert_eq!(t.spans.len(), dst as usize);
            assert_eq!(t.spans[0].0, 0);
            let (first, _, n) = *t.spans.last().unwrap();
            assert_eq!(first + n, src);
            for &(_, off, n) in &t.spans {
                let sum: u32 = t.weights[off as usize..(off + n) as usize].iter().sum();
                assert_eq!(sum, ONE, "{src}->{dst}");
            }
        }
    }

    #[test]
    fn two_to_one_averages_and_keeps_points() {
        // Vertical stripes one pixel wide: 2:1 turns them into flat mid grey.
        let f = frame(8, 4, 2.0, |x, _| if x % 2 == 0 { 0 } else { 255 });
        let s = downscale(&f, PixelRect::new(0, 0, 8, 4), 4, 2);
        assert_eq!((s.width, s.height, s.stride), (4, 2, 16));
        assert_eq!(s.bounds, f.bounds);
        assert!(s.data.as_chunks::<4>().0.iter().all(|p| *p == [128, 128, 128, 255]));
        assert_eq!(s.scale_x(), 1.0);
    }

    #[test]
    fn general_ratio_preserves_flat_areas_and_mean() {
        let flat = frame(30, 20, 2.0, |_, _| 200);
        let s = downscale_box(&flat, PixelRect::new(0, 0, 30, 20), 22, 15);
        assert!(s.data.as_chunks::<4>().0.iter().all(|p| *p == [200, 200, 200, 255]));
        // A gradient keeps its mean brightness (area averaging conserves energy).
        let grad = frame(300, 20, 2.0, |x, _| (x * 255 / 299) as u8);
        let s = downscale_box(&grad, PixelRect::new(0, 0, 300, 20), 225, 15);
        let mean = |f: &Frame| {
            f.data.as_chunks::<4>().0.iter().map(|p| p[0] as f64).sum::<f64>() / (f.width * f.height) as f64
        };
        assert!((mean(&grad) - mean(&s)).abs() < 0.6, "{} vs {}", mean(&grad), mean(&s));
        // Monotone left to right, like the source.
        let row: Vec<u8> = s.row(0).as_chunks::<4>().0.iter().map(|p| p[0]).collect();
        assert!(row.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn crop_maps_to_its_own_points() {
        let f = frame(40, 40, 2.0, |x, y| if x >= 20 && y >= 20 { 255 } else { 0 });
        // The bottom-right quadrant only, with row padding in the source.
        let mut padded = Vec::new();
        for y in 0..40 {
            padded.extend_from_slice(f.row(y));
            padded.extend_from_slice(&[7u8; 12]);
        }
        let p = Frame::new(40, 40, 40 * 4 + 12, PixelFormat::Bgra8, f.bounds, padded);
        let s = downscale_box(&p, PixelRect::new(20, 20, 20, 20), 15, 15);
        assert_eq!(s.bounds, Rect::new(110.0, 60.0, 10.0, 10.0));
        assert!(s.data.as_chunks::<4>().0.iter().all(|px| *px == [255, 255, 255, 255]));
    }

    #[test]
    fn best_available_filter_agrees_with_the_box_average() {
        // A soft-edged blob, cropped out of a padded frame, scaled by a non-integer ratio:
        // whatever filter `downscale` picks must land within a few levels of the area average
        // and keep the same geometry.
        let f = frame(400, 300, 2.0, |x, y| {
            let d = ((x as f64 - 200.0).powi(2) + (y as f64 - 150.0).powi(2)).sqrt();
            (255.0 * (1.0 - (d / 140.0).min(1.0))) as u8
        });
        let mut padded = Vec::new();
        for y in 0..300 {
            padded.extend_from_slice(f.row(y));
            padded.extend_from_slice(&[9u8; 20]);
        }
        let p = Frame::new(400, 300, 400 * 4 + 20, PixelFormat::Bgra8, f.bounds, padded);
        let area = PixelRect::new(40, 30, 320, 240);
        let (a, b) = (downscale(&p, area, 240, 180), downscale_box(&p, area, 240, 180));
        assert_eq!((a.width, a.height, a.stride, a.bounds), (b.width, b.height, b.stride, b.bounds));
        let worst = a.data.iter().zip(b.data.iter()).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
        assert!(worst <= 6, "filters disagree by {worst} levels");
        // Flat input stays flat under either filter.
        let flat = frame(300, 200, 2.0, |_, _| 77);
        let s = downscale(&flat, PixelRect::new(0, 0, 300, 200), 225, 150);
        assert!(
            s.data.as_chunks::<4>().0.iter().all(|px| px[0].abs_diff(77) <= 1 && px[3] >= 254),
            "{:?}",
            &s.data[..8]
        );
    }

    #[test]
    fn scaled_size_only_shrinks() {
        let f = frame(200, 100, 2.0, |_, _| 0);
        let all = PixelRect::new(0, 0, 200, 100);
        assert_eq!(scaled_size(&f, all, 1.0), Some((100, 50)));
        assert_eq!(scaled_size(&f, all, 1.5), Some((150, 75)));
        assert_eq!(scaled_size(&f, all, 2.0), None);
        assert_eq!(scaled_size(&f, all, 3.0), None);
        assert_eq!(scaled_size(&f, all, 0.0), None);
        assert_eq!(scaled_size(&f, PixelRect::new(0, 0, 1, 1), 0.1), Some((1, 1)));
    }

    #[test]
    #[should_panic(expected = "outside")]
    fn wrapping_area_is_rejected() {
        // `x + width` wraps to 1 in release arithmetic; it must still count as outside.
        let f = frame(4, 4, 1.0, |_, _| 0);
        downscale_box(&f, PixelRect::new(u32::MAX, 0, 2, 2), 1, 1);
    }
}
