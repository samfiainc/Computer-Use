//! Pluggable lossless frame codecs.
//!
//! Frames are stored once per unique content hash, encoded by a [`FrameEncoder`]. The default is
//! [`QoiEncoder`] (the "Quite OK Image" format, implemented here): lossless, single pass, a few
//! hundred MB/s, typically 3-10x smaller than raw for UI screenshots. [`RawEncoder`] stores the
//! pixels untouched for maximum speed. Readers find the codec by the name stored with each blob,
//! so register custom codecs in a [`Codecs`] registry when opening trajectories they wrote.
//!
//! With the `image-codecs` feature, `ImageEncoder` adds the `cu-image` encoders: real PNG files
//! (viewable as they sit in a directory trajectory), multi-threaded QOI, and lossless WebP.

#[cfg(feature = "image-codecs")]
mod image;
mod png;
mod qoi;

use std::collections::HashMap;
use std::sync::Arc;

use cu_core::Frame;

#[cfg(feature = "image-codecs")]
pub use self::image::ImageEncoder;
pub use self::png::encode_png_rgba;
pub use self::qoi::QoiEncoder;
use crate::error::{RecordError, Result};

/// Decoded pixels: tightly packed, 4 bytes per pixel, in the byte order they were encoded in.
/// The pixel format (BGRA vs RGBA) is carried by the referencing [`FrameRef`](crate::FrameRef).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// A lossless frame codec.
///
/// Implementations must be deterministic and round-trip exactly: `decode(encode(f))` must
/// reproduce `f`'s visible pixels byte for byte (row padding dropped).
pub trait FrameEncoder: Send + Sync {
    /// Stable identifier written with every blob, e.g. `"qoi"`. Must be unique per codec.
    fn name(&self) -> &str;

    /// File extension (without dot) for blobs in directory trajectories.
    fn extension(&self) -> &str {
        self.name()
    }

    /// Append the encoded frame to `out`.
    fn encode(&self, frame: &Frame, out: &mut Vec<u8>) -> Result<()>;

    /// Decode bytes produced by [`encode`](Self::encode).
    fn decode(&self, bytes: &[u8]) -> Result<RawImage>;

    /// The dimensions an encoded blob claims, read from its header without decoding. Readers
    /// use this to refuse oversized or mismatched blobs *before* any pixel buffer is allocated
    /// (a few bytes of hostile header can otherwise demand gigabytes). `None` when the codec
    /// cannot tell cheaply; the size limit is then enforced after decoding.
    fn dimensions(&self, _bytes: &[u8]) -> Option<(u32, u32)> {
        None
    }

    /// Decode into the byte order of `format`. Codecs that store pixels in the order they were
    /// captured (all built-in ones) ignore `format`; codecs that store a canonical order (e.g.
    /// a real RGBA PNG) convert here.
    fn decode_as(&self, bytes: &[u8], _format: cu_core::PixelFormat) -> Result<RawImage> {
        self.decode(bytes)
    }

    /// [`decode_as`](Self::decode_as), refusing images of more than `max_pixels` pixels
    /// before allocating them. [`Codecs::decode_checked`] calls this with its limit. The
    /// default ignores the limit, which is safe for codecs whose
    /// [`dimensions`](Self::dimensions) always answers (the limit is checked against it
    /// first); codecs that cannot read their dimensions cheaply should override it.
    fn decode_limited(
        &self,
        bytes: &[u8],
        format: cu_core::PixelFormat,
        max_pixels: u64,
    ) -> Result<RawImage> {
        let _ = max_pixels;
        self.decode_as(bytes, format)
    }
}

/// Uncompressed storage: an 8-byte header (`width`, `height` little-endian) plus tight pixels.
#[derive(Debug, Clone, Copy, Default)]
pub struct RawEncoder;

impl FrameEncoder for RawEncoder {
    fn name(&self) -> &str {
        "raw"
    }

    fn encode(&self, frame: &Frame, out: &mut Vec<u8>) -> Result<()> {
        let row = frame.width as usize * 4;
        out.reserve(8 + row * frame.height as usize);
        out.extend_from_slice(&frame.width.to_le_bytes());
        out.extend_from_slice(&frame.height.to_le_bytes());
        for y in 0..frame.height {
            out.extend_from_slice(frame.row(y));
        }
        Ok(())
    }

    fn decode(&self, bytes: &[u8]) -> Result<RawImage> {
        if bytes.len() < 8 {
            return Err(RecordError::Corrupt("raw frame shorter than header".into()));
        }
        let width = u32::from_le_bytes(bytes[0..4].try_into().expect("4 bytes"));
        let height = u32::from_le_bytes(bytes[4..8].try_into().expect("4 bytes"));
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| RecordError::Corrupt("raw frame dimensions overflow".into()))?;
        if bytes.len() != 8 + len {
            return Err(RecordError::Corrupt(format!(
                "raw frame {width}x{height} expects {} bytes, found {}",
                8 + len,
                bytes.len()
            )));
        }
        Ok(RawImage { width, height, data: bytes[8..].to_vec() })
    }

    fn dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        let w = u32::from_le_bytes(bytes.get(0..4)?.try_into().ok()?);
        let h = u32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?);
        Some((w, h))
    }
}

