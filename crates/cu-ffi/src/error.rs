//! Status codes, the thread-local last error, and the panic guard every entry point runs under.

use std::any::Any;
use std::cell::RefCell;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};

use cu_core::Error;

/// Result of every fallible call: `CU_OK` (0) or one of the `CU_ERR_*` values.
pub type cu_status_t = i32;

/// Success.
pub const CU_OK: cu_status_t = 0;
/// A macOS privacy permission (Screen Recording, Accessibility, ...) is missing.
pub const CU_ERR_PERMISSION_DENIED: cu_status_t = 1;
/// The window, app, display, element or selector match does not exist.
pub const CU_ERR_NOT_FOUND: cu_status_t = 2;
/// The operation did not finish in time.
pub const CU_ERR_TIMEOUT: cu_status_t = 3;
/// Not available on this platform, backend or build.
pub const CU_ERR_UNSUPPORTED: cu_status_t = 4;
/// A NULL pointer, wrong handle type, invalid UTF-8, malformed JSON or out-of-range value.
pub const CU_ERR_INVALID_ARGUMENT: cu_status_t = 5;
/// The element id no longer refers to a live UI element; take a new tree.
pub const CU_ERR_STALE_ELEMENT: cu_status_t = 6;
/// A safety policy refused the action.
pub const CU_ERR_BLOCKED: cu_status_t = 7;
/// The operation was cancelled.
pub const CU_ERR_CANCELLED: cu_status_t = 8;
/// The operating system reported an error.
pub const CU_ERR_PLATFORM: cu_status_t = 9;
/// An I/O error, e.g. the daemon socket could not be reached.
pub const CU_ERR_IO: cu_status_t = 10;
/// Any other failure.
pub const CU_ERR_OTHER: cu_status_t = 11;
/// A bug inside the library: a Rust panic was caught at the boundary. The handle that was
/// being used is still safe to destroy.
pub const CU_ERR_PANIC: cu_status_t = 12;

struct LastError {
    status: cu_status_t,
    code: &'static CStr,
    message: Option<CString>,
}

thread_local! {
    static LAST: RefCell<LastError> =
        const { RefCell::new(LastError { status: CU_OK, code: c"ok", message: None }) };
}

/// The stable status and code string for an error. The code strings are exactly
/// [`cu_core::Error::code`].
pub(crate) fn classify(e: &Error) -> (cu_status_t, &'static CStr) {
    match e {
        Error::PermissionDenied(_) => (CU_ERR_PERMISSION_DENIED, c"permission_denied"),
        Error::NotFound(_) => (CU_ERR_NOT_FOUND, c"not_found"),
        Error::Timeout(..) => (CU_ERR_TIMEOUT, c"timeout"),
        Error::Unsupported(_) => (CU_ERR_UNSUPPORTED, c"unsupported"),
        Error::InvalidArgument(_) => (CU_ERR_INVALID_ARGUMENT, c"invalid_argument"),
        Error::StaleElement(_) => (CU_ERR_STALE_ELEMENT, c"stale_element"),
        Error::Blocked(_) => (CU_ERR_BLOCKED, c"blocked"),
        Error::Cancelled(_) => (CU_ERR_CANCELLED, c"cancelled"),
        Error::Platform { .. } => (CU_ERR_PLATFORM, c"platform"),
        Error::Io(_) => (CU_ERR_IO, c"io"),
        // `Error` is non-exhaustive: anything newer than this build maps to "other".
        _ => (CU_ERR_OTHER, c"other"),
    }
}

fn code_for(status: cu_status_t) -> &'static CStr {
    match status {
        CU_OK => c"ok",
        CU_ERR_PERMISSION_DENIED => c"permission_denied",
        CU_ERR_NOT_FOUND => c"not_found",
        CU_ERR_TIMEOUT => c"timeout",
        CU_ERR_UNSUPPORTED => c"unsupported",
        CU_ERR_INVALID_ARGUMENT => c"invalid_argument",
        CU_ERR_STALE_ELEMENT => c"stale_element",
        CU_ERR_BLOCKED => c"blocked",
        CU_ERR_CANCELLED => c"cancelled",
        CU_ERR_PLATFORM => c"platform",
        CU_ERR_IO => c"io",
        CU_ERR_PANIC => c"panic",
        _ => c"other",
    }
}

