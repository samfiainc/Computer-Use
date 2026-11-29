//! Frame codecs backed by `cu-image` (feature `image-codecs`).

use cu_core::{Frame, PixelFormat};
use cu_image::{EncodeOptions, Format};

use super::{FrameEncoder, RawImage};
use crate::error::{RecordError, Result};

/// A lossless codec from `cu-image`: [`png`](Self::png), [`qoi`](Self::qoi), or
/// [`webp`](Self::webp).
///
/// Unlike the built-in codecs, these store pixels in each format's canonical RGBA order, so
/// the blobs are ordinary image files (`frames/<hash>.png` opens in any viewer) and frames
/// captured as BGRA are converted on the way in and back out.
///
/// Readers need the codec registered to decode what it wrote:
///
/// ```
/// use std::sync::Arc;
/// use cu_record::{Codecs, ImageEncoder};
///
/// let mut codecs = Codecs::default();
/// codecs.register(Arc::new(ImageEncoder::png()));
/// // Trajectory::open_with(path, codecs)
/// ```
#[derive(Debug, Clone, Copy)]
pub struct ImageEncoder {
    name: &'static str,
    extension: &'static str,
    options: EncodeOptions,
}

impl ImageEncoder {
    fn new(name: &'static str, extension: &'static str, format: Format) -> Self {
        // Alpha is kept so the round trip is exact whatever the capture backend put there.
        let options = EncodeOptions { format, keep_alpha: true, fit: None, ..EncodeOptions::default() };
        ImageEncoder { name, extension, options }
    }

    /// PNG with `cu-image`'s fast multi-threaded deflate. Codec name `png`.
    pub fn png() -> Self {
        Self::new("png", "png", Format::Png)
    }

    /// `cu-image`'s multi-threaded QOI in RGBA order. Codec name `qoi-rgba` (the built-in
    /// `qoi` codec stores bytes in captured order, so the two are not interchangeable).
    pub fn qoi() -> Self {
        Self::new("qoi-rgba", "rqoi", Format::Qoi)
    }

    /// Lossless WebP: the smallest files, the slowest encoder. Codec name `webp`.
    pub fn webp() -> Self {
        Self::new("webp", "webp", Format::WebP)
    }

    /// Encode on the calling thread only (the recorder already encodes frames on a pool).
    pub fn single_threaded(mut self) -> Self {
        self.options.parallel = false;
        self
    }
}

impl FrameEncoder for ImageEncoder {
    fn name(&self) -> &str {
        self.name
    }

    fn extension(&self) -> &str {
        self.extension
    }

    fn encode(&self, frame: &Frame, out: &mut Vec<u8>) -> Result<()> {
        let bytes = cu_image::encode(frame, &self.options)
            .map_err(|e| RecordError::InvalidArgument(format!("{} encode: {e}", self.name)))?;
        out.extend_from_slice(&bytes);
        Ok(())
    }

    /// Decodes to RGBA order; use [`decode_as`](FrameEncoder::decode_as) for the captured order.
    fn decode(&self, bytes: &[u8]) -> Result<RawImage> {
        self.decode_rgba(bytes, cu_image::decode::DEFAULT_MAX_PIXELS)
    }

    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        let be = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
        match self.options.format {
            Format::Png if bytes.get(..8)? == b"\x89PNG\r\n\x1a\n" && bytes.get(12..16)? == b"IHDR" => {
                Some((be(16)?, be(20)?))
            }
            Format::Qoi if bytes.get(..4)? == b"qoif" => Some((be(4)?, be(8)?)),
            _ => None,
        }
    }

    fn decode_as(&self, bytes: &[u8], format: PixelFormat) -> Result<RawImage> {
        self.decode_limited(bytes, format, cu_image::decode::DEFAULT_MAX_PIXELS)
    }

    /// `cu-image` checks the header's dimensions against `max_pixels` before allocating, for
    /// every format — WebP included, whose size [`dimensions`](FrameEncoder::dimensions)
    /// does not parse.
    fn decode_limited(&self, bytes: &[u8], format: PixelFormat, max_pixels: u64) -> Result<RawImage> {
        let mut img = self.decode_rgba(bytes, max_pixels)?;
        if format == PixelFormat::Bgra8 {
            cu_image::convert::swap_rb_in_place(&mut img.data);
        }
        Ok(img)
    }
}

impl ImageEncoder {
    fn decode_rgba(&self, bytes: &[u8], max_pixels: u64) -> Result<RawImage> {
        let f = cu_image::decode::decode_with_limit(bytes, max_pixels)
            .map_err(|e| RecordError::Corrupt(format!("{}: {e}", self.name)))?;
        let mut data = Vec::with_capacity(f.width as usize * f.height as usize * 4);
        for y in 0..f.height {
            data.extend_from_slice(f.row(y));
        }
        Ok(RawImage { width: f.width, height: f.height, data })
    }
}
