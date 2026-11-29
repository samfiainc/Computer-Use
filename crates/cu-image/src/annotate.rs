//! Drawing on frames: rectangles, text labels, cursor markers and set-of-marks overlays.
//!
//! Frames are immutable, so drawing happens on a [`Canvas`] (a private, tightly packed copy)
//! that converts back with [`Canvas::into_frame`]. Pixel-space methods take `i32` coordinates
//! and clip; `*_at` / `*_points` methods take global points and map them through the canvas's
//! bounds, so the same call works on Retina, scaled or cropped frames.

use std::time::SystemTime;

use cu_core::{Frame, PixelFormat, Point, Rect};

use crate::font;
use crate::util::PixelRect;

/// A straight-alpha RGBA colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color {
    /// Red, 0..=255.
    pub r: u8,
    /// Green, 0..=255.
    pub g: u8,
    /// Blue, 0..=255.
    pub b: u8,
    /// Opacity: 0 is invisible, 255 replaces what is underneath. Drawn pixels are opaque.
    pub a: u8,
}

impl Color {
    /// Opaque black.
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    /// Opaque white.
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    /// A saturated red that stands out on typical UI backgrounds.
    pub const RED: Color = Color::rgb(230, 25, 40);
    /// A saturated green.
    pub const GREEN: Color = Color::rgb(30, 170, 70);
    /// A saturated blue.
    pub const BLUE: Color = Color::rgb(20, 110, 240);
    /// A saturated yellow.
    pub const YELLOW: Color = Color::rgb(255, 215, 0);
    /// A saturated magenta.
    pub const MAGENTA: Color = Color::rgb(230, 30, 200);

    /// An opaque colour.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }

    /// A colour with explicit opacity (straight, not premultiplied, alpha).
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }

    /// The same colour with a different opacity.
    pub const fn with_alpha(self, a: u8) -> Color {
        Color { a, ..self }
    }

    /// Black or white, whichever reads better on top of this colour.
    pub fn contrasting(self) -> Color {
        let luma = 299 * self.r as u32 + 587 * self.g as u32 + 114 * self.b as u32;
        if luma > 140_000 {
            Color::BLACK
        } else {
            Color::WHITE
        }
    }
}

/// Distinct, saturated colours that mark overlays cycle through.
pub const MARK_PALETTE: [Color; 10] = [
    Color::rgb(230, 25, 40),
    Color::rgb(20, 110, 240),
    Color::rgb(30, 160, 70),
    Color::rgb(245, 130, 20),
    Color::rgb(145, 40, 190),
    Color::rgb(0, 160, 175),
    Color::rgb(230, 30, 160),
    Color::rgb(130, 95, 20),
    Color::rgb(90, 90, 230),
    Color::rgb(200, 60, 0),
];

/// One entry of a set-of-marks overlay: a region in global points and its label.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    /// The marked region, in global points.
    pub rect: Rect,
    /// Text drawn in the tag, usually a short number the model can refer back to.
    pub label: String,
}

impl Mark {
    /// A mark for `rect` (in points) tagged with `label`.
    pub fn new(rect: Rect, label: impl Into<String>) -> Self {
        Self { rect, label: label.into() }
    }
}

/// `(rect, label)` pairs convert directly, so a list of them maps straight into marks:
/// `pairs.into_iter().map(Mark::from).collect::<Vec<_>>()`.
impl<S: Into<String>> From<(Rect, S)> for Mark {
    fn from((rect, label): (Rect, S)) -> Self {
        Mark::new(rect, label)
    }
}

/// Marks labelled `1`, `2`, … for a list of rectangles in points.
pub fn numbered_marks(rects: &[Rect]) -> Vec<Mark> {
    rects.iter().enumerate().map(|(i, r)| Mark::new(*r, (i + 1).to_string())).collect()
}

/// How [`Canvas::draw_marks`] renders.
#[derive(Debug, Clone, PartialEq)]
pub struct MarkStyle {
    /// Outline thickness in points.
    pub thickness: f64,
    /// Integer font magnification in pixels per font pixel. `None` picks one from the canvas's
    /// pixels-per-point so labels are about 14 points tall.
    pub font_scale: Option<u32>,
    /// Opacity of a tint filled inside each rectangle (0 = outline only).
    pub fill_alpha: u8,
    /// Colours to cycle through. Must not be empty.
    pub palette: Vec<Color>,
}