/// Text with interior NULs removed, as a C string.
pub(crate) fn to_cstring(s: impl Into<Vec<u8>>) -> CString {
    let mut bytes = s.into();
    bytes.retain(|&b| b != 0);
    // Cannot fail: every NUL was just removed.
    CString::new(bytes).unwrap_or_default()
}

fn record(status: cu_status_t, code: &'static CStr, message: String) -> cu_status_t {
    // `try_with` so a call made while the thread is being torn down still returns its status.
    let _ = LAST.try_with(|last| {
        *last.borrow_mut() = LastError { status, code, message: Some(to_cstring(message)) };
    });
    status
}

/// Record `e` as this thread's last error and return its status.
pub(crate) fn fail(e: &Error) -> cu_status_t {
    let (status, code) = classify(e);
    record(status, code, e.to_string())
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    let text = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_string());
    format!("internal panic: {text}")
}

/// Run one entry point: converts `Err` into a status plus last-error, and stops panics from
/// unwinding into the caller's (non-Rust) frames.
///
/// The error is formatted and dropped inside the guard too: an error's `Display` or `Drop`
/// is foreign code (an `io::Error` can wrap any error type), and a panic there must become
/// `CU_ERR_PANIC` like any other, not an abort at the `extern "C"` boundary.
#[inline]
pub(crate) fn guard(f: impl FnOnce() -> cu_core::Result<()>) -> cu_status_t {
    let run = || match f() {
        Ok(()) => CU_OK,
        Err(e) => fail(&e),
    };
    match catch_unwind(AssertUnwindSafe(run)) {
        Ok(status) => status,
        Err(payload) => {
            let status = record(CU_ERR_PANIC, c"panic", panic_message(&*payload));
            drop_payload(payload);
            status
        }
    }
}

/// [`guard`] for the few entry points that return a plain value instead of a status.
#[inline]
pub(crate) fn guard_value<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|payload| {
        drop_payload(payload);
        fallback
    })
}

/// Drop a caught panic payload without letting a panicking `Drop` impl escape: if dropping
/// it panics, that second payload is leaked rather than unwound into the caller.
fn drop_payload(payload: Box<dyn Any + Send>) {
    if let Err(again) = catch_unwind(AssertUnwindSafe(|| drop(payload))) {
        std::mem::forget(again);
    }
}

/// Shorthand for the `InvalidArgument` errors argument checks produce.
pub(crate) fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidArgument(message.into())
}

/// Status of the most recent failed call on the calling thread, or `CU_OK` if none failed yet.
///
/// Successful calls do not reset it (like `errno`): read it only right after a call returned
/// non-zero. Thread-safe; each thread has its own last error.
#[no_mangle]
pub extern "C" fn cu_last_error_status() -> cu_status_t {
    LAST.try_with(|l| l.borrow().status).unwrap_or(CU_ERR_OTHER)
}

/// Stable machine-readable code of the calling thread's last error: `"permission_denied"`,
/// `"not_found"`, `"timeout"`, `"unsupported"`, `"invalid_argument"`, `"stale_element"`,
/// `"blocked"`, `"cancelled"`, `"platform"`, `"io"`, `"other"`, `"panic"`, or `"ok"`.
///
/// Ownership: the returned string is static. Never free it; it stays valid forever.
#[no_mangle]
pub extern "C" fn cu_last_error_code() -> *const c_char {
    LAST.try_with(|l| l.borrow().code).unwrap_or(c"other").as_ptr()
}

/// Human-readable message of the calling thread's last error (empty string if none).
///
/// Ownership: borrowed from thread-local storage. Do not free it. It is valid until the next
/// failing `cu_*` call or `cu_clear_error` on the same thread; copy it to keep it longer.
#[no_mangle]
pub extern "C" fn cu_last_error_message() -> *const c_char {
    LAST.try_with(|l| l.borrow().message.as_ref().map_or(c"".as_ptr(), |m| m.as_ptr()))
        .unwrap_or(c"".as_ptr())
}

/// Reset the calling thread's last error to `CU_OK` / `"ok"` / `""`. Thread-safe.
#[no_mangle]
pub extern "C" fn cu_clear_error() {
    let _ = LAST.try_with(|l| {
        *l.borrow_mut() = LastError { status: CU_OK, code: c"ok", message: None };
    });
}

