//! Strict conversion of Python option objects into `serde_json::Value` for `cu-bridge`.
//!
//! Stricter than `pythonize`: a NaN or infinite float is an error (serde_json would turn it
//! into `null`, which the bridge reads as "use the default"), dict keys must be strings, and
//! only JSON-shaped builtins are accepted.

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use serde_json::{Map, Number, Value};

use crate::convert::{type_name, MAX_NESTING};
use crate::errors::invalid;

/// Convert `None`, bools, ints, finite floats, strings, lists / tuples and str-keyed dicts.
///
/// Errors: `InvalidArgumentError` for non-finite floats and for nesting deeper than
/// [`MAX_NESTING`] (which also catches containers that contain themselves), `OverflowError`
/// for integers outside 64 bits, `TypeError` for anything else.
pub fn json_from(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    convert(obj, 0)
}

fn convert(obj: &Bound<'_, PyAny>, depth: usize) -> PyResult<Value> {
    if obj.is_none() {
        return Ok(Value::Null);
    }
    // bool before int: `True` is an int in Python.
    if let Ok(b) = obj.cast::<PyBool>() {
        return Ok(Value::Bool(b.is_true()));
    }
    if obj.is_instance_of::<PyInt>() {
        return match obj.extract::<i64>() {
            Ok(n) => Ok(Value::Number(n.into())),
            Err(_) => obj.extract::<u64>().map(|n| Value::Number(n.into())),
        };
    }
    if obj.is_instance_of::<PyFloat>() {
        let f: f64 = obj.extract()?;
        return Number::from_f64(f)
            .map(Value::Number)
            .ok_or_else(|| invalid(format!("numbers must be finite, got {f}")));
    }
    if let Ok(s) = obj.cast::<PyString>() {
        return Ok(Value::String(s.to_str()?.to_owned()));
    }
    let too_deep =
        || invalid(format!("value is nested more than {MAX_NESTING} levels deep (or contains itself)"));
    if let Ok(dict) = obj.cast::<PyDict>() {
        if depth >= MAX_NESTING {
            return Err(too_deep());
        }
        let mut map = Map::with_capacity(dict.len());
        for (key, value) in dict.iter() {
            let key = key
                .cast::<PyString>()
                .map_err(|_| {
                    PyTypeError::new_err(format!("option names must be str, got {}", type_name(&key)))
                })?
                .to_str()?
                .to_owned();
            map.insert(key, convert(&value, depth + 1)?);
        }
        return Ok(Value::Object(map));
    }
    let items = |iter: &mut dyn Iterator<Item = Bound<'_, PyAny>>, len: usize| -> PyResult<Value> {
        if depth >= MAX_NESTING {
            return Err(too_deep());
        }
        let mut out = Vec::with_capacity(len);
        for item in iter {
            out.push(convert(&item, depth + 1)?);
        }
        Ok(Value::Array(out))
    };
    if let Ok(list) = obj.cast::<PyList>() {
        return items(&mut list.iter(), list.len());
    }
    if let Ok(tuple) = obj.cast::<PyTuple>() {
        return items(&mut tuple.iter(), tuple.len());
    }
    Err(PyTypeError::new_err(format!(
        "expected None, bool, int, float, str, list, tuple or dict, got {}",
        type_name(obj)
    )))
}

/// An options object from an optional raw dict plus keyword arguments (which win). Keyword
/// arguments that are `None` are left out, so `quiet_ms=None` means "the default".
pub fn options_from(
    options: Option<&Bound<'_, PyAny>>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Value> {
    let mut value = match options.filter(|o| !o.is_none()) {
        Some(o) => json_from(o)?,
        None => Value::Null,
    };
    let Some(kwargs) = kwargs.filter(|k| !k.is_empty()) else {
        return Ok(value);
    };
    match &mut value {
        Value::Null => value = Value::Object(Map::new()),
        Value::Object(_) => {}
        // Let the bridge say what is wrong with a non-dict `options`, but not after silently
        // dropping keyword arguments.
        _ => return Err(invalid("`options` must be a dict when keyword options are also given")),
    }
    if let (Value::Object(map), Value::Object(extra)) = (&mut value, json_from(kwargs.as_any())?) {
        for (key, v) in extra {
            if !v.is_null() {
                map.insert(key, v);
            }
        }
    }
    Ok(value)
}

/// Seconds (a Python-side duration) as a JSON number of milliseconds for a `*_ms` option.
pub fn ms_from_seconds(seconds: f64, what: &str) -> PyResult<Value> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(invalid(format!("{what} must be a non-negative number of seconds, got {seconds}")));
    }
    Number::from_f64(seconds * 1e3)
        .map(Value::Number)
        .ok_or_else(|| invalid(format!("{what} is out of range")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_become_milliseconds() {
        Python::initialize();
        assert_eq!(ms_from_seconds(0.25, "timeout").unwrap(), serde_json::json!(250.0));
        assert!(ms_from_seconds(f64::NAN, "timeout").is_err());
        assert!(ms_from_seconds(-1.0, "timeout").is_err());
        assert!(ms_from_seconds(f64::INFINITY, "timeout").is_err());
    }
}
