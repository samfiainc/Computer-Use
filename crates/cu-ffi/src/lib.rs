//! A stable C ABI for the computer-use toolkit, so any language with a C FFI (Swift,
//! Objective-C, C/C++, Go, Zig, C#, Ruby, Java/JNA, Dart) can embed it in-process.
//!
//! The C header is `include/computer_use.h` (generated with cbindgen from this source and
//! checked in; `tests/header.rs` fails when it drifts). `README.md` shows how to link it.
//!
//! # Conventions
//!
//! * **Status codes.** Every fallible function returns a [`cu_status_t`]: `CU_OK` (0) or a
//!   `CU_ERR_*` value. Results come back through out-parameters. After a failure,
//!   [`cu_last_error_code`] and [`cu_last_error_message`] describe it for the calling thread.
//! * **Handles.** `cu_computer_t`, `cu_frame_t`, `cu_tree_t`, `cu_matches_t`,
//!   `cu_observation_t`, `cu_text_regions_t`, `cu_cancel_t`, `cu_observer_t` and
//!   `cu_events_t` are opaque. Each has `create`-style functions
//!   and one `*_destroy`. Destroy functions accept NULL. A handle of the wrong type is
//!   reported as `CU_ERR_INVALID_ARGUMENT`. Using a handle after destroying it, or destroying
//!   it twice, is undefined behaviour.
//! * **Strings** are NUL-terminated UTF-8. Strings passed in are borrowed for the call.
//!   Strings returned through `char **` are owned by the caller and released with
//!   [`cu_string_free`]; `const char *` return values and struct fields are borrowed and
//!   documented as such.
//! * **Thread-safety.** Every handle may be used from any thread, and from several threads
//!   at once; only destruction must be exclusive. The last error is per thread.
//! * **Panics** never unwind into the caller: they are caught and reported as
//!   `CU_ERR_PANIC`, and the handle that was in use stays valid. That needs a library built
//!   with unwinding, which is what `scripts/install.sh` produces. The workspace's own release
//!   profile is `panic = "abort"`: a plain `cargo build --release -p cu-ffi` gives a library
//!   in which a panic ends the host process. `cu_panic_aborts()` says which one is loaded.
//! * **Blocking calls** (`cu_settle`, `cu_act_and_settle`, `cu_wait_for`, `cu_step`,
//!   `cu_events_next`) take an optional `cu_cancel_t`; firing it from another thread makes
//!   them return `CU_ERR_CANCELLED` promptly.
//! * **Numbers.** Coordinates and sizes must be finite; NaN and infinities are
//!   `CU_ERR_INVALID_ARGUMENT` before any input is sent.
//! * **Coordinates** are global logical points, origin top-left of the main display, y down.
//!   Pixels only appear inside frames.
//!
//! # Safety
//!
//! Every `extern "C"` function here is `unsafe` to call from Rust and shares one contract:
//! pointer arguments must be NULL or valid for the documented use — handles must be live
//! handles created by this library, strings must be NUL-terminated, out-parameters must be
//! writable, and array pointers must cover the stated number of elements. NULL where a value
//! is required is detected and reported; other invalid pointers cannot be.

#![allow(non_camel_case_types)]
// One safety contract for every entry point, stated in the crate docs above.
#![allow(clippy::missing_safety_doc)]

mod apps;
mod ax;
mod computer;
mod error;
mod flow;
mod input;
mod memory;
mod observe;
mod ocr;
mod screen;
mod types;

pub use apps::*;
pub use ax::*;
pub use computer::*;
pub use error::*;
pub use flow::*;
pub use input::*;
pub use memory::{cu_buffer_free, cu_buffer_t, cu_string_free};
pub use observe::*;
pub use ocr::*;
pub use screen::*;
pub use types::*;
