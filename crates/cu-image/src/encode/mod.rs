//! Turning frames into bytes a model or a file can take.
//!
//! One call does the whole post-capture pipeline — optional downscale to a model's limits,
//! pixel conversion, compression, and (if wanted) base64 or a data URL:
//!
//! ```
//! use cu_image::{encode, EncodeOptions, Encoder, Fit};
//! # let frame = cu_image::synth::noise(64, 48, 1);
//! // One-off:
//! let png: Vec<u8> = encode(&frame, &EncodeOptions::png()).unwrap();
//!
//! // In a loop, keep an Encoder so no buffer is allocated twice:
//! let mut encoder = Encoder::new();
//! let options = EncodeOptions::jpeg(80).with_fit(Fit::CLAUDE);
//! let shot = encoder.encode_data_url(&frame, &options).unwrap();
//! assert!(shot.text.starts_with("data:image/jpeg;base64,"));
//! // Model coordinates on the encoded image map back to points via `shot.info`.
//! let _p = shot.info.to_point(10.0, 10.0);
//! ```
//!
//! Format guide (numbers in `BENCHMARKS.md`):
//!
//! * **PNG** — lossless, accepted everywhere, and with the default settings a few
//!   milliseconds for a full Retina frame. Use [`PngCompression::Level`]`(3)` for a file
//!   about a quarter smaller at roughly three times the CPU.
//! * **JPEG** — three to four times smaller than PNG and just as fast; the right choice for
//!   model input unless pixel-exactness matters.
//! * **QOI** — lossless, same speed and size class as the PNG here; pick it when the
//!   receiver wants a trivial decoder.
//! * **WebP** (lossless) — the smallest lossless output, single-threaded and about ten
//!   times slower.
//!
//! PNG, JPEG and QOI are encoded in parallel strips on the rayon pool; set
//! [`EncodeOptions::parallel`] to `false` to stay on the calling thread. When `fit` asks for
//! an exact halving with [`Filter::Auto`] or [`Filter::Box`] (e.g. [`Fit::POINTS`] on a
//! Retina capture), the downscale is fused into those encoders' strips: same bytes as
//! downscaling first, without the intermediate image.

mod jpeg;
mod png;
pub(crate) mod qoi;
mod source;
mod turbo;

use cu_core::{Error, Frame, Point, Rect, Result};

use crate::scale::{resize_view_into, Filter, Fit};
use crate::util::View;
use source::Source;

/// Output image format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Format {
    /// Lossless and universally accepted; the default.
    #[default]
    Png,
    /// Lossy baseline JPEG: the smallest files, for model input where exact pixels do not
    /// matter.
    Jpeg,
    /// "Quite OK Image": lossless with a trivial decoder; not accepted by model APIs.
    Qoi,
    /// Lossless WebP.
    WebP,
}

impl Format {
    /// The IANA media type, e.g. `image/png`.
    pub const fn mime(self) -> &'static str {
        match self {
            Format::Png => "image/png",
            Format::Jpeg => "image/jpeg",
            Format::Qoi => "image/qoi",
            Format::WebP => "image/webp",
        }
    }

    /// The conventional file extension without a dot.
    pub const fn extension(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::Jpeg => "jpg",
            Format::Qoi => "qoi",
            Format::WebP => "webp",
        }
    }
}

/// PNG scanline filter, applied to every row (except [`PngFilter::Adaptive`]).
///
/// Filtering is what makes fast PNG compression work: it turns flat areas, repeated rows and
/// gradients into zeros and small residuals. All filters here are vectorised and cost about
/// the same, so the choice is about size. [`PngFilter::Paeth`] is the default because it was
/// consistently the smallest fixed filter (see `BENCHMARKS.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PngFilter {
    /// No filtering. Only sensible with [`PngCompression::Level`], which finds repeats itself.
    None,
    /// Difference from the pixel to the left.
    Sub,
    /// Difference from the pixel above.
    Up,
    /// Difference from the mean of left and above.
    Average,
    /// Difference from whichever of left, above, above-left is closest to `left + above -
    /// above-left`.
    #[default]
    Paeth,
    /// Try every filter on every row and keep the one with the smallest sum of absolute
    /// residuals. About 30–40% more CPU for a couple of percent in size.
    Adaptive,
}

