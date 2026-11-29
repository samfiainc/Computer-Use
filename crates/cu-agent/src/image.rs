//! Turning captured frames into what a model API accepts: resampling to the chosen size, PNG
//! encoding behind the [`ImageEncoder`] trait, base64, and a cheap frame comparison used to
//! decide when the screen has stopped changing.

use cu_core::{Error, Frame, PixelFormat, Result};

use crate::scale::ImageSize;

/// A tightly packed 8-bit RGB image (no alpha: screenshots are opaque and it is a quarter fewer
/// bytes to compress).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbImage {
    pub width: u32,
    pub height: u32,
    /// `width * height * 3` bytes, row-major.
    pub data: Vec<u8>,
}

impl RgbImage {
    pub fn size(&self) -> ImageSize {
        ImageSize::new(self.width, self.height)
    }

    /// The `[r, g, b]` of one pixel.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        let i = (y as usize * self.width as usize + x as usize) * 3;
        [self.data[i], self.data[i + 1], self.data[i + 2]]
    }
}

/// A pixel rectangle inside a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Resample the whole frame to `target` with an area-average (box) filter.
pub fn downscale(frame: &Frame, target: ImageSize) -> RgbImage {
    resample(frame, PixelRect { x: 0, y: 0, width: frame.width, height: frame.height }, target)
}

/// Resample a sub-rectangle of the frame to `target`. Shrinking averages every source pixel
/// that falls in a destination pixel's footprint; enlarging repeats the nearest pixel. `src` is
/// clamped to the frame.
pub fn resample(frame: &Frame, src: PixelRect, target: ImageSize) -> RgbImage {
    let x0 = src.x.min(frame.width.saturating_sub(1));
    let y0 = src.y.min(frame.height.saturating_sub(1));
    let sw = src.width.min(frame.width - x0).max(1) as usize;
    let sh = src.height.min(frame.height - y0).max(1) as usize;
    let (dw, dh) = (target.width.max(1) as usize, target.height.max(1) as usize);
    let mut out = vec![0u8; dw * dh * 3];
    if frame.width == 0 || frame.height == 0 {
        return RgbImage { width: dw as u32, height: dh as u32, data: out };
    }
    // Channel offsets of R, G, B inside a source pixel.
    let (r, g, b_off) = match frame.format {
        PixelFormat::Rgba8 => (0, 1, 2),
        PixelFormat::Bgra8 => (2, 1, 0),
    };
    let span = |i: usize, s: usize, d: usize| -> (usize, usize) {
        let start = i * s / d;
        let end = ((i + 1) * s).div_ceil(d).max(start + 1).min(s);
        (start, end)
    };
    if sw == dw && sh == dh {
        // 1:1 — just drop alpha.
        for y in 0..dh {
            let row = &frame.row((y0 as usize + y) as u32)[x0 as usize * 4..(x0 as usize + sw) * 4];
            for (dst, px) in out[y * dw * 3..(y + 1) * dw * 3]
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(row.as_chunks::<4>().0.iter())
            {
                dst.copy_from_slice(&[px[r], px[g], px[b_off]]);
            }
        }
        return RgbImage { width: dw as u32, height: dh as u32, data: out };
    }
    if sw == dw * 2 && sh == dh * 2 {
        // Exactly 2:1 — a Retina capture sent at point size, the common case. Same rounding as
        // the general path below, without its per-pixel span bookkeeping.
        for y in 0..dh {
            let top = &frame.row((y0 as usize + y * 2) as u32)[x0 as usize * 4..(x0 as usize + sw) * 4];
            let bottom =
                &frame.row((y0 as usize + y * 2 + 1) as u32)[x0 as usize * 4..(x0 as usize + sw) * 4];
            let line = &mut out[y * dw * 3..(y + 1) * dw * 3];
            for ((dst, a), b) in line
                .as_chunks_mut::<3>()
                .0
                .iter_mut()
                .zip(top.as_chunks::<8>().0.iter())
                .zip(bottom.as_chunks::<8>().0.iter())
            {
                let avg = |c: usize| {
                    ((u32::from(a[c]) + u32::from(a[c + 4]) + u32::from(b[c]) + u32::from(b[c + 4]) + 2) / 4)
                        as u8
                };
                dst.copy_from_slice(&[avg(r), avg(g), avg(b_off)]);
            }
        }
        return RgbImage { width: dw as u32, height: dh as u32, data: out };
    }
    let xs: Vec<(usize, usize)> = (0..dw).map(|i| span(i, sw, dw)).collect();
    let mut sums = vec![0u32; dw * 3];
    for y in 0..dh {
        let (ys, ye) = span(y, sh, dh);
        sums.fill(0);
        for sy in ys..ye {
            let row = &frame.row((y0 as usize + sy) as u32)[x0 as usize * 4..(x0 as usize + sw) * 4];
            for (acc, &(xa, xb)) in sums.as_chunks_mut::<3>().0.iter_mut().zip(&xs) {
                for px in row[xa * 4..xb * 4].as_chunks::<4>().0.iter() {
                    acc[0] += u32::from(px[r]);
                    acc[1] += u32::from(px[g]);
                    acc[2] += u32::from(px[b_off]);
                }
            }
        }
        let rows = (ye - ys) as u32;
        for ((dst, acc), &(xa, xb)) in out[y * dw * 3..(y + 1) * dw * 3]
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(sums.as_chunks::<3>().0.iter())
            .zip(&xs)
        {
            let n = rows * (xb - xa) as u32;
            for c in 0..3 {
                dst[c] = ((acc[c] + n / 2) / n) as u8;
            }
        }
    }
    RgbImage { width: dw as u32, height: dh as u32, data: out }
}

