//! Platform-free pixel work for the Windows backend: undoing display rotation, mapping changed
//! rectangles between pixel grids, drawing the pointer into a frame, and turning
//! performance-counter timestamps into [`Instant`]s.
//!
//! Kept out of the `windows` module so it is unit-tested on every platform.

use std::time::{Duration, Instant};

use cu_core::{Frame, PixelFormat, Rect};

use crate::layout::PixelRect;
use crate::pixels::{self, Resampler};

const BPP: usize = 4;

/// How a display's desktop is rotated relative to the surface the system hands out
/// (`DXGI_MODE_ROTATION`). The duplicated surface is in the panel's own orientation; the desktop
/// (and so every frame this crate returns) is upright.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Rotation {
    #[default]
    Identity,
    Rotate90,
    Rotate180,
    Rotate270,
}

impl Rotation {
    /// Size of the upright desktop image for a surface of `surface` pixels.
    pub fn desktop_size(self, (width, height): (u32, u32)) -> (u32, u32) {
        match self {
            Rotation::Rotate90 | Rotation::Rotate270 => (height, width),
            Rotation::Identity | Rotation::Rotate180 => (width, height),
        }
    }

    /// Where rectangle `rect` of a surface of `surface` pixels lands on the upright desktop.
    /// The rectangle is clipped to the surface first.
    ///
    /// Follows Microsoft's DesktopDuplication sample (`SetDirtyVert`): for a 90° rotation the
    /// surface point (x, y) is desktop point (surface height − y, x).
    pub fn rect_to_desktop(self, rect: PixelRect, surface: (u32, u32)) -> PixelRect {
        let (sw, sh) = surface;
        let left = rect.x.min(sw);
        let top = rect.y.min(sh);
        let right = rect.x.saturating_add(rect.width).min(sw);
        let bottom = rect.y.saturating_add(rect.height).min(sh);
        let (w, h) = (right - left, bottom - top);
        match self {
            Rotation::Identity => PixelRect { x: left, y: top, width: w, height: h },
            Rotation::Rotate90 => PixelRect { x: sh - bottom, y: left, width: h, height: w },
            Rotation::Rotate180 => PixelRect { x: sw - right, y: sh - bottom, width: w, height: h },
            Rotation::Rotate270 => PixelRect { x: top, y: sw - right, width: h, height: w },
        }
    }

    /// Write the upright desktop image of `src` (a surface of `surface` pixels) into `dst`, whose
    /// size is [`desktop_size`](Self::desktop_size) and row length `dst_stride` bytes.
    ///
    /// # Panics
    /// If a buffer is too short for its size and stride.
    pub fn rotate_into(
        self,
        src: &[u8],
        src_stride: usize,
        surface: (u32, u32),
        dst: &mut [u8],
        dst_stride: usize,
    ) {
        let (sw, sh) = (surface.0 as usize, surface.1 as usize);
        let (dw, dh) = self.desktop_size(surface);
        let (dw, dh) = (dw as usize, dh as usize);
        if sw == 0 || sh == 0 {
            return;
        }
        assert!(
            src.len() >= crate::pixels::required_len(src_stride, surface.0, surface.1),
            "source too short"
        );
        assert!(
            dst.len() >= crate::pixels::required_len(dst_stride, dw as u32, dh as u32),
            "target too short"
        );
        let pixel = |x: usize, y: usize| -> [u8; BPP] {
            let i = y * src_stride + x * BPP;
            [src[i], src[i + 1], src[i + 2], src[i + 3]]
        };
        for y in 0..dh {
            let row = &mut dst[y * dst_stride..][..dw * BPP];
            for (x, out) in row.as_chunks_mut::<BPP>().0.iter_mut().enumerate() {
                *out = match self {
                    Rotation::Identity => pixel(x, y),
                    Rotation::Rotate90 => pixel(y, sh - 1 - x),
                    Rotation::Rotate180 => pixel(sw - 1 - x, sh - 1 - y),
                    Rotation::Rotate270 => pixel(sw - 1 - y, x),
                };
            }
        }
    }
}

