//! Waiting and stepping: cancellation tokens, settle, act-and-settle, wait-for conditions,
//! the stateful observer, the one-call step, set-of-marks annotation, frame diffs and daemon
//! event streams.
//!
//! Options and reports are JSON, with exactly the vocabulary the Python and Node bindings
//! use (all three wrap the `cu-bridge` crate), so `conformance/vectors.json` holds for every
//! language. An options string may always be NULL for the defaults; unknown keys are
//! `CU_ERR_INVALID_ARGUMENT`.

use std::ffi::c_char;

use cu_bridge::{Cancel, Observer};
use cu_core::{Action, Frame, Result};
use cu_observe::Observation;
use serde_json::Value;

use crate::computer::{computer, cu_computer_t};
use crate::error::{cu_status_t, guard};
use crate::memory::{
    borrow, check_out, destroy, handle_out, impl_handle, init_out, into_handle, json_out, opt_str_arg,
    parse_json, str_arg,
};
use crate::observe::cu_observation_t;
use crate::screen::cu_frame_t;

/// Version of the JSON vocabulary of the functions in this section (`cu_bridge::BRIDGE_VERSION`),
/// and of the conformance vectors that pin it.
///
/// Thread-safe; never fails.
#[no_mangle]
pub extern "C" fn cu_bridge_version() -> u32 {
    cu_bridge::BRIDGE_VERSION
}

/// A cancellation token. Create one with `cu_cancel_create`, pass it to any blocking call
/// that takes a `cancel` argument, and call `cu_cancel_fire` from another thread (a signal
/// handler's helper thread, a UI "stop" button) to make that call return `CU_ERR_CANCELLED`
/// promptly. Released with `cu_cancel_destroy`.
///
/// Thread-safety: `cu_cancel_fire` and `cu_cancel_is_fired` may be called from any thread
/// while other threads are blocked in calls using the token. Firing is sticky: a fired token
/// cancels every later call it is passed to, so use a new token per operation.
/// `cu_cancel_destroy` must not run while a call using the token is in progress.
pub struct cu_cancel_t {
    _opaque: [u8; 0],
}
impl_handle!(cu_cancel_t, Cancel, 0x4355_434e);

/// An optional JSON argument: NULL or blank is `null`.
///
/// # Safety
/// `ptr` must be NULL or a NUL-terminated string.
unsafe fn json_arg(ptr: *const c_char, name: &str) -> Result<Value> {
    // SAFETY: forwarded contract.
    match unsafe { opt_str_arg(ptr, name) }?.filter(|s| !s.trim().is_empty()) {
        Some(text) => parse_json(text, name),
        None => Ok(Value::Null),
    }
}

/// An optional cancel token: NULL is "not cancellable".
///
/// # Safety
/// `ptr` must be NULL or a live `cu_cancel_t`.
unsafe fn cancel_arg<'a>(ptr: *const cu_cancel_t) -> Result<Option<&'a Cancel>> {
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: forwarded contract.
    unsafe { borrow(ptr) }.map(Some)
}

/// Pre-set an optional handle out-parameter to NULL.
///
/// # Safety
/// `out` must be NULL or valid for writing one pointer.
unsafe fn init_opt<T>(out: *mut *mut T) {
    if !out.is_null() {
        // SAFETY: non-null and writable per the contract.
        unsafe { out.write(std::ptr::null_mut()) };
    }
}

/// Hand a value to an optional handle out-parameter; dropped when the caller passed NULL.
///
/// # Safety
/// `out` must be NULL or valid for writing one pointer.
unsafe fn opt_handle_out<T: crate::memory::Handle>(out: *mut *mut T, value: Option<T::Inner>) {
    if let (false, Some(value)) = (out.is_null(), value) {
        // SAFETY: non-null and writable per the contract.
        unsafe { out.write(into_handle::<T>(value)) };
    }
}

/// Create a cancellation token.
///
/// Ownership: `*out` receives a new handle for `cu_cancel_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_cancel_create(out: *mut *mut cu_cancel_t) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer.
        unsafe { init_out(out, "out") }?;
        unsafe { handle_out(out, Cancel::new()) }
    })
}