/// Shrink an already-converted image (used for history thumbnails).
pub fn downscale_rgb(image: &RgbImage, target: ImageSize) -> RgbImage {
    let (sw, sh) = (image.width.max(1) as usize, image.height.max(1) as usize);
    let (dw, dh) = (target.width.max(1) as usize, target.height.max(1) as usize);
    let mut out = vec![0u8; dw * dh * 3];
    for y in 0..dh {
        let (ys, ye) = (y * sh / dh, (((y + 1) * sh).div_ceil(dh)).max(y * sh / dh + 1).min(sh));
        for x in 0..dw {
            let (xs, xe) = (x * sw / dw, (((x + 1) * sw).div_ceil(dw)).max(x * sw / dw + 1).min(sw));
            let mut acc = [0u32; 3];
            for sy in ys..ye {
                for px in image.data[(sy * sw + xs) * 3..(sy * sw + xe) * 3].as_chunks::<3>().0.iter() {
                    acc[0] += u32::from(px[0]);
                    acc[1] += u32::from(px[1]);
                    acc[2] += u32::from(px[2]);
                }
            }
            let n = ((ye - ys) * (xe - xs)) as u32;
            let i = (y * dw + x) * 3;
            for c in 0..3 {
                out[i + c] = ((acc[c] + n / 2) / n) as u8;
            }
        }
    }
    RgbImage { width: dw as u32, height: dh as u32, data: out }
}

/// The bounding box of the pixels that differ between two images of the same size, or `None`
/// when they are identical. Compares whole rows first (a `memcmp`), so an unchanged screen
/// costs one pass over memory. Images of different sizes count as entirely changed.
pub fn changed_region(a: &RgbImage, b: &RgbImage) -> Option<PixelRect> {
    if a.size() != b.size() || a.data.len() != b.data.len() {
        return Some(PixelRect { x: 0, y: 0, width: b.width, height: b.height });
    }
    let stride = a.width as usize * 3;
    if stride == 0 {
        return None;
    }
    let (mut top, mut bottom, mut left, mut right) = (usize::MAX, 0usize, usize::MAX, 0usize);
    for (y, (ra, rb)) in a.data.chunks_exact(stride).zip(b.data.chunks_exact(stride)).enumerate() {
        if ra == rb {
            continue;
        }
        top = top.min(y);
        bottom = y;
        let first = ra.iter().zip(rb).position(|(p, q)| p != q).unwrap_or(0) / 3;
        let last =
            (stride - 1 - ra.iter().rev().zip(rb.iter().rev()).position(|(p, q)| p != q).unwrap_or(0)) / 3;
        left = left.min(first);
        right = right.max(last);
    }
    (top != usize::MAX).then(|| PixelRect {
        x: left as u32,
        y: top as u32,
        width: (right - left + 1) as u32,
        height: (bottom - top + 1) as u32,
    })
}

