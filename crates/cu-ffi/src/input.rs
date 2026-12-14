//! Synthetic input: typed primitives, and JSON actions for single and batched execution.
//!
//! Every function here acts on the machine behind the computer handle. Against a real backend
//! that means real mouse and keyboard events, which need the Accessibility permission.

use std::ffi::c_char;
use std::time::Duration;

use cu_core::{Action, Error, Key, KeyChord, Point};
use serde_json::{json, Value};

use crate::computer::{computer, cu_computer_t, Computer};
use crate::error::{classify, cu_status_t, fail, guard, CU_OK};
use crate::memory::{check_out, json_out, parse_json, slice_arg, str_arg};
use crate::types::{button, click_count, cu_button_t, cu_modifiers_t, cu_point_t, finite_point, modifiers};

/// Current cursor location in global points, written to `*out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_cursor_position(
    computer: *const cu_computer_t,
    out: *mut cu_point_t,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and storage for one struct.
        let p = unsafe { self::computer(computer) }?.backend.input.cursor_position()?;
        unsafe { out.write(p.into()) };
        Ok(())
    })
}

/// Move the cursor to (`x`, `y`) in global points. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mouse_move(computer: *const cu_computer_t, x: f64, y: f64) -> cu_status_t {
    // SAFETY: the caller passes a live handle.
    guard(|| {
        let to = finite_point(x, y)?;
        // SAFETY: the caller passes a live handle.
        unsafe { self::computer(computer) }?.backend.input.mouse_move(to)
    })
}

/// Move to (`x`, `y`) and click there: `count` is 1 (single), 2 (double) or 3 (triple);
/// `modifiers` is a `CU_MOD_*` bitmask held during the click. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_click(
    computer: *const cu_computer_t,
    x: f64,
    y: f64,
    button: cu_button_t,
    count: u32,
    modifiers: cu_modifiers_t,
) -> cu_status_t {
    guard(|| {
        let (button, count, modifiers) =
            (self::button(button)?, click_count(count)?, self::modifiers(modifiers)?);
        let at = finite_point(x, y)?;
        // SAFETY: the caller passes a live handle.
        unsafe { self::computer(computer) }?.backend.input.click(at, button, count, modifiers)
    })
}

/// Press a mouse button at (`x`, `y`) without releasing it. `click_count` is 1 for the first
/// press of a multi-click, 2 for the second, and so on. Pair with `cu_mouse_up`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mouse_down(
    computer: *const cu_computer_t,
    x: f64,
    y: f64,
    button: cu_button_t,
    click_count: u32,
    modifiers: cu_modifiers_t,
) -> cu_status_t {
    guard(|| {
        let (button, count, modifiers) =
            (self::button(button)?, self::click_count(click_count)?, self::modifiers(modifiers)?);
        // SAFETY: the caller passes a live handle.
        let c = unsafe { self::computer(computer) }?;
        c.backend.input.mouse_down(finite_point(x, y)?, button, count, modifiers)
    })
}

/// Release a mouse button at (`x`, `y`); arguments as for `cu_mouse_down`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mouse_up(
    computer: *const cu_computer_t,
    x: f64,
    y: f64,
    button: cu_button_t,
    click_count: u32,
    modifiers: cu_modifiers_t,
) -> cu_status_t {
    guard(|| {
        let (button, count, modifiers) =
            (self::button(button)?, self::click_count(click_count)?, self::modifiers(modifiers)?);
        // SAFETY: the caller passes a live handle.
        let c = unsafe { self::computer(computer) }?;
        c.backend.input.mouse_up(finite_point(x, y)?, button, count, modifiers)
    })
}

/// Move to (`x`, `y`) with `button` held, between `cu_mouse_down` and `cu_mouse_up`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_mouse_drag_to(
    computer: *const cu_computer_t,
    x: f64,
    y: f64,
    button: cu_button_t,
) -> cu_status_t {
    guard(|| {
        let (button, to) = (self::button(button)?, finite_point(x, y)?);
        // SAFETY: the caller passes a live handle.
        unsafe { self::computer(computer) }?.backend.input.mouse_drag_to(to, button)
    })
}

/// Drag: press at `path[0]`, move through the remaining points, release at the last one. The
/// button is released even if a move fails. `duration_ms` is the total time to spend moving;
/// 0 means as fast as possible.
///
/// Ownership: `path` is caller storage for `count` points (at least 1), borrowed for the call.
/// Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_drag(
    computer: *const cu_computer_t,
    path: *const cu_point_t,
    count: usize,
    button: cu_button_t,
    duration_ms: u32,
) -> cu_status_t {
    guard(|| {
        let button = self::button(button)?;
        // SAFETY: the caller passes a live handle and `count` readable points.
        let c = unsafe { self::computer(computer) }?;
        let path = unsafe { slice_arg(path, count, "path") }?
            .iter()
            .map(|p| finite_point(p.x, p.y))
            .collect::<cu_core::Result<Vec<Point>>>()?;
        c.backend.input.drag(&path, button, Duration::from_millis(u64::from(duration_ms)))
    })
}

