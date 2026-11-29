//! A captured frame together with its encoded form.

use std::path::Path;

use cu_core::{Frame, Point, Result};
use cu_image::encode::EncodeInfo;
use cu_image::Format;

/// A screenshot: the raw [`Frame`] and the same image encoded (PNG by default), ready to
/// write to disk or send to a model.
///
/// The encoded image may be smaller than the frame when the encode options ask for a fit;
/// [`to_point`](Self::to_point) maps a coordinate on the encoded image back to the global
/// point it shows, which is what a click needs.
#[derive(Debug, Clone)]
pub struct Screenshot {
    /// The captured pixels. Cloning is cheap; the buffer is shared.
    pub frame: Frame,
    /// The encoded image.
    pub bytes: Vec<u8>,
    /// Format, size and the screen region of the encoded image.
    pub info: EncodeInfo,
}

impl Screenshot {
    /// The encoded format.
    pub fn format(&self) -> Format {
        self.info.format
    }

    /// The media type of [`bytes`](Self::bytes), e.g. `image/png`.
    pub fn mime(&self) -> &'static str {
        self.info.format.mime()
    }

    /// Width of the encoded image in pixels.
    pub fn width(&self) -> u32 {
        self.info.width
    }

    /// Height of the encoded image in pixels.
    pub fn height(&self) -> u32 {
        self.info.height
    }

    /// The encoded image as standard base64.
    pub fn base64(&self) -> String {
        cu_image::base64::encode(&self.bytes)
    }

    /// The encoded image as a `data:` URL.
    pub fn data_url(&self) -> String {
        cu_image::base64::data_url(self.mime(), &self.bytes)
    }

    /// Map a pixel coordinate on the encoded image to the global point it shows.
    pub fn to_point(&self, x: f64, y: f64) -> Point {
        self.info.to_point(x, y)
    }

    /// Map a global point to a pixel coordinate on the encoded image.
    pub fn from_point(&self, p: Point) -> (f64, f64) {
        self.info.from_point(p)
    }

    /// Write the encoded image to `path`. Screenshots show whatever is on screen; keep them
    /// somewhere private.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        Ok(std::fs::write(path, &self.bytes)?)
    }
}