/// Fire a token: every call blocked under it returns `CU_ERR_CANCELLED` promptly, and every
/// later call it is passed to fails the same way without doing anything. `reason` (may be
/// NULL) ends up in the error message; the first reason given wins.
///
/// Ownership: `reason` is borrowed for the call. Thread-safe, including against calls that
/// are using the token.
#[no_mangle]
pub unsafe extern "C" fn cu_cancel_fire(cancel: *const cu_cancel_t, reason: *const c_char) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle, and NULL or a NUL-terminated string.
        let cancel = unsafe { borrow(cancel) }?;
        cancel.cancel(unsafe { opt_str_arg(reason, "reason") }?.unwrap_or(""));
        Ok(())
    })
}

/// Whether a token has been fired, written to `*out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_cancel_is_fired(cancel: *const cu_cancel_t, out: *mut bool) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let fired = unsafe { borrow(cancel) }?.is_cancelled();
        unsafe { out.write(fired) };
        Ok(())
    })
}

/// Destroy a cancellation token. NULL is ignored.
///
/// Ownership: consumes the handle. Must not run while a call that was passed the token is
/// still in progress (fire it, wait for the call to return, then destroy).
#[no_mangle]
pub unsafe extern "C" fn cu_cancel_destroy(cancel: *mut cu_cancel_t) {
    // SAFETY: the caller passes NULL or a live handle nobody else is using.
    unsafe { destroy(cancel) }
}

/// Wait until the screen has been quiet for a short period.
///
/// `options_json` (NULL = defaults): `{"quiet_ms":100,"min_wait_ms":0,"max_wait_ms":3000,
/// "reaction_window_ms":0,"region":{"x":0,"y":0,"width":100,"height":100},"poll_ms":10,
/// "capture":{"max_dimension":640},"masks":[...],"ignore_area":0,"noise":true}`.
///
/// `report_json` (optional, may be NULL) receives `{"outcome":"stable"|"timeout",
/// "elapsed_ms":..,"changed":..,"net_changed":..,"changed_bounds":..,"changed_rects":[..],
/// "changed_fraction":..,"samples":..}`. Running out of `max_wait_ms` is not an error: the
/// outcome says so. `frame` (optional, may be NULL) receives the last frame captured — after
/// a stable outcome that is the settled screen, so there is no need to capture again.
///
/// Returns `CU_ERR_CANCELLED` when `cancel` (may be NULL) fires, and
/// `CU_ERR_PERMISSION_DENIED` when the screen cannot be captured.
///
/// Ownership: strings are borrowed for the call; `*report_json` is released with
/// `cu_string_free`, `*frame` with `cu_frame_destroy` (it may be NULL even on success).
/// Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_settle(
    computer: *const cu_computer_t,
    options_json: *const c_char,
    cancel: *const cu_cancel_t,
    report_json: *mut *mut c_char,
    frame: *mut *mut cu_frame_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or writable storage, live handles and NUL-terminated strings.
        unsafe {
            init_opt(report_json);
            init_opt(frame);
        }
        let c = unsafe { self::computer(computer) }?;
        let options = unsafe { json_arg(options_json, "options_json") }?;
        let settled = cu_bridge::settle(&c.backend, &options, unsafe { cancel_arg(cancel) }?)?;
        unsafe { finish(report_json, &settled.report, frame, settled.frame) }
    })
}

/// Write a JSON report and an optional frame to their optional out-parameters.
///
/// # Safety
/// Both pointers must be NULL or writable.
unsafe fn finish(
    report_json: *mut *mut c_char,
    report: &Value,
    frame: *mut *mut cu_frame_t,
    value: Option<Frame>,
) -> Result<()> {
    if !report_json.is_null() {
        // SAFETY: non-null and writable per the contract.
        unsafe { json_out(report_json, report) }?;
    }
    // SAFETY: forwarded contract.
    unsafe { opt_handle_out(frame, value) };
    Ok(())
}

