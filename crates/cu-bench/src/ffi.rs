//! Calls through the C ABI (`cu-ffi`), for measuring what the `extern "C"` layer adds over the
//! Rust API: handle validation, status codes, thread-local errors, struct and string
//! out-parameters. The functions called are the same exported symbols a C, Swift or Go caller
//! links against (cu-ffi is linked as an rlib, so there is no dynamic-loader indirection).
//!
//! The wrappers are typed so input can only ever reach a **mock** computer: [`MockHandle`]
//! has the click and perform methods, [`SystemHandle`] only read-only queries.

use std::ffi::{c_char, CStr};

use cu_ffi::{
    cu_abi_version, cu_click, cu_computer_create_mock, cu_computer_create_system, cu_computer_destroy,
    cu_computer_t, cu_cursor_position, cu_mock_clear_events, cu_perform, cu_point_t, cu_status_t,
    cu_string_free, cu_windows_json, CU_BUTTON_LEFT, CU_MOD_NONE, CU_OK,
};

/// Turn a status into a `Result`, naming the call.
fn check(status: cu_status_t, what: &str) -> Result<(), String> {
    if status == CU_OK {
        Ok(())
    } else {
        Err(format!("{what} returned status {status}"))
    }
}

/// The ABI version: one call across the boundary with no arguments (the floor).
pub fn abi_version() -> u32 {
    cu_abi_version()
}

/// The argument-checking error path: `cu_cursor_position` on a NULL handle. Returns the
/// status (non-zero).
pub fn null_handle_error() -> cu_status_t {
    let mut p = cu_point_t::default();
    // SAFETY: a NULL handle is a documented, checked error; `p` is valid storage.
    unsafe { cu_cursor_position(std::ptr::null(), &mut p) }
}

/// An owned `cu_computer_t` (destroyed on drop).
struct Handle(*mut cu_computer_t);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the pointer came from a cu_computer_create_* call and is destroyed once.
        unsafe { cu_computer_destroy(self.0) }
    }
}

impl Handle {
    fn cursor(&self) -> Result<(f64, f64), String> {
        let mut p = cu_point_t::default();
        // SAFETY: live handle, valid out-parameter.
        check(unsafe { cu_cursor_position(self.0, &mut p) }, "cu_cursor_position")?;
        Ok((p.x, p.y))
    }
}

/// A mock computer behind the C ABI: input calls are recorded, nothing reaches the OS.
pub struct MockHandle {
    h: Handle,
    calls: u32,
}

/// Recorded mock events are drained this often so the log does not grow without bound.
const DRAIN_EVERY: u32 = 4096;

impl MockHandle {
    pub fn new() -> Result<Self, String> {
        let mut p = std::ptr::null_mut();
        // SAFETY: `p` is valid storage for the new handle.
        check(unsafe { cu_computer_create_mock(&mut p) }, "cu_computer_create_mock")?;
        Ok(Self { h: Handle(p), calls: 0 })
    }

    /// `cu_cursor_position` on the mock.
    pub fn cursor(&self) -> Result<(f64, f64), String> {
        self.h.cursor()
    }

    fn drain(&mut self) {
        self.calls += 1;
        if self.calls.is_multiple_of(DRAIN_EVERY) {
            // SAFETY: live mock handle.
            unsafe { cu_mock_clear_events(self.h.0) };
        }
    }

    /// `cu_click` on the mock (move, down, up recorded).
    pub fn click(&mut self, x: f64, y: f64) -> Result<(), String> {
        // SAFETY: live handle; plain values.
        let s = unsafe { cu_click(self.h.0, x, y, CU_BUTTON_LEFT, 1, CU_MOD_NONE) };
        self.drain();
        check(s, "cu_click")
    }

    /// `cu_perform` with a JSON action on the mock.
    pub fn perform_json(&mut self, action: &CStr) -> Result<(), String> {
        // SAFETY: live handle, NUL-terminated string borrowed for the call.
        let s = unsafe { cu_perform(self.h.0, action.as_ptr()) };
        self.drain();
        check(s, "cu_perform")
    }
}

/// The real macOS computer behind the C ABI, exposing **read-only** queries only.
pub struct SystemHandle {
    h: Handle,
}

impl SystemHandle {
    /// `cu_computer_create_system` (fails with a status on platforms without the backend).
    pub fn new() -> Result<Self, String> {
        let mut p = std::ptr::null_mut();
        // SAFETY: `p` is valid storage for the new handle.
        check(unsafe { cu_computer_create_system(&mut p) }, "cu_computer_create_system")?;
        Ok(Self { h: Handle(p) })
    }

    /// `cu_cursor_position` (read-only).
    pub fn cursor(&self) -> Result<(f64, f64), String> {
        self.h.cursor()
    }

    /// `cu_windows_json` + `cu_string_free` (read-only); returns the JSON length.
    pub fn windows_json_len(&self) -> Result<usize, String> {
        let mut out: *mut c_char = std::ptr::null_mut();
        // SAFETY: live handle, valid out-parameter.
        check(unsafe { cu_windows_json(self.h.0, &mut out) }, "cu_windows_json")?;
        if out.is_null() {
            return Err("cu_windows_json returned NULL".into());
        }
        // SAFETY: on success `out` is a NUL-terminated string owned by us until freed.
        let len = unsafe { CStr::from_ptr(out) }.to_bytes().len();
        // SAFETY: returned by this library through `char **`, freed once.
        unsafe { cu_string_free(out) };
        Ok(len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_calls_through_the_c_abi() {
        assert!(abi_version() >= 1);
        assert_ne!(null_handle_error(), CU_OK);
        let mut m = MockHandle::new().unwrap();
        assert!(m.cursor().is_ok());
        for _ in 0..(DRAIN_EVERY + 3) {
            m.click(10.0, 20.0).unwrap();
        }
        m.perform_json(c"{\"type\":\"click\",\"at\":{\"x\":10,\"y\":20}}").unwrap();
        assert!(m.perform_json(c"{\"type\":\"nope\"}").is_err());
        assert_eq!(m.cursor().unwrap(), (10.0, 20.0));
    }
}