/// A registry of codecs by name, used when reading trajectories.
#[derive(Clone)]
pub struct Codecs {
    by_name: HashMap<String, Arc<dyn FrameEncoder>>,
    max_pixels: u64,
}

/// Default for [`Codecs::max_pixels`]: 64 megapixels (an 8K display is 33).
pub const DEFAULT_MAX_PIXELS: u64 = 64 * 1024 * 1024;

impl Default for Codecs {
    /// The built-in codecs: `qoi` and `raw`.
    fn default() -> Self {
        let mut c = Codecs { by_name: HashMap::new(), max_pixels: DEFAULT_MAX_PIXELS };
        c.register(Arc::new(QoiEncoder));
        c.register(Arc::new(RawEncoder));
        c
    }
}

impl std::fmt::Debug for Codecs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut names: Vec<_> = self.by_name.keys().collect();
        names.sort();
        f.debug_struct("Codecs").field("names", &names).finish()
    }
}

impl Codecs {
    /// Add (or replace) a codec under its [`FrameEncoder::name`].
    pub fn register(&mut self, codec: Arc<dyn FrameEncoder>) {
        self.by_name.insert(codec.name().to_string(), codec);
    }

    /// Look up a codec by name; `UnknownCodec` if none is registered.
    pub fn get(&self, name: &str) -> Result<&Arc<dyn FrameEncoder>> {
        self.by_name.get(name).ok_or_else(|| RecordError::UnknownCodec(name.to_string()))
    }

    /// The largest frame (width × height) readers will decode. Blobs claiming more are rejected
    /// as corrupt before any allocation, which bounds what a hostile file can make a reader
    /// allocate to `4 * max_pixels` bytes per frame.
    pub fn max_pixels(&self) -> u64 {
        self.max_pixels
    }

    /// Change [`max_pixels`](Self::max_pixels).
    pub fn set_max_pixels(&mut self, max_pixels: u64) {
        self.max_pixels = max_pixels;
    }

    /// Decode `bytes` with the codec registered as `codec`, enforcing the pixel limit and, when
    /// `expect` is given, the expected dimensions, before allocating where the codec allows.
    /// The result is guaranteed to hold exactly `width * height * 4` bytes.
    pub fn decode_checked(
        &self,
        codec: &str,
        bytes: &[u8],
        expect: Option<(u32, u32)>,
        format: cu_core::PixelFormat,
    ) -> Result<RawImage> {
        let c = self.get(codec)?;
        let check = |w: u32, h: u32| -> Result<()> {
            if u64::from(w) * u64::from(h) > self.max_pixels {
                return Err(RecordError::Corrupt(format!(
                    "{codec} frame {w}x{h} exceeds the {} pixel limit",
                    self.max_pixels
                )));
            }
            match expect {
                Some((ew, eh)) if (ew, eh) != (w, h) => {
                    Err(RecordError::Corrupt(format!("{codec} frame is {w}x{h}, expected {ew}x{eh}")))
                }
                _ => Ok(()),
            }
        };
        if let Some((w, h)) = c.dimensions(bytes) {
            check(w, h)?;
        }
        let img = c.decode_limited(bytes, format, self.max_pixels)?;
        check(img.width, img.height)?;
        if img.data.len() as u64 != u64::from(img.width) * u64::from(img.height) * 4 {
            return Err(RecordError::Corrupt(format!("{codec} decoder returned a short pixel buffer")));
        }
        Ok(img)
    }

    /// Every registered codec.
    pub fn all(&self) -> impl Iterator<Item = &Arc<dyn FrameEncoder>> {
        self.by_name.values()
    }

    /// Find a codec by its directory-layout file extension.
    pub fn by_extension(&self, ext: &str) -> Option<&Arc<dyn FrameEncoder>> {
        self.by_name.values().find(|c| c.extension() == ext)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::{PixelFormat, Rect};

    #[test]
    fn raw_round_trip_drops_padding() {
        let mut data = vec![0u8; 12 * 2];
        data[..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        data[12..20].copy_from_slice(&[9, 10, 11, 12, 13, 14, 15, 16]);
        let f = Frame::new(2, 2, 12, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 2.0, 2.0), data);
        let mut out = Vec::new();
        RawEncoder.encode(&f, &mut out).unwrap();
        let img = RawEncoder.decode(&out).unwrap();
        assert_eq!(img.data, (1..=16).collect::<Vec<u8>>());
        assert!(RawEncoder.decode(&out[..out.len() - 1]).is_err());
        assert!(Codecs::default().get("qoi").is_ok());
        assert!(matches!(Codecs::default().get("nope"), Err(RecordError::UnknownCodec(_))));
    }
}
