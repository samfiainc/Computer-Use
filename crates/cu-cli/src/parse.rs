//! Parsing of command-line values into `cu-core` types.

use cu_core::{AppInfo, Backend, Error, Modifiers, MouseButton, Pid, Point, Rect, Result, WindowId};

fn bad(what: &str, v: &str) -> Error {
    Error::InvalidArgument(format!("{what}: {v:?} is not valid"))
}

pub fn f64_arg(what: &str, v: &str) -> Result<f64> {
    v.trim().parse::<f64>().ok().filter(|n| n.is_finite()).ok_or_else(|| bad(what, v))
}

pub fn point(x: &str, y: &str) -> Result<Point> {
    Ok(Point::new(f64_arg("x", x)?, f64_arg("y", y)?))
}

/// `X,Y` (also `X Y` or `XxY`).
pub fn point_pair(v: &str) -> Result<Point> {
    let parts: Vec<&str> = v.split([',', ' ', 'x']).filter(|s| !s.is_empty()).collect();
    match parts[..] {
        [x, y] => point(x, y),
        _ => Err(bad("point (expected X,Y)", v)),
    }
}

/// `X,Y,W,H`.
pub fn rect(v: &str) -> Result<Rect> {
    let parts: Vec<f64> =
        v.split([',', ' ']).filter(|s| !s.is_empty()).map(|s| f64_arg("region", s)).collect::<Result<_>>()?;
    match parts[..] {
        [x, y, w, h] if w > 0.0 && h > 0.0 => Ok(Rect::new(x, y, w, h)),
        _ => Err(bad("region (expected X,Y,W,H with positive size)", v)),
    }
}

pub fn button(v: Option<&str>) -> Result<MouseButton> {
    Ok(match v.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("left") | Some("l") => MouseButton::Left,
        Some("right") | Some("r") => MouseButton::Right,
        Some("middle") | Some("m") | Some("center") => MouseButton::Middle,
        Some(other) => match other.parse::<u8>() {
            Ok(n) => MouseButton::Other(n),
            Err(_) => return Err(bad("button", other)),
        },
    })
}

/// `cmd,shift` or `cmd+shift`.
pub fn modifiers(v: Option<&str>) -> Result<Modifiers> {
    let Some(v) = v else { return Ok(Modifiers::NONE) };
    let mut m = Modifiers::NONE;
    for token in v.split([',', '+', ' ']).map(str::trim).filter(|t| !t.is_empty()) {
        // Reuse the chord parser's modifier vocabulary.
        let chord: cu_core::KeyChord = format!("{token}+a").parse().map_err(|_| bad("modifier", token))?;
        m = m.union(chord.modifiers);
    }
    Ok(m)
}

pub fn window_id(v: &str) -> Result<WindowId> {
    v.trim().parse::<u32>().map(WindowId).map_err(|_| bad("window id", v))
}

pub fn display_id(v: &str) -> Result<cu_core::DisplayId> {
    v.trim().parse::<u32>().map(cu_core::DisplayId).map_err(|_| bad("display id", v))
}

/// Find a running app by pid, bundle id or name (exact, then case-insensitive, then prefix).
pub fn find_app(apps: &[AppInfo], query: &str) -> Result<AppInfo> {
    let q = query.trim();
    if let Ok(pid) = q.parse::<Pid>() {
        return apps
            .iter()
            .find(|a| a.pid == pid)
            .cloned()
            .ok_or_else(|| Error::NotFound(format!("pid {pid}")));
    }
    let lower = q.to_lowercase();
    apps.iter()
        .find(|a| a.name == q || a.bundle_id.as_deref() == Some(q))
        .or_else(|| {
            apps.iter().find(|a| {
                a.name.to_lowercase() == lower
                    || a.bundle_id.as_deref().is_some_and(|b| b.to_lowercase() == lower)
            })
        })
        .or_else(|| apps.iter().find(|a| a.name.to_lowercase().starts_with(&lower)))
        .cloned()
        .ok_or_else(|| Error::NotFound(format!("no running app matches {q:?}")))
}

pub fn app_pid(backend: &Backend, query: &str) -> Result<Pid> {
    if let Ok(pid) = query.trim().parse::<Pid>() {
        return Ok(pid);
    }
    Ok(find_app(&backend.apps.running_apps()?, query)?.pid)
}

/// A mark index written as `3` or `[3]`.
pub fn mark_index(v: &str) -> Option<u32> {
    let t = v.trim();
    let t = t.strip_prefix('[').and_then(|t| t.strip_suffix(']')).unwrap_or(t);
    t.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values() {
        assert_eq!(point_pair("10,20").unwrap(), Point::new(10.0, 20.0));
        assert_eq!(point_pair("10x20").unwrap(), Point::new(10.0, 20.0));
        assert!(point_pair("10").is_err());
        assert_eq!(rect("1,2,3,4").unwrap(), Rect::new(1.0, 2.0, 3.0, 4.0));
        assert!(rect("1,2,0,4").is_err());
        assert_eq!(button(Some("Right")).unwrap(), MouseButton::Right);
        assert_eq!(button(Some("4")).unwrap(), MouseButton::Other(4));
        assert!(button(Some("thumb")).is_err());
        let m = modifiers(Some("cmd,shift")).unwrap();
        assert!(m.cmd && m.shift && !m.alt);
        assert!(modifiers(Some("hyper")).is_err());
        assert!(f64_arg("x", "NaN").is_err());
        assert_eq!(mark_index("[12]"), Some(12));
        assert_eq!(mark_index("7"), Some(7));
        assert_eq!(mark_index("button"), None);
    }

    #[test]
    fn app_lookup() {
        let apps = cu_core::mock::MockComputer::new().backend().apps.running_apps().unwrap();
        assert_eq!(find_app(&apps, "mockapp").unwrap().pid, 4242);
        assert_eq!(find_app(&apps, "com.example.MockApp").unwrap().pid, 4242);
        assert_eq!(find_app(&apps, "Mock").unwrap().pid, 4242);
        assert_eq!(find_app(&apps, "4242").unwrap().pid, 4242);
        assert!(matches!(find_app(&apps, "Safari"), Err(Error::NotFound(_))));
    }
}
