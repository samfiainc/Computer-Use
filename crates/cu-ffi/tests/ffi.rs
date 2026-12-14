//! Calls the `extern "C"` API exactly as a C caller would, against the mock backend.

use std::ffi::{c_char, CStr, CString};
use std::ptr::{null, null_mut};

use cu_ffi::*;
use serde_json::{json, Value};

/// An owned mock computer that destroys its handle on drop.
struct Computer(*mut cu_computer_t);

// SAFETY: the API documents computer handles as usable from any thread concurrently.
unsafe impl Send for Computer {}
unsafe impl Sync for Computer {}

impl Computer {
    fn mock() -> Self {
        let mut handle = null_mut();
        // SAFETY: `handle` is valid storage for one pointer.
        assert_eq!(unsafe { cu_computer_create_mock(&mut handle) }, CU_OK);
        assert!(!handle.is_null());
        Computer(handle)
    }

    fn events(&self) -> Vec<Value> {
        let mut out = null_mut();
        // SAFETY: live handle, valid out-parameter.
        assert_eq!(unsafe { cu_mock_take_events_json(self.0, &mut out) }, CU_OK);
        serde_json::from_str(&take(out)).unwrap()
    }

    fn event_types(&self) -> Vec<String> {
        self.events().iter().map(|e| e["type"].as_str().unwrap().to_string()).collect()
    }
}

impl Drop for Computer {
    fn drop(&mut self) {
        // SAFETY: the handle is live and this is its only owner.
        unsafe { cu_computer_destroy(self.0) };
    }
}

/// Copy and free a string the library returned.
fn take(s: *mut c_char) -> String {
    assert!(!s.is_null(), "expected a string, got NULL (last error: {})", last_message());
    // SAFETY: `s` is a NUL-terminated string allocated by the library, freed exactly once.
    unsafe {
        let text = CStr::from_ptr(s).to_str().unwrap().to_string();
        cu_string_free(s);
        text
    }
}

fn take_json(s: *mut c_char) -> Value {
    serde_json::from_str(&take(s)).unwrap()
}

fn borrowed(s: *const c_char) -> String {
    assert!(!s.is_null());
    // SAFETY: a NUL-terminated string borrowed from the library.
    unsafe { CStr::from_ptr(s) }.to_str().unwrap().to_string()
}

fn last_code() -> String {
    borrowed(cu_last_error_code())
}

fn last_message() -> String {
    borrowed(cu_last_error_message())
}

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

#[test]
fn abi_and_version() {
    assert_eq!(cu_abi_version(), CU_ABI_VERSION);
    assert_eq!(borrowed(cu_version()), env!("CARGO_PKG_VERSION"));
    assert_eq!(borrowed(cu_status_code(CU_OK)), "ok");
    assert_eq!(borrowed(cu_status_code(CU_ERR_STALE_ELEMENT)), "stale_element");
    assert_eq!(borrowed(cu_status_code(CU_ERR_PANIC)), "panic");
    assert_eq!(borrowed(cu_status_code(9999)), "other");
}

#[test]
fn destroy_and_free_accept_null() {
    // SAFETY: NULL is documented as ignored by every destroy / free function.
    unsafe {
        cu_computer_destroy(null_mut());
        cu_frame_destroy(null_mut());
        cu_tree_destroy(null_mut());
        cu_matches_destroy(null_mut());
        cu_observation_destroy(null_mut());
        cu_text_regions_destroy(null_mut());
        cu_string_free(null_mut());
        cu_buffer_free(null_mut());
        cu_capture_options_init(null_mut());
        cu_tree_options_init(null_mut());
    }
}

#[test]
fn computer_kind_and_capabilities() {
    let pc = Computer::mock();
    let (mut kind, mut ocr, mut trusted) = (99, false, false);
    // SAFETY: live handle, valid out-parameters.
    unsafe {
        assert_eq!(cu_computer_kind(pc.0, &mut kind), CU_OK);
        assert_eq!(cu_computer_has_ocr(pc.0, &mut ocr), CU_OK);
        assert_eq!(cu_ax_is_trusted(pc.0, &mut trusted), CU_OK);
    }
    assert_eq!(kind, CU_BACKEND_MOCK);
    assert!(ocr && trusted);
}

#[test]
fn null_handles_are_invalid_arguments() {
    let text = c("x");
    let mut s = null_mut();
    let mut n = 0usize;
    let mut point = cu_point_t::default();
    let mut frame = null_mut();
    let mut tree = null_mut();
    let mut matches = null_mut();
    let mut observation = null_mut();
    let mut regions = null_mut();
    let mut buffer = cu_buffer_t { data: null_mut(), len: 0, capacity: 0 };
    // SAFETY: every pointer is NULL (a documented, checked error) or valid storage.
    let statuses = unsafe {
        vec![
            cu_computer_kind(null(), &mut 0),
            cu_computer_has_ocr(null(), &mut false),
            cu_mock_event_count(null(), &mut n),
            cu_mock_take_events_json(null(), &mut s),
            cu_mock_set_trusted(null(), 1),
            cu_mock_clear_events(null()),
            cu_mock_set_tree_json(null(), text.as_ptr()),
            cu_mock_set_text_json(null(), text.as_ptr()),
            cu_mock_set_frame(null(), null()),
            cu_displays(null(), null_mut(), 0, &mut n),
            cu_displays_json(null(), &mut s),
            cu_capture(null(), null(), &mut frame),
            cu_frame_clone(null(), &mut frame),
            cu_frame_info(null(), std::mem::MaybeUninit::uninit().as_mut_ptr()),
            cu_frame_pixel_to_point(null(), 0.0, 0.0, &mut point),
            cu_frame_point_to_pixel(null(), point, null_mut(), null_mut()),
            cu_frame_encode(null(), CU_IMAGE_PNG, 0, 0, &mut buffer),
            cu_frame_encode_png(null(), &mut buffer),
            cu_frame_encode_jpeg(null(), 80, &mut buffer),
            cu_cursor_position(null(), &mut point),
            cu_mouse_move(null(), 1.0, 1.0),
            cu_click(null(), 1.0, 1.0, CU_BUTTON_LEFT, 1, CU_MOD_NONE),
            cu_mouse_down(null(), 1.0, 1.0, CU_BUTTON_LEFT, 1, CU_MOD_NONE),
            cu_mouse_up(null(), 1.0, 1.0, CU_BUTTON_LEFT, 1, CU_MOD_NONE),
            cu_mouse_drag_to(null(), 1.0, 1.0, CU_BUTTON_LEFT),
            cu_drag(null(), &point, 1, CU_BUTTON_LEFT, 0),
            cu_scroll(null(), null(), 0.0, 1.0),
            cu_type_text(null(), text.as_ptr()),
            cu_key(null(), text.as_ptr()),
            cu_key_down(null(), text.as_ptr(), CU_MOD_NONE),
            cu_key_up(null(), text.as_ptr(), CU_MOD_NONE),
            cu_release_all(null()),
            cu_perform(null(), text.as_ptr()),
            cu_perform_batch(null(), text.as_ptr(), 1, &mut s, &mut n),
            cu_ax_is_trusted(null(), &mut false),
            cu_tree_capture(null(), null(), &mut tree),
            cu_tree_info(null(), &mut cu_tree_info_t::default()),
            cu_tree_json(null(), &mut s),
            cu_tree_query(null(), text.as_ptr(), &mut matches),
            cu_tree_find(null(), text.as_ptr(), 0, &mut matches),
            cu_tree_selector_for(null(), text.as_ptr(), &mut s),
            cu_query(null(), text.as_ptr(), &mut matches),
            cu_matches_count(null(), &mut n),
            cu_matches_get(null(), 0, std::mem::MaybeUninit::uninit().as_mut_ptr()),
            cu_element_json(null(), text.as_ptr(), &mut s),
            cu_element_frame(null(), text.as_ptr(), &mut cu_rect_t::default()),
            cu_element_at_json(null(), 0.0, 0.0, &mut s),
            cu_focused_element_json(null(), &mut s),
            cu_element_press(null(), text.as_ptr()),
            cu_element_perform(null(), text.as_ptr(), text.as_ptr()),
            cu_element_set_value(null(), text.as_ptr(), text.as_ptr()),
            cu_element_focus(null(), text.as_ptr()),
            cu_observe(null(), null(), &mut observation),
            cu_tree_observe(null(), null(), &mut observation),
            cu_observation_text(null(), CU_OBSERVE_OUTLINE, 0, 0, &mut s),
            cu_observation_render_json(null(), null(), &mut s),
            cu_observation_json(null(), &mut s),
            cu_observation_mark_count(null(), &mut n),
            cu_observation_mark(null(), 1, &mut cu_mark_t::default()),
            cu_observation_mark_at(null(), 0, &mut cu_mark_t::default()),
            cu_observation_mark_element_id(null(), 1, &mut s),
            cu_observation_click(null(), null(), 1),
            cu_apps_json(null(), &mut s),
            cu_frontmost_app_json(null(), &mut s),
            cu_frontmost_app_pid(null(), &mut 0),
            cu_windows_json(null(), &mut s),
            cu_windows(null(), null_mut(), 0, &mut n),
            cu_app_launch(null(), text.as_ptr(), null_mut()),
            cu_app_activate(null(), 1),
            cu_app_quit(null(), 1),
            cu_app_hide(null(), 1),
            cu_app_unhide(null(), 1),
            cu_window_focus(null(), 1),
            cu_open(null(), text.as_ptr()),
            cu_recognize_text(null(), null(), &mut regions),
            cu_recognize_text_json(null(), null(), &mut s),
            cu_text_regions_count(null(), &mut n),
            cu_text_regions_get(null(), 0, std::mem::MaybeUninit::uninit().as_mut_ptr()),
        ]
    };
    for (i, status) in statuses.iter().enumerate() {
        assert_eq!(*status, CU_ERR_INVALID_ARGUMENT, "call #{i} did not reject a NULL handle");
    }
    assert_eq!(last_code(), "invalid_argument");
    assert!(last_message().contains("NULL"), "{}", last_message());
    // Nothing was handed out on the failing paths.
    assert!(s.is_null() && frame.is_null() && tree.is_null() && matches.is_null());
    assert!(observation.is_null() && regions.is_null() && buffer.data.is_null());
}