impl Default for MarkStyle {
    fn default() -> Self {
        Self { thickness: 1.5, font_scale: None, fill_alpha: 0, palette: MARK_PALETTE.to_vec() }
    }
}

/// Outline, hot spot at the top-left. `X` is the border, `.` the fill.
const ARROW: [&str; 17] = [
    "X          ",
    "XX         ",
    "X.X        ",
    "X..X       ",
    "X...X      ",
    "X....X     ",
    "X.....X    ",
    "X......X   ",
    "X.......X  ",
    "X........X ",
    "X.....XXXXX",
    "X..X..X    ",
    "X.X X..X   ",
    "XX  X..X   ",
    "X    X..X  ",
    "     X..X  ",
    "      XX   ",
];

/// A mutable, tightly packed image to draw on.
#[derive(Debug, Clone)]
pub struct Canvas {
    width: u32,
    height: u32,
    format: PixelFormat,
    bounds: Rect,
    data: Vec<u8>,
    captured_at: SystemTime,
    sequence: u64,
}

impl Canvas {
    /// A canvas filled with one colour, covering `bounds` in point space.
    pub fn new(width: u32, height: u32, format: PixelFormat, bounds: Rect, fill: Color) -> Self {
        let px = Self::encode(format, fill);
        let mut data = vec![0u8; width as usize * height as usize * 4];
        for p in data.as_chunks_mut::<4>().0.iter_mut() {
            p.copy_from_slice(&px);
        }
        Self { width, height, format, bounds, data, captured_at: SystemTime::now(), sequence: 0 }
    }

    /// Copy a frame's pixels (dropping any row padding) so they can be drawn on.
    pub fn from_frame(frame: &Frame) -> Self {
        let row = frame.width as usize * 4;
        let mut data = vec![0u8; row * frame.height as usize];
        if row > 0 {
            for (y, out) in data.chunks_exact_mut(row).enumerate() {
                out.copy_from_slice(frame.row(y as u32));
            }
        }
        Self {
            width: frame.width,
            height: frame.height,
            format: frame.format,
            bounds: frame.bounds,
            data,
            captured_at: frame.captured_at,
            sequence: frame.sequence,
        }
    }

    /// Finish drawing. The frame keeps the source's bounds, timestamp and sequence number.
    pub fn into_frame(self) -> Frame {
        Frame {
            width: self.width,
            height: self.height,
            stride: self.width as usize * 4,
            format: self.format,
            bounds: self.bounds,
            data: self.data.into(),
            captured_at: self.captured_at,
            sequence: self.sequence,
        }
    }

    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The region of point space the canvas covers.
    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    /// The raw, tightly packed pixels in the canvas's pixel format.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Horizontal pixels per point.
    pub fn scale_x(&self) -> f64 {
        if self.bounds.width > 0.0 {
            self.width as f64 / self.bounds.width
        } else {
            1.0
        }
    }

    /// Vertical pixels per point.
    pub fn scale_y(&self) -> f64 {
        if self.bounds.height > 0.0 {
            self.height as f64 / self.bounds.height
        } else {
            1.0
        }
    }

    /// The pixel coordinate of a global point (may be outside the canvas).
    pub fn point_to_pixel(&self, p: Point) -> (f64, f64) {
        ((p.x - self.bounds.x) * self.scale_x(), (p.y - self.bounds.y) * self.scale_y())
    }

    #[inline]
    fn encode(format: PixelFormat, c: Color) -> [u8; 4] {
        match format {
            PixelFormat::Rgba8 => [c.r, c.g, c.b, 255],
            PixelFormat::Bgra8 => [c.b, c.g, c.r, 255],
        }
    }

    /// The colour at (`x`, `y`). Panics if out of range.
    pub fn pixel(&self, x: u32, y: u32) -> Color {
        assert!(x < self.width && y < self.height);
        let i = (y as usize * self.width as usize + x as usize) * 4;
        let p = &self.data[i..i + 4];
        match self.format {
            PixelFormat::Rgba8 => Color::rgba(p[0], p[1], p[2], p[3]),
            PixelFormat::Bgra8 => Color::rgba(p[2], p[1], p[0], p[3]),
        }
    }

