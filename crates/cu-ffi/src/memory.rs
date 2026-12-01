//! Strings and byte buffers that cross the boundary, and the helpers that check pointers.

use std::ffi::{c_char, CStr, CString};

use cu_core::Result;
use serde::Serialize;

use crate::error::{guard_value, invalid, to_cstring};

/// A byte buffer allocated by the library (encoded images).
///
/// Ownership: filled in by functions such as `cu_frame_encode_png`; release it with
/// `cu_buffer_free`, which also resets the struct so a second free is harmless. A zeroed
/// struct (`{0}`) is a valid empty buffer. Do not modify the fields or free `data` yourself.
#[repr(C)]
#[derive(Debug)]
pub struct cu_buffer_t {
    /// First byte, or NULL when empty.
    pub data: *mut u8,
    /// Number of valid bytes at `data`.
    pub len: usize,
    /// Allocation size; internal, needed to free the buffer.
    pub capacity: usize,
}

/// The heap allocation behind every handle: a magic number first, so passing the wrong kind
/// of handle (easy to do from loosely typed FFIs) is reported as `CU_ERR_INVALID_ARGUMENT`
/// instead of being misread as another type.
#[repr(C)]
struct Tagged<T> {
    magic: u32,
    value: T,
}

/// An opaque handle type. The public `cu_*_t` structs are never instantiated: a handle is a
/// pointer to a `Tagged<Inner>` allocation, cast to the opaque type for the caller.
pub(crate) trait Handle {
    type Inner;
    const MAGIC: u32;
    const NAME: &'static str;
}

macro_rules! impl_handle {
    ($ty:ident, $inner:ty, $magic:expr) => {
        impl $crate::memory::Handle for $ty {
            type Inner = $inner;
            const MAGIC: u32 = $magic;
            const NAME: &'static str = stringify!($ty);
        }
        // The C API lets any thread use a handle, several at once, and destroy it from any
        // thread: the value behind it must be `Send + Sync`. Raw pointers hide that from the
        // compiler, so it is checked here.
        const _: fn() = || {
            fn assert_send_sync<T: Send + Sync + ?Sized>() {}
            assert_send_sync::<$inner>();
        };
    };
}
pub(crate) use impl_handle;

/// Borrow the value behind a handle the caller passed in.
///
/// # Safety
/// `ptr` must be NULL or a live handle of some `cu_*_t` type returned by this library.
pub(crate) unsafe fn borrow<'a, T: Handle>(ptr: *const T) -> Result<&'a T::Inner> {
    if ptr.is_null() {
        return Err(invalid(format!("{} handle is NULL", T::NAME)));
    }
    // Every handle is a `repr(C)` `Tagged<_>` allocation (see `into_handle`), so the magic sits
    // at offset 0 whatever the handle's real type is.
    // SAFETY: per the contract the pointer is a live handle, hence at least a readable `u32`.
    if unsafe { ptr.cast::<u32>().read() } != T::MAGIC {
        return Err(invalid(format!("handle is not a live {}", T::NAME)));
    }
    // SAFETY: the magic matched, so this is a live `Tagged<T::Inner>`.
    Ok(unsafe { &(*ptr.cast::<Tagged<T::Inner>>()).value })
}

/// Move a value to the heap and hand ownership to the caller.
pub(crate) fn into_handle<T: Handle>(value: T::Inner) -> *mut T {
    Box::into_raw(Box::new(Tagged { magic: T::MAGIC, value })).cast()
}

/// Write a new handle through a checked out-parameter.
///
/// # Safety
/// `out` must be valid for writing one pointer.
pub(crate) unsafe fn handle_out<T: Handle>(out: *mut *mut T, value: T::Inner) -> Result<()> {
    check_out(out, "out")?;
    // SAFETY: non-null and writable per the contract.
    unsafe { out.write(into_handle::<T>(value)) };
    Ok(())
}

/// Destroy a handle. NULL is ignored, as is a pointer whose magic does not match.
///
/// # Safety
/// `ptr` must be NULL or a live handle returned by this library that no thread is using.
pub(crate) unsafe fn destroy<T: Handle>(ptr: *mut T) {
    guard_value((), || {
        // SAFETY: forwarded contract.
        if unsafe { borrow(ptr.cast_const()) }.is_err() {
            return;
        }
        // SAFETY: the magic matched, so the pointer came from `into_handle::<T>` and, per the
        // contract, nobody else is using it.
        let mut tagged = unsafe { Box::from_raw(ptr.cast::<Tagged<T::Inner>>()) };
        // Best effort only: makes an immediate use-after-destroy more likely to be caught.
        tagged.magic = 0;
        drop(tagged);
    });
}