/// Perform `actions_json` (a JSON array of the objects `cu_perform` accepts), then wait for
/// the screen to settle — and say whether anything happened.
///
/// `options_json` as for `cu_settle`, with a 250 ms `reaction_window_ms` by default.
/// `report_json` (optional) receives `{"effect":"no_change"|"settled"|"unsettled",
/// "performed":n,"action_ms":..,"elapsed_ms":..,"settle":{...}}`: `no_change` means the
/// action probably had no effect. `frame` (optional) receives the settled screen.
///
/// An action that fails returns its error; earlier actions were performed. Malformed options
/// are reported before any input is sent. `CU_ERR_CANCELLED` when `cancel` fires (waits
/// inside the batch are interruptible; input already sent stays sent).
///
/// Ownership: as for `cu_settle`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_act_and_settle(
    computer: *const cu_computer_t,
    actions_json: *const c_char,
    options_json: *const c_char,
    cancel: *const cu_cancel_t,
    report_json: *mut *mut c_char,
    frame: *mut *mut cu_frame_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or writable storage, live handles and NUL-terminated strings.
        unsafe {
            init_opt(report_json);
            init_opt(frame);
        }
        let c = unsafe { self::computer(computer) }?;
        let actions: Vec<Action> =
            parse_json(unsafe { str_arg(actions_json, "actions_json") }?, "actions_json")?;
        let options = unsafe { json_arg(options_json, "options_json") }?;
        let settled =
            cu_bridge::act_and_settle(&c.backend, &actions, &options, unsafe { cancel_arg(cancel) }?)?;
        unsafe { finish(report_json, &settled.report, frame, settled.frame) }
    })
}

/// Wait for a condition, with a deadline and cancellation.
///
/// `condition_json` is one of:
///
/// ```json
/// {"type":"element","selector":"button[title=\"OK\"]","state":"enabled"}
/// {"type":"element","id":"<element id>","state":"gone"}
/// {"type":"element","label":"Name","state":"value","value":{"contains":"sam"}}
/// {"type":"window","title":"Save","app":"TextEdit","state":"exists"}
/// {"type":"app","name":"TextEdit","state":"frontmost"}
/// {"type":"text","text":"Submit","gone":false}
/// {"type":"screen_change","region":{"x":0,"y":0,"width":100,"height":100}}
/// {"type":"focus_change"}
/// {"type":"delay","ms":250}
/// ```
///
/// Element states: `exists` (default), `gone`, `enabled`, `disabled`, `focused`, `value`;
/// window states: `exists`, `gone`, `frontmost`; app states: `running`, `gone`, `frontmost`.
/// `options_json` (NULL = defaults): `{"timeout_ms":5000,"poll_ms":<fixed interval>}`.
///
/// `result_json` (optional, may be NULL) receives `{"elapsed_ms":..,"polls":n,"value":..}`
/// where `value` is the matched element, window, app or text region (`null` for `gone`
/// states and `delay`).
///
/// Returns `CU_ERR_TIMEOUT` when the deadline passes, `CU_ERR_CANCELLED` when `cancel` (may
/// be NULL) fires, `CU_ERR_INVALID_ARGUMENT` for a malformed condition (before any waiting).
///
/// Ownership: strings are borrowed for the call; `*result_json` is released with
/// `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_wait_for(
    computer: *const cu_computer_t,
    condition_json: *const c_char,
    options_json: *const c_char,
    cancel: *const cu_cancel_t,
    result_json: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or writable storage, live handles and NUL-terminated strings.
        unsafe { init_opt(result_json) };
        let c = unsafe { self::computer(computer) }?;
        let condition: Value =
            parse_json(unsafe { str_arg(condition_json, "condition_json") }?, "condition_json")?;
        let options = unsafe { json_arg(options_json, "options_json") }?;
        let result = cu_bridge::wait_for(&c.backend, &condition, &options, unsafe { cancel_arg(cancel) }?)?;
        if !result_json.is_null() {
            unsafe { json_out(result_json, &result) }?;
        }
        Ok(())
    })
}

