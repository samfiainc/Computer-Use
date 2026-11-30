//! Coordinate conversion between Vision's normalized space, frame pixels and global points.
//!
//! Vision reports boxes normalized to the image it was given (`0.0..=1.0` on both axes) with
//! the origin at the **bottom-left**. Frames are top-left/y-down pixels, and frames map to
//! global points through `Frame::bounds` (scale = pixels / points, 2.0 on Retina).

use cu_core::Rect;

/// A rectangle of frame pixels: top-left origin, y down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self { x, y, width, height }
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// `y + height`, saturating at `u32::MAX` (so a rectangle that would wrap still counts as
    /// reaching past any frame instead of wrapping back inside it).
    pub fn bottom(&self) -> u32 {
        self.y.saturating_add(self.height)
    }

    /// `x + width`, saturating at `u32::MAX`; see [`bottom`](Self::bottom).
    pub fn right(&self) -> u32 {
        self.x.saturating_add(self.width)
    }

    /// The part of this rectangle inside `outer` (empty, at `outer`'s origin, if none).
    pub fn clamped_to(&self, outer: PixelRect) -> PixelRect {
        let x0 = self.x.clamp(outer.x, outer.right());
        let y0 = self.y.clamp(outer.y, outer.bottom());
        let x1 = self.right().clamp(x0, outer.right());
        let y1 = self.bottom().clamp(y0, outer.bottom());
        PixelRect::new(x0, y0, x1 - x0, y1 - y0)
    }
}

/// Where `crop`'s pixels live in a frame buffer of `data_len` bytes holding `frame_w` x
/// `frame_h` pixels of `bpp` bytes each, `stride` bytes per row: the byte offset of the crop's
/// first pixel and the length of the range its rows span (`height - 1` full strides plus one
/// `width * bpp` row). `None` if the crop is empty or outside the frame, the stride is shorter
/// than a frame row, the buffer is too short, or any of this arithmetic overflows.
///
/// This is the bounds check every raw pointer handed to CoreGraphics or vImage relies on, so
/// it is fully checked: `Frame`'s fields are public and need not be consistent.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn crop_span(
    frame_w: u32,
    frame_h: u32,
    stride: usize,
    bpp: usize,
    data_len: usize,
    crop: PixelRect,
) -> Option<(usize, usize)> {
    if crop.is_empty()
        || crop.x.checked_add(crop.width)? > frame_w
        || crop.y.checked_add(crop.height)? > frame_h
    {
        return None;
    }
    if stride < (frame_w as usize).checked_mul(bpp)? {
        return None;
    }
    let offset = (crop.y as usize).checked_mul(stride)?.checked_add((crop.x as usize).checked_mul(bpp)?)?;
    let len = ((crop.height - 1) as usize)
        .checked_mul(stride)?
        .checked_add((crop.width as usize).checked_mul(bpp)?)?;
    (offset.checked_add(len)? <= data_len).then_some((offset, len))
}

/// Maps rectangles reported by Vision for one crop of a frame into global points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mapper {
    bounds: Rect,
    scale_x: f64,
    scale_y: f64,
    crop: PixelRect,
}

impl Mapper {
    /// `frame_bounds` and `frame_w`/`frame_h` describe the whole frame; `crop` is the part of
    /// it Vision saw.
    pub fn new(frame_bounds: Rect, frame_w: u32, frame_h: u32, crop: PixelRect) -> Self {
        let scale = |px: u32, pt: f64| if pt > 0.0 { px as f64 / pt } else { 1.0 };
        Self {
            bounds: frame_bounds,
            scale_x: scale(frame_w, frame_bounds.width),
            scale_y: scale(frame_h, frame_bounds.height),
            crop,
        }
    }

    pub fn crop(&self) -> PixelRect {
        self.crop
    }

    /// Normalized, bottom-left-origin rect within the crop → frame pixels (top-left origin).
    #[inline]
    pub fn normalized_to_pixels(&self, nx: f64, ny: f64, nw: f64, nh: f64) -> (f64, f64, f64, f64) {
        let (cw, ch) = (self.crop.width as f64, self.crop.height as f64);
        let px = self.crop.x as f64 + nx * cw;
        // Flip: Vision's y is the rect's *bottom* edge measured up from the image bottom.
        let py = self.crop.y as f64 + (1.0 - ny - nh) * ch;
        (px, py, nw * cw, nh * ch)
    }

