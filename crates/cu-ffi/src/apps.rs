//! Applications and windows: JSON listings and typed helpers for the common operations.

use std::ffi::c_char;

use cu_core::WindowId;

use crate::computer::{computer, cu_computer_t};
use crate::error::{cu_status_t, guard, invalid};
use crate::memory::{check_out, init_out, json_out, str_arg};
use crate::types::cu_rect_t;

/// One window, without its strings (use `cu_windows_json` for titles and app names).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct cu_window_t {
    /// Window id, for `cu_window_focus`, `CU_CAPTURE_WINDOW` and `CU_TREE_WINDOW`.
    pub id: u32,
    /// Process id of the owning application.
    pub pid: i32,
    /// Bounds in global points.
    pub bounds: cu_rect_t,
    /// Window layer; 0 is the normal application layer.
    pub layer: i32,
    pub on_screen: bool,
}

/// Running applications as a JSON array:
/// `[{"pid":4242,"name":"MockApp","bundle_id":"com.example.MockApp","path":"/Applications/MockApp.app","active":true,"hidden":false}]`.
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_apps_json(computer: *const cu_computer_t, out: *mut *mut c_char) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        let apps = unsafe { self::computer(computer) }?.backend.apps.running_apps()?;
        unsafe { json_out(out, &apps) }
    })
}

/// The frontmost application as a JSON object (one entry of `cu_apps_json`).
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frontmost_app_json(
    computer: *const cu_computer_t,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        let app = unsafe { self::computer(computer) }?.backend.apps.frontmost_app()?;
        unsafe { json_out(out, &app) }
    })
}

/// Process id of the frontmost application, written to `*out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frontmost_app_pid(computer: *const cu_computer_t, out: *mut i32) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let app = unsafe { self::computer(computer) }?.backend.apps.frontmost_app()?;
        unsafe { out.write(app.pid) };
        Ok(())
    })
}

/// All windows, front to back, as a JSON array:
/// `[{"id":1,"pid":4242,"app_name":"MockApp","title":"Mock Window","bounds":{...},"layer":0,"on_screen":true}]`.
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_windows_json(
    computer: *const cu_computer_t,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        let windows = unsafe { self::computer(computer) }?.backend.apps.windows()?;
        unsafe { json_out(out, &windows) }
    })
}

/// All windows, front to back, as structs. Writes up to `capacity` entries to `out` and the
/// total number of windows to `*count`; call with `capacity` 0 (and `out` NULL) to size the array.
///
/// Ownership: `out` is caller storage for `capacity` structs; `count` may be NULL. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_windows(
    computer: *const cu_computer_t,
    out: *mut cu_window_t,
    capacity: usize,
    count: *mut usize,
) -> cu_status_t {
    guard(|| {
        if out.is_null() && capacity != 0 {
            return Err(invalid("out-parameter `out` is NULL but `capacity` is not 0"));
        }
        // SAFETY: the caller passes a live handle.
        let windows = unsafe { self::computer(computer) }?.backend.apps.windows()?;
        for (i, w) in windows.iter().take(capacity).enumerate() {
            let window = cu_window_t {
                id: w.id.0,
                pid: w.pid,
                bounds: w.bounds.into(),
                layer: w.layer,
                on_screen: w.on_screen,
            };
            // SAFETY: `i < capacity`, and the caller provides storage for `capacity` structs.
            unsafe { out.add(i).write(window) };
        }
        if !count.is_null() {
            // SAFETY: non-null; the caller provides storage for one `size_t`.
            unsafe { count.write(windows.len()) };
        }
        Ok(())
    })
}

/// Launch an application (or bring it forward if already running) by bundle id, name or path.
/// Its process id is written to `*pid` (may be NULL).
///
/// Ownership: `app` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_app_launch(
    computer: *const cu_computer_t,
    app: *const c_char,
    pid: *mut i32,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle, a NUL-terminated string, and NULL or
        // writable storage.
        let c = unsafe { self::computer(computer) }?;
        let launched = c.backend.apps.launch(unsafe { str_arg(app, "app") }?)?;
        if !pid.is_null() {
            unsafe { pid.write(launched) };
        }
        Ok(())
    })
}

/// Bring the application with process id `pid` to the front. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_app_activate(computer: *const cu_computer_t, pid: i32) -> cu_status_t {
    // SAFETY: the caller passes a live handle.
    guard(|| unsafe { self::computer(computer) }?.backend.apps.activate(pid))
}

/// Ask the application with process id `pid` to quit. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_app_quit(computer: *const cu_computer_t, pid: i32) -> cu_status_t {
    // SAFETY: the caller passes a live handle.
    guard(|| unsafe { self::computer(computer) }?.backend.apps.quit(pid))
}

/// Hide the application with process id `pid`. `CU_ERR_UNSUPPORTED` on backends without it.
/// Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_app_hide(computer: *const cu_computer_t, pid: i32) -> cu_status_t {
    // SAFETY: the caller passes a live handle.
    guard(|| unsafe { self::computer(computer) }?.backend.apps.hide(pid))
}

/// Unhide the application with process id `pid`. `CU_ERR_UNSUPPORTED` on backends without it.
/// Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_app_unhide(computer: *const cu_computer_t, pid: i32) -> cu_status_t {
    // SAFETY: the caller passes a live handle.
    guard(|| unsafe { self::computer(computer) }?.backend.apps.unhide(pid))
}

/// Raise the window with id `window_id` and make it key. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_window_focus(computer: *const cu_computer_t, window_id: u32) -> cu_status_t {
    // SAFETY: the caller passes a live handle.
    guard(|| unsafe { self::computer(computer) }?.backend.apps.focus_window(WindowId(window_id)))
}

/// Open a URL or file path with its default handler.
///
/// Ownership: `target` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_open(computer: *const cu_computer_t, target: *const c_char) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let c = unsafe { self::computer(computer) }?;
        c.backend.apps.open(unsafe { str_arg(target, "target") }?)
    })
}
