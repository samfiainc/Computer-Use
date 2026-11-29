//! Test-only hooks.
//!
//! These exist so the JavaScript test suite can provoke failures that no public call produces:
//! Rust panics on either thread, panics while a lock is held, a runtime that refuses external
//! buffers. They are exported with a leading underscore, kept out of the typings, and are not
//! part of the API: do not call them from applications.

use napi::bindgen_prelude::AsyncTask;
use napi_derive::napi;

use crate::frame;
use crate::task::Job;

struct Opaque;

fn explode(mode: u32) -> ! {
    match mode {
        // While holding the shared-buffer table's lock, which must not stay poisoned.
        1 => frame::with_views_locked(|| panic!("test panic with the view table locked")),
        // A payload that is neither `&str` nor `String`.
        2 => std::panic::panic_any(Opaque),
        _ => panic!("test panic"),
    }
}

/// Panic on the calling (JavaScript) thread. `mode`: 0 plain, 1 with the view table locked,
/// 2 with a non-string payload.
#[napi(catch_unwind, js_name = "_testPanic", skip_typescript)]
pub fn test_panic(mode: Option<u32>) -> napi::Result<()> {
    explode(mode.unwrap_or(0))
}

/// Panic inside an async task, on a libuv pool thread. Same modes as `_testPanic`.
#[napi(catch_unwind, js_name = "_testPanicTask", skip_typescript)]
pub fn test_panic_task(mode: Option<u32>) -> AsyncTask<Job<()>> {
    let mode = mode.unwrap_or(0);
    Job::spawn(move || explode(mode))
}

/// How many external pixel Buffers the shared-buffer table currently tracks, process-wide.
#[napi(catch_unwind, js_name = "_testViewCount", skip_typescript)]
pub fn test_view_count() -> u32 {
    frame::view_count() as u32
}

/// Behave as if the runtime refused external buffers (`napi_no_external_buffers_allowed`, as
/// Electron with the V8 memory cage does): every pixel Buffer becomes a copy.
#[napi(catch_unwind, js_name = "_testForceCopy", skip_typescript)]
pub fn test_force_copy(on: bool) {
    frame::FORCE_COPY.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Make the finalizer of the next external pixel Buffer panic after it has released the frame.
/// Returns the previous setting; a finalizer that panicked has reset it to `false`.
#[napi(catch_unwind, js_name = "_testPanicInFinalizer", skip_typescript)]
pub fn test_panic_in_finalizer(on: bool) -> bool {
    frame::PANIC_IN_FINALIZER.swap(on, std::sync::atomic::Ordering::Relaxed)
}

/// `release` or `debug`: lets the packaging check insist it is testing an optimized build.
#[napi(catch_unwind, js_name = "_testBuildProfile", skip_typescript)]
pub fn test_build_profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}
