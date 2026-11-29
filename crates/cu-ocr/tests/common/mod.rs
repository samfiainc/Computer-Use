//! Renders known text into an in-memory bitmap with CoreGraphics + CoreText, producing a
//! `Frame` and the exact box (global points) of every label. No screen capture involved.
#![allow(dead_code)]

use std::ffi::c_void;

use cu_core::{Frame, PixelFormat, Rect};
use objc2_core_foundation::CFAttributedString;
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType, CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGColorSpace, CGContext, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_core_text::{kCTFontAttributeName, CTFont, CTLine};

/// Text to draw at a top-left position (points, relative to the frame's bounds origin).
#[derive(Clone, Debug)]
pub struct Label {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub size: f64,
}

pub fn label(text: &str, x: f64, y: f64, size: f64) -> Label {
    Label { text: text.into(), x, y, size }
}

/// Filled or stroked rectangle in points (relative to the bounds origin).
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    pub rect: Rect,
    /// Grey level 0.0 (black) ..= 1.0 (white).
    pub gray: f64,
    pub filled: bool,
}

/// Where each label ended up.
#[derive(Clone, Debug)]
pub struct Placed {
    pub text: String,
    /// Typographic box (ascent + descent) in global points.
    pub bounds: Rect,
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
        CGContext::set_rgb_fill_color(c, 1.0, 1.0, 1.0, 1.0);
        CGContext::fill_rect(c, CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as CGFloat, h as CGFloat)));
        CGContext::scale_ctm(c, self.scale, self.scale);

        let flip = |y_top: f64, height: f64| self.height_pt - y_top - height;
        for s in shapes {
            let r = CGRect::new(
                CGPoint::new(s.rect.x, flip(s.rect.y, s.rect.height)),
                CGSize::new(s.rect.width, s.rect.height),
            );
            if s.filled {
                CGContext::set_rgb_fill_color(c, s.gray, s.gray, s.gray, 1.0);
                CGContext::fill_rect(c, r);
            } else {
                CGContext::set_rgb_stroke_color(c, s.gray, s.gray, s.gray, 1.0);
                CGContext::stroke_rect_with_width(c, r, 1.5);
            }
        }

        let mut placed = Vec::new();
        for l in labels {
            let line = ct_line(&l.text, l.size);
            let (mut ascent, mut descent) = (0.0, 0.0);
            // SAFETY: valid out-pointers; `line` is a live CTLine.
            let width = unsafe { line.typographic_bounds(&mut ascent, &mut descent, std::ptr::null_mut()) };
            let baseline = self.height_pt - l.y - ascent;
            CGContext::set_text_position(c, l.x, baseline);
            // SAFETY: drawing a live line into a live context.
            unsafe { line.draw(&ctx) };
            let gx = self.origin.0 + l.x;
            let gy = self.origin.1 + l.y;
            let bounds = Rect::new(gx, gy, width, ascent + descent);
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
            placed.push(Placed { text: l.text.clone(), bounds, words });
        }
        drop(ctx);
        let bounds = Rect::new(self.origin.0, self.origin.1, self.width_pt, self.height_pt);
        let mut frame = Frame::new(w as u32, h as u32, stride, self.format, bounds, data);
        frame.sequence = 0;
        (frame, placed)
    }
}

fn ct_line(text: &str, size: f64) -> CFRetained<CTLine> {
    let name = CFString::from_static_str("Helvetica");
    // SAFETY: valid font name; null matrix means identity.
    let font = unsafe { CTFont::with_name(&name, size, std::ptr::null()) };
    let key: &CFString = unsafe { kCTFontAttributeName };
    let value: &CFType = &font;
    let attrs = CFDictionary::<CFString, CFType>::from_slices(&[key], &[value]);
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
