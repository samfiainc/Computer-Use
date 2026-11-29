//! Settle, wait-for, the stateful observer and the one-call step.
//!
//! All of it is `cu-bridge`, the JSON-in / JSON-out layer shared with the C and Python
//! bindings; nothing is re-implemented here. This module only moves values across N-API:
//!
//! * options arrive as JSON text with camelCase keys (the convention of this package) and are
//!   re-keyed to the toolkit's snake_case in [`value`] — snake_case keys pass through
//!   untouched, so both spellings work;
//! * reports go back as JSON text with camelCase keys, frames as `NativeFrame`, observations
//!   as `NativeObservation`;
//! * every blocking call takes an optional [`NativeCancel`], which JavaScript fires from an
//!   `AbortSignal` listener. Firing it ends the native work, not just the promise.

use std::sync::{Arc, Mutex, PoisonError};

use cu_bridge::Cancel;
use cu_core::{Action, Backend, Frame};
use cu_observe::ObserveOptions;
use napi_derive::napi;
use serde_json::Value;

use crate::computer::{camel, pack_observation, NativeComputer, NativeObservation, Task};
use crate::error::{invalid, to_napi, Result};
use crate::frame::NativeFrame;
use crate::json::snake_keys;
use crate::task::Job;

/// An options object sent as JSON text: `None` is "all defaults" (`null`), camelCase keys
/// become snake_case. Malformed or too deeply nested JSON is `invalid_argument`.
pub(crate) fn value(json: Option<&str>, what: &str) -> Result<Value> {
    match json {
        None => Ok(Value::Null),
        Some(text) => serde_json::from_str(&snake_keys(text)).map_err(|e| invalid(format!("{what}: {e}"))),
    }
}

fn actions(json: &str) -> Result<Vec<Action>> {
    serde_json::from_str(&snake_keys(json)).map_err(|e| invalid(format!("invalid actions: {e}")))
}

fn token(cancel: Option<&NativeCancel>) -> Option<Cancel> {
    cancel.map(|c| c.cancel.clone())
}

/// A cancellation token for one blocking call. Create one, pass it to the call, and
/// `cancel()` it from anywhere on the JavaScript thread: the native work stops within
/// milliseconds and the call fails with `cancelled`.
#[napi]
pub struct NativeCancel {
    pub(crate) cancel: Cancel,
}

#[napi]
impl NativeCancel {
    #[allow(clippy::new_without_default)]
    #[napi(catch_unwind, constructor)]
    pub fn new() -> Self {
        Self { cancel: Cancel::new() }
    }

    /// Cancel every call running under this token. Sticky; the first reason wins.
    #[napi(catch_unwind)]
    pub fn cancel(&self, reason: Option<String>) {
        self.cancel.cancel(reason.as_deref().unwrap_or(""));
    }

    #[napi(catch_unwind, getter)]
    pub fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}

/// The result of a bridge operation: a JSON report, the frame it captured (if any) and the
/// observation it made (if any).
#[napi]
pub struct NativeReport {
    json: String,
    frame: Option<Frame>,
    observation: Mutex<Option<NativeObservation>>,
}

impl NativeReport {
    fn new(
        report: &Value,
        frame: Option<Frame>,
        observation: Option<NativeObservation>,
    ) -> cu_core::Result<Self> {
        Ok(Self { json: camel(report)?, frame, observation: Mutex::new(observation) })
    }
}

#[napi]
impl NativeReport {
    /// The report, with camelCase keys.
    #[napi(catch_unwind, getter)]
    pub fn json(&self) -> &str {
        &self.json
    }

    /// The last frame the operation captured (the settled screen), if any.
    #[napi(catch_unwind)]
    pub fn frame(&self) -> Option<NativeFrame> {
        self.frame.clone().map(NativeFrame::from)
    }

