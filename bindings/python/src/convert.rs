//! Argument parsing and result conversion shared by the Python classes.

use cu_core::{Key, KeyChord, Modifiers, MouseButton, Point, Rect};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString, PyTuple};
use serde::Serialize;

use crate::errors::{invalid, OrRaise};

/// Convert any serde value into plain Python objects (dicts, lists, str, float, ...).
pub fn to_py<'py, T: Serialize + ?Sized>(py: Python<'py>, value: &T) -> PyResult<Bound<'py, PyAny>> {
    pythonize::pythonize(py, value).map_err(|e| invalid(e.to_string()))
}

/// How deeply dicts / lists / tuples passed to the toolkit may nest. Conversion (and later
/// the tree walkers) recurse once per level, and overflowing the native stack kills the
/// process. 256 levels (a UI tree about 127 elements deep) is far beyond any real tree or tool
/// call, and converting that much needs roughly 200 KiB of stack in a release build, which
/// fits even a thread created with a small `threading.stack_size`.
pub const MAX_NESTING: usize = 256;

/// Reject containers nested deeper than [`MAX_NESTING`], which also catches containers that
/// contain themselves. Iterative, so it cannot itself overflow the stack.
fn check_nesting(obj: &Bound<'_, PyAny>) -> PyResult<()> {
    let mut stack = vec![(obj.clone(), 0_usize)];
    // Depth-first (LIFO), so a cycle is detected after one dive rather than a full fan-out.
    while let Some((item, depth)) = stack.pop() {
        let before = stack.len();
        if let Ok(d) = item.cast::<PyDict>() {
            stack.extend(d.iter().map(|(_, v)| (v, depth + 1)));
        } else if let Ok(l) = item.cast::<PyList>() {
            stack.extend(l.iter().map(|v| (v, depth + 1)));
        } else if let Ok(t) = item.cast::<PyTuple>() {
            stack.extend(t.iter().map(|v| (v, depth + 1)));
        }
        if stack.len() > before && depth >= MAX_NESTING {
            return Err(invalid(format!(
                "value is nested more than {MAX_NESTING} levels deep (or contains itself)"
            )));
        }
    }
    Ok(())
}

/// Convert a Python object (dicts, lists, ...) into a serde value.
pub fn from_py<T: serde::de::DeserializeOwned>(obj: &Bound<'_, PyAny>) -> PyResult<T> {
    check_nesting(obj)?;
    pythonize::depythonize(obj).map_err(|e| invalid(e.to_string()))
}

/// `(x, y, width, height)`.
pub type RectTuple = (f64, f64, f64, f64);

#[inline]
pub fn rect_tuple(r: Rect) -> RectTuple {
    (r.x, r.y, r.width, r.height)
}

/// Reject NaN and infinite coordinates. No screen position, size or scroll distance is
/// non-finite, and what the OS does with one in a synthetic event is undefined.
pub fn finite_point(p: Point) -> PyResult<Point> {
    if p.x.is_finite() && p.y.is_finite() {
        Ok(p)
    } else {
        Err(invalid(format!("coordinates must be finite numbers, got ({}, {})", p.x, p.y)))
    }
}

/// Reject rectangles with a NaN or infinite component (see [`finite_point`]).
pub fn finite_rect(r: Rect) -> PyResult<Rect> {
    if [r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) {
        Ok(r)
    } else {
        Err(invalid(format!(
            "rectangle components must be finite numbers, got ({}, {}, {}, {})",
            r.x, r.y, r.width, r.height
        )))
    }
}

/// A non-negative, finite number of seconds as a `Duration` (`Duration::from_secs_f64` panics
/// on NaN, negative and out-of-range values).
pub fn duration_from(seconds: f64, what: &str) -> PyResult<std::time::Duration> {
    std::time::Duration::try_from_secs_f64(seconds)
        .map_err(|_| invalid(format!("{what} must be a non-negative number of seconds, got {seconds}")))
}

/// Parse `(x, y)`, `[x, y]`, a dict with `x` / `y` keys, or anything with `x` / `y` attributes.
/// The coordinates must be finite.
pub fn point_from(obj: &Bound<'_, PyAny>) -> PyResult<Point> {
    if let Ok((x, y)) = obj.extract::<(f64, f64)>() {
        return finite_point(Point::new(x, y));
    }
    if let Ok(d) = obj.cast::<PyDict>() {
        if let (Some(x), Some(y)) = (d.get_item("x")?, d.get_item("y")?) {
            return finite_point(Point::new(x.extract()?, y.extract()?));
        }
    } else if let (Ok(x), Ok(y)) = (obj.getattr("x"), obj.getattr("y")) {
        return finite_point(Point::new(x.extract()?, y.extract()?));
    }
    Err(invalid(format!("expected a point (x, y), got {}", type_name(obj))))
}

/// Parse a rectangle given as `(x, y, width, height)` or a dict with those keys.
pub fn rect_from(obj: &Bound<'_, PyAny>) -> PyResult<Rect> {
    if let Ok((x, y, w, h)) = obj.extract::<RectTuple>() {
        return finite_rect(Rect::new(x, y, w, h));
    }
    from_py::<Rect>(obj)
        .map_err(|_| invalid(format!("expected a rectangle (x, y, width, height), got {}", type_name(obj))))
        .and_then(finite_rect)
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
    name.parse::<Key>().or_raise()
}

pub fn chord_from(text: &str) -> PyResult<KeyChord> {
    text.parse::<KeyChord>().or_raise()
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
