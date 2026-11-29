//! Fast frame encoding, scaling, diffing and annotation.
//!
//! Everything here is pure Rust, platform independent, and works on [`cu_core::Frame`]. The
//! point of the crate is to make the part of a computer-use loop that happens *after* capture
//! cheap: on a Retina display, a naive PNG encode plus base64 costs 100+ ms, far more than the
//! capture itself.
//!
//! * [`convert`] — BGRA↔RGBA and →RGB with NEON / SSSE3 / AVX2 and a scalar reference.
//! * [`scale`] — 2× box downscale, separable area / bilinear / Catmull-Rom / Lanczos resampling,
//!   and [`scale::Fit`] helpers that shrink a frame to a model's vision limits.
//! * [`encode`](mod@encode) — multi-threaded PNG, JPEG and QOI (plus lossless WebP), behind one
//!   [`encode::encode`] call or a reusable [`encode::Encoder`] that can also downscale first;
//!   [`base64`] output and data URLs.
//! * [`decode`] — PNG / JPEG / QOI / WebP back into a `Frame`.
//! * [`diff`] — equality, hashes, dirty rectangles, a "screen has settled" detector.
//! * [`annotate`] — rectangles, labels, cursor markers and set-of-marks overlays.
//!
//! Measured numbers and the reasoning behind each library choice are in `BENCHMARKS.md`.
//!
//! Coordinates follow `cu-core`: [`cu_core::Rect`] is in global points, and [`PixelRect`] is in
//! pixels of one particular frame.

#![warn(missing_docs)]

pub mod annotate;
pub mod base64;
pub mod convert;
pub mod decode;
pub mod diff;
pub mod encode;
mod font;
pub mod scale;
pub mod synth;
mod util;

pub use annotate::{Canvas, Color, Mark, MarkStyle};
pub use diff::{DiffOptions, FrameDiff, SettleDetector, SettleOptions};
pub use encode::{
    encode, EncodeOptions, Encoded, Encoder, Format, JpegOptions, PngCompression, PngFilter, PngOptions,
};
pub use scale::{Filter, Fit, Scaled};
pub use util::{crop, crop_pixels, PixelRect};
