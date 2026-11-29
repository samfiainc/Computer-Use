//! Shared plumbing: borrowed image views, pixel rectangles, cropping, buffer helpers.

use std::sync::Arc;

use cu_core::{Error, Frame, PixelFormat, Rect, Result};

/// Images at least this many pixels are worth fanning out to the thread pool.
pub(crate) const PAR_MIN_PIXELS: usize = 256 * 1024;

/// A borrowed, possibly padded 4-byte-per-pixel image.
#[derive(Clone, Copy)]
pub(crate) struct View<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub format: PixelFormat,
}

impl<'a> View<'a> {
    pub fn of(frame: &'a Frame) -> Self {
        Self {
            data: &frame.data,
            width: frame.width as usize,
            height: frame.height as usize,
            stride: frame.stride,
            format: frame.format,
        }
    }

    /// A view over a tightly packed buffer.
    pub fn tight(data: &'a [u8], width: usize, height: usize, format: PixelFormat) -> Self {
        debug_assert!(data.len() >= width * height * 4);
        Self { data, width, height, stride: width * 4, format }
    }

    /// The pixels of row `y`, without padding.
    #[inline]
    pub fn row(&self, y: usize) -> &'a [u8] {
        let start = y * self.stride;
        &self.data[start..start + self.width * 4]
    }

    /// Rows `y0..y1` as one view.
    pub fn rows(&self, y0: usize, y1: usize) -> View<'a> {
        debug_assert!(y0 <= y1 && y1 <= self.height);
        let data = if y0 == y1 { &self.data[..0] } else { &self.data[y0 * self.stride..] };
        View { data, height: y1 - y0, ..*self }
    }

    #[inline]
    pub fn pixels(&self) -> usize {
        self.width * self.height
    }
}

/// An axis-aligned rectangle in pixels of a particular frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PixelRect {
    /// Left edge, in pixels from the frame's left.
    pub x: u32,
    /// Top edge, in pixels from the frame's top.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl PixelRect {
    /// A rectangle from its top-left corner and size.
    #[inline]
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self { x, y, width, height }
    }

    /// One past the rightmost column.
    #[inline]
    pub const fn right(&self) -> u32 {
        self.x + self.width
    }

    /// One past the bottom row.
    #[inline]
    pub const fn bottom(&self) -> u32 {
        self.y + self.height
    }

    /// Number of pixels covered.
    #[inline]
    pub const fn area(&self) -> u64 {
        self.width as u64 * self.height as u64
    }

    /// Whether it covers no pixels.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// The smallest rectangle containing both. An empty rectangle is the identity.
    pub fn union(&self, other: &PixelRect) -> PixelRect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        PixelRect::new(x, y, self.right().max(other.right()) - x, self.bottom().max(other.bottom()) - y)
    }

    /// The overlap of the two rectangles, if any.
    pub fn intersection(&self, other: &PixelRect) -> Option<PixelRect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let r = self.right().min(other.right());
        let b = self.bottom().min(other.bottom());
        (r > x && b > y).then(|| PixelRect::new(x, y, r - x, b - y))
    }

    /// Grow by `d` pixels on every side, clamped to a `width` × `height` image.
    pub fn expand(&self, d: u32, width: u32, height: u32) -> PixelRect {
        let x = self.x.saturating_sub(d);
        let y = self.y.saturating_sub(d);
        let r = self.right().saturating_add(d).min(width);
        let b = self.bottom().saturating_add(d).min(height);
        PixelRect::new(x, y, r.saturating_sub(x), b.saturating_sub(y))
    }

    /// The pixels of `frame` that a rectangle in global points touches (rounded outward and
    /// clipped to the frame). `None` if they do not overlap.
    pub fn from_points(frame: &Frame, rect: Rect) -> Option<PixelRect> {
        let (x0, y0) = frame.point_to_pixel(rect.origin());
        let (x1, y1) = frame.point_to_pixel(cu_core::Point::new(rect.right(), rect.bottom()));
        // A hair of tolerance so that rects landing exactly on pixel edges do not spill over.
        let x0 = (x0 + 1e-6).floor().max(0.0);
        let y0 = (y0 + 1e-6).floor().max(0.0);
        let x1 = (x1 - 1e-6).ceil().min(frame.width as f64);
        let y1 = (y1 - 1e-6).ceil().min(frame.height as f64);
        (x1 > x0 && y1 > y0).then(|| PixelRect::new(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32))
    }

    /// This rectangle in global points, through `frame`'s bounds.
    pub fn to_points(&self, frame: &Frame) -> Rect {
        let o = frame.pixel_to_point(self.x as f64, self.y as f64);
        Rect::new(o.x, o.y, self.width as f64 / frame.scale_x(), self.height as f64 / frame.scale_y())
    }
}

