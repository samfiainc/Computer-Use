//! FFI call overhead, measured through the same `extern "C"` symbols a C caller links against.
//!
//! * `noop` — `cu_abi_version()`: the floor, one call across the boundary.
//! * `error_path` — a NULL handle: argument check, error formatting, thread-local store.
//! * `cursor_position` — handle check + one backend call + a struct out-parameter.
//! * `click_mock` — `cu_click` on the mock (3 recorded events), next to the same click made
//!   directly on the Rust trait object, so the difference is the cost of the C layer.
//! * `perform_json_click` — the JSON path: parse an action, then the same click.

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, Criterion};
use cu_core::mock::MockComputer;
use cu_core::{InputDriver, Modifiers, MouseButton, Point};
use cu_ffi::*;

/// The mock records every event; drain periodically so the log does not grow without bound.
const DRAIN_EVERY: u32 = 4096;

fn bench(c: &mut Criterion) {
    let mut computer = std::ptr::null_mut();
    // SAFETY: `computer` is valid storage for the new handle.
    assert_eq!(unsafe { cu_computer_create_mock(&mut computer) }, CU_OK);

    c.bench_function("noop", |b| b.iter(|| black_box(cu_abi_version())));

    c.bench_function("error_path", |b| {
        // SAFETY: a NULL handle is a documented, checked error.
        b.iter(|| unsafe { cu_mouse_move(black_box(std::ptr::null()), 1.0, 2.0) })
    });

    c.bench_function("cursor_position", |b| {
        let mut p = cu_point_t::default();
        // SAFETY: live handle, valid out-parameter.
        b.iter(|| unsafe { cu_cursor_position(black_box(computer), &mut p) })
    });

    c.bench_function("click_mock", |b| {
        let mut n = 0u32;
        let mut events = std::ptr::null_mut();
        b.iter(|| {
            // SAFETY: live handle; `events` is valid storage and each string is freed once.
            unsafe {
                let status = cu_click(black_box(computer), 10.0, 20.0, CU_BUTTON_LEFT, 1, CU_MOD_NONE);
                n += 1;
                if n % DRAIN_EVERY == 0 {
                    cu_mock_take_events_json(computer, &mut events);
                    cu_string_free(events);
                }
                status
            }
        })
    });

    c.bench_function("click_mock_direct_rust", |b| {
        let mock = MockComputer::new();
        let input = mock.backend().input;
        let mut n = 0u32;
        b.iter(|| {
            let result =
                input.click(black_box(Point::new(10.0, 20.0)), MouseButton::Left, 1, Modifiers::NONE);
            n += 1;
            if n % DRAIN_EVERY == 0 {
                mock.take_events();
            }
            result
        })
    });

    c.bench_function("perform_json_click", |b| {
        let action = c"{\"type\":\"click\",\"at\":{\"x\":10,\"y\":20}}";
        let mut n = 0u32;
        let mut events = std::ptr::null_mut();
        b.iter(|| {
            // SAFETY: live handle, NUL-terminated string; each events string is freed once.
            unsafe {
                let status = cu_perform(black_box(computer), action.as_ptr());
                n += 1;
                if n % DRAIN_EVERY == 0 {
                    cu_mock_take_events_json(computer, &mut events);
                    cu_string_free(events);
                }
                status
            }
        })
    });

    // SAFETY: the handle is live and no longer used.
    unsafe { cu_computer_destroy(computer) };
}

criterion_group!(benches, bench);
criterion_main!(benches);
