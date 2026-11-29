//! The mouse cursor for the CoreGraphics fallback, whose captures never include it.
//!
//! ScreenCaptureKit composites the cursor itself (`showsCursor`); only when it is unavailable
//! does a capture come from `CGDisplayCreateImage` / `CGWindowListCreateImage`, and then the
//! cursor is drawn on top here. Everything is read-only: the cursor is never moved or changed.

use std::time::Duration;

use cu_core::Rect;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSCursor;
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGEvent, CGImage};

use super::main_thread;

/// How long to wait for a busy main thread before capturing without a cursor.
const PATIENCE: Duration = Duration::from_millis(20);

/// The cursor as it is on screen right now.
pub(crate) struct Cursor {
    pub image: CFRetained<CGImage>,
    /// The area the image covers, in global points (already offset by the hot spot).
    pub frame: Rect,
}

/// A cursor image and its hot spot / size in points, carried back from the main thread.
struct Sprite(CFRetained<CGImage>, CGPoint, CGSize);
// SAFETY: a CGImage is immutable and may be used and released from any thread.
unsafe impl Send for Sprite {}

/// The current system cursor and where it is, or `None` if the system will not say (no window
/// server session, or the main thread is too busy to ask AppKit in time).
pub(crate) fn current() -> Option<Cursor> {
    // The location of a fresh event is the cursor position in global display coordinates
    // (origin top-left of the main display). Reading it needs no permission.
    let location = CGEvent::location(Some(&*CGEvent::new(None)?));
    let Sprite(image, hot_spot, size) = main_thread::run(PATIENCE, |_| {
        autoreleasepool(|_| {
            // The cursor of whichever app is in front; this process's own cursor (an arrow)
            // when the system does not tell.
            #[allow(deprecated)]
            let cursor = NSCursor::currentSystemCursor().unwrap_or_else(NSCursor::arrowCursor);
            let picture = cursor.image();
            // SAFETY: a null proposed rect and no context / hints are allowed and select the
            // image's best representation.
            let image =
                unsafe { picture.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None) }?;
            Some(Sprite(CFRetained::from(image), cursor.hotSpot(), picture.size()))
        })
    })??;
    if !(size.width > 0.0 && size.height > 0.0) {
        return None;
    }
    Some(Cursor {
        image,
        frame: Rect::new(location.x - hot_spot.x, location.y - hot_spot.y, size.width, size.height),
    })
}

/// Where to draw a cursor covering `cursor` (global points) in a bitmap context of
/// `width` × `height` pixels that shows `bounds`. Bitmap contexts have their origin at the
/// bottom-left. `None` when the cursor is entirely outside the captured area.
pub(crate) fn placement(cursor: Rect, bounds: Rect, width: u32, height: u32) -> Option<CGRect> {
    if bounds.is_empty() || !cursor.intersects(&bounds) {
        return None;
    }
    let (sx, sy) = (f64::from(width) / bounds.width, f64::from(height) / bounds.height);
    let left = (cursor.x - bounds.x) * sx;
    let top = (cursor.y - bounds.y) * sy;
    let (w, h) = (cursor.width * sx, cursor.height * sy);
    Some(CGRect::new(CGPoint::new(left, f64::from(height) - top - h), CGSize::new(w, h)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_scales_offsets_and_flips() {
        // A 2x display at (100, 50), 200x100 pt, captured at native 400x200 px.
        let bounds = Rect::new(100.0, 50.0, 200.0, 100.0);
        let at = placement(Rect::new(110.0, 60.0, 16.0, 16.0), bounds, 400, 200).unwrap();
        assert_eq!((at.origin.x, at.origin.y, at.size.width, at.size.height), (20.0, 148.0, 32.0, 32.0));
        // Downscaled capture: half the pixels.
        let at = placement(Rect::new(110.0, 60.0, 16.0, 16.0), bounds, 200, 100).unwrap();
        assert_eq!((at.origin.x, at.origin.y, at.size.width, at.size.height), (10.0, 74.0, 16.0, 16.0));
        // Partly outside still draws (clipped by the context); fully outside does not.
        assert!(placement(Rect::new(95.0, 45.0, 16.0, 16.0), bounds, 400, 200).is_some());
        assert!(placement(Rect::new(0.0, 0.0, 16.0, 16.0), bounds, 400, 200).is_none());
        assert!(placement(Rect::new(110.0, 60.0, 16.0, 16.0), Rect::default(), 400, 200).is_none());
    }

    #[test]
    fn the_system_cursor_is_readable_or_absent() {
        // Read-only: asks where the cursor is and what it looks like.
        match current() {
            Some(cursor) => {
                assert!(cursor.frame.width > 0.0 && cursor.frame.height > 0.0, "{:?}", cursor.frame);
                assert!(cursor.frame.width <= 512.0 && cursor.frame.height <= 512.0);
                assert!(CGImage::width(Some(&cursor.image)) > 0);
                eprintln!("cursor at {:?}", cursor.frame);
            }
            None => eprintln!("skipped: no cursor available in this session"),
        }
    }
}
