//! Decoding PNG, JPEG, QOI and WebP back into frames, for tests and tooling.
//!
//! Every decoder checks the image's dimensions against a pixel budget *before* allocating
//! the output, so a few bytes of hostile header cannot make it reserve gigabytes, and
//! malformed input of any kind returns [`Error::InvalidArgument`] rather than panicking.

use cu_core::{Error, Frame, PixelFormat, Rect, Result};

use crate::convert;
use crate::encode::{qoi, Format};

/// Guess the format from the file's magic bytes.
pub fn sniff(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some(Format::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if bytes.starts_with(qoi::MAGIC) {
        Some(Format::Qoi)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(Format::WebP)
    } else {
        None
    }
}

fn invalid(what: &str, e: impl std::fmt::Display) -> Error {
    Error::InvalidArgument(format!("invalid {what}: {e}"))
}

/// Decoded images with more pixels than this are rejected by [`decode`]: 64 megapixels, room
/// for two 8K displays side by side (256 MiB of RGBA). Use [`decode_with_limit`] for more.
pub const DEFAULT_MAX_PIXELS: u64 = 64 * 1024 * 1024;

fn check_size(what: &str, width: u64, height: u64, max_pixels: u64) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(invalid(what, "zero-sized image"));
    }
    if width.saturating_mul(height) > max_pixels {
        return Err(Error::InvalidArgument(format!(
            "{what} is {width}x{height}, more than the {max_pixels}-pixel decode limit"
        )));
    }
    Ok(())
}

fn decode_png(bytes: &[u8], max_pixels: u64) -> Result<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    // Palette, low bit depths and 16-bit samples all become plain 8-bit channels.
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| invalid("PNG", e))?;
    let (w, h) = (reader.info().width, reader.info().height);
    check_size("PNG", w as u64, h as u64, max_pixels)?;
    let size = reader.output_buffer_size().ok_or_else(|| invalid("PNG", "image too large"))?;
    let mut buf = vec![0u8; size];
    let info = reader.next_frame(&mut buf).map_err(|e| invalid("PNG", e))?;
    let n = info.width as usize * info.height as usize;
    let mut rgba = vec![0u8; n * 4];
    match info.color_type {
        png::ColorType::Rgba => rgba.copy_from_slice(&buf[..n * 4]),
        png::ColorType::Rgb => convert::rgb_to_rgba(&buf[..n * 3], &mut rgba),
        png::ColorType::Grayscale => {
            for (o, &g) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(&buf[..n]) {
                o.copy_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for (o, g) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(buf[..n * 2].as_chunks::<2>().0.iter()) {
                o.copy_from_slice(&[g[0], g[0], g[0], g[1]]);
            }
        }
        png::ColorType::Indexed => return Err(invalid("PNG", "palette was not expanded")),
    }
    Ok((info.width, info.height, rgba))
}

fn decode_jpeg(bytes: &[u8], max_pixels: u64) -> Result<(u32, u32, Vec<u8>)> {
    use zune_jpeg::zune_core::{colorspace::ColorSpace, options::DecoderOptions};
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(bytes), options);
    decoder.decode_headers().map_err(|e| invalid("JPEG", e))?;
    let info = decoder.info().ok_or_else(|| invalid("JPEG", "missing header"))?;
    check_size("JPEG", info.width as u64, info.height as u64, max_pixels)?;
    let rgba = decoder.decode().map_err(|e| invalid("JPEG", e))?;
    Ok((info.width as u32, info.height as u32, rgba))
}

fn decode_webp(bytes: &[u8], max_pixels: u64) -> Result<(u32, u32, Vec<u8>)> {
    let mut decoder =
        image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).map_err(|e| invalid("WebP", e))?;
    let (w, h) = decoder.dimensions();
    check_size("WebP", w as u64, h as u64, max_pixels)?;
    let n = w as usize * h as usize;
    let size = decoder.output_buffer_size().ok_or_else(|| invalid("WebP", "image too large"))?;
    let mut buf = vec![0u8; size];
    decoder.read_image(&mut buf).map_err(|e| invalid("WebP", e))?;
    if decoder.has_alpha() {
        Ok((w, h, buf))
    } else {
        let mut rgba = vec![0u8; n * 4];
        convert::rgb_to_rgba(&buf[..n * 3], &mut rgba);
        Ok((w, h, rgba))
    }
}

/// Decode an image file into an RGBA frame. The format is detected from the content.
///
/// The frame's `bounds` are `(0, 0, width, height)` — one pixel per point — since a file
/// carries no screen position; set `bounds` yourself if you know better.
///
/// Images over [`DEFAULT_MAX_PIXELS`] are rejected; see [`decode_with_limit`].
pub fn decode(bytes: &[u8]) -> Result<Frame> {
    decode_with_limit(bytes, DEFAULT_MAX_PIXELS)
}

/// Like [`decode`], rejecting images with more than `max_pixels` pixels before any pixel
/// buffer is allocated.
pub fn decode_with_limit(bytes: &[u8], max_pixels: u64) -> Result<Frame> {
    let format = sniff(bytes).ok_or_else(|| Error::InvalidArgument("unrecognised image format".into()))?;
    let (w, h, rgba) = match format {
        Format::Png => decode_png(bytes, max_pixels)?,
        Format::Jpeg => decode_jpeg(bytes, max_pixels)?,
        Format::Qoi => qoi::decode(bytes, max_pixels)?,
        Format::WebP => decode_webp(bytes, max_pixels)?,
    };
    if rgba.len() != w as usize * h as usize * 4 {
        return Err(Error::other("decoder returned an unexpected buffer size"));
    }
    Ok(Frame::new(w, h, w as usize * 4, PixelFormat::Rgba8, Rect::new(0.0, 0.0, w as f64, h as f64), rgba))
}

/// Like [`decode`], converting to the requested pixel format.
pub fn decode_as(bytes: &[u8], format: PixelFormat) -> Result<Frame> {
    Ok(convert::to_format(&decode(bytes)?, format))
}
