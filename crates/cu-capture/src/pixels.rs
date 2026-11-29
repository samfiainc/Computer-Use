//! Pure pixel-buffer operations: stride-aware copies, channel swaps, crops and downscaling.

use std::sync::Arc;

use cu_core::{Frame, PixelFormat, Rect};

use crate::layout::PixelRect;

const BPP: usize = 4;

/// Bytes a buffer needs to hold `height` rows of `width` pixels at `stride` bytes per row. The
/// final row does not need its padding.
pub fn required_len(stride: usize, width: u32, height: u32) -> usize {
    match height as usize {
        0 => 0,
        rows => stride * (rows - 1) + width as usize * BPP,
    }
}

/// Copy `height` rows of `width` 4-byte pixels between buffers with independent strides,
/// optionally swapping the first and third channel (BGRA ↔ RGBA).
///
/// When the strides match and no swap is needed this is a single `memcpy`, padding included.
///
/// # Panics
/// If either stride is smaller than a row or either buffer is shorter than [`required_len`].
pub fn copy_rows(
    src: &[u8],
    src_stride: usize,
    dst: &mut [u8],
    dst_stride: usize,
    width: u32,
    height: u32,
    swap_red_blue: bool,
) {
    let row = width as usize * BPP;
    assert!(src_stride >= row && dst_stride >= row, "stride smaller than a row");
    let (src_len, dst_len) =
        (required_len(src_stride, width, height), required_len(dst_stride, width, height));
    assert!(src.len() >= src_len && dst.len() >= dst_len, "pixel buffer too short");
    if row == 0 || height == 0 {
        return;
    }
    if !swap_red_blue && src_stride == dst_stride {
        dst[..dst_len].copy_from_slice(&src[..src_len]);
        return;
    }
    for (src_row, dst_row) in src.chunks(src_stride).zip(dst.chunks_mut(dst_stride)).take(height as usize) {
        if swap_red_blue {
            swap_red_blue_row(&src_row[..row], &mut dst_row[..row]);
        } else {
            dst_row[..row].copy_from_slice(&src_row[..row]);
        }
    }
}

/// Copy one row of 4-byte pixels, exchanging channels 0 and 2.
#[inline]
fn swap_red_blue_row(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src.as_chunks::<BPP>().0.iter().zip(dst.as_chunks_mut::<BPP>().0.iter_mut()) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
}

/// Exchange channels 0 and 2 of every pixel in place (BGRA ↔ RGBA), skipping row padding.
pub fn swap_red_blue_in_place(data: &mut [u8], stride: usize, width: u32, height: u32) {
    let row = width as usize * BPP;
    if row == 0 {
        return;
    }
    for line in data.chunks_mut(stride).take(height as usize) {
        for px in line[..row].as_chunks_mut::<BPP>().0 {
            px.swap(0, 2);
        }
    }
}

/// A zero-filled shared buffer, written in a single pass.
pub fn zeroed(len: usize) -> Arc<[u8]> {
    std::iter::repeat_n(0u8, len).collect()
}

/// Copy a sub-rectangle of `frame` into a new tightly packed frame covering `bounds`.
///
/// The new frame keeps the source's format, timestamp and sequence.
///
/// # Panics
/// If `rect` does not lie inside the frame.
pub fn crop(frame: &Frame, rect: PixelRect, bounds: Rect) -> Frame {
    assert!(
        rect.x + rect.width <= frame.width && rect.y + rect.height <= frame.height,
        "crop rectangle outside the frame"
    );
    let stride = rect.width as usize * BPP;
    let mut data = zeroed(stride * rect.height as usize);
    let out = Arc::get_mut(&mut data).expect("fresh buffer is unique");
    let x = rect.x as usize * BPP;
    for (row, dst) in out.chunks_exact_mut(stride.max(1)).enumerate().take(rect.height as usize) {
        let start = (rect.y as usize + row) * frame.stride + x;
        dst.copy_from_slice(&frame.data[start..start + stride]);
    }
    Frame {
        width: rect.width,
        height: rect.height,
        stride,
        format: frame.format,
        bounds,
        data,
        captured_at: frame.captured_at,
        sequence: frame.sequence,
    }
}

