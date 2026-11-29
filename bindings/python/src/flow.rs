//! The blocking helpers built on `cu-bridge`: settle, act-and-settle, wait-for, step, the
//! stateful observer and daemon subscriptions. All of them release the GIL, and the waits are
//! cancellable (see `cancel.rs`).

use cu_core::Action;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use serde_json::{json, Map, Value};

use crate::cancel::{run_cancellable, CancelToken};
use crate::computer::{check_action, Computer};
use crate::convert::{from_py, type_name};
use crate::element::Element;
use crate::errors::{invalid, to_py_err};
use crate::json::{json_from, ms_from_seconds, options_from};
use crate::observe::Observation;
use crate::observer::{remember, Observer};
use crate::report;
use crate::subscription::Subscription;

/// One action dict or a list / tuple of them, validated like `Computer.perform`.
fn actions_from(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<Action>> {
    let Some(obj) = obj.filter(|o| !o.is_none()) else {
        return Ok(Vec::new());
    };
    let actions: Vec<Action> = if obj.cast::<PyList>().is_ok() || obj.cast::<PyTuple>().is_ok() {
        from_py(obj)?
    } else {
        vec![from_py(obj)?]
    };
    actions.iter().try_for_each(check_action)?;
    Ok(actions)
}

fn actions_value(actions: &[Action]) -> PyResult<Value> {
    serde_json::to_value(actions).map_err(|e| invalid(e.to_string()))
}

/// Accept `(x, y, width, height)` sequences where the bridge wants `{x, y, width, height}`.
fn rect_object(value: &mut Value) {
    if let Value::Array(parts) = value {
        if let [x, y, width, height] = parts.as_slice() {
            if parts.iter().all(Value::is_number) {
                *value = json!({"x": x, "y": y, "width": width, "height": height});
            }
        }
    }
}

/// Settle options: `region` and `masks` may use rectangle tuples.
fn settle_options(mut value: Value) -> Value {
    if let Value::Object(map) = &mut value {
        if let Some(region) = map.get_mut("region") {
            rect_object(region);
        }
        if let Some(Value::Array(masks)) = map.get_mut("masks") {
            masks.iter_mut().for_each(rect_object);
        }
    }
    value
}

/// `{"timeout_ms", "poll_ms"}` from an optional raw dict plus `timeout=` / `poll=` in seconds.
fn wait_options(
    options: Option<&Bound<'_, PyAny>>,
    timeout: Option<f64>,
    poll: Option<f64>,
) -> PyResult<Value> {
    let mut value = options_from(options, None)?;
    if timeout.is_none() && poll.is_none() {
        return Ok(value);
    }
    if value.is_null() {
        value = Value::Object(Map::new());
    }
    let Value::Object(map) = &mut value else {
        return Err(invalid("`options` must be a dict"));
    };
    if let Some(timeout) = timeout {
        map.insert("timeout_ms".into(), ms_from_seconds(timeout, "timeout")?);
    }
    if let Some(poll) = poll {
        map.insert("poll_ms".into(), ms_from_seconds(poll, "poll")?);
    }
    Ok(value)
}

/// A text matcher: the string itself (case-insensitive containment) or `{"exact": text}`.
fn text_matcher(text: &Bound<'_, PyAny>, exact: bool) -> PyResult<Value> {
    match text.cast::<PyString>() {
        Ok(s) if exact => Ok(json!({"exact": s.to_str()?})),
        // A str, or a ready-made matcher dict such as {"contains": "x"}.
        _ => json_from(text),
    }
}

fn set(map: &mut Map<String, Value>, key: &str, value: Option<Value>) {
    if let Some(value) = value.filter(|v| !v.is_null()) {
        map.insert(key.to_owned(), value);
    }
}

type Token<'a, 'py> = Option<&'a Bound<'py, CancelToken>>;

impl Computer {
    pub(crate) fn settle_impl<'py>(
        &self,
        py: Python<'py>,
        options: Option<&Bound<'py, PyAny>>,
        kwargs: Option<&Bound<'py, PyDict>>,
        cancel: Token<'_, 'py>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = settle_options(options_from(options, kwargs)?);
        let backend = self.backend();
        let settled =
            run_cancellable(py, cancel.map(Bound::get), |c| cu_bridge::settle(backend, &options, Some(c)))?;
        report::build(py, "SettleReport", &settled.report, settled.frame, None)
    }

    pub(crate) fn act_and_settle_impl<'py>(
        &self,
        py: Python<'py>,
        actions: &Bound<'py, PyAny>,
        options: Option<&Bound<'py, PyAny>>,
        kwargs: Option<&Bound<'py, PyDict>>,
        cancel: Token<'_, 'py>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let actions = actions_from(Some(actions))?;
        let options = settle_options(options_from(options, kwargs)?);
        let backend = self.backend();
        let settled = run_cancellable(py, cancel.map(Bound::get), |c| {
            cu_bridge::act_and_settle(backend, &actions, &options, Some(c))
        })?;
        report::build(py, "SettleReport", &settled.report, settled.frame, None)
    }

    fn wait_value<'py>(
        &self,
        py: Python<'py>,
        condition: Value,
        options: Value,
        cancel: Token<'_, 'py>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let backend = self.backend();
        let waited = run_cancellable(py, cancel.map(Bound::get), |c| {
            cu_bridge::wait_for(backend, &condition, &options, Some(c))
        })?;
        report::build(py, "WaitReport", &waited, None, None)
    }

    pub(crate) fn wait_for_impl<'py>(
        &self,
        py: Python<'py>,
        condition: &Bound<'py, PyAny>,
        timeout: Option<f64>,
        poll: Option<f64>,
        options: Option<&Bound<'py, PyAny>>,
        cancel: Token<'_, 'py>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut condition = json_from(condition)?;
        if let Value::Object(map) = &mut condition {
            if let Some(region) = map.get_mut("region") {
                rect_object(region);
            }
        }
        self.wait_value(py, condition, wait_options(options, timeout, poll)?, cancel)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn wait_for_element_impl<'py>(
        &self,
        py: Python<'py>,
        target: &Bound<'py, PyAny>,
        state: &str,
        value: Option<&Bound<'py, PyAny>>,
        timeout: Option<f64>,
        poll: Option<f64>,
        cancel: Token<'_, 'py>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut condition = Map::new();
        condition.insert("type".into(), json!("element"));
        if let Ok(element) = target.cast::<Element>() {
            let element = element.get().get();
            let id = element
                .id
                .as_ref()
                .ok_or_else(|| invalid(format!("{} has no accessibility handle", element.role)))?;
            condition.insert("id".into(), json!(id.as_str()));
        } else if let Ok(selector) = target.cast::<PyString>() {
            condition.insert("selector".into(), json!(selector.to_str()?));
        } else {
            return Err(invalid(format!("expected a selector or an Element, got {}", type_name(target))));
        }
        condition.insert("state".into(), json!(state));
        if let Some(value) = value.filter(|v| !v.is_none()) {
            condition.insert("value".into(), text_matcher(value, false)?);
        }
        self.wait_value(py, Value::Object(condition), wait_options(None, timeout, poll)?, cancel)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn wait_for_text_impl<'py>(
        &self,
        py: Python<'py>,
        text: &Bound<'py, PyAny>,
        region: Option<&Bound<'py, PyAny>>,
        gone: bool,
        exact: bool,
        min_confidence: Option<f64>,
        timeout: Option<f64>,
        poll: Option<f64>,
        cancel: Token<'_, 'py>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut condition = Map::new();
        condition.insert("type".into(), json!("text"));
        condition.insert("text".into(), text_matcher(text, exact)?);
        if let Some(region) = region.filter(|r| !r.is_none()) {
            let r = crate::convert::rect_from(region)?;
            condition
                .insert("region".into(), json!({"x": r.x, "y": r.y, "width": r.width, "height": r.height}));
        }
        if gone {
            condition.insert("gone".into(), json!(true));
        }
        if let Some(confidence) = min_confidence {
            if !confidence.is_finite() {
                return Err(invalid("min_confidence must be a finite number"));
            }
            condition.insert("min_confidence".into(), json!(confidence));
        }
        self.wait_value(py, Value::Object(condition), wait_options(None, timeout, poll)?, cancel)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn wait_for_window_impl<'py>(
        &self,
        py: Python<'py>,
        title: Option<&Bound<'py, PyAny>>,
        app: Option<&str>,
        state: &str,
        exact: bool,
        timeout: Option<f64>,
        poll: Option<f64>,
        cancel: Token<'_, 'py>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut condition = Map::new();
        condition.insert("type".into(), json!("window"));
        if let Some(title) = title.filter(|t| !t.is_none()) {
            condition.insert("title".into(), text_matcher(title, exact)?);
        }
        set(&mut condition, "app", app.map(|a| json!(a)));
        condition.insert("state".into(), json!(state));
        self.wait_value(py, Value::Object(condition), wait_options(None, timeout, poll)?, cancel)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn step_impl<'py>(
        &self,
        py: Python<'py>,
        actions: Option<&Bound<'py, PyAny>>,
        settle: Option<&Bound<'py, PyAny>>,
        wait_for: Option<&Bound<'py, PyAny>>,
        wait: Option<&Bound<'py, PyAny>>,
        observe: Option<&Bound<'py, PyAny>>,
        observer: Option<&Bound<'py, Observer>>,
        cancel: Token<'_, 'py>,
        request: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let given = |o: Option<&Bound<'py, PyAny>>| o.is_some_and(|o| !o.is_none());
        let request = match request.filter(|r| !r.is_none()) {
            Some(request) => {
                if [actions, settle, wait_for, wait, observe].into_iter().any(given) {
                    return Err(invalid(
                        "pass either `request` or actions / settle / wait_for / wait / observe, not both",
                    ));
                }
                let request = json_from(request)?;
                // Same coordinate checks as the keyword form; a malformed list is the
                // bridge's to report.
                if let Some(actions) = request.get("actions") {
                    if let Ok(actions) = serde_json::from_value::<Vec<Action>>(actions.clone()) {
                        actions.iter().try_for_each(check_action)?;
                    }
                }
                request
            }
            None => {
                let mut map = Map::new();
                map.insert("actions".into(), actions_value(&actions_from(actions)?)?);
                set(&mut map, "settle", settle.map(json_from).transpose()?.map(settle_options));
                set(&mut map, "wait_for", wait_for.map(json_from).transpose()?);
                // `wait` is a dict of wait options, or just the timeout in seconds.
                let wait = match wait.filter(|w| !w.is_none()) {
                    Some(w)
                        if !w.is_instance_of::<PyBool>()
                            && (w.is_instance_of::<PyFloat>() || w.is_instance_of::<PyInt>()) =>
                    {
                        Some(json!({"timeout_ms": ms_from_seconds(w.extract()?, "wait")?}))
                    }
                    Some(w) => Some(json_from(w)?),
                    None => None,
                };
                set(&mut map, "wait", wait);
                set(&mut map, "observe", observe.map(json_from).transpose()?);
                Value::Object(map)
            }
        };
        let observer = observer.map(|o| o.get().inner.clone());
        let backend = self.backend();
        let out = run_cancellable(py, cancel.map(Bound::get), |c| {
            cu_bridge::step(backend, observer.as_deref(), &request, Some(c))
        })?;
        let observation = out.observation.map(|obs| Observation::new(obs, backend.clone(), None));
        if let Some(observation) = &observation {
            remember(&self.last_observation, observation);
        }
        report::build(py, "StepResult", &out.report, out.frame, observation)
    }

    pub(crate) fn observer_impl(
        &self,
        py: Python<'_>,
        options: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Observer> {
        Observer::create(py, self.backend().clone(), self.last_observation.clone(), options, kwargs)
    }

    pub(crate) fn subscribe_impl(
        &self,
        py: Python<'_>,
        topics: &Bound<'_, PyAny>,
        interval: Option<f64>,
        capture: Option<&Bound<'_, PyAny>>,
        transport: Option<&str>,
    ) -> PyResult<Subscription> {
        let Some(client) = &self.daemon else {
            return Err(to_py_err(
                py,
                cu_core::Error::Unsupported(format!(
                    "{} computer has no event stream; subscriptions need Computer.connect()",
                    self.kind
                )),
            ));
        };
        let mut request = Map::new();
        let topics = match topics.cast::<PyString>() {
            Ok(one) => json!([one.to_str()?]),
            Err(_) => json_from(topics)?,
        };
        request.insert("topics".into(), topics);
        if let Some(interval) = interval {
            let ms = ms_from_seconds(interval, "interval")?.as_f64().unwrap_or(0.0).ceil();
            if ms > f64::from(u32::MAX) {
                return Err(invalid("interval is too long"));
            }
            request.insert("interval_ms".into(), json!(ms as u32));
        }
        set(&mut request, "capture", capture.map(json_from).transpose()?);
        set(&mut request, "transport", transport.map(|t| json!(t)));
        Subscription::open(py, client, &Value::Object(request))
    }
}
