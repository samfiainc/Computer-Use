//! Test harness: drives `Server::serve_io` over in-memory pipes with scripted JSON-RPC.

#![allow(dead_code)]

#[cfg(feature = "wait")]
pub mod app;
pub mod http;

use std::io::{self, BufRead, Read, Write};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_mcp::{Config, Server};
use serde_json::{json, Value};

pub const MODERN: &str = "2026-07-28";

/// The read half of an in-memory pipe.
pub struct PipeReader {
    rx: Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for PipeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = {
            let avail = self.fill_buf()?;
            let n = avail.len().min(out.len());
            out[..n].copy_from_slice(&avail[..n]);
            n
        };
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for PipeReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(chunk) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Err(_) => return Ok(&[]),
            }
        }
        Ok(&self.buf[self.pos..])
    }

    fn consume(&mut self, n: usize) {
        self.pos += n;
    }
}

/// The write half: forwards complete lines.
pub struct LineWriter {
    tx: Sender<String>,
    partial: Vec<u8>,
}

impl Write for LineWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.partial.extend_from_slice(data);
        while let Some(i) = self.partial.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=i).collect();
            let s = String::from_utf8(line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            self.tx.send(s.trim_end().to_string()).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A scripted MCP client connected to an in-process server.
pub struct Client {
    pub mock: MockComputer,
    pub server: Server,
    tx: Option<Sender<Vec<u8>>>,
    rx: Receiver<String>,
    handle: Option<JoinHandle<io::Result<()>>>,
    next_id: i64,
    /// Notifications received while waiting for responses.
    pub notifications: Vec<Value>,
}

/// The configuration most tests run on: no logging, and no settle after actions that do not
/// observe. Those tests pin each tool's own result line, and on the mock (a screen that never
/// changes) every settle would wait out the whole reaction window. `tests/script.rs` covers
/// the default, with settling on.
pub fn quiet() -> Config {
    Config { log_level: None, settle_actions: false, ..Config::default() }
}

/// [`quiet`] with the default settle after every action.
pub fn settling() -> Config {
    Config { log_level: None, ..Config::default() }
}

impl Client {
    pub fn new() -> Self {
        Self::with_config(quiet())
    }

    pub fn with_config(config: Config) -> Self {
        Self::with_mock(MockComputer::new(), config)
    }

    pub fn with_mock(mock: MockComputer, config: Config) -> Self {
        let server = Server::new(mock.backend(), config);
        Self::with_server(mock, server)
    }

    /// A client of an already configured server (`mock` is what the test inspects).
    pub fn with_server(mock: MockComputer, server: Server) -> Self {
        let (in_tx, in_rx) = channel();
        let (out_tx, out_rx) = channel();
        let reader = PipeReader { rx: in_rx, buf: Vec::new(), pos: 0 };
        let writer = LineWriter { tx: out_tx, partial: Vec::new() };
        let s = server.clone();
        let handle = std::thread::spawn(move || s.serve_io(reader, writer));
        Self {
            mock,
            server,
            tx: Some(in_tx),
            rx: out_rx,
            handle: Some(handle),
            next_id: 0,
            notifications: Vec::new(),
        }
    }

    pub fn send_raw(&self, line: &str) {
        let mut bytes = line.as_bytes().to_vec();
        bytes.push(b'\n');
        self.tx.as_ref().expect("open").send(bytes).expect("server alive");
    }

    pub fn send(&self, v: &Value) {
        self.send_raw(&v.to_string());
    }

    /// Next message from the server, or panic after 5 s.
    pub fn recv(&self) -> Value {
        self.recv_timeout(Duration::from_secs(5)).expect("timed out waiting for the server")
    }

    pub fn recv_timeout(&self, t: Duration) -> Option<Value> {
        self.rx.recv_timeout(t).ok().map(|s| serde_json::from_str(&s).expect("server wrote invalid JSON"))
    }

    pub fn next_id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }

    /// Read until the response with `id`, stashing notifications.
    pub fn wait_response(&mut self, id: &Value) -> Value {
        loop {
            let m = self.recv();
            if m.get("id") == Some(id) && (m.get("result").is_some() || m.get("error").is_some()) {
                return m;
            }
            assert!(m.get("method").is_some(), "unexpected message {m}");
            self.notifications.push(m);
        }
    }

    /// Send a request with exactly these params; return the whole response.
    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = json!(self.next_id());
        let mut msg = json!({ "jsonrpc": "2.0", "id": id, "method": method });
        if !params.is_null() {
            msg["params"] = params;
        }
        self.send(&msg);
        self.wait_response(&id)
    }

    /// A modern (2026-07-28) request: adds the required `_meta`.
    pub fn modern(&mut self, method: &str, params: Value) -> Value {
        self.request(method, with_meta(params, json!({})))
    }

    /// Call a tool (modern) and return `result`, panicking on a JSON-RPC error.
    pub fn call(&mut self, tool: &str, args: Value) -> Value {
        let r = self.modern("tools/call", json!({ "name": tool, "arguments": args }));
        assert!(r.get("error").is_none(), "{tool} failed: {r}");
        r["result"].clone()
    }

    /// Call a tool and assert it succeeded (isError false).
    pub fn ok(&mut self, tool: &str, args: Value) -> Value {
        let r = self.call(tool, args.clone());
        assert_eq!(r["isError"], false, "{tool}({args}) returned an error: {}", text(&r));
        r
    }

    /// Call a tool and assert it reported a tool error; return the message.
    pub fn tool_error(&mut self, tool: &str, args: Value) -> String {
        let r = self.call(tool, args.clone());
        assert_eq!(r["isError"], true, "{tool}({args}) should fail: {r}");
        text(&r)
    }

    /// Legacy handshake.
    pub fn initialize(&mut self, version: &str) -> Value {
        let r = self.request(
            "initialize",
            json!({ "protocolVersion": version, "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }),
        );
        self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        r
    }

    /// Close stdin and wait for the server loop to exit.
    pub fn close(mut self) -> io::Result<()> {
        self.tx.take();
        self.handle.take().expect("running").join().expect("server thread panicked")
    }
}

/// Merge the modern `_meta` fields (plus `extra`) into `params`.
pub fn with_meta(params: Value, extra: Value) -> Value {
    let mut p = if params.is_null() { json!({}) } else { params };
    let mut meta = json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "0" },
    });
    if let Value::Object(e) = extra {
        meta.as_object_mut().unwrap().extend(e);
    }
    p["_meta"] = meta;
    p
}

/// All text blocks of a tool result, joined.
pub fn text(result: &Value) -> String {
    result["content"]
        .as_array()
        .map(|c| c.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}