#[test]
fn null_out_parameters_and_strings_are_rejected_before_any_side_effect() {
    let pc = Computer::mock();
    let text = c("x");
    // SAFETY: live handle; every NULL below is a documented, checked error.
    let statuses = unsafe {
        vec![
            cu_computer_create_mock(null_mut()),
            cu_computer_create_system(null_mut()),
            cu_computer_create_daemon(null(), null_mut()),
            cu_computer_create_daemon_tcp(text.as_ptr(), text.as_ptr(), null_mut()),
            cu_computer_kind(pc.0, null_mut()),
            cu_mock_take_events_json(pc.0, null_mut()),
            cu_displays(pc.0, null_mut(), 4, null_mut()),
            cu_displays_json(pc.0, null_mut()),
            cu_capture(pc.0, null(), null_mut()),
            cu_cursor_position(pc.0, null_mut()),
            cu_type_text(pc.0, null()),
            cu_key(pc.0, null()),
            cu_key_down(pc.0, null(), CU_MOD_NONE),
            cu_perform(pc.0, null()),
            cu_perform_batch(pc.0, null(), 1, null_mut(), null_mut()),
            cu_drag(pc.0, null(), 2, CU_BUTTON_LEFT, 0),
            cu_tree_capture(pc.0, null(), null_mut()),
            cu_tree_from_json(null(), null_mut()),
            cu_query(pc.0, null(), null_mut()),
            cu_element_press(pc.0, null()),
            cu_element_set_value(pc.0, text.as_ptr(), null()),
            cu_element_perform(pc.0, text.as_ptr(), null()),
            cu_element_json(pc.0, text.as_ptr(), null_mut()),
            cu_observe(pc.0, null(), null_mut()),
            cu_apps_json(pc.0, null_mut()),
            cu_frontmost_app_pid(pc.0, null_mut()),
            cu_windows(pc.0, null_mut(), 1, null_mut()),
            cu_app_launch(pc.0, null(), null_mut()),
            cu_open(pc.0, null()),
            cu_frame_create(null(), 16, 2, 2, 8, CU_PIXEL_FORMAT_BGRA8, cu_rect_t::default(), null_mut()),
        ]
    };
    for (i, status) in statuses.iter().enumerate() {
        assert_eq!(*status, CU_ERR_INVALID_ARGUMENT, "call #{i} accepted a NULL argument");
    }
    assert!(pc.events().is_empty(), "a rejected call must not touch the machine");
}

#[test]
fn a_handle_of_the_wrong_type_is_rejected() {
    let pc = Computer::mock();
    let mut frame = null_mut();
    let mut point = cu_point_t::default();
    // SAFETY: live handles; passing the wrong handle type is a documented, checked error.
    unsafe {
        assert_eq!(cu_capture(pc.0, null(), &mut frame), CU_OK);
        assert_eq!(cu_cursor_position(frame.cast(), &mut point), CU_ERR_INVALID_ARGUMENT);
        assert!(last_message().contains("not a live cu_computer_t"), "{}", last_message());
        assert_eq!(
            cu_frame_info(pc.0.cast(), std::mem::MaybeUninit::uninit().as_mut_ptr()),
            CU_ERR_INVALID_ARGUMENT
        );
        // Destroying through the wrong type is ignored rather than corrupting memory.
        cu_tree_destroy(frame.cast());
        let mut info = std::mem::MaybeUninit::uninit();
        assert_eq!(cu_frame_info(frame, info.as_mut_ptr()), CU_OK);
        cu_frame_destroy(frame);
    }
}

#[test]
fn strings_must_be_utf8() {
    let pc = Computer::mock();
    // SAFETY: live handle and a NUL-terminated (but not UTF-8) string.
    assert_eq!(unsafe { cu_type_text(pc.0, c"\xff\xfe".as_ptr()) }, CU_ERR_INVALID_ARGUMENT);
    assert!(last_message().contains("UTF-8"));
    assert!(pc.events().is_empty());
}

#[test]
fn displays_typed_and_json() {
    let pc = Computer::mock();
    let mut count = 0usize;
    let mut displays = [cu_display_t::default(); 4];
    let mut json = null_mut();
    // SAFETY: live handle; `displays` has room for the stated capacity.
    unsafe {
        assert_eq!(cu_displays(pc.0, null_mut(), 0, &mut count), CU_OK);
        assert_eq!(count, 1);
        assert_eq!(cu_displays(pc.0, displays.as_mut_ptr(), displays.len(), &mut count), CU_OK);
        assert_eq!(cu_displays(pc.0, displays.as_mut_ptr(), displays.len(), null_mut()), CU_OK);
        assert_eq!(cu_displays_json(pc.0, &mut json), CU_OK);
    }
    assert_eq!(count, 1);
    assert_eq!(displays[0].id, 1);
    assert_eq!(displays[0].bounds, cu_rect_t { x: 0.0, y: 0.0, width: 1280.0, height: 800.0 });
    assert_eq!(displays[0].scale, 2.0);
    assert!(displays[0].is_main);
    assert_eq!(displays[1], cu_display_t::default(), "entries past the count are untouched");
    assert_eq!(take_json(json)[0]["name"], "Mock Display");
}

fn frame_info(frame: *const cu_frame_t) -> cu_frame_info_t {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: live handle; `info` is valid storage and is initialised on success.
    unsafe {
        assert_eq!(cu_frame_info(frame, info.as_mut_ptr()), CU_OK);
        info.assume_init()
    }
}

#[test]
fn capture_gives_zero_copy_pixels() {
    let pc = Computer::mock();
    let (mut frame, mut clone) = (null_mut(), null_mut());
    // SAFETY: live handles and valid out-parameters throughout.
    unsafe {
        assert_eq!(cu_capture(pc.0, null(), &mut frame), CU_OK);
        let info = frame_info(frame);
        assert_eq!((info.width, info.height, info.stride), (2560, 1600, 2560 * 4));
        assert_eq!(info.format, CU_PIXEL_FORMAT_BGRA8);
        assert_eq!(info.bounds, cu_rect_t { x: 0.0, y: 0.0, width: 1280.0, height: 800.0 });
        assert_eq!((info.scale_x, info.scale_y), (2.0, 2.0));
        assert!(info.sequence > 0 && info.captured_at_ms > 0);
        assert_eq!(info.len, 2560 * 1600 * 4);

        // The pointer is the frame's own buffer: stable across calls, shared by clones.
        assert_eq!(frame_info(frame).data, info.data);
        assert_eq!(cu_frame_clone(frame, &mut clone), CU_OK);
        assert_eq!(frame_info(clone).data, info.data);

        // The mock paints B = x % 256, G = y % 256, R = (x + y) % 256, A = 255.
        let pixels = std::slice::from_raw_parts(info.data, info.len);
        let (x, y) = (300usize, 7usize);
        let px = &pixels[y * info.stride + x * 4..][..4];
        assert_eq!(px, [(x % 256) as u8, y as u8, ((x + y) % 256) as u8, 255]);

        // Pixels stay readable through the clone after the original (and the computer) are gone.
        cu_frame_destroy(frame);
        drop(pc);
        let pixels = std::slice::from_raw_parts(info.data, info.len);
        assert_eq!(pixels[3], 255);

        let mut point = cu_point_t::default();
        assert_eq!(cu_frame_pixel_to_point(clone, 200.0, 100.0, &mut point), CU_OK);
        assert_eq!(point, cu_point_t { x: 100.0, y: 50.0 });
        let (mut px, mut py) = (0.0, 0.0);
        assert_eq!(cu_frame_point_to_pixel(clone, point, &mut px, &mut py), CU_OK);
        assert_eq!((px, py), (200.0, 100.0));
        assert_eq!(cu_frame_point_to_pixel(clone, point, null_mut(), null_mut()), CU_OK);
        cu_frame_destroy(clone);
    }
}