/// How hard the PNG encoder works on the (filtered) scanlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PngCompression {
    /// No compression at all: the file is slightly larger than the raw pixels. Only useful
    /// when the bytes never leave the machine.
    Stored,
    /// The default. A deflate encoder specialised for filtered scanlines: zero runs plus a
    /// Huffman code fitted to each strip, with no match search. About 1.7× faster than zlib
    /// level 1 and, with the default filter, about 20% smaller as well. It relies on the filter to
    /// expose redundancy, so do not pair it with [`PngFilter::None`].
    #[default]
    Fastest,
    /// Standard zlib deflate at level 1..=9 (values outside that range are clamped). Level 3
    /// is the "smaller but slower" choice — worth it when the image crosses a slow network —
    /// while 6 and above cost many times the CPU for a few percent more.
    Level(u8),
}

/// PNG settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PngOptions {
    /// How hard to compress; see [`PngCompression`].
    pub compression: PngCompression,
    /// Scanline filter; see [`PngFilter`].
    pub filter: PngFilter,
}

/// JPEG settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JpegOptions {
    /// 1..=100. 80 keeps UI text crisp at roughly a tenth of the PNG size.
    pub quality: u8,
    /// 4:2:0 chroma subsampling: smaller and faster, slightly soft coloured text. Turn off
    /// (4:4:4) when small coloured glyphs must stay sharp.
    pub chroma_subsampling: bool,
}

impl Default for JpegOptions {
    fn default() -> Self {
        Self { quality: 80, chroma_subsampling: true }
    }
}

/// Everything [`encode`] needs to know.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncodeOptions {
    /// Output format.
    pub format: Format,
    /// Settings used when `format` is [`Format::Png`].
    pub png: PngOptions,
    /// Settings used when `format` is [`Format::Jpeg`].
    pub jpeg: JpegOptions,
    /// Keep the alpha channel (PNG, QOI and WebP only). Off by default: screen captures are
    /// opaque, and dropping alpha makes files smaller and encoding faster.
    pub keep_alpha: bool,
    /// Shrink the frame to these limits before encoding. `None` encodes at native size.
    pub fit: Option<Fit>,
    /// Resampling filter used when `fit` shrinks the frame.
    pub filter: Filter,
    /// Use the thread pool. Turn off to stay on the calling thread.
    pub parallel: bool,
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self {
            format: Format::Png,
            png: PngOptions::default(),
            jpeg: JpegOptions::default(),
            keep_alpha: false,
            fit: None,
            filter: Filter::Auto,
            parallel: true,
        }
    }
}

impl EncodeOptions {
    /// Fast lossless PNG.
    pub fn png() -> Self {
        Self::default()
    }

    /// JPEG at `quality` (1..=100) with 4:2:0 chroma.
    pub fn jpeg(quality: u8) -> Self {
        Self {
            format: Format::Jpeg,
            jpeg: JpegOptions { quality, ..JpegOptions::default() },
            ..Self::default()
        }
    }

    /// QOI: lossless, larger than PNG, cheapest to produce.
    pub fn qoi() -> Self {
        Self { format: Format::Qoi, ..Self::default() }
    }

    /// Lossless WebP: smallest lossless output, much slower.
    pub fn webp() -> Self {
        Self { format: Format::WebP, ..Self::default() }
    }

    /// Shrink to `fit` before encoding.
    pub fn with_fit(mut self, fit: Fit) -> Self {
        self.fit = Some(fit);
        self
    }

    /// Choose the resampling filter used by `fit`.
    pub fn with_filter(mut self, filter: Filter) -> Self {
        self.filter = filter;
        self
    }
}

