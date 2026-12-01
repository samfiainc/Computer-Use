//! Replays `conformance/vectors.json` through the exported C functions.
//!
//! The same file is replayed by the Rust reference (`cu-bridge`), the Python binding and the
//! Node binding; `conformance/README.md` describes the format. Every operation here goes
//! through a `cu_*` entry point with C types — typed calls for the input primitives, JSON
//! for the rest — so this is what a C caller observes.

use std::collections::HashMap;
use std::ffi::{c_char, CStr, CString};
use std::ptr::{null, null_mut};

use cu_ffi::*;
use serde_json::{json, Value};

/// The error of a failed call: its stable code string.
struct Failed(String);

fn check(status: cu_status_t) -> Result<(), Failed> {
    if status == CU_OK {
        return Ok(());
    }
    // SAFETY: the code string is static.
    let code = unsafe { CStr::from_ptr(cu_last_error_code()) }.to_str().unwrap().to_string();
    // SAFETY: as above.
    assert_eq!(unsafe { CStr::from_ptr(cu_status_code(status)) }.to_str().unwrap(), code);
    Err(Failed(code))
}

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
}

fn json_c(value: &Value) -> Option<CString> {
    (!value.is_null()).then(|| c(&value.to_string()))
}

fn ptr(s: &Option<CString>) -> *const c_char {
    s.as_ref().map_or(null(), |s| s.as_ptr())
}

fn take(s: *mut c_char) -> Value {
    assert!(!s.is_null());
    // SAFETY: `s` is a string this library allocated.
    let text = unsafe { CStr::from_ptr(s) }.to_str().unwrap().to_string();
    unsafe { cu_string_free(s) };
    serde_json::from_str(&text).unwrap()
}

fn arg<'a>(step: &'a Value, key: &str) -> &'a Value {
    step.get(key).unwrap_or(&Value::Null)
}

fn num(step: &Value, key: &str) -> f64 {
    arg(step, key).as_f64().unwrap_or(0.0)
}

fn text(step: &Value, key: &str) -> CString {
    c(arg(step, key).as_str().unwrap_or_else(|| panic!("`{key}` must be a string in {step}")))
}

fn button(step: &Value) -> cu_button_t {
    match arg(step, "button").as_str().unwrap_or("left") {
        "left" => CU_BUTTON_LEFT,
        "right" => CU_BUTTON_RIGHT,
        "middle" => CU_BUTTON_MIDDLE,
        other => panic!("unknown button {other}"),
    }
}

fn modifiers(step: &Value) -> cu_modifiers_t {
    arg(step, "modifiers").as_array().map(Vec::as_slice).unwrap_or_default().iter().fold(0, |m, name| {
        m | match name.as_str().unwrap() {
            "cmd" => CU_MOD_CMD,
            "shift" => CU_MOD_SHIFT,
            "alt" => CU_MOD_ALT,
            "ctrl" => CU_MOD_CTRL,
            "fn" => CU_MOD_FN,
            other => panic!("unknown modifier {other}"),
        }
    })
}

fn point(value: &Value) -> cu_point_t {
    cu_point_t { x: value["x"].as_f64().unwrap(), y: value["y"].as_f64().unwrap() }
}

struct Case {
    computer: *mut cu_computer_t,
    observer: *mut cu_observer_t,
    last: *mut cu_observation_t,
    frames: HashMap<String, *mut cu_frame_t>,
}

impl Drop for Case {
    fn drop(&mut self) {
        // SAFETY: every handle is live (or NULL) and unused from here on.
        unsafe {
            for frame in self.frames.values() {
                cu_frame_destroy(*frame);
            }
            cu_observation_destroy(self.last);
            cu_observer_destroy(self.observer);
            cu_computer_destroy(self.computer);
        }
    }
}

impl Case {
    fn new() -> Self {
        let mut computer = null_mut();
        // SAFETY: valid out-pointer.
        assert_eq!(unsafe { cu_computer_create_mock(&mut computer) }, CU_OK);
        Case { computer, observer: null_mut(), last: null_mut(), frames: HashMap::new() }
    }

    fn set_last(&mut self, observation: *mut cu_observation_t) {
        if !observation.is_null() {
            // SAFETY: the previous observation is live or NULL.
            unsafe { cu_observation_destroy(self.last) };
            self.last = observation;
        }
    }

