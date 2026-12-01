//! [`ScreenCapture`] over the guest's `GET /screenshot`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cu_core::{
    CaptureOptions, CaptureTarget, DisplayId, DisplayInfo, Error, Frame, Rect, Result, ScreenCapture,
};
use serde_json::{json, Value};

use crate::guest::Guest;

/// The guest's single display.
#[derive(Debug)]
pub struct GuestScreen {
    guest: Arc<Guest>,
    sequence: AtomicU64,
    /// The last full-screen frame with when it was taken, for `max_age_ms`.
    last: Mutex<Option<(Instant, Frame)>>,
}

/// Place a decoded screenshot on the guest's display: one pixel per point from the origin.
pub fn frame_from_png(png: &[u8]) -> Result<Frame> {
    cu_image::decode::decode(png)
}

/// Apply a capture's target and size limit to a full-screen frame. `window` resolves a
/// window id to its bounds.
pub fn shape(
    full: &Frame,
    options: &CaptureOptions,
    window: impl FnOnce(u32) -> Result<Rect>,
) -> Result<Frame> {
    let frame = match options.target {
        CaptureTarget::MainDisplay => full.clone(),
        CaptureTarget::Display(DisplayId(0)) => full.clone(),
        CaptureTarget::Display(DisplayId(n)) => return Err(Error::NotFound(format!("display {n}"))),
        CaptureTarget::Region(rect) => cu_image::crop(full, rect)?,
        CaptureTarget::Window(id) => cu_image::crop(full, window(id.0)?)?,
    };
    match options.max_dimension {
        Some(max) if max > 0 && (frame.width > max || frame.height > max) => {
            Ok(cu_image::scale::fit_max_dimension(&frame, max, cu_image::Filter::Auto)?.frame)
        }
        _ => Ok(frame),
    }
}

impl GuestScreen {
    pub fn new(guest: Arc<Guest>) -> Self {
        Self { guest, sequence: AtomicU64::new(0), last: Mutex::new(None) }
    }

    fn full(&self, max_age_ms: u32) -> Result<Frame> {
        if max_age_ms > 0 {
            let cached = self.last.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, frame)) = cached.as_ref() {
                if at.elapsed().as_millis() <= u128::from(max_age_ms) {
                    return Ok(frame.clone());
                }
            }
        }
        let mut frame = frame_from_png(&self.guest.screenshot_png()?)?;
        frame.sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), frame.clone()));
        Ok(frame)
    }

    fn window_bounds(&self, id: u32) -> Result<Rect> {
        let windows = self.guest.call_one(json!({ "op": "windows" }))?;
        windows
            .as_array()
            .into_iter()
            .flatten()
            .find(|w| w.get("id").and_then(Value::as_u64) == Some(u64::from(id)))
            .map(crate::apps::window_bounds)
            .ok_or_else(|| Error::NotFound(format!("window {id}")))
    }
}

impl ScreenCapture for GuestScreen {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        let v = self.guest.call_one(json!({ "op": "screen" }))?;
        let (w, h) = match (v.get(0).and_then(Value::as_f64), v.get(1).and_then(Value::as_f64)) {
            (Some(w), Some(h)) => (w, h),
            _ => return Err(Error::other("guest returned a malformed screen size")),
        };
        Ok(vec![DisplayInfo {
            id: DisplayId(0),
            bounds: Rect::new(0.0, 0.0, w, h),
            scale: 1.0,
            is_main: true,
            name: Some(if self.guest.is_local() { "X11 desktop" } else { "OSWorld guest" }.into()),
        }])
    }

    fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        let full = self.full(options.max_age_ms)?;
        shape(&full, options, |id| self.window_bounds(id))
    }

    fn has_permission(&self) -> Option<bool> {
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::{PixelFormat, WindowId};

    /// A 64x40 frame whose pixel (x, y) is (x, y, 0, 255).
    fn gradient() -> Frame {
        let (w, h) = (64u32, 40u32);
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[x as u8, y as u8, 0, 255]);
            }
        }
        Frame::new(w, h, w as usize * 4, PixelFormat::Rgba8, Rect::new(0.0, 0.0, 64.0, 40.0), data)
    }

    fn no_window(_: u32) -> Result<Rect> {
        Err(Error::NotFound("window".into()))
    }

    #[test]
    fn png_round_trip_is_one_pixel_per_point() {
        let png = cu_image::encode::encode(&gradient(), &cu_image::encode::EncodeOptions::png()).unwrap();
        let frame = frame_from_png(&png).unwrap();
        assert_eq!((frame.width, frame.height), (64, 40));
        assert_eq!(frame.bounds, Rect::new(0.0, 0.0, 64.0, 40.0));
        assert_eq!(frame.rgba(10, 7), [10, 7, 0, 255]);
        assert!(frame_from_png(b"not a png").is_err());
    }

    #[test]
    fn targets_and_limits() {
        let full = gradient();
        let whole = shape(&full, &CaptureOptions::default(), no_window).unwrap();
        assert_eq!((whole.width, whole.height), (64, 40));

        let region = CaptureOptions::target(CaptureTarget::Region(Rect::new(8.0, 4.0, 16.0, 10.0)));
        let cropped = shape(&full, &region, no_window).unwrap();
        assert_eq!((cropped.width, cropped.height), (16, 10));
        assert_eq!(cropped.bounds, Rect::new(8.0, 4.0, 16.0, 10.0));
        assert_eq!(cropped.rgba(0, 0), [8, 4, 0, 255]);

        let window = CaptureOptions::target(CaptureTarget::Window(WindowId(7)));
        let by_window = shape(&full, &window, |id| {
            assert_eq!(id, 7);
            Ok(Rect::new(32.0, 20.0, 32.0, 20.0))
        })
        .unwrap();
        assert_eq!(by_window.rgba(0, 0), [32, 20, 0, 255]);
        assert!(shape(&full, &window, no_window).is_err());

        // Downscaling keeps the bounds, so pixel-to-point mapping still lands on the screen.
        let small =
            shape(&full, &CaptureOptions { max_dimension: Some(32), ..Default::default() }, no_window)
                .unwrap();
        assert_eq!((small.width, small.height), (32, 20));
        assert_eq!(small.bounds, full.bounds);
        assert_eq!(small.pixel_to_point(16.0, 10.0), cu_core::Point::new(32.0, 20.0));

        let other = CaptureOptions::target(CaptureTarget::Display(DisplayId(3)));
        assert!(shape(&full, &other, no_window).is_err());
    }
}
