//! Client for the CUTestApp control socket (`testapp/PROTOCOL.md`, protocol version 1).
//!
//! JSON lines over a Unix stream socket. The fixture journals every input event it dequeues
//! with `CLOCK_UPTIME_RAW` timestamps — the same clock as [`crate::env::uptime_ns`] — which is
//! what makes inject → deliver → render → observe legs measurable from outside the app.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use cu_core::Rect;
use serde::Deserialize;
use serde_json::{json, Value};

/// Default socket path: `$CU_TESTAPP_SOCKET`, else `/tmp/cu-testapp-<uid>.sock`.
pub fn default_socket() -> PathBuf {
    if let Some(p) = std::env::var_os("CU_TESTAPP_SOCKET") {
        return PathBuf::from(p);
    }
    #[cfg(unix)]
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    #[cfg(not(unix))]
    let uid = 0;
    PathBuf::from(format!("/tmp/cu-testapp-{uid}.sock"))
}

/// Reply to `ping`.
#[derive(Debug, Clone, Deserialize)]
pub struct Ping {
    pub pid: i32,
    pub protocol: u32,
    pub last_seq: u64,
    #[serde(default)]
    pub window_mode: String,
    pub t_ns: u64,
}

/// Reply to `query`.
#[derive(Debug, Clone, Deserialize)]
pub struct Control {
    pub id: String,
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub screen_frame: Option<Rect>,
    #[serde(default)]
    pub visible: bool,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub focused: bool,
}

/// One window in `window_info`.
#[derive(Debug, Clone, Deserialize)]
pub struct FixtureWindow {
    pub name: String,
    /// The CGWindowID.
    #[serde(default)]
    pub number: u32,
    pub content_frame: Rect,
    #[serde(default)]
    pub visible: bool,
    #[serde(default)]
    pub key: bool,
    #[serde(default)]
    pub occluded: bool,
    #[serde(default)]
    pub miniaturized: bool,
}

/// Reply to `window_info`.
#[derive(Debug, Clone, Deserialize)]
pub struct WindowInfo {
    pub pid: i32,
    pub active: bool,
    pub windows: Vec<FixtureWindow>,
}

impl WindowInfo {
    /// The main window, if present.
    pub fn main(&self) -> Option<&FixtureWindow> {
        self.windows.iter().find(|w| w.name == "main")
    }
}

/// A connected fixture client. One request at a time; open another for concurrency.
pub struct Fixture {
    writer: std::os::unix::net::UnixStream,
    reader: BufReader<std::os::unix::net::UnixStream>,
    line: String,
}

fn bad(msg: impl Into<String>) -> std::io::Error {
    std::io::Error::other(msg.into())
}

impl Fixture {
    /// Connect to the fixture's socket.
    pub fn connect(path: &Path) -> std::io::Result<Fixture> {
        let s = std::os::unix::net::UnixStream::connect(path)?;
        s.set_read_timeout(Some(std::time::Duration::from_secs(15)))?;
        Ok(Fixture { writer: s.try_clone()?, reader: BufReader::new(s), line: String::new() })
    }

    /// Send one command and return the reply object. Fails on `"ok": false`.
    pub fn request(&mut self, cmd: Value) -> std::io::Result<Value> {
        let mut text = cmd.to_string();
        text.push('\n');
        self.writer.write_all(text.as_bytes())?;
        self.line.clear();
        if self.reader.read_line(&mut self.line)? == 0 {
            return Err(bad("fixture closed the connection"));
        }
        let v: Value = serde_json::from_str(&self.line).map_err(bad_json)?;
        if v.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(bad(format!("fixture error: {}", v.get("error").unwrap_or(&v))));
        }
        Ok(v)
    }

    pub fn ping(&mut self) -> std::io::Result<Ping> {
        serde_json::from_value(self.request(json!({"cmd": "ping"}))?).map_err(bad_json)
    }

    pub fn query(&mut self, id: &str) -> std::io::Result<Control> {
        serde_json::from_value(self.request(json!({"cmd": "query", "id": id}))?).map_err(bad_json)
    }

    pub fn window_info(&mut self) -> std::io::Result<WindowInfo> {
        serde_json::from_value(self.request(json!({"cmd": "window_info"}))?).map_err(bad_json)
    }

    /// Reset the UI to launch state and clear the journal. Returns the new `last_seq`.
    pub fn reset(&mut self) -> std::io::Result<u64> {
        let v = self.request(json!({"cmd": "reset"}))?;
        v.get("last_seq").and_then(Value::as_u64).ok_or_else(|| bad("reset: no last_seq"))
    }

    /// Turn the latency probe on or off.
    pub fn probe(&mut self, enabled: bool) -> std::io::Result<()> {
        self.request(json!({"cmd": "probe", "enabled": enabled})).map(|_| ())
    }

    /// The first journal record after `since` matching `type` (and `id`), or `None` on timeout.
    pub fn wait(
        &mut self,
        since: u64,
        kind: &str,
        id: Option<&str>,
        timeout_ms: u64,
    ) -> std::io::Result<Option<Value>> {
        let mut cmd = json!({"cmd": "wait", "since": since, "type": kind, "timeout_ms": timeout_ms});
        if let Some(id) = id {
            cmd["id"] = json!(id);
        }
        match self.request(cmd) {
            Ok(v) => Ok(v.get("event").cloned()),
            Err(e) if e.to_string().contains("timeout") => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Journal records after `since` of the given types, oldest first.
    pub fn read(&mut self, since: u64, types: &[&str]) -> std::io::Result<Vec<Value>> {
        let v = self.request(json!({"cmd": "read", "since": since, "types": types}))?;
        Ok(v.get("events").and_then(Value::as_array).cloned().unwrap_or_default())
    }
}

fn bad_json(e: serde_json::Error) -> std::io::Error {
    bad(format!("unexpected fixture reply: {e}"))
}

/// `t_ns` of a journal record.
pub fn t_ns(record: &Value) -> Option<u64> {
    record.get("t_ns").and_then(Value::as_u64)
}

/// Probe colours in cycle order, as sRGB.
pub const PROBE_COLORS: [(&str, [u8; 3]); 4] =
    [("red", [255, 0, 0]), ("green", [0, 255, 0]), ("blue", [0, 0, 255]), ("white", [255, 255, 255])];

/// The probe colour after `flips` flips (flip 1 is red), per the README cycle.
pub fn probe_color_after(flips: u64) -> &'static str {
    if flips == 0 {
        "idle"
    } else {
        PROBE_COLORS[((flips - 1) % 4) as usize].0
    }
}

