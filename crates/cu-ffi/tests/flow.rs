//! Tests for the waiting / stepping / annotation / event functions and the boundary rules
//! they share: cancellation from another thread, NULL and wrong-type handles, non-finite
//! numbers, contained panics and bounded memory.

use std::ffi::{c_char, CStr, CString};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use cu_ffi::*;
use serde_json::Value;

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn take(s: *mut c_char) -> Value {
    assert!(!s.is_null());
    // SAFETY: a string this library allocated.
    let text = unsafe { CStr::from_ptr(s) }.to_str().unwrap().to_string();
    unsafe { cu_string_free(s) };
    serde_json::from_str(&text).unwrap()
}

fn last_message() -> String {
    // SAFETY: valid NUL-terminated thread-local string.
    unsafe { CStr::from_ptr(cu_last_error_message()) }.to_str().unwrap().to_string()
}

fn mock() -> *mut cu_computer_t {
    let mut pc = null_mut();
    // SAFETY: valid out-pointer.
    assert_eq!(unsafe { cu_computer_create_mock(&mut pc) }, CU_OK);
    pc
}

fn events(pc: *const cu_computer_t) -> usize {
    let mut n = 0;
    // SAFETY: live handle, valid out-pointer.
    assert_eq!(unsafe { cu_mock_event_count(pc, &mut n) }, CU_OK);
    n
}

/// Raw pointers are not `Send`; the tests share handles exactly as a C program would.
#[derive(Clone, Copy)]
struct Shared<T>(*const T);
// SAFETY: the handles behind these pointers are documented as thread-safe.
unsafe impl<T> Send for Shared<T> {}

const QUICK: &CStr = c"{\"quiet_ms\":5,\"max_wait_ms\":500,\"reaction_window_ms\":0,\"poll_ms\":1}";

#[test]
fn cancel_from_another_thread_ends_blocking_calls() {
    let pc = mock();
    // SAFETY: live handles, NUL-terminated strings, valid out-pointers, each handle destroyed once.
    unsafe {
        for call in 0..3 {
            let mut cancel = null_mut();
            assert_eq!(cu_cancel_create(&mut cancel), CU_OK);
            let mut fired = true;
            assert_eq!(cu_cancel_is_fired(cancel, &mut fired), CU_OK);
            assert!(!fired);
            let remote = Shared(cancel.cast_const());
            let thread = std::thread::spawn(move || {
                let remote = remote;
                std::thread::sleep(Duration::from_millis(40));
                assert_eq!(cu_cancel_fire(remote.0, c"stop pressed".as_ptr()), CU_OK);
            });
            let start = Instant::now();
            let mut out = null_mut();
            let status = match call {
                0 => cu_wait_for(pc, c"{\"type\":\"delay\",\"ms\":60000}".as_ptr(), null(), cancel, &mut out),
                1 => cu_step(
                    pc,
                    null(),
                    c"{\"settle\":false,\"wait_for\":{\"type\":\"element\",\"selector\":\"slider\"},\"wait\":{\"timeout_ms\":60000}}".as_ptr(),
                    cancel,
                    &mut out,
                    null_mut(),
                    null_mut(),
                ),
                _ => cu_act_and_settle(
                    pc,
                    c"[{\"type\":\"type_text\",\"text\":\"a\"},{\"type\":\"wait\",\"ms\":60000},{\"type\":\"type_text\",\"text\":\"b\"}]".as_ptr(),
                    QUICK.as_ptr(),
                    cancel,
                    &mut out,
                    null_mut(),
                ),
            };
            thread.join().unwrap();
            assert_eq!(status, CU_ERR_CANCELLED, "call {call}: {}", last_message());
            assert!(last_message().contains("stop pressed"), "{}", last_message());
            assert!(out.is_null(), "no report on failure");
            assert!(start.elapsed() < Duration::from_secs(5), "cancel must be prompt");
            assert_eq!(cu_cancel_is_fired(cancel, &mut fired), CU_OK);
            assert!(fired);

            // A fired token is sticky: nothing is performed under it.
            let before = events(pc);
            assert_eq!(
                cu_act_and_settle(
                    pc,
                    c"[{\"type\":\"type_text\",\"text\":\"x\"}]".as_ptr(),
                    QUICK.as_ptr(),
                    cancel,
                    null_mut(),
                    null_mut()
                ),
                CU_ERR_CANCELLED
            );
            assert_eq!(cu_settle(pc, QUICK.as_ptr(), cancel, null_mut(), null_mut()), CU_ERR_CANCELLED);
            assert_eq!(events(pc), before);
            cu_cancel_destroy(cancel);
        }
        // The interrupted batch typed "a" and never reached "b".
        let mut log = null_mut();
        assert_eq!(cu_mock_events_json(pc, true, &mut log), CU_OK);
        let log = take(log);
        assert_eq!(log, serde_json::json!([{"event": "type_text", "data": "a"}]));
        cu_cancel_destroy(null_mut());
        cu_computer_destroy(pc);
    }
}

