//! The Rust reference for the cross-language conformance vectors in
//! `crates/cu-ffi/conformance/vectors.json` (format: `conformance/README.md`).
//!
//! It runs every case against `MockComputer` through `cu-core` and `cu-bridge` directly and
//! compares with the recorded expectations. The C, Python and Node runners replay the same
//! file through their own public APIs, so all four must agree.
//!
//! `CU_CONFORMANCE_BLESS=1 cargo test -p cu-bridge --test conformance` rewrites the
//! expectations from this implementation (review the diff before committing it).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use cu_bridge::{Observer, Turn};
use cu_core::mock::MockComputer;
use cu_core::{
    Action, Backend, Error, Frame, Key, KeyChord, Modifiers, MouseButton, Point, Result, TextRegion, Tree,
};
use cu_observe::{Observation, ObserveOptions};
use serde_json::{json, Value};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../conformance/vectors.json")
}

struct Case {
    mock: MockComputer,
    backend: Backend,
    observer: Option<Observer>,
    last: Option<Observation>,
    frames: HashMap<String, Frame>,
}

fn invalid(m: impl Into<String>) -> Error {
    Error::InvalidArgument(m.into())
}

fn arg<'a>(step: &'a Value, key: &str) -> &'a Value {
    step.get(key).unwrap_or(&Value::Null)
}

fn num(step: &Value, key: &str) -> f64 {
    arg(step, key).as_f64().unwrap_or(0.0)
}

fn text<'a>(step: &'a Value, key: &str) -> Result<&'a str> {
    arg(step, key).as_str().ok_or_else(|| invalid(format!("`{key}` must be a string")))
}

fn point(value: &Value) -> Result<Point> {
    match (value.get("x").and_then(Value::as_f64), value.get("y").and_then(Value::as_f64)) {
        (Some(x), Some(y)) => Ok(Point::new(x, y)),
        _ => Err(invalid("point must be {x, y}")),
    }
}

fn button(step: &Value) -> Result<MouseButton> {
    match arg(step, "button").as_str().unwrap_or("left") {
        "left" => Ok(MouseButton::Left),
        "right" => Ok(MouseButton::Right),
        "middle" => Ok(MouseButton::Middle),
        other => Err(invalid(format!("unknown button {other}"))),
    }
}

fn modifiers(step: &Value) -> Result<Modifiers> {
    let mut m = Modifiers::NONE;
    for name in arg(step, "modifiers").as_array().map(Vec::as_slice).unwrap_or_default() {
        match name.as_str() {
            Some("cmd") => m.cmd = true,
            Some("shift") => m.shift = true,
            Some("alt") => m.alt = true,
            Some("ctrl") => m.ctrl = true,
            Some("fn") => m.function = true,
            other => return Err(invalid(format!("unknown modifier {other:?}"))),
        }
    }
    Ok(m)
}

fn parse<T: serde::de::DeserializeOwned>(value: &Value, what: &str) -> Result<T> {
    serde_json::from_value(value.clone()).map_err(|e| invalid(format!("{what}: {e}")))
}

fn turn_summary(turn: &Turn) -> Value {
    turn.summary()
}

impl Case {
    fn new() -> Self {
        let mock = MockComputer::new();
        let backend = mock.backend();
        Case { mock, backend, observer: None, last: None, frames: HashMap::new() }
    }

    fn frame(&self, step: &Value, key: &str) -> Result<&Frame> {
        let name = text(step, key)?;
        self.frames.get(name).ok_or_else(|| invalid(format!("no frame named {name:?}")))
    }

