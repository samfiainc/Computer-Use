//! [`ScreenCapture`] from the VNC framebuffer.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cu_core::{
    CaptureOptions, CaptureTarget, DisplayId, DisplayInfo, Error, Frame, Rect, Result, ScreenCapture,
};
use serde_json::{json, Value};

use super::client::VncClient;
use crate::guest::Guest;

/// The guest's display, read from QEMU's VNC server instead of the guest's screenshot
/// endpoint.
///
/// `capture` copies nothing over the network: it returns the local framebuffer the
/// [`VncClient`] keeps current, cropped or scaled as asked. `Frame::sequence` is the
/// framebuffer's damage sequence, so two captures of an unchanged screen return equal
/// sequences (and share their pixels), and polling `capture` every few milliseconds is a
/// cheap way to watch for the screen to settle.
///
/// The pointer is not part of the picture: the guest draws it on a hardware cursor plane
/// that QEMU hands to VNC viewers separately, so `show_cursor` has no effect and moving the
/// pointer alone is not damage. Window targets still ask the guest (over HTTP) where the
/// window is.
#[derive(Debug)]
pub struct VncScreen {
    vnc: Arc<VncClient>,
    guest: Arc<Guest>,
    /// The last cropped / scaled result with the full frame's sequence and its options.
    shaped: Mutex<Option<(u64, CaptureOptions, Frame)>>,
}

impl VncScreen {
    pub fn new(vnc: Arc<VncClient>, guest: Arc<Guest>) -> Self {
        Self { vnc, guest, shaped: Mutex::new(None) }
    }

    /// The underlying client, for [`VncClient::wait_stable`] and friends.
    pub fn client(&self) -> &Arc<VncClient> {
        &self.vnc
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

impl ScreenCapture for VncScreen {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        let (w, h) = match self.vnc.size() {
            Some(size) => size,
            // Not connected yet: `frame` waits for the connection or says why there is none.
            None => self.vnc.frame(Duration::ZERO).map(|f| (f.width, f.height))?,
        };
        Ok(vec![DisplayInfo {
            id: DisplayId(0),
            bounds: Rect::new(0.0, 0.0, f64::from(w), f64::from(h)),
            scale: 1.0,
            is_main: true,
            name: Some("OSWorld guest".into()),
        }])
    }

    fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        let full = self.vnc.frame(Duration::from_millis(u64::from(options.max_age_ms)))?;
        let whole =
            matches!(options.target, CaptureTarget::MainDisplay | CaptureTarget::Display(DisplayId(0)));
        let fits =
            options.max_dimension.is_none_or(|max| max == 0 || (full.width <= max && full.height <= max));
        if whole && fits {
            return Ok(full);
        }
        // A window can move without the screen changing only if it is not visible, so its
        // crop is not cached; everything else is a pure function of the pixels.
        let cacheable = !matches!(options.target, CaptureTarget::Window(_));
        if cacheable {
            let cached = self.shaped.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((sequence, cached_options, frame)) = cached.as_ref() {
                if *sequence == full.sequence && cached_options == options {
                    return Ok(frame.clone());
                }
            }
        }
        let mut frame = crate::screen::shape(&full, options, |id| self.window_bounds(id))?;
        frame.sequence = full.sequence;
        frame.captured_at = full.captured_at;
        if cacheable {
            *self.shaped.lock().unwrap_or_else(|e| e.into_inner()) =
                Some((full.sequence, *options, frame.clone()));
        }
        Ok(frame)
    }

    fn has_permission(&self) -> Option<bool> {
        Some(true)
    }
}
