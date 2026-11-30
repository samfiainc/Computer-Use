//! Strict readers for JSON option objects.

use std::time::Duration;

use cu_core::{Rect, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::invalid;

/// Longest duration an option may ask for: one day. Keeps `Duration` arithmetic far from
/// overflow and turns a units mistake into an error instead of a hung call.
const MAX_MS: f64 = 86_400_000.0;

/// One JSON options object being consumed key by key; [`Opts::finish`] rejects leftovers.
pub(crate) struct Opts<'a> {
    name: &'static str,
    map: Option<&'a Map<String, Value>>,
    seen: Vec<&'static str>,
}

impl<'a> Opts<'a> {
    /// `value` must be an object or `null`.
    pub(crate) fn new(value: &'a Value, name: &'static str) -> Result<Self> {
        let map = match value {
            Value::Null => None,
            Value::Object(map) => Some(map),
            _ => return Err(invalid(format!("`{name}` must be a JSON object"))),
        };
        Ok(Opts { name, map, seen: Vec::new() })
    }

    pub(crate) fn get(&mut self, key: &'static str) -> Option<&'a Value> {
        self.seen.push(key);
        self.map.and_then(|m| m.get(key)).filter(|v| !v.is_null())
    }

    fn bad(&self, key: &str, want: &str) -> cu_core::Error {
        invalid(format!("`{}.{key}` must be {want}", self.name))
    }

    pub(crate) fn f64(&mut self, key: &'static str) -> Result<Option<f64>> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => {
                v.as_f64().filter(|f| f.is_finite()).map(Some).ok_or_else(|| self.bad(key, "a finite number"))
            }
        }
    }

    pub(crate) fn non_negative(&mut self, key: &'static str) -> Result<Option<f64>> {
        match self.f64(key)? {
            Some(f) if f < 0.0 => Err(self.bad(key, "zero or more")),
            other => Ok(other),
        }
    }

    pub(crate) fn duration(&mut self, key: &'static str) -> Result<Option<Duration>> {
        match self.non_negative(key)? {
            None => Ok(None),
            Some(ms) if ms > MAX_MS => Err(self.bad(key, "at most 86400000 (one day)")),
            Some(ms) => Ok(Some(Duration::from_secs_f64(ms / 1e3))),
        }
    }

    pub(crate) fn u32(&mut self, key: &'static str) -> Result<Option<u32>> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .map(Some)
                .ok_or_else(|| self.bad(key, "an integer in 0..=4294967295")),
        }
    }

    pub(crate) fn bool(&mut self, key: &'static str) -> Result<Option<bool>> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => v.as_bool().map(Some).ok_or_else(|| self.bad(key, "true or false")),
        }
    }

    pub(crate) fn str(&mut self, key: &'static str) -> Result<Option<&'a str>> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => v.as_str().map(Some).ok_or_else(|| self.bad(key, "a string")),
        }
    }

    pub(crate) fn rect(&mut self, key: &'static str) -> Result<Option<Rect>> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => rect(v).map(Some).ok_or_else(|| {
                self.bad(key, "a rectangle {x, y, width, height} of finite numbers with non-negative size")
            }),
        }
    }

    pub(crate) fn rects(&mut self, key: &'static str) -> Result<Option<Vec<Rect>>> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => v
                .as_array()
                .and_then(|items| items.iter().map(rect).collect::<Option<Vec<Rect>>>())
                .map(Some)
                .ok_or_else(|| self.bad(key, "an array of rectangles {x, y, width, height}")),
        }
    }

    /// Deserialize a key into any serde type (capture options, actions, ...).
    pub(crate) fn parse<T: DeserializeOwned>(&mut self, key: &'static str) -> Result<Option<T>> {
        match self.get(key) {
            None => Ok(None),
            Some(v) => serde_json::from_value(v.clone())
                .map(Some)
                .map_err(|e| invalid(format!("`{}.{key}`: {e}", self.name))),
        }
    }

    /// Every key present must have been asked for.
    pub(crate) fn finish(self) -> Result<()> {
        let Some(map) = self.map else { return Ok(()) };
        match map.keys().find(|k| !self.seen.contains(&k.as_str())) {
            Some(unknown) => {
                let mut known = self.seen.clone();
                known.sort_unstable();
                known.dedup();
                Err(invalid(format!(
                    "`{}` has no option `{unknown}` (known: {})",
                    self.name,
                    known.join(", ")
                )))
            }
            None => Ok(()),
        }
    }
}

/// A rectangle with finite coordinates and a non-negative size.
pub(crate) fn rect(value: &Value) -> Option<Rect> {
    let field = |k: &str| value.get(k).and_then(Value::as_f64).filter(|f| f.is_finite());
    let (x, y, width, height) = (field("x")?, field("y")?, field("width")?, field("height")?);
    (width >= 0.0 && height >= 0.0).then(|| Rect::new(x, y, width, height))
}

