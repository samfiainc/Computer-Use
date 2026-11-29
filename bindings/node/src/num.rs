//! Checked conversions of JavaScript numbers.
//!
//! N-API's own integer conversions never fail: `napi_get_value_uint32` turns `NaN` into 0 and
//! wraps everything else modulo 2^32, so `quit(4294971538)` would quit pid 4242 and
//! `screenshot({ display: -1 })` would ask for display 4294967295. Every integer therefore
//! crosses the boundary as an `f64` and is checked here.

use crate::error::{invalid, Result};

/// An identifier (display, window, pid, ...): must be an exact integer that fits.
pub fn id_u32(what: &str, value: f64) -> Result<u32> {
    if value.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&value) {
        Ok(value as u32)
    } else {
        Err(invalid(format!("{what} must be an integer between 0 and {}, got {value}", u32::MAX)))
    }
}

/// A signed identifier (a pid): must be an exact integer that fits.
pub fn id_i32(what: &str, value: f64) -> Result<i32> {
    if value.fract() == 0.0 && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value) {
        Ok(value as i32)
    } else {
        Err(invalid(format!("{what} must be a 32-bit integer, got {value}")))
    }
}

/// A size, count or limit: any non-negative number, rounded down and saturated at `u32::MAX`
/// (so `Infinity` means "as much as possible"). `NaN` and negative values are rejected.
pub fn limit_u32(what: &str, value: f64) -> Result<u32> {
    if value >= 0.0 {
        // `as` saturates and truncates toward zero.
        Ok(value as u32)
    } else {
        Err(invalid(format!("{what} must be a non-negative number, got {value}")))
    }
}

/// A coordinate or delta: must be finite.
pub fn finite(what: &str, value: f64) -> Result<f64> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(invalid(format!("{what} must be a finite number, got {value}")))
    }
}

/// [`limit_u32`] over an optional field.
pub fn opt_limit(what: &str, value: Option<f64>) -> Result<Option<u32>> {
    value.map(|v| limit_u32(what, v)).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_exact() {
        assert_eq!(id_u32("id", 0.0).unwrap(), 0);
        assert_eq!(id_u32("id", 4_294_967_295.0).unwrap(), u32::MAX);
        for bad in [-1.0, 1.5, 4_294_967_296.0, 4_294_971_538.0, f64::NAN, f64::INFINITY, -0.5] {
            assert!(id_u32("id", bad).is_err(), "{bad}");
        }
        assert_eq!(id_i32("pid", -1.0).unwrap(), -1);
        assert_eq!(id_i32("pid", 2_147_483_647.0).unwrap(), i32::MAX);
        for bad in [2_147_483_648.0, 4_294_971_538.0, 0.5, f64::NAN, f64::NEG_INFINITY] {
            assert!(id_i32("pid", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn limits_floor_and_saturate() {
        assert_eq!(limit_u32("n", 640.9).unwrap(), 640);
        assert_eq!(limit_u32("n", 0.0).unwrap(), 0);
        assert_eq!(limit_u32("n", 1e300).unwrap(), u32::MAX);
        assert_eq!(limit_u32("n", f64::INFINITY).unwrap(), u32::MAX);
        for bad in [-1.0, -0.001, f64::NAN, f64::NEG_INFINITY] {
            assert!(limit_u32("n", bad).is_err(), "{bad}");
        }
        assert_eq!(opt_limit("n", None).unwrap(), None);
        assert!(opt_limit("n", Some(-0.5)).is_err());
    }

    #[test]
    fn coordinates_are_finite() {
        assert_eq!(finite("x", -3.5).unwrap(), -3.5);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(finite("x", bad).is_err());
        }
    }
}