/// Map a rectangle on a `from`-sized pixel grid onto a `to`-sized grid covering the same area,
/// snapping outward so the result covers everything the input did. `None` for an empty input.
pub(crate) fn scale_rect(rect: PixelRect, from: (u32, u32), to: (u32, u32)) -> Option<PixelRect> {
    if rect.width == 0 || rect.height == 0 || from.0 == 0 || from.1 == 0 || to.0 == 0 || to.1 == 0 {
        return None;
    }
    if from == to {
        let width = rect.width.min(to.0.saturating_sub(rect.x));
        let height = rect.height.min(to.1.saturating_sub(rect.y));
        return (width > 0 && height > 0).then_some(PixelRect { x: rect.x, y: rect.y, width, height });
    }
    let lo = |v: u32, src: u32, dst: u32| (u64::from(v) * u64::from(dst) / u64::from(src)) as u32;
    let hi = |v: u32, src: u32, dst: u32| (u64::from(v) * u64::from(dst)).div_ceil(u64::from(src)) as u32;
    let x0 = lo(rect.x, from.0, to.0).min(to.0);
    let y0 = lo(rect.y, from.1, to.1).min(to.1);
    let x1 = hi(rect.x.saturating_add(rect.width), from.0, to.0).min(to.0);
    let y1 = hi(rect.y.saturating_add(rect.height), from.1, to.1).min(to.1);
    (x1 > x0 && y1 > y0).then_some(PixelRect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 })
}

/// How a pointer shape's pixels are to be combined with the screen
/// (`DXGI_OUTDUPL_POINTER_SHAPE_TYPE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CursorKind {
    /// 32-bit BGRA, blended by its alpha channel.
    Color,
    /// 32-bit BGR plus a mask byte: 0 replaces the screen pixel, 0xFF XORs it.
    MaskedColor,
    /// 1 bit per pixel: an AND mask followed by an XOR mask, each `height` rows of `pitch` bytes.
    Monochrome,
}

/// A pointer image as the system describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CursorShape {
    pub kind: CursorKind,
    /// Visible size in pixels (for [`CursorKind::Monochrome`], half the mask data's rows).
    pub width: u32,
    pub height: u32,
    /// Bytes per row of `data`.
    pub pitch: usize,
    pub data: Vec<u8>,
}

impl CursorShape {
    /// Whether `data` holds every row the shape needs.
    pub fn is_complete(&self) -> bool {
        let rows = match self.kind {
            CursorKind::Monochrome => self.height as usize * 2,
            _ => self.height as usize,
        };
        let row = match self.kind {
            CursorKind::Monochrome => (self.width as usize).div_ceil(8),
            _ => self.width as usize * BPP,
        };
        self.width > 0 && self.height > 0 && self.pitch >= row && self.data.len() >= self.pitch * rows
    }

    /// Combine shape pixel (`x`, `y`) with screen pixel `screen` (B, G, R order).
    fn apply(&self, x: usize, y: usize, screen: [u8; 3]) -> [u8; 3] {
        match self.kind {
            CursorKind::Color => {
                let p = &self.data[y * self.pitch + x * BPP..][..BPP];
                let alpha = u32::from(p[3]);
                let mix =
                    |s: u8, d: u8| ((u32::from(s) * alpha + u32::from(d) * (255 - alpha) + 127) / 255) as u8;
                [mix(p[0], screen[0]), mix(p[1], screen[1]), mix(p[2], screen[2])]
            }
            CursorKind::MaskedColor => {
                let p = &self.data[y * self.pitch + x * BPP..][..BPP];
                if p[3] == 0 {
                    [p[0], p[1], p[2]]
                } else {
                    [screen[0] ^ p[0], screen[1] ^ p[1], screen[2] ^ p[2]]
                }
            }
            CursorKind::Monochrome => {
                let bit = |row: usize| self.data[row * self.pitch + x / 8] & (0x80 >> (x % 8)) != 0;
                let and = if bit(y) { 0xFF } else { 0 };
                let xor = if bit(y + self.height as usize) { 0xFF } else { 0 };
                [(screen[0] & and) ^ xor, (screen[1] & and) ^ xor, (screen[2] & and) ^ xor]
            }
        }
    }
}

