//! The one-call agent step: act, wait for the UI to react, look.

use cu_core::{Action, Backend, Frame, Result};
use cu_observe::{Observation, ObserveOptions};
use serde_json::{json, Value};

use crate::observer::{render_options, Observer};
use crate::options::{merge_options, Opts};
use crate::wait::{act_and_settle, delay, wait_for, waiter};
use crate::{invalid, Cancel};

/// What [`step`] produced.
#[derive(Debug, Clone)]
pub struct StepOutput {
    /// `{"performed":n,"effect":..,"settle":{..}|null,"waited":{..}|null,
    /// "observation":{"text":..,"tokens":n,"full":bool,"turn":n,"marks":[..],"delta":..}|null}`.
    pub report: Value,
    /// The observation, when one was asked for.
    pub observation: Option<Observation>,
    /// The settled screen (or the observation's screenshot), when a frame was captured.
    pub frame: Option<Frame>,
}

/// Perform `actions`, wait for the UI, and observe — one call instead of three or more.
///
/// `request`:
///
/// ```json
/// {"actions": [{"type":"click","at":{"x":10,"y":20}}, {"type":"type_text","text":"hi"}],
///  "settle": true,
///  "wait_for": {"type":"element","selector":"button[title=\"Done\"]"},
///  "wait": {"timeout_ms": 2000},
///  "observe": {"format":"outline","token_budget":800,"options":{"ocr":"off"}}}
/// ```
///
/// * `actions` (default none) run in order; the first failure is returned as the error, with
///   earlier actions already performed.
/// * `settle`: `true` (default) settles after the actions with the after-action defaults,
///   an object gives settle options (see [`crate::settle`]), `false` skips it. When the
///   screen cannot be captured, a settle fails; pass `false` to act blind.
/// * `wait_for` / `wait`: an optional condition and its options (see [`crate::wait_for`]),
///   awaited after the settle. A timeout is an error.
/// * `observe`: `false` (default) or absent skips observing; `true` observes with defaults;
///   an object is render options plus an optional `options` object patching the observe
///   options. With an `observer`, the turn goes through it (stable marks, deltas, and its
///   own observe options — passing `options` as well is an error).
///
/// `effect` is `"no_change"`, `"settled"` or `"unsettled"` when a settle ran, otherwise
/// `"performed"`. A fired `cancel` is `Error::Cancelled` at whichever stage it lands.
pub fn step(
    backend: &Backend,
    observer: Option<&Observer>,
    request: &Value,
    cancel: Option<&Cancel>,
) -> Result<StepOutput> {
    if !request.is_object() {
        return Err(invalid("`step` must be a JSON object"));
    }
    let mut r = Opts::new(request, "step")?;
    let actions: Vec<Action> = r.parse("actions")?.unwrap_or_default();
    let settle = r.get("settle").cloned().unwrap_or(Value::Bool(true));
    let condition = r.get("wait_for").cloned();
    let wait = r.get("wait").cloned().unwrap_or(Value::Null);
    let observe = r.get("observe").cloned().unwrap_or(Value::Bool(false));
    r.finish()?;

    // Validate everything before the first action, so a typo costs no input.
    let settle_options = match &settle {
        Value::Bool(false) => None,
        Value::Bool(true) => Some(Value::Null),
        Value::Object(_) => {
            crate::wait::settle_options(&settle, true)?;
            Some(settle)
        }
        _ => return Err(invalid("`step.settle` must be true, false or an object of settle options")),
    };
    let observe_plan = match observe {
        Value::Bool(false) => None,
        Value::Bool(true) => Some((Value::Null, Value::Null)),
        Value::Object(mut map) => {
            let options = map.remove("options").unwrap_or(Value::Null);
            if observer.is_some() && !options.is_null() {
                return Err(invalid(
                    "`step.observe.options` cannot be combined with an observer; set the observer's options instead",
                ));
            }
            let render = Value::Object(map);
            render_options(&render)?;
            merge_options(ObserveOptions::default(), &options, "step.observe.options")?;
            Some((render, options))
        }
        _ => return Err(invalid("`step.observe` must be true, false or an object of render options")),
    };
    match &condition {
        Some(condition) => crate::wait::validate_wait(backend, condition, &wait)?,
        None => crate::wait::validate_wait_options(&wait)?,
    }
    if let Some(cancel) = cancel {
        cancel.check()?;
    }

    let mut report =
        json!({"performed": 0, "effect": "performed", "settle": null, "waited": null, "observation": null});
    let mut frame = None;
    match &settle_options {
        Some(options) => {
            let settled = act_and_settle(backend, &actions, options, cancel)?;
            report["performed"] = settled.report["performed"].clone();
            report["effect"] = settled.report["effect"].clone();
            report["settle"] = settled.report["settle"].clone();
            frame = settled.frame;
        }
        None => {
            let waiter = waiter(backend, cancel);
            for action in &actions {
                if let Some(cancel) = cancel {
                    cancel.check()?;
                }
                match action {
                    Action::Wait { ms } => {
                        delay(&waiter, std::time::Duration::from_millis(u64::from(*ms)))?;
                    }
                    other => backend.perform(other)?,
                }
            }
            report["performed"] = json!(actions.len());
        }
    }
    if let Some(condition) = &condition {
        report["waited"] = wait_for(backend, condition, &wait, cancel)?;
    }
    let mut observation = None;
    if let Some((render, options)) = observe_plan {
        if let Some(cancel) = cancel {
            cancel.check()?;
        }
        let turn = match observer {
            Some(observer) => observer.observe(backend, &render)?,
            None => Observer::new(&options)?.observe(backend, &render)?,
        };
        report["observation"] = turn.summary();
        if turn.frame.is_some() {
            frame = turn.frame;
        }
        observation = Some(turn.observation);
    }
    Ok(StepOutput { report, observation, frame })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;

    fn quick() -> Value {
        json!({"quiet_ms": 5, "max_wait_ms": 500, "reaction_window_ms": 0, "poll_ms": 1})
    }

    #[test]
    fn act_settle_wait_observe_in_one_call() {
        let mock = MockComputer::new();
        let out = step(
            &mock.backend(),
            None,
            &json!({
                "actions": [{"type": "click", "at": {"x": 340, "y": 415}}, {"type": "type_text", "text": "hi"}],
                "settle": quick(),
                "wait_for": {"type": "element", "selector": "button[title=\"OK\"]"},
                "wait": {"timeout_ms": 200},
                "observe": {"format": "outline", "options": {"ocr": "off"}},
            }),
            None,
        )
        .unwrap();
        assert_eq!(out.report["performed"], 2);
        assert_eq!(out.report["effect"], "no_change");
        assert_eq!(out.report["waited"]["polls"], 1);
        assert!(out.report["observation"]["text"].as_str().unwrap().contains("button \"OK\""));
        assert!(out.observation.is_some() && out.frame.is_some());
        assert_eq!(mock.events().len(), 4);
    }

    #[test]
    fn an_observer_keeps_turns_across_steps() {
        let mock = MockComputer::new();
        let backend = mock.backend();
        let observer = Observer::new(&json!({"ocr": "off"})).unwrap();
        let request = json!({"settle": false, "observe": true});
        let first = step(&backend, Some(&observer), &request, None).unwrap();
        let second = step(&backend, Some(&observer), &request, None).unwrap();
        assert_eq!(first.report["effect"], "performed");
        assert_eq!(first.report["observation"]["turn"], 1);
        assert_eq!(second.report["observation"]["turn"], 2);
        assert_eq!(first.report["observation"]["marks"], second.report["observation"]["marks"]);
    }

    #[test]
    fn everything_is_validated_before_the_first_action() {
        let mock = MockComputer::new();
        let backend = mock.backend();
        let action = json!([{"type": "type_text", "text": "x"}]);
        for bad in [
            json!({"actions": action, "settle": {"quiet": 1}}),
            json!({"actions": action, "settle": 3}),
            json!({"actions": action, "observe": {"format": "pdf"}}),
            json!({"actions": action, "observe": {"options": {"ocr": 1}}}),
            json!({"actions": action, "observ": true}),
            json!({"actions": action, "wait_for": {"type": "weather"}}),
            json!({"actions": action, "wait_for": {"type": "element", "selector": "button["}}),
            json!({"actions": action, "wait_for": {"type": "delay", "ms": 1}, "wait": {"timeout": 1}}),
            json!({"actions": action, "wait": {"timeout": 1}}),
            json!({"actions": action, "observe": {"formatt": "compact"}}),
            json!({"actions": action, "observe": {"options": {"ocrr": "off"}}}),
            json!({"actions": [{"type": "teleport"}]}),
            json!([]),
        ] {
            assert_eq!(step(&backend, None, &bad, None).unwrap_err().code(), "invalid_argument", "{bad}");
        }
        let observer = Observer::new(&Value::Null).unwrap();
        let both = json!({"actions": action, "observe": {"options": {"ocr": "off"}}});
        assert!(step(&backend, Some(&observer), &both, None).is_err());
        assert!(mock.events().is_empty());
    }

    #[test]
    fn a_failing_action_stops_the_step_and_a_cancel_stops_it_before_input() {
        let mock = MockComputer::new();
        let backend = mock.backend();
        let request = json!({"settle": false, "actions": [
            {"type": "type_text", "text": "a"},
            {"type": "press", "element": "no-such-element"},
            {"type": "type_text", "text": "b"},
        ]});
        assert!(step(&backend, None, &request, None).is_err());
        assert_eq!(mock.take_events().len(), 1);

        let cancel = Cancel::new();
        cancel.cancel("stop");
        assert_eq!(step(&backend, None, &request, Some(&cancel)).unwrap_err().code(), "cancelled");
        assert!(mock.events().is_empty());
    }
}
