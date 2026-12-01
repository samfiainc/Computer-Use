//! HTTP client for the OSWorld guest control server, or a local Linux helper process.
//!
//! The control server (OSWorld's `desktop_env/server/main.py`, a Flask app on guest port 5000)
//! offers `GET /screenshot` and `POST /execute` among others. Everything except the screenshot
//! goes through `/execute`, running [`HELPER_SOURCE`] — a Python script this crate uploads to
//! the guest's `/tmp` the first time it is needed. One helper invocation carries a list of
//! operations, which is how several input events share one HTTP round trip.

use std::io::Read;
#[cfg(target_os = "linux")]
use std::io::{self, BufRead, BufReader, Write};
#[cfg(target_os = "linux")]
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::sync::mpsc::{self, Receiver};
#[cfg(target_os = "linux")]
use std::sync::Mutex;
use std::time::Duration;

use cu_core::{Error, Result};
use serde_json::{json, Value};

/// The helper script that runs inside the guest. See `guest/cu_guest.py`.
pub const HELPER_SOURCE: &str = include_str!("../guest/cu_guest.py");

/// The control server's own deadline for `/execute` is 120 s; allow a little more.
const EXECUTE_TIMEOUT: Duration = Duration::from_secs(130);
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(30);
/// A 1920x1080 screenshot is about 1.5 MB of PNG; refuse anything absurd.
const MAX_BODY: u64 = 256 * 1024 * 1024;
#[cfg(target_os = "linux")]
const MAX_LOCAL_REQUEST: usize = 64 * 1024 * 1024;
#[cfg(target_os = "linux")]
const MAX_LOCAL_REPLY: usize = 256 * 1024 * 1024;
#[cfg(target_os = "linux")]
const LOCAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(130);

/// What `/execute` reports about a finished command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    pub stdout: String,
    pub stderr: String,
    pub returncode: i64,
}

/// A connection to a guest control server or to a local Linux desktop.
pub struct Guest {
    base: String,
    agent: ureq::Agent,
    helper_path: String,
    helper_ready: AtomicBool,
    #[cfg(target_os = "linux")]
    local: Option<Mutex<Option<LocalHelper>>>,
    /// Bumped by everything that can change the guest's UI; caches compare against it.
    generation: AtomicU64,
}

#[cfg(target_os = "linux")]
struct LocalHelper {
    child: Child,
    #[cfg(target_os = "linux")]
    stdin: ChildStdin,
    #[cfg(target_os = "linux")]
    replies: Receiver<io::Result<Vec<u8>>>,
}

#[cfg(target_os = "linux")]
impl LocalHelper {
    fn spawn() -> Result<Self> {
        let python = std::env::var_os("CU_LINUX_PYTHON").unwrap_or_else(|| "python3".into());
        let mut child = Command::new(&python)
            .args(["-u", "-c", HELPER_SOURCE, "--serve"])
            .env("PYTHONUNBUFFERED", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| {
                Error::other(format!(
                    "could not start local Linux helper with {}: {e}",
                    python.to_string_lossy()
                ))
            })?;
        let stdin = child.stdin.take().ok_or_else(|| Error::other("local helper stdin was unavailable"))?;
        let stdout =
            child.stdout.take().ok_or_else(|| Error::other("local helper stdout was unavailable"))?;
        let (sender, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("cu-linux-helper-reader".into())
            .spawn(move || read_replies(stdout, sender))
            .map_err(|e| Error::other(format!("could not start local helper reader: {e}")))?;
        Ok(Self { child, stdin, replies })
    }

    #[cfg(target_os = "linux")]
    fn request(&mut self, request: &[u8]) -> io::Result<Vec<u8>> {
        self.request_with_timeout(request, LOCAL_REQUEST_TIMEOUT)
    }

    #[cfg(target_os = "linux")]
    fn request_with_timeout(&mut self, request: &[u8], timeout: Duration) -> io::Result<Vec<u8>> {
        if request.len() > MAX_LOCAL_REQUEST {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "local helper request exceeds 64 MiB"));
        }
        self.stdin.write_all(request)?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()?;
        match self.replies.recv_timeout(timeout) {
            Ok(reply) => reply,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = self.child.kill();
                let _ = self.child.wait();
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("local helper timed out after {timeout:?}; child was stopped"),
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, "local helper reader stopped"))
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn read_replies(stdout: ChildStdout, sender: mpsc::Sender<io::Result<Vec<u8>>>) {
    let mut stdout = BufReader::new(stdout);
    loop {
        let reply = read_bounded_line(&mut stdout, MAX_LOCAL_REPLY);
        let failed = reply.is_err();
        if sender.send(reply).is_err() || failed {
            return;
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for LocalHelper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(target_os = "linux")]
fn read_bounded_line(reader: &mut impl BufRead, limit: usize) -> io::Result<Vec<u8>> {
    let mut line = Vec::with_capacity(4096);
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "local helper exited before replying"));
        }
        let take = available.iter().position(|byte| *byte == b'\n').map_or(available.len(), |n| n + 1);
        if line.len().saturating_add(take) > limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "local helper reply exceeds 256 MiB"));
        }
        let ended = available.get(take - 1) == Some(&b'\n');
        line.extend_from_slice(&available[..take]);
        reader.consume(take);
        if ended {
            line.pop();
            return Ok(line);
        }
    }
}

