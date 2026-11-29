//! Screenshot encoding: downscale a [`Frame`] to fit a size limit and encode it as PNG or JPEG.
//!
//! The encoder is pluggable through [`ImageEncoder`] so a faster implementation (SIMD resize,
//! hardware JPEG) can be injected with [`crate::Server::with_encoder`]. The encoder chooses the
//! output size; the server derives the screenshot→screen coordinate mapping from the size it
//! reports, so any encoder that honours [`EncodeOptions`] keeps clicks accurate.

use std::cell::RefCell;

use cu_core::{Error, Frame, PixelFormat, Result};
use serde::{Deserialize, Serialize};

/// Output image format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    /// Lossless; larger. Best for small UI text.
    Png,
    /// Lossy; typically 3-5x smaller than PNG for screen content, and faster to encode.
    #[default]
    Jpeg,
}

impl ImageFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
        }
    }

    pub fn parse(s: &str) -> Option<ImageFormat> {
        match s.to_ascii_lowercase().as_str() {
            "png" => Some(ImageFormat::Png),
            "jpeg" | "jpg" => Some(ImageFormat::Jpeg),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpeg",
        }
    }
}

/// What the caller wants out of an encode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncodeOptions {
    pub format: ImageFormat,
    /// JPEG quality, 1-100. Ignored for PNG.
    pub quality: u8,
    /// Neither output dimension may exceed these. The aspect ratio is preserved and the image
    /// is never upscaled.
    pub max_width: u32,
    pub max_height: u32,
}

/// An encoded image and its pixel size (after any downscaling).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedImage {
    pub data: Vec<u8>,
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
}

/// Turns frames into compressed images. Implementations must be thread-safe and must report the
/// actual output size in [`EncodedImage`].
pub trait ImageEncoder: Send + Sync {
    fn encode(&self, frame: &Frame, options: &EncodeOptions) -> Result<EncodedImage>;
}

/// The largest size with the frame's aspect ratio that fits `max_w` x `max_h` (never larger
/// than the source, never smaller than 1x1).
pub fn fit_within(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (max_w, max_h) = (max_w.max(1), max_h.max(1));
    if width <= max_w && height <= max_h {
        return (width.max(1), height.max(1));
    }
    let s = (max_w as f64 / width as f64).min(max_h as f64 / height as f64);
    (
        ((width as f64 * s).round() as u32).clamp(1, max_w),
        ((height as f64 * s).round() as u32).clamp(1, max_h),
    )
}

/// Area-average (box filter) downscale of `frame` into packed RGB, `out_w` x `out_h`.
/// When the size is unchanged this is a straight channel swizzle.
pub fn resize_to_rgb(frame: &Frame, out_w: u32, out_h: u32, out: &mut Vec<u8>) {
    let (sw, sh) = (frame.width as usize, frame.height as usize);
    let (ow, oh) = (out_w as usize, out_h as usize);
    out.clear();
    out.resize(ow * oh * 3, 0);
    if sw == 0 || sh == 0 || ow == 0 || oh == 0 {
        return;
    }
    let (ri, bi) = match frame.format {
        PixelFormat::Bgra8 => (2, 0),
        PixelFormat::Rgba8 => (0, 2),
    };
    if ow == sw && oh == sh {
        for y in 0..sh {
            let src = frame.row(y as u32);
            let dst = &mut out[y * ow * 3..(y + 1) * ow * 3];
            for (d, s) in dst.as_chunks_mut::<3>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                d[0] = s[ri];
                d[1] = s[1];
                d[2] = s[bi];
            }
        }
        return;
    }
    if sw == ow * 2 && sh == oh * 2 {
        // Exact 2:1 (a Retina capture scaled to points): average each 2x2 block.
        for oy in 0..oh {
            let (r0, r1) = (frame.row(2 * oy as u32), frame.row(2 * oy as u32 + 1));
            let dst = &mut out[oy * ow * 3..(oy + 1) * ow * 3];
            for ((d, a), b) in
                dst.as_chunks_mut::<3>().0.iter_mut().zip(r0.as_chunks::<8>().0).zip(r1.as_chunks::<8>().0)
            {
                for (c, si) in [(0, ri), (1, 1), (2, bi)] {
                    let s = u16::from(a[si]) + u16::from(a[si + 4]) + u16::from(b[si]) + u16::from(b[si + 4]);
                    d[c] = ((s + 2) >> 2) as u8;
                }
            }
        }
        return;
    }
    // Source column span for each output column (at least one pixel; spans tile the source).
    let xspan: Vec<(usize, usize)> = (0..ow)
        .map(|ox| {
            let x0 = ox * sw / ow;
            let x1 = ((ox + 1) * sw / ow).max(x0 + 1).min(sw);
            (x0, x1)
        })
        .collect();
    let mut acc = vec![0u32; ow * 3];
    for oy in 0..oh {
        let y0 = oy * sh / oh;
        let y1 = ((oy + 1) * sh / oh).max(y0 + 1).min(sh);
        acc.iter_mut().for_each(|a| *a = 0);
        for y in y0..y1 {
            let row = frame.row(y as u32);
            for (ox, &(x0, x1)) in xspan.iter().enumerate() {
                let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                for px in row[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                    r += u32::from(px[ri]);
                    g += u32::from(px[1]);
                    b += u32::from(px[bi]);
                }
                let a = &mut acc[ox * 3..ox * 3 + 3];
                a[0] += r;
                a[1] += g;
                a[2] += b;
            }
        }
        let rows = (y1 - y0) as u32;
        let dst = &mut out[oy * ow * 3..(oy + 1) * ow * 3];
        for (ox, &(x0, x1)) in xspan.iter().enumerate() {
            let n = rows * (x1 - x0) as u32;
            let half = n / 2;
            for c in 0..3 {
                dst[ox * 3 + c] = ((acc[ox * 3 + c] + half) / n) as u8;
            }
        }
    }
}