#[test]
fn capture_targets_and_errors() {
    let pc = Computer::mock();
    let mut options = std::mem::MaybeUninit::uninit();
    let mut frame = null_mut();
    // SAFETY: live handle; `options` is initialised by `cu_capture_options_init`.
    unsafe {
        cu_capture_options_init(options.as_mut_ptr());
        let mut options = options.assume_init();
        assert_eq!(options.target, CU_CAPTURE_MAIN_DISPLAY);

        options.target = CU_CAPTURE_WINDOW;
        options.id = 1;
        assert_eq!(cu_capture(pc.0, &options, &mut frame), CU_OK);
        cu_frame_destroy(frame);

        options.id = 77;
        assert_eq!(cu_capture(pc.0, &options, &mut frame), CU_ERR_NOT_FOUND);
        assert!(frame.is_null());
        assert_eq!(last_code(), "not_found");
        assert_eq!(last_message(), "not found: window 77");
        assert_eq!(cu_last_error_status(), CU_ERR_NOT_FOUND);

        options.target = CU_CAPTURE_REGION;
        assert_eq!(cu_capture(pc.0, &options, &mut frame), CU_ERR_INVALID_ARGUMENT, "empty region");
        options.region = cu_rect_t { x: 0.0, y: 0.0, width: 10.0, height: 10.0 };
        assert_eq!(cu_capture(pc.0, &options, &mut frame), CU_OK);
        cu_frame_destroy(frame);

        options.target = 42;
        assert_eq!(cu_capture(pc.0, &options, &mut frame), CU_ERR_INVALID_ARGUMENT);

        cu_clear_error();
        assert_eq!(cu_last_error_status(), CU_OK);
        assert_eq!(last_code(), "ok");
        assert_eq!(last_message(), "");
    }
}

#[test]
fn option_flag_bytes_other_than_0_and_1_are_read_as_true() {
    // A C caller may leave a `bool` field holding any byte (an int written into it, a struct
    // only partly filled). The library must read it, not assume it is 0 or 1.
    let pc = Computer::mock();
    let mut capture = std::mem::MaybeUninit::<cu_capture_options_t>::uninit();
    let mut tree_options = std::mem::MaybeUninit::<cu_tree_options_t>::uninit();
    let (mut frame, mut tree) = (null_mut(), null_mut());
    // SAFETY: both structs are initialised by their `*_init` function, then one flag byte is
    // overwritten through a byte pointer; they are only ever passed by pointer afterwards.
    unsafe {
        cu_capture_options_init(capture.as_mut_ptr());
        let flag = std::mem::offset_of!(cu_capture_options_t, show_cursor);
        capture.as_mut_ptr().cast::<u8>().add(flag).write(2);
        assert_eq!(cu_capture(pc.0, capture.as_ptr(), &mut frame), CU_OK);
        cu_frame_destroy(frame);

        cu_tree_options_init(tree_options.as_mut_ptr());
        let flag = std::mem::offset_of!(cu_tree_options_t, visible_only);
        tree_options.as_mut_ptr().cast::<u8>().add(flag).write(0x80);
        assert_eq!(cu_tree_capture(pc.0, tree_options.as_ptr(), &mut tree), CU_OK);
        cu_tree_destroy(tree);
    }
}

fn small_frame() -> *mut cu_frame_t {
    // 3x2 RGBA with 4 bytes of row padding.
    let (width, height, stride) = (3u32, 2u32, 16usize);
    let mut pixels = vec![0u8; stride * height as usize];
    for (i, px) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&[i as u8 * 30, 255 - i as u8 * 30, 7, 255]);
    }
    let bounds = cu_rect_t { x: 0.0, y: 0.0, width: 3.0, height: 2.0 };
    let mut frame = null_mut();
    // SAFETY: `pixels` covers `len` bytes; `frame` is valid storage.
    let status = unsafe {
        cu_frame_create(
            pixels.as_ptr(),
            pixels.len(),
            width,
            height,
            stride,
            CU_PIXEL_FORMAT_RGBA8,
            bounds,
            &mut frame,
        )
    };
    assert_eq!(status, CU_OK);
    frame
}

