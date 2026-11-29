//! Attribute values, decoupled from CoreFoundation so the string conversions are testable.

use cu_core::{Error, Rect, Result};

/// A decoded accessibility attribute value.
#[derive(Debug, Clone, PartialEq)]
pub enum AxValue {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    /// `AXValue` wrapping a `CGPoint`.
    Point {
        x: f64,
        y: f64,
    },
    /// `AXValue` wrapping a `CGSize`.
    Size {
        width: f64,
        height: f64,
    },
    /// `AXValue` wrapping a `CGRect`.
    Rect(Rect),
    /// `AXValue` wrapping a `CFRange`.
    Range {
        location: i64,
        length: i64,
    },
    Url(String),
    List(Vec<AxValue>),
}

/// Shortest decimal that is still exact enough for UI values: integers print without a
/// fraction, everything else with at most six fractional digits and no trailing zeros.
pub fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    if v == v.trunc() && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

impl AxValue {
    /// The string form stored in [`cu_core::Element::value`].
    ///
    /// Strings and URLs are passed through; numbers are decimal; booleans are `true` / `false`;
    /// points are `(x, y)`, sizes `WxH`, rects `(x, y, w, h)`, ranges `location+length`; lists
    /// are comma-separated in brackets.
    pub fn into_string(self) -> String {
        match self {
            AxValue::String(s) | AxValue::Url(s) => s,
            other => {
                let mut out = String::new();
                other.write(&mut out);
                out
            }
        }
    }

    fn write(&self, out: &mut String) {
        match self {
            AxValue::String(s) | AxValue::Url(s) => out.push_str(s),
            AxValue::Int(i) => out.push_str(&i.to_string()),
            AxValue::Float(f) => out.push_str(&format_number(*f)),
            AxValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            AxValue::Point { x, y } => {
                out.push_str(&format!("({}, {})", format_number(*x), format_number(*y)));
            }
            AxValue::Size { width, height } => {
                out.push_str(&format!("{}x{}", format_number(*width), format_number(*height)));
            }
            AxValue::Rect(r) => out.push_str(&format!(
                "({}, {}, {}, {})",
                format_number(r.x),
                format_number(r.y),
                format_number(r.width),
                format_number(r.height)
            )),
            AxValue::Range { location, length } => out.push_str(&format!("{location}+{length}")),
            AxValue::List(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    item.write(out);
                }
                out.push(']');
            }
        }
    }

    /// Interpret as a boolean the way AX attributes use them (`CFBoolean` or a 0/1 number).
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            AxValue::Bool(b) => Some(*b),
            AxValue::Int(i) => Some(*i != 0),
            AxValue::Float(f) => Some(*f != 0.0),
            _ => None,
        }
    }
}

/// Cut `s` to at most `max_chars` characters, appending `…` when something was removed.
pub fn truncate_chars(mut s: String, max_chars: usize) -> String {
    if s.len() <= max_chars {
        return s; // byte length bounds char count
    }
    if let Some((idx, _)) = s.char_indices().nth(max_chars) {
        s.truncate(idx);
        s.push('…');
    }
    s
}

/// What kind of value an element currently holds, which decides how `set_value` encodes a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueKind {
    String,
    Int,
    Float,
    Bool,
}

/// A string parsed for writing to an attribute of a given [`ValueKind`].
#[derive(Debug, Clone, PartialEq)]
pub enum TypedValue {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" | "checked" => Some(true),
        "false" | "no" | "off" | "0" | "unchecked" => Some(false),
        _ => None,
    }
}