/// The part of an `out`-sized frame (showing a `desktop`-sized image) covered by a pointer of
/// `size` pixels whose top-left is at `at` in desktop pixels. `None` when it is off the frame.
pub(crate) fn cursor_rect(
    desktop: (u32, u32),
    out: (u32, u32),
    size: (u32, u32),
    at: (i32, i32),
) -> Option<PixelRect> {
    if desktop.0 == 0 || desktop.1 == 0 || out.0 == 0 || out.1 == 0 {
        return None;
    }
    let clip = |v: i64, max: u32| v.clamp(0, i64::from(max)) as u32;
    let left = clip(i64::from(at.0), desktop.0);
    let top = clip(i64::from(at.1), desktop.1);
    let right = clip(i64::from(at.0) + i64::from(size.0), desktop.0);
    let bottom = clip(i64::from(at.1) + i64::from(size.1), desktop.1);
    let rect =
        PixelRect { x: left, y: top, width: right.saturating_sub(left), height: bottom.saturating_sub(top) };
    scale_rect(rect, desktop, out)
}

/// Draw `shape` with its top-left at `at` (desktop pixels) into `dst`, a frame of `out` pixels
/// that shows the `desktop`-sized image scaled (nearest neighbour for the pointer itself).
/// Returns the rectangle of `dst` that was touched.
pub(crate) fn draw_cursor(
    dst: &mut [u8],
    stride: usize,
    out: (u32, u32),
    format: PixelFormat,
    desktop: (u32, u32),
    shape: &CursorShape,
    at: (i32, i32),
) -> Option<PixelRect> {
    if !shape.is_complete() {
        return None;
    }
    let rect = cursor_rect(desktop, out, (shape.width, shape.height), at)?;
    let (sx, sy) = (f64::from(desktop.0) / f64::from(out.0), f64::from(desktop.1) / f64::from(out.1));
    let (b, r) = match format {
        PixelFormat::Bgra8 => (0, 2),
        PixelFormat::Rgba8 => (2, 0),
    };
    for oy in rect.y..rect.y + rect.height {
        let dy = ((f64::from(oy) + 0.5) * sy).floor() as i64 - i64::from(at.1);
        if dy < 0 || dy >= i64::from(shape.height) {
            continue;
        }
        let row = &mut dst[oy as usize * stride..][..out.0 as usize * BPP];
        for ox in rect.x..rect.x + rect.width {
            let dx = ((f64::from(ox) + 0.5) * sx).floor() as i64 - i64::from(at.0);
            if dx < 0 || dx >= i64::from(shape.width) {
                continue;
            }
            let px = &mut row[ox as usize * BPP..][..BPP];
            let [nb, ng, nr] = shape.apply(dx as usize, dy as usize, [px[b], px[1], px[r]]);
            px[b] = nb;
            px[1] = ng;
            px[r] = nr;
        }
    }
    Some(rect)
}

/// The instant a performance-counter reading `ticks` corresponds to, given that `now_ticks` was
/// read at `now`. Readings of zero or from the future map to `now`.
pub(crate) fn instant_from_ticks(now: Instant, now_ticks: i64, ticks: i64, frequency: i64) -> Instant {
    if ticks <= 0 || frequency <= 0 || ticks >= now_ticks {
        return now;
    }
    let elapsed = (now_ticks - ticks) as u128;
    let nanos = elapsed * 1_000_000_000 / frequency as u128;
    let ago = Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX));
    now.checked_sub(ago).unwrap_or(now)
}