#[test]
fn optional_outputs_may_be_null_and_required_ones_are_checked() {
    let pc = mock();
    // SAFETY: as above; NULL is passed only where the test checks how it is handled.
    unsafe {
        assert_eq!(cu_settle(pc, null(), null(), null_mut(), null_mut()), CU_OK, "{}", last_message());
        assert_eq!(cu_settle(pc, c"  ".as_ptr(), null(), null_mut(), null_mut()), CU_OK);
        assert_eq!(
            cu_wait_for(pc, c"{\"type\":\"delay\",\"ms\":1}".as_ptr(), null(), null(), null_mut()),
            CU_OK
        );
        assert_eq!(
            cu_step(pc, null(), c"{\"settle\":false}".as_ptr(), null(), null_mut(), null_mut(), null_mut()),
            CU_OK
        );

        let mut report = std::ptr::dangling_mut::<c_char>();
        let mut frame = std::ptr::dangling_mut::<cu_frame_t>();
        assert_eq!(cu_settle(null(), null(), null(), &mut report, &mut frame), CU_ERR_INVALID_ARGUMENT);
        assert!(report.is_null() && frame.is_null(), "outputs are reset before anything can fail");
        assert_eq!(
            cu_settle(pc, c"{\"quiet\":1}".as_ptr(), null(), &mut report, &mut frame),
            CU_ERR_INVALID_ARGUMENT
        );
        assert!(last_message().contains("no option `quiet`"), "{}", last_message());
        assert_eq!(
            cu_settle(pc, c"not json".as_ptr(), null(), null_mut(), null_mut()),
            CU_ERR_INVALID_ARGUMENT
        );
        assert_eq!(cu_wait_for(pc, null(), null(), null(), null_mut()), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(
            cu_act_and_settle(pc, null(), null(), null(), null_mut(), null_mut()),
            CU_ERR_INVALID_ARGUMENT
        );
        assert_eq!(
            cu_step(pc, null(), null(), null(), null_mut(), null_mut(), null_mut()),
            CU_ERR_INVALID_ARGUMENT
        );
        assert_eq!(cu_cancel_create(null_mut()), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_cancel_fire(null(), null()), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_observer_create(null(), null_mut()), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_observer_reset(null()), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_frame_content_hash(null(), null_mut()), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_events_close(null()), CU_ERR_INVALID_ARGUMENT);
        cu_observer_destroy(null_mut());
        cu_events_destroy(null_mut());

        // A handle of the wrong type is an error, not a misread.
        let mut observer = null_mut();
        assert_eq!(cu_observer_create(c"{\"ocr\":\"off\"}".as_ptr(), &mut observer), CU_OK);
        assert_eq!(cu_settle(pc, null(), observer.cast(), null_mut(), null_mut()), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(
            cu_step(pc, pc.cast(), c"{}".as_ptr(), null(), null_mut(), null_mut(), null_mut()),
            CU_ERR_INVALID_ARGUMENT
        );
        assert_eq!(
            cu_observer_observe(pc.cast(), pc, null(), null_mut(), null_mut()),
            CU_ERR_INVALID_ARGUMENT
        );
        let mut turns = 9u64;
        assert_eq!(cu_observer_observe(observer, pc, null(), null_mut(), null_mut()), CU_OK);
        assert_eq!(cu_observer_turns(observer, &mut turns), CU_OK);
        assert_eq!(turns, 1);

        // Subscriptions need a daemon backend, and a well-formed request either way.
        let mut stream = std::ptr::dangling_mut::<cu_events_t>();
        assert_eq!(cu_subscribe(pc, c"[\"focus\"]".as_ptr(), &mut stream), CU_ERR_UNSUPPORTED);
        assert!(stream.is_null());
        assert_eq!(cu_subscribe(pc, c"[\"weather\"]".as_ptr(), &mut stream), CU_ERR_INVALID_ARGUMENT);

        assert_eq!(events(pc), 0, "none of the rejected calls sent input");
        cu_observer_destroy(observer);
        cu_computer_destroy(pc);
    }
}

#[test]
fn non_finite_numbers_never_reach_the_input_driver() {
    let pc = mock();
    let (nan, inf) = (f64::NAN, f64::INFINITY);
    // SAFETY: live handle, valid pointers.
    unsafe {
        assert_eq!(cu_mouse_move(pc, nan, 1.0), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_click(pc, 1.0, inf, CU_BUTTON_LEFT, 1, CU_MOD_NONE), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_mouse_down(pc, nan, nan, CU_BUTTON_LEFT, 1, CU_MOD_NONE), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_mouse_up(pc, -inf, 0.0, CU_BUTTON_LEFT, 1, CU_MOD_NONE), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_mouse_drag_to(pc, nan, 0.0, CU_BUTTON_LEFT), CU_ERR_INVALID_ARGUMENT);
        let path = [cu_point_t { x: 0.0, y: 0.0 }, cu_point_t { x: nan, y: 5.0 }];
        assert_eq!(cu_drag(pc, path.as_ptr(), 2, CU_BUTTON_LEFT, 0), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_drag(pc, path.as_ptr(), 0, CU_BUTTON_LEFT, 0), CU_ERR_INVALID_ARGUMENT, "empty path");
        assert_eq!(cu_scroll(pc, null(), nan, 0.0), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(cu_scroll(pc, &path[1], 0.0, 1.0), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(events(pc), 0, "nothing was sent, not even the first point of the drag");

        let mut options = std::mem::zeroed::<cu_capture_options_t>();
        cu_capture_options_init(&mut options);
        options.target = CU_CAPTURE_REGION;
        options.region = cu_rect_t { x: 0.0, y: 0.0, width: nan, height: 10.0 };
        let mut frame = null_mut();
        assert_eq!(cu_capture(pc, &options, &mut frame), CU_ERR_INVALID_ARGUMENT);
        let pixels = [0u8; 16];
        let bounds = cu_rect_t { x: inf, y: 0.0, width: 2.0, height: 2.0 };
        assert_eq!(
            cu_frame_create(pixels.as_ptr(), 16, 2, 2, 8, CU_PIXEL_FORMAT_BGRA8, bounds, &mut frame),
            CU_ERR_INVALID_ARGUMENT
        );
        assert!(frame.is_null());

        // An absurd token budget used to overflow inside the renderer.
        let (mut observation, mut text) = (null_mut(), null_mut());
        assert_eq!(cu_observe(pc, c"{\"ocr\":\"off\"}".as_ptr(), &mut observation), CU_OK);
        assert_eq!(cu_observation_text(observation, CU_OBSERVE_OUTLINE, usize::MAX, false, &mut text), CU_OK);
        cu_string_free(text);
        assert_eq!(
            cu_observation_render_json(
                observation,
                c"{\"token_budget\":18446744073709551615}".as_ptr(),
                &mut text
            ),
            CU_OK
        );
        cu_string_free(text);
        // Unknown option keys are errors now, not silently ignored.
        let mut other = null_mut();
        assert_eq!(cu_observe(pc, c"{\"ocrr\":\"off\"}".as_ptr(), &mut other), CU_ERR_INVALID_ARGUMENT);
        assert_eq!(
            cu_observation_render_json(observation, c"{\"formatt\":\"html\"}".as_ptr(), &mut text),
            CU_ERR_INVALID_ARGUMENT
        );
        cu_observation_destroy(observation);
        cu_computer_destroy(pc);
    }
}

#[test]
fn a_panic_is_reported_and_the_library_keeps_working() {
    // Test builds unwind; `scripts/verify-install.sh` checks the same on the installed library.
    assert_eq!(cu_panic_aborts(), 0);
    let pc = mock();
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let status = cu_selftest_panic();
    std::panic::set_hook(hook);
    assert_eq!(status, CU_ERR_PANIC);
    assert_eq!(last_message(), "internal panic: cu_selftest_panic");
    // SAFETY: static string; live handle.
    unsafe {
        assert_eq!(CStr::from_ptr(cu_last_error_code()).to_str().unwrap(), "panic");
        assert_eq!(cu_click(pc, 1.0, 2.0, CU_BUTTON_LEFT, 1, CU_MOD_NONE), CU_OK);
        assert_eq!(events(pc), 3);
        cu_computer_destroy(pc);
    }
}

fn resident_bytes() -> Option<u64> {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    String::from_utf8(out.stdout).ok()?.trim().parse::<u64>().ok().map(|kb| kb * 1024)
}

#[test]
fn ten_thousand_rounds_of_every_handle_type_stay_within_bounded_memory() {
    let pc = mock();
    let mut observer = null_mut();
    // SAFETY: live handles, valid pointers; every handle and string is released each round.
    unsafe {
        assert_eq!(cu_observer_create(c"{\"ocr\":\"off\"}".as_ptr(), &mut observer), CU_OK);
        let round = |i: usize| {
            let (mut frame, mut tree, mut observation, mut matches) =
                (null_mut(), null_mut(), null_mut(), null_mut());
            assert_eq!(cu_capture(pc, null(), &mut frame), CU_OK);
            let mut info = std::mem::MaybeUninit::<cu_frame_info_t>::uninit();
            assert_eq!(cu_frame_info(frame, info.as_mut_ptr()), CU_OK);
            assert_eq!(*info.assume_init().data.add(3), 255);
            assert_eq!(cu_tree_capture(pc, null(), &mut tree), CU_OK);
            assert_eq!(cu_tree_query(tree, c"button".as_ptr(), &mut matches), CU_OK);
            let (mut turn, mut json) = (null_mut(), null_mut());
            assert_eq!(cu_observer_observe(observer, pc, null(), &mut turn, &mut observation), CU_OK);
            assert_eq!(cu_tree_json(tree, &mut json), CU_OK);
            let mut cancel = null_mut();
            assert_eq!(cu_cancel_create(&mut cancel), CU_OK);
            let mut report = null_mut();
            assert_eq!(
                cu_step(
                    pc,
                    observer,
                    c"{\"settle\":false,\"observe\":true}".as_ptr(),
                    cancel,
                    &mut report,
                    null_mut(),
                    null_mut()
                ),
                CU_OK
            );
            if i.is_multiple_of(100) {
                // The pixel-heavy paths, sampled: each allocates a full 2560x1600 frame.
                let (mut marked, mut diff) = (null_mut(), null_mut());
                assert_eq!(cu_frame_annotate_observation(frame, observation, null(), &mut marked), CU_OK);
                assert_eq!(cu_frame_diff_json(frame, marked, null(), &mut diff), CU_OK);
                cu_string_free(diff);
                cu_frame_destroy(marked);
            }
            cu_string_free(report);
            cu_string_free(turn);
            cu_string_free(json);
            cu_cancel_destroy(cancel);
            cu_matches_destroy(matches);
            cu_observation_destroy(observation);
            cu_tree_destroy(tree);
            cu_frame_destroy(frame);
            assert_eq!(cu_mock_clear_events(pc), CU_OK);
        };
        for i in 0..500 {
            round(i);
        }
        let before = resident_bytes();
        for i in 0..10_000 {
            round(i);
        }
        let after = resident_bytes();
        if let (Some(before), Some(after)) = (before, after) {
            let grown = after.saturating_sub(before);
            assert!(
                grown < 48 * 1024 * 1024,
                "resident memory grew by {} MiB over 10,000 rounds",
                grown >> 20
            );
        }
        let mut turns = 0;
        assert_eq!(cu_observer_turns(observer, &mut turns), CU_OK);
        assert_eq!(turns, 2 * 10_500);
        cu_observer_destroy(observer);
        cu_computer_destroy(pc);
    }
}

#[cfg(any(unix, windows))]
mod daemon {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_daemon::{Server, ServerConfig};

    #[test]
    fn daemon_events_arrive_time_out_cancel_and_close() {
        let socket = std::env::temp_dir().join(format!("cu-ffi-events-{}.sock", std::process::id()));
        let server = Server::bind(MockComputer::new().backend(), ServerConfig::at(&socket)).unwrap().spawn();
        let path = c(socket.to_str().unwrap());
        // SAFETY: live handles, NUL-terminated strings, valid out-pointers.
        unsafe {
            let mut pc = null_mut();
            assert_eq!(cu_computer_create_daemon(path.as_ptr(), &mut pc), CU_OK, "{}", last_message());
            let mut stream = null_mut();
            let request = c"{\"topics\":[\"focus\"],\"interval_ms\":5}";
            assert_eq!(cu_subscribe(pc, request.as_ptr(), &mut stream), CU_OK, "{}", last_message());

            // `focus` reports the frontmost app once on subscribe.
            let (mut event, mut frame) = (null_mut(), null_mut());
            assert_eq!(cu_events_next(stream, 5000, null(), &mut event, &mut frame), CU_OK);
            let first = take(event);
            assert_eq!(first["event"], "focus_changed");
            assert_eq!(first["data"]["app"]["name"], "MockApp");
            assert_eq!(first["seq"], 1);
            assert!(frame.is_null());

            // Timeout: success with no event; the stream stays open.
            assert_eq!(cu_events_next(stream, 30, null(), &mut event, null_mut()), CU_OK);
            assert!(event.is_null());
            let mut closed = true;
            assert_eq!(cu_events_is_closed(stream, &mut closed), CU_OK);
            assert!(!closed);
            assert_eq!(cu_events_next(stream, 30, null(), null_mut(), null_mut()), CU_ERR_INVALID_ARGUMENT);

            // Cancel a reader that would otherwise block forever.
            let mut cancel = null_mut();
            assert_eq!(cu_cancel_create(&mut cancel), CU_OK);
            let (remote_cancel, remote_stream) = (Shared(cancel.cast_const()), Shared(stream.cast_const()));
            let canceller = std::thread::spawn(move || {
                let remote = remote_cancel;
                std::thread::sleep(Duration::from_millis(30));
                assert_eq!(cu_cancel_fire(remote.0, null()), CU_OK);
            });
            assert_eq!(cu_events_next(stream, -1, cancel, &mut event, null_mut()), CU_ERR_CANCELLED);
            canceller.join().unwrap();
            cu_cancel_destroy(cancel);

            // Close from another thread unblocks a reader with "no event".
            let closer = std::thread::spawn(move || {
                let remote = remote_stream;
                std::thread::sleep(Duration::from_millis(30));
                assert_eq!(cu_events_close(remote.0), CU_OK);
            });
            let start = Instant::now();
            assert_eq!(cu_events_next(stream, -1, null(), &mut event, null_mut()), CU_OK);
            assert!(event.is_null() && start.elapsed() < Duration::from_secs(5));
            closer.join().unwrap();
            assert_eq!(cu_events_is_closed(stream, &mut closed), CU_OK);
            assert!(closed);
            assert_eq!(cu_events_close(stream), CU_OK, "closing twice is fine");
            assert_eq!(cu_events_next(stream, 10, null(), &mut event, null_mut()), CU_OK);
            assert!(event.is_null());

            cu_events_destroy(stream);
            cu_computer_destroy(pc);
        }
        server.stop().unwrap();
        let _ = std::fs::remove_file(&socket);
    }
}