/// The code string for any status value (`"ok"` for `CU_OK`, `"other"` for unknown values).
///
/// Ownership: static; never free it. Thread-safe.
#[no_mangle]
pub extern "C" fn cu_status_code(status: cu_status_t) -> *const c_char {
    code_for(status).as_ptr()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Permission;

    fn last() -> (cu_status_t, String, String) {
        // SAFETY: both pointers are valid NUL-terminated strings owned by this thread.
        unsafe {
            (
                cu_last_error_status(),
                CStr::from_ptr(cu_last_error_code()).to_str().unwrap().to_string(),
                CStr::from_ptr(cu_last_error_message()).to_str().unwrap().to_string(),
            )
        }
    }

    #[test]
    fn codes_match_core() {
        let errors = [
            Error::PermissionDenied(Permission::Accessibility),
            Error::NotFound("x".into()),
            Error::Timeout(std::time::Duration::from_secs(1), "x".into()),
            Error::Unsupported("x".into()),
            Error::InvalidArgument("x".into()),
            Error::StaleElement("x".into()),
            Error::Blocked("x".into()),
            Error::Cancelled("x".into()),
            Error::platform(5, "x"),
            Error::Io(std::io::Error::other("x")),
            Error::other("x"),
        ];
        let mut seen = std::collections::HashSet::new();
        for e in &errors {
            let (status, code) = classify(e);
            assert_eq!(code.to_str().unwrap(), e.code());
            assert_eq!(code_for(status), code);
            assert!(status != CU_OK && seen.insert(status), "status {status} reused");
        }
    }

    #[test]
    fn guard_records_errors_and_keeps_them_until_the_next_failure() {
        cu_clear_error();
        assert_eq!(last(), (CU_OK, "ok".into(), String::new()));
        assert_eq!(guard(|| Err(Error::NotFound("window 7".into()))), CU_ERR_NOT_FOUND);
        assert_eq!(last(), (CU_ERR_NOT_FOUND, "not_found".into(), "not found: window 7".into()));
        assert_eq!(guard(|| Ok(())), CU_OK);
        assert_eq!(last().0, CU_ERR_NOT_FOUND, "success must not clear the last error");
        cu_clear_error();
        assert_eq!(last().0, CU_OK);
    }

    #[test]
    fn panics_stop_at_the_boundary() {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let status = guard(|| panic!("boom {}", 7));
        let value = guard_value(-1, || -> i32 { panic!("again") });
        std::panic::set_hook(hook);
        assert_eq!(status, CU_ERR_PANIC);
        assert_eq!(value, -1);
        assert_eq!(last(), (CU_ERR_PANIC, "panic".into(), "internal panic: boom 7".into()));
    }

    /// An error whose `Display` panics, standing in for any foreign error type an
    /// `io::Error` can carry.
    #[derive(Debug)]
    struct PanicsOnDisplay;
    impl std::fmt::Display for PanicsOnDisplay {
        fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            panic!("display exploded")
        }
    }
    impl std::error::Error for PanicsOnDisplay {}

    /// A panic payload whose own `Drop` panics.
    struct PanicsOnDrop;
    impl Drop for PanicsOnDrop {
        fn drop(&mut self) {
            panic!("payload drop exploded")
        }
    }

    #[test]
    fn panics_while_reporting_an_error_stay_inside_the_guard() {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let status = guard(|| Err(Error::Io(std::io::Error::other(PanicsOnDisplay))));
        let payload = guard(|| std::panic::panic_any(PanicsOnDrop));
        let value = guard_value(-1, || -> i32 { std::panic::panic_any(PanicsOnDrop) });
        std::panic::set_hook(hook);
        assert_eq!(status, CU_ERR_PANIC);
        assert_eq!(payload, CU_ERR_PANIC);
        assert_eq!(value, -1);
        assert_eq!(last(), (CU_ERR_PANIC, "panic".into(), "internal panic: unknown panic".into()));
    }

    #[test]
    fn errors_are_per_thread() {
        guard(|| Err(Error::other("main thread")));
        let other = std::thread::spawn(|| last().0).join().unwrap();
        assert_eq!(other, CU_OK);
        assert_eq!(last().0, CU_ERR_OTHER);
    }

    #[test]
    fn messages_never_contain_interior_nuls() {
        guard(|| Err(Error::other("a\0b")));
        assert_eq!(last().2, "ab");
    }
}