    /// The observation, if one was made. Hands it over: a second call returns null.
    #[napi(catch_unwind)]
    pub fn observation(&self) -> Option<NativeObservation> {
        self.observation.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// Something asked of an observer between turns. It travels with the next turn issued and is
/// applied on that turn's thread, so the JavaScript thread never waits for a turn in flight.
enum Pending {
    Reset,
    Options(Value),
}

/// A stateful observer: mark numbers stay stable across turns and later turns render as
/// deltas. Bound to the computer that created it.
#[napi]
pub struct NativeObserver {
    backend: Backend,
    observer: Arc<cu_bridge::Observer>,
    pending: Mutex<Vec<Pending>>,
}

/// One turn's hold on an observer: the observer plus everything `reset()` and `setOptions()`
/// queued before the turn was issued.
struct ObserverTurn {
    observer: Arc<cu_bridge::Observer>,
    queued: Vec<Pending>,
}

impl ObserverTurn {
    /// Apply the queued operations in order and return the observer.
    fn ready(&mut self) -> &cu_bridge::Observer {
        for op in self.queued.drain(..) {
            match op {
                Pending::Reset => self.observer.reset(),
                // Validated when it was queued; a failure here could only repeat that.
                Pending::Options(options) => drop(self.observer.set_options(&options)),
            }
        }
        &self.observer
    }
}

impl NativeObserver {
    /// Start a turn: it takes over what was queued so far.
    fn turn(&self) -> ObserverTurn {
        let queued = std::mem::take(&mut *self.pending.lock().unwrap_or_else(PoisonError::into_inner));
        ObserverTurn { observer: Arc::clone(&self.observer), queued }
    }

    fn queue(&self, op: Pending) {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner).push(op);
    }
}

#[napi]
impl NativeObserver {
    /// Observe and render one turn. The report is `{text, tokens, full, turn, marks, delta}`;
    /// `observation()` is the full observation, rendered with the same options.
    #[napi(catch_unwind, ts_return_type = "Promise<NativeReport>")]
    pub fn observe(
        &self,
        render: Option<String>,
        cancel: Option<&NativeCancel>,
    ) -> napi::Result<Task<NativeReport>> {
        let render = value(render.as_deref(), "render options")?;
        let (backend, mut turn, cancel) = (self.backend.clone(), self.turn(), token(cancel));
        Ok(Job::spawn(move || {
            let mut work = || -> cu_core::Result<NativeReport> {
                let options = cu_bridge::render_options(&render)?;
                if let Some(cancel) = &cancel {
                    cancel.check()?;
                }
                let turn = turn.ready().observe(&backend, &render)?;
                let summary = turn.summary();
                let observation = pack_observation(turn.observation, &options, turn.frame, false)?;
                NativeReport::new(&summary, None, Some(observation))
            };
            work().map_err(to_napi)
        }))
    }

    /// Patch the observe options for later turns (numbering continues). Validated now,
    /// applied by the next turn issued.
    #[napi(catch_unwind)]
    pub fn set_options(&self, options: String) -> napi::Result<()> {
        let options = value(Some(&options), "observe options")?;
        cu_bridge::merge_options(ObserveOptions::default(), &options, "observe").map_err(to_napi)?;
        self.queue(Pending::Options(options));
        Ok(())
    }

    /// Forget everything: the next turn issued is a first turn and numbering starts over.
    #[napi(catch_unwind)]
    pub fn reset(&self) {
        self.queue(Pending::Reset);
    }
}

/// The render options of a step request: its `observe` object without the nested `options`.
fn step_render(request: &Value) -> Value {
    match request.get("observe") {
        Some(Value::Object(map)) => {
            let mut map = map.clone();
            map.remove("options");
            Value::Object(map)
        }
        _ => Value::Null,
    }
}

#[napi]
impl NativeComputer {
    /// Wait until the screen has been quiet. `options` is the settle options as JSON.
    #[napi(catch_unwind, ts_return_type = "Promise<NativeReport>")]
    pub fn settle(
        &self,
        options: Option<String>,
        cancel: Option<&NativeCancel>,
    ) -> napi::Result<Task<NativeReport>> {
        let options = value(options.as_deref(), "settle options")?;
        let cancel = token(cancel);
        Ok(self.job(move |b| {
            let settled = cu_bridge::settle(b, &options, cancel.as_ref())?;
            NativeReport::new(&settled.report, settled.frame, None)
        }))
    }

    /// Perform `actions` (a JSON array), then settle.
    #[napi(catch_unwind, ts_return_type = "Promise<NativeReport>")]
    pub fn act_and_settle(
        &self,
        actions_json: String,
        options: Option<String>,
        cancel: Option<&NativeCancel>,
    ) -> napi::Result<Task<NativeReport>> {
        let actions = actions(&actions_json)?;
        let options = value(options.as_deref(), "settle options")?;
        let cancel = token(cancel);
        Ok(self.job(move |b| {
            let settled = cu_bridge::act_and_settle(b, &actions, &options, cancel.as_ref())?;
            NativeReport::new(&settled.report, settled.frame, None)
        }))
    }

    /// Wait for a condition (JSON). Resolves to `{"elapsedMs":..,"polls":n,"value":..}`.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn wait_for(
        &self,
        condition: String,
        options: Option<String>,
        cancel: Option<&NativeCancel>,
    ) -> napi::Result<Task<String>> {
        let condition = value(Some(&condition), "condition")?;
        let options = value(options.as_deref(), "wait options")?;
        let cancel = token(cancel);
        Ok(self.job(move |b| camel(&cu_bridge::wait_for(b, &condition, &options, cancel.as_ref())?)))
    }

