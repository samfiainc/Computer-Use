//! Helpers for running the built `cu` binary. Every invocation is pinned to the mock computer
//! (or to a mock daemon on a private socket), so these tests never touch the real machine.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use serde_json::Value;

pub const BIN: &str = env!("CARGO_BIN_EXE_cu");

/// A fresh private directory under the system temp dir (short enough for socket paths).
pub fn temp_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("cucli-{label}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

/// A `cu` command with a hermetic environment: no daemon socket that could exist, no policy.
pub fn command() -> Command {
    let mut c = Command::new(BIN);
    c.env_remove("CU_MOCK")
        .env_remove("CU_POLICY")
        .env_remove("CU_OSWORLD_URL")
        .env_remove("CU_OSWORLD_VNC")
        .env("CU_DAEMON_SOCKET", "/nonexistent/cu-cli-tests/daemon.sock")
        .env("CU_MCP_LOG", "off")
        .stdin(Stdio::null());
    c
}

/// Run `cu --mock <args>`.
pub fn mock(args: &[&str]) -> Output {
    command().arg("--mock").args(args).output().unwrap()
}

/// Run a `cu` command with exactly these args (callers add `--mock` or a mock daemon socket).
pub fn raw(args: &[&str]) -> Output {
    command().args(args).output().unwrap()
}

pub fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

pub fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

pub fn code(o: &Output) -> i32 {
    o.status.code().unwrap_or(-1)
}

/// Parse stdout as exactly one JSON document on one line.
pub fn json_of(o: &Output) -> Value {
    let out = stdout(o);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 1, "expected one JSON line, got:\n{out}\nstderr:\n{}", stderr(o));
    serde_json::from_str(lines[0]).unwrap_or_else(|e| panic!("bad JSON ({e}): {out}"))
}

/// `cu --mock --json <args>`, asserting success; returns the whole envelope.
pub fn mock_json(args: &[&str]) -> Value {
    let mut full = vec!["--json"];
    full.extend_from_slice(args);
    let o = mock(&full);
    let v = json_of(&o);
    assert_eq!(code(&o), 0, "{args:?} failed: {v}");
    assert_eq!(v["ok"], true, "{v}");
    v
}

/// The mock events of an envelope, joined for substring assertions.
pub fn events(v: &Value) -> String {
    v["mock_events"]
        .as_array()
        .map(|a| a.iter().map(|e| e.as_str().unwrap_or("")).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}

pub fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, text).unwrap();
    p
}