    /// Set one pixel, blending by the colour's alpha. Out-of-range coordinates are ignored.
    #[inline]
    pub fn set_pixel(&mut self, x: i32, y: i32, color: Color) {
        self.fill_rect(x, y, 1, 1, color);
    }

    /// Clip a rectangle to the canvas; `None` if nothing is left.
    fn clip(&self, x: i64, y: i64, w: i64, h: i64) -> Option<(usize, usize, usize, usize)> {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = x.saturating_add(w).min(self.width as i64);
        let y1 = y.saturating_add(h).min(self.height as i64);
        (x1 > x0 && y1 > y0).then_some((x0 as usize, y0 as usize, x1 as usize, y1 as usize))
    }

    /// Fill a rectangle, blending by the colour's alpha. Clipped to the canvas.
    pub fn fill_rect(&mut self, x: i32, y: i32, width: i32, height: i32, color: Color) {
        self.fill(x as i64, y as i64, width as i64, height as i64, color);
    }

    /// [`Canvas::fill_rect`] in 64-bit coordinates. Every drawing primitive funnels through
    /// here with coordinates clamped by [`lim`], so their arithmetic cannot overflow.
    fn fill(&mut self, x: i64, y: i64, width: i64, height: i64, color: Color) {
        let Some((x0, y0, x1, y1)) = self.clip(x, y, width, height) else { return };
        if color.a == 0 {
            return;
        }
        let px = Self::encode(self.format, color);
        let stride = self.width as usize * 4;
        for row in y0..y1 {
            let line = &mut self.data[row * stride + x0 * 4..row * stride + x1 * 4];
            if color.a == 255 {
                for p in line.as_chunks_mut::<4>().0.iter_mut() {
                    p.copy_from_slice(&px);
                }
            } else {
                let a = color.a as u32;
                for p in line.as_chunks_mut::<4>().0.iter_mut() {
                    for c in 0..3 {
                        // Exact rounding division by 255.
                        let v = px[c] as u32 * a + p[c] as u32 * (255 - a) + 127;
                        p[c] = ((v + (v >> 8) + 1) >> 8) as u8;
                    }
                    p[3] = 255;
                }
            }
        }
    }

    /// Outline a rectangle with a border `thickness` pixels wide drawn inside its edges.
    pub fn stroke_rect(&mut self, x: i32, y: i32, width: i32, height: i32, thickness: i32, color: Color) {
        self.stroke(x as i64, y as i64, width as i64, height as i64, thickness as i64, color);
    }

    fn stroke(&mut self, x: i64, y: i64, width: i64, height: i64, thickness: i64, color: Color) {
        let (x, y, width, height, thickness) = (lim(x), lim(y), lim(width), lim(height), lim(thickness));
        if width <= 0 || height <= 0 || thickness <= 0 {
            return;
        }
        let t = thickness.min((width + 1) / 2).min((height + 1) / 2);
        self.fill(x, y, width, t, color);
        self.fill(x, y + height - t, width, t, color);
        self.fill(x, y + t, t, height - 2 * t, color);
        self.fill(x + width - t, y + t, t, height - 2 * t, color);
    }

    /// The pixel size of `text` at `scale` (see [`Canvas::text`]).
    pub fn text_size(text: &str, scale: u32) -> (u32, u32) {
        font::text_size(text, scale.max(1))
    }

    /// Draw one line of text with its top-left corner at (`x`, `y`), using the embedded 5×7
    /// font magnified `scale` times. Non-ASCII characters render as `?`.
    pub fn text(&mut self, x: i32, y: i32, text: &str, scale: u32, color: Color) {
        self.draw_text(x as i64, y as i64, text, scale, color);
    }