/// What was produced, and how to map coordinates on it back to the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncodeInfo {
    /// The format that was produced.
    pub format: Format,
    /// Encoded image width in pixels (after any `fit`).
    pub width: u32,
    /// Encoded image height in pixels (after any `fit`).
    pub height: u32,
    /// Encoded width / source width (1.0 when not resized).
    pub scale_x: f64,
    /// Encoded height / source height (1.0 when not resized).
    pub scale_y: f64,
    /// The global-point rectangle the image covers (the source frame's bounds).
    pub bounds: Rect,
}

impl EncodeInfo {
    /// Map a coordinate on the encoded image (what a model sees) to a global point.
    pub fn to_point(&self, x: f64, y: f64) -> Point {
        let sx = if self.width > 0 { self.bounds.width / self.width as f64 } else { 1.0 };
        let sy = if self.height > 0 { self.bounds.height / self.height as f64 } else { 1.0 };
        Point::new(self.bounds.x + x * sx, self.bounds.y + y * sy)
    }

    /// Map a global point to a coordinate on the encoded image.
    pub fn from_point(&self, p: Point) -> (f64, f64) {
        let sx = if self.bounds.width > 0.0 { self.width as f64 / self.bounds.width } else { 1.0 };
        let sy = if self.bounds.height > 0.0 { self.height as f64 / self.bounds.height } else { 1.0 };
        ((p.x - self.bounds.x) * sx, (p.y - self.bounds.y) * sy)
    }
}

/// Encoded bytes borrowed from an [`Encoder`].
#[derive(Debug, Clone, Copy)]
pub struct Encoded<'a> {
    /// The encoded file, valid until the encoder is used again.
    pub bytes: &'a [u8],
    /// Size and coordinate mapping of the encoded image.
    pub info: EncodeInfo,
}

/// Base64 or data-URL text borrowed from an [`Encoder`].
#[derive(Debug, Clone, Copy)]
pub struct EncodedText<'a> {
    /// Base64 or `data:` URL text, valid until the encoder is used again.
    pub text: &'a str,
    /// Size and coordinate mapping of the encoded image.
    pub info: EncodeInfo,
}

/// A reusable encoder. It owns every scratch buffer the pipeline needs (scaled pixels,
/// per-thread filter and deflate buffers, the output, the base64 text), so after the first
/// frame an encode allocates nothing.
#[derive(Default)]
pub struct Encoder {
    scaled: Vec<u8>,
    packed: Vec<u8>,
    out: Vec<u8>,
    text: String,
    png: png::PngState,
    jpeg: jpeg::JpegState,
    qoi: qoi::QoiState,
}

impl std::fmt::Debug for Encoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Encoder").field("out_capacity", &self.out.capacity()).finish_non_exhaustive()
    }
}

fn encode_webp(view: View<'_>, keep_alpha: bool, packed: &mut Vec<u8>, out: &mut Vec<u8>) -> Result<()> {
    use crate::convert::{convert_view, Layout};
    if view.width == 0 || view.height == 0 {
        return Err(Error::InvalidArgument("cannot encode an empty image".into()));
    }
    let (layout, color) = if keep_alpha {
        (Layout::Rgba, image_webp::ColorType::Rgba8)
    } else {
        (Layout::Rgb, image_webp::ColorType::Rgb8)
    };
    crate::util::set_len(packed, view.pixels() * layout.bytes());
    convert_view(view, layout, packed);
    out.clear();
    image_webp::WebPEncoder::new(&mut *out)
        .encode(packed, view.width as u32, view.height as u32, color)
        .map_err(|e| Error::other(format!("WebP encoding failed: {e}")))
}

impl Encoder {
    /// An encoder with no buffers yet; they are sized by the first frame and then reused.
    pub fn new() -> Self {
        Self::default()
    }