/// Box-filter downscale plus the `png` (fdeflate "Fast" mode) and `jpeg-encoder` crates.
/// Reuses a per-thread RGB scratch buffer between calls.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultEncoder;

thread_local! {
    static SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

impl ImageEncoder for DefaultEncoder {
    fn encode(&self, frame: &Frame, options: &EncodeOptions) -> Result<EncodedImage> {
        if frame.width == 0 || frame.height == 0 {
            return Err(Error::InvalidArgument("cannot encode an empty frame".into()));
        }
        let (w, h) = fit_within(frame.width, frame.height, options.max_width, options.max_height);
        SCRATCH.with(|cell| {
            let mut rgb = cell.borrow_mut();
            resize_to_rgb(frame, w, h, &mut rgb);
            let data = match options.format {
                ImageFormat::Png => encode_png(&rgb, w, h)?,
                ImageFormat::Jpeg => encode_jpeg(&rgb, w, h, options.quality)?,
            };
            Ok(EncodedImage { data, format: options.format, width: w, height: h })
        })
    }
}

/// The encoder [`crate::Server::new`] uses: [`FastEncoder`] when the `image` feature is on,
/// otherwise [`DefaultEncoder`].
pub fn default_encoder() -> std::sync::Arc<dyn ImageEncoder> {
    #[cfg(feature = "image")]
    {
        std::sync::Arc::new(FastEncoder)
    }
    #[cfg(not(feature = "image"))]
    {
        std::sync::Arc::new(DefaultEncoder)
    }
}

/// `cu-image`'s SIMD, multi-threaded resize and encode (the `image` feature). Keeps one
/// reusable encoder, with its scratch buffers, per thread.
#[cfg(feature = "image")]
#[derive(Debug, Default, Clone, Copy)]
pub struct FastEncoder;

#[cfg(feature = "image")]
thread_local! {
    static FAST: RefCell<cu_image::Encoder> = RefCell::new(cu_image::Encoder::new());
}

#[cfg(feature = "image")]
impl ImageEncoder for FastEncoder {
    fn encode(&self, frame: &Frame, options: &EncodeOptions) -> Result<EncodedImage> {
        if frame.width == 0 || frame.height == 0 {
            return Err(Error::InvalidArgument("cannot encode an empty frame".into()));
        }
        // cu-image fits by longest edge; a non-square limit is rare and goes to the built-in path.
        if options.max_width != options.max_height {
            return DefaultEncoder.encode(frame, options);
        }
        let base = match options.format {
            ImageFormat::Png => cu_image::EncodeOptions::png(),
            ImageFormat::Jpeg => cu_image::EncodeOptions::jpeg(options.quality.clamp(1, 100)),
        };
        let enc = base.with_fit(cu_image::Fit::max_dimension(options.max_width.max(1)));
        FAST.with(|cell| {
            let mut encoder = cell.borrow_mut();
            let out = encoder.encode(frame, &enc)?;
            Ok(EncodedImage {
                data: out.bytes.to_vec(),
                format: options.format,
                width: out.info.width,
                height: out.info.height,
            })
        })
    }
}

fn encode_png(rgb: &[u8], w: u32, h: u32) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(rgb.len() / 4);
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header().map_err(|e| Error::other(format!("png: {e}")))?;
    writer.write_image_data(rgb).map_err(|e| Error::other(format!("png: {e}")))?;
    writer.finish().map_err(|e| Error::other(format!("png: {e}")))?;
    Ok(out)
}