/// Copy a rectangle out of an image (clamped to it).
pub fn crop_rgb(image: &RgbImage, rect: &PixelRect) -> RgbImage {
    let x0 = rect.x.min(image.width.saturating_sub(1)) as usize;
    let y0 = rect.y.min(image.height.saturating_sub(1)) as usize;
    let w = (rect.width as usize).min(image.width as usize - x0).max(1);
    let h = (rect.height as usize).min(image.height as usize - y0).max(1);
    let stride = image.width as usize * 3;
    let mut data = Vec::with_capacity(w * h * 3);
    for y in y0..y0 + h {
        data.extend_from_slice(&image.data[y * stride + x0 * 3..y * stride + (x0 + w) * 3]);
    }
    RgbImage { width: w as u32, height: h as u32, data }
}

/// A fast 64-bit fingerprint of an image's size and pixels (FNV-1a over 8-byte words; not
/// cryptographic). Equal images always match; different ones collide with negligible odds.
pub fn fingerprint(image: &RgbImage) -> u64 {
    const PRIME: u64 = 0x0000_0100_0000_01B3;
    let mut h = 0xCBF2_9CE4_8422_2325u64 ^ (u64::from(image.width) << 32 | u64::from(image.height));
    let (words, rest) = image.data.as_chunks::<8>();
    for word in words {
        h = (h ^ u64::from_le_bytes(*word)).wrapping_mul(PRIME);
    }
    for &byte in rest {
        h = (h ^ u64::from(byte)).wrapping_mul(PRIME);
    }
    h
}

/// Encodes an [`RgbImage`] into an image file format. Implement this to plug in a faster or
/// smaller encoder (SIMD PNG, JPEG, WebP); the executor only needs the bytes and media type.
pub trait ImageEncoder: Send + Sync {
    /// IANA media type of the output, e.g. `image/png`.
    fn media_type(&self) -> &'static str;

    /// Append the encoded file to `out`.
    fn encode(&self, image: &RgbImage, out: &mut Vec<u8>) -> Result<()>;
}

/// A small, dependency-light PNG encoder: 8-bit RGB, `Up` row filter, one zlib stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PngEncoder {
    /// DEFLATE effort, 0 (stored) to 10. The default of 3 is close to the fastest setting that
    /// still shrinks UI screenshots by an order of magnitude.
    pub level: u8,
}

impl Default for PngEncoder {
    fn default() -> Self {
        Self { level: 3 }
    }
}

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

fn crc32(chunks: &[&[u8]]) -> u32 {
    let mut c = !0u32;
    for chunk in chunks {
        for &byte in *chunk {
            c = CRC_TABLE[((c ^ u32::from(byte)) & 0xFF) as usize] ^ (c >> 8);
        }
    }
    !c
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
}

impl ImageEncoder for PngEncoder {
    fn media_type(&self) -> &'static str {
        "image/png"
    }

    fn encode(&self, image: &RgbImage, out: &mut Vec<u8>) -> Result<()> {
        let (w, h) = (image.width as usize, image.height as usize);
        if w == 0 || h == 0 || image.data.len() != w * h * 3 {
            return Err(Error::InvalidArgument(format!(
                "image buffer of {} bytes does not match {w}x{h} RGB",
                image.data.len()
            )));
        }
        let stride = w * 3;
        // Filter type 2 (Up): each byte minus the byte above. Flat UI regions become zeros.
        let mut raw = Vec::with_capacity((stride + 1) * h);
        for y in 0..h {
            let row = &image.data[y * stride..(y + 1) * stride];
            if y == 0 {
                raw.push(0);
                raw.extend_from_slice(row);
            } else {
                raw.push(2);
                let prev = &image.data[(y - 1) * stride..y * stride];
                raw.extend(row.iter().zip(prev).map(|(a, b)| a.wrapping_sub(*b)));
            }
        }
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&raw, self.level.min(10));
        out.reserve(compressed.len() + 64);
        out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let mut ihdr = [0u8; 13];
        ihdr[..4].copy_from_slice(&image.width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&image.height.to_be_bytes());
        ihdr[8] = 8; // bit depth
        ihdr[9] = 2; // colour type: truecolour
        png_chunk(out, b"IHDR", &ihdr);
        png_chunk(out, b"IDAT", &compressed);
        png_chunk(out, b"IEND", &[]);
        Ok(())
    }
}

