//! CoreGraphics one-shot capture (legacy fallback) and `CGImage` → `Frame` conversion.

use std::ffi::c_void;
use std::sync::Arc;
use std::time::SystemTime;

use cu_core::{Error, Frame, PixelFormat, Rect, Result};
use objc2_core_foundation::{CFDictionary, CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, kCGWindowBounds, CGBitmapContextCreate, CGBitmapInfo, CGColorSpace, CGContext,
    CGDataProvider, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo, CGInterpolationQuality,
    CGRectMakeWithDictionaryRepresentation, CGRectNull, CGWindowID, CGWindowImageOption,
    CGWindowListCopyWindowInfo, CGWindowListOption,
};

use super::cursor::{self, Cursor};
use crate::pixels;

/// Current bounds of a window in global points, or `None` if no such window exists. Needs no
/// permission.
pub(crate) fn window_bounds(window: CGWindowID) -> Option<Rect> {
    let list = CGWindowListCopyWindowInfo(CGWindowListOption::OptionIncludingWindow, window)?;
    if list.count() < 1 {
        return None;
    }
    // SAFETY: index 0 is in range; the array holds CFDictionary window descriptions that stay
    // alive as long as `list`.
    let info = unsafe { list.value_at_index(0).cast::<CFDictionary>().as_ref() }?;
    // SAFETY: `kCGWindowBounds` is a valid CFString key constant.
    let key: *const c_void = unsafe { kCGWindowBounds } as *const _ as *const c_void;
    // SAFETY: the value for kCGWindowBounds is documented to be a CFDictionary rectangle.
    let bounds = unsafe { info.value(key).cast::<CFDictionary>().as_ref() }?;
    let mut rect = CGRect::default();
    // SAFETY: `rect` is a valid out-pointer.
    unsafe { CGRectMakeWithDictionaryRepresentation(Some(bounds), &mut rect) }
        .then(|| Rect::new(rect.origin.x, rect.origin.y, rect.size.width, rect.size.height))
}

/// Capture a display with `CGDisplayCreateImage`. The cursor is never included; pass one to
/// [`image_to_frame`] to have it drawn.
#[allow(deprecated)]
pub(crate) fn display_image(display: u32) -> Result<CFRetained<CGImage>> {
    objc2_core_graphics::CGDisplayCreateImage(display)
        .ok_or_else(|| Error::other(format!("CGDisplayCreateImage failed for display {display}")))
}

/// Capture one window, without its shadow, with `CGWindowListCreateImage`.
#[allow(deprecated)]
pub(crate) fn window_image(window: CGWindowID) -> Result<CFRetained<CGImage>> {
    // SAFETY: reading an immutable extern constant.
    let null_rect = unsafe { CGRectNull };
    objc2_core_graphics::CGWindowListCreateImage(
        null_rect,
        CGWindowListOption::OptionIncludingWindow,
        window,
        CGWindowImageOption::BoundsIgnoreFraming | CGWindowImageOption::BestResolution,
    )
    .ok_or_else(|| Error::other(format!("CGWindowListCreateImage failed for window {window}")))
}

/// True when the image's backing store is already 8-bit BGRA (alpha first, little endian).
fn is_native_bgra(image: &CGImage) -> bool {
    let info = CGImage::bitmap_info(Some(image));
    let alpha = info.0 & CGBitmapInfo::AlphaInfoMask.0;
    CGImage::bits_per_pixel(Some(image)) == 32
        && CGImage::bits_per_component(Some(image)) == 8
        && info.0 & CGBitmapInfo::ByteOrderInfoMask.0 == CGImageByteOrderInfo::Order32Little.0
        && (alpha == CGImageAlphaInfo::PremultipliedFirst.0 || alpha == CGImageAlphaInfo::NoneSkipFirst.0)
}

