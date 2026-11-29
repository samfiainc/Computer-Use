//! Renders known text into an in-memory bitmap with CoreGraphics + CoreText, producing a
//! `Frame` and the exact box (global points) of every label. No screen capture involved.
#![allow(dead_code)]

pub mod corpus;
pub mod metrics;

use std::ffi::c_void;

use cu_core::{Frame, PixelFormat, Point, Rect};
use objc2_core_foundation::CFAttributedString;
use objc2_core_foundation::{
    kCFBooleanTrue, CFDictionary, CFRetained, CFString, CFType, CGFloat, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_core_text::{
    kCTFontAttributeName, kCTForegroundColorFromContextAttributeName, CTFont, CTFontUIFontType, CTLine,
};

pub type Rgb = [f64; 3];
pub const BLACK: Rgb = [0.0, 0.0, 0.0];
pub const WHITE: Rgb = [1.0, 1.0, 1.0];

/// `0xRRGGBB` as an [`Rgb`].
pub const fn hex(c: u32) -> Rgb {
    [((c >> 16) & 255) as f64 / 255.0, ((c >> 8) & 255) as f64 / 255.0, (c & 255) as f64 / 255.0]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Font {
    Helvetica,
    /// The system UI font (San Francisco).
    System,
    /// The emphasized (bold) system UI font.
    Bold,
    /// Menlo.
    Mono,
}

/// Text to draw at a top-left position (points, relative to the frame's bounds origin).
#[derive(Clone, Debug)]
pub struct Label {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub size: f64,
    pub font: Font,
    pub color: Rgb,
    /// Clockwise rotation on screen about the label's top-left corner, in degrees.
    pub rotation: f64,
    /// Free-form tag for aggregating accuracy (font size, theme, ...).
    pub group: &'static str,
}

/// Black Helvetica at `size` points.
pub fn label(text: &str, x: f64, y: f64, size: f64) -> Label {
    Label { text: text.into(), x, y, size, font: Font::Helvetica, color: BLACK, rotation: 0.0, group: "" }
}

impl Label {
    pub fn font(mut self, font: Font) -> Self {
        self.font = font;
        self
    }

    pub fn color(mut self, color: Rgb) -> Self {
        self.color = color;
        self
    }

    pub fn rotated(mut self, degrees: f64) -> Self {
        self.rotation = degrees;
        self
    }

    pub fn group(mut self, group: &'static str) -> Self {
        self.group = group;
        self
    }
}

/// Filled or stroked rectangle in points (relative to the bounds origin).
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub rect: Rect,
    pub rgb: Rgb,
    pub filled: bool,
}

impl Shape {
    pub fn fill(rect: Rect, rgb: Rgb) -> Self {
        Self { rect, rgb, filled: true }
    }

    /// A grey rectangle; `gray` is 0.0 (black) ..= 1.0 (white).
    pub fn gray(rect: Rect, gray: f64, filled: bool) -> Self {
        Self { rect, rgb: [gray; 3], filled }
    }
}

/// Where each label ended up.
#[derive(Clone, Debug)]
pub struct Placed {
    pub text: String,
    /// Typographic box (ascent + descent) in global points; for rotated labels the
    /// axis-aligned box around [`Placed::quad`].
    pub bounds: Rect,
    /// Tight box around the drawn glyphs' ink, global points (equals `bounds` when rotated).
    pub ink: Rect,
    /// Corners of the typographic box: top-left, top-right, bottom-right, bottom-left.
    pub quad: [Point; 4],
    pub group: &'static str,
    pub size: f64,
    /// Box of each whitespace-separated word, global points.
    pub words: Vec<(String, Rect)>,
}

pub struct Canvas {
    pub width_pt: f64,
    pub height_pt: f64,
    pub scale: f64,
    pub origin: (f64, f64),
    pub format: PixelFormat,
    /// Extra bytes at the end of every row.
    pub row_padding: usize,
    pub background: Rgb,
}

impl Canvas {
    pub fn retina(width_pt: f64, height_pt: f64) -> Self {
        Self {
            width_pt,
            height_pt,
            scale: 2.0,
            origin: (0.0, 0.0),
            format: PixelFormat::Bgra8,
            row_padding: 0,
            background: WHITE,
        }
    }

    pub fn render(&self, labels: &[Label], shapes: &[Shape]) -> (Frame, Vec<Placed>) {
        let w = (self.width_pt * self.scale).round() as usize;
        let h = (self.height_pt * self.scale).round() as usize;
        let stride = w * 4 + self.row_padding;
        let mut data = vec![0u8; stride * h];
        let info = match self.format {
            PixelFormat::Bgra8 => {
                CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0
            }
            PixelFormat::Rgba8 => {
                CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::OrderDefault.0
            }
        };
        let space = CGColorSpace::new_device_rgb().expect("colour space");
        // SAFETY: `data` outlives the context (dropped at the end of this function) and holds
        // `h` rows of `stride` bytes.
        let ctx = unsafe {
            CGBitmapContextCreate(data.as_mut_ptr().cast::<c_void>(), w, h, 8, stride, Some(&space), info)
        }
        .expect("bitmap context");
        let c = Some(&*ctx);
        let [r, g, b] = self.background;
        CGContext::set_rgb_fill_color(c, r, g, b, 1.0);
        CGContext::fill_rect(c, CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as CGFloat, h as CGFloat)));
        CGContext::scale_ctm(c, self.scale, self.scale);

        let flip = |y_top: f64, height: f64| self.height_pt - y_top - height;
        for s in shapes {
            let r = CGRect::new(
                CGPoint::new(s.rect.x, flip(s.rect.y, s.rect.height)),
                CGSize::new(s.rect.width, s.rect.height),
            );
            let [cr, cg, cb] = s.rgb;
            if s.filled {
                CGContext::set_rgb_fill_color(c, cr, cg, cb, 1.0);
                CGContext::fill_rect(c, r);
            } else {
                CGContext::set_rgb_stroke_color(c, cr, cg, cb, 1.0);
                CGContext::stroke_rect_with_width(c, r, 1.5);
            }
        }

        let mut placed = Vec::new();
        for l in labels {
            let line = ct_line(&l.text, l.size, l.font);
            let (mut ascent, mut descent) = (0.0, 0.0);
            // SAFETY: valid out-pointers; `line` is a live CTLine.
            let width = unsafe { line.typographic_bounds(&mut ascent, &mut descent, std::ptr::null_mut()) };
            let [r, g, b] = l.color;
            CGContext::set_rgb_fill_color(c, r, g, b, 1.0);
            let gx = self.origin.0 + l.x;
            let gy = self.origin.1 + l.y;
            let height = ascent + descent;
            let (bounds, ink, quad);
            if l.rotation == 0.0 {
                let baseline = self.height_pt - l.y - ascent;
                CGContext::set_text_position(c, l.x, baseline);
                // SAFETY: a live line and context; the text position was just set.
                let ib = unsafe { line.image_bounds(Some(&ctx)) };
                // SAFETY: drawing a live line into a live context.
                unsafe { line.draw(&ctx) };
                bounds = Rect::new(gx, gy, width, height);
                ink = Rect::new(
                    self.origin.0 + ib.origin.x,
                    self.origin.1 + self.height_pt - ib.origin.y - ib.size.height,
                    ib.size.width,
                    ib.size.height,
                );
                quad = [
                    Point::new(gx, gy),
                    Point::new(gx + width, gy),
                    Point::new(gx + width, gy + height),
                    Point::new(gx, gy + height),
                ];
            } else {
                // Rotate about the label's top-left corner. CoreGraphics is y-up, so a
                // clockwise rotation on screen is a negative angle there.
                let rad = l.rotation.to_radians();
                CGContext::save_g_state(c);
                CGContext::translate_ctm(c, l.x, self.height_pt - l.y);
                CGContext::rotate_ctm(c, -rad);
                CGContext::set_text_position(c, 0.0, -ascent);
                // SAFETY: drawing a live line into a live context.
                unsafe { line.draw(&ctx) };
                CGContext::restore_g_state(c);
                let (sin, cos) = rad.sin_cos();
                let at = |u: f64, v: f64| Point::new(gx + u * cos - v * sin, gy + u * sin + v * cos);
                quad = [at(0.0, 0.0), at(width, 0.0), at(width, height), at(0.0, height)];
                let (x0, x1) = quad.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.x), b.max(p.x)));
                let (y0, y1) = quad.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.y), b.max(p.y)));
                bounds = Rect::new(x0, y0, x1 - x0, y1 - y0);
                ink = bounds;
            }
            let mut words = Vec::new();
            let mut utf16 = 0isize;
            let mut start: Option<isize> = None;
            let mut start_byte = 0;
            for (b, ch) in l.text.char_indices().chain(std::iter::once((l.text.len(), ' '))) {
                if ch.is_whitespace() {
                    if let Some(s) = start.take() {
                        // SAFETY: indices are within the line's string.
                        let (x0, x1) = unsafe {
                            (
                                line.offset_for_string_index(s, std::ptr::null_mut()),
                                line.offset_for_string_index(utf16, std::ptr::null_mut()),
                            )
                        };
                        words.push((
                            l.text[start_byte..b].to_string(),
                            Rect::new(gx + x0, gy, x1 - x0, ascent + descent),
                        ));
                    }
                } else if start.is_none() {
                    start = Some(utf16);
                    start_byte = b;
                }
                utf16 += ch.len_utf16() as isize;
            }
            placed.push(Placed {
                text: l.text.clone(),
                bounds,
                ink,
                quad,
                group: l.group,
                size: l.size,
                words,
            });
        }
        drop(ctx);
        let bounds = Rect::new(self.origin.0, self.origin.1, self.width_pt, self.height_pt);
        let mut frame = Frame::new(w as u32, h as u32, stride, self.format, bounds, data);
        frame.sequence = 0;
        (frame, placed)
    }
}