fn encode_jpeg(rgb: &[u8], w: u32, h: u32, quality: u8) -> Result<Vec<u8>> {
    let (w16, h16) = (u16::try_from(w), u16::try_from(h));
    let (Ok(w16), Ok(h16)) = (w16, h16) else {
        return Err(Error::InvalidArgument(format!("{w}x{h} exceeds JPEG's 65535 px limit")));
    };
    let mut out = Vec::with_capacity(rgb.len() / 10);
    let enc = jpeg_encoder::Encoder::new(&mut out, quality.clamp(1, 100));
    enc.encode(rgb, w16, h16, jpeg_encoder::ColorType::Rgb)
        .map_err(|e| Error::other(format!("jpeg: {e}")))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Rect;

    fn frame(w: u32, h: u32, px: [u8; 4]) -> Frame {
        let data: Vec<u8> = (0..w * h).flat_map(|_| px).collect();
        Frame::new(w, h, w as usize * 4, PixelFormat::Bgra8, Rect::new(0.0, 0.0, w as f64, h as f64), data)
    }

    #[test]
    fn fits() {
        assert_eq!(fit_within(2560, 1600, 1280, 1280), (1280, 800));
        assert_eq!(fit_within(1600, 2560, 1280, 1280), (800, 1280));
        assert_eq!(fit_within(800, 600, 1280, 1280), (800, 600));
        assert_eq!(fit_within(10000, 1, 100, 100), (100, 1));
    }

    #[test]
    fn resize_averages_and_swizzles() {
        // 2x2 BGRA: blue, red / red, blue -> 1x1 average.
        let data = [255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255, 255, 0, 0, 255];
        let f = Frame::new(2, 2, 8, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 1.0, 1.0), data.to_vec());
        let mut out = Vec::new();
        resize_to_rgb(&f, 1, 1, &mut out);
        assert_eq!(out, [128, 0, 128]);
        resize_to_rgb(&f, 2, 2, &mut out);
        assert_eq!(&out[..6], &[0, 0, 255, 255, 0, 0]);
        // Padded stride is honoured.
        let mut padded = vec![0u8; 2 * 12];
        padded[..4].copy_from_slice(&[1, 2, 3, 255]);
        padded[12..16].copy_from_slice(&[1, 2, 3, 255]);
        let f = Frame::new(1, 2, 12, PixelFormat::Rgba8, Rect::new(0.0, 0.0, 1.0, 2.0), padded);
        resize_to_rgb(&f, 1, 2, &mut out);
        assert_eq!(out, [1, 2, 3, 1, 2, 3]);
    }

    /// Reference box average, for checking the fast paths.
    fn naive(frame: &Frame, ow: usize, oh: usize) -> Vec<u8> {
        let (sw, sh) = (frame.width as usize, frame.height as usize);
        let mut out = Vec::new();
        for oy in 0..oh {
            for ox in 0..ow {
                let (x0, x1) = (ox * sw / ow, ((ox + 1) * sw / ow).max(ox * sw / ow + 1));
                let (y0, y1) = (oy * sh / oh, ((oy + 1) * sh / oh).max(oy * sh / oh + 1));
                let n = ((x1 - x0) * (y1 - y0)) as u32;
                let mut acc = [0u32; 3];
                for y in y0..y1 {
                    for x in x0..x1 {
                        let p = frame.rgba(x as u32, y as u32);
                        (0..3).for_each(|c| acc[c] += u32::from(p[c]));
                    }
                }
                out.extend(acc.iter().map(|a| ((a + n / 2) / n) as u8));
            }
        }
        out
    }

    #[test]
    fn fast_paths_match_reference() {
        let f = cu_core::mock::MockComputer::test_pattern(64, 40, Rect::new(0.0, 0.0, 32.0, 20.0));
        let mut out = Vec::new();
        for (w, h) in [(32, 20), (24, 15), (64, 40), (7, 3)] {
            resize_to_rgb(&f, w, h, &mut out);
            assert_eq!(out, naive(&f, w as usize, h as usize), "{w}x{h}");
        }
    }

    #[test]
    fn encodes_png_and_jpeg() {
        let f = frame(64, 40, [10, 20, 30, 255]);
        let opts = EncodeOptions { format: ImageFormat::Png, quality: 80, max_width: 32, max_height: 32 };
        let img = DefaultEncoder.encode(&f, &opts).unwrap();
        assert_eq!((img.width, img.height), (32, 20));
        assert_eq!(&img.data[..8], b"\x89PNG\r\n\x1a\n");
        let img = DefaultEncoder.encode(&f, &EncodeOptions { format: ImageFormat::Jpeg, ..opts }).unwrap();
        assert_eq!(&img.data[..2], &[0xFF, 0xD8]);
        assert_eq!(img.format.mime_type(), "image/jpeg");
    }
}
