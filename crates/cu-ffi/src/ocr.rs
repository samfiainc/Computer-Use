//! On-device text recognition over a frame.

use std::ffi::{c_char, CString};

use cu_core::TextRegion;

use crate::computer::{computer, cu_computer_t};
use crate::error::{cu_status_t, guard, invalid, to_cstring};
use crate::memory::{borrow, check_out, destroy, handle_out, impl_handle, init_out, json_out, Tagged};
use crate::screen::cu_frame_t;
use crate::types::cu_rect_t;

pub(crate) struct TextData {
    text: CString,
    region: TextRegion,
}

/// Text found in a frame. Created by `cu_recognize_text`; released with
/// `cu_text_regions_destroy`.
///
/// Thread-safety: immutable; concurrent reads are fine, destroy must not race with them.
pub struct cu_text_regions_t(Tagged<Vec<TextData>>);
impl_handle!(cu_text_regions_t, Vec<TextData>, 0x4355_5458);

/// One run of recognised text.
///
/// Ownership: `text` is borrowed from its `cu_text_regions_t` — valid until
/// `cu_text_regions_destroy`, never to be freed.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct cu_text_region_t {
    /// The text, UTF-8.
    pub text: *const c_char,
    /// Where it is, in global points (click its centre to click the text).
    pub bounds: cu_rect_t,
    /// Recogniser confidence, 0..=1.
    pub confidence: f32,
}

/// Recognise the text in `frame`. Returns `CU_ERR_UNSUPPORTED` when the computer has no text
/// recogniser (see `cu_computer_has_ocr`).
///
/// Ownership: `*out` receives a new list for `cu_text_regions_destroy`; NULL on failure.
/// Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_recognize_text(
    computer: *const cu_computer_t,
    frame: *const cu_frame_t,
    out: *mut *mut cu_text_regions_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and live handles.
        unsafe { init_out(out, "out") }?;
        let c = unsafe { self::computer(computer) }?;
        let regions = c.backend.recognize_text(unsafe { borrow(frame) }?)?;
        let regions: Vec<TextData> = regions
            .into_iter()
            .map(|region| TextData { text: to_cstring(region.text.as_str()), region })
            .collect();
        unsafe { handle_out(out, regions) }
    })
}

/// Recognise the text in `frame` and return it as a JSON array:
/// `[{"text":"OK","bounds":{"x":330,"y":408,"width":20,"height":14},"confidence":1.0}]`.
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_recognize_text_json(
    computer: *const cu_computer_t,
    frame: *const cu_frame_t,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and live handles.
        unsafe { init_out(out, "out") }?;
        let c = unsafe { self::computer(computer) }?;
        let regions = c.backend.recognize_text(unsafe { borrow(frame) }?)?;
        unsafe { json_out(out, &regions) }
    })
}

/// Number of text regions in a list, written to `*out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_text_regions_count(
    regions: *const cu_text_regions_t,
    out: *mut usize,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let regions = unsafe { borrow(regions) }?;
        unsafe { out.write(regions.len()) };
        Ok(())
    })
}

/// Copy entry `index` (0-based) of a text list into `*out`.
///
/// Ownership: `out->text` is borrowed from `regions`, valid until `cu_text_regions_destroy`.
/// Returns `CU_ERR_INVALID_ARGUMENT` if `index` is out of range. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_text_regions_get(
    regions: *const cu_text_regions_t,
    index: usize,
    out: *mut cu_text_region_t,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and storage for one struct.
        let regions = unsafe { borrow(regions) }?;
        let r = regions.get(index).ok_or_else(|| {
            invalid(format!("text region index {index} is out of range (count {})", regions.len()))
        })?;
        let value = cu_text_region_t {
            text: r.text.as_ptr(),
            bounds: r.region.bounds.into(),
            confidence: r.region.confidence,
        };
        unsafe { out.write(value) };
        Ok(())
    })
}

/// Destroy a text list. NULL is ignored.
///
/// Ownership: consumes the handle and invalidates every `text` pointer obtained from it.
#[no_mangle]
pub unsafe extern "C" fn cu_text_regions_destroy(regions: *mut cu_text_regions_t) {
    // SAFETY: the caller passes NULL or a live handle nobody else is using.
    unsafe { destroy(regions) }
}
