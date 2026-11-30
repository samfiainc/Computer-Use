//! Child processes: the resident servers (daemon, MCP stdio) that T1 cases talk to, and the
//! one-shot processes that T2 and cold cases spawn.
//!
//! Servers run in a **separate process** (this same binary, hidden subcommands), so a T1
//! number includes real cross-process IPC, not a thread hop. Children given the system backend
//! always get the [`crate::safe::read_only`] wrapper.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use cu_core::Backend;
use serde_json::{json, Value};

use crate::ops::OnceReport;
use crate::runner::Outcome;
use crate::schema::Legs;

/// Which backend a server child runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    /// `cu_core::mock::MockComputer`: isolates protocol and transport overhead.
    Mock,
    /// The macOS system backend, read-only.
    System,
}

impl BackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BackendKind::Mock => "mock",
            BackendKind::System => "system",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "mock" => Some(BackendKind::Mock),
            "system" => Some(BackendKind::System),
            _ => None,
        }
    }

    /// Build the backend (read-only for the system one).
    pub fn backend(self) -> cu_core::Result<Backend> {
        match self {
            BackendKind::Mock => Ok(cu_core::mock::MockComputer::new().backend()),
            BackendKind::System => crate::safe::system_read_only(),
        }
    }
}

/// Body of `cu-bench __daemon <socket> <mock|system>`: serve until told to shut down.
pub fn serve_daemon(socket: &Path, kind: BackendKind) -> cu_core::Result<()> {
    let config = cu_daemon::ServerConfig {
        allow_client_shutdown: true,
        idle_timeout: Some(Duration::from_secs(600)),
        ..cu_daemon::ServerConfig::at(socket)
    };
    cu_daemon::Server::bind(kind.backend()?, config)?.run()
}

/// Body of `cu-bench __mcp <mock|system>`: MCP over this process's stdin/stdout.
pub fn serve_mcp(kind: BackendKind) -> std::io::Result<()> {
    let backend = kind.backend().map_err(std::io::Error::other)?;
    let config = cu_mcp::Config { log_level: None, ..cu_mcp::Config::default() };
    cu_mcp::Server::new(backend, config).serve_stdio()
}

/// A daemon child process and a connected client.
pub struct DaemonChild {
    child: Child,
    socket: PathBuf,
    pub client: std::sync::Arc<cu_daemon::Client>,
}

