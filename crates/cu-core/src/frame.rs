//! Captured screen frames.

use std::sync::Arc;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::{DisplayId, Point, Rect, WindowId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelFormat {
    /// 4 bytes per pixel, B G R A — what macOS hands back natively.
    Bgra8,
    /// 4 bytes per pixel, R G B A.
    Rgba8,
}

impl PixelFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        4
    }
}

/// An immutable captured image. Cloning is cheap: the pixel buffer is shared.
#[derive(Debug, Clone)]
pub struct Frame {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes per row; may exceed `width * 4` because of row padding.
    pub stride: usize,
    pub format: PixelFormat,
    /// The region of the global point space this frame covers.
    pub bounds: Rect,
    pub data: Arc<[u8]>,
    pub captured_at: SystemTime,
    /// Monotonic counter from the capture backend; equal values mean the same frame.
    pub sequence: u64,
}

impl Frame {
    /// Build a frame from a tightly packed or padded buffer. Panics if `data` is too short.
    pub fn new(
        width: u32,
        height: u32,
        stride: usize,
        format: PixelFormat,
        bounds: Rect,
        data: impl Into<Arc<[u8]>>,
    ) -> Self {
        let data = data.into();
        assert!(stride >= width as usize * 4, "stride smaller than a row");
        assert!(
            height == 0 || data.len() >= stride * (height as usize - 1) + width as usize * 4,
            "pixel buffer too short"
        );
        Self { width, height, stride, format, bounds, data, captured_at: SystemTime::now(), sequence: 0 }
    }

    /// Horizontal pixels per point.
    #[inline]
    pub fn scale_x(&self) -> f64 {
        if self.bounds.width > 0.0 {
            self.width as f64 / self.bounds.width
        } else {
            1.0
        }
    }

    /// Vertical pixels per point.
    #[inline]
    pub fn scale_y(&self) -> f64 {
        if self.bounds.height > 0.0 {
            self.height as f64 / self.bounds.height
        } else {
            1.0
        }
    }

    /// Map a pixel coordinate in this frame to a global point (pixel centre).
    #[inline]
    pub fn pixel_to_point(&self, px: f64, py: f64) -> Point {
        Point::new(self.bounds.x + px / self.scale_x(), self.bounds.y + py / self.scale_y())
    }

    /// Map a global point to a pixel coordinate in this frame (may be out of range).
    #[inline]
    pub fn point_to_pixel(&self, p: Point) -> (f64, f64) {
        ((p.x - self.bounds.x) * self.scale_x(), (p.y - self.bounds.y) * self.scale_y())
    }

    /// The pixels of row `y`, without padding.
    #[inline]
    pub fn row(&self, y: u32) -> &[u8] {
        let start = y as usize * self.stride;
        &self.data[start..start + self.width as usize * 4]
    }

    /// The pixel at (`x`, `y`) as `[r, g, b, a]` regardless of the stored format.
    #[inline]
    pub fn rgba(&self, x: u32, y: u32) -> [u8; 4] {
        let i = y as usize * self.stride + x as usize * 4;
        let p = &self.data[i..i + 4];
        match self.format {
            PixelFormat::Rgba8 => [p[0], p[1], p[2], p[3]],
            PixelFormat::Bgra8 => [p[2], p[1], p[0], p[3]],
        }
    }

    /// Copy out a tightly packed RGBA buffer.
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.width as usize * self.height as usize * 4);
        for y in 0..self.height {
            let row = self.row(y);
            match self.format {
                PixelFormat::Rgba8 => out.extend_from_slice(row),
                PixelFormat::Bgra8 => {
                    out.extend(row.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]))
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureTarget {
    #[default]
    MainDisplay,
    Display(DisplayId),
    Window(WindowId),
    /// A region in global points; may span displays if the backend supports it.
    Region(Rect),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CaptureOptions {
    #[serde(default)]
    pub target: CaptureTarget,
    /// Downscale so neither dimension exceeds this many pixels. `None` keeps native resolution.
    #[serde(default)]
    pub max_dimension: Option<u32>,
    #[serde(default)]
    pub show_cursor: bool,
    /// Accept a cached frame no older than this many milliseconds (0 = force a fresh capture).
    #[serde(default)]
    pub max_age_ms: u32,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        Self { target: CaptureTarget::MainDisplay, max_dimension: None, show_cursor: false, max_age_ms: 0 }
    }
}

impl CaptureOptions {
    pub fn target(target: CaptureTarget) -> Self {
        Self { target, ..Self::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinate_mapping_and_formats() {
        // 4x2 px frame covering a 2x1 pt region at (100, 50): scale 2.
        let mut data = vec![0u8; 4 * 2 * 4];
        data[..4].copy_from_slice(&[10, 20, 30, 255]); // BGRA
        let f = Frame::new(4, 2, 16, PixelFormat::Bgra8, Rect::new(100.0, 50.0, 2.0, 1.0), data);
        assert_eq!(f.scale_x(), 2.0);
        assert_eq!(f.rgba(0, 0), [30, 20, 10, 255]);
        assert_eq!(f.pixel_to_point(2.0, 1.0), Point::new(101.0, 50.5));
        assert_eq!(f.point_to_pixel(Point::new(101.0, 50.5)), (2.0, 1.0));
        assert_eq!(&f.to_rgba()[..4], &[30, 20, 10, 255]);
    }
}