/// Check an out-parameter before any work happens, so a NULL never costs a side effect.
pub(crate) fn check_out<T>(out: *mut T, name: &str) -> Result<()> {
    if out.is_null() {
        return Err(invalid(format!("out-parameter `{name}` is NULL")));
    }
    Ok(())
}

/// Check a handle out-parameter and pre-set it to NULL so it is never left uninitialised.
///
/// # Safety
/// `out` must be NULL or valid for writing one pointer.
pub(crate) unsafe fn init_out<T>(out: *mut *mut T, name: &str) -> Result<()> {
    check_out(out, name)?;
    // SAFETY: non-null and, per the contract, writable.
    unsafe { out.write(std::ptr::null_mut()) };
    Ok(())
}

/// Borrow a required UTF-8 string argument.
///
/// # Safety
/// `ptr` must be NULL or a NUL-terminated string that outlives the returned borrow.
pub(crate) unsafe fn str_arg<'a>(ptr: *const c_char, name: &str) -> Result<&'a str> {
    if ptr.is_null() {
        return Err(invalid(format!("string argument `{name}` is NULL")));
    }
    // SAFETY: non-null and NUL-terminated per the contract.
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map_err(|e| invalid(format!("string argument `{name}` is not valid UTF-8: {e}")))
}

/// Borrow an optional UTF-8 string argument; NULL is `None`.
///
/// # Safety
/// As for [`str_arg`].
pub(crate) unsafe fn opt_str_arg<'a>(ptr: *const c_char, name: &str) -> Result<Option<&'a str>> {
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: forwarded contract.
    unsafe { str_arg(ptr, name) }.map(Some)
}

/// Borrow `len` elements at `ptr`; a NULL pointer is accepted only for `len == 0`.
///
/// # Safety
/// `ptr` must be valid for reading `len` elements that outlive the returned borrow.
pub(crate) unsafe fn slice_arg<'a, T>(ptr: *const T, len: usize, name: &str) -> Result<&'a [T]> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(invalid(format!("array argument `{name}` is NULL but its length is {len}")));
    }
    // SAFETY: non-null, and valid for `len` elements per the contract.
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// Hand a string to the caller (freed with `cu_string_free`).
///
/// # Safety
/// `out` must be NULL or valid for writing one pointer.
pub(crate) unsafe fn string_out(out: *mut *mut c_char, s: impl Into<Vec<u8>>) -> Result<()> {
    check_out(out, "out")?;
    // SAFETY: non-null and writable per the contract.
    unsafe { out.write(to_cstring(s).into_raw()) };
    Ok(())
}

/// Serialize `value` as compact JSON and hand it to the caller.
///
/// # Safety
/// As for [`string_out`].
pub(crate) unsafe fn json_out<T: Serialize + ?Sized>(out: *mut *mut c_char, value: &T) -> Result<()> {
    let json = serde_json::to_vec(value).map_err(|e| cu_core::Error::other(format!("JSON encoding: {e}")))?;
    // SAFETY: forwarded contract.
    unsafe { string_out(out, json) }
}

/// Parse a JSON argument into `T`.
pub(crate) fn parse_json<T: serde::de::DeserializeOwned>(json: &str, name: &str) -> Result<T> {
    serde_json::from_str(json).map_err(|e| invalid(format!("`{name}` is not valid JSON for this call: {e}")))
}

/// Parse optional JSON options on top of `T`'s defaults: the caller sends only the fields it
/// wants to change, at any nesting depth. Unknown keys are rejected (shared with the other
/// bindings through `cu-bridge`), so a misspelt option is an error instead of a silent no-op.
pub(crate) fn merge_options<T>(defaults: T, json: Option<&str>, name: &str) -> Result<T>
where
    T: Serialize + serde::de::DeserializeOwned,
{
    let Some(json) = json.filter(|j| !j.trim().is_empty()) else { return Ok(defaults) };
    let patch: serde_json::Value = parse_json(json, name)?;
    cu_bridge::merge_options(defaults, &patch, name)
}

/// Move bytes into a caller-owned buffer without copying them.
///
/// # Safety
/// `out` must be NULL or valid for writing one `cu_buffer_t`.
pub(crate) unsafe fn buffer_out(out: *mut cu_buffer_t, bytes: Vec<u8>) -> Result<()> {
    check_out(out, "out")?;
    let mut bytes = std::mem::ManuallyDrop::new(bytes);
    let buffer = cu_buffer_t { data: bytes.as_mut_ptr(), len: bytes.len(), capacity: bytes.capacity() };
    // SAFETY: non-null and writable per the contract.
    unsafe { out.write(buffer) };
    Ok(())
}