fn ct_line(text: &str, size: f64, font: Font) -> CFRetained<CTLine> {
    let named = |name: &'static str| {
        // SAFETY: valid font name; null matrix means identity.
        unsafe { CTFont::with_name(&CFString::from_static_str(name), size, std::ptr::null()) }
    };
    let ui = |kind: CTFontUIFontType| {
        // SAFETY: a valid UI font selector; no language override.
        unsafe { CTFont::new_ui_font_for_language(kind, size, None) }.unwrap_or_else(|| named("Helvetica"))
    };
    let font = match font {
        Font::Helvetica => named("Helvetica"),
        Font::System => ui(CTFontUIFontType::System),
        Font::Bold => ui(CTFontUIFontType::EmphasizedSystem),
        Font::Mono => named("Menlo"),
    };
    // SAFETY: framework constants.
    let (font_key, color_key): (&CFString, &CFString) =
        unsafe { (kCTFontAttributeName, kCTForegroundColorFromContextAttributeName) };
    let yes: &CFType = unsafe { kCFBooleanTrue }.expect("kCFBooleanTrue");
    let font_value: &CFType = &font;
    // Colour comes from the context's fill colour at draw time.
    let attrs = CFDictionary::<CFString, CFType>::from_slices(&[font_key, color_key], &[font_value, yes]);
    let string = CFString::from_str(text);
    // SAFETY: valid string and a dictionary of CoreText attributes.
    let attributed = unsafe { CFAttributedString::new(None, Some(&string), Some(attrs.as_opaque())) }
        .expect("attributed string");
    // SAFETY: valid attributed string.
    unsafe { CTLine::with_attributed_string(&attributed) }
}

/// Intersection over union of two rects.
pub fn iou(a: &Rect, b: &Rect) -> f64 {
    let i = a.intersection(b).map_or(0.0, |r| r.area());
    let u = a.area() + b.area() - i;
    if u > 0.0 {
        i / u
    } else {
        0.0
    }
}