/// Scroll by (`dx`, `dy`) points. Positive `dy` reveals content further down, positive `dx`
/// content further right. `at` is where to scroll, or NULL for under the cursor.
///
/// Ownership: `at` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_scroll(
    computer: *const cu_computer_t,
    at: *const cu_point_t,
    dx: f64,
    dy: f64,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle, and NULL or a readable point.
        let c = unsafe { self::computer(computer) }?;
        let at = unsafe { at.as_ref() }.map(|p| finite_point(p.x, p.y)).transpose()?;
        if !dx.is_finite() || !dy.is_finite() {
            return Err(crate::error::invalid(format!("scroll deltas must be finite, got ({dx}, {dy})")));
        }
        c.backend.input.scroll(at, dx, dy)
    })
}

/// Type `text` (UTF-8) as Unicode, independent of the keyboard layout.
///
/// Ownership: `text` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_type_text(computer: *const cu_computer_t, text: *const c_char) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let c = unsafe { self::computer(computer) }?;
        c.backend.input.type_text(unsafe { str_arg(text, "text") }?)
    })
}

/// Press and release a key chord given as text: `"return"`, `"cmd+c"`, `"ctrl+shift+tab"`,
/// `"f5"`. Key names are case-insensitive and accept common aliases (`"enter"`, `"esc"`,
/// `"option"`, `"super"`).
///
/// Ownership: `chord` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_key(computer: *const cu_computer_t, chord: *const c_char) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let c = unsafe { self::computer(computer) }?;
        let chord: KeyChord = unsafe { str_arg(chord, "chord") }?.parse()?;
        c.backend.input.key_chord(chord)
    })
}

/// Press a key (named as in `cu_key`, without modifiers in the name) and keep it down, with
/// the `CU_MOD_*` flags in `modifiers` set on the event. Pair with `cu_key_up`.
///
/// Ownership: `key` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_key_down(
    computer: *const cu_computer_t,
    key: *const c_char,
    modifiers: cu_modifiers_t,
) -> cu_status_t {
    guard(|| {
        let modifiers = self::modifiers(modifiers)?;
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let c = unsafe { self::computer(computer) }?;
        let key: Key = unsafe { str_arg(key, "key") }?.parse()?;
        c.backend.input.key_down(key, modifiers)
    })
}

/// Release a key pressed with `cu_key_down`; arguments as for `cu_key_down`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_key_up(
    computer: *const cu_computer_t,
    key: *const c_char,
    modifiers: cu_modifiers_t,
) -> cu_status_t {
    guard(|| {
        let modifiers = self::modifiers(modifiers)?;
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let c = unsafe { self::computer(computer) }?;
        let key: Key = unsafe { str_arg(key, "key") }?.parse()?;
        c.backend.input.key_up(key, modifiers)
    })
}

/// Release every key and mouse button this computer's input driver is still holding. Call it
/// when your agent stops or is interrupted. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_release_all(computer: *const cu_computer_t) -> cu_status_t {
    // SAFETY: the caller passes a live handle.
    guard(|| unsafe { self::computer(computer) }?.backend.input.release_all())
}

/// Execute one action given as JSON — the same vocabulary the MCP server, CLI and daemon use:
///
/// ```json
/// {"type":"click","at":{"x":10,"y":20},"button":"left","count":2}
/// {"type":"type_text","text":"hello"}
/// {"type":"key","chord":"cmd+s"}
/// {"type":"scroll","dy":120}
/// {"type":"drag","path":[{"x":0,"y":0},{"x":50,"y":50}],"duration_ms":200}
/// {"type":"press","element":"<element id>"}
/// {"type":"set_value","element":"<element id>","value":"text"}
/// {"type":"wait","ms":100}
/// ```
///
/// Also `mouse_move`, `mouse_down`, `mouse_up`, `key_down`, `key_up`, `focus`.
///
/// Ownership: `action_json` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_perform(
    computer: *const cu_computer_t,
    action_json: *const c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let c = unsafe { self::computer(computer) }?;
        let action: Action = parse_json(unsafe { str_arg(action_json, "action_json") }?, "action_json")?;
        c.backend.perform(&action)
    })
}

struct Batch {
    steps: Vec<Value>,
    completed: usize,
    first_error: Option<Error>,
}

fn step(status: &str, error: Option<(&str, &str)>) -> Value {
    match error {
        Some((code, message)) => json!({"status": status, "code": code, "message": message}),
        None => json!({"status": status}),
    }
}