/// Observes repeatedly, keeping mark numbers stable across turns: an element keeps its
/// number for as long as it stays on screen, retired numbers are never reused, and each turn
/// after the first can be rendered as just what changed. Created by `cu_observer_create`;
/// released with `cu_observer_destroy`.
///
/// Thread-safety: turns from several threads are serialized; `cu_observer_destroy` must not
/// race with other calls on the same handle. An observer is not tied to one computer, but
/// its numbering only makes sense against one.
pub struct cu_observer_t {
    _opaque: [u8; 0],
}
impl_handle!(cu_observer_t, Observer, 0x4355_4f56);

/// Create a stateful observer. `options_json` (NULL = balanced defaults) overrides observe
/// options as for `cu_observe`, e.g. `{"ocr":"off"}`.
///
/// Ownership: `options_json` is borrowed for the call. `*out` receives a new handle for
/// `cu_observer_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observer_create(
    options_json: *const c_char,
    out: *mut *mut cu_observer_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and NULL or a NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let observer = Observer::new(&unsafe { json_arg(options_json, "options_json") }?)?;
        unsafe { handle_out(out, observer) }
    })
}

/// Observe one turn through `computer` and render it.
///
/// `render_json` (NULL = outline defaults) is render options as for
/// `cu_observation_render_json`. `turn_json` (optional, may be NULL) receives
/// `{"text":"...","tokens":n,"full":bool,"turn":n,"marks":[indices],"delta":{...}|null}`:
/// `text` is the full observation on the first turn (or when a delta would not be smaller),
/// otherwise only the changes; `delta` lists appeared / disappeared / changed marks.
/// `observation` (optional, may be NULL) receives the observation itself, for
/// `cu_observation_mark` and `cu_observation_click`.
///
/// Ownership: `render_json` is borrowed; `*turn_json` is released with `cu_string_free`,
/// `*observation` with `cu_observation_destroy`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observer_observe(
    observer: *const cu_observer_t,
    computer: *const cu_computer_t,
    render_json: *const c_char,
    turn_json: *mut *mut c_char,
    observation: *mut *mut cu_observation_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or writable storage, live handles and NUL-terminated strings.
        unsafe {
            init_opt(turn_json);
            init_opt(observation);
        }
        let observer = unsafe { borrow(observer) }?;
        let c = unsafe { self::computer(computer) }?;
        let turn = observer.observe(&c.backend, &unsafe { json_arg(render_json, "render_json") }?)?;
        if !turn_json.is_null() {
            unsafe { json_out(turn_json, &turn.summary()) }?;
        }
        unsafe { opt_handle_out(observation, Some(turn.observation)) };
        Ok(())
    })
}

/// Number of turns observed since creation or the last `cu_observer_reset`, written to `*out`.
/// Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observer_turns(observer: *const cu_observer_t, out: *mut u64) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let turns = unsafe { borrow(observer) }?.turns();
        unsafe { out.write(turns) };
        Ok(())
    })
}

/// Forget everything: the next turn is a first turn and numbering starts over. Call it when
/// the agent's context is cleared, since old numbers then mean nothing to it. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observer_reset(observer: *const cu_observer_t) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle.
        unsafe { borrow(observer) }?.reset();
        Ok(())
    })
}

/// Destroy an observer. NULL is ignored.
///
/// Ownership: consumes the handle. Must not race with other calls on the same handle.
#[no_mangle]
pub unsafe extern "C" fn cu_observer_destroy(observer: *mut cu_observer_t) {
    // SAFETY: the caller passes NULL or a live handle nobody else is using.
    unsafe { destroy(observer) }
}