/// Free a string returned through a `char **out` parameter. NULL is ignored.
///
/// Ownership: consumes `s`; it must not be used or freed again. Only pass strings this library
/// allocated: never the borrowed strings from `cu_last_error_*`, `cu_version` or `cu_match_t`.
/// Thread-safe: may be called from any thread.
#[no_mangle]
pub unsafe extern "C" fn cu_string_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: per the contract `s` came from `CString::into_raw` in this library.
        guard_value((), || drop(unsafe { CString::from_raw(s) }));
    }
}

/// Free a buffer's bytes and reset it to empty. NULL and already-freed buffers are ignored, so
/// calling this twice on the same struct is safe.
///
/// Thread-safe for distinct buffers; do not free one buffer from two threads at once.
#[no_mangle]
pub unsafe extern "C" fn cu_buffer_free(buffer: *mut cu_buffer_t) {
    guard_value((), || {
        // SAFETY: the caller passes NULL or a buffer struct this library filled in.
        let Some(buffer) = (unsafe { buffer.as_mut() }) else { return };
        let taken =
            std::mem::replace(buffer, cu_buffer_t { data: std::ptr::null_mut(), len: 0, capacity: 0 });
        if !taken.data.is_null() {
            // SAFETY: data/len/capacity are exactly the parts of the Vec moved out in `buffer_out`.
            drop(unsafe { Vec::from_raw_parts(taken.data, taken.len, taken.capacity) });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::TreeOptions;

    #[test]
    fn buffers_round_trip_and_double_free_is_harmless() {
        let mut buffer = cu_buffer_t { data: std::ptr::null_mut(), len: 0, capacity: 0 };
        // SAFETY: `buffer` is a valid, writable struct for every call below.
        unsafe {
            buffer_out(&mut buffer, vec![1, 2, 3]).unwrap();
            assert_eq!(std::slice::from_raw_parts(buffer.data, buffer.len), [1, 2, 3]);
            cu_buffer_free(&mut buffer);
            assert!(buffer.data.is_null() && buffer.len == 0 && buffer.capacity == 0);
            cu_buffer_free(&mut buffer);
            cu_buffer_free(std::ptr::null_mut());
            cu_string_free(std::ptr::null_mut());
            assert!(buffer_out(std::ptr::null_mut(), vec![1]).is_err());
        }
    }

    #[test]
    fn handle_magics_are_distinct() {
        // `destroy` frees through the type its magic names, so two handle types sharing a
        // magic would turn a wrong-type handle into a free with the wrong layout.
        use crate::*;
        let magics = [
            cu_computer_t::MAGIC,
            cu_frame_t::MAGIC,
            cu_tree_t::MAGIC,
            cu_matches_t::MAGIC,
            cu_observation_t::MAGIC,
            cu_text_regions_t::MAGIC,
            cu_cancel_t::MAGIC,
            cu_observer_t::MAGIC,
            cu_events_t::MAGIC,
        ];
        let unique: std::collections::HashSet<u32> = magics.iter().copied().collect();
        assert_eq!(unique.len(), magics.len(), "handle magics collide: {magics:x?}");
        assert!(!unique.contains(&0), "0 marks a destroyed handle");
    }

    #[test]
    fn string_arguments_are_validated() {
        // SAFETY: the pointers are NULL or NUL-terminated literals.
        unsafe {
            assert!(str_arg(std::ptr::null(), "x").unwrap_err().to_string().contains("`x` is NULL"));
            assert!(str_arg(c"\xff".as_ptr(), "x").unwrap_err().to_string().contains("UTF-8"));
            assert_eq!(str_arg(c"ok".as_ptr(), "x").unwrap(), "ok");
            assert_eq!(opt_str_arg(std::ptr::null(), "x").unwrap(), None);
            assert!(slice_arg::<u8>(std::ptr::null(), 2, "x").is_err());
            assert!(slice_arg::<u8>(std::ptr::null(), 0, "x").unwrap().is_empty());
        }
    }

    #[test]
    fn options_merge_onto_defaults() {
        let merged: TreeOptions =
            merge_options(TreeOptions::default(), Some(r#"{"max_depth": 3}"#), "options").unwrap();
        assert_eq!(merged, TreeOptions { max_depth: Some(3), ..TreeOptions::default() });
        assert_eq!(merge_options(TreeOptions::default(), None, "o").unwrap(), TreeOptions::default());
        assert!(merge_options(TreeOptions::default(), Some("[1]"), "o").is_err());
        assert!(merge_options(TreeOptions::default(), Some(r#"{"max_depth":"x"}"#), "o").is_err());
        assert!(merge_options(TreeOptions::default(), Some(r#"{"max_dept":3}"#), "o").is_err());
    }
}