    /// Act, wait for the UI and observe in one call. `request` is the step request as JSON;
    /// with an `observer` the observation is one of its turns.
    #[napi(catch_unwind, ts_return_type = "Promise<NativeReport>")]
    pub fn step(
        &self,
        request: String,
        observer: Option<&NativeObserver>,
        cancel: Option<&NativeCancel>,
    ) -> napi::Result<Task<NativeReport>> {
        let request = value(Some(&request), "step")?;
        let mut observer = observer.map(NativeObserver::turn);
        let cancel = token(cancel);
        Ok(self.job(move |b| {
            let observer = observer.as_mut().map(ObserverTurn::ready);
            let out = cu_bridge::step(b, observer, &request, cancel.as_ref())?;
            let observation = match out.observation {
                Some(observation) => {
                    let render = cu_bridge::render_options(&step_render(&request))?;
                    Some(pack_observation(observation, &render, None, false)?)
                }
                None => None,
            };
            NativeReport::new(&out.report, out.frame, observation)
        }))
    }

    /// A stateful observer over this computer. `options` patches the observe options.
    #[napi(catch_unwind)]
    pub fn observer(&self, options: Option<String>) -> napi::Result<NativeObserver> {
        let options = value(options.as_deref(), "observe options")?;
        Ok(NativeObserver {
            backend: self.backend.clone(),
            observer: Arc::new(cu_bridge::Observer::new(&options).map_err(to_napi)?),
            pending: Mutex::new(Vec::new()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn options_accept_both_key_styles() {
        assert_eq!(value(None, "o").unwrap(), Value::Null);
        assert_eq!(
            value(Some(r#"{"quietMs":5,"max_wait_ms":9,"region":{"x":0}}"#), "o").unwrap(),
            json!({"quiet_ms": 5, "max_wait_ms": 9, "region": {"x": 0}})
        );
        assert!(value(Some("{"), "o").is_err());
        // serde_json refuses to recurse without bound.
        let deep = format!("{}1{}", "[".repeat(5000), "]".repeat(5000));
        assert!(value(Some(&deep), "o").is_err());
    }

    #[test]
    fn actions_are_the_toolkit_vocabulary() {
        let parsed = actions(r#"[{"type":"drag","path":[{"x":0,"y":0}],"durationMs":5}]"#).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(actions(r#"[{"type":"teleport"}]"#).is_err());
        assert!(actions(r#"{"type":"wait","ms":1}"#).is_err());
    }

    #[test]
    fn step_render_drops_the_nested_observe_options() {
        let request = json!({"observe": {"format": "compact", "options": {"ocr": "off"}}});
        assert_eq!(step_render(&request), json!({"format": "compact"}));
        assert_eq!(step_render(&json!({"observe": true})), Value::Null);
        assert_eq!(step_render(&json!({})), Value::Null);
    }

    #[test]
    fn queued_observer_operations_travel_with_the_next_turn_issued() {
        let mock = cu_core::mock::MockComputer::new();
        let native = NativeObserver {
            backend: mock.backend(),
            observer: Arc::new(cu_bridge::Observer::new(&json!({"ocr": "off"})).unwrap()),
            pending: Mutex::new(Vec::new()),
        };
        native.turn().ready().observe(&native.backend, &Value::Null).unwrap();
        let mut issued_before = native.turn();
        native.queue(Pending::Options(json!({"screenshot": true})));
        native.queue(Pending::Reset);
        // A turn issued before the reset does not perform it, whenever it runs.
        assert_eq!(issued_before.ready().observe(&native.backend, &Value::Null).unwrap().turn, 2);
        assert_eq!(native.observer.turns(), 2);
        let turn = native.turn().ready().observe(&native.backend, &Value::Null).unwrap();
        assert_eq!(turn.turn, 1);
        assert!(turn.frame.is_some(), "the queued options were applied");
        assert_eq!(native.turn().ready().observe(&native.backend, &Value::Null).unwrap().turn, 2);
    }

    /// `mock.canonicalEvents()` serializes the events directly instead of going through
    /// `cu_bridge::canonical_events`: the values are the same, but the bridge builds a
    /// `serde_json::Value`, whose objects come out with sorted keys (`data` before `event`),
    /// and the key order JavaScript sees was published before the bridge existed.
    #[test]
    fn canonical_events_equal_the_bridge_ones_by_value_but_keep_their_key_order() {
        use cu_core::{Action, Point};
        let mock = cu_core::mock::MockComputer::new();
        mock.backend().perform(&Action::click(Point::new(3.0, 4.0))).unwrap();
        mock.backend().perform(&Action::type_text("hi")).unwrap();
        let direct = crate::computer::to_json(&mock.events()).unwrap();
        let bridged = cu_bridge::canonical_events(&mock.events());
        assert_eq!(serde_json::from_str::<Value>(&direct).unwrap(), bridged);
        assert!(direct.starts_with(r#"[{"event":"mouse_move","data":"#), "{direct}");
    }
}