    /// Normalized, bottom-left-origin rect within the crop → global points.
    #[inline]
    pub fn normalized_to_points(&self, nx: f64, ny: f64, nw: f64, nh: f64) -> Rect {
        let (px, py, pw, ph) = self.normalized_to_pixels(nx, ny, nw, nh);
        Rect::new(
            self.bounds.x + px / self.scale_x,
            self.bounds.y + py / self.scale_y,
            pw / self.scale_x,
            ph / self.scale_y,
        )
    }

    /// A normalized, bottom-left-origin point within the crop → global points.
    #[inline]
    pub fn normalized_point_to_points(&self, nx: f64, ny: f64) -> cu_core::Point {
        let px = self.crop.x as f64 + nx * self.crop.width as f64;
        let py = self.crop.y as f64 + (1.0 - ny) * self.crop.height as f64;
        cu_core::Point::new(self.bounds.x + px / self.scale_x, self.bounds.y + py / self.scale_y)
    }

    /// A rect in pixels of the crop (top-left origin, relative to the crop's own top-left, as
    /// engines that take a cropped bitmap report them) → global points.
    #[inline]
    pub fn crop_pixels_to_points(&self, x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect::new(
            self.bounds.x + (self.crop.x as f64 + x) / self.scale_x,
            self.bounds.y + (self.crop.y as f64 + y) / self.scale_y,
            w / self.scale_x,
            h / self.scale_y,
        )
    }

    /// A text height in points → Vision's `minimumTextHeight`, a fraction of the crop height
    /// in `0.0..=1.0` (0, Vision's "no minimum", for a NaN height or an empty crop).
    pub fn min_text_height_fraction(&self, points: f64) -> f32 {
        let f = (points * self.scale_y) / self.crop.height as f64;
        if self.crop.height == 0 || f.is_nan() {
            return 0.0;
        }
        f.clamp(0.0, 1.0) as f32
    }
}

/// The frame pixels covering `region` (global points), rounded outward and clamped to the
/// frame. `None` if the region misses the frame entirely.
pub fn region_to_pixels(frame_bounds: Rect, frame_w: u32, frame_h: u32, region: Rect) -> Option<PixelRect> {
    let r = region.intersection(&frame_bounds)?;
    let sx = if frame_bounds.width > 0.0 { frame_w as f64 / frame_bounds.width } else { 1.0 };
    let sy = if frame_bounds.height > 0.0 { frame_h as f64 / frame_bounds.height } else { 1.0 };
    let x0 = (((r.x - frame_bounds.x) * sx).floor().max(0.0) as u32).min(frame_w);
    let y0 = (((r.y - frame_bounds.y) * sy).floor().max(0.0) as u32).min(frame_h);
    let x1 = (((r.right() - frame_bounds.x) * sx).ceil().max(0.0) as u32).min(frame_w);
    let y1 = (((r.bottom() - frame_bounds.y) * sy).ceil().max(0.0) as u32).min(frame_h);
    let p = PixelRect::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0));
    (!p.is_empty()).then_some(p)
}