    fn run(&mut self, frame: &Frame, options: &EncodeOptions) -> Result<EncodeInfo> {
        if frame.width == 0 || frame.height == 0 {
            return Err(Error::InvalidArgument("cannot encode an empty frame".into()));
        }
        crate::util::check_frame(frame)?;
        let (w, h) = options.fit.map_or((frame.width, frame.height), |fit| fit.size_for(frame));
        let resized = (w, h) != (frame.width, frame.height);
        // An exact halving with the box filter (what `Fit::POINTS` asks of a Retina capture)
        // is fused into the encoders: each strip averages its own rows on the fly. The bytes
        // are identical to downscaling first; see `source.rs`. WebP takes whole images, so it
        // keeps the two-step path.
        let fused_half = resized
            && options.format != Format::WebP
            && matches!(options.filter, Filter::Auto | Filter::Box)
            && (w as u64 * 2, h as u64 * 2) == (frame.width as u64, frame.height as u64);
        if resized && !fused_half {
            resize_view_into(
                View::of(frame),
                w as usize,
                h as usize,
                options.filter,
                &mut self.scaled,
                &mut self.packed,
            );
        }
        let source = if fused_half {
            Source::half(View::of(frame))
        } else if resized {
            Source::direct(View::tight(&self.scaled, w as usize, h as usize, frame.format))
        } else {
            Source::direct(View::of(frame))
        };
        match options.format {
            Format::Png => png::encode(
                source,
                &options.png,
                options.keep_alpha,
                options.parallel,
                &mut self.png,
                &mut self.out,
            )?,
            Format::Jpeg => {
                jpeg::encode(source, &options.jpeg, options.parallel, &mut self.jpeg, &mut self.out)?
            }
            Format::Qoi => {
                qoi::encode(source, options.keep_alpha, options.parallel, &mut self.qoi, &mut self.out)?
            }
            Format::WebP => {
                let view = if resized {
                    View::tight(&self.scaled, w as usize, h as usize, frame.format)
                } else {
                    View::of(frame)
                };
                encode_webp(view, options.keep_alpha, &mut self.packed, &mut self.out)?
            }
        }
        Ok(EncodeInfo {
            format: options.format,
            width: w,
            height: h,
            scale_x: w as f64 / frame.width as f64,
            scale_y: h as f64 / frame.height as f64,
            bounds: frame.bounds,
        })
    }

    /// Encode `frame`. The returned bytes live in the encoder until the next call.
    pub fn encode(&mut self, frame: &Frame, options: &EncodeOptions) -> Result<Encoded<'_>> {
        let info = self.run(frame, options)?;
        Ok(Encoded { bytes: &self.out, info })
    }

    /// Encode `frame` and base64 the result.
    pub fn encode_base64(&mut self, frame: &Frame, options: &EncodeOptions) -> Result<EncodedText<'_>> {
        let info = self.run(frame, options)?;
        crate::base64::encode_into(&self.out, &mut self.text);
        Ok(EncodedText { text: &self.text, info })
    }

    /// Encode `frame` as a `data:<mime>;base64,…` URL.
    pub fn encode_data_url(&mut self, frame: &Frame, options: &EncodeOptions) -> Result<EncodedText<'_>> {
        let info = self.run(frame, options)?;
        crate::base64::data_url_into(info.format.mime(), &self.out, &mut self.text);
        Ok(EncodedText { text: &self.text, info })
    }

    /// The bytes produced by the most recent successful encode.
    pub fn bytes(&self) -> &[u8] {
        &self.out
    }
}

/// Encode a frame. Convenient for one-offs; in a loop, reuse an [`Encoder`] instead.
pub fn encode(frame: &Frame, options: &EncodeOptions) -> Result<Vec<u8>> {
    let mut e = Encoder::new();
    e.run(frame, options)?;
    Ok(e.out)
}

/// Encode a frame and return it as base64 text.
pub fn encode_base64(frame: &Frame, options: &EncodeOptions) -> Result<String> {
    let mut e = Encoder::new();
    e.encode_base64(frame, options)?;
    Ok(e.text)
}

/// Encode a frame and return it as a `data:` URL.
pub fn encode_data_url(frame: &Frame, options: &EncodeOptions) -> Result<String> {
    let mut e = Encoder::new();
    e.encode_data_url(frame, options)?;
    Ok(e.text)
}

#[cfg(test)]
mod tests;