/// An integer rectangle as Windows reports them: left, top, right, bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Edges {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Edges {
    pub fn width(&self) -> u32 {
        (i64::from(self.right) - i64::from(self.left)).max(0) as u32
    }

    pub fn height(&self) -> u32 {
        (i64::from(self.bottom) - i64::from(self.top)).max(0) as u32
    }
}

/// The part of a window image to keep so that only the visible frame remains.
///
/// Window images (from `PrintWindow`, and from window capture on some systems) cover the whole
/// window rectangle, which on Windows 10 and later includes invisible resize borders around the
/// visible frame that DWM reports as the extended frame bounds. When the image is the size of
/// `window` this cuts out `frame`; otherwise the image already shows just the frame and is kept
/// whole (clipped to `frame`'s size when that is smaller).
pub(crate) fn window_content_rect(image: (u32, u32), window: Edges, frame: Edges) -> PixelRect {
    let whole = PixelRect { x: 0, y: 0, width: image.0, height: image.1 };
    let near = |a: u32, b: u32| a.abs_diff(b) <= 1;
    let frame_inside = frame.left >= window.left
        && frame.top >= window.top
        && frame.right <= window.right
        && frame.bottom <= window.bottom
        && frame.width() > 0
        && frame.height() > 0;
    if frame_inside && near(image.0, window.width()) && near(image.1, window.height()) {
        let x = ((frame.left - window.left) as u32).min(image.0.saturating_sub(1));
        let y = ((frame.top - window.top) as u32).min(image.1.saturating_sub(1));
        return PixelRect {
            x,
            y,
            width: frame.width().min(image.0 - x).max(1),
            height: frame.height().min(image.1 - y).max(1),
        };
    }
    if frame.width() > 0 && frame.height() > 0 {
        return PixelRect {
            x: 0,
            y: 0,
            width: image.0.min(frame.width()),
            height: image.1.min(frame.height()),
        };
    }
    whole
}