/// Shrink `frame` to `width` × `height` with a box filter (each output pixel is the mean of the
/// source pixels it covers). Returns a clone when the size already matches.
///
/// Intended for downscaling; asking for a larger size repeats pixels.
pub fn downscale(frame: &Frame, width: u32, height: u32) -> Frame {
    if (width, height) == (frame.width, frame.height) || frame.width == 0 || frame.height == 0 {
        return frame.clone();
    }
    let (width, height) = (width.max(1), height.max(1));
    if width >= frame.width && height >= frame.height {
        return enlarge(frame, width, height);
    }
    let stride = width as usize * BPP;
    let mut data = zeroed(stride * height as usize);
    let out = Arc::get_mut(&mut data).expect("fresh buffer is unique");

    // Source column span for every output column, computed once.
    let span = |i: u32, dst: u32, src: u32| -> (usize, usize) {
        let lo = (u64::from(i) * u64::from(src) / u64::from(dst)) as usize;
        let hi = (u64::from(i + 1) * u64::from(src)).div_ceil(u64::from(dst)) as usize;
        (lo.min(src as usize - 1), hi.clamp(lo + 1, src as usize))
    };
    let columns: Vec<(usize, usize)> = (0..width).map(|x| span(x, width, frame.width)).collect();
    // Two passes per output row: add the covered source rows into `sums` (a plain widening add
    // the compiler vectorises), then reduce each output pixel's column span.
    let row_bytes = frame.width as usize * BPP;
    let mut sums = vec![0u32; row_bytes];

    for (y, dst_row) in out.chunks_exact_mut(stride).enumerate() {
        let (y0, y1) = span(y as u32, height, frame.height);
        sums.fill(0);
        for src_y in y0..y1 {
            let line = &frame.data[src_y * frame.stride..][..row_bytes];
            for (sum, &byte) in sums.iter_mut().zip(line) {
                *sum += u32::from(byte);
            }
        }
        for (dst, &(x0, x1)) in dst_row.as_chunks_mut::<BPP>().0.iter_mut().zip(&columns) {
            let mut total = [0u32; BPP];
            for px in sums[x0 * BPP..x1 * BPP].as_chunks::<BPP>().0 {
                for c in 0..BPP {
                    total[c] += px[c];
                }
            }
            let count = ((x1 - x0) * (y1 - y0)) as u32;
            for c in 0..BPP {
                dst[c] = ((total[c] + count / 2) / count) as u8;
            }
        }
    }
    Frame {
        width,
        height,
        stride,
        format: frame.format,
        bounds: frame.bounds,
        data,
        captured_at: frame.captured_at,
        sequence: frame.sequence,
    }
}

/// Enlarge `frame` to `width` × `height` by repeating pixels (nearest neighbour). Each source
/// row is expanded once and then copied to the further output rows it covers.
fn enlarge(frame: &Frame, width: u32, height: u32) -> Frame {
    let stride = width as usize * BPP;
    let mut data = zeroed(stride * height as usize);
    let out = Arc::get_mut(&mut data).expect("fresh buffer is unique");
    let source = |i: u32, dst: u32, src: u32| (u64::from(i) * u64::from(src) / u64::from(dst)) as usize;
    let columns: Vec<usize> = (0..width).map(|x| source(x, width, frame.width) * BPP).collect();
    let mut expanded: Option<(usize, usize)> = None; // (source row, output row holding it)
    for y in 0..height as usize {
        let src_y = source(y as u32, height, frame.height);
        match expanded {
            Some((row, at)) if row == src_y => out.copy_within(at * stride..(at + 1) * stride, y * stride),
            _ => {
                let line = &frame.data[src_y * frame.stride..][..frame.width as usize * BPP];
                let dst_row = &mut out[y * stride..(y + 1) * stride];
                for (dst, &x) in dst_row.as_chunks_mut::<BPP>().0.iter_mut().zip(&columns) {
                    dst.copy_from_slice(&line[x..x + BPP]);
                }
                expanded = Some((src_y, y));
            }
        }
    }
    Frame {
        width,
        height,
        stride,
        format: frame.format,
        bounds: frame.bounds,
        data,
        captured_at: frame.captured_at,
        sequence: frame.sequence,
    }
}