/// Convert a `CGImage` into a frame of `width` × `height` pixels covering `bounds`.
///
/// Images that are already 8-bit BGRA at the requested size are copied row by row; anything
/// else (other layouts, wide colour, or a different size) is redrawn by CoreGraphics into an
/// sRGB BGRA bitmap, which also performs the scaling. A `cursor` is drawn on top where it
/// overlaps `bounds`.
pub(crate) fn image_to_frame(
    image: &CGImage,
    width: u32,
    height: u32,
    bounds: Rect,
    format: PixelFormat,
    sequence: u64,
    cursor: Option<&Cursor>,
) -> Result<Frame> {
    let (src_w, src_h) = (CGImage::width(Some(image)), CGImage::height(Some(image)));
    if src_w == 0 || src_h == 0 || width == 0 || height == 0 {
        return Err(Error::other("captured image is empty"));
    }
    let (stride, len) = bitmap_size(width, height)
        .ok_or_else(|| Error::InvalidArgument(format!("a {width}x{height} frame does not fit in memory")))?;
    let mut data = pixels::zeroed(len);
    let out = Arc::get_mut(&mut data).expect("fresh buffer is unique");

    let overlay = cursor.and_then(|c| Some((&*c.image, cursor::placement(c.frame, bounds, width, height)?)));
    let direct =
        overlay.is_none() && (src_w, src_h) == (width as usize, height as usize) && is_native_bgra(image);
    let copied = direct && copy_backing_store(image, out, stride, width, height);
    if !copied {
        draw(image, overlay, out, stride, width, height)?;
    }
    if format == PixelFormat::Rgba8 {
        pixels::swap_red_blue_in_place(out, stride, width, height);
    }
    Ok(Frame { width, height, stride, format, bounds, data, captured_at: SystemTime::now(), sequence })
}

/// Stride and byte length of a tightly packed `width` × `height` BGRA bitmap, or `None` if it
/// does not fit in `usize` (a wrapped length would make CoreGraphics write past the buffer).
fn bitmap_size(width: u32, height: u32) -> Option<(usize, usize)> {
    let stride = (width as usize).checked_mul(4)?;
    Some((stride, stride.checked_mul(height as usize)?))
}

fn copy_backing_store(image: &CGImage, out: &mut [u8], stride: usize, width: u32, height: u32) -> bool {
    let Some(bytes) = CGImage::data_provider(Some(image)).and_then(|p| CGDataProvider::data(Some(&p))) else {
        return false;
    };
    let src_stride = CGImage::bytes_per_row(Some(image));
    if src_stride < stride || bytes.len() < pixels::required_len(src_stride, width, height) {
        return false;
    }
    // SAFETY: `bytes` is an immutable CFData we own for the duration of the borrow.
    let src = unsafe { bytes.as_bytes_unchecked() };
    pixels::copy_rows(src, src_stride, out, stride, width, height, false);
    true
}

