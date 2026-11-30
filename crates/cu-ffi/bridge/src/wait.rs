//! Settle, act-and-settle and condition waits, driven by JSON options.

use std::time::Duration;

use cu_core::{Action, Backend, ElementId, Error, Frame, Result, WindowId};
use cu_wait::{
    ActEffect, AppMatch, AppState, ElementMatcher, ElementState, PollPolicy, ScreenChangeProbe,
    SettleOptions, SettleOutcome, TextMatch, TextProbe, WaitOptions, Waited, Waiter, WindowMatch,
    WindowState,
};
use serde_json::{json, Value};

use crate::options::Opts;
use crate::{invalid, to_value, Cancel};

/// The JSON report of a settle or act-and-settle, plus the last frame it captured (the
/// settled screen, so the caller need not capture again).
#[derive(Debug, Clone)]
pub struct Settled {
    pub report: Value,
    pub frame: Option<Frame>,
}

pub(crate) fn waiter(backend: &Backend, cancel: Option<&Cancel>) -> Waiter {
    let waiter = Waiter::new(backend.clone());
    match cancel {
        Some(cancel) => waiter.with_abort(cancel.signal()),
        None => waiter,
    }
}

/// Settle options from JSON:
///
/// ```json
/// {"quiet_ms": 100, "min_wait_ms": 0, "max_wait_ms": 3000, "reaction_window_ms": 0,
///  "region": {"x": 0, "y": 0, "width": 100, "height": 100}, "crop_capture": true,
///  "capture": {"max_dimension": 640}, "poll_ms": 10,
///  "masks": [{"x": 0, "y": 0, "width": 10, "height": 10}], "ignore_area": 0, "noise": true}
/// ```
///
/// Every key is optional. `after_action` selects the 250 ms reaction window default.
pub(crate) fn settle_options(value: &Value, after_action: bool) -> Result<SettleOptions> {
    let mut o = Opts::new(value, "settle")?;
    let mut options = if after_action { SettleOptions::after_action() } else { SettleOptions::default() };
    if let Some(d) = o.duration("quiet_ms")? {
        options.quiet = d;
    }
    if let Some(d) = o.duration("min_wait_ms")? {
        options.min_wait = d;
    }
    if let Some(d) = o.duration("max_wait_ms")? {
        options.max_wait = d;
    }
    if let Some(d) = o.duration("reaction_window_ms")? {
        options.reaction_window = d;
    }
    options.region = o.rect("region")?;
    if let Some(capture) = o.parse("capture")? {
        options.capture = capture;
    }
    if let Some(crop) = o.bool("crop_capture")? {
        options.crop_capture = crop;
    }
    if let Some(poll) = o.duration("poll_ms")? {
        options.poll = PollPolicy::fixed(poll.max(Duration::from_millis(1)));
    }
    if let Some(masks) = o.rects("masks")? {
        options.tolerance.masks = masks;
    }
    if let Some(area) = o.non_negative("ignore_area")? {
        options.tolerance.ignore_area = area;
    }
    match o.bool("noise")? {
        Some(false) => options.tolerance.noise = None,
        Some(true) if options.tolerance.noise.is_none() => {
            options.tolerance.noise = Some(cu_wait::NoiseOptions::default());
        }
        _ => {}
    }
    o.finish()?;
    Ok(options)
}

/// Wait until the screen has been quiet for `quiet_ms`.
///
/// The report is `{"outcome":"stable"|"timeout","elapsed_ms":..,"changed":..,"net_changed":..,
/// "changed_bounds":..,"changed_rects":[..],"changed_fraction":..,"noise_rects":[..],
/// "samples":..,...}`. Running out of `max_wait_ms` is not an error (`outcome` says so);
/// a fired `cancel` is [`Error::Cancelled`]. Needs screen capture.
pub fn settle(backend: &Backend, options: &Value, cancel: Option<&Cancel>) -> Result<Settled> {
    let options = settle_options(options, false)?;
    let report = waiter(backend, cancel).settle(&options)?;
    if report.outcome == SettleOutcome::Cancelled {
        return Err(cancelled(cancel, "settle"));
    }
    Ok(Settled { report: to_value(&report)?, frame: report.frame })
}