#[test]
fn frames_from_caller_pixels_are_validated_and_copied() {
    let frame = small_frame();
    let info = frame_info(frame);
    assert_eq!((info.width, info.height, info.stride, info.format), (3, 2, 16, CU_PIXEL_FORMAT_RGBA8));
    // SAFETY: `info.data` is valid for `info.len` bytes while `frame` is alive.
    assert_eq!(unsafe { std::slice::from_raw_parts(info.data, 4) }, [0, 255, 7, 255]);

    let pixels = [0u8; 64];
    let bounds = cu_rect_t::default();
    let mut out = null_mut();
    // SAFETY: `pixels` covers every stated length; `out` is valid storage.
    unsafe {
        let p = pixels.as_ptr();
        // Stride smaller than a row, buffer too short, unknown format, NULL pixels.
        assert_eq!(
            cu_frame_create(p, 64, 4, 2, 8, CU_PIXEL_FORMAT_BGRA8, bounds, &mut out),
            CU_ERR_INVALID_ARGUMENT
        );
        assert_eq!(
            cu_frame_create(p, 31, 4, 2, 16, CU_PIXEL_FORMAT_BGRA8, bounds, &mut out),
            CU_ERR_INVALID_ARGUMENT
        );
        assert!(last_message().contains("31 bytes"), "{}", last_message());
        assert_eq!(cu_frame_create(p, 64, 4, 2, 16, 9, bounds, &mut out), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(
            cu_frame_create(null(), 64, 4, 2, 16, CU_PIXEL_FORMAT_BGRA8, bounds, &mut out),
            CU_ERR_INVALID_ARGUMENT
        );
        assert_eq!(
            cu_frame_create(p, 64, u32::MAX, u32::MAX, usize::MAX, CU_PIXEL_FORMAT_BGRA8, bounds, &mut out),
            CU_ERR_INVALID_ARGUMENT
        );
        assert!(out.is_null());
        // The last row may omit its padding: 16 + 4*4 = 32 bytes is enough for 4x2 at stride 16.
        assert_eq!(cu_frame_create(p, 32, 4, 2, 16, CU_PIXEL_FORMAT_BGRA8, bounds, &mut out), CU_OK);
        cu_frame_destroy(out);
        // Only the bytes the image needs are ever touched: an over-stated length (here one no
        // allocation can have) is not turned into a slice.
        assert_eq!(cu_frame_create(p, usize::MAX, 4, 2, 16, CU_PIXEL_FORMAT_BGRA8, bounds, &mut out), CU_OK);
        assert_eq!(frame_info(out).len, 32);
        cu_frame_destroy(out);
        cu_frame_destroy(frame);
    }
}

#[test]
fn encode_png_jpeg_and_buffer_double_free() {
    let frame = small_frame();
    let mut buffer = cu_buffer_t { data: null_mut(), len: 0, capacity: 0 };
    // SAFETY: live frame; `buffer` is valid storage, freed after each use.
    unsafe {
        assert_eq!(cu_frame_encode_png(frame, &mut buffer), CU_OK);
        let png = std::slice::from_raw_parts(buffer.data, buffer.len).to_vec();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        // IHDR carries the size: 3x2.
        assert_eq!(&png[16..24], [0, 0, 0, 3, 0, 0, 0, 2]);
        cu_buffer_free(&mut buffer);
        assert!(buffer.data.is_null() && buffer.len == 0);
        cu_buffer_free(&mut buffer); // promised to be harmless

        assert_eq!(cu_frame_encode_jpeg(frame, 0, &mut buffer), CU_OK);
        assert_eq!(std::slice::from_raw_parts(buffer.data, 3), [0xFF, 0xD8, 0xFF]);
        cu_buffer_free(&mut buffer);

        assert_eq!(cu_frame_encode(frame, CU_IMAGE_QOI, 0, 0, &mut buffer), CU_OK);
        assert_eq!(std::slice::from_raw_parts(buffer.data, 4), b"qoif");
        cu_buffer_free(&mut buffer);

        assert_eq!(cu_frame_encode(frame, CU_IMAGE_JPEG, 101, 0, &mut buffer), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_frame_encode(frame, 17, 0, 0, &mut buffer), CU_ERR_INVALID_ARGUMENT);
        assert!(buffer.data.is_null(), "a failed encode leaves the buffer empty");
        assert_eq!(cu_frame_encode_png(frame, null_mut()), CU_ERR_INVALID_ARGUMENT);
        cu_frame_destroy(frame);
    }
}

#[test]
fn encode_downscales_a_capture() {
    let pc = Computer::mock();
    let mut frame = null_mut();
    let mut buffer = cu_buffer_t { data: null_mut(), len: 0, capacity: 0 };
    // SAFETY: live handles; `buffer` is valid storage.
    unsafe {
        assert_eq!(cu_capture(pc.0, null(), &mut frame), CU_OK);
        assert_eq!(cu_frame_encode(frame, CU_IMAGE_PNG, 0, 320, &mut buffer), CU_OK);
        let png = std::slice::from_raw_parts(buffer.data, buffer.len);
        assert_eq!(&png[16..24], [0, 0, 1, 64, 0, 0, 0, 200], "2560x1600 fits into 320x200");
        cu_buffer_free(&mut buffer);
        cu_frame_destroy(frame);
    }
}

#[test]
fn input_primitives_reach_the_backend() {
    let pc = Computer::mock();
    let text = c("héllo");
    let path = [cu_point_t { x: 1.0, y: 1.0 }, cu_point_t { x: 5.0, y: 5.0 }, cu_point_t { x: 9.0, y: 9.0 }];
    let at = cu_point_t { x: 50.0, y: 60.0 };
    let mut cursor = cu_point_t::default();
    // SAFETY: live handle; strings are NUL-terminated; `path` has 3 points.
    unsafe {
        assert_eq!(cu_mouse_move(pc.0, 10.0, 20.0), CU_OK);
        assert_eq!(cu_cursor_position(pc.0, &mut cursor), CU_OK);
        assert_eq!(cursor, cu_point_t { x: 10.0, y: 20.0 });
        assert_eq!(pc.events(), vec![json!({"type": "mouse_move", "x": 10.0, "y": 20.0})]);

        assert_eq!(cu_click(pc.0, 30.0, 40.0, CU_BUTTON_RIGHT, 2, CU_MOD_CMD | CU_MOD_SHIFT), CU_OK);
        let events = pc.events();
        assert_eq!(events.len(), 5, "move + 2 x (down, up)");
        assert_eq!(
            events[3],
            json!({"type": "mouse_down", "x": 30.0, "y": 40.0, "button": "right", "click_count": 2,
                   "modifiers": {"cmd": true, "shift": true}})
        );

        assert_eq!(cu_mouse_down(pc.0, 1.0, 2.0, CU_BUTTON_MIDDLE, 1, CU_MOD_NONE), CU_OK);
        assert_eq!(cu_mouse_drag_to(pc.0, 3.0, 4.0, CU_BUTTON_MIDDLE), CU_OK);
        assert_eq!(cu_mouse_up(pc.0, 3.0, 4.0, 4, 1, CU_MOD_ALT), CU_OK);
        let events = pc.events();
        assert_eq!(events[0]["button"], "middle");
        assert_eq!(events[1]["type"], "mouse_drag");
        assert_eq!(events[2]["button"], 4, "buttons past middle go by index");

        assert_eq!(cu_drag(pc.0, path.as_ptr(), path.len(), CU_BUTTON_LEFT, 0), CU_OK);
        assert_eq!(pc.event_types(), ["mouse_move", "mouse_down", "mouse_drag", "mouse_drag", "mouse_up"]);
        assert_eq!(cu_drag(pc.0, path.as_ptr(), 0, CU_BUTTON_LEFT, 0), CU_ERR_INVALID_ARGUMENT);

        assert_eq!(cu_scroll(pc.0, &at, 0.0, 120.0), CU_OK);
        assert_eq!(cu_scroll(pc.0, null(), -5.0, 0.0), CU_OK);
        assert_eq!(
            pc.events(),
            vec![
                json!({"type": "scroll", "at": {"x": 50.0, "y": 60.0}, "dx": 0.0, "dy": 120.0}),
                json!({"type": "scroll", "at": null, "dx": -5.0, "dy": 0.0}),
            ]
        );

        assert_eq!(cu_type_text(pc.0, text.as_ptr()), CU_OK);
        assert_eq!(cu_key(pc.0, c"Cmd+Shift+s".as_ptr()), CU_OK);
        assert_eq!(cu_key_down(pc.0, c"shift".as_ptr(), CU_MOD_NONE), CU_OK);
        assert_eq!(cu_key_up(pc.0, c"shift".as_ptr(), CU_MOD_NONE), CU_OK);
        assert_eq!(cu_release_all(pc.0), CU_OK);
        let events = pc.events();
        assert_eq!(events[0], json!({"type": "type_text", "text": "héllo"}));
        assert_eq!(
            events[1],
            json!({"type": "key_down", "key": "s", "modifiers": {"cmd": true, "shift": true}})
        );
        assert_eq!(events[2]["type"], "key_up");
        assert_eq!(events[3], json!({"type": "key_down", "key": "shift", "modifiers": {}}));
        assert_eq!(events.len(), 5);
    }
}

#[test]
fn out_of_range_enums_are_rejected_without_input() {
    let pc = Computer::mock();
    // SAFETY: live handle; NUL-terminated strings.
    unsafe {
        assert_eq!(cu_click(pc.0, 1.0, 1.0, 999, 1, CU_MOD_NONE), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_click(pc.0, 1.0, 1.0, CU_BUTTON_LEFT, 0, CU_MOD_NONE), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_click(pc.0, 1.0, 1.0, CU_BUTTON_LEFT, 4, CU_MOD_NONE), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_click(pc.0, 1.0, 1.0, CU_BUTTON_LEFT, 1, 0x100), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_mouse_drag_to(pc.0, 1.0, 1.0, 1000), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_key(pc.0, c"hyper+x".as_ptr()), CU_ERR_INVALID_ARGUMENT);
        assert!(last_message().contains("hyper"), "{}", last_message());
        assert_eq!(cu_key_down(pc.0, c"notakey".as_ptr(), CU_MOD_NONE), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_key_down(pc.0, c"a".as_ptr(), 64), CU_ERR_INVALID_ARGUMENT);
    }
    assert!(pc.events().is_empty());
}

#[test]
fn perform_json_actions() {
    let pc = Computer::mock();
    // SAFETY: live handle; NUL-terminated strings.
    unsafe {
        assert_eq!(cu_perform(pc.0, c(r#"{"type":"click","at":{"x":10,"y":20},"count":2}"#).as_ptr()), CU_OK);
        assert_eq!(pc.events().len(), 5);
        assert_eq!(cu_perform(pc.0, c(r#"{"type":"key","chord":"cmd+c"}"#).as_ptr()), CU_OK);
        assert_eq!(cu_perform(pc.0, c(r#"{"type":"press","element":"mock:ok"}"#).as_ptr()), CU_OK);
        assert_eq!(
            pc.events().last().unwrap(),
            &json!({"type": "element_action", "element": "mock:ok", "action": "AXPress"})
        );

        assert_eq!(cu_perform(pc.0, c"{not json".as_ptr()), CU_ERR_INVALID_ARGUMENT);
        assert!(last_message().contains("action_json"), "{}", last_message());
        assert_eq!(cu_perform(pc.0, c(r#"{"type":"teleport"}"#).as_ptr()), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(
            cu_perform(pc.0, c(r#"{"type":"press","element":"gone"}"#).as_ptr()),
            CU_ERR_STALE_ELEMENT
        );
        assert_eq!(last_code(), "stale_element");
    }
    assert!(pc.events().is_empty());
}

#[test]
fn batches_report_every_step() {
    let pc = Computer::mock();
    let actions = c(r#"[
        {"type":"mouse_move","to":{"x":1,"y":2}},
        {"type":"press","element":"gone"},
        {"type":"type_text","text":"after"}
    ]"#);
    let (mut report, mut completed) = (null_mut(), 99usize);
    // SAFETY: live handle; NUL-terminated strings; valid out-parameters.
    unsafe {
        // Stop at the first failure: the third action never runs.
        assert_eq!(
            cu_perform_batch(pc.0, actions.as_ptr(), 1, &mut report, &mut completed),
            CU_ERR_STALE_ELEMENT
        );
        assert_eq!(last_code(), "stale_element");
        assert_eq!(completed, 1);
        let report_json = take_json(report);
        assert_eq!(report_json["completed"], 1);
        let steps = report_json["steps"].as_array().unwrap();
        assert_eq!(steps[0], json!({"status": "ok"}));
        assert_eq!(steps[1]["status"], "error");
        assert_eq!(steps[1]["code"], "stale_element");
        assert_eq!(steps[2], json!({"status": "skipped"}));
        assert_eq!(pc.event_types(), ["mouse_move"]);

        // Keep going: the third action runs, the status still reports the failure.
        assert_eq!(
            cu_perform_batch(pc.0, actions.as_ptr(), 0, &mut report, &mut completed),
            CU_ERR_STALE_ELEMENT
        );
        assert_eq!(completed, 2);
        assert_eq!(take_json(report)["steps"][2], json!({"status": "ok"}));
        assert_eq!(pc.event_types(), ["mouse_move", "type_text"]);

        // All good, and both out-parameters are optional.
        let ok = c(r#"[{"type":"wait","ms":0},{"type":"scroll","dy":10}]"#);
        assert_eq!(cu_perform_batch(pc.0, ok.as_ptr(), 1, null_mut(), null_mut()), CU_OK);
        assert_eq!(cu_perform_batch(pc.0, c"[]".as_ptr(), 1, &mut report, &mut completed), CU_OK);
        assert_eq!(take_json(report), json!({"completed": 0, "steps": []}));

        // A batch that does not parse runs nothing.
        pc.events();
        let bad = c(r#"[{"type":"mouse_move","to":{"x":1,"y":2}},{"type":"nope"}]"#);
        assert_eq!(
            cu_perform_batch(pc.0, bad.as_ptr(), 1, &mut report, &mut completed),
            CU_ERR_INVALID_ARGUMENT
        );
        assert!(report.is_null());
        assert_eq!(completed, 0);
        assert!(pc.events().is_empty());
    }
}

#[test]
fn flag_arguments_read_any_non_zero_byte_as_true() {
    // Flag arguments are `uint8_t`: a binding may pass any byte (or the low byte of a wider
    // int), and only 0 means false.
    let pc = Computer::mock();
    let actions = c(r#"[{"type":"press","element":"gone"},{"type":"type_text","text":"after"}]"#);
    let (mut out, mut observation, mut trusted) = (null_mut(), null_mut(), false);
    // SAFETY: live handles; NUL-terminated strings; valid out-parameters.
    unsafe {
        assert_eq!(cu_observe(pc.0, null(), &mut observation), CU_OK);
        let events_json = |take: u8| {
            let mut out = null_mut();
            assert_eq!(cu_mock_events_json(pc.0, take, &mut out), CU_OK);
            take_json(out).as_array().unwrap().len()
        };
        for flag in [2u8, 0x80, 0xff] {
            // stop_on_error: the step after the failure is skipped only when the flag is set.
            assert_eq!(
                cu_perform_batch(pc.0, actions.as_ptr(), flag, &mut out, null_mut()),
                CU_ERR_STALE_ELEMENT
            );
            assert_eq!(take_json(out)["steps"][1]["status"], "skipped", "stop_on_error={flag}");
            assert_eq!(
                cu_perform_batch(pc.0, actions.as_ptr(), 0, &mut out, null_mut()),
                CU_ERR_STALE_ELEMENT
            );
            assert_eq!(take_json(out)["steps"][1]["status"], "ok");

            // take: 0 leaves the recorded event in place, any other byte removes it.
            assert_eq!(events_json(0), 1);
            assert_eq!(events_json(0), 1);
            assert_eq!(events_json(flag), 1, "take={flag}");
            assert_eq!(events_json(0), 0);

            // trusted: 0 revokes, any other byte grants.
            assert_eq!(cu_mock_set_trusted(pc.0, 0), CU_OK);
            assert_eq!(cu_ax_is_trusted(pc.0, &mut trusted), CU_OK);
            assert!(!trusted);
            assert_eq!(cu_mock_set_trusted(pc.0, flag), CU_OK);
            assert_eq!(cu_ax_is_trusted(pc.0, &mut trusted), CU_OK);
            assert!(trusted, "trusted={flag}");

            // with_coordinates: the click point appears only when the flag is set.
            assert_eq!(cu_observation_text(observation, CU_OBSERVE_COMPACT, 0, flag, &mut out), CU_OK);
            assert!(take(out).contains("340,415"), "with_coordinates={flag}");
            assert_eq!(cu_observation_text(observation, CU_OBSERVE_COMPACT, 0, 0, &mut out), CU_OK);
            assert!(!take(out).contains("340,415"));
        }
        cu_observation_destroy(observation);
    }
}

fn get_match(matches: *const cu_matches_t, index: usize) -> cu_match_t {
    let mut m = std::mem::MaybeUninit::uninit();
    // SAFETY: live handle; `m` is valid storage, initialised on success.
    unsafe {
        assert_eq!(cu_matches_get(matches, index, m.as_mut_ptr()), CU_OK);
        m.assume_init()
    }
}

fn match_count(matches: *const cu_matches_t) -> usize {
    let mut n = 0;
    // SAFETY: live handle, valid out-parameter.
    assert_eq!(unsafe { cu_matches_count(matches, &mut n) }, CU_OK);
    n
}

#[test]
fn tree_snapshot_json_and_queries() {
    let pc = Computer::mock();
    let (mut tree, mut copy, mut matches) = (null_mut(), null_mut(), null_mut());
    let mut json = null_mut();
    let mut info = cu_tree_info_t::default();
    // SAFETY: live handles; NUL-terminated strings; valid out-parameters.
    unsafe {
        let mut options = std::mem::MaybeUninit::uninit();
        cu_tree_options_init(options.as_mut_ptr());
        let mut options = options.assume_init();
        assert!(options.visible_only && options.target == CU_TREE_FOCUSED_APP);
        options.max_depth = 50;
        assert_eq!(cu_tree_capture(pc.0, &options, &mut tree), CU_OK);
        options.target = 9;
        assert_eq!(cu_tree_capture(pc.0, &options, &mut copy), CU_ERR_INVALID_ARGUMENT);

        assert_eq!(cu_tree_info(tree, &mut info), CU_OK);
        assert_eq!(info, cu_tree_info_t { node_count: 4, pid: 4242, truncated: false });

        // JSON round trip: a tree rebuilt from its JSON answers queries the same way.
        assert_eq!(cu_tree_json(tree, &mut json), CU_OK);
        let text = take(json);
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["app_name"], "MockApp");
        assert_eq!(value["root"]["children"][0]["children"][1]["title"], "OK");
        assert_eq!(cu_tree_from_json(c(&text).as_ptr(), &mut copy), CU_OK);
        let mut rejected = null_mut();
        assert_eq!(cu_tree_from_json(c"{}".as_ptr(), &mut rejected), CU_ERR_INVALID_ARGUMENT);
        assert!(rejected.is_null());

        // The tree outlives its computer.
        drop(pc);

        for t in [tree, copy] {
            let selector = c(r#"window[title~="mock"] button[title="OK"]:enabled"#);
            assert_eq!(cu_tree_query(t, selector.as_ptr(), &mut matches), CU_OK);
            assert_eq!(match_count(matches), 1);
            let m = get_match(matches, 0);
            assert_eq!(borrowed(m.element_id), "mock:ok");
            assert_eq!(borrowed(m.role), "AXButton");
            assert_eq!(borrowed(m.label), "OK");
            assert_eq!(borrowed(m.path), "/0/1");
            assert!(m.has_frame && m.enabled && !m.focused);
            assert_eq!(m.frame, cu_rect_t { x: 300.0, y: 400.0, width: 80.0, height: 30.0 });
            assert_eq!(m.center, cu_point_t { x: 340.0, y: 415.0 });
            assert_eq!(m.score, 1.0);
            let mut out_of_range = std::mem::MaybeUninit::uninit();
            assert_eq!(cu_matches_get(matches, 1, out_of_range.as_mut_ptr()), CU_ERR_INVALID_ARGUMENT);
            cu_matches_destroy(matches);
        }

        // Several matches come back in document order; none is an empty list, not an error.
        assert_eq!(cu_tree_query(tree, c"*".as_ptr(), &mut matches), CU_OK);
        assert_eq!(match_count(matches), 4);
        assert_eq!(borrowed(get_match(matches, 0).role), "AXApplication");
        assert!(!get_match(matches, 0).has_frame);
        cu_matches_destroy(matches);
        assert_eq!(cu_tree_query(tree, c"slider".as_ptr(), &mut matches), CU_OK);
        assert_eq!(match_count(matches), 0);
        cu_matches_destroy(matches);

        // A malformed selector is an argument error and hands out nothing.
        assert_eq!(cu_tree_query(tree, c"button[".as_ptr(), &mut matches), CU_ERR_INVALID_ARGUMENT);
        assert!(matches.is_null());

        // Fuzzy search ranks by description.
        assert_eq!(cu_tree_find(tree, c"ok button".as_ptr(), 1, &mut matches), CU_OK);
        assert_eq!(match_count(matches), 1);
        let best = get_match(matches, 0);
        assert_eq!(borrowed(best.label), "OK");
        assert!(best.score > 0.5 && best.score <= 1.0);
        cu_matches_destroy(matches);

        // A path turns back into a selector that finds exactly that element.
        assert_eq!(cu_tree_selector_for(tree, c"/0/1".as_ptr(), &mut json), CU_OK);
        assert_eq!(take(json), r#"button[title="OK"]"#);
        assert_eq!(cu_tree_selector_for(tree, c"/9/9".as_ptr(), &mut json), CU_ERR_NOT_FOUND);
        assert_eq!(cu_tree_selector_for(tree, c"nope".as_ptr(), &mut json), CU_ERR_INVALID_ARGUMENT);

        cu_tree_destroy(tree);
        cu_tree_destroy(copy);
    }
}

#[test]
fn query_then_act_on_elements() {
    let pc = Computer::mock();
    let mut matches = null_mut();
    let mut json = null_mut();
    let mut rect = cu_rect_t::default();
    // SAFETY: live handles; NUL-terminated strings; valid out-parameters.
    unsafe {
        assert_eq!(cu_query(pc.0, c"textfield".as_ptr(), &mut matches), CU_OK);
        let field = get_match(matches, 0);
        assert_eq!(borrowed(field.label), "Name");
        let id = field.element_id;

        assert_eq!(cu_element_set_value(pc.0, id, c"Sam".as_ptr()), CU_OK);
        assert_eq!(cu_element_focus(pc.0, id), CU_OK);
        assert_eq!(cu_element_json(pc.0, id, &mut json), CU_OK);
        let element = take_json(json);
        assert_eq!(element["value"], "Sam");
        assert_eq!(element["focused"], true);
        assert_eq!(cu_focused_element_json(pc.0, &mut json), CU_OK);
        assert_eq!(take_json(json)["id"], "mock:field");
        assert_eq!(cu_element_frame(pc.0, id, &mut rect), CU_OK);
        assert_eq!(rect, cu_rect_t { x: 300.0, y: 340.0, width: 200.0, height: 24.0 });
        assert_eq!(cu_element_at_json(pc.0, 340.0, 415.0, &mut json), CU_OK);
        assert_eq!(take_json(json)["title"], "OK");
        assert_eq!(cu_element_at_json(pc.0, -50.0, -50.0, &mut json), CU_ERR_NOT_FOUND);
        cu_matches_destroy(matches);

        assert_eq!(cu_element_press(pc.0, c"mock:ok".as_ptr()), CU_OK);
        assert_eq!(cu_element_perform(pc.0, c"mock:ok".as_ptr(), c"AXPress".as_ptr()), CU_OK);
        assert_eq!(pc.event_types(), ["set_value", "focus", "element_action", "element_action"]);

        assert_eq!(cu_element_perform(pc.0, c"mock:ok".as_ptr(), c"AXShowMenu".as_ptr()), CU_ERR_UNSUPPORTED);
        assert_eq!(last_code(), "unsupported");
        assert_eq!(cu_element_press(pc.0, c"gone".as_ptr()), CU_ERR_STALE_ELEMENT);
        assert_eq!(cu_element_press(pc.0, c"".as_ptr()), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_element_frame(pc.0, c"mock:app".as_ptr(), &mut rect), CU_ERR_NOT_FOUND);
        assert_eq!(cu_query(pc.0, c"button[".as_ptr(), &mut matches), CU_ERR_INVALID_ARGUMENT);
    }
}

#[test]
fn missing_permission_is_reported_cleanly() {
    let pc = Computer::mock();
    let (mut tree, mut matches, mut observation) = (null_mut(), null_mut(), null_mut());
    let mut trusted = true;
    // SAFETY: live handle; valid out-parameters.
    unsafe {
        assert_eq!(cu_mock_set_trusted(pc.0, 0), CU_OK);
        assert_eq!(cu_ax_is_trusted(pc.0, &mut trusted), CU_OK);
        assert!(!trusted);
        assert_eq!(cu_tree_capture(pc.0, null(), &mut tree), CU_ERR_PERMISSION_DENIED);
        assert!(tree.is_null());
        assert_eq!(last_code(), "permission_denied");
        assert!(last_message().contains("Accessibility"), "{}", last_message());
        assert_eq!(cu_query(pc.0, c"button".as_ptr(), &mut matches), CU_ERR_PERMISSION_DENIED);
        assert_eq!(cu_element_press(pc.0, c"mock:ok".as_ptr()), CU_ERR_PERMISSION_DENIED);

        // Observing still works; it just has less to say, and says why.
        assert_eq!(cu_observe(pc.0, c(r#"{"ocr":"off"}"#).as_ptr(), &mut observation), CU_OK);
        let mut json = null_mut();
        assert_eq!(cu_observation_json(observation, &mut json), CU_OK);
        let notes = take_json(json)["notes"].to_string();
        assert!(notes.contains("Accessibility"), "{notes}");
        cu_observation_destroy(observation);

        assert_eq!(cu_mock_set_trusted(pc.0, 1), CU_OK);
        assert_eq!(cu_tree_capture(pc.0, null(), &mut tree), CU_OK);
        cu_tree_destroy(tree);
    }
}

#[test]
fn observation_text_marks_and_click() {
    let pc = Computer::mock();
    let mut observation = null_mut();
    let mut text = null_mut();
    let mut count = 0usize;
    let mut mark = cu_mark_t::default();
    // SAFETY: live handles; NUL-terminated strings; valid out-parameters.
    unsafe {
        assert_eq!(cu_observe(pc.0, null(), &mut observation), CU_OK);

        assert_eq!(cu_observation_text(observation, CU_OBSERVE_OUTLINE, 0, 0, &mut text), CU_OK);
        let outline = take(text);
        assert!(outline.starts_with("app: MockApp\n"), "{outline}");
        assert!(outline.contains(r#"[2] button "OK""#), "{outline}");
        assert!(outline.contains(r#"[1] textfield "Name""#), "{outline}");

        assert_eq!(cu_observation_text(observation, CU_OBSERVE_COMPACT, 0, 1, &mut text), CU_OK);
        let compact = take(text);
        assert!(compact.contains("340,415") && !outline.contains("340,415"), "{compact}");
        assert_eq!(cu_observation_text(observation, 99, 0, 0, &mut text), CU_ERR_INVALID_ARGUMENT);
        for format in [CU_OBSERVE_MARKDOWN, CU_OBSERVE_JSON, CU_OBSERVE_HTML] {
            assert_eq!(cu_observation_text(observation, format, 500, 0, &mut text), CU_OK);
            assert!(take(text).contains("OK"));
        }

        let options = c(r#"{"format":"compact","coords":"frame","max_elements":1}"#);
        assert_eq!(cu_observation_render_json(observation, options.as_ptr(), &mut text), CU_OK);
        let rendered = take_json(text);
        assert_eq!(rendered["marks_total"], 2);
        assert_eq!(rendered["marks_shown"], 1);
        assert!(rendered["text"].as_str().unwrap().contains("app: MockApp"));
        assert_eq!(cu_observation_render_json(observation, null(), &mut text), CU_OK);
        assert_eq!(take_json(text)["text"], outline);
        assert_eq!(
            cu_observation_render_json(observation, c(r#"{"format":"pdf"}"#).as_ptr(), &mut text),
            CU_ERR_INVALID_ARGUMENT
        );

        assert_eq!(cu_observation_mark_count(observation, &mut count), CU_OK);
        assert_eq!(count, 2);
        assert_eq!(cu_observation_mark(observation, 2, &mut mark), CU_OK);
        assert_eq!(mark.index, 2);
        assert!(mark.has_frame && mark.has_point && mark.has_element && mark.pressable && !mark.disabled);
        assert_eq!(mark.point, cu_point_t { x: 340.0, y: 415.0 });
        assert_eq!(mark.frame, cu_rect_t { x: 300.0, y: 400.0, width: 80.0, height: 30.0 });
        assert_eq!(cu_observation_mark_at(observation, 0, &mut mark), CU_OK);
        assert_eq!(mark.index, 1);
        assert_eq!(cu_observation_mark_at(observation, 2, &mut mark), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_observation_mark(observation, 77, &mut mark), CU_ERR_NOT_FOUND);
        assert_eq!(last_message(), "not found: no mark [77] in this observation");

        assert_eq!(cu_observation_mark_element_id(observation, 2, &mut text), CU_OK);
        assert_eq!(take(text), "mock:ok");
        assert_eq!(cu_observation_mark_element_id(observation, 77, &mut text), CU_ERR_NOT_FOUND);
        assert!(text.is_null());

        // "click 2" becomes an accessibility press: no mouse movement.
        pc.events();
        assert_eq!(cu_observation_click(pc.0, observation, 2), CU_OK);
        assert_eq!(
            pc.events(),
            vec![json!({"type": "element_action", "element": "mock:ok", "action": "AXPress"})]
        );
        assert_eq!(cu_observation_click(pc.0, observation, 77), CU_ERR_NOT_FOUND);
        assert!(pc.events().is_empty());

        assert_eq!(cu_observation_json(observation, &mut text), CU_OK);
        let full = take_json(text);
        assert_eq!(full["app"]["name"], "MockApp");
        assert_eq!(full["marks"].as_array().unwrap().len(), 2);

        let mut rejected = null_mut();
        assert_eq!(cu_observe(pc.0, c"[1]".as_ptr(), &mut rejected), CU_ERR_INVALID_ARGUMENT);
        let bad = c(r#"{"ocr":"sometimes"}"#);
        assert_eq!(cu_observe(pc.0, bad.as_ptr(), &mut rejected), CU_ERR_INVALID_ARGUMENT);
        assert!(rejected.is_null());
        cu_observation_destroy(observation);
    }
}

#[test]
fn observation_from_a_tree_alone() {
    let tree_json = c(r#"{"pid":7,"app_name":"Notes","root":{"id":"w","role":"AXWindow","title":"Notes",
        "frame":{"x":0,"y":0,"width":400,"height":300},"children":[
        {"id":"b","role":"AXButton","title":"New Note","actions":["AXPress"],
         "frame":{"x":10,"y":10,"width":80,"height":20}}]}}"#);
    let (mut tree, mut observation, mut text) = (null_mut(), null_mut(), null_mut());
    // SAFETY: NUL-terminated strings; valid out-parameters; handles destroyed once.
    unsafe {
        assert_eq!(cu_tree_from_json(tree_json.as_ptr(), &mut tree), CU_OK);
        assert_eq!(cu_tree_observe(tree, null(), &mut observation), CU_OK);
        cu_tree_destroy(tree);
        assert_eq!(cu_observation_text(observation, CU_OBSERVE_OUTLINE, 0, 0, &mut text), CU_OK);
        let outline = take(text);
        assert!(outline.contains(r#"[1] button "New Note""#), "{outline}");
        cu_observation_destroy(observation);
    }
}

#[test]
fn apps_and_windows() {
    let pc = Computer::mock();
    let mut json = null_mut();
    let mut pid = 0i32;
    let mut count = 0usize;
    let mut windows = [cu_window_t::default(); 2];
    // SAFETY: live handle; NUL-terminated strings; valid out-parameters.
    unsafe {
        assert_eq!(cu_apps_json(pc.0, &mut json), CU_OK);
        let apps = take_json(json);
        assert_eq!(apps[0]["bundle_id"], "com.example.MockApp");
        assert_eq!(cu_frontmost_app_json(pc.0, &mut json), CU_OK);
        assert_eq!(take_json(json), apps[0]);
        assert_eq!(cu_frontmost_app_pid(pc.0, &mut pid), CU_OK);
        assert_eq!(pid, 4242);

        assert_eq!(cu_windows_json(pc.0, &mut json), CU_OK);
        assert_eq!(take_json(json)[0]["title"], "Mock Window");
        assert_eq!(cu_windows(pc.0, null_mut(), 0, &mut count), CU_OK);
        assert_eq!(count, 1);
        assert_eq!(cu_windows(pc.0, windows.as_mut_ptr(), windows.len(), &mut count), CU_OK);
        let expected = cu_window_t {
            id: 1,
            pid: 4242,
            bounds: cu_rect_t { x: 200.0, y: 200.0, width: 600.0, height: 400.0 },
            layer: 0,
            on_screen: true,
        };
        assert_eq!(windows, [expected, cu_window_t::default()]);

        pid = 0;
        assert_eq!(cu_app_launch(pc.0, c"com.example.MockApp".as_ptr(), &mut pid), CU_OK);
        assert_eq!(pid, 4242);
        assert_eq!(cu_app_launch(pc.0, c"MockApp".as_ptr(), null_mut()), CU_OK);
        assert_eq!(cu_app_launch(pc.0, c"Nope".as_ptr(), &mut pid), CU_ERR_NOT_FOUND);
        assert_eq!(cu_app_activate(pc.0, 4242), CU_OK);
        assert_eq!(cu_app_activate(pc.0, 1), CU_ERR_NOT_FOUND);
        assert_eq!(cu_window_focus(pc.0, 1), CU_OK);
        assert_eq!(cu_window_focus(pc.0, 9), CU_ERR_NOT_FOUND);
        assert_eq!(cu_open(pc.0, c"https://example.com".as_ptr()), CU_OK);
        assert_eq!(cu_app_hide(pc.0, 4242), CU_ERR_UNSUPPORTED);
        assert_eq!(cu_app_unhide(pc.0, 4242), CU_ERR_UNSUPPORTED);
        assert_eq!(pc.event_types(), ["launch", "launch", "activate", "focus_window", "open"]);

        assert_eq!(cu_app_quit(pc.0, 4242), CU_OK);
        assert_eq!(cu_frontmost_app_pid(pc.0, &mut pid), CU_ERR_NOT_FOUND);
        assert_eq!(cu_windows(pc.0, null_mut(), 0, &mut count), CU_OK);
        assert_eq!(count, 0);
    }
}

#[test]
fn text_recognition_typed_and_json() {
    let pc = Computer::mock();
    let frame = small_frame();
    let (mut regions, mut json) = (null_mut(), null_mut());
    let mut count = 0usize;
    // SAFETY: live handles; NUL-terminated strings; valid out-parameters.
    unsafe {
        let custom = c(r#"[{"text":"Save","bounds":{"x":1,"y":2,"width":30,"height":10},"confidence":0.5},
                           {"text":"Cancel","bounds":{"x":40,"y":2,"width":40,"height":10},"confidence":0.25}]"#);
        assert_eq!(cu_mock_set_text_json(pc.0, custom.as_ptr()), CU_OK);
        assert_eq!(cu_mock_set_text_json(pc.0, c"{}".as_ptr()), CU_ERR_INVALID_ARGUMENT);

        assert_eq!(cu_recognize_text(pc.0, frame, &mut regions), CU_OK);
        assert_eq!(cu_text_regions_count(regions, &mut count), CU_OK);
        assert_eq!(count, 2);
        let mut region = std::mem::MaybeUninit::uninit();
        assert_eq!(cu_text_regions_get(regions, 1, region.as_mut_ptr()), CU_OK);
        let region = region.assume_init();
        assert_eq!(borrowed(region.text), "Cancel");
        assert_eq!(region.bounds, cu_rect_t { x: 40.0, y: 2.0, width: 40.0, height: 10.0 });
        assert_eq!(region.confidence, 0.25);
        let mut past = std::mem::MaybeUninit::uninit();
        assert_eq!(cu_text_regions_get(regions, 2, past.as_mut_ptr()), CU_ERR_INVALID_ARGUMENT);
        cu_text_regions_destroy(regions);

        assert_eq!(cu_recognize_text_json(pc.0, frame, &mut json), CU_OK);
        assert_eq!(take_json(json)[0]["text"], "Save");
        cu_frame_destroy(frame);
    }
}

#[test]
fn mock_tree_and_frame_can_be_replaced() {
    let pc = Computer::mock();
    let frame = small_frame();
    let (mut captured, mut matches) = (null_mut(), null_mut());
    let mut events = 0usize;
    // SAFETY: live handles; NUL-terminated strings; valid out-parameters.
    unsafe {
        let tree = c(r#"{"pid":9,"app_name":"Calc","root":{"id":"r","role":"AXWindow","children":[
            {"id":"seven","role":"AXButton","title":"7","actions":["AXPress"]}]}}"#);
        assert_eq!(cu_mock_set_tree_json(pc.0, tree.as_ptr()), CU_OK);
        assert_eq!(cu_mock_set_tree_json(pc.0, c"[]".as_ptr()), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_query(pc.0, c(r#"button[title="7"]"#).as_ptr(), &mut matches), CU_OK);
        assert_eq!(borrowed(get_match(matches, 0).element_id), "seven");
        cu_matches_destroy(matches);
        assert_eq!(cu_element_press(pc.0, c"seven".as_ptr()), CU_OK);
        assert_eq!(cu_mock_event_count(pc.0, &mut events), CU_OK);
        assert_eq!(events, 1);
        assert_eq!(cu_mock_clear_events(pc.0), CU_OK);
        assert_eq!(cu_mock_event_count(pc.0, &mut events), CU_OK);
        assert_eq!(events, 0);

        assert_eq!(cu_mock_set_frame(pc.0, frame), CU_OK);
        cu_frame_destroy(frame);
        assert_eq!(cu_capture(pc.0, null(), &mut captured), CU_OK);
        assert_eq!((frame_info(captured).width, frame_info(captured).height), (3, 2));
        cu_frame_destroy(captured);
    }
}

#[test]
fn mock_helpers_refuse_other_backends() {
    // The only non-mock computer this test can build without touching the machine is the
    // system one; where that is unavailable there is nothing to check.
    let mut system = null_mut();
    // SAFETY: valid out-parameter; the handle (if any) is destroyed once.
    unsafe {
        match cu_computer_create_system(&mut system) {
            CU_OK => {
                let mut kind = 99;
                assert_eq!(cu_computer_kind(system, &mut kind), CU_OK);
                assert_eq!(kind, CU_BACKEND_SYSTEM);
                let mut n = 0usize;
                assert_eq!(cu_mock_event_count(system, &mut n), CU_ERR_INVALID_ARGUMENT);
                assert_eq!(cu_mock_set_trusted(system, 0), CU_ERR_INVALID_ARGUMENT);
                assert!(last_message().contains("not a mock"), "{}", last_message());
                cu_computer_destroy(system);
            }
            status => {
                assert_eq!(status, CU_ERR_UNSUPPORTED, "{}", last_message());
                assert_eq!(last_code(), "unsupported");
                assert!(system.is_null());
            }
        }
    }
}

#[test]
fn one_computer_serves_many_threads() {
    const THREADS: usize = 8;
    const ROUNDS: usize = 200;
    let pc = Computer::mock();
    std::thread::scope(|scope| {
        for t in 0..THREADS {
            let pc = &pc;
            scope.spawn(move || {
                let mut point = cu_point_t::default();
                let mut matches = null_mut();
                let mut frame = null_mut();
                for i in 0..ROUNDS {
                    // SAFETY: the handle is live for the whole scope and documented thread-safe.
                    unsafe {
                        assert_eq!(cu_click(pc.0, t as f64, i as f64, CU_BUTTON_LEFT, 1, CU_MOD_NONE), CU_OK);
                        assert_eq!(cu_cursor_position(pc.0, &mut point), CU_OK);
                        if i % 20 == 0 {
                            assert_eq!(cu_query(pc.0, c"button".as_ptr(), &mut matches), CU_OK);
                            assert_eq!(match_count(matches), 1);
                            cu_matches_destroy(matches);
                            assert_eq!(cu_capture(pc.0, null(), &mut frame), CU_OK);
                            assert_eq!(frame_info(frame).width, 2560);
                            cu_frame_destroy(frame);
                        }
                        // Errors stay on the thread that caused them.
                        if t % 2 == 0 {
                            assert_eq!(cu_window_focus(pc.0, 1000 + t as u32), CU_ERR_NOT_FOUND);
                            assert_eq!(last_message(), format!("not found: window {}", 1000 + t));
                        } else {
                            assert_eq!(cu_key(pc.0, c"hyper+x".as_ptr()), CU_ERR_INVALID_ARGUMENT);
                            assert_eq!(last_code(), "invalid_argument");
                        }
                    }
                }
            });
        }
    });
    let mut count = 0usize;
    // SAFETY: live handle, valid out-parameter.
    assert_eq!(unsafe { cu_mock_event_count(pc.0, &mut count) }, CU_OK);
    assert_eq!(count, THREADS * ROUNDS * 3, "every click is move + down + up");
}

#[test]
fn shared_frames_and_trees_can_be_read_from_many_threads() {
    struct Shared(*const cu_tree_t, *const cu_frame_t);
    // SAFETY: trees and frames are documented as immutable and safe for concurrent reads.
    unsafe impl Sync for Shared {}

    let pc = Computer::mock();
    let (mut tree, mut frame) = (null_mut(), null_mut());
    // SAFETY: live handle; valid out-parameters.
    unsafe {
        assert_eq!(cu_tree_capture(pc.0, null(), &mut tree), CU_OK);
        assert_eq!(cu_capture(pc.0, null(), &mut frame), CU_OK);
    }
    let shared = Shared(tree, frame);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let shared = &shared;
            scope.spawn(move || {
                for _ in 0..100 {
                    let mut matches = null_mut();
                    // SAFETY: both handles outlive the scope.
                    unsafe {
                        assert_eq!(cu_tree_query(shared.0, c"button:enabled".as_ptr(), &mut matches), CU_OK);
                        assert_eq!(borrowed(get_match(matches, 0).label), "OK");
                        cu_matches_destroy(matches);
                    }
                    let info = frame_info(shared.1);
                    // SAFETY: the pixel pointer is valid while the frame is alive.
                    assert_eq!(unsafe { *info.data.add(3) }, 255);
                }
            });
        }
    });
    // SAFETY: no thread is using the handles any more.
    unsafe {
        cu_tree_destroy(tree);
        cu_frame_destroy(frame);
    }
}

#[cfg(any(unix, windows))]
mod daemon {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_daemon::{Server, ServerConfig};

    fn socket_path(name: &str) -> std::path::PathBuf {
        // Unix socket paths are short (104 bytes on macOS), so use the system temp dir.
        std::env::temp_dir().join(format!("cu-ffi-{name}-{}.sock", std::process::id()))
    }

    #[test]
    fn daemon_backend_drives_a_remote_computer() {
        let mock = MockComputer::new();
        let socket = socket_path("drive");
        let server = Server::bind(mock.backend(), ServerConfig::at(&socket)).unwrap().spawn();
        let path = c(socket.to_str().unwrap());

        let mut pc = null_mut();
        let (mut kind, mut frame, mut matches, mut report) = (99, null_mut(), null_mut(), null_mut());
        let mut completed = 0usize;
        // SAFETY: NUL-terminated strings; valid out-parameters; handles destroyed once.
        unsafe {
            assert_eq!(cu_computer_create_daemon(path.as_ptr(), &mut pc), CU_OK, "{}", last_message());
            assert_eq!(cu_computer_kind(pc, &mut kind), CU_OK);
            assert_eq!(kind, CU_BACKEND_DAEMON);
            let mut n = 0usize;
            assert_eq!(cu_mock_event_count(pc, &mut n), CU_ERR_INVALID_ARGUMENT, "not a mock handle");

            assert_eq!(cu_click(pc, 320.0, 415.0, CU_BUTTON_LEFT, 1, CU_MOD_NONE), CU_OK);
            assert_eq!(mock.take_events().len(), 3);

            // Pixels arrive (through shared memory where available) as an ordinary frame.
            assert_eq!(cu_capture(pc, null(), &mut frame), CU_OK, "{}", last_message());
            let info = frame_info(frame);
            assert_eq!((info.width, info.height), (2560, 1600));
            assert_eq!(*info.data.add(3), 255);
            cu_frame_destroy(frame);

            assert_eq!(cu_query(pc, c"button".as_ptr(), &mut matches), CU_OK);
            assert_eq!(borrowed(get_match(matches, 0).label), "OK");
            cu_matches_destroy(matches);

            // Errors keep their code across the socket.
            assert_eq!(cu_window_focus(pc, 99), CU_ERR_NOT_FOUND);
            assert_eq!(last_code(), "not_found");
            assert_eq!(cu_element_press(pc, c"gone".as_ptr()), CU_ERR_STALE_ELEMENT);

            // A batch is one round trip and reports per step, like the in-process path.
            let actions = c(r#"[{"type":"type_text","text":"hi"},{"type":"press","element":"gone"},
                                {"type":"key","chord":"return"}]"#);
            assert_eq!(
                cu_perform_batch(pc, actions.as_ptr(), 1, &mut report, &mut completed),
                CU_ERR_STALE_ELEMENT
            );
            assert_eq!(completed, 1);
            let steps = take_json(report);
            assert_eq!(steps["steps"][0], json!({"status": "ok"}));
            assert_eq!(steps["steps"][1]["code"], "stale_element");
            assert_eq!(steps["steps"][2], json!({"status": "skipped"}));
            assert_eq!(mock.take_events(), vec![cu_core::mock::InputEvent::TypeText("hi".into())]);

            cu_computer_destroy(pc);
        }
        server.stop().unwrap();
        let _ = std::fs::remove_file(&socket);
    }

    #[test]
    fn connecting_to_nothing_fails_cleanly() {
        let path = c(socket_path("absent").to_str().unwrap());
        let mut pc = null_mut();
        // SAFETY: NUL-terminated strings; valid out-parameter.
        unsafe {
            let status = cu_computer_create_daemon(path.as_ptr(), &mut pc);
            assert_ne!(status, CU_OK);
            assert!(pc.is_null());
            assert_eq!(status, cu_last_error_status());
            assert!(!last_message().is_empty());

            assert_eq!(
                cu_computer_create_daemon_tcp(c"not an address".as_ptr(), c"token".as_ptr(), &mut pc),
                CU_ERR_INVALID_ARGUMENT
            );
            assert!(last_message().contains("ip:port"), "{}", last_message());
            assert!(pc.is_null());
        }
    }
}