    fn run(&mut self, step: &Value) -> Result<Value> {
        let input = &self.backend.input;
        let op = text(step, "op")?;
        Ok(match op {
            "perform" => {
                self.backend.perform(&parse::<Action>(arg(step, "action"), "action")?)?;
                Value::Null
            }
            "batch" => {
                let actions: Vec<Action> = parse(arg(step, "actions"), "actions")?;
                let stop = arg(step, "stop_on_error").as_bool().unwrap_or(true);
                let (mut steps, mut completed, mut failed) = (Vec::new(), 0, false);
                for action in &actions {
                    if stop && failed {
                        steps.push(json!({"status": "skipped"}));
                        continue;
                    }
                    match self.backend.perform(action) {
                        Ok(()) => {
                            completed += 1;
                            steps.push(json!({"status": "ok"}));
                        }
                        Err(e) => {
                            failed = true;
                            steps.push(json!({"status": "error", "code": e.code()}));
                        }
                    }
                }
                json!({"completed": completed, "steps": steps})
            }
            "click" => {
                let count = arg(step, "count").as_u64().unwrap_or(1);
                let count = u8::try_from(count)
                    .ok()
                    .filter(|c| (1..=3).contains(c))
                    .ok_or_else(|| invalid("count"))?;
                input.click(
                    Point::new(num(step, "x"), num(step, "y")),
                    button(step)?,
                    count,
                    modifiers(step)?,
                )?;
                Value::Null
            }
            "mouse_move" => {
                input.mouse_move(Point::new(num(step, "x"), num(step, "y")))?;
                Value::Null
            }
            "scroll" => {
                let at = match arg(step, "at") {
                    Value::Null => None,
                    at => Some(point(at)?),
                };
                input.scroll(at, num(step, "dx"), num(step, "dy"))?;
                Value::Null
            }
            "type_text" => {
                input.type_text(text(step, "text")?)?;
                Value::Null
            }
            "key" => {
                input.key_chord(text(step, "chord")?.parse::<KeyChord>()?)?;
                Value::Null
            }
            "key_down" => {
                input.key_down(text(step, "key")?.parse::<Key>()?, modifiers(step)?)?;
                Value::Null
            }
            "key_up" => {
                input.key_up(text(step, "key")?.parse::<Key>()?, modifiers(step)?)?;
                Value::Null
            }
            "drag" => {
                let path: Vec<Point> = arg(step, "path")
                    .as_array()
                    .ok_or_else(|| invalid("path"))?
                    .iter()
                    .map(point)
                    .collect::<Result<_>>()?;
                let ms = arg(step, "duration_ms").as_u64().unwrap_or(0);
                input.drag(&path, button(step)?, Duration::from_millis(ms))?;
                Value::Null
            }
            "release_all" => {
                input.release_all()?;
                Value::Null
            }
            "take_events" => cu_bridge::canonical_events(&self.mock.take_events()),
            "clear_events" => {
                self.mock.clear_events();
                Value::Null
            }
            "event_count" => json!(self.mock.events().len()),
            "release_all_count" => json!(self.mock.release_all_count()),
            "set_trusted" => {
                self.mock.set_trusted(arg(step, "trusted").as_bool().unwrap_or(true));
                Value::Null
            }
            "set_tree" => {
                self.mock.set_tree(parse::<Tree>(arg(step, "tree"), "tree")?);
                Value::Null
            }
            "set_text" => {
                self.mock.set_text(parse::<Vec<TextRegion>>(arg(step, "regions"), "regions")?);
                Value::Null
            }
            "query" => {
                let selector = cu_query::Selector::parse(text(step, "selector")?).map_err(Error::from)?;
                let tree = self.backend.accessibility.tree(&Default::default())?;
                let found: Vec<Value> = selector
                    .select_all(&tree)
                    .iter()
                    .map(|m| json!({"role": m.element.role, "label": m.element.label(), "id": m.element.id}))
                    .collect();
                Value::Array(found)
            }
            "observe" => {
                let options =
                    cu_bridge::merge_options(ObserveOptions::default(), arg(step, "options"), "options")?;
                let render = cu_bridge::render_options(arg(step, "render"))?;
                let obs = cu_observe::observe(&self.backend, &options);
                let marks: Vec<u32> = obs.marks.iter().map(|m| m.index).collect();
                let out = json!({"text": obs.render(&render).text, "marks": marks});
                self.last = Some(obs);
                out
            }
            "click_mark" => {
                let index = arg(step, "index")
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| invalid("index"))?;
                let obs = self.last.as_ref().ok_or_else(|| invalid("no observation yet"))?;
                let mark = obs.mark(index).ok_or_else(|| Error::NotFound(format!("no mark [{index}]")))?;
                let action =
                    mark.click_action().ok_or_else(|| Error::Unsupported("nothing to click".into()))?;
                self.backend.perform(&action)?;
                Value::Null
            }
            "observer_new" => {
                self.observer = Some(Observer::new(arg(step, "options"))?);
                Value::Null
            }
            "observer_observe" => {
                let observer = self.observer.as_ref().ok_or_else(|| invalid("no observer"))?;
                let turn = observer.observe(&self.backend, arg(step, "render"))?;
                let out = turn_summary(&turn);
                self.last = Some(turn.observation);
                out
            }
            "observer_reset" => {
                self.observer.as_ref().ok_or_else(|| invalid("no observer"))?.reset();
                Value::Null
            }
            "settle" => {
                let r = cu_bridge::settle(&self.backend, arg(step, "options"), None)?.report;
                json!({"outcome": r["outcome"], "changed": r["changed"], "net_changed": r["net_changed"]})
            }
            "act_and_settle" => {
                let actions: Vec<Action> = parse(arg(step, "actions"), "actions")?;
                let r =
                    cu_bridge::act_and_settle(&self.backend, &actions, arg(step, "options"), None)?.report;
                json!({"effect": r["effect"], "performed": r["performed"]})
            }
            "wait_for" => {
                let r =
                    cu_bridge::wait_for(&self.backend, arg(step, "condition"), arg(step, "options"), None)?;
                json!({"value": r["value"]})
            }
            "step" => {
                let observer = if arg(step, "observer").as_bool().unwrap_or(false) {
                    Some(self.observer.as_ref().ok_or_else(|| invalid("no observer"))?)
                } else {
                    None
                };
                let out = cu_bridge::step(&self.backend, observer, arg(step, "request"), None)?;
                let r = out.report;
                let waited = match &r["waited"] {
                    Value::Null => Value::Null,
                    w => json!({"value": w["value"]}),
                };
                if let Some(obs) = out.observation {
                    self.last = Some(obs);
                }
                json!({"performed": r["performed"], "effect": r["effect"], "waited": waited, "observation": r["observation"]})
            }
            "capture" => {
                let frame = self.backend.screenshot()?;
                let out = json!({"width": frame.width, "height": frame.height});
                self.frames.insert(text(step, "as")?.to_string(), frame);
                out
            }
            "annotate" => {
                let frame =
                    cu_bridge::annotate(self.frame(step, "frame")?, arg(step, "marks"), arg(step, "style"))?;
                self.frames.insert(text(step, "as")?.to_string(), frame);
                Value::Null
            }
            "annotate_observation" => {
                let obs = self.last.as_ref().ok_or_else(|| invalid("no observation yet"))?;
                let frame =
                    cu_bridge::annotate_observation(self.frame(step, "frame")?, obs, arg(step, "style"))?;
                self.frames.insert(text(step, "as")?.to_string(), frame);
                Value::Null
            }
            "hash" => json!(cu_bridge::content_hash_hex(self.frame(step, "frame")?)),
            "diff" => {
                cu_bridge::diff_frames(self.frame(step, "a")?, self.frame(step, "b")?, arg(step, "options"))?
            }
            other => return Err(invalid(format!("unknown op {other:?}"))),
        })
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
fn reference_implementation_matches_the_vectors() {
    let path = vectors_path();
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(doc["version"], cu_bridge::BRIDGE_VERSION);
    let bless = std::env::var_os("CU_CONFORMANCE_BLESS").is_some();
    let mut failures = Vec::new();
    let mut steps_run = 0;
    for case in doc["cases"].as_array_mut().unwrap() {
        let name = case["name"].as_str().unwrap().to_string();
        let mut state = Case::new();
        for (i, step) in case["steps"].as_array_mut().unwrap().iter_mut().enumerate() {
            steps_run += 1;
            let outcome = state.run(step);
            let map = step.as_object_mut().unwrap();
            if bless {
                map.remove("expect");
                map.remove("expect_error");
                match outcome {
                    Ok(Value::Null) => {}
                    Ok(value) => {
                        map.insert("expect".into(), value);
                    }
                    Err(e) => {
                        map.insert("expect_error".into(), json!(e.code()));
                    }
                }
                continue;
            }
            let op = map["op"].as_str().unwrap_or("?").to_string();
            match (outcome, map.get("expect_error"), map.get("expect")) {
                (Err(e), Some(code), _) if code == e.code() => {}
                (Ok(value), None, expect) if same(&value, expect.unwrap_or(&Value::Null)) => {}
                (outcome, code, expect) => failures.push(format!(
                    "{name} step {i} ({op}): got {}, expected {}",
                    match outcome {
                        Ok(v) => v.to_string(),
                        Err(e) => format!("error {} ({e})", e.code()),
                    },
                    code.map(|c| format!("error {c}"))
                        .or(expect.map(Value::to_string))
                        .unwrap_or("null".into()),
                )),
            }
        }
    }
    if bless {
        let mut text = serde_json::to_string_pretty(&doc).unwrap();
        text.push('\n');
        std::fs::write(&path, text).unwrap();
        return;
    }
    assert!(steps_run > 50, "the vector file looks truncated");
    assert!(failures.is_empty(), "{} mismatches:\n{}", failures.len(), failures.join("\n"));
}