/// The agent step in one call: perform actions, wait for the UI to react, and observe.
///
/// `request_json`:
///
/// ```json
/// {"actions":[{"type":"click","at":{"x":10,"y":20}},{"type":"type_text","text":"hi"}],
///  "settle":true,
///  "wait_for":{"type":"element","selector":"button[title=\"Done\"]"},
///  "wait":{"timeout_ms":2000},
///  "observe":{"format":"outline","token_budget":800,"options":{"ocr":"off"}}}
/// ```
///
/// Every key is optional. `settle` is `true` (default), `false`, or settle options;
/// `wait_for` / `wait` are a `cu_wait_for` condition and its options; `observe` is `false`
/// (default), `true`, or render options plus an optional `options` object of observe
/// options. With an `observer` (may be NULL) the observation is a turn of that observer —
/// stable numbers and deltas — and `observe.options` must be absent. The whole request is
/// validated before the first action runs.
///
/// `report_json` (optional) receives `{"performed":n,"effect":"no_change"|"settled"|
/// "unsettled"|"performed","settle":{..}|null,"waited":{..}|null,"observation":{"text":..,
/// "tokens":n,"full":bool,"turn":n,"marks":[..],"delta":..}|null}`. `observation` (optional)
/// receives the observation, `frame` (optional) the settled screen; each stays NULL when the
/// step produced none.
///
/// A failing action, a wait that times out, or a fired `cancel` (may be NULL) is returned as
/// that error; earlier stages have already happened.
///
/// Ownership: `request_json` is borrowed; `*report_json` is released with `cu_string_free`,
/// `*observation` with `cu_observation_destroy`, `*frame` with `cu_frame_destroy`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_step(
    computer: *const cu_computer_t,
    observer: *const cu_observer_t,
    request_json: *const c_char,
    cancel: *const cu_cancel_t,
    report_json: *mut *mut c_char,
    observation: *mut *mut cu_observation_t,
    frame: *mut *mut cu_frame_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or writable storage, live handles and NUL-terminated strings.
        unsafe {
            init_opt(report_json);
            init_opt(observation);
            init_opt(frame);
        }
        let c = unsafe { self::computer(computer) }?;
        let observer = if observer.is_null() { None } else { Some(unsafe { borrow(observer) }?) };
        let request: Value = parse_json(unsafe { str_arg(request_json, "request_json") }?, "request_json")?;
        let out = cu_bridge::step(&c.backend, observer, &request, unsafe { cancel_arg(cancel) }?)?;
        unsafe {
            opt_handle_out::<cu_observation_t>(observation, out.observation);
            finish(report_json, &out.report, frame, out.frame)
        }
    })
}

/// Draw a set-of-marks overlay on a copy of `frame`: an outline and a numbered tag per mark,
/// so a vision model can say "click 12" about the picture.
///
/// `marks_json` is an array of `{"rect":{"x":..,"y":..,"width":..,"height":..},"label":"12"}`
/// with rectangles in global points. `style_json` (NULL = defaults):
/// `{"thickness":1.5,"font_scale":2,"fill_alpha":0,"palette":["#e61928",[20,110,240]]}`.
/// Marks entirely outside the frame are not drawn.
///
/// Ownership: both strings are borrowed; `frame` is unchanged. `*out` receives a new frame
/// for `cu_frame_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_annotate(
    frame: *const cu_frame_t,
    marks_json: *const c_char,
    style_json: *const c_char,
    out: *mut *mut cu_frame_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle and
        // NUL-terminated strings.
        unsafe { init_out(out, "out") }?;
        let frame = unsafe { borrow(frame) }?;
        let marks: Value = parse_json(unsafe { str_arg(marks_json, "marks_json") }?, "marks_json")?;
        let style = unsafe { json_arg(style_json, "style_json") }?;
        unsafe { handle_out(out, cu_bridge::annotate(frame, &marks, &style)?) }
    })
}

/// `cu_frame_annotate` with the marks of an observation: every mark that has a frame is
/// outlined and tagged with its number.
///
/// Ownership: as for `cu_frame_annotate`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_annotate_observation(
    frame: *const cu_frame_t,
    observation: *const cu_observation_t,
    style_json: *const c_char,
    out: *mut *mut cu_frame_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, live handles and NULL or
        // a NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let frame = unsafe { borrow(frame) }?;
        let observation: &Observation = unsafe { borrow(observation) }?;
        let style = unsafe { json_arg(style_json, "style_json") }?;
        unsafe { handle_out(out, cu_bridge::annotate_observation(frame, observation, &style)?) }
    })
}

