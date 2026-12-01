//! Displays, screen capture, frame handles with zero-copy pixel access, and image encoding.

use std::ffi::c_char;

use cu_core::{CaptureOptions, Frame, Point, Result};
use cu_image::{EncodeOptions, Fit};

use crate::computer::{computer, cu_computer_t};
use crate::error::{cu_status_t, guard, invalid};
use crate::memory::{
    borrow, buffer_out, check_out, cu_buffer_t, destroy, handle_out, impl_handle, init_out, json_out,
    slice_arg,
};
use crate::types::{
    cu_capture_options_t, cu_display_t, cu_pixel_format_t, cu_point_t, cu_rect_t, pixel_format,
    pixel_format_code,
};

/// An immutable captured image. Created by `cu_capture`, `cu_frame_create` or
/// `cu_frame_clone`; released with `cu_frame_destroy`.
///
/// Thread-safety: immutable, so any number of threads may read the same frame at once.
/// `cu_frame_destroy` must not race with other calls on the same handle. A frame owns (a share
/// of) its pixels and stays valid after the computer that produced it is destroyed.
pub struct cu_frame_t {
    _opaque: [u8; 0],
}
impl_handle!(cu_frame_t, Frame, 0x4355_4652);

/// Everything about a frame, including a pointer straight into its pixel buffer.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct cu_frame_info_t {
    /// The pixels: `height` rows of `stride` bytes, 4 bytes per pixel in `format` order.
    /// Borrowed from the frame — valid until `cu_frame_destroy` on that handle; never free or
    /// write through it.
    pub data: *const u8,
    /// Number of readable bytes at `data` (at least `stride * (height - 1) + width * 4`).
    pub len: usize,
    /// Bytes per row; may exceed `width * 4` because of row padding.
    pub stride: usize,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    pub format: cu_pixel_format_t,
    /// The region of the global point space this frame covers.
    pub bounds: cu_rect_t,
    /// Horizontal pixels per point (2.0 for a native Retina capture).
    pub scale_x: f64,
    /// Vertical pixels per point.
    pub scale_y: f64,
    /// Capture counter from the backend; equal values mean the same frame.
    pub sequence: u64,
    /// Capture time, milliseconds since the Unix epoch.
    pub captured_at_ms: u64,
}

/// An encoded image format: one of the `CU_IMAGE_*` values.
pub type cu_image_format_t = u32;
/// Lossless PNG, tuned for speed.
pub const CU_IMAGE_PNG: cu_image_format_t = 0;
/// JPEG with 4:2:0 chroma at the requested quality.
pub const CU_IMAGE_JPEG: cu_image_format_t = 1;
/// QOI: lossless, larger than PNG, cheapest to produce.
pub const CU_IMAGE_QOI: cu_image_format_t = 2;
/// Lossless WebP: smallest lossless output, slowest.
pub const CU_IMAGE_WEBP: cu_image_format_t = 3;

/// List the attached displays.
///
/// Writes up to `capacity` entries to `out` and the total number of displays to `*count`, so
/// a first call with `capacity` 0 (and `out` NULL) sizes the array. Use `cu_displays_json` for
/// display names.
///
/// Ownership: `out` is caller storage for `capacity` structs; `count` may be NULL if not
/// wanted. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_displays(
    computer: *const cu_computer_t,
    out: *mut cu_display_t,
    capacity: usize,
    count: *mut usize,
) -> cu_status_t {
    guard(|| {
        if out.is_null() && capacity != 0 {
            return Err(invalid("out-parameter `out` is NULL but `capacity` is not 0"));
        }
        // SAFETY: the caller passes a live handle.
        let displays = unsafe { self::computer(computer) }?.backend.screen.displays()?;
        for (i, d) in displays.iter().take(capacity).enumerate() {
            let display =
                cu_display_t { id: d.id.0, bounds: d.bounds.into(), scale: d.scale, is_main: d.is_main };
            // SAFETY: `i < capacity`, and the caller provides storage for `capacity` structs.
            unsafe { out.add(i).write(display) };
        }
        if !count.is_null() {
            // SAFETY: non-null; the caller provides storage for one `size_t`.
            unsafe { count.write(displays.len()) };
        }
        Ok(())
    })
}

/// The attached displays as a JSON array:
/// `[{"id":1,"bounds":{"x":0,"y":0,"width":1280,"height":800},"scale":2.0,"is_main":true,"name":"..."}]`.
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_displays_json(
    computer: *const cu_computer_t,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        let displays = unsafe { self::computer(computer) }?.backend.screen.displays()?;
        unsafe { json_out(out, &displays) }
    })
}