/// Check that a frame's buffer really holds `height` rows of `stride` bytes (the last row
/// unpadded). `Frame`'s fields are public, so a frame built by hand can lie; the fallible
/// entry points reject such frames with an error instead of panicking on an out-of-range
/// slice (which, under `panic = "abort"`, would end the process).
pub(crate) fn check_frame(frame: &Frame) -> Result<()> {
    let row = frame.width as usize * 4;
    let needed = match frame.height {
        0 => Some(0),
        h => frame.stride.checked_mul(h as usize - 1).and_then(|n| n.checked_add(row)),
    };
    if frame.stride < row || !matches!(needed, Some(n) if n <= frame.data.len()) {
        return Err(Error::InvalidArgument(format!(
            "malformed frame: {}x{} with stride {} needs more than its {} bytes",
            frame.width,
            frame.height,
            frame.stride,
            frame.data.len()
        )));
    }
    Ok(())
}

/// Allocate a shared pixel buffer of `len` bytes and let `fill` write it.
pub(crate) fn arc_bytes(len: usize, fill: impl FnOnce(&mut [u8])) -> Arc<[u8]> {
    let mut arc: Arc<[u8]> = std::iter::repeat(0u8).take(len).collect();
    fill(Arc::get_mut(&mut arc).expect("freshly allocated Arc is unique"));
    arc
}

/// Make `buf` exactly `len` bytes long without copying or re-zeroing more than necessary.
/// The contents are unspecified (stale data from a previous use); callers overwrite all of it.
pub(crate) fn set_len(buf: &mut Vec<u8>, len: usize) {
    if buf.capacity() < len {
        // `vec![0; n]` gets lazily zeroed pages from the allocator, which beats a memset.
        *buf = vec![0u8; len];
    } else {
        buf.resize(len, 0);
    }
}

/// A new frame sharing `src`'s metadata but with different pixels and bounds.
pub(crate) fn derive_frame(
    src: &Frame,
    width: u32,
    height: u32,
    format: PixelFormat,
    bounds: Rect,
    data: Arc<[u8]>,
) -> Frame {
    Frame {
        width,
        height,
        stride: width as usize * 4,
        format,
        bounds,
        data,
        captured_at: src.captured_at,
        sequence: src.sequence,
    }
}

/// Copy out a pixel rectangle as a new tightly packed frame. The new frame's `bounds` cover
/// exactly the cropped pixels, so point mapping keeps working.
///
/// Errors if the rectangle is empty or not fully inside the frame.
pub fn crop_pixels(frame: &Frame, rect: PixelRect) -> Result<Frame> {
    check_frame(frame)?;
    if rect.is_empty() || rect.right() > frame.width || rect.bottom() > frame.height {
        return Err(Error::InvalidArgument(format!(
            "crop {rect:?} is empty or outside the {}x{} frame",
            frame.width, frame.height
        )));
    }
    let row_bytes = rect.width as usize * 4;
    let x_off = rect.x as usize * 4;
    let data = arc_bytes(row_bytes * rect.height as usize, |dst| {
        for (i, out) in dst.chunks_exact_mut(row_bytes).enumerate() {
            let start = (rect.y as usize + i) * frame.stride + x_off;
            out.copy_from_slice(&frame.data[start..start + row_bytes]);
        }
    });
    Ok(derive_frame(frame, rect.width, rect.height, frame.format, rect.to_points(frame), data))
}