    fn store(&mut self, name: &Value, frame: *mut cu_frame_t) {
        if let Some(old) = self.frames.insert(name.as_str().unwrap().to_string(), frame) {
            // SAFETY: `old` is a live frame nothing else refers to.
            unsafe { cu_frame_destroy(old) };
        }
    }

    fn frame(&self, step: &Value, key: &str) -> *const cu_frame_t {
        let name = arg(step, key).as_str().unwrap();
        *self.frames.get(name).unwrap_or_else(|| panic!("no frame named {name}"))
    }

    fn marks(observation: *const cu_observation_t) -> Vec<u32> {
        let mut count = 0;
        // SAFETY: live handle, valid out-pointers.
        unsafe {
            assert_eq!(cu_observation_mark_count(observation, &mut count), CU_OK);
            (0..count)
                .map(|i| {
                    let mut mark = cu_mark_t::default();
                    assert_eq!(cu_observation_mark_at(observation, i, &mut mark), CU_OK);
                    mark.index
                })
                .collect()
        }
    }

    fn run(&mut self, step: &Value) -> Result<Value, Failed> {
        let computer = self.computer.cast_const();
        let op = arg(step, "op").as_str().unwrap();
        // SAFETY: every pointer passed below is a live handle, a NUL-terminated string that
        // outlives the call, NULL where NULL is allowed, or a valid out-pointer.
        unsafe {
            Ok(match op {
                "perform" => {
                    check(cu_perform(computer, c(&arg(step, "action").to_string()).as_ptr()))?;
                    Value::Null
                }
                "batch" => {
                    let mut report = null_mut();
                    let mut completed = 0usize;
                    let actions = c(&arg(step, "actions").to_string());
                    let stop = arg(step, "stop_on_error").as_bool().unwrap_or(true);
                    let status = cu_perform_batch(
                        computer,
                        actions.as_ptr(),
                        u8::from(stop),
                        &mut report,
                        &mut completed,
                    );
                    if report.is_null() {
                        check(status)?;
                    }
                    let mut report = take(report);
                    assert_eq!(report["completed"], completed);
                    let failed = report["steps"].as_array().unwrap().iter().any(|s| s["status"] == "error");
                    assert_eq!(status != CU_OK, failed, "the status reports the first failure");
                    for entry in report["steps"].as_array_mut().unwrap() {
                        entry.as_object_mut().unwrap().remove("message");
                    }
                    report
                }
                "click" => {
                    let count = arg(step, "count").as_u64().unwrap_or(1) as u32;
                    check(cu_click(
                        computer,
                        num(step, "x"),
                        num(step, "y"),
                        button(step),
                        count,
                        modifiers(step),
                    ))?;
                    Value::Null
                }
                "mouse_move" => {
                    check(cu_mouse_move(computer, num(step, "x"), num(step, "y")))?;
                    Value::Null
                }
                "scroll" => {
                    let at = (!arg(step, "at").is_null()).then(|| point(arg(step, "at")));
                    let at_ptr = at.as_ref().map_or(null(), |p| p as *const cu_point_t);
                    check(cu_scroll(computer, at_ptr, num(step, "dx"), num(step, "dy")))?;
                    Value::Null
                }
                "drag" => {
                    let path: Vec<cu_point_t> =
                        arg(step, "path").as_array().unwrap().iter().map(point).collect();
                    let ms = arg(step, "duration_ms").as_u64().unwrap_or(0) as u32;
                    check(cu_drag(computer, path.as_ptr(), path.len(), button(step), ms))?;
                    Value::Null
                }
                "type_text" => {
                    check(cu_type_text(computer, text(step, "text").as_ptr()))?;
                    Value::Null
                }
                "key" => {
                    check(cu_key(computer, text(step, "chord").as_ptr()))?;
                    Value::Null
                }
                "key_down" => {
                    check(cu_key_down(computer, text(step, "key").as_ptr(), modifiers(step)))?;
                    Value::Null
                }
                "key_up" => {
                    check(cu_key_up(computer, text(step, "key").as_ptr(), modifiers(step)))?;
                    Value::Null
                }
                "release_all" => {
                    check(cu_release_all(computer))?;
                    Value::Null
                }
                "take_events" => {
                    let mut out = null_mut();
                    check(cu_mock_events_json(computer, 1, &mut out))?;
                    take(out)
                }
                "clear_events" => {
                    check(cu_mock_clear_events(computer))?;
                    Value::Null
                }
                "event_count" => {
                    let mut count = 0usize;
                    check(cu_mock_event_count(computer, &mut count))?;
                    json!(count)
                }
                "release_all_count" => {
                    let mut count = 0u64;
                    check(cu_mock_release_all_count(computer, &mut count))?;
                    json!(count)
                }
                "set_trusted" => {
                    check(cu_mock_set_trusted(computer, u8::from(arg(step, "trusted").as_bool().unwrap())))?;
                    Value::Null
                }
                "set_tree" => {
                    check(cu_mock_set_tree_json(computer, c(&arg(step, "tree").to_string()).as_ptr()))?;
                    Value::Null
                }
                "set_text" => {
                    check(cu_mock_set_text_json(computer, c(&arg(step, "regions").to_string()).as_ptr()))?;
                    Value::Null
                }
                "query" => {
                    let mut matches = null_mut();
                    check(cu_query(computer, text(step, "selector").as_ptr(), &mut matches))?;
                    let mut count = 0usize;
                    check(cu_matches_count(matches, &mut count))?;
                    let string = |p: *const c_char| {
                        if p.is_null() {
                            Value::Null
                        } else {
                            json!(CStr::from_ptr(p).to_str().unwrap())
                        }
                    };
                    let mut found = Vec::new();
                    for i in 0..count {
                        let mut m = std::mem::MaybeUninit::<cu_match_t>::uninit();
                        check(cu_matches_get(matches, i, m.as_mut_ptr()))?;
                        let m = m.assume_init();
                        found.push(json!({"role": string(m.role), "label": string(m.label), "id": string(m.element_id)}));
                    }
                    cu_matches_destroy(matches);
                    Value::Array(found)
                }
                "observe" => {
                    let (options, render) = (json_c(arg(step, "options")), json_c(arg(step, "render")));
                    let mut observation = null_mut();
                    check(cu_observe(computer, ptr(&options), &mut observation))?;
                    let mut rendered = null_mut();
                    let status = cu_observation_render_json(observation, ptr(&render), &mut rendered);
                    if status != CU_OK {
                        cu_observation_destroy(observation);
                        check(status)?;
                    }
                    let out = json!({"text": take(rendered)["text"], "marks": Self::marks(observation)});
                    self.set_last(observation);
                    out
                }
                "click_mark" => {
                    let index = arg(step, "index").as_u64().unwrap() as u32;
                    check(cu_observation_click(computer, self.last, index))?;
                    Value::Null
                }
                "observer_new" => {
                    let options = json_c(arg(step, "options"));
                    let mut observer = null_mut();
                    check(cu_observer_create(ptr(&options), &mut observer))?;
                    cu_observer_destroy(self.observer);
                    self.observer = observer;
                    Value::Null
                }
                "observer_observe" => {
                    let render = json_c(arg(step, "render"));
                    let (mut turn, mut observation) = (null_mut(), null_mut());
                    check(cu_observer_observe(
                        self.observer,
                        computer,
                        ptr(&render),
                        &mut turn,
                        &mut observation,
                    ))?;
                    self.set_last(observation);
                    take(turn)
                }
                "observer_reset" => {
                    check(cu_observer_reset(self.observer))?;
                    Value::Null
                }
                "settle" => {
                    let options = json_c(arg(step, "options"));
                    let (mut report, mut frame) = (null_mut(), null_mut());
                    check(cu_settle(computer, ptr(&options), null(), &mut report, &mut frame))?;
                    assert!(!frame.is_null(), "a settle hands back the settled frame");
                    cu_frame_destroy(frame);
                    let r = take(report);
                    json!({"outcome": r["outcome"], "changed": r["changed"], "net_changed": r["net_changed"]})
                }
                "act_and_settle" => {
                    let options = json_c(arg(step, "options"));
                    let actions = c(&arg(step, "actions").to_string());
                    let mut report = null_mut();
                    check(cu_act_and_settle(
                        computer,
                        actions.as_ptr(),
                        ptr(&options),
                        null(),
                        &mut report,
                        null_mut(),
                    ))?;
                    let r = take(report);
                    json!({"effect": r["effect"], "performed": r["performed"]})
                }
                "wait_for" => {
                    let options = json_c(arg(step, "options"));
                    let condition = c(&arg(step, "condition").to_string());
                    let mut result = null_mut();
                    check(cu_wait_for(computer, condition.as_ptr(), ptr(&options), null(), &mut result))?;
                    json!({"value": take(result)["value"]})
                }
                "step" => {
                    let observer = if arg(step, "observer").as_bool().unwrap_or(false) {
                        self.observer.cast_const()
                    } else {
                        null()
                    };
                    let request = c(&arg(step, "request").to_string());
                    let (mut report, mut observation, mut frame) = (null_mut(), null_mut(), null_mut());
                    check(cu_step(
                        computer,
                        observer,
                        request.as_ptr(),
                        null(),
                        &mut report,
                        &mut observation,
                        &mut frame,
                    ))?;
                    cu_frame_destroy(frame);
                    let r = take(report);
                    assert_eq!(observation.is_null(), r["observation"].is_null());
                    self.set_last(observation);
                    let waited = match &r["waited"] {
                        Value::Null => Value::Null,
                        w => json!({"value": w["value"]}),
                    };
                    json!({"performed": r["performed"], "effect": r["effect"], "waited": waited, "observation": r["observation"]})
                }
                "capture" => {
                    let mut frame = null_mut();
                    check(cu_capture(computer, null(), &mut frame))?;
                    let mut info = std::mem::MaybeUninit::<cu_frame_info_t>::uninit();
                    check(cu_frame_info(frame, info.as_mut_ptr()))?;
                    let info = info.assume_init();
                    self.store(arg(step, "as"), frame);
                    json!({"width": info.width, "height": info.height})
                }
                "annotate" => {
                    let style = json_c(arg(step, "style"));
                    let marks = c(&arg(step, "marks").to_string());
                    let mut out = null_mut();
                    check(cu_frame_annotate(
                        self.frame(step, "frame"),
                        marks.as_ptr(),
                        ptr(&style),
                        &mut out,
                    ))?;
                    self.store(arg(step, "as"), out);
                    Value::Null
                }
                "annotate_observation" => {
                    let style = json_c(arg(step, "style"));
                    let mut out = null_mut();
                    check(cu_frame_annotate_observation(
                        self.frame(step, "frame"),
                        self.last,
                        ptr(&style),
                        &mut out,
                    ))?;
                    self.store(arg(step, "as"), out);
                    Value::Null
                }
                "hash" => {
                    let mut hash = 0u64;
                    check(cu_frame_content_hash(self.frame(step, "frame"), &mut hash))?;
                    json!(format!("{hash:016x}"))
                }
                "diff" => {
                    let options = json_c(arg(step, "options"));
                    let mut out = null_mut();
                    check(cu_frame_diff_json(
                        self.frame(step, "a"),
                        self.frame(step, "b"),
                        ptr(&options),
                        &mut out,
                    ))?;
                    take(out)
                }
                other => panic!("the C runner does not implement op {other:?}"),
            })
        }
    }
}

/// JSON equality with numbers compared by value, so `1` equals `1.0`.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

#[test]
fn the_c_abi_matches_the_conformance_vectors() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("conformance/vectors.json");
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(doc["version"], cu_bridge_version(), "vectors are for another bridge version");
    let mut failures = Vec::new();
    let mut steps = 0;
    for case in doc["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut state = Case::new();
        for (i, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            steps += 1;
            let outcome = state.run(step);
            let ok = match (&outcome, step.get("expect_error"), step.get("expect")) {
                (Err(Failed(code)), Some(want), _) => want == code,
                (Ok(_), None, None) => true,
                (Ok(value), None, Some(want)) => same(value, want),
                _ => false,
            };
            if !ok {
                failures.push(format!(
                    "{name} step {i} ({}): got {}",
                    step["op"],
                    match outcome {
                        Ok(v) => v.to_string(),
                        Err(Failed(code)) => format!("error {code}"),
                    }
                ));
            }
        }
    }
    assert!(steps > 150, "the vector file looks truncated ({steps} steps)");
    assert!(failures.is_empty(), "{} of {steps} steps differ:\n{}", failures.len(), failures.join("\n"));
}