/// Capture the screen, a display, a window or a region into a new frame.
///
/// `options` may be NULL for the defaults (main display, native resolution). Needs the Screen
/// Recording permission on a real machine (`CU_ERR_PERMISSION_DENIED` otherwise).
///
/// Ownership: `options` is borrowed for the call. `*out` receives a new frame for
/// `cu_frame_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_capture(
    computer: *const cu_computer_t,
    options: *const cu_capture_options_t,
    out: *mut *mut cu_frame_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle, and NULL or
        // a readable options struct.
        unsafe { init_out(out, "out") }?;
        let c = unsafe { self::computer(computer) }?;
        let options = match unsafe { crate::types::read_capture_options(options) } {
            Some(o) => o.to_core()?,
            None => CaptureOptions::default(),
        };
        let frame = c.backend.screen.capture(&options)?;
        unsafe { handle_out(out, frame) }
    })
}

/// Build a frame from your own pixels, e.g. to encode or run OCR on an image you already have.
///
/// `pixels` holds `height` rows of `stride` bytes (`stride >= width * 4`; the last row may
/// stop after `width * 4` bytes), in `format` order. `bounds` is the region of the global
/// point space the image covers; pass `{0, 0, width, height}` for a plain image.
///
/// Ownership: the pixels are copied; `pixels` is only borrowed for the call. `*out` receives
/// a new frame for `cu_frame_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn cu_frame_create(
    pixels: *const u8,
    len: usize,
    width: u32,
    height: u32,
    stride: usize,
    format: cu_pixel_format_t,
    bounds: cu_rect_t,
    out: *mut *mut cu_frame_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer.
        unsafe { init_out(out, "out") }?;
        let format = pixel_format(format)?;
        let row = (width as usize).checked_mul(4).ok_or_else(|| invalid("width overflows"))?;
        if stride < row {
            return Err(invalid(format!("stride {stride} is smaller than one row ({row} bytes)")));
        }
        let needed = match height as usize {
            0 => 0,
            h => stride
                .checked_mul(h - 1)
                .and_then(|n| n.checked_add(row))
                .ok_or_else(|| invalid("image size overflows"))?,
        };
        if len < needed {
            return Err(invalid(format!("pixel buffer is {len} bytes but the image needs {needed}")));
        }
        if pixels.is_null() && len != 0 {
            return Err(invalid(format!("array argument `pixels` is NULL but its length is {len}")));
        }
        // Only the bytes the image uses are borrowed (and kept), however long the caller says
        // its buffer is, so an over-stated `len` never makes a slice over memory it lacks.
        // SAFETY: `needed <= len`, and the caller provides `len` readable bytes at `pixels`.
        let data = unsafe { slice_arg(pixels, needed, "pixels") }?;
        let bounds = crate::types::finite_rect(bounds, "bounds")?;
        let frame = Frame::new(width, height, stride, format, bounds, data.to_vec());
        // SAFETY: `out` was checked above.
        unsafe { handle_out(out, frame) }
    })
}

/// Make a second handle to the same frame. Cheap: the pixels are shared, not copied.
///
/// Ownership: `*out` receives a new handle that needs its own `cu_frame_destroy`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_clone(frame: *const cu_frame_t, out: *mut *mut cu_frame_t) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        let frame = unsafe { borrow(frame) }?.clone();
        unsafe { handle_out(out, frame) }
    })
}

/// Destroy a frame handle. NULL is ignored.
///
/// Ownership: consumes the handle and invalidates every `cu_frame_info_t.data` pointer obtained
/// from it. Must not race with other calls on the same handle.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_destroy(frame: *mut cu_frame_t) {
    // SAFETY: the caller passes NULL or a live handle nobody else is using.
    unsafe { destroy(frame) }
}

/// Describe a frame and get zero-copy access to its pixels.
///
/// Ownership: `info->data` points into the frame; it is valid until `cu_frame_destroy` on this
/// handle and must not be freed or written. No allocation, no copy. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_info(frame: *const cu_frame_t, info: *mut cu_frame_info_t) -> cu_status_t {
    guard(|| {
        check_out(info, "info")?;
        // SAFETY: the caller passes a live handle and storage for one struct.
        let f = unsafe { borrow(frame) }?;
        let captured_at_ms = f
            .captured_at
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis().min(u128::from(u64::MAX)) as u64);
        let value = cu_frame_info_t {
            data: f.data.as_ptr(),
            len: f.data.len(),
            stride: f.stride,
            width: f.width,
            height: f.height,
            format: pixel_format_code(f.format),
            bounds: f.bounds.into(),
            scale_x: f.scale_x(),
            scale_y: f.scale_y(),
            sequence: f.sequence,
            captured_at_ms,
        };
        unsafe { info.write(value) };
        Ok(())
    })
}

