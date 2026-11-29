//! Argument parsing and result conversion shared by the Python classes.

use cu_core::{Key, KeyChord, Modifiers, MouseButton, Point, Rect};
use pyo3::prelude::*;
use pyo3::types::{PyString, PyTuple};
use serde::Serialize;

use crate::errors::invalid;

/// Convert any serde value into plain Python objects (dicts, lists, str, float, ...).
pub fn to_py<'py, T: Serialize + ?Sized>(py: Python<'py>, value: &T) -> PyResult<Bound<'py, PyAny>> {
    pythonize::pythonize(py, value).map_err(|e| invalid(e.to_string()))
}

/// Convert a Python object (dicts, lists, ...) into a serde value.
pub fn from_py<T: serde::de::DeserializeOwned>(obj: &Bound<'_, PyAny>) -> PyResult<T> {
    pythonize::depythonize(obj).map_err(|e| invalid(e.to_string()))
}

/// `(x, y, width, height)`.
pub type RectTuple = (f64, f64, f64, f64);

#[inline]
pub fn rect_tuple(r: Rect) -> RectTuple {
    (r.x, r.y, r.width, r.height)
}

/// Parse `(x, y)`, `[x, y]`, a dict with `x` / `y` keys, or anything with `x` / `y` attributes.
pub fn point_from(obj: &Bound<'_, PyAny>) -> PyResult<Point> {
    if let Ok((x, y)) = obj.extract::<(f64, f64)>() {
        return Ok(Point::new(x, y));
    }
    if let Ok(d) = obj.cast::<pyo3::types::PyDict>() {
        if let (Some(x), Some(y)) = (d.get_item("x")?, d.get_item("y")?) {
            return Ok(Point::new(x.extract()?, y.extract()?));
        }
    } else if let (Ok(x), Ok(y)) = (obj.getattr("x"), obj.getattr("y")) {
        return Ok(Point::new(x.extract()?, y.extract()?));
    }
    Err(invalid(format!("expected a point (x, y), got {}", type_name(obj))))
}

/// Parse a rectangle given as `(x, y, width, height)` or a dict with those keys.
pub fn rect_from(obj: &Bound<'_, PyAny>) -> PyResult<Rect> {
    if let Ok((x, y, w, h)) = obj.extract::<RectTuple>() {
        return Ok(Rect::new(x, y, w, h));
    }
    from_py::<Rect>(obj)
        .map_err(|_| invalid(format!("expected a rectangle (x, y, width, height), got {}", type_name(obj))))
}

pub fn type_name(obj: &Bound<'_, PyAny>) -> String {
    obj.get_type().name().map(|n| n.to_string()).unwrap_or_else(|_| "object".into())
}

/// Parse a mouse button name: `left`, `right`, `middle` (alias `wheel`), or `back` / `forward`.
pub fn button_from(name: &str) -> PyResult<MouseButton> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "left" | "primary" => MouseButton::Left,
        "right" | "secondary" => MouseButton::Right,
        "middle" | "wheel" | "center" => MouseButton::Middle,
        "back" => MouseButton::Other(3),
        "forward" => MouseButton::Other(4),
        other => return Err(invalid(format!("unknown mouse button {other:?}"))),
    })
}

/// Parse modifiers from `None`, `"cmd+shift"`, or an iterable of names.
pub fn modifiers_from(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Modifiers> {
    let Some(obj) = obj.filter(|o| !o.is_none()) else {
        return Ok(Modifiers::NONE);
    };
    let mut mods = Modifiers::NONE;
    let mut add = |name: &str| -> PyResult<()> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(());
        }
        let key: Key = name.parse().map_err(|_| invalid(format!("unknown modifier {name:?}")))?;
        mods = mods.union(modifier_of(key).ok_or_else(|| invalid(format!("{name:?} is not a modifier")))?);
        Ok(())
    };
    if let Ok(s) = obj.cast::<PyString>() {
        for part in s.to_str()?.split('+') {
            add(part)?;
        }
    } else {
        for item in obj.try_iter()? {
            add(item?.cast::<PyString>()?.to_str()?)?;
        }
    }
    Ok(mods)
}

/// The modifier flag a modifier key sets.
pub fn modifier_of(key: Key) -> Option<Modifiers> {
    Some(match key {
        Key::Command => Modifiers::CMD,
        Key::Shift => Modifiers::SHIFT,
        Key::Alt => Modifiers::ALT,
        Key::Control => Modifiers::CTRL,
        Key::Function => Modifiers { function: true, ..Modifiers::NONE },
        _ => return None,
    })
}

pub fn key_from(name: &str) -> PyResult<Key> {
    name.parse().map_err(|e: cu_core::Error| invalid(e.to_string()))
}

pub fn chord_from(text: &str) -> PyResult<KeyChord> {
    text.parse().map_err(|e: cu_core::Error| invalid(e.to_string()))
}

/// How to press a `hotkey(*keys)` combination.
#[derive(Debug, Clone, PartialEq)]
pub enum Hotkey {
    /// Leading modifiers plus one key: one chord event pair.
    Chord(KeyChord),
    /// Anything else: press each key in order, release in reverse.
    Sequence(Vec<Key>),
}

/// Plan a `hotkey("cmd", "shift", "4")` call.
pub fn plan_hotkey(names: &[String]) -> PyResult<Hotkey> {
    let keys = names.iter().map(|n| key_from(n)).collect::<PyResult<Vec<_>>>()?;
    let Some((&last, leading)) = keys.split_last() else {
        return Err(invalid("hotkey needs at least one key"));
    };
    let mut mods = Modifiers::NONE;
    for k in leading {
        match modifier_of(*k) {
            Some(m) => mods = mods.union(m),
            None => return Ok(Hotkey::Sequence(keys)),
        }
    }
    Ok(Hotkey::Chord(KeyChord::new(last, mods)))
}

/// Extract `*args` points for `drag`: `(x, y)` tuples.
pub fn points_from(seq: &Bound<'_, PyAny>) -> PyResult<Vec<Point>> {
    if let Ok(t) = seq.cast::<PyTuple>() {
        return t.iter().map(|p| point_from(&p)).collect();
    }
    seq.try_iter()?.map(|p| point_from(&p?)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_planning() {
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        Python::initialize();
        Python::attach(|_| {
            assert_eq!(
                plan_hotkey(&s(&["cmd", "shift", "4"])).unwrap(),
                Hotkey::Chord(KeyChord::new(Key::Char('4'), Modifiers::CMD.union(Modifiers::SHIFT)))
            );
            assert_eq!(plan_hotkey(&s(&["return"])).unwrap(), Hotkey::Chord(Key::Return.into()));
            assert_eq!(
                plan_hotkey(&s(&["a", "b"])).unwrap(),
                Hotkey::Sequence(vec![Key::Char('a'), Key::Char('b')])
            );
        });
    }

    #[test]
    fn buttons() {
        assert_eq!(button_from("Right").unwrap(), MouseButton::Right);
        assert_eq!(button_from("wheel").unwrap(), MouseButton::Middle);
        assert_eq!(modifier_of(Key::Control), Some(Modifiers::CTRL));
        assert_eq!(modifier_of(Key::Return), None);
    }
}