/// Perform `actions`, then settle (with a 250 ms reaction window unless overridden).
///
/// The report is `{"effect":"no_change"|"settled"|"unsettled","performed":n,"action_ms":..,
/// "elapsed_ms":..,"settle":{...}}`. An action that fails returns its error (earlier actions
/// were performed); a fired `cancel` is [`Error::Cancelled`] and its message says how many
/// actions had run. `{"type":"wait"}` actions inside the batch are interruptible.
pub fn act_and_settle(
    backend: &Backend,
    actions: &[Action],
    options: &Value,
    cancel: Option<&Cancel>,
) -> Result<Settled> {
    let options = settle_options(options, true)?;
    let report = waiter(backend, cancel).act_and_settle(actions, &options)?;
    let settle_cancelled = report.settle.as_ref().is_some_and(|s| s.outcome == SettleOutcome::Cancelled);
    if report.effect == ActEffect::Cancelled || settle_cancelled {
        let base = cancelled(cancel, "act_and_settle");
        return Err(Error::Cancelled(format!(
            "{} (after {} of {} actions)",
            cancel_reason(&base),
            report.performed,
            actions.len()
        )));
    }
    let frame = report.settle.as_ref().and_then(|s| s.frame.clone());
    Ok(Settled { report: to_value(&report)?, frame })
}

fn cancel_reason(e: &Error) -> String {
    match e {
        Error::Cancelled(reason) => reason.clone(),
        other => other.to_string(),
    }
}

pub(crate) fn cancelled(cancel: Option<&Cancel>, what: &str) -> Error {
    match cancel.map(Cancel::check) {
        Some(Err(e)) => e,
        _ => Error::Cancelled(format!("{what} aborted")),
    }
}

fn text_match(value: &Value, key: &str) -> Result<TextMatch> {
    let bad = || {
        invalid(format!(
            "`condition.{key}` must be a string (case-insensitive containment) or one of \
             {{\"exact\": s}}, {{\"contains\": s}}, {{\"contains_ignore_case\": s}}"
        ))
    };
    match value {
        Value::String(s) => Ok(TextMatch::contains_ignore_case(s.as_str())),
        Value::Object(map) if map.len() == 1 => {
            let (kind, text) = map.iter().next().ok_or_else(bad)?;
            let text = text.as_str().ok_or_else(bad)?;
            match kind.as_str() {
                "exact" => Ok(TextMatch::exact(text)),
                "contains" => Ok(TextMatch::contains(text)),
                "contains_ignore_case" => Ok(TextMatch::contains_ignore_case(text)),
                _ => Err(bad()),
            }
        }
        _ => Err(bad()),
    }
}

fn pid(o: &mut Opts<'_>) -> Result<Option<i32>> {
    match o.get("pid") {
        None => Ok(None),
        Some(v) => v
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| invalid("`condition.pid` must be a 32-bit integer")),
    }
}

fn waited<T: serde::Serialize>(w: Waited<T>) -> Result<Value> {
    Ok(json!({
        "elapsed_ms": w.elapsed.as_secs_f64() * 1e3,
        "polls": w.polls,
        "value": to_value(&w.value)?,
    }))
}

fn wait_options(value: &Value) -> Result<WaitOptions> {
    let mut o = Opts::new(value, "wait")?;
    let mut options = WaitOptions::timeout(o.duration("timeout_ms")?.unwrap_or(Duration::from_secs(5)));
    if let Some(poll) = o.duration("poll_ms")? {
        options.poll = PollPolicy::fixed(poll.max(Duration::from_millis(1)));
    }
    o.finish()?;
    Ok(options)
}

/// Wait for a condition, with a deadline and cancellation.
///
/// `condition` is one of:
///
/// ```json
/// {"type":"element","selector":"button[title=\"OK\"]","state":"enabled"}
/// {"type":"element","id":"<element id>","state":"gone"}
/// {"type":"element","role":"AXButton","title":"OK"}
/// {"type":"element","label":"Name","state":"value","value":{"contains":"sam"}}
/// {"type":"window","title":"Save","app":"TextEdit","state":"exists"}
/// {"type":"app","name":"TextEdit","state":"frontmost"}
/// {"type":"text","text":"Submit","region":{...},"gone":false,"min_confidence":0.3}
/// {"type":"screen_change","region":{...},"min_area":0}
/// {"type":"focus_change"}
/// {"type":"delay","ms":250}
/// ```
///
/// Element states: `exists` (default), `gone`, `enabled`, `disabled`, `focused`, `value`.
/// Window states: `exists`, `gone`, `frontmost`. App states: `running`, `gone`, `frontmost`.
/// A text matcher is a string (case-insensitive containment) or `{"exact"|"contains"|
/// "contains_ignore_case": s}`.
///
/// `options` is `{"timeout_ms": 5000, "poll_ms": <fixed interval>}`. The result is
/// `{"elapsed_ms":..,"polls":n,"value":..}` where `value` is the matched element / window /
/// app / text region, the changed rectangles for `screen_change`, the newly focused element
/// for `focus_change`, and `null` for `gone` states and `delay`.
///
/// Errors: [`Error::Timeout`] when the deadline passes, [`Error::Cancelled`] when `cancel`
/// fires, [`Error::InvalidArgument`] for a malformed condition (before any waiting).
pub fn wait_for(
    backend: &Backend,
    condition: &Value,
    options: &Value,
    cancel: Option<&Cancel>,
) -> Result<Value> {
    wait_impl(backend, condition, options, cancel, false)
}