/// Parse optional JSON options on top of `T`'s defaults: the caller sends only the fields it
/// wants to change, at any nesting depth. `null` keeps the defaults.
pub fn merge_options<T>(defaults: T, patch: &Value, name: &str) -> Result<T>
where
    T: Serialize + DeserializeOwned,
{
    fn merge(base: &mut Value, patch: &Value) {
        match (base, patch) {
            (Value::Object(base), Value::Object(patch)) => {
                for (key, value) in patch {
                    merge(base.entry(key.clone()).or_insert(Value::Null), value);
                }
            }
            (base, patch) => *base = patch.clone(),
        }
    }
    /// Every key of `patch` must exist in the defaults or in the merged result, so a typo is
    /// an error rather than a silently ignored option.
    fn unknown_key(patch: &Value, base: &Value, merged: &Value, path: &mut Vec<String>) -> Option<String> {
        let patch = patch.as_object()?;
        if !base.is_object() && !merged.is_object() {
            return None;
        }
        for (key, value) in patch {
            let (in_base, in_merged) = (base.get(key), merged.get(key));
            path.push(key.clone());
            if in_base.is_none() && in_merged.is_none() {
                return Some(path.join("."));
            }
            let null = Value::Null;
            if let Some(found) =
                unknown_key(value, in_base.unwrap_or(&null), in_merged.unwrap_or(&null), path)
            {
                return Some(found);
            }
            path.pop();
        }
        None
    }
    match patch {
        Value::Null => Ok(defaults),
        Value::Object(_) => {
            let base = crate::to_value(&defaults)?;
            let mut merged = base.clone();
            merge(&mut merged, patch);
            let parsed: T = serde_json::from_value(merged).map_err(|e| invalid(format!("`{name}`: {e}")))?;
            let result = crate::to_value(&parsed)?;
            if let Some(key) = unknown_key(patch, &base, &result, &mut Vec::new()) {
                return Err(invalid(format!("`{name}` has no option `{key}`")));
            }
            Ok(parsed)
        }
        _ => Err(invalid(format!("`{name}` must be a JSON object"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_keys_and_wrong_types_are_rejected() {
        let value = json!({"quiet_ms": 5, "typo": 1});
        let mut opts = Opts::new(&value, "options").unwrap();
        assert_eq!(opts.duration("quiet_ms").unwrap(), Some(Duration::from_millis(5)));
        let message = opts.finish().unwrap_err().to_string();
        assert!(message.contains("no option `typo`") && message.contains("quiet_ms"), "{message}");

        let value =
            json!({"quiet_ms": "5", "n": -1, "big": 1e12, "r": {"x": 0, "y": 0, "width": -1, "height": 1}});
        let mut opts = Opts::new(&value, "options").unwrap();
        assert!(opts.duration("quiet_ms").is_err());
        assert!(opts.u32("n").is_err());
        assert!(opts.duration("big").is_err());
        assert!(opts.rect("r").is_err());
        assert!(Opts::new(&json!([1]), "options").is_err());
    }

    #[test]
    fn null_is_all_defaults() {
        let mut opts = Opts::new(&Value::Null, "options").unwrap();
        assert_eq!(opts.bool("x").unwrap(), None);
        opts.finish().unwrap();
        let value = json!({"x": null});
        let mut opts = Opts::new(&value, "options").unwrap();
        assert_eq!(opts.bool("x").unwrap(), None);
        opts.finish().unwrap();
    }

    #[test]
    fn merge_keeps_unmentioned_defaults() {
        let merged: cu_core::TreeOptions =
            merge_options(cu_core::TreeOptions::default(), &json!({"max_depth": 3}), "o").unwrap();
        assert_eq!(merged, cu_core::TreeOptions { max_depth: Some(3), ..Default::default() });
        assert!(merge_options(cu_core::TreeOptions::default(), &json!(3), "o").is_err());
    }

    #[test]
    fn merge_rejects_unknown_keys_at_any_depth() {
        use cu_core::{CaptureOptions, CaptureTarget, WindowId};
        let e = merge_options(cu_core::TreeOptions::default(), &json!({"max_dept": 3}), "o").unwrap_err();
        assert!(e.to_string().contains("no option `max_dept`"), "{e}");
        #[derive(Debug, serde::Serialize, serde::Deserialize, Default)]
        struct Outer {
            capture: CaptureOptions,
            n: Option<u32>,
        }
        let e = merge_options(Outer::default(), &json!({"capture": {"cursor": true}}), "o").unwrap_err();
        assert!(e.to_string().contains("capture.cursor"), "{e}");
        // Enum payloads and options that default to null are still reachable.
        let ok = merge_options(Outer::default(), &json!({"capture": {"target": {"window": 7}}, "n": 2}), "o")
            .unwrap();
        assert_eq!(ok.capture.target, CaptureTarget::Window(WindowId(7)));
        assert_eq!(ok.n, Some(2));
    }
}