impl DaemonChild {
    /// Start `exe __daemon` on a fresh socket in the temp dir and connect to it.
    pub fn spawn(exe: &Path, kind: BackendKind) -> std::io::Result<DaemonChild> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let socket = std::env::temp_dir().join(format!(
            "cu-bench-{}-{}-{}.sock",
            std::process::id(),
            kind.as_str(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&socket);
        let mut child = Command::new(exe)
            .arg("__daemon")
            .arg(&socket)
            .arg(kind.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if socket.exists() {
                if let Ok(c) = cu_daemon::Client::connect(&socket) {
                    return Ok(DaemonChild { child, socket, client: std::sync::Arc::new(c) });
                }
            }
            if let Some(status) = child.try_wait()? {
                return Err(std::io::Error::other(format!("daemon exited early: {status}")));
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                return Err(std::io::Error::other("daemon did not come up within 20 s"));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The Unix socket the daemon listens on.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The daemon as an ordinary `Backend` (each call is one round trip).
    pub fn backend(&self) -> Backend {
        self.client.backend()
    }
}

impl Drop for DaemonChild {
    fn drop(&mut self) {
        let _ = self.client.shutdown_daemon();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// An MCP stdio server child and a minimal synchronous client.
pub struct McpChild {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    line: String,
}

/// MCP protocol version the client speaks (the `initialize`-based revision most clients use).
pub const MCP_VERSION: &str = "2025-06-18";

impl McpChild {
    /// Start `exe __mcp` and complete the `initialize` handshake.
    pub fn spawn(exe: &Path, kind: BackendKind) -> std::io::Result<McpChild> {
        let mut child = Command::new(exe)
            .arg("__mcp")
            .arg(kind.as_str())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin"))?;
        let stdout = BufReader::new(child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout"))?);
        let mut c = McpChild { child, stdin, stdout, next_id: 1, line: String::with_capacity(1 << 16) };
        c.request(
            "initialize",
            json!({
                "protocolVersion": MCP_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "cu-bench", "version": env!("CARGO_PKG_VERSION") }
            }),
        )?;
        c.notify("notifications/initialized")?;
        Ok(c)
    }

    fn notify(&mut self, method: &str) -> std::io::Result<()> {
        let msg = json!({ "jsonrpc": "2.0", "method": method }).to_string();
        self.stdin.write_all(msg.as_bytes())?;
        self.stdin.write_all(b"\n")?;
        self.stdin.flush()
    }

    /// Send one request and wait for its response (notifications in between are skipped).
    /// Returns the `result`, or an error carrying the JSON-RPC error.
    pub fn request(&mut self, method: &str, params: Value) -> std::io::Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string();
        msg.push('\n');
        self.stdin.write_all(msg.as_bytes())?;
        self.stdin.flush()?;
        loop {
            self.line.clear();
            if self.stdout.read_line(&mut self.line)? == 0 {
                return Err(std::io::Error::other("MCP server closed stdout"));
            }
            let v: Value = serde_json::from_str(&self.line).map_err(std::io::Error::other)?;
            if v.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(e) = v.get("error") {
                return Err(std::io::Error::other(format!("JSON-RPC error: {e}")));
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Size in bytes of the last response line (for payload accounting).
    pub fn last_response_len(&self) -> usize {
        self.line.len()
    }

    /// `tools/call` and fail if the tool reports `isError`.
    pub fn call_tool(&mut self, name: &str, args: Value) -> std::io::Result<Value> {
        let r = self.request("tools/call", json!({ "name": name, "arguments": args }))?;
        if r.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(std::io::Error::other(format!("tool {name} failed: {r}")));
        }
        Ok(r)
    }
}

impl Drop for McpChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Spawn `argv` once and time it from spawn to exit (stdout captured, stderr discarded).
/// The returned duration includes reading the child's stdout.
pub fn time_spawn(argv: &[String]) -> std::io::Result<(Duration, std::process::Output)> {
    let (program, args) = argv.split_first().ok_or_else(|| std::io::Error::other("empty argv"))?;
    let start = Instant::now();
    let out = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output()?;
    Ok((start.elapsed(), out))
}

/// T2: run `exe __once <op>` and time the whole process.
pub fn spawn_once_outcome(exe: &Path, op: &str) -> Outcome {
    let argv = [exe.display().to_string(), "__once".into(), op.into()];
    match time_spawn(&argv) {
        Ok((d, out)) => match parse_once(&out.stdout) {
            Some(rep) if rep.ok => Outcome {
                bytes: rep.bytes,
                tokens: rep.tokens,
                legs: Some(Legs { e2e: d.as_nanos() as u64, ..Legs::default() }),
                ..Outcome::ok()
            },
            Some(rep) => Outcome::err(rep.error.unwrap_or_else(|| "failed".into())),
            None => Outcome::err(format!("unparseable output (status {})", out.status)),
        },
        Err(e) => Outcome::err(e),
    }
}

/// Cold: run `exe __once <op>` and take the child's own measurement of its first call.
pub fn cold_outcome(exe: &Path, op: &str) -> Outcome {
    let argv = [exe.display().to_string(), "__once".into(), op.into()];
    match time_spawn(&argv) {
        Ok((_, out)) => match parse_once(&out.stdout) {
            Some(rep) if rep.ok => Outcome {
                bytes: rep.bytes,
                tokens: rep.tokens,
                legs: Some(Legs { e2e: rep.first_ns, ..Legs::default() }),
                ..Outcome::ok()
            },
            Some(rep) => Outcome::err(rep.error.unwrap_or_else(|| "failed".into())),
            None => Outcome::err(format!("unparseable output (status {})", out.status)),
        },
        Err(e) => Outcome::err(e),
    }
}

/// Parse the last JSON line of a `__once` child's stdout.
pub fn parse_once(stdout: &[u8]) -> Option<OnceReport> {
    let text = std::str::from_utf8(stdout).ok()?;
    serde_json::from_str(text.lines().rev().find(|l| !l.trim().is_empty())?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_once_reports() {
        let line = br#"{"op":"noop","ok":true,"backend_ns":null,"first_ns":42,"second_ns":7,"bytes":null,"tokens":null,"error":null}"#;
        let mut out = b"noise\n".to_vec();
        out.extend_from_slice(line);
        out.push(b'\n');
        let r = parse_once(&out).unwrap();
        assert_eq!((r.first_ns, r.second_ns), (42, Some(7)));
        assert!(parse_once(b"garbage").is_none());
        assert_eq!(BackendKind::parse("mock"), Some(BackendKind::Mock));
        assert_eq!(BackendKind::parse("x"), None);
    }

    #[test]
    fn spawn_timing_works() {
        let argv: Vec<String> = if cfg!(windows) {
            ["cmd.exe", "/d", "/c", "echo", "hi"].map(String::from).into()
        } else {
            ["/bin/sh", "-c", "echo hi"].map(String::from).into()
        };
        let (d, out) = time_spawn(&argv).unwrap();
        assert!(out.status.success());
        assert!(d > Duration::ZERO);
        assert!(time_spawn(&[]).is_err());
    }
}