/// Check a condition and its options without waiting, so callers can reject a malformed
/// request before they act.
pub(crate) fn validate_wait(backend: &Backend, condition: &Value, options: &Value) -> Result<()> {
    wait_impl(backend, condition, options, None, true).map(|_| ())
}

pub(crate) fn validate_wait_options(options: &Value) -> Result<()> {
    wait_options(options).map(|_| ())
}

fn wait_impl(
    backend: &Backend,
    condition: &Value,
    options: &Value,
    cancel: Option<&Cancel>,
    validate_only: bool,
) -> Result<Value> {
    let options = wait_options(options)?;
    if !condition.is_object() {
        return Err(invalid("`condition` must be a JSON object with a `type`"));
    }
    let mut c = Opts::new(condition, "condition")?;
    let kind = c.str("type")?.ok_or_else(|| invalid("`condition.type` is required"))?;
    let waiter = waiter(backend, cancel);
    match kind {
        "element" => {
            let selector = c.str("selector")?;
            let id = c.str("id")?;
            let role = c.str("role")?;
            let title = c.str("title")?;
            let label = c.str("label")?;
            let matcher = match (selector, id, role, title, label) {
                (Some(s), None, None, None, None) => ElementMatcher::selector(s)?,
                (None, Some(id), None, None, None) if !id.is_empty() => ElementMatcher::id(ElementId::new(id)),
                (None, None, Some(role), Some(title), None) => ElementMatcher::role_title(role, title),
                (None, None, None, None, Some(label)) => ElementMatcher::label(label),
                _ => {
                    return Err(invalid(
                        "an element condition needs exactly one of `selector`, `id`, `role` + `title`, or `label`",
                    ))
                }
            };
            let value = c.get("value");
            let state = match c.str("state")?.unwrap_or("exists") {
                "exists" => ElementState::Exists,
                "gone" => ElementState::Gone,
                "enabled" => ElementState::Enabled,
                "disabled" => ElementState::Disabled,
                "focused" => ElementState::Focused,
                "value" => ElementState::Value(text_match(
                    value.ok_or_else(|| invalid("element state `value` needs a `value` matcher"))?,
                    "value",
                )?),
                other => return Err(invalid(format!("unknown element state {other:?}"))),
            };
            if value.is_some() && !matches!(state, ElementState::Value(_)) {
                return Err(invalid("`condition.value` only applies to element state `value`"));
            }
            c.finish()?;
            if validate_only {
                return Ok(Value::Null);
            }
            waited(waiter.wait_for_element(matcher, state, &options)?)
        }
        "window" => {
            let mut matcher = WindowMatch::any();
            if let Some(title) = c.get("title") {
                matcher.title = Some(text_match(title, "title")?);
            }
            matcher.app = c.str("app")?.map(str::to_string);
            matcher.pid = pid(&mut c)?;
            matcher.id = c.u32("id")?.map(WindowId);
            matcher.include_offscreen = c.bool("include_offscreen")?.unwrap_or(false);
            let state = match c.str("state")?.unwrap_or("exists") {
                "exists" => WindowState::Exists,
                "gone" => WindowState::Gone,
                "frontmost" => WindowState::Frontmost,
                other => return Err(invalid(format!("unknown window state {other:?}"))),
            };
            c.finish()?;
            if validate_only {
                return Ok(Value::Null);
            }
            waited(waiter.wait_for_window(matcher, state, &options)?)
        }
        "app" => {
            let matcher = match (c.str("name")?, c.str("bundle_id")?, pid(&mut c)?) {
                (Some(name), None, None) => AppMatch::named(name),
                (None, Some(bundle), None) => AppMatch::BundleId(bundle.to_string()),
                (None, None, Some(pid)) => AppMatch::Pid(pid),
                _ => return Err(invalid("an app condition needs exactly one of `name`, `bundle_id` or `pid`")),
            };
            let state = match c.str("state")?.unwrap_or("running") {
                "running" => AppState::Running,
                "gone" => AppState::Gone,
                "frontmost" => AppState::Frontmost,
                other => return Err(invalid(format!("unknown app state {other:?}"))),
            };
            c.finish()?;
            if validate_only {
                return Ok(Value::Null);
            }
            waited(waiter.wait_for_app(matcher, state, &options)?)
        }
        "text" => {
            let text = text_match(
                c.get("text").ok_or_else(|| invalid("a text condition needs `text`"))?,
                "text",
            )?;
            let region = c.rect("region")?;
            let gone = c.bool("gone")?.unwrap_or(false);
            let min_confidence = c.f64("min_confidence")?.unwrap_or(0.0) as f32;
            c.finish()?;
            if validate_only {
                return Ok(Value::Null);
            }
            let mut probe = TextProbe::new(text, region);
            probe.min_confidence = min_confidence;
            if gone {
                let w = waiter.wait_for(probe.gone(), &options)?;
                waited(Waited { value: Value::Null, elapsed: w.elapsed, polls: w.polls })
            } else {
                // The probe yields every matching region; report the first, as
                // `Waiter::wait_for_text` does.
                let w = waiter.wait_for(probe, &options)?;
                let first = w.value.into_iter().next();
                waited(Waited { value: first, elapsed: w.elapsed, polls: w.polls })
            }
        }
        "screen_change" => {
            let mut probe = ScreenChangeProbe::new(c.rect("region")?);
            if let Some(area) = c.non_negative("min_area")? {
                probe.min_area = area;
            }
            if let Some(masks) = c.rects("masks")? {
                probe.masks = masks;
            }
            c.finish()?;
            if validate_only {
                return Ok(Value::Null);
            }
            waited(waiter.wait_for(probe, &options)?)
        }
        "focus_change" => {
            c.finish()?;
            if validate_only {
                return Ok(Value::Null);
            }
            waited(waiter.wait_for_focus_change(&options)?)
        }
        "delay" => {
            let ms = c.duration("ms")?.ok_or_else(|| invalid("a delay condition needs `ms`"))?;
            c.finish()?;
            if validate_only {
                return Ok(Value::Null);
            }
            delay(&waiter, ms).map(|elapsed| {
                json!({"elapsed_ms": elapsed.as_secs_f64() * 1e3, "polls": 0, "value": null})
            })
        }
        other => Err(invalid(format!(
            "unknown condition type {other:?} (element, window, app, text, screen_change, focus_change, delay)"
        ))),
    }
}