/// Build a frame from part of a 32-bit BGRX image whose fourth byte is undefined (GDI
/// bitmaps): cut out `content`, make every pixel opaque, resample to `size` and convert to
/// `format`. The frame covers `bounds`.
///
/// # Panics
/// If `content` does not lie inside `src` as `stride` describes it.
pub(crate) fn opaque_frame(
    src: &[u8],
    stride: usize,
    content: PixelRect,
    size: (u32, u32),
    format: PixelFormat,
    bounds: Rect,
    sequence: u64,
) -> Frame {
    let row = content.width as usize * BPP;
    let mut opaque = vec![0u8; row * content.height as usize];
    for (y, out) in opaque.chunks_exact_mut(row.max(1)).enumerate().take(content.height as usize) {
        let start = (content.y as usize + y) * stride + content.x as usize * BPP;
        out.copy_from_slice(&src[start..start + row]);
        for px in out.as_chunks_mut::<BPP>().0 {
            px[3] = 255;
        }
    }
    let (width, height) = (size.0.max(1), size.1.max(1));
    let out_stride = width as usize * BPP;
    let mut data = pixels::zeroed(out_stride * height as usize);
    let out = std::sync::Arc::get_mut(&mut data).expect("fresh buffer is unique");
    Resampler::default().resample(
        &opaque,
        row,
        (content.width, content.height),
        out,
        out_stride,
        (width, height),
    );
    if format == PixelFormat::Rgba8 {
        pixels::swap_red_blue_in_place(out, out_stride, width, height);
    }
    Frame {
        width,
        height,
        stride: out_stride,
        format,
        bounds,
        data,
        captured_at: std::time::SystemTime::now(),
        sequence,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tightly packed BGRA image whose pixel (x, y) is `[x, y, 7, 255]`.
    fn image(width: u32, height: u32) -> Vec<u8> {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&[x as u8, y as u8, 7, 255]);
            }
        }
        data
    }

    fn at(data: &[u8], stride: usize, x: u32, y: u32) -> [u8; 4] {
        let i = y as usize * stride + x as usize * 4;
        [data[i], data[i + 1], data[i + 2], data[i + 3]]
    }

    const ALL: [Rotation; 4] =
        [Rotation::Identity, Rotation::Rotate90, Rotation::Rotate180, Rotation::Rotate270];

    #[test]
    fn rotation_sizes() {
        assert_eq!(Rotation::Identity.desktop_size((4, 3)), (4, 3));
        assert_eq!(Rotation::Rotate90.desktop_size((4, 3)), (3, 4));
        assert_eq!(Rotation::Rotate180.desktop_size((4, 3)), (4, 3));
        assert_eq!(Rotation::Rotate270.desktop_size((4, 3)), (3, 4));
    }

    #[test]
    fn rect_mapping_matches_the_sample() {
        let surface = (10, 6);
        let r = PixelRect { x: 1, y: 2, width: 3, height: 1 }; // left 1, top 2, right 4, bottom 3
        assert_eq!(Rotation::Identity.rect_to_desktop(r, surface), r);
        // Rotate90: left = H - bottom, top = left, right = H - top, bottom = right.
        assert_eq!(
            Rotation::Rotate90.rect_to_desktop(r, surface),
            PixelRect { x: 3, y: 1, width: 1, height: 3 }
        );
        // Rotate180: left = W - right, top = H - bottom.
        assert_eq!(
            Rotation::Rotate180.rect_to_desktop(r, surface),
            PixelRect { x: 6, y: 3, width: 3, height: 1 }
        );
        // Rotate270: left = top, top = W - right, right = bottom, bottom = W - left.
        assert_eq!(
            Rotation::Rotate270.rect_to_desktop(r, surface),
            PixelRect { x: 2, y: 6, width: 1, height: 3 }
        );
        // Clipped to the surface first.
        let wide = PixelRect { x: 8, y: 5, width: 10, height: 10 };
        assert_eq!(
            Rotation::Identity.rect_to_desktop(wide, surface),
            PixelRect { x: 8, y: 5, width: 2, height: 1 }
        );
    }

    #[test]
    fn pixel_rotation_agrees_with_rect_mapping() {
        let surface = (5, 3);
        let src = image(surface.0, surface.1);
        for rotation in ALL {
            let (dw, dh) = rotation.desktop_size(surface);
            let stride = dw as usize * 4 + 8;
            let mut dst = vec![0u8; stride * dh as usize];
            rotation.rotate_into(&src, surface.0 as usize * 4, surface, &mut dst, stride);
            for y in 0..surface.1 {
                for x in 0..surface.0 {
                    let to = rotation.rect_to_desktop(PixelRect { x, y, width: 1, height: 1 }, surface);
                    assert_eq!((to.width, to.height), (1, 1));
                    assert_eq!(at(&dst, stride, to.x, to.y), at(&src, 20, x, y), "{rotation:?} ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn rects_scale_outward_and_clip() {
        let r = PixelRect { x: 3, y: 3, width: 3, height: 3 };
        assert_eq!(scale_rect(r, (10, 10), (5, 5)), Some(PixelRect { x: 1, y: 1, width: 2, height: 2 }));
        assert_eq!(scale_rect(r, (10, 10), (20, 20)), Some(PixelRect { x: 6, y: 6, width: 6, height: 6 }));
        assert_eq!(scale_rect(r, (10, 10), (10, 10)), Some(r));
        assert_eq!(
            scale_rect(PixelRect { x: 9, y: 0, width: 5, height: 1 }, (10, 10), (10, 10)).unwrap().width,
            1
        );
        assert_eq!(scale_rect(PixelRect { x: 0, y: 0, width: 0, height: 1 }, (10, 10), (5, 5)), None);
        assert_eq!(scale_rect(PixelRect { x: 20, y: 0, width: 5, height: 1 }, (10, 10), (5, 5)), None);
    }

    fn color_cursor(alpha: u8) -> CursorShape {
        // 2x2, pure red with the given alpha (BGRA).
        CursorShape {
            kind: CursorKind::Color,
            width: 2,
            height: 2,
            pitch: 8,
            data: [0, 0, 255, alpha].repeat(4),
        }
    }

    #[test]
    fn color_cursors_blend_by_alpha_in_either_format() {
        let mut frame = vec![100u8; 4 * 4 * 4];
        let touched =
            draw_cursor(&mut frame, 16, (4, 4), PixelFormat::Bgra8, (4, 4), &color_cursor(255), (1, 1));
        assert_eq!(touched, Some(PixelRect { x: 1, y: 1, width: 2, height: 2 }));
        assert_eq!(at(&frame, 16, 1, 1), [0, 0, 255, 100]);
        assert_eq!(at(&frame, 16, 0, 0), [100; 4]);
        assert_eq!(at(&frame, 16, 3, 3), [100; 4]);

        let mut frame = vec![100u8; 4 * 4 * 4];
        draw_cursor(&mut frame, 16, (4, 4), PixelFormat::Rgba8, (4, 4), &color_cursor(255), (0, 0));
        assert_eq!(at(&frame, 16, 0, 0), [255, 0, 0, 100], "red lands in channel 0 for RGBA");

        let mut frame = vec![0u8; 4 * 4 * 4];
        draw_cursor(&mut frame, 16, (4, 4), PixelFormat::Bgra8, (4, 4), &color_cursor(128), (0, 0));
        assert_eq!(at(&frame, 16, 0, 0)[2], 128);
        // Transparent pixels change nothing.
        let mut frame = vec![9u8; 64];
        draw_cursor(&mut frame, 16, (4, 4), PixelFormat::Bgra8, (4, 4), &color_cursor(0), (0, 0));
        assert!(frame.iter().all(|&b| b == 9));
    }

    #[test]
    fn cursors_are_clipped_and_scaled() {
        let mut frame = vec![0u8; 2 * 2 * 4];
        // Desktop 4x4 shown at 2x2; a 2x2 pointer at (2, 2) covers output pixel (1, 1) only.
        let touched =
            draw_cursor(&mut frame, 8, (2, 2), PixelFormat::Bgra8, (4, 4), &color_cursor(255), (2, 2));
        assert_eq!(touched, Some(PixelRect { x: 1, y: 1, width: 1, height: 1 }));
        assert_eq!(at(&frame, 8, 1, 1)[2], 255);
        assert_eq!(at(&frame, 8, 0, 0)[2], 0);
        // Partly off the top-left corner.
        let mut frame = vec![0u8; 4 * 4 * 4];
        let touched =
            draw_cursor(&mut frame, 16, (4, 4), PixelFormat::Bgra8, (4, 4), &color_cursor(255), (-1, -1));
        assert_eq!(touched, Some(PixelRect { x: 0, y: 0, width: 1, height: 1 }));
        // Entirely off-screen.
        assert_eq!(
            draw_cursor(&mut frame, 16, (4, 4), PixelFormat::Bgra8, (4, 4), &color_cursor(255), (9, 0)),
            None
        );
        // An incomplete shape is ignored.
        let broken = CursorShape { data: vec![0; 3], ..color_cursor(255) };
        assert_eq!(draw_cursor(&mut frame, 16, (4, 4), PixelFormat::Bgra8, (4, 4), &broken, (0, 0)), None);
    }

    #[test]
    fn masked_and_monochrome_cursors() {
        // Masked: pixel 0 replaces, pixel 1 XORs.
        let masked = CursorShape {
            kind: CursorKind::MaskedColor,
            width: 2,
            height: 1,
            pitch: 8,
            data: vec![1, 2, 3, 0, 0xFF, 0x0F, 0, 0xFF],
        };
        let mut frame = vec![0xF0u8; 2 * 4];
        draw_cursor(&mut frame, 8, (2, 1), PixelFormat::Bgra8, (2, 1), &masked, (0, 0));
        assert_eq!(&frame, &[1, 2, 3, 0xF0, 0x0F, 0xFF, 0xF0, 0xF0]);

        // Monochrome 2x1: AND row then XOR row, one byte each.
        // x = 0: AND 1, XOR 0 → unchanged; x = 1: AND 0, XOR 1 → white.
        let mono = CursorShape {
            kind: CursorKind::Monochrome,
            width: 2,
            height: 1,
            pitch: 1,
            data: vec![0b1000_0000, 0b0100_0000],
        };
        let mut frame = vec![0x33u8; 2 * 4];
        draw_cursor(&mut frame, 8, (2, 1), PixelFormat::Bgra8, (2, 1), &mono, (0, 0));
        assert_eq!(&frame, &[0x33, 0x33, 0x33, 0x33, 0xFF, 0xFF, 0xFF, 0x33]);
        // AND 1 and XOR 1 inverts.
        let invert = CursorShape { data: vec![0b1000_0000, 0b1000_0000], width: 1, ..mono };
        let mut frame = vec![0x0Fu8; 4];
        draw_cursor(&mut frame, 4, (1, 1), PixelFormat::Bgra8, (1, 1), &invert, (0, 0));
        assert_eq!(&frame, &[0xF0, 0xF0, 0xF0, 0x0F]);
    }

    #[test]
    fn ticks_become_instants_in_the_past() {
        let now = Instant::now();
        let earlier = instant_from_ticks(now, 10_000_000, 9_000_000, 10_000_000);
        assert_eq!(now - earlier, Duration::from_millis(100));
        assert_eq!(instant_from_ticks(now, 100, 0, 10), now);
        assert_eq!(instant_from_ticks(now, 100, 200, 10), now);
        assert_eq!(instant_from_ticks(now, 100, 50, 0), now);
    }

    #[test]
    fn gdi_images_become_opaque_cropped_frames() {
        // 4x2 BGRX with alpha 0; take the right 2x2 half.
        let mut src = image(4, 2);
        for px in src.as_chunks_mut::<4>().0 {
            px[3] = 0;
        }
        let content = PixelRect { x: 2, y: 0, width: 2, height: 2 };
        let bounds = Rect::new(1.0, 2.0, 2.0, 2.0);
        let frame = opaque_frame(&src, 16, content, (2, 2), PixelFormat::Bgra8, bounds, 9);
        assert_eq!((frame.width, frame.height, frame.sequence, frame.bounds), (2, 2, 9, bounds));
        assert_eq!(frame.rgba(0, 1), [7, 1, 2, 255]);
        let small = opaque_frame(&src, 16, content, (1, 1), PixelFormat::Rgba8, bounds, 9);
        assert_eq!(&small.data[..], &[7, 1, 3, 255], "mean of x = 2..3, y = 0..1 (rounded), as RGBA");
    }

    #[test]
    fn window_images_lose_their_invisible_borders() {
        let window = Edges { left: 92, top: 50, right: 1108, bottom: 858 };
        let frame = Edges { left: 100, top: 50, right: 1100, bottom: 850 };
        // An image of the whole window rectangle: cut out the frame.
        assert_eq!(
            window_content_rect((1016, 808), window, frame),
            PixelRect { x: 8, y: 0, width: 1000, height: 800 }
        );
        // An image of just the frame: keep it.
        assert_eq!(
            window_content_rect((1000, 800), window, frame),
            PixelRect { x: 0, y: 0, width: 1000, height: 800 }
        );
        // Unknown frame: keep everything.
        assert_eq!(
            window_content_rect((10, 10), window, Edges::default()),
            PixelRect { x: 0, y: 0, width: 10, height: 10 }
        );
        assert_eq!((frame.width(), frame.height()), (1000, 800));
        assert_eq!(Edges { left: 5, top: 5, right: 0, bottom: 0 }.width(), 0);
    }
}