    fn draw_text(&mut self, x: i64, y: i64, text: &str, scale: u32, color: Color) {
        let s = scale.max(1) as i64;
        let (mut cx, y) = (lim(x), lim(y));
        for ch in text.chars() {
            if cx >= self.width as i64 {
                break; // everything further right is clipped anyway
            }
            let glyph = font::glyph(ch);
            for (row, bits) in glyph.iter().enumerate() {
                // Draw horizontal runs rather than single pixels.
                let mut col = 0;
                while col < font::GLYPH_W as i64 {
                    if bits >> (4 - col) & 1 == 1 {
                        let start = col;
                        while col < font::GLYPH_W as i64 && bits >> (4 - col) & 1 == 1 {
                            col += 1;
                        }
                        self.fill(cx + start * s, y + row as i64 * s, (col - start) * s, s, color);
                    } else {
                        col += 1;
                    }
                }
            }
            cx = lim(cx + font::ADVANCE as i64 * s);
        }
    }

    /// Draw `text` on a filled box whose top-left corner is at (`x`, `y`), nudged so the box
    /// stays on the canvas. Returns the box that was drawn.
    pub fn label(
        &mut self,
        x: i32,
        y: i32,
        text: &str,
        scale: u32,
        foreground: Color,
        background: Color,
    ) -> PixelRect {
        self.draw_label(x as i64, y as i64, text, scale, foreground, background)
    }

    fn draw_label(
        &mut self,
        x: i64,
        y: i64,
        text: &str,
        scale: u32,
        foreground: Color,
        background: Color,
    ) -> PixelRect {
        let s = scale.max(1);
        let pad = s as i64;
        let (tw, th) = font::text_size(text, s);
        let (w, h) = (lim(tw as i64 + 2 * pad), lim(th as i64 + 2 * pad));
        let x = lim(x).min(self.width as i64 - w).max(0);
        let y = lim(y).min(self.height as i64 - h).max(0);
        self.fill(x, y, w, h, background);
        self.draw_text(x + pad, y + pad, text, s, foreground);
        let (x1, y1) = ((x + w).min(self.width as i64), (y + h).min(self.height as i64));
        PixelRect::new(x as u32, y as u32, (x1 - x).max(0) as u32, (y1 - y).max(0) as u32)
    }

    /// A plus-shaped marker centred on (`cx`, `cy`) with arms `radius` pixels long, drawn in
    /// `color` over a contrasting halo so it shows on any background.
    pub fn crosshair(&mut self, cx: i32, cy: i32, radius: i32, thickness: i32, color: Color) {
        self.draw_crosshair(cx as i64, cy as i64, radius as i64, thickness as i64, color);
    }

    fn draw_crosshair(&mut self, cx: i64, cy: i64, radius: i64, thickness: i64, color: Color) {
        let (cx, cy) = (lim(cx), lim(cy));
        let t = lim(thickness).max(1);
        let r = lim(radius).max(t);
        let halo = color.contrasting();
        let o = t / 2;
        self.fill(cx - r - 1, cy - o - 1, 2 * r + 2 + t % 2, t + 2, halo);
        self.fill(cx - o - 1, cy - r - 1, t + 2, 2 * r + 2 + t % 2, halo);
        self.fill(cx - r, cy - o, 2 * r + t % 2, t, color);
        self.fill(cx - o, cy - r, t, 2 * r + t % 2, color);
    }

    /// An arrow pointer with its tip at (`x`, `y`), `scale` pixels per bitmap pixel
    /// (the arrow is 11×17 at scale 1), filled with `color` and outlined for contrast.
    pub fn cursor(&mut self, x: i32, y: i32, scale: u32, color: Color) {
        self.draw_cursor(x as i64, y as i64, scale, color);
    }

    fn draw_cursor(&mut self, x: i64, y: i64, scale: u32, color: Color) {
        let s = scale.max(1) as i64;
        let (x, y) = (lim(x), lim(y));
        let outline = color.contrasting();
        for (row, line) in ARROW.iter().enumerate() {
            for (col, ch) in line.bytes().enumerate() {
                let c = match ch {
                    b'X' => outline,
                    b'.' => color,
                    _ => continue,
                };
                self.fill(x + col as i64 * s, y + row as i64 * s, s, s, c);
            }
        }
    }

    fn rect_px(&self, rect: Rect) -> (i64, i64, i64, i64) {
        let (x0, y0) = self.point_to_pixel(rect.origin());
        let (x1, y1) = self.point_to_pixel(Point::new(rect.right(), rect.bottom()));
        let (x0, y0, x1, y1) = (px(x0), px(y0), px(x1), px(y1));
        (x0, y0, (x1 - x0).max(1), (y1 - y0).max(1))
    }