/// Draw `image` scaled to fill a `width` × `height` BGRA bitmap in `out`, then `overlay` (an
/// image and its rectangle in bitmap coordinates, origin bottom-left) on top.
fn draw(
    image: &CGImage,
    overlay: Option<(&CGImage, CGRect)>,
    out: &mut [u8],
    stride: usize,
    width: u32,
    height: u32,
) -> Result<()> {
    // SAFETY: reading an immutable extern constant.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
        .or_else(CGColorSpace::new_device_rgb)
        .ok_or_else(|| Error::other("could not create an RGB colour space"))?;
    let info = CGImageByteOrderInfo::Order32Little.0 | CGImageAlphaInfo::PremultipliedFirst.0;
    let fits = stride >= width as usize * 4
        && stride.checked_mul(height as usize).is_some_and(|needed| out.len() >= needed);
    if !fits {
        return Err(Error::InvalidArgument("bitmap buffer too small for the requested size".into()));
    }
    // SAFETY: `out` holds at least `stride * height` writable bytes (checked above) and outlives
    // `context`, which is dropped before this function returns.
    let context = unsafe {
        CGBitmapContextCreate(
            out.as_mut_ptr().cast(),
            width as usize,
            height as usize,
            8,
            stride,
            Some(&space),
            info,
        )
    }
    .ok_or_else(|| Error::other("could not create a bitmap context"))?;
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(f64::from(width), f64::from(height)));
    CGContext::draw_image(Some(&context), rect, Some(image));
    if let Some((sprite, at)) = overlay {
        CGContext::draw_image(Some(&context), at, Some(sprite));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_foundation::CFData;
    use objc2_core_graphics::CGColorRenderingIntent;

    /// An opaque image whose pixel (x, y) is r = 8x, g = 8y, b = 100, in the given layout.
    fn make_image(width: usize, height: usize, padding: usize, bgra: bool) -> CFRetained<CGImage> {
        let stride = width * 4 + padding;
        let mut bytes = vec![0xEEu8; stride * height];
        for y in 0..height {
            for x in 0..width {
                let (r, g, b) = ((x * 8) as u8, (y * 8) as u8, 100u8);
                let px = if bgra { [b, g, r, 255] } else { [r, g, b, 255] };
                bytes[y * stride + x * 4..][..4].copy_from_slice(&px);
            }
        }
        let data = CFData::from_bytes(&bytes);
        let provider = CGDataProvider::with_cf_data(Some(&data)).unwrap();
        let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).unwrap();
        let info = if bgra {
            CGBitmapInfo(CGImageByteOrderInfo::Order32Little.0 | CGImageAlphaInfo::NoneSkipFirst.0)
        } else {
            CGBitmapInfo(CGImageAlphaInfo::NoneSkipLast.0)
        };
        unsafe {
            CGImage::new(
                width,
                height,
                8,
                32,
                stride,
                Some(&space),
                info,
                Some(&provider),
                std::ptr::null(),
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
        }
        .unwrap()
    }

    #[test]
    fn native_bgra_images_are_copied_exactly() {
        let image = make_image(9, 5, 12, true);
        assert!(is_native_bgra(&image));
        let bounds = Rect::new(1.0, 2.0, 9.0, 5.0);
        let frame = image_to_frame(&image, 9, 5, bounds, PixelFormat::Bgra8, 7, None).unwrap();
        assert_eq!((frame.width, frame.height, frame.stride, frame.sequence), (9, 5, 36, 7));
        for y in 0..5u32 {
            for x in 0..9u32 {
                assert_eq!(frame.rgba(x, y), [(x * 8) as u8, (y * 8) as u8, 100, 255]);
            }
        }
        let rgba = image_to_frame(&image, 9, 5, bounds, PixelFormat::Rgba8, 7, None).unwrap();
        assert_eq!(&rgba.row(4)[8 * 4..], &[64, 32, 100, 255]);
    }

    #[test]
    fn other_layouts_are_redrawn_top_row_first() {
        let image = make_image(9, 5, 0, false);
        assert!(!is_native_bgra(&image));
        let frame =
            image_to_frame(&image, 9, 5, Rect::new(0.0, 0.0, 9.0, 5.0), PixelFormat::Bgra8, 1, None).unwrap();
        for (x, y) in [(0u32, 0u32), (8, 0), (0, 4), (8, 4), (3, 2)] {
            let [r, g, b, a] = frame.rgba(x, y);
            let close = |got: u8, want: u32| (i32::from(got) - want as i32).abs() <= 2;
            assert!(
                close(r, x * 8) && close(g, y * 8) && close(b, 100) && a == 255,
                "({x},{y}) = {:?}",
                [r, g, b, a]
            );
        }
    }

    #[test]
    fn a_different_size_is_scaled_by_coregraphics() {
        let image = make_image(16, 8, 0, true);
        let frame = image_to_frame(&image, 8, 4, Rect::new(0.0, 0.0, 16.0, 8.0), PixelFormat::Bgra8, 1, None)
            .unwrap();
        assert_eq!((frame.width, frame.height, frame.stride), (8, 4, 32));
        assert_eq!(frame.scale_x(), 0.5);
        // Gradient direction survives: red grows with x, green with y.
        assert!(frame.rgba(7, 0)[0] > frame.rgba(0, 0)[0] + 60);
        assert!(frame.rgba(0, 3)[1] > frame.rgba(0, 0)[1] + 20);
        assert!(frame.data.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    /// A solid opaque BGRA image.
    fn solid(width: usize, height: usize, bgra: [u8; 4]) -> CFRetained<CGImage> {
        let bytes: Vec<u8> = std::iter::repeat_n(bgra, width * height).flatten().collect();
        let data = CFData::from_bytes(&bytes);
        let provider = CGDataProvider::with_cf_data(Some(&data)).unwrap();
        let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).unwrap();
        let info = CGBitmapInfo(CGImageByteOrderInfo::Order32Little.0 | CGImageAlphaInfo::NoneSkipFirst.0);
        unsafe {
            CGImage::new(
                width,
                height,
                8,
                32,
                width * 4,
                Some(&space),
                info,
                Some(&provider),
                std::ptr::null(),
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
        }
        .unwrap()
    }

    #[test]
    fn a_cursor_is_drawn_where_it_is_on_screen() {
        // A blue 16x8 pt display at (100, 50) captured at 2 px/pt, with a red 4x2 pt cursor
        // whose top-left is at (104, 52): pixels x 8..16, y 4..8 from the top.
        let screen = solid(32, 16, [255, 0, 0, 255]);
        let sprite = Cursor { image: solid(8, 4, [0, 0, 255, 255]), frame: Rect::new(104.0, 52.0, 4.0, 2.0) };
        let bounds = Rect::new(100.0, 50.0, 16.0, 8.0);
        let frame = image_to_frame(&screen, 32, 16, bounds, PixelFormat::Bgra8, 1, Some(&sprite)).unwrap();
        let is = |x, y, red: bool| {
            let [r, _, b, a] = frame.rgba(x, y);
            a == 255 && if red { r > 200 && b < 50 } else { b > 200 && r < 50 }
        };
        assert!(is(9, 5, true) && is(14, 6, true), "inside the cursor: {:?}", frame.rgba(9, 5));
        assert!(is(6, 5, false) && is(17, 5, false) && is(10, 2, false) && is(10, 9, false));
        // Same capture scaled down by CoreGraphics: the cursor scales with it.
        let small = image_to_frame(&screen, 16, 8, bounds, PixelFormat::Rgba8, 1, Some(&sprite)).unwrap();
        assert!(small.rgba(5, 2)[0] > 200 && small.rgba(1, 2)[2] > 200 && small.rgba(5, 5)[2] > 200);
        // A cursor on another display leaves the direct-copy path untouched.
        let elsewhere = Cursor { frame: Rect::new(0.0, 0.0, 4.0, 2.0), ..sprite };
        let plain = image_to_frame(&screen, 32, 16, bounds, PixelFormat::Bgra8, 1, Some(&elsewhere)).unwrap();
        assert!(plain.data.as_chunks::<4>().0.iter().all(|p| *p == [255, 0, 0, 255]));
    }

    #[test]
    fn sizes_that_do_not_fit_in_memory_are_refused_before_drawing() {
        let image = make_image(4, 4, 0, true);
        let err = image_to_frame(&image, u32::MAX, u32::MAX, Rect::default(), PixelFormat::Bgra8, 1, None);
        assert!(matches!(err, Err(Error::InvalidArgument(_))), "{err:?}");
        if usize::BITS == 64 {
            assert_eq!(bitmap_size(u32::MAX, 2), Some((u32::MAX as usize * 4, u32::MAX as usize * 8)));
        }
        assert_eq!(bitmap_size(3, 2), Some((12, 24)));
        // The drawing routine checks the buffer it is handed, whatever its caller computed.
        let mut short = vec![0u8; 4 * 4 * 4 - 1];
        assert!(draw(&image, None, &mut short, 16, 4, 4).is_err());
        assert!(draw(&image, None, &mut [0u8; 4 * 4 * 4], 15, 4, 4).is_err(), "stride below a row");
        assert!(draw(&image, None, &mut [0u8; 4 * 4 * 4], 16, 4, 4).is_ok());
    }

    #[test]
    fn unknown_window_has_no_bounds() {
        assert!(window_bounds(u32::MAX - 7).is_none());
    }

    /// Ids of the windows currently on screen (read-only window-server query, no permission).
    fn on_screen_windows() -> Vec<CGWindowID> {
        use objc2_core_foundation::{CFNumber, CFNumberType};
        use objc2_core_graphics::kCGWindowNumber;
        let Some(list) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, 0) else {
            return Vec::new();
        };
        (0..list.count())
            .filter_map(|i| unsafe {
                let info = list.value_at_index(i).cast::<CFDictionary>().as_ref()?;
                let number =
                    info.value(kCGWindowNumber as *const _ as *const c_void).cast::<CFNumber>().as_ref()?;
                let mut id = 0i64;
                number
                    .value(CFNumberType::SInt64Type, (&mut id as *mut i64).cast())
                    .then_some(id as CGWindowID)
            })
            .collect()
    }

    #[test]
    fn on_screen_windows_have_bounds() {
        let windows = on_screen_windows();
        if windows.is_empty() {
            eprintln!("skipped: no on-screen windows (headless session)");
            return;
        }
        let sized: Vec<Rect> = windows.iter().filter_map(|&id| window_bounds(id)).collect();
        assert!(!sized.is_empty(), "none of {} windows reported bounds", windows.len());
        assert!(sized.iter().all(|b| b.width.is_finite() && b.height.is_finite()));
        assert!(sized.iter().any(|b| b.width > 0.0 && b.height > 0.0));
    }
}