/// Assemble frames of adjacent areas (parts of a region on different displays) into one frame
/// at `scale` pixels per point.
///
/// The result covers the bounding box of the parts' `bounds`; each part is resampled to `scale`
/// (box filter when shrinking, pixel repetition when enlarging) and placed by its bounds, later
/// parts over earlier ones. Pixels no part covers are transparent black. The result takes the
/// first part's format, the oldest timestamp and `sequence`.
///
/// # Panics
/// If `parts` is empty.
pub fn composite(parts: &[Frame], scale: f64, sequence: u64) -> Frame {
    let first = parts.first().expect("composite needs at least one part");
    let bounds = parts.iter().skip(1).fold(first.bounds, |all, part| all.union(&part.bounds));
    let px = |points: f64| (points * scale).round().max(1.0) as u32;
    let (width, height) = (px(bounds.width), px(bounds.height));
    let stride = width as usize * BPP;
    let mut data = zeroed(stride * height as usize);
    let out = Arc::get_mut(&mut data).expect("fresh buffer is unique");
    for part in parts {
        let at = crate::layout::canvas_rect((bounds.x, bounds.y), scale, (width, height), part.bounds);
        let part = convert(downscale(part, at.width, at.height), first.format);
        let row = at.width as usize * BPP;
        for y in 0..at.height as usize {
            let dst = (at.y as usize + y) * stride + at.x as usize * BPP;
            out[dst..dst + row].copy_from_slice(&part.data[y * part.stride..][..row]);
        }
    }
    Frame {
        width,
        height,
        stride,
        format: first.format,
        bounds,
        data,
        captured_at: parts.iter().map(|part| part.captured_at).min().unwrap_or(first.captured_at),
        sequence,
    }
}