/// A cancellable sleep on the waiter's clock.
pub(crate) fn delay(waiter: &Waiter, duration: Duration) -> Result<Duration> {
    let never = |_: &Backend| -> Result<Option<()>> { Ok(None) };
    let options =
        WaitOptions { timeout: duration, poll: PollPolicy::fixed(duration.max(Duration::from_millis(1))) };
    match waiter.wait_until("delay", never, &options) {
        Err(Error::Timeout(elapsed, _)) => Ok(elapsed),
        Err(e) => Err(e),
        Ok(w) => Ok(w.elapsed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_core::Point;
    use std::time::Instant;

    fn quick() -> Value {
        json!({"quiet_ms": 5, "max_wait_ms": 500, "reaction_window_ms": 0, "poll_ms": 1})
    }

    #[test]
    fn settle_on_a_still_screen_is_stable_and_returns_the_frame() {
        let mock = MockComputer::new();
        let settled = settle(&mock.backend(), &quick(), None).unwrap();
        assert_eq!(settled.report["outcome"], "stable");
        assert_eq!(settled.report["changed"], false);
        assert!(settled.report["elapsed_ms"].is_number());
        assert!(settled.frame.is_some());
        assert!(mock.events().is_empty());
    }

    #[test]
    fn act_and_settle_performs_then_reports_no_change() {
        let mock = MockComputer::new();
        let actions = [Action::click(Point::new(10.0, 20.0)), Action::type_text("hi")];
        let settled = act_and_settle(&mock.backend(), &actions, &quick(), None).unwrap();
        assert_eq!(settled.report["effect"], "no_change");
        assert_eq!(settled.report["performed"], 2);
        assert_eq!(mock.events().len(), 4);
    }

    #[test]
    fn bad_options_fail_before_any_input() {
        let mock = MockComputer::new();
        let actions = [Action::click(Point::new(1.0, 1.0))];
        for bad in [json!({"quiet": 5}), json!({"quiet_ms": -1}), json!({"region": {"x": 0}}), json!(7)] {
            let e = act_and_settle(&mock.backend(), &actions, &bad, None).unwrap_err();
            assert_eq!(e.code(), "invalid_argument", "{bad}");
        }
        assert!(mock.events().is_empty());
    }

    #[test]
    fn conditions_resolve_against_the_mock() {
        let mock = MockComputer::new();
        let backend = mock.backend();
        let opts = json!({"timeout_ms": 200, "poll_ms": 1});
        let ok = wait_for(
            &backend,
            &json!({"type": "element", "selector": "button[title=\"OK\"]", "state": "enabled"}),
            &opts,
            None,
        )
        .unwrap();
        assert_eq!(ok["polls"], 1);
        assert_eq!(ok["value"]["role"], "AXButton");
        let by_role =
            wait_for(&backend, &json!({"type": "element", "role": "AXButton", "title": "OK"}), &opts, None)
                .unwrap();
        assert_eq!(by_role["value"]["title"], "OK");
        let window = wait_for(&backend, &json!({"type": "window", "title": "mock"}), &opts, None).unwrap();
        assert!(window["value"]["title"].as_str().unwrap().to_lowercase().contains("mock"));
        let app =
            wait_for(&backend, &json!({"type": "app", "name": "MockApp", "state": "frontmost"}), &opts, None)
                .unwrap();
        assert_eq!(app["value"]["name"], "MockApp");
        let gone = wait_for(
            &backend,
            &json!({"type": "element", "selector": "slider", "state": "gone"}),
            &opts,
            None,
        )
        .unwrap();
        assert!(gone["value"].is_null());
        let delay = wait_for(&backend, &json!({"type": "delay", "ms": 5}), &Value::Null, None).unwrap();
        assert!(delay["elapsed_ms"].as_f64().unwrap() >= 4.0);
    }

    #[test]
    fn timeouts_and_malformed_conditions() {
        let backend = MockComputer::new().backend();
        let opts = json!({"timeout_ms": 20, "poll_ms": 1});
        let e =
            wait_for(&backend, &json!({"type": "element", "selector": "slider"}), &opts, None).unwrap_err();
        assert_eq!(e.code(), "timeout");
        for bad in [
            json!({"type": "element"}),
            json!({"type": "element", "selector": "button", "id": "x"}),
            json!({"type": "element", "selector": "button[", "state": "exists"}),
            json!({"type": "element", "selector": "button", "state": "sleepy"}),
            json!({"type": "element", "selector": "button", "bogus": 1}),
            json!({"type": "element", "selector": "button", "state": "enabled", "value": "x"}),
            json!({"type": "window", "title": 3}),
            json!({"type": "app"}),
            json!({"type": "text"}),
            json!({"type": "delay"}),
            json!({"type": "nope"}),
            json!({}),
            json!("element"),
        ] {
            let e = wait_for(&backend, &bad, &opts, None).unwrap_err();
            assert_eq!(e.code(), "invalid_argument", "{bad}: {e}");
        }
        assert_eq!(
            wait_for(&backend, &json!({"type": "focus_change"}), &json!({"timeout": 1}), None)
                .unwrap_err()
                .code(),
            "invalid_argument"
        );
    }

    #[test]
    fn cancel_ends_a_wait_promptly_with_cancelled() {
        let backend = MockComputer::new().backend();
        let cancel = Cancel::new();
        let remote = cancel.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            remote.cancel("stop pressed");
        });
        let start = Instant::now();
        let e = wait_for(&backend, &json!({"type": "delay", "ms": 60_000}), &Value::Null, Some(&cancel))
            .unwrap_err();
        thread.join().unwrap();
        assert_eq!(e.code(), "cancelled");
        assert!(e.to_string().contains("stop pressed"), "{e}");
        assert!(start.elapsed() < Duration::from_secs(5));

        // Already cancelled: nothing is performed.
        let mock = MockComputer::new();
        let e =
            act_and_settle(&mock.backend(), &[Action::type_text("x")], &quick(), Some(&cancel)).unwrap_err();
        assert_eq!(e.code(), "cancelled");
        assert!(mock.events().is_empty());
        assert_eq!(settle(&mock.backend(), &quick(), Some(&cancel)).unwrap_err().code(), "cancelled");
    }
}