    /// Pixels per point used for lengths given in points: the larger axis, or 1 when the
    /// bounds are degenerate (zero, infinite or NaN).
    fn ppp(&self) -> f64 {
        let s = self.scale_x().max(self.scale_y());
        if s.is_finite() && s > 0.0 {
            s
        } else {
            1.0
        }
    }

    fn px_len(&self, points: f64) -> i64 {
        px(points * self.ppp()).max(1)
    }

    /// Fill a rectangle given in global points.
    pub fn fill_rect_points(&mut self, rect: Rect, color: Color) {
        let (x, y, w, h) = self.rect_px(rect);
        self.fill(x, y, w, h, color);
    }

    /// Outline a rectangle given in global points; `thickness` is in points too.
    pub fn stroke_rect_points(&mut self, rect: Rect, thickness: f64, color: Color) {
        let (x, y, w, h) = self.rect_px(rect);
        let t = self.px_len(thickness);
        self.stroke(x, y, w, h, t, color);
    }

    /// A crosshair at a global point, with arms `radius` points long.
    pub fn crosshair_at(&mut self, p: Point, radius: f64, color: Color) {
        let (x, y) = self.point_to_pixel(p);
        let (r, t) = (self.px_len(radius), self.px_len(1.0));
        self.draw_crosshair(px(x), px(y), r, t, color);
    }

    /// An arrow pointer with its tip at a global point, sized like the system cursor.
    pub fn cursor_at(&mut self, p: Point, color: Color) {
        let (x, y) = self.point_to_pixel(p);
        let s = self.ppp().round().clamp(1.0, 64.0) as u32;
        self.draw_cursor(px(x), px(y), s, color);
    }

    fn auto_font_scale(&self) -> u32 {
        // 7 font pixels → roughly 14 points tall.
        (2.0 * self.ppp()).round().clamp(1.0, 256.0) as u32
    }

    /// Draw a set-of-marks overlay: each mark's rectangle is outlined in a colour from the
    /// palette and tagged with its label just above its top-left corner (or inside, when
    /// there is no room above). Returns each label's box, in order, for hit-testing.
    pub fn draw_marks(&mut self, marks: &[Mark], style: &MarkStyle) -> Vec<PixelRect> {
        assert!(!style.palette.is_empty(), "MarkStyle::palette must not be empty");
        let scale = style.font_scale.unwrap_or_else(|| self.auto_font_scale()).max(1);
        let t = self.px_len(style.thickness);
        // Outlines first so that no label is hidden behind a later rectangle.
        for (i, mark) in marks.iter().enumerate() {
            let color = style.palette[i % style.palette.len()];
            let (x, y, w, h) = self.rect_px(mark.rect);
            if style.fill_alpha > 0 {
                self.fill(x, y, w, h, color.with_alpha(style.fill_alpha));
            }
            self.stroke(x, y, w, h, t, color);
        }
        let mut boxes = Vec::with_capacity(marks.len());
        for (i, mark) in marks.iter().enumerate() {
            let color = style.palette[i % style.palette.len()];
            let (x, y, _, _) = self.rect_px(mark.rect);
            let (_, th) = font::text_size(&mark.label, scale);
            let lh = lim(th as i64 + 2 * scale as i64);
            let ly = if y - lh >= 0 { y - lh } else { y };
            boxes.push(self.draw_label(x, ly, &mark.label, scale, color.contrasting(), color));
        }
        boxes
    }
}

/// Coordinates beyond this are far off any canvas; clamping to it keeps every sum of a few
/// coordinates well inside `i64`.
const LIMIT: i64 = 1 << 40;

#[inline]
fn lim(v: i64) -> i64 {
    v.clamp(-LIMIT, LIMIT)
}

/// Round a pixel coordinate to an integer, mapping NaN to 0 and clamping infinities.
#[inline]
fn px(v: f64) -> i64 {
    lim(v.round() as i64)
}