impl std::fmt::Debug for Guest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guest").field("base", &self.base).finish_non_exhaustive()
    }
}

/// FNV-1a, to name the uploaded helper after its content.
fn fnv1a(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

fn transport(e: ureq::Error) -> Error {
    match e {
        ureq::Error::Status(code, response) => {
            let body = response.into_string().unwrap_or_default();
            Error::platform(i64::from(code), format!("guest control server: {}", body.trim()))
        }
        ureq::Error::Transport(t) => Error::other(format!("guest control server unreachable: {t}")),
    }
}

impl Guest {
    /// `url` is the control server's base URL, e.g. `http://127.0.0.1:15000`.
    pub fn new(url: &str) -> Self {
        let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(5)).build();
        Self {
            base: url.trim_end_matches('/').to_string(),
            agent,
            helper_path: format!("/tmp/cu_guest_{:016x}.py", fnv1a(HELPER_SOURCE.as_bytes())),
            helper_ready: AtomicBool::new(false),
            #[cfg(target_os = "linux")]
            local: None,
            generation: AtomicU64::new(0),
        }
    }

    /// Start a persistent Python helper using the current Linux X11 display.
    ///
    /// Requires `CU_LINUX_PYTHON` (or `python3` on `PATH`), Xlib, and an accessible `DISPLAY`.
    /// Pillow is needed for screenshots; pyautogui is needed for input; pyatspi and lxml are
    /// needed for accessibility. These optional packages are checked only by their operations.
    /// Requests are serialized through one long-lived Python process; no process is started
    /// for individual operations.
    pub fn local() -> Result<Self> {
        #[cfg(not(target_os = "linux"))]
        return Err(Error::Unsupported("local Linux guests are only supported on Linux".into()));

        #[cfg(target_os = "linux")]
        {
            let guest = Self {
                base: "local".into(),
                agent: ureq::AgentBuilder::new().build(),
                helper_path: String::new(),
                helper_ready: AtomicBool::new(true),
                local: Some(Mutex::new(Some(LocalHelper::spawn()?))),
                generation: AtomicU64::new(0),
            };
            guest.call_one(json!({ "op": "ping" }))?;
            Ok(guest)
        }
    }

    /// Whether this guest uses the persistent local Python helper rather than HTTP.
    pub fn is_local(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.local.is_some()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    pub fn url(&self) -> &str {
        &self.base
    }

    /// The current UI generation; see [`Guest::touch`].
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Record that the guest's UI may have changed (input was sent, an app was launched).
    pub fn touch(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// `GET /screenshot`: the whole screen as PNG bytes (the server draws the cursor in).
    pub fn screenshot_png(&self) -> Result<Vec<u8>> {
        if self.is_local() {
            let encoded = self
                .call_one(json!({ "op": "screenshot" }))?
                .as_str()
                .ok_or_else(|| Error::other("local helper returned a malformed screenshot"))?
                .to_owned();
            return cu_image::base64::decode(&encoded)
                .map_err(|e| Error::other(format!("local helper returned invalid screenshot data: {e}")));
        }
        let response = self
            .agent
            .get(&format!("{}/screenshot", self.base))
            .timeout(SCREENSHOT_TIMEOUT)
            .call()
            .map_err(transport)?;
        let mut body = Vec::with_capacity(2 << 20);
        response.into_reader().take(MAX_BODY).read_to_end(&mut body)?;
        Ok(body)
    }

    /// `POST /execute`: run a command in the guest and wait for it.
    pub fn execute(&self, argv: &[&str]) -> Result<ExecOutput> {
        let response = self
            .agent
            .post(&format!("{}/execute", self.base))
            .timeout(EXECUTE_TIMEOUT)
            .set("Content-Type", "application/json")
            .send_string(&json!({ "command": argv, "shell": false }).to_string())
            .map_err(transport)?;
        let mut body = String::new();
        response.into_reader().take(MAX_BODY).read_to_string(&mut body)?;
        parse_execute(&body)
    }

    fn upload_helper(&self) -> Result<()> {
        let encoded = cu_image::base64::encode(HELPER_SOURCE.as_bytes());
        let writer = "import base64,sys; open(sys.argv[1],'wb').write(base64.b64decode(sys.argv[2]))";
        let out = self.execute(&["python3", "-c", writer, &self.helper_path, &encoded])?;
        if out.returncode != 0 {
            return Err(Error::platform(out.returncode, format!("uploading helper: {}", out.stderr.trim())));
        }
        Ok(())
    }

    /// Run helper operations in one round trip. Returns one result per operation, or the
    /// first operation's error.
    pub fn call(&self, ops: &[Value]) -> Result<Vec<Value>> {
        #[cfg(target_os = "linux")]
        {
            if let Some(local) = &self.local {
                let request = json!({ "ops": ops }).to_string();
                let mut local = local.lock().unwrap_or_else(|e| e.into_inner());
                let Some(helper) = local.as_mut() else {
                    return Err(Error::other("local Linux helper process has stopped"));
                };
                let reply = match helper.request(request.as_bytes()) {
                    Ok(reply) => reply,
                    Err(e) => {
                        *local = None;
                        return Err(Error::other(format!("local Linux helper communication failed: {e}")));
                    }
                };
                let reply: Vec<Value> = serde_json::from_slice(&reply)
                    .map_err(|e| Error::other(format!("local helper returned invalid JSON: {e}")))?;
                return parse_reply_values(reply, ops.len());
            }
        }
        let request = json!({ "ops": ops }).to_string();
        // Two attempts: the second only after re-uploading a helper that has gone missing
        // (the guest was reverted to its snapshot under a long-lived client).
        for attempt in 0..2 {
            if !self.helper_ready.load(Ordering::Relaxed) {
                // The file may already be there from an earlier process; then skip the upload.
                if self.execute(&["test", "-f", &self.helper_path])?.returncode != 0 {
                    self.upload_helper()?;
                }
                self.helper_ready.store(true, Ordering::Relaxed);
            }
            let out = self.execute(&["python3", &self.helper_path, &request])?;
            if out.returncode == 0 && !out.stdout.is_empty() {
                return parse_reply(&out.stdout, ops.len());
            }
            let missing = out.stderr.contains("No such file") || out.stderr.contains("can't open file");
            if missing && attempt == 0 {
                self.helper_ready.store(false, Ordering::Relaxed);
                continue;
            }
            return Err(Error::platform(
                out.returncode,
                format!("guest helper failed: {}", out.stderr.trim().lines().last().unwrap_or("no output")),
            ));
        }
        Err(Error::other("guest helper could not be started"))
    }

    /// Run one helper operation and return its result.
    pub fn call_one(&self, op: Value) -> Result<Value> {
        Ok(self.call(&[op])?.pop().unwrap_or(Value::Null))
    }
}

/// Decode the JSON body of an `/execute` response.
pub fn parse_execute(body: &str) -> Result<ExecOutput> {
    let v: Value = serde_json::from_str(body)
        .map_err(|e| Error::other(format!("guest /execute returned invalid JSON: {e}")))?;
    if v.get("status").and_then(Value::as_str) == Some("error") {
        let message = v.get("message").and_then(Value::as_str).unwrap_or("unknown error");
        return Err(Error::platform(0, format!("guest /execute: {message}")));
    }
    Ok(ExecOutput {
        stdout: v.get("output").and_then(Value::as_str).unwrap_or_default().to_string(),
        stderr: v.get("error").and_then(Value::as_str).unwrap_or_default().to_string(),
        returncode: v.get("returncode").and_then(Value::as_i64).unwrap_or(-1),
    })
}

/// Decode the helper's stdout: a list of `{"ok": true, "result": ..}` / `{"ok": false, ..}`.
pub fn parse_reply(stdout: &str, expected: usize) -> Result<Vec<Value>> {
    let items: Vec<Value> = serde_json::from_str(stdout.trim())
        .map_err(|e| Error::other(format!("guest helper returned invalid JSON: {e}")))?;
    parse_reply_values(items, expected)
}

fn parse_reply_values(items: Vec<Value>, expected: usize) -> Result<Vec<Value>> {
    let mut results = Vec::with_capacity(items.len());
    for item in items {
        if item.get("ok").and_then(Value::as_bool) == Some(true) {
            results.push(item.get("result").cloned().unwrap_or(Value::Null));
        } else {
            let message = item.get("error").and_then(Value::as_str).unwrap_or("unknown error").to_string();
            return Err(match item.get("kind").and_then(Value::as_str).unwrap_or("platform") {
                "not_found" => Error::NotFound(message),
                "stale" => Error::StaleElement(message),
                "unsupported" => Error::Unsupported(message),
                "invalid_argument" => Error::InvalidArgument(message),
                _ => Error::platform(0, message),
            });
        }
    }
    if results.len() != expected {
        return Err(Error::other(format!(
            "guest helper answered {} of {expected} operations",
            results.len()
        )));
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn execute_body() {
        let out = parse_execute(r#"{"status":"success","output":"hi\n","error":"","returncode":0}"#).unwrap();
        assert_eq!(out, ExecOutput { stdout: "hi\n".into(), stderr: String::new(), returncode: 0 });
        let err = parse_execute(r#"{"status":"error","message":"boom"}"#).unwrap_err();
        assert!(err.to_string().contains("boom"));
        assert!(parse_execute("<html>").is_err());
    }

    #[test]
    fn helper_reply_maps_error_kinds() {
        let ok = parse_reply(r#"[{"ok":true,"result":[1,2]},{"ok":true,"result":null}]"#, 2).unwrap();
        assert_eq!(ok, vec![json!([1, 2]), Value::Null]);
        for (kind, code) in [
            ("not_found", "not_found"),
            ("stale", "stale_element"),
            ("unsupported", "unsupported"),
            ("invalid_argument", "invalid_argument"),
            ("platform", "platform"),
        ] {
            let body = format!(r#"[{{"ok":true,"result":1}},{{"ok":false,"kind":"{kind}","error":"x"}}]"#);
            assert_eq!(parse_reply(&body, 2).unwrap_err().code(), code);
        }
        // A reply shorter than the request without an error is a protocol violation.
        assert!(parse_reply(r#"[{"ok":true,"result":1}]"#, 2).is_err());
    }

    #[test]
    fn helper_is_named_after_its_content() {
        let g = Guest::new("http://127.0.0.1:1/");
        assert_eq!(g.url(), "http://127.0.0.1:1");
        assert!(g.helper_path.starts_with("/tmp/cu_guest_") && g.helper_path.ends_with(".py"));
        assert_eq!(g.generation(), 0);
        g.touch();
        assert_eq!(g.generation(), 1);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn local_helper_process_handles_multiple_requests() {
        let mut helper = LocalHelper::spawn().unwrap();
        let request = br#"{"ops":[{"op":"does_not_exist"}]}"#;
        for _ in 0..2 {
            let reply = helper.request(request).unwrap();
            let reply: Vec<Value> = serde_json::from_slice(&reply).unwrap();
            assert_eq!(parse_reply_values(reply, 1).unwrap_err().code(), "invalid_argument");
        }
        assert!(helper.child.try_wait().unwrap().is_none());
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn local_helper_timeout_kills_the_child_without_replay() {
        let source = "import sys,time; sys.stdin.readline(); time.sleep(30)";
        let mut child = Command::new(std::env::var_os("CU_LINUX_PYTHON").unwrap_or_else(|| "python3".into()))
            .args(["-u", "-c", source])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, replies) = mpsc::channel();
        std::thread::spawn(move || read_replies(stdout, sender));
        let mut helper = LocalHelper { child, stdin, replies };
        let error = helper
            .request_with_timeout(br#"{"ops":[{"op":"input"}]}"#, Duration::from_millis(20))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(helper.child.try_wait().unwrap().is_some());
    }
}