/// Parse `input` for an attribute whose current value has kind `kind`.
///
/// Numeric targets accept numbers and booleans (`true` → 1, so checkboxes whose value is a
/// number can be set with either); boolean targets accept `true/false/yes/no/on/off/1/0`.
pub fn parse_for_kind(kind: ValueKind, input: &str) -> Result<TypedValue> {
    let bad = |want: &str| Error::InvalidArgument(format!("cannot set a {want} value from {input:?}"));
    let t = input.trim();
    match kind {
        ValueKind::String => Ok(TypedValue::String(input.to_owned())),
        ValueKind::Bool => parse_bool(t).map(TypedValue::Bool).ok_or_else(|| bad("boolean")),
        ValueKind::Int => {
            if let Ok(i) = t.parse::<i64>() {
                Ok(TypedValue::Int(i))
            } else if let Some(b) = parse_bool(t) {
                Ok(TypedValue::Int(i64::from(b)))
            } else {
                match t.parse::<f64>() {
                    Ok(f) if f.is_finite() => Ok(TypedValue::Float(f)),
                    _ => Err(bad("numeric")),
                }
            }
        }
        ValueKind::Float => match t.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(TypedValue::Float(f)),
            _ => {
                parse_bool(t).map(|b| TypedValue::Float(f64::from(u8::from(b)))).ok_or_else(|| bad("numeric"))
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(format_number(1.0), "1");
        assert_eq!(format_number(-3.0), "-3");
        assert_eq!(format_number(0.5), "0.5");
        assert_eq!(format_number(0.1 + 0.2), "0.3");
        assert_eq!(format_number(1.0 / 3.0), "0.333333");
        assert_eq!(format_number(-0.0000001), "0");
        assert_eq!(format_number(f64::NAN), "NaN");
        assert_eq!(format_number(1e20), "100000000000000000000");
    }

    #[test]
    fn strings() {
        assert_eq!(AxValue::String("hi".into()).into_string(), "hi");
        assert_eq!(AxValue::Url("file:///tmp/a".into()).into_string(), "file:///tmp/a");
        assert_eq!(AxValue::Int(-4).into_string(), "-4");
        assert_eq!(AxValue::Float(0.25).into_string(), "0.25");
        assert_eq!(AxValue::Bool(true).into_string(), "true");
        assert_eq!(AxValue::Point { x: 1.0, y: 2.5 }.into_string(), "(1, 2.5)");
        assert_eq!(AxValue::Size { width: 100.0, height: 50.0 }.into_string(), "100x50");
        assert_eq!(AxValue::Rect(Rect::new(1.0, 2.0, 3.0, 4.5)).into_string(), "(1, 2, 3, 4.5)");
        assert_eq!(AxValue::Range { location: 3, length: 0 }.into_string(), "3+0");
        assert_eq!(
            AxValue::List(vec![AxValue::Int(1), AxValue::String("a".into()), AxValue::List(vec![])])
                .into_string(),
            "[1, a, []]"
        );
    }

    #[test]
    fn bools() {
        assert_eq!(AxValue::Bool(false).as_bool(), Some(false));
        assert_eq!(AxValue::Int(1).as_bool(), Some(true));
        assert_eq!(AxValue::Float(0.0).as_bool(), Some(false));
        assert_eq!(AxValue::String("true".into()).as_bool(), None);
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        assert_eq!(truncate_chars("hello".into(), 10), "hello");
        assert_eq!(truncate_chars("hello".into(), 5), "hello");
        assert_eq!(truncate_chars("hello".into(), 2), "he…");
        assert_eq!(truncate_chars("héllo".into(), 5), "héllo");
        assert_eq!(truncate_chars("héllo".into(), 2), "hé…");
        assert_eq!(truncate_chars("日本語".into(), 1), "日…");
        assert_eq!(truncate_chars("abc".into(), 0), "…");
    }

    #[test]
    fn typed_parsing() {
        use TypedValue as T;
        use ValueKind as K;
        assert_eq!(parse_for_kind(K::String, " 12 ").unwrap(), T::String(" 12 ".into()));
        assert_eq!(parse_for_kind(K::Int, " 12 ").unwrap(), T::Int(12));
        assert_eq!(parse_for_kind(K::Int, "true").unwrap(), T::Int(1));
        assert_eq!(parse_for_kind(K::Int, "0.5").unwrap(), T::Float(0.5));
        assert_eq!(parse_for_kind(K::Float, "0.5").unwrap(), T::Float(0.5));
        assert_eq!(parse_for_kind(K::Float, "3").unwrap(), T::Float(3.0));
        assert_eq!(parse_for_kind(K::Float, "off").unwrap(), T::Float(0.0));
        assert_eq!(parse_for_kind(K::Bool, "Yes").unwrap(), T::Bool(true));
        assert_eq!(parse_for_kind(K::Bool, "0").unwrap(), T::Bool(false));
        for (k, s) in
            [(K::Int, "abc"), (K::Float, "nan"), (K::Float, "inf"), (K::Bool, "maybe"), (K::Int, "")]
        {
            assert!(matches!(parse_for_kind(k, s), Err(Error::InvalidArgument(_))), "{k:?} {s:?}");
        }
    }
}