/// What changed between two frames of the same size and format, as JSON:
/// `{"identical":false,"changed_fraction":0.01,"changed_tiles":4,"total_tiles":400,
/// "rects":[{"x":0,"y":0,"width":64,"height":32}],"bounding":{...},"bounds":{...}}` —
/// `rects` and `bounding` in pixels, `bounds` in global points (through `b`).
///
/// `options_json` (NULL = defaults): `{"tile":32,"tolerance":0,"max_rects":8,"merge_slack":0.25}`.
/// Frames of different size or format are `CU_ERR_INVALID_ARGUMENT`.
///
/// Ownership: `options_json` is borrowed; `*out` receives a string to release with
/// `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_diff_json(
    a: *const cu_frame_t,
    b: *const cu_frame_t,
    options_json: *const c_char,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, live handles and NULL or
        // a NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let (a, b) = (unsafe { borrow(a) }?, unsafe { borrow(b) }?);
        let options = unsafe { json_arg(options_json, "options_json") }?;
        unsafe { json_out(out, &cu_bridge::diff_frames(a, b, &options)?) }
    })
}

/// A 64-bit hash of a frame's pixels (size, format and every visible byte; row padding,
/// bounds and timestamps do not count), written to `*out`. Equal pictures hash equal across
/// processes and languages; the other bindings print it as 16 lowercase hex digits
/// (`"%016llx"`). Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_content_hash(frame: *const cu_frame_t, out: *mut u64) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let hex = cu_bridge::content_hash_hex(unsafe { borrow(frame) }?);
        let hash = u64::from_str_radix(&hex, 16).unwrap_or(0);
        unsafe { out.write(hash) };
        Ok(())
    })
}

/// Whether two frames show exactly the same pixels (false when size or format differ),
/// written to `*out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_frame_equal(
    a: *const cu_frame_t,
    b: *const cu_frame_t,
    out: *mut bool,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes live handles and writable storage.
        let equal = cu_bridge::frames_equal(unsafe { borrow(a) }?, unsafe { borrow(b) }?);
        unsafe { out.write(equal) };
        Ok(())
    })
}

#[cfg(any(unix, windows))]
type Events = cu_bridge::EventStream;
#[cfg(not(any(unix, windows)))]
type Events = ();

/// A stream of events pushed by a daemon: new frames, focus changes, app launches and
/// exits, kill-switch changes. Created by `cu_subscribe`; released with `cu_events_destroy`.
///
/// Thread-safety: `cu_events_next` may be called from any thread (concurrent readers take
/// turns); `cu_events_close` may be called from any thread to unblock a reader.
/// `cu_events_destroy` must not race with other calls on the same handle.
pub struct cu_events_t {
    _opaque: [u8; 0],
}
impl_handle!(cu_events_t, Events, 0x4355_4556);

/// Subscribe to events from the daemon behind `computer` (a `CU_BACKEND_DAEMON` computer;
/// anything else is `CU_ERR_UNSUPPORTED`). The subscription uses its own connection.
///
/// `request_json` is an array of topics, `["frames","focus","apps","kill_switch"]`, or
/// `{"topics":[...],"interval_ms":0,"capture":{...},"transport":"auto"}`.
///
/// Ownership: `request_json` is borrowed for the call. `*out` receives a new handle for
/// `cu_events_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_subscribe(
    computer: *const cu_computer_t,
    request_json: *const c_char,
    out: *mut *mut cu_events_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle and a
        // NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let c = unsafe { self::computer(computer) }?;
        let request: Value = parse_json(unsafe { str_arg(request_json, "request_json") }?, "request_json")?;
        #[cfg(any(unix, windows))]
        {
            // Validate first so a malformed request is reported as such on any backend.
            cu_bridge::subscribe_request(&request)?;
            let client = c.daemon.as_ref().ok_or_else(|| {
                cu_core::Error::Unsupported("event subscriptions need a daemon backend".into())
            })?;
            unsafe { handle_out(out, cu_bridge::EventStream::open(client, &request)?) }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (c, request);
            Err(cu_core::Error::Unsupported(
                "the daemon client needs Unix-domain sockets (Unix, or Windows 10 1803+)".into(),
            ))
        }
    })
}