/// `cu-image`'s encoders behind [`ImageEncoder`] (feature `image`): multi-threaded PNG with
/// specialised deflate, or JPEG (three to four times smaller, for models that accept it —
/// all three providers do). Keeps one `cu_image::Encoder` so buffers are reused across
/// screenshots.
#[cfg(feature = "image")]
pub struct CuImageEncoder {
    options: cu_image::EncodeOptions,
    encoder: std::sync::Mutex<cu_image::Encoder>,
}

#[cfg(feature = "image")]
impl CuImageEncoder {
    /// Lossless PNG with cu-image's default (fast) settings.
    pub fn png() -> Self {
        Self::with_options(cu_image::EncodeOptions::png())
    }

    /// JPEG at `quality` (1-100; 80 keeps UI text legible).
    pub fn jpeg(quality: u8) -> Self {
        Self::with_options(cu_image::EncodeOptions::jpeg(quality))
    }

    /// Any cu-image options. `fit` is ignored: the executor has already sized the image.
    pub fn with_options(options: cu_image::EncodeOptions) -> Self {
        let options = cu_image::EncodeOptions { fit: None, keep_alpha: false, ..options };
        Self { options, encoder: std::sync::Mutex::new(cu_image::Encoder::new()) }
    }
}

#[cfg(feature = "image")]
impl std::fmt::Debug for CuImageEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CuImageEncoder").field("format", &self.options.format).finish()
    }
}

#[cfg(feature = "image")]
impl ImageEncoder for CuImageEncoder {
    fn media_type(&self) -> &'static str {
        self.options.format.mime()
    }

    fn encode(&self, image: &RgbImage, out: &mut Vec<u8>) -> Result<()> {
        let (w, h) = (image.width as usize, image.height as usize);
        if w == 0 || h == 0 || image.data.len() != w * h * 3 {
            return Err(Error::InvalidArgument(format!(
                "image buffer of {} bytes does not match {w}x{h} RGB",
                image.data.len()
            )));
        }
        // cu-image works on frames (4 bytes per pixel); widen once.
        let mut rgba = Vec::with_capacity(w * h * 4);
        for px in image.data.as_chunks::<3>().0.iter() {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        let bounds = cu_core::Rect::new(0.0, 0.0, w as f64, h as f64);
        let frame = Frame::new(image.width, image.height, w * 4, PixelFormat::Rgba8, bounds, rgba);
        let mut encoder = self.encoder.lock().unwrap_or_else(|e| e.into_inner());
        let encoded = encoder.encode(&frame, &self.options)?;
        out.extend_from_slice(encoded.bytes);
        Ok(())
    }
}

/// Standard base64 with padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(ALPHABET[(n >> 18) as usize & 63]);
        out.push(ALPHABET[(n >> 12) as usize & 63]);
        out.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] } else { b'=' });
        out.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] } else { b'=' });
    }
    // The alphabet is ASCII, so this cannot fail.
    String::from_utf8(out).unwrap_or_default()
}

/// An encoded image ready to embed in a request body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedImage {
    pub media_type: &'static str,
    /// Base64 of the encoded file.
    pub base64: String,
    /// Pixel size of the image the model will see.
    pub size: ImageSize,
}

impl EncodedImage {
    /// Encode `image` with `encoder` and base64 the result.
    pub fn encode(image: &RgbImage, encoder: &dyn ImageEncoder) -> Result<Self> {
        let mut bytes = Vec::new();
        encoder.encode(image, &mut bytes)?;
        Ok(Self { media_type: encoder.media_type(), base64: base64_encode(&bytes), size: image.size() })
    }

    /// `data:<media type>;base64,<data>` — the form OpenAI's `image_url` takes.
    pub fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.media_type, self.base64)
    }
}