/// Crop to a rectangle in global points, rounded outward to whole pixels and clipped to the
/// frame. Errors if the rectangle does not overlap the frame.
pub fn crop(frame: &Frame, rect: Rect) -> Result<Frame> {
    let px = PixelRect::from_points(frame, rect).ok_or_else(|| {
        Error::InvalidArgument(format!("crop {rect:?} does not overlap frame bounds {:?}", frame.bounds))
    })?;
    crop_pixels(frame, px)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Point;

    fn frame(w: u32, h: u32, stride: usize, bounds: Rect) -> Frame {
        let mut data = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = y * stride + x * 4;
                data[i..i + 4].copy_from_slice(&[x as u8, y as u8, (x + y) as u8, 255]);
            }
        }
        Frame::new(w, h, stride, PixelFormat::Bgra8, bounds, data)
    }

    #[test]
    fn pixel_rect_ops() {
        let a = PixelRect::new(0, 0, 10, 10);
        let b = PixelRect::new(5, 5, 10, 10);
        assert_eq!(a.union(&b), PixelRect::new(0, 0, 15, 15));
        assert_eq!(a.intersection(&b), Some(PixelRect::new(5, 5, 5, 5)));
        assert_eq!(a.intersection(&PixelRect::new(10, 0, 2, 2)), None);
        assert_eq!(PixelRect::default().union(&b), b);
        assert_eq!(b.expand(8, 16, 100), PixelRect::new(0, 0, 16, 23));
        assert_eq!(a.area(), 100);
    }

    #[test]
    fn point_rect_round_trip_on_retina_frame() {
        // 2x frame at an offset origin.
        let f = frame(40, 20, 160, Rect::new(100.0, 50.0, 20.0, 10.0));
        let px = PixelRect::from_points(&f, Rect::new(102.0, 51.0, 4.0, 3.0)).unwrap();
        assert_eq!(px, PixelRect::new(4, 2, 8, 6));
        assert_eq!(px.to_points(&f), Rect::new(102.0, 51.0, 4.0, 3.0));
        // Fractional points round outward; out-of-frame parts are clipped.
        let px = PixelRect::from_points(&f, Rect::new(99.0, 49.0, 1.75, 1.3)).unwrap();
        assert_eq!(px, PixelRect::new(0, 0, 2, 1));
        assert!(PixelRect::from_points(&f, Rect::new(0.0, 0.0, 5.0, 5.0)).is_none());
    }

    #[test]
    fn crop_copies_pixels_and_fixes_bounds() {
        let f = frame(40, 20, 172, Rect::new(100.0, 50.0, 20.0, 10.0));
        let c = crop(&f, Rect::new(102.0, 51.0, 4.0, 3.0)).unwrap();
        assert_eq!((c.width, c.height, c.stride), (8, 6, 32));
        assert_eq!(c.bounds, Rect::new(102.0, 51.0, 4.0, 3.0));
        for y in 0..6 {
            for x in 0..8 {
                assert_eq!(c.rgba(x, y), f.rgba(x + 4, y + 2));
            }
        }
        // Point mapping still lands on the same pixel content.
        let p = Point::new(103.0, 52.0);
        let (cx, cy) = c.point_to_pixel(p);
        let (fx, fy) = f.point_to_pixel(p);
        assert_eq!(c.rgba(cx as u32, cy as u32), f.rgba(fx as u32, fy as u32));
        assert!(crop_pixels(&f, PixelRect::new(39, 0, 2, 1)).is_err());
        assert!(crop_pixels(&f, PixelRect::new(0, 0, 0, 1)).is_err());
        assert!(crop(&f, Rect::new(0.0, 0.0, 1.0, 1.0)).is_err());
    }
}