/// Convert a frame to `format`, copying only when a channel swap is needed.
pub fn convert(frame: Frame, format: PixelFormat) -> Frame {
    if frame.format == format {
        return frame;
    }
    let mut data: Arc<[u8]> = Arc::from(&frame.data[..]);
    let out = Arc::get_mut(&mut data).expect("fresh buffer is unique");
    swap_red_blue_in_place(out, frame.stride, frame.width, frame.height);
    Frame { format, data, ..frame }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A padded BGRA frame whose pixel (x, y) is `[x, y, x + y, 255]` and whose padding is 0xEE.
    fn gradient(width: u32, height: u32, padding: usize) -> Frame {
        let stride = width as usize * 4 + padding;
        let mut data = vec![0xEEu8; stride * height as usize];
        for y in 0..height {
            for x in 0..width {
                let i = y as usize * stride + x as usize * 4;
                data[i..i + 4].copy_from_slice(&[x as u8, y as u8, (x + y) as u8, 255]);
            }
        }
        let bounds = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
        Frame::new(width, height, stride, PixelFormat::Bgra8, bounds, data)
    }

    #[test]
    fn required_len_omits_trailing_padding() {
        assert_eq!(required_len(16, 3, 2), 16 + 12);
        assert_eq!(required_len(16, 3, 1), 12);
        assert_eq!(required_len(16, 3, 0), 0);
    }

    #[test]
    fn copy_rows_same_stride_is_verbatim() {
        let src = gradient(3, 4, 4);
        let mut dst = vec![0u8; src.data.len()];
        copy_rows(&src.data, src.stride, &mut dst, src.stride, 3, 4, false);
        let n = required_len(src.stride, 3, 4);
        assert_eq!(&dst[..n], &src.data[..n]);
    }

    #[test]
    fn copy_rows_strips_and_adds_padding() {
        let src = gradient(3, 4, 20);
        let mut tight = vec![0u8; 3 * 4 * 4];
        copy_rows(&src.data, src.stride, &mut tight, 12, 3, 4, false);
        for y in 0..4u32 {
            assert_eq!(&tight[y as usize * 12..][..12], src.row(y));
        }
        assert!(!tight.contains(&0xEE), "padding leaked into packed rows");

        let mut padded = vec![0x11u8; 40 * 4];
        copy_rows(&tight, 12, &mut padded, 40, 3, 4, false);
        for y in 0..4u32 {
            assert_eq!(&padded[y as usize * 40..][..12], src.row(y));
            assert!(padded[y as usize * 40 + 12..][..28].iter().all(|&b| b == 0x11));
        }
    }

    #[test]
    fn copy_rows_accepts_a_source_without_trailing_padding() {
        // Exactly `required_len` bytes: the last row has no padding, as with some IOSurfaces.
        let src = gradient(2, 2, 8);
        let short = &src.data[..required_len(src.stride, 2, 2)];
        let mut dst = vec![0u8; 16];
        copy_rows(short, src.stride, &mut dst, 8, 2, 2, false);
        assert_eq!(&dst[8..16], src.row(1));
        let mut same = vec![0u8; short.len()];
        copy_rows(short, src.stride, &mut same, src.stride, 2, 2, false);
        assert_eq!(same, short);
    }

    #[test]
    fn copy_rows_swaps_channels() {
        let src = gradient(3, 2, 4);
        let mut dst = vec![0u8; 3 * 2 * 4];
        copy_rows(&src.data, src.stride, &mut dst, 12, 3, 2, true);
        assert_eq!(&dst[4..8], &[1, 0, 1, 255]); // BGRA [1,0,1,255] → RGBA
        assert_eq!(&dst[12 + 8..12 + 12], &[3, 1, 2, 255]); // (2,1): BGRA [2,1,3,255]
    }

    #[test]
    #[should_panic(expected = "pixel buffer too short")]
    fn copy_rows_rejects_short_buffers() {
        let mut dst = vec![0u8; 15];
        copy_rows(&[0u8; 16], 8, &mut dst, 8, 2, 2, false);
    }

    #[test]
    fn copy_rows_handles_empty_images() {
        copy_rows(&[], 0, &mut [], 0, 0, 0, false);
        copy_rows(&[], 8, &mut [], 8, 2, 0, true);
    }

    #[test]
    fn swap_in_place_skips_padding() {
        let src = gradient(2, 2, 4);
        let mut data = src.data.to_vec();
        swap_red_blue_in_place(&mut data, src.stride, 2, 2);
        assert_eq!(&data[4..8], &[1, 0, 1, 255]);
        assert_eq!(&data[8..12], &[0xEE; 4]);
        assert_eq!(&data[12 + 4..12 + 8], &[2, 1, 1, 255]);
    }

    #[test]
    fn crop_reads_through_the_stride() {
        let src = gradient(8, 6, 12);
        let rect = PixelRect { x: 2, y: 1, width: 3, height: 4 };
        let out = crop(&src, rect, Rect::new(2.0, 1.0, 3.0, 4.0));
        assert_eq!((out.width, out.height, out.stride), (3, 4, 12));
        assert_eq!(out.data.len(), 48);
        for y in 0..4 {
            for x in 0..3 {
                assert_eq!(out.rgba(x, y), src.rgba(x + 2, y + 1));
            }
        }
        assert_eq!(out.sequence, src.sequence);
        assert_eq!(out.pixel_to_point(0.0, 0.0), cu_core::Point::new(2.0, 1.0));
    }

    #[test]
    #[should_panic(expected = "outside the frame")]
    fn crop_rejects_out_of_range() {
        let src = gradient(4, 4, 0);
        crop(&src, PixelRect { x: 2, y: 0, width: 3, height: 1 }, Rect::default());
    }

    #[test]
    fn downscale_averages_blocks() {
        // 4x2 → 2x1: each output pixel is the mean of a 2x2 block.
        let mut data = vec![0u8; 4 * 2 * 4];
        for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let v = if i % 4 < 2 { 10 } else { 201 };
            px.copy_from_slice(&[v, v / 2, 0, 255]);
        }
        data[0] = 14; // one outlier in the first block: (14 + 10*3) / 4 = 11
        let src = Frame::new(4, 2, 16, PixelFormat::Bgra8, Rect::new(5.0, 5.0, 4.0, 2.0), data);
        let out = downscale(&src, 2, 1);
        assert_eq!((out.width, out.height, out.stride), (2, 1, 8));
        assert_eq!(&out.data[..], &[11, 5, 0, 255, 201, 100, 0, 255]);
        assert_eq!(out.bounds, src.bounds, "downscaling keeps the covered region");
        assert_eq!(out.scale_x(), 0.5);
    }

    #[test]
    fn downscale_non_integer_ratio_covers_every_source_pixel() {
        let src = gradient(7, 5, 4);
        let out = downscale(&src, 3, 2);
        assert_eq!((out.width, out.height), (3, 2));
        // Alpha is uniform, so it must survive any averaging exactly.
        assert!(out.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        // The gradient is monotonic in x, so the output must be too.
        assert!(out.rgba(0, 0)[2] < out.rgba(1, 0)[2] && out.rgba(1, 0)[2] < out.rgba(2, 0)[2]);
    }

    #[test]
    fn enlarging_repeats_pixels() {
        let src = gradient(3, 2, 4);
        let out = downscale(&src, 6, 4);
        assert_eq!((out.width, out.height, out.stride), (6, 4, 24));
        for y in 0..4 {
            for x in 0..6 {
                assert_eq!(out.rgba(x, y), src.rgba(x / 2, y / 2), "({x}, {y})");
            }
        }
        // Non-integer factors pick the nearest source pixel to the left / above.
        let out = downscale(&src, 5, 3);
        let columns: Vec<u8> = (0..5).map(|x| out.rgba(x, 0)[2]).collect();
        assert_eq!(columns, [0, 0, 1, 1, 2]);
        assert_eq!((out.rgba(0, 1)[1], out.rgba(0, 2)[1]), (0, 1));
        // Growing in one dimension while shrinking in the other still averages.
        let mixed = downscale(&gradient(4, 2, 0), 2, 4);
        assert_eq!((mixed.width, mixed.height), (2, 4));
        assert_eq!(mixed.rgba(0, 0)[2], 1, "mean of x = 0 and 1, rounded up");
    }

    #[test]
    fn downscale_same_size_shares_the_buffer() {
        let src = gradient(4, 4, 0);
        let out = downscale(&src, 4, 4);
        assert!(Arc::ptr_eq(&src.data, &out.data));
    }

    #[test]
    fn composite_places_parts_by_their_bounds_at_a_common_scale() {
        let solid = |w: u32, h: u32, value: u8, bounds: Rect| {
            let mut frame = Frame::new(
                w,
                h,
                w as usize * 4,
                PixelFormat::Bgra8,
                bounds,
                vec![value; (w * h * 4) as usize],
            );
            frame.sequence = u64::from(value);
            frame
        };
        // Left part: 3x2 pt at 1 px/pt. Right part: 1x2 pt at 2 px/pt, starting 1 pt lower.
        let left = solid(3, 2, 10, Rect::new(-3.0, 0.0, 3.0, 2.0));
        let right = solid(2, 4, 20, Rect::new(0.0, 1.0, 1.0, 2.0));
        let out = composite(&[left.clone(), right], 2.0, 77);
        assert_eq!(out.bounds, Rect::new(-3.0, 0.0, 4.0, 3.0));
        assert_eq!((out.width, out.height, out.stride, out.sequence), (8, 6, 32, 77));
        assert_eq!(out.rgba(0, 0), [10; 4]);
        assert_eq!(out.rgba(5, 3), [10; 4], "the 1x part is enlarged to the common scale");
        assert_eq!(out.rgba(6, 2), [20; 4]);
        assert_eq!(out.rgba(7, 5), [20; 4]);
        assert_eq!(out.rgba(6, 0), [0; 4], "nothing covers the top-right corner");
        assert_eq!(out.rgba(0, 5), [0; 4], "nor the bottom-left one");
        assert_eq!(out.pixel_to_point(6.0, 2.0), cu_core::Point::new(0.0, 1.0));

        // A single part at its own scale comes back pixel for pixel.
        let alone = composite(std::slice::from_ref(&left), 1.0, 5);
        assert_eq!((alone.width, alone.height, alone.bounds), (3, 2, left.bounds));
        assert_eq!(&alone.data[..], &left.data[..]);
        // Mixed formats are converted to the first part's.
        let rgba = Frame {
            format: PixelFormat::Rgba8,
            bounds: Rect::new(0.0, 0.0, 1.0, 1.0),
            ..solid(1, 1, 0, Rect::default())
        };
        let mut bgra = solid(1, 1, 0, Rect::new(1.0, 0.0, 1.0, 1.0));
        bgra.data = Arc::from([1u8, 2, 3, 4]);
        let mixed = composite(&[rgba, bgra], 1.0, 1);
        assert_eq!((mixed.format, &mixed.data[4..]), (PixelFormat::Rgba8, &[3u8, 2, 1, 4][..]));
    }

    #[test]
    fn convert_swaps_only_when_needed() {
        let src = gradient(2, 2, 4);
        let same = convert(src.clone(), PixelFormat::Bgra8);
        assert!(Arc::ptr_eq(&src.data, &same.data));
        let rgba = convert(src.clone(), PixelFormat::Rgba8);
        assert_eq!(rgba.format, PixelFormat::Rgba8);
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(rgba.rgba(x, y), src.rgba(x, y));
            }
        }
    }
}