/// Map a pixel coordinate in `frame` to the global point it shows, e.g. to click where a
/// vision model pointed. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_pixel_to_point(
    frame: *const cu_frame_t,
    pixel_x: f64,
    pixel_y: f64,
    out: *mut cu_point_t,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and storage for one struct.
        let f = unsafe { borrow(frame) }?;
        unsafe { out.write(f.pixel_to_point(pixel_x, pixel_y).into()) };
        Ok(())
    })
}

/// Map a global point to pixel coordinates in `frame` (out of range if the point is outside
/// the frame's bounds). Either out-parameter may be NULL. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_point_to_pixel(
    frame: *const cu_frame_t,
    point: cu_point_t,
    pixel_x: *mut f64,
    pixel_y: *mut f64,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle, and NULL or writable doubles.
        let (x, y) = unsafe { borrow(frame) }?.point_to_pixel(Point::from(point));
        unsafe {
            if !pixel_x.is_null() {
                pixel_x.write(x);
            }
            if !pixel_y.is_null() {
                pixel_y.write(y);
            }
        }
        Ok(())
    })
}

fn encode(frame: &Frame, format: cu_image_format_t, quality: u32, max_dimension: u32) -> Result<Vec<u8>> {
    let mut options = match format {
        CU_IMAGE_PNG => EncodeOptions::png(),
        CU_IMAGE_JPEG => {
            let quality = match quality {
                0 => 80,
                1..=100 => quality as u8,
                _ => return Err(invalid(format!("JPEG quality {quality} is out of range (1..=100)"))),
            };
            EncodeOptions::jpeg(quality)
        }
        CU_IMAGE_QOI => EncodeOptions::qoi(),
        CU_IMAGE_WEBP => EncodeOptions::webp(),
        other => return Err(invalid(format!("unknown image format {other}"))),
    };
    if max_dimension != 0 {
        options = options.with_fit(Fit::max_dimension(max_dimension));
    }
    if frame.width == 0 || frame.height == 0 {
        return Err(invalid("cannot encode an empty frame"));
    }
    cu_image::encode(frame, &options)
}

/// Encode a frame as an image file in memory.
///
/// `format` is a `CU_IMAGE_*` value. `quality` applies to JPEG only: 1..=100, or 0 for the
/// default (80). `max_dimension` downscales first so neither side exceeds that many pixels;
/// 0 keeps the frame's size. Encoding uses a thread pool internally.
///
/// Ownership: on success `*out` owns the encoded bytes; release with `cu_buffer_free`. On
/// failure `*out` is left empty. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_encode(
    frame: *const cu_frame_t,
    format: cu_image_format_t,
    quality: u32,
    max_dimension: u32,
    out: *mut cu_buffer_t,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: `out` is non-null and the caller provides storage for one struct.
        unsafe { out.write(cu_buffer_t { data: std::ptr::null_mut(), len: 0, capacity: 0 }) };
        // SAFETY: the caller passes a live handle.
        let bytes = encode(unsafe { borrow(frame) }?, format, quality, max_dimension)?;
        // SAFETY: `out` was checked above.
        unsafe { buffer_out(out, bytes) }
    })
}

/// Encode a frame as PNG at its own size. Shorthand for `cu_frame_encode(frame, CU_IMAGE_PNG, 0, 0, out)`.
///
/// Ownership: `*out` owns the bytes; release with `cu_buffer_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_encode_png(frame: *const cu_frame_t, out: *mut cu_buffer_t) -> cu_status_t {
    // SAFETY: forwarded contract.
    unsafe { cu_frame_encode(frame, CU_IMAGE_PNG, 0, 0, out) }
}

/// Encode a frame as JPEG at its own size; `quality` is 1..=100, or 0 for the default (80).
///
/// Ownership: `*out` owns the bytes; release with `cu_buffer_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_encode_jpeg(
    frame: *const cu_frame_t,
    quality: u32,
    out: *mut cu_buffer_t,
) -> cu_status_t {
    // SAFETY: forwarded contract.
    unsafe { cu_frame_encode(frame, CU_IMAGE_JPEG, quality, 0, out) }
}