/// Draw a set-of-marks overlay on a copy of `frame`. See [`Canvas::draw_marks`].
pub fn draw_marks(frame: &Frame, marks: &[Mark], style: &MarkStyle) -> Frame {
    let mut canvas = Canvas::from_frame(frame);
    canvas.draw_marks(marks, style);
    canvas.into_frame()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(w: u32, h: u32, format: PixelFormat) -> Canvas {
        Canvas::new(w, h, format, Rect::new(0.0, 0.0, w as f64, h as f64), Color::WHITE)
    }

    fn art(c: &Canvas, ink: Color) -> Vec<String> {
        (0..c.height())
            .map(|y| (0..c.width()).map(|x| if c.pixel(x, y) == ink { '#' } else { '.' }).collect())
            .collect()
    }

    #[test]
    fn fill_and_stroke_golden() {
        for format in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
            let mut c = canvas(8, 6, format);
            c.stroke_rect(1, 1, 6, 4, 1, Color::RED);
            assert_eq!(
                art(&c, Color::RED),
                ["........", ".######.", ".#....#.", ".#....#.", ".######.", "........"]
            );
            // The stored bytes follow the canvas's format.
            let i = (8 + 1) * 4;
            let want = match format {
                PixelFormat::Rgba8 => [230, 25, 40, 255],
                PixelFormat::Bgra8 => [40, 25, 230, 255],
            };
            assert_eq!(&c.data()[i..i + 4], &want);
        }
    }

    #[test]
    fn drawing_is_clipped_not_panicking() {
        let mut c = canvas(4, 4, PixelFormat::Bgra8);
        c.fill_rect(-10, -10, 12, 12, Color::BLUE);
        c.fill_rect(3, 3, i32::MAX, i32::MAX, Color::RED);
        c.fill_rect(100, 100, 5, 5, Color::RED);
        c.fill_rect(0, 0, -3, 2, Color::RED);
        c.stroke_rect(-5, -5, 100, 100, 3, Color::GREEN);
        c.text(-3, -3, "clip me please", 2, Color::BLACK);
        c.crosshair(0, 0, 10, 3, Color::RED);
        c.cursor(2, 2, 3, Color::BLACK);
        c.set_pixel(-1, 0, Color::RED);
        assert_eq!(art(&canvas(4, 4, PixelFormat::Bgra8), Color::WHITE), ["####"; 4]);
        assert_eq!(c.into_frame().data.len(), 64);
    }

    #[test]
    fn extreme_coordinates_and_sizes_do_not_overflow() {
        // Debug builds check arithmetic overflow, so any unchecked `x + w` here would panic.
        let mut c = canvas(16, 16, PixelFormat::Bgra8);
        let ends = [i32::MIN, i32::MIN + 1, -1, 0, 1, i32::MAX - 1, i32::MAX];
        for &x in &ends {
            for &w in &ends {
                c.fill_rect(x, x, w, w, Color::RED);
                c.stroke_rect(x, x, w, w, w, Color::RED);
                c.stroke_rect(x, 0, w, 16, i32::MAX, Color::RED);
                c.crosshair(x, x, w, w, Color::RED);
                c.cursor(x, w, 3, Color::RED);
                c.label(x, w, "ab", 2, Color::WHITE, Color::BLUE);
                c.text(x, w, "xy", 1, Color::BLACK);
            }
        }
        for scale in [0, 1, 1 << 20, u32::MAX] {
            c.text(0, 0, "big", scale, Color::BLACK);
            c.label(5, 5, "big", scale, Color::WHITE, Color::BLUE);
            c.cursor(3, 3, scale, Color::BLACK);
            let _ = Canvas::text_size(&"x".repeat(1000), scale);
        }
        let weird = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1e300, 1e300, 0.0];
        for &v in &weird {
            let r = Rect::new(v, v, v, v);
            c.fill_rect_points(r, Color::GREEN);
            c.stroke_rect_points(r, v, Color::GREEN);
            c.crosshair_at(Point::new(v, v), v, Color::GREEN);
            c.cursor_at(Point::new(v, v), Color::GREEN);
            let marks = [Mark::new(r, "1"), Mark::new(Rect::new(1.0, 1.0, v, 3.0), "22")];
            let style = MarkStyle { thickness: v, font_scale: Some(u32::MAX), ..MarkStyle::default() };
            c.draw_marks(&marks, &style);
            c.draw_marks(&marks, &MarkStyle::default());
        }
        // A canvas with degenerate bounds still draws.
        let mut d = Canvas::new(8, 8, PixelFormat::Rgba8, Rect::new(0.0, 0.0, f64::NAN, 0.0), Color::WHITE);
        d.draw_marks(&numbered_marks(&[Rect::new(1.0, 1.0, 2.0, 2.0)]), &MarkStyle::default());
    }

    #[test]
    fn alpha_blending_is_exact_at_the_extremes_and_midpoint() {
        let mut c = canvas(3, 1, PixelFormat::Rgba8);
        c.fill_rect(0, 0, 1, 1, Color::rgba(0, 0, 0, 0));
        c.fill_rect(1, 0, 1, 1, Color::rgba(0, 0, 0, 128));
        c.fill_rect(2, 0, 1, 1, Color::rgba(10, 20, 30, 255));
        assert_eq!(c.pixel(0, 0), Color::WHITE);
        assert_eq!(c.pixel(1, 0), Color::rgb(127, 127, 127));
        assert_eq!(c.pixel(2, 0), Color::rgb(10, 20, 30));
        // Blending a colour onto itself never drifts.
        for a in [1u8, 77, 200, 254] {
            let mut c = Canvas::new(1, 1, PixelFormat::Bgra8, Rect::default(), Color::rgb(201, 3, 99));
            c.fill_rect(0, 0, 1, 1, Color::rgba(201, 3, 99, a));
            assert_eq!(c.pixel(0, 0), Color::rgb(201, 3, 99));
        }
    }

    #[test]
    fn text_golden() {
        let mut c = canvas(12, 7, PixelFormat::Bgra8);
        c.text(0, 0, "17", 1, Color::BLACK);
        assert_eq!(
            art(&c, Color::BLACK),
            [
                "..#...#####.",
                ".##.......#.",
                "..#......#..",
                "..#.....#...",
                "..#....#....",
                "..#....#....",
                ".###...#....",
            ]
        );
        // Scale 2 is the same picture with every pixel doubled.
        let mut big = canvas(24, 14, PixelFormat::Bgra8);
        big.text(0, 0, "17", 2, Color::BLACK);
        for y in 0..14 {
            for x in 0..24 {
                assert_eq!(big.pixel(x, y), c.pixel(x / 2, y / 2));
            }
        }
        assert_eq!(Canvas::text_size("17", 2), (22, 14));
    }

    #[test]
    fn label_stays_on_canvas() {
        let mut c = canvas(40, 20, PixelFormat::Bgra8);
        let r = c.label(35, 18, "12", 1, Color::WHITE, Color::BLUE);
        assert_eq!(r, PixelRect::new(27, 11, 13, 9));
        assert_eq!(c.pixel(27, 11), Color::BLUE);
        assert_eq!(c.pixel(39, 19), Color::BLUE);
        assert_eq!(c.pixel(26, 11), Color::WHITE);
        assert!((27..40).any(|x| (11..20).any(|y| c.pixel(x, y) == Color::WHITE)), "label text missing");
    }

    #[test]
    fn crosshair_is_symmetric_and_centred() {
        let mut c = canvas(21, 21, PixelFormat::Bgra8);
        c.crosshair(10, 10, 6, 1, Color::RED);
        assert_eq!(c.pixel(10, 10), Color::RED);
        assert_eq!(c.pixel(4, 10), Color::RED);
        assert_eq!(c.pixel(16, 10), Color::RED);
        assert_eq!(c.pixel(10, 4), Color::RED);
        assert_eq!(c.pixel(10, 16), Color::RED);
        assert_eq!(c.pixel(3, 10), Color::RED.contrasting());
        assert_eq!(c.pixel(10, 9 - 6 - 1), Color::WHITE);
        for y in 0..21 {
            for x in 0..21 {
                assert_eq!(c.pixel(x, y), c.pixel(20 - x, y));
                assert_eq!(c.pixel(x, y), c.pixel(x, 20 - y));
                assert_eq!(c.pixel(x, y), c.pixel(y, x));
            }
        }
    }

    #[test]
    fn cursor_tip_is_the_hot_spot() {
        let mut c = canvas(30, 40, PixelFormat::Bgra8);
        c.cursor(5, 5, 2, Color::BLACK);
        assert_eq!(c.pixel(5, 5), Color::WHITE.contrasting().contrasting()); // outline of a black arrow is white
        assert_eq!(c.pixel(4, 5), Color::WHITE);
        assert_eq!(c.pixel(7, 11), Color::BLACK);
    }

    #[test]
    fn marks_map_points_through_retina_bounds() {
        // 2x canvas covering points (100,50)..(200,100).
        let mut c =
            Canvas::new(200, 100, PixelFormat::Bgra8, Rect::new(100.0, 50.0, 100.0, 50.0), Color::WHITE);
        let marks = numbered_marks(&[Rect::new(120.0, 70.0, 30.0, 20.0), Rect::new(100.0, 50.0, 10.0, 10.0)]);
        assert_eq!(marks[1].label, "2");
        assert_eq!(Mark::from((marks[1].rect, "2")), marks[1]);
        let style = MarkStyle { thickness: 1.0, ..MarkStyle::default() };
        let boxes = c.draw_marks(&marks, &style);
        let (c0, c1) = (MARK_PALETTE[0], MARK_PALETTE[1]);
        // First rect: pixels (40,40)..(100,80), 2 px border.
        assert_eq!(c.pixel(40, 60), c0);
        assert_eq!(c.pixel(41, 60), c0);
        assert_eq!(c.pixel(42, 60), Color::WHITE);
        assert_eq!(c.pixel(99, 79), c0);
        assert_eq!(c.pixel(100, 80), Color::WHITE);
        // Its label sits just above the top-left corner: font scale 4 → 7*4 + 2*4 = 36 px tall.
        assert_eq!(boxes[0], PixelRect::new(40, 4, 28, 36));
        assert_eq!(c.pixel(40, 4), c0);
        // The second rect touches the top edge, so its label goes inside.
        assert_eq!(boxes[1].y, 0);
        assert_eq!(c.pixel(0, 0), c1);

        let f = draw_marks(
            &Canvas::new(8, 8, PixelFormat::Rgba8, Rect::new(0.0, 0.0, 8.0, 8.0), Color::WHITE).into_frame(),
            &marks,
            &style,
        );
        assert_eq!((f.width, f.height), (8, 8));
    }

    #[test]
    fn canvas_round_trips_a_padded_frame() {
        let stride = 5 * 4 + 12;
        let data: Vec<u8> = (0..stride * 3).map(|i| i as u8).collect();
        let mut f = Frame::new(5, 3, stride, PixelFormat::Bgra8, Rect::new(1.0, 2.0, 5.0, 3.0), data);
        f.sequence = 42;
        let g = Canvas::from_frame(&f).into_frame();
        assert_eq!((g.stride, g.sequence, g.bounds, g.captured_at), (20, 42, f.bounds, f.captured_at));
        for y in 0..3 {
            assert_eq!(g.row(y), f.row(y));
        }
        let mut c = Canvas::from_frame(&f);
        c.fill_rect_points(Rect::new(2.0, 3.0, 2.0, 1.0), Color::GREEN);
        c.stroke_rect_points(Rect::new(1.0, 2.0, 5.0, 3.0), 1.0, Color::RED);
        assert_eq!((c.pixel(4, 0), c.pixel(0, 2), c.pixel(1, 1)), (Color::RED, Color::RED, Color::GREEN));
        c.crosshair_at(Point::new(3.0, 3.0), 1.0, Color::BLUE);
        assert_eq!(c.pixel(2, 1), Color::BLUE);
        c.cursor_at(Point::new(1.0, 2.0), Color::BLACK);
        assert_eq!(c.pixel(0, 0), Color::WHITE);
    }

    #[test]
    fn contrast_choice() {
        assert_eq!(Color::WHITE.contrasting(), Color::BLACK);
        assert_eq!(Color::YELLOW.contrasting(), Color::BLACK);
        assert_eq!(Color::BLUE.contrasting(), Color::WHITE);
        assert_eq!(Color::RED.with_alpha(7).a, 7);
    }
}