/// Nearest probe colour to a captured pixel (captures go through colour management, so exact
/// equality is not expected). Grey (`#808080`) classifies as `idle`.
pub fn classify_probe_pixel(rgb: [u8; 3]) -> &'static str {
    let dist = |c: [u8; 3]| -> u32 {
        (0..3).map(|i| (i32::from(rgb[i]) - i32::from(c[i])).unsigned_abs().pow(2)).sum()
    };
    let mut best = ("idle", dist([128, 128, 128]));
    for (name, c) in PROBE_COLORS {
        let d = dist(c);
        if d < best.1 {
            best = (name, d);
        }
    }
    best.0
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    #[test]
    fn colours() {
        assert_eq!(probe_color_after(0), "idle");
        assert_eq!(probe_color_after(1), "red");
        assert_eq!(probe_color_after(4), "white");
        assert_eq!(probe_color_after(5), "red");
        assert_eq!(classify_probe_pixel([250, 20, 30]), "red");
        assert_eq!(classify_probe_pixel([40, 230, 60]), "green");
        assert_eq!(classify_probe_pixel([10, 50, 240]), "blue");
        assert_eq!(classify_probe_pixel([245, 245, 245]), "white");
        assert_eq!(classify_probe_pixel([130, 128, 126]), "idle");
    }

    /// A fake fixture speaking the protocol on a temp socket.
    #[test]
    fn client_against_fake_fixture() {
        let path = std::env::temp_dir().join(format!("cu-bench-fix-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut w = s;
            let mut line = String::new();
            while r.read_line(&mut line).unwrap() > 0 {
                let req: Value = serde_json::from_str(&line).unwrap();
                let reply = match req["cmd"].as_str().unwrap() {
                    "ping" => {
                        json!({"ok": true, "pid": 77, "protocol": 1, "last_seq": 12, "window_mode": "normal", "t_ns": 5})
                    }
                    "query" => {
                        json!({"ok": true, "id": req["id"], "value": 3, "screen_frame": {"x": 60, "y": 100, "width": 120, "height": 32}, "visible": true, "enabled": true, "focused": false})
                    }
                    "window_info" => {
                        json!({"ok": true, "pid": 77, "active": true, "windows": [{"name": "main", "number": 9, "content_frame": {"x": 40, "y": 80, "width": 1100, "height": 760}, "visible": true, "key": true, "occluded": false}]})
                    }
                    "wait" if req["since"] == 99 => json!({"ok": false, "error": "timeout"}),
                    "wait" => {
                        json!({"ok": true, "event": {"seq": 13, "type": "action", "t_ns": 1234, "id": "push_button", "value": 1}})
                    }
                    "read" => {
                        json!({"ok": true, "events": [{"seq": 13, "type": "mouse_down", "t_ns": 1000}], "last_seq": 13})
                    }
                    "reset" => json!({"ok": true, "last_seq": 20}),
                    _ => json!({"ok": false, "error": "unknown command"}),
                };
                w.write_all(format!("{reply}\n").as_bytes()).unwrap();
                line.clear();
            }
        });
        let mut f = Fixture::connect(&path).unwrap();
        let p = f.ping().unwrap();
        assert_eq!((p.pid, p.last_seq, p.protocol), (77, 12, 1));
        let c = f.query("push_button").unwrap();
        assert_eq!(c.screen_frame.unwrap().center(), cu_core::Point::new(120.0, 116.0));
        let wi = f.window_info().unwrap();
        assert!(wi.main().unwrap().key);
        let ev = f.wait(12, "action", Some("push_button"), 100).unwrap().unwrap();
        assert_eq!(t_ns(&ev), Some(1234));
        assert!(f.wait(99, "action", None, 1).unwrap().is_none(), "timeout is None, not an error");
        assert_eq!(f.read(12, &["mouse_down"]).unwrap().len(), 1);
        assert_eq!(f.reset().unwrap(), 20);
        assert!(f.request(json!({"cmd": "nope"})).is_err());
        drop(f);
        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }
}
