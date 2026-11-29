//! [`AppControl`] over the guest: windows from X11 (EWMH), launching through desktop entries.

use std::sync::Arc;

use cu_core::{AppControl, AppInfo, Error, Pid, Rect, Result, WindowId, WindowInfo};
use serde_json::{json, Value};

use crate::guest::Guest;

/// Applications and windows of the guest's X session.
#[derive(Debug, Clone)]
pub struct GuestApps {
    guest: Arc<Guest>,
}

fn int(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A helper window record's bounds in screen points.
pub fn window_bounds(w: &Value) -> Rect {
    Rect::new(int(w, "x") as f64, int(w, "y") as f64, int(w, "width") as f64, int(w, "height") as f64)
}

/// The helper's window list (front to back) as [`WindowInfo`]s.
///
/// The desktop-icons window gets layer -1 and docks layer 1, so "normal windows" is `layer == 0`
/// as on macOS.
pub fn parse_windows(list: &Value) -> Vec<WindowInfo> {
    list.as_array()
        .into_iter()
        .flatten()
        .map(|w| WindowInfo {
            id: WindowId(int(w, "id") as u32),
            pid: int(w, "pid") as Pid,
            app_name: text(w, "class").to_string(),
            title: text(w, "title").to_string(),
            bounds: window_bounds(w),
            layer: match text(w, "type") {
                "desktop" => -1,
                "dock" => 1,
                _ => 0,
            },
            on_screen: w.get("hidden").and_then(Value::as_bool) != Some(true),
        })
        .collect()
}

/// One [`AppInfo`] per process that owns a window, in front-to-back order of its first window.
pub fn parse_apps(list: &Value) -> Vec<AppInfo> {
    let mut apps: Vec<AppInfo> = Vec::new();
    for w in list.as_array().into_iter().flatten() {
        let pid = int(w, "pid") as Pid;
        let active = w.get("active").and_then(Value::as_bool) == Some(true);
        let hidden = w.get("hidden").and_then(Value::as_bool) == Some(true);
        if let Some(app) = apps.iter_mut().find(|a| a.pid == pid) {
            app.active |= active;
            app.hidden &= hidden;
            continue;
        }
        apps.push(AppInfo {
            pid,
            name: text(w, "class").to_string(),
            bundle_id: Some(text(w, "instance").to_string()).filter(|s| !s.is_empty()),
            path: None,
            active,
            hidden,
        });
    }
    apps
}

impl GuestApps {
    pub fn new(guest: Arc<Guest>) -> Self {
        Self { guest }
    }

    fn list(&self) -> Result<Value> {
        self.guest.call_one(json!({ "op": "windows" }))
    }

    fn act(&self, op: Value) -> Result<Value> {
        self.guest.touch();
        let result = self.guest.call_one(op);
        self.guest.touch();
        result
    }
}

impl AppControl for GuestApps {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        Ok(parse_apps(&self.list()?))
    }

    fn frontmost_app(&self) -> Result<AppInfo> {
        let apps = parse_apps(&self.list()?);
        // With nothing focused (bare desktop) the frontmost window's owner stands in.
        let front = apps.iter().position(|a| a.active).unwrap_or(0);
        apps.into_iter().nth(front).ok_or_else(|| Error::NotFound("no application has a window".into()))
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(parse_windows(&self.list()?))
    }

    fn launch(&self, app: &str) -> Result<Pid> {
        let v = self.act(json!({ "op": "launch", "app": app, "wait": 10.0 }))?;
        Ok(int(&v, "pid") as Pid)
    }

    fn activate(&self, pid: Pid) -> Result<()> {
        self.act(json!({ "op": "activate", "pid": pid })).map(|_| ())
    }

    fn quit(&self, pid: Pid) -> Result<()> {
        self.act(json!({ "op": "quit", "pid": pid })).map(|_| ())
    }

    fn focus_window(&self, id: WindowId) -> Result<()> {
        self.act(json!({ "op": "focus_window", "id": id.0 })).map(|_| ())
    }

    fn open(&self, target: &str) -> Result<()> {
        self.act(json!({ "op": "open", "target": target })).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/windows_chromium.json")).unwrap()
    }

    #[test]
    fn windows_front_to_back() {
        let windows = parse_windows(&fixture());
        assert_eq!(windows.len(), 4);
        assert_eq!(windows[0].app_name, "Chromium");
        assert_eq!(windows[0].title, "Example Domain - Chromium");
        assert_eq!(windows[0].bounds, Rect::new(70.0, 64.0, 1850.0, 1016.0));
        assert_eq!(windows[0].layer, 0);
        assert!(windows.iter().all(|w| w.on_screen && w.id.0 != 0));
        // The desktop-icons window is last and below the normal layer.
        let desktop = windows.last().unwrap();
        assert_eq!((desktop.app_name.as_str(), desktop.layer), ("Gjs", -1));
        assert_eq!(desktop.bounds, Rect::new(0.0, 0.0, 1920.0, 1080.0));
    }

    #[test]
    fn apps_are_window_owners() {
        let apps = parse_apps(&fixture());
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        // Two Calc windows collapse into one application.
        assert_eq!(names, ["Chromium", "libreoffice-calc", "Gjs"]);
        assert!(apps[0].active && !apps[1].active);
        assert_eq!(apps[1].bundle_id.as_deref(), Some("libreoffice"));
        assert!(apps.iter().all(|a| a.pid > 0 && !a.hidden));
        assert!(parse_apps(&json!([])).is_empty());
    }
}