/// Horizontal bands of at most `max_h` pixels overlapping by `overlap` pixels, covering
/// `0..height`. Returns `(band, core)` pairs: a line belongs to the band whose `core` row
/// range contains its vertical centre, so each line is kept exactly once.
pub fn plan_bands(width: u32, height: u32, max_h: u32, overlap: u32) -> Vec<(PixelRect, (u32, u32))> {
    if height <= max_h || max_h == 0 {
        return vec![(PixelRect::new(0, 0, width, height), (0, height))];
    }
    let overlap = overlap.min(max_h / 2);
    let step = max_h - overlap;
    let mut bands = Vec::new();
    let mut y = 0u32;
    loop {
        let h = max_h.min(height - y);
        bands.push(PixelRect::new(0, y, width, h));
        if y + h >= height {
            break;
        }
        y += step;
    }
    let n = bands.len();
    (0..n)
        .map(|i| {
            let b = bands[i];
            let top = if i == 0 { 0 } else { b.y + overlap / 2 };
            let bottom = if i + 1 == n { height } else { bands[i + 1].y + overlap / 2 };
            (b, (top, bottom))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: Rect, b: Rect) {
        let d = [(a.x - b.x), (a.y - b.y), (a.width - b.width), (a.height - b.height)];
        assert!(d.iter().all(|v| v.abs() < 1e-9), "{a:?} != {b:?}");
    }

    #[test]
    fn full_frame_retina_flip() {
        // 2560x1600 px frame covering 1280x800 pt at the origin.
        let m = Mapper::new(Rect::new(0.0, 0.0, 1280.0, 800.0), 2560, 1600, PixelRect::new(0, 0, 2560, 1600));
        // A box at the very top-left of the image: Vision y = 1 - h.
        approx(m.normalized_to_points(0.0, 0.9, 0.1, 0.1), Rect::new(0.0, 0.0, 128.0, 80.0));
        // Bottom-left of the image: Vision origin.
        approx(m.normalized_to_points(0.0, 0.0, 0.5, 0.25), Rect::new(0.0, 600.0, 640.0, 200.0));
        // Whole image.
        approx(m.normalized_to_points(0.0, 0.0, 1.0, 1.0), Rect::new(0.0, 0.0, 1280.0, 800.0));
        // Pixels before point conversion.
        assert_eq!(m.normalized_to_pixels(0.25, 0.5, 0.5, 0.25), (640.0, 400.0, 1280.0, 400.0));
    }

    #[test]
    fn offset_display_and_crop() {
        // A secondary display left of and above the main one: bounds (-1440, -900, 1440, 900),
        // 1x scale. Vision saw a crop at pixel (100, 200) sized 400x100.
        let m = Mapper::new(
            Rect::new(-1440.0, -900.0, 1440.0, 900.0),
            1440,
            900,
            PixelRect::new(100, 200, 400, 100),
        );
        // Top half of the crop, left quarter.
        approx(m.normalized_to_points(0.0, 0.5, 0.25, 0.5), Rect::new(-1340.0, -700.0, 100.0, 50.0));
        // Bottom-right corner box of the crop.
        approx(m.normalized_to_points(0.75, 0.0, 0.25, 0.5), Rect::new(-1040.0, -650.0, 100.0, 50.0));
    }

    #[test]
    fn retina_crop_and_anisotropic_scale() {
        // 2x frame, crop at (200, 100) px sized 1000x500 px; frame bounds start at (50, 10).
        let m = Mapper::new(
            Rect::new(50.0, 10.0, 1000.0, 600.0),
            2000,
            1200,
            PixelRect::new(200, 100, 1000, 500),
        );
        approx(m.normalized_to_points(0.1, 0.8, 0.2, 0.2), Rect::new(50.0 + 150.0, 10.0 + 50.0, 100.0, 50.0));
        // Scale differs per axis (downscaled capture): 1000 px over 1000 pt by 300 px over 600 pt.
        let m = Mapper::new(Rect::new(0.0, 0.0, 1000.0, 600.0), 1000, 300, PixelRect::new(0, 0, 1000, 300));
        approx(m.normalized_to_points(0.5, 0.5, 0.5, 0.5), Rect::new(500.0, 0.0, 500.0, 300.0));
    }

    #[test]
    fn points_and_clamping() {
        let m = Mapper::new(
            Rect::new(50.0, 10.0, 1000.0, 600.0),
            2000,
            1200,
            PixelRect::new(200, 100, 1000, 500),
        );
        // The crop's top-left corner is Vision's (0, 1).
        assert_eq!(m.normalized_point_to_points(0.0, 1.0), cu_core::Point::new(150.0, 60.0));
        assert_eq!(m.normalized_point_to_points(1.0, 0.0), cu_core::Point::new(650.0, 310.0));
        let outer = PixelRect::new(10, 10, 100, 100);
        assert_eq!(PixelRect::new(0, 50, 30, 100).clamped_to(outer), PixelRect::new(10, 50, 20, 60));
        assert!(PixelRect::new(500, 500, 10, 10).clamped_to(outer).is_empty());
        // Edges that would overflow saturate instead of wrapping back inside `outer`.
        let wide = PixelRect::new(u32::MAX - 1, 20, 5, 5);
        assert_eq!((wide.right(), wide.bottom()), (u32::MAX, 25));
        assert!(wide.clamped_to(outer).is_empty());
        assert_eq!(
            PixelRect::new(50, 50, u32::MAX, u32::MAX).clamped_to(outer),
            PixelRect::new(50, 50, 60, 60)
        );
    }

    #[test]
    fn crop_pixels_map_like_normalized() {
        // 2x frame at (50, 10); crop at (200, 100) px sized 1000x500 px.
        let m = Mapper::new(
            Rect::new(50.0, 10.0, 1000.0, 600.0),
            2000,
            1200,
            PixelRect::new(200, 100, 1000, 500),
        );
        // The same box as `retina_crop_and_anisotropic_scale`, given in crop pixels.
        approx(m.crop_pixels_to_points(100.0, 0.0, 200.0, 100.0), Rect::new(200.0, 60.0, 100.0, 50.0));
        approx(m.crop_pixels_to_points(100.0, 0.0, 200.0, 100.0), m.normalized_to_points(0.1, 0.8, 0.2, 0.2));
    }

    #[test]
    fn min_text_height_fraction() {
        let m = Mapper::new(Rect::new(0.0, 0.0, 1280.0, 800.0), 2560, 1600, PixelRect::new(0, 0, 2560, 400));
        // 10 pt = 20 px of a 400 px tall crop.
        assert!((m.min_text_height_fraction(10.0) - 0.05).abs() < 1e-6);
        assert_eq!(m.min_text_height_fraction(10_000.0), 1.0);
        // Never NaN: Vision would be handed a value outside its documented range.
        assert_eq!(m.min_text_height_fraction(f64::NAN), 0.0);
        assert_eq!(m.min_text_height_fraction(f64::INFINITY), 1.0);
        assert_eq!(m.min_text_height_fraction(-5.0), 0.0);
        let empty = Mapper::new(Rect::new(0.0, 0.0, 10.0, 10.0), 10, 10, PixelRect::new(0, 0, 0, 0));
        assert_eq!(empty.min_text_height_fraction(10.0), 0.0);
    }

    #[test]
    fn region_to_pixels_rounds_out_and_clamps() {
        let b = Rect::new(100.0, 50.0, 1280.0, 800.0);
        assert_eq!(
            region_to_pixels(b, 2560, 1600, Rect::new(110.25, 60.0, 10.0, 5.0)),
            Some(PixelRect::new(20, 20, 21, 10))
        );
        // Partially outside: clamped.
        assert_eq!(
            region_to_pixels(b, 2560, 1600, Rect::new(0.0, 0.0, 200.0, 100.0)),
            Some(PixelRect::new(0, 0, 200, 100))
        );
        assert_eq!(region_to_pixels(b, 2560, 1600, Rect::new(0.0, 0.0, 50.0, 50.0)), None);
    }

    #[test]
    fn crop_span_checks_bounds_and_overflow() {
        // 4x3 frame, 8 bytes of row padding, last row unpadded (64 bytes).
        let (w, h, stride, len) = (4, 3, 24, 2 * 24 + 16);
        assert_eq!(crop_span(w, h, stride, 4, len, PixelRect::new(0, 0, 4, 3)), Some((0, len)));
        // Bottom-right crop: ends exactly at the end of the buffer.
        assert_eq!(crop_span(w, h, stride, 4, len, PixelRect::new(2, 1, 2, 2)), Some((32, 32)));
        assert_eq!(crop_span(w, h, stride, 4, len - 1, PixelRect::new(2, 1, 2, 2)), None);
        assert_eq!(crop_span(w, h, stride, 4, len, PixelRect::new(3, 0, 2, 1)), None);
        assert_eq!(crop_span(w, h, stride, 4, len, PixelRect::new(0, 0, 0, 1)), None);
        // Stride shorter than a row.
        assert_eq!(crop_span(w, h, 15, 4, len, PixelRect::new(0, 0, 1, 1)), None);
        // Wrapping `x + width` must not pass the bounds check.
        assert_eq!(crop_span(w, h, stride, 4, len, PixelRect::new(u32::MAX, 0, 2, 1)), None);
        assert_eq!(crop_span(w, h, stride, 4, len, PixelRect::new(0, u32::MAX, 1, 2)), None);
        // A huge stride whose row offsets wrap to small values must not look in bounds.
        let huge = 1usize << (usize::BITS - 1);
        assert_eq!(crop_span(1, 3, huge, 4, 4, PixelRect::new(0, 2, 1, 1)), None);
        assert_eq!(crop_span(1, 3, huge, 4, 4, PixelRect::new(0, 0, 1, 3)), None);
    }

    #[test]
    fn bands_cover_and_partition() {
        let bands = plan_bands(100, 1000, 400, 60);
        assert_eq!(bands.first().unwrap().0.y, 0);
        assert_eq!(bands.last().unwrap().0.bottom(), 1000);
        for w in bands.windows(2) {
            // Bands overlap and cores tile the height without gaps.
            assert!(w[1].0.y < w[0].0.bottom());
            assert_eq!(w[0].1 .1, w[1].1 .0);
        }
        assert_eq!(bands[0].1 .0, 0);
        assert_eq!(bands.last().unwrap().1 .1, 1000);
        for (band, (top, bottom)) in &bands {
            assert!(band.height <= 400 && *top >= band.y && *bottom <= band.bottom());
        }
        assert_eq!(plan_bands(100, 300, 400, 60).len(), 1);
    }
}