/// Fraction (0.0..=1.0) of sampled pixels that differ between two frames. Samples a sparse
/// lattice (about `samples_per_axis`² pixels), so it costs microseconds on a full Retina frame.
/// Frames of different sizes count as entirely different; frames with the same non-zero
/// backend sequence number count as identical without looking at pixels.
pub fn changed_fraction(a: &Frame, b: &Frame, samples_per_axis: u32) -> f32 {
    if (a.width, a.height, a.format) != (b.width, b.height, b.format) {
        return 1.0;
    }
    if a.width == 0 || a.height == 0 || (a.sequence != 0 && a.sequence == b.sequence) {
        return 0.0;
    }
    let n = samples_per_axis.max(1);
    let (nx, ny) = (n.min(a.width), n.min(a.height));
    let mut changed = 0u32;
    for j in 0..ny {
        // Sample cell centres so the lattice is not biased toward the top-left edge.
        let y = ((u64::from(j) * 2 + 1) * u64::from(a.height) / (u64::from(ny) * 2)) as u32;
        let (ra, rb) = (a.row(y), b.row(y));
        for i in 0..nx {
            let x = ((u64::from(i) * 2 + 1) * u64::from(a.width) / (u64::from(nx) * 2)) as usize * 4;
            // Compare colour only; alpha is constant for screen captures.
            changed += u32::from(ra[x..x + 3] != rb[x..x + 3]);
        }
    }
    changed as f32 / (nx * ny) as f32
}

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;

    /// Minimal PNG decoder for what [`PngEncoder`] writes (8-bit RGB, filters None/Up).
    pub fn decode_png(bytes: &[u8]) -> RgbImage {
        assert_eq!(&bytes[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let (mut pos, mut size, mut idat) = (8, (0u32, 0u32), Vec::new());
        while pos < bytes.len() {
            let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
            let kind = &bytes[pos + 4..pos + 8];
            let data = &bytes[pos + 8..pos + 8 + len];
            let crc = u32::from_be_bytes(bytes[pos + 8 + len..pos + 12 + len].try_into().unwrap());
            assert_eq!(crc, crc32(&[kind, data]), "bad CRC on {:?}", std::str::from_utf8(kind));
            match kind {
                b"IHDR" => {
                    size = (
                        u32::from_be_bytes(data[..4].try_into().unwrap()),
                        u32::from_be_bytes(data[4..8].try_into().unwrap()),
                    );
                    assert_eq!(&data[8..], &[8, 2, 0, 0, 0]);
                }
                b"IDAT" => idat.extend_from_slice(data),
                _ => {}
            }
            pos += 12 + len;
        }
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&idat).unwrap();
        let stride = size.0 as usize * 3;
        let mut data: Vec<u8> = Vec::with_capacity(stride * size.1 as usize);
        for row in raw.chunks_exact(stride + 1) {
            let start = data.len();
            match row[0] {
                0 => data.extend_from_slice(&row[1..]),
                2 => {
                    for (i, v) in row[1..].iter().enumerate() {
                        let up = data[start - stride + i];
                        data.push(v.wrapping_add(up));
                    }
                }
                other => panic!("unexpected filter {other}"),
            }
        }
        RgbImage { width: size.0, height: size.1, data }
    }

    pub fn base64_decode(text: &str) -> Vec<u8> {
        let value = |c: u8| -> u32 {
            match c {
                b'A'..=b'Z' => u32::from(c - b'A'),
                b'a'..=b'z' => u32::from(c - b'a') + 26,
                b'0'..=b'9' => u32::from(c - b'0') + 52,
                b'+' => 62,
                b'/' => 63,
                _ => panic!("bad base64 byte {c}"),
            }
        };
        let mut out = Vec::new();
        for quad in text.as_bytes().chunks(4) {
            let pad = quad.iter().filter(|c| **c == b'=').count();
            let n =
                quad.iter().filter(|c| **c != b'=').fold(0u32, |acc, c| acc << 6 | value(*c)) << (6 * pad);
            out.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_core::Rect;

    #[test]
    fn base64_matches_rfc_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(input.as_bytes()), expected);
            assert_eq!(base64_decode(expected), input.as_bytes());
        }
    }

    #[cfg(feature = "image")]
    #[test]
    fn cu_image_encoder_round_trips() {
        let frame = MockComputer::test_pattern(64, 48, Rect::new(0.0, 0.0, 32.0, 24.0));
        let image = downscale(&frame, ImageSize::new(64, 48));
        let mut png = Vec::new();
        CuImageEncoder::png().encode(&image, &mut png).unwrap();
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let decoded = cu_image::decode::decode(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (64, 48));
        assert_eq!(&decoded.rgba(10, 5)[..3], &image.pixel(10, 5));
        let jpeg = CuImageEncoder::jpeg(80);
        assert_eq!(jpeg.media_type(), "image/jpeg");
        let encoded = EncodedImage::encode(&image, &jpeg).unwrap();
        assert!(encoded.data_url().starts_with("data:image/jpeg;base64,/9j/"));
        assert!(CuImageEncoder::png()
            .encode(&RgbImage { width: 2, height: 2, data: vec![0; 5] }, &mut Vec::new())
            .is_err());
    }

    #[test]
    fn crc_matches_known_value() {
        assert_eq!(crc32(&[b"IEND"]), 0xAE42_6082);
        assert_eq!(crc32(&[b"123456789"]), 0xCBF4_3926);
    }

    #[test]
    fn png_round_trips_and_handles_formats() {
        let frame = MockComputer::test_pattern(64, 48, Rect::new(0.0, 0.0, 32.0, 24.0));
        let image = downscale(&frame, ImageSize::new(64, 48));
        // BGRA source: pixel (x, y) is b = x, g = y, r = x + y.
        assert_eq!(image.pixel(10, 5), [15, 5, 10]);
        for level in [0, 3, 9] {
            let mut bytes = Vec::new();
            PngEncoder { level }.encode(&image, &mut bytes).unwrap();
            assert_eq!(decode_png(&bytes), image, "level {level}");
        }
        let encoded = EncodedImage::encode(&image, &PngEncoder::default()).unwrap();
        assert_eq!(encoded.size, ImageSize::new(64, 48));
        assert!(encoded.data_url().starts_with("data:image/png;base64,iVBORw0KGgo"));
        assert_eq!(decode_png(&base64_decode(&encoded.base64)), image);
        let bad = RgbImage { width: 2, height: 2, data: vec![0; 5] };
        assert!(PngEncoder::default().encode(&bad, &mut Vec::new()).is_err());
    }

    #[test]
    fn downscale_averages_and_crops() {
        // 4x2 RGBA: left half red-ish ramp, right half blue.
        let mut data = Vec::new();
        for _y in 0..2 {
            for x in 0..4u8 {
                let px = if x < 2 { [100 + x * 100, 0, 0, 255] } else { [0, 0, 200, 255] };
                data.extend_from_slice(&px);
            }
        }
        let frame = Frame::new(4, 2, 16, PixelFormat::Rgba8, Rect::new(0.0, 0.0, 4.0, 2.0), data);
        let half = downscale(&frame, ImageSize::new(2, 1));
        assert_eq!(half.pixel(0, 0), [150, 0, 0]);
        assert_eq!(half.pixel(1, 0), [0, 0, 200]);
        let crop = resample(&frame, PixelRect { x: 2, y: 0, width: 2, height: 2 }, ImageSize::new(1, 1));
        assert_eq!(crop.pixel(0, 0), [0, 0, 200]);
        // Enlarging repeats pixels; out-of-range rectangles are clamped rather than panicking.
        let big = resample(&frame, PixelRect { x: 3, y: 1, width: 50, height: 50 }, ImageSize::new(3, 3));
        assert_eq!(big.pixel(2, 2), [0, 0, 200]);
        // Non-integer ratios keep every source pixel's weight: a 3x1 strip to 2x1.
        let strip = Frame::new(
            3,
            1,
            12,
            PixelFormat::Rgba8,
            Rect::new(0.0, 0.0, 3.0, 1.0),
            vec![0, 0, 0, 255, 90, 90, 90, 255, 30, 30, 30, 255],
        );
        let two = downscale(&strip, ImageSize::new(2, 1));
        assert_eq!((two.pixel(0, 0), two.pixel(1, 0)), ([45, 45, 45], [60, 60, 60]));
        assert_eq!(downscale_rgb(&half, ImageSize::new(1, 1)).pixel(0, 0), [75, 0, 100]);
    }

    #[test]
    fn two_to_one_fast_path_matches_the_general_filter() {
        // A noisy 2x frame with row padding, in both pixel formats.
        let (w, h, stride) = (38u32, 22u32, 38 * 4 + 12);
        let mut state = 0x2545_F491u32;
        let data: Vec<u8> = (0..stride * h as usize)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 8) as u8
            })
            .collect();
        for format in [PixelFormat::Bgra8, PixelFormat::Rgba8] {
            let frame = Frame::new(w, h, stride, format, Rect::new(0.0, 0.0, 19.0, 11.0), data.clone());
            let fast = downscale(&frame, ImageSize::new(19, 11));
            for (x, y) in [(0u32, 0u32), (18, 10), (7, 3), (12, 9)] {
                let mut sum = [0u32; 3];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let px = frame.rgba(x * 2 + dx, y * 2 + dy);
                    (0..3).for_each(|c| sum[c] += u32::from(px[c]));
                }
                assert_eq!(fast.pixel(x, y), sum.map(|s| ((s + 2) / 4) as u8), "{format:?} ({x}, {y})");
            }
            // A sub-rectangle at an odd offset takes the same path.
            let part =
                resample(&frame, PixelRect { x: 3, y: 5, width: 20, height: 12 }, ImageSize::new(10, 6));
            let px: Vec<[u8; 4]> =
                [(3, 5), (4, 5), (3, 6), (4, 6)].into_iter().map(|(x, y)| frame.rgba(x, y)).collect();
            let expected: [u8; 3] =
                std::array::from_fn(|c| ((px.iter().map(|p| u32::from(p[c])).sum::<u32>() + 2) / 4) as u8);
            assert_eq!(part.pixel(0, 0), expected);
        }
    }

    #[test]
    fn padded_stride_is_respected() {
        // 2x2 pixels with 4 bytes of row padding that must never be read as colour.
        let mut data = vec![7u8; 12 * 2];
        data[..8].copy_from_slice(&[1, 2, 3, 255, 4, 5, 6, 255]);
        data[12..20].copy_from_slice(&[9, 8, 7, 255, 6, 5, 4, 255]);
        let frame = Frame::new(2, 2, 12, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 2.0, 2.0), data);
        let image = downscale(&frame, ImageSize::new(2, 2));
        assert_eq!(image.data, [3, 2, 1, 6, 5, 4, 7, 8, 9, 4, 5, 6]);
    }

    #[test]
    fn changed_region_crop_and_fingerprint() {
        let mut a = RgbImage { width: 8, height: 6, data: vec![10; 8 * 6 * 3] };
        let b = a.clone();
        assert_eq!(changed_region(&a, &b), None);
        assert_eq!(fingerprint(&a), fingerprint(&b));
        // Change pixels (2, 1) and (5, 3): the box spans both.
        a.data[(8 + 2) * 3 + 1] = 99;
        a.data[(3 * 8 + 5) * 3 + 2] = 99;
        assert_eq!(changed_region(&a, &b), Some(PixelRect { x: 2, y: 1, width: 4, height: 3 }));
        assert_ne!(fingerprint(&a), fingerprint(&b));
        let crop = crop_rgb(&a, &PixelRect { x: 2, y: 1, width: 4, height: 3 });
        assert_eq!(crop.size(), ImageSize::new(4, 3));
        assert_eq!(crop.pixel(0, 0), [10, 99, 10]);
        assert_eq!(crop.pixel(3, 2), [10, 10, 99]);
        // Out-of-range rectangles are clamped.
        assert_eq!(crop_rgb(&a, &PixelRect { x: 7, y: 5, width: 9, height: 9 }).size(), ImageSize::new(1, 1));
        let other = RgbImage { width: 4, height: 6, data: vec![10; 4 * 6 * 3] };
        assert_eq!(changed_region(&a, &other), Some(PixelRect { x: 0, y: 0, width: 4, height: 6 }));
    }

    #[test]
    fn change_detection() {
        let bounds = Rect::new(0.0, 0.0, 100.0, 100.0);
        let a = MockComputer::test_pattern(200, 200, bounds);
        let same = MockComputer::test_pattern(200, 200, bounds);
        assert_eq!(changed_fraction(&a, &same, 32), 0.0);
        let mut pixels = a.data.to_vec();
        // Repaint the bottom half.
        for px in pixels[200 * 100 * 4..].as_chunks_mut::<4>().0.iter_mut() {
            px.copy_from_slice(&[1, 2, 3, 255]);
        }
        let b = Frame::new(200, 200, 800, PixelFormat::Bgra8, bounds, pixels);
        let f = changed_fraction(&a, &b, 32);
        assert!((f - 0.5).abs() < 0.05, "{f}");
        assert_eq!(changed_fraction(&a, &MockComputer::test_pattern(100, 200, bounds), 32), 1.0);
        let (mut c, mut d) = (a.clone(), b.clone());
        c.sequence = 9;
        d.sequence = 9;
        assert_eq!(changed_fraction(&c, &d, 32), 0.0);
    }
}