fn run_local(c: &Computer, actions: &[Action], stop_on_error: bool) -> Batch {
    let mut batch = Batch { steps: Vec::with_capacity(actions.len()), completed: 0, first_error: None };
    for action in actions {
        if stop_on_error && batch.first_error.is_some() {
            batch.steps.push(step("skipped", None));
            continue;
        }
        match c.backend.perform(action) {
            Ok(()) => {
                batch.completed += 1;
                batch.steps.push(step("ok", None));
            }
            Err(e) => {
                let code = classify(&e).1.to_str().unwrap_or("other");
                batch.steps.push(step("error", Some((code, &e.to_string()))));
                batch.first_error.get_or_insert(e);
            }
        }
    }
    batch
}

/// A daemon runs the whole batch in one round trip, atomically with respect to other clients.
#[cfg(any(unix, windows))]
fn run_daemon(
    client: &cu_daemon::Client,
    actions: Vec<Action>,
    stop_on_error: bool,
) -> cu_core::Result<Batch> {
    use cu_daemon::StepStatus;
    let report = client.batch(actions, stop_on_error)?;
    let mut batch = Batch { steps: Vec::with_capacity(report.steps.len()), completed: 0, first_error: None };
    for result in &report.steps {
        match (result.status, &result.error) {
            (StepStatus::Ok, _) => {
                batch.completed += 1;
                batch.steps.push(step("ok", None));
            }
            (StepStatus::Skipped, _) => batch.steps.push(step("skipped", None)),
            (StepStatus::Error, error) => {
                // The daemon's own conversion keeps the code, permission and timeout intact.
                let e = match error {
                    Some(wire) => wire.clone().into_error(),
                    None => Error::other("step failed"),
                };
                let code = classify(&e).1.to_str().unwrap_or("other");
                batch.steps.push(step("error", Some((code, &e.to_string()))));
                batch.first_error.get_or_insert(e);
            }
        }
    }
    Ok(batch)
}

/// Execute several actions in order. `actions_json` is a JSON array of the objects
/// `cu_perform` accepts.
///
/// With `stop_on_error` non-zero, execution stops at the first failing action and the rest are
/// skipped; with 0 every action is attempted. `stop_on_error` is a flag byte: any non-zero
/// value is true (a C `bool` converts as usual). The return value is `CU_OK` only if every
/// action succeeded; otherwise it is the status of the first failure, which is also the
/// thread's last error. Against a daemon backend the batch is sent in a single round trip.
///
/// `report_json` (optional, may be NULL) receives one entry per action:
/// `{"completed":1,"steps":[{"status":"ok"},{"status":"error","code":"stale_element",
/// "message":"..."},{"status":"skipped"}]}` — it is written whenever the actions were parsed,
/// including when the call returns an error. `completed` (optional, may be NULL) receives the
/// number of actions that succeeded.
///
/// Ownership: `actions_json` is borrowed for the call; `*report_json` is a string to release
/// with `cu_string_free`. Thread-safe; actions from concurrent batches on an in-process
/// backend may interleave.
#[no_mangle]
pub unsafe extern "C" fn cu_perform_batch(
    computer: *const cu_computer_t,
    actions_json: *const c_char,
    stop_on_error: u8,
    report_json: *mut *mut c_char,
    completed: *mut usize,
) -> cu_status_t {
    let stop_on_error = stop_on_error != 0;
    let mut first_error = None;
    let status = guard(|| {
        // SAFETY: the caller passes NULL or writable storage for the optional out-parameters.
        unsafe {
            if !report_json.is_null() {
                report_json.write(std::ptr::null_mut());
            }
            if !completed.is_null() {
                completed.write(0);
            }
        }
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let c = unsafe { self::computer(computer) }?;
        let actions: Vec<Action> =
            parse_json(unsafe { str_arg(actions_json, "actions_json") }?, "actions_json")?;
        #[cfg(any(unix, windows))]
        let batch = match &c.daemon {
            Some(client) => run_daemon(client, actions, stop_on_error)?,
            None => run_local(c, &actions, stop_on_error),
        };
        #[cfg(not(any(unix, windows)))]
        let batch = run_local(c, &actions, stop_on_error);
        // SAFETY: both pointers were checked for NULL and are writable per the contract.
        unsafe {
            if !completed.is_null() {
                completed.write(batch.completed);
            }
            if !report_json.is_null() {
                json_out(report_json, &json!({"completed": batch.completed, "steps": batch.steps}))?;
            }
        }
        first_error = batch.first_error;
        Ok(())
    });
    match first_error {
        Some(e) if status == CU_OK => fail(&e),
        _ => status,
    }
}