/// Wait for the next event.
///
/// `timeout_ms` is how long to wait; a negative value waits until an event arrives, the
/// stream is closed or `cancel` (may be NULL) fires. `*event_json` receives
/// `{"seq":3,"event":"focus_changed","data":{"app":{...}}}` (events: `frame`,
/// `focus_changed`, `app_launched`, `app_terminated`, `kill_switch`, `shutdown`; a gap in
/// `seq` means the daemon dropped events) — or NULL, with `CU_OK`, when the timeout passed
/// or the stream is closed (`cu_events_is_closed` tells which). `frame` (optional, may be
/// NULL) receives the pixels of a `frame` event when the subscription's transport delivers
/// them.
///
/// Returns `CU_ERR_CANCELLED` when `cancel` fires and `CU_ERR_IO` once when the daemon goes
/// away (the stream is closed after that).
///
/// Ownership: `*event_json` is released with `cu_string_free`, `*frame` with
/// `cu_frame_destroy`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_events_next(
    events: *const cu_events_t,
    timeout_ms: i64,
    cancel: *const cu_cancel_t,
    event_json: *mut *mut c_char,
    frame: *mut *mut cu_frame_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or writable storage and live handles.
        unsafe {
            init_out(event_json, "event_json")?;
            init_opt(frame);
        }
        let events = unsafe { borrow(events) }?;
        let cancel = unsafe { cancel_arg(cancel) }?;
        #[cfg(any(unix, windows))]
        {
            let timeout = u64::try_from(timeout_ms).ok().map(std::time::Duration::from_millis);
            if let Some((event, pixels)) = events.next(timeout, cancel)? {
                unsafe {
                    json_out(event_json, &event)?;
                    opt_handle_out(frame, pixels);
                }
            }
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (events, cancel, timeout_ms);
            Ok(())
        }
    })
}

/// Stop an event stream: a blocked `cu_events_next` returns `CU_OK` with a NULL event within
/// about 50 ms, and later calls return at once. Idempotent. Thread-safe, including against a
/// reader blocked on the same handle.
#[no_mangle]
pub unsafe extern "C" fn cu_events_close(events: *const cu_events_t) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle.
        let events = unsafe { borrow(events) }?;
        #[cfg(any(unix, windows))]
        events.close();
        #[cfg(not(any(unix, windows)))]
        let _ = events;
        Ok(())
    })
}

/// Whether an event stream has ended (closed by `cu_events_close` or by the daemon going
/// away), written to `*out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_events_is_closed(events: *const cu_events_t, out: *mut bool) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let events = unsafe { borrow(events) }?;
        #[cfg(any(unix, windows))]
        let closed = events.is_closed();
        #[cfg(not(any(unix, windows)))]
        let closed = {
            let _ = events;
            true
        };
        unsafe { out.write(closed) };
        Ok(())
    })
}

/// Destroy an event stream, ending the daemon-side subscription. NULL is ignored.
///
/// Ownership: consumes the handle. Must not race with other calls on the same handle: close
/// it and let readers return first.
#[no_mangle]
pub unsafe extern "C" fn cu_events_destroy(events: *mut cu_events_t) {
    // SAFETY: the caller passes NULL or a live handle nobody else is using.
    unsafe { destroy(events) }
}

/// 0 when this library was built to catch Rust panics (`CU_ERR_PANIC`), 1 when it was built
/// with `panic = "abort"` and a panic would end the process. See the README's section on
/// panics. Thread-safe; never fails.
#[no_mangle]
pub extern "C" fn cu_panic_aborts() -> u32 {
    u32::from(cfg!(panic = "abort"))
}

/// Deliberately panic inside the library, so an embedder can check what its build does
/// with a panic. In a library built with unwinding (the default for `scripts/install.sh`)
/// this returns `CU_ERR_PANIC` and the thread's last error says
/// `internal panic: cu_selftest_panic`; in one built with `panic = "abort"` it terminates the
/// process — check `cu_panic_aborts()` first. No other effect. Thread-safe.
#[no_mangle]
pub extern "C" fn cu_selftest_panic() -> cu_status_t {
    guard(|| panic!("cu_selftest_panic"))
}
