//! Streamable HTTP transport on an ephemeral localhost port, driven by a raw HTTP/1.1 client.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use common::{quiet, with_meta, MODERN};
use cu_core::mock::MockComputer;
use cu_mcp::{HttpConfig, HttpHandle, Server};
use serde_json::{json, Value};

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("bad JSON ({e}): {}", String::from_utf8_lossy(&self.body)))
    }

    /// Parse an SSE body into its `data:` payloads.
    fn events(&self) -> Vec<Value> {
        String::from_utf8_lossy(&self.body)
            .split("\n\n")
            .filter_map(|ev| ev.lines().find_map(|l| l.strip_prefix("data: ")))
            .map(|d| serde_json::from_str(d).unwrap())
            .collect()
    }
}

fn read_resp(r: &mut BufReader<TcpStream>) -> Resp {
    let mut line = String::new();
    r.read_line(&mut line).unwrap();
    let status: u16 =
        line.split(' ').nth(1).unwrap_or_else(|| panic!("bad status line {line:?}")).parse().unwrap();
    let mut headers = Vec::new();
    loop {
        line.clear();
        r.read_line(&mut line).unwrap();
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        let (k, v) = l.split_once(':').unwrap();
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let mut resp = Resp { status, headers, body: Vec::new() };
    match resp.header("content-length").map(|v| v.parse::<usize>().unwrap()) {
        Some(n) => {
            resp.body.resize(n, 0);
            r.read_exact(&mut resp.body).unwrap();
        }
        None => {
            r.read_to_end(&mut resp.body).unwrap();
        }
    }
    resp
}

struct Http {
    addr: SocketAddr,
    handle: Option<HttpHandle>,
    mock: MockComputer,
}

impl Http {
    fn start(config: HttpConfig) -> Self {
        let mock = MockComputer::new();
        let server = Server::new(mock.backend(), quiet());
        let handle =
            server.serve_http(HttpConfig { addr: "127.0.0.1:0".parse().unwrap(), ..config }).unwrap();
        Self { addr: handle.local_addr(), handle: Some(handle), mock }
    }

    fn connect(&self) -> BufReader<TcpStream> {
        let s = TcpStream::connect(self.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        BufReader::new(s)
    }

    fn send(conn: &mut BufReader<TcpStream>, method: &str, path: &str, headers: &[(&str, &str)], body: &str) {
        let mut req = format!("{method} {path} HTTP/1.1\r\nContent-Length: {}\r\n", body.len());
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
            req.push_str("Host: 127.0.0.1\r\n");
        }
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(body);
        conn.get_mut().write_all(req.as_bytes()).unwrap();
    }

    fn raw(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Resp {
        let mut c = self.connect();
        Self::send(&mut c, method, path, headers, body);
        read_resp(&mut c)
    }

    /// POST a JSON-RPC message with JSON content type and the standard Accept header.
    fn post(&self, extra: &[(&str, &str)], body: &Value) -> Resp {
        let mut h =
            vec![("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")];
        h.extend_from_slice(extra);
        self.raw("POST", "/mcp", &h, &body.to_string())
    }

    /// A modern request with correct headers.
    fn modern(&self, id: i64, method: &str, params: Value, name: Option<&str>) -> Resp {
        let body =
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": with_meta(params, json!({})) });
        let mut h = vec![("MCP-Protocol-Version", MODERN), ("Mcp-Method", method)];
        if let Some(n) = name {
            h.push(("Mcp-Name", n));
        }
        self.post(&h, &body)
    }
}

impl Drop for Http {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.shutdown();
        }
    }
}

fn rpc(id: i64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

#[test]
fn modern_requests_with_headers() {
    let h = Http::start(HttpConfig::default());
    let r = h.modern(1, "tools/list", json!({}), None);
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("application/json"));
    let v = r.json();
    assert_eq!(v["result"]["resultType"], "complete");
    assert!(v["result"]["tools"].as_array().unwrap().len() > 10);

    let r = h.modern(
        2,
        "tools/call",
        json!({ "name": "click", "arguments": { "x": 10, "y": 10 } }),
        Some("click"),
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["result"]["isError"], false);
    assert_eq!(h.mock.events().len(), 3);

    let r = h.modern(3, "resources/read", json!({ "uri": "computer://apps" }), Some("computer://apps"));
    assert_eq!(r.json()["result"]["contents"][0]["mimeType"], "application/json");

    let r = h.modern(4, "server/discover", json!({}), None);
    assert_eq!(r.json()["result"]["supportedVersions"][0], MODERN);
    // Session ids are ignored and never minted.
    assert!(r.header("mcp-session-id").is_none());
}

#[test]
fn header_validation() {
    let h = Http::start(HttpConfig::default());
    let body = rpc(1, "tools/list", with_meta(json!({}), json!({})));
    // Missing Mcp-Method.
    let r = h.post(&[("MCP-Protocol-Version", MODERN)], &body);
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], -32020);
    // Missing protocol version header.
    let r = h.post(&[("Mcp-Method", "tools/list")], &body);
    assert_eq!((r.status, r.json()["error"]["code"].as_i64()), (400, Some(-32020)));
    // Method mismatch.
    let r = h.post(&[("MCP-Protocol-Version", MODERN), ("Mcp-Method", "tools/call")], &body);
    assert_eq!(r.json()["error"]["code"], -32020);
    // Version mismatch between header and body.
    let r = h.post(&[("MCP-Protocol-Version", "2025-11-25"), ("Mcp-Method", "tools/list")], &body);
    assert_eq!(r.json()["error"]["code"], -32020);
    // Mcp-Name missing / mismatched / base64-encoded.
    let call = rpc(2, "tools/call", with_meta(json!({ "name": "list_apps", "arguments": {} }), json!({})));
    let base = [("MCP-Protocol-Version", MODERN), ("Mcp-Method", "tools/call")];
    assert_eq!(h.post(&base, &call).json()["error"]["code"], -32020);
    let mut wrong = base.to_vec();
    wrong.push(("Mcp-Name", "click"));
    let r = h.post(&wrong, &call);
    assert_eq!(r.status, 400);
    assert!(r.json()["error"]["message"].as_str().unwrap().contains("does not match"));
    let encoded = format!("=?base64?{}?=", cu_mcp::base64::encode(b"list_apps"));
    let mut good = base.to_vec();
    good.push(("Mcp-Name", &encoded));
    let r = h.post(&good, &call);
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(r.json()["result"]["isError"], false);
}

#[test]
fn version_and_method_errors_map_to_http_status() {
    let h = Http::start(HttpConfig::default());
    // Unsupported version.
    let body = rpc(
        1,
        "tools/list",
        json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "1900-01-01", "io.modelcontextprotocol/clientCapabilities": {} } }),
    );
    let r = h.post(&[("MCP-Protocol-Version", "1900-01-01"), ("Mcp-Method", "tools/list")], &body);
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], -32022);
    // Unknown method: 404 with a JSON-RPC body.
    let r = h.modern(2, "nope/nope", json!({}), None);
    assert_eq!(r.status, 404);
    assert_eq!(r.json()["error"]["code"], -32601);
    // Modern header but no _meta: missing required fields.
    let r = h.post(
        &[("MCP-Protocol-Version", MODERN), ("Mcp-Method", "tools/list")],
        &rpc(3, "tools/list", json!({})),
    );
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], -32602);
    // Unknown header version without _meta.
    let r = h.post(&[("MCP-Protocol-Version", "1999-01-01")], &rpc(4, "tools/list", json!({})));
    assert_eq!((r.status, r.json()["error"]["code"].as_i64()), (400, Some(-32022)));
    // Malformed JSON.
    let r = h.raw("POST", "/mcp", &[("Content-Type", "application/json")], "{oops");
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], -32700);
    // Unknown tool is an ordinary JSON-RPC error.
    let r = h.modern(5, "tools/call", json!({ "name": "nope", "arguments": {} }), Some("nope"));
    assert_eq!((r.status, r.json()["error"]["code"].as_i64()), (200, Some(-32602)));
}

#[test]
fn legacy_clients_are_served_statelessly() {
    let h = Http::start(HttpConfig::default());
    let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "old", "version": "1" } } });
    let r = h.post(&[], &init);
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["result"]["protocolVersion"], "2025-06-18");
    assert!(r.header("mcp-session-id").is_none());
    let r = h.post(&[], &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    assert_eq!(r.status, 202);
    assert!(r.body.is_empty());
    // Version from the header.
    let r = h.post(
        &[("MCP-Protocol-Version", "2025-06-18"), ("Mcp-Session-Id", "whatever")],
        &rpc(2, "tools/list", json!({})),
    );
    let tools = r.json()["result"]["tools"].clone();
    assert!(tools[0].get("outputSchema").is_some());
    assert!(r.json()["result"].get("resultType").is_none());
    // No header: treated as 2025-03-26 (annotations, no output schemas).
    let r = h.post(&[], &rpc(3, "tools/list", json!({})));
    let tools = r.json()["result"]["tools"].clone();
    assert!(tools[0].get("annotations").is_some() && tools[0].get("outputSchema").is_none());
    // JSON-RPC batch (2025-03-26).
    let r = h.post(&[], &json!([rpc(4, "ping", json!({})), rpc(5, "ping", json!({}))]));
    assert_eq!(r.json().as_array().unwrap().len(), 2);
}

#[test]
fn http_methods_and_paths() {
    let h = Http::start(HttpConfig::default());
    let r = h.raw("GET", "/mcp", &[("Accept", "text/event-stream")], "");
    assert_eq!(r.status, 405);
    assert_eq!(r.header("allow"), Some("POST, OPTIONS"));
    assert_eq!(h.raw("DELETE", "/mcp", &[], "").status, 405);
    assert_eq!(h.raw("POST", "/other", &[("Content-Type", "application/json")], "{}").status, 404);
    assert_eq!(h.raw("POST", "/mcp", &[("Content-Type", "text/plain")], "{}").status, 415);
    assert_eq!(
        h.raw("POST", "/mcp", &[("Content-Type", "application/json"), ("Accept", "text/html")], "{}").status,
        406
    );
    let r = h.raw(
        "POST",
        "/mcp?x=1",
        &[("Content-Type", "application/json")],
        &rpc(1, "initialize", json!({ "protocolVersion": "2025-03-26" })).to_string(),
    );
    assert_eq!(r.status, 200);
}

#[test]
fn origin_host_and_cors() {
    let h = Http::start(HttpConfig {
        allowed_origins: vec!["https://inspector.example".into()],
        ..HttpConfig::default()
    });
    let ping = rpc(1, "initialize", json!({ "protocolVersion": "2025-03-26" }));
    let r = h.post(&[("Origin", "https://evil.example")], &ping);
    assert_eq!(r.status, 403);
    assert!(r.json().get("id").is_none());
    let r = h.post(&[("Origin", "http://localhost:6274")], &ping);
    assert_eq!(r.status, 200);
    assert_eq!(r.header("access-control-allow-origin"), Some("http://localhost:6274"));
    assert_eq!(h.post(&[("Origin", "https://inspector.example")], &ping).status, 200);
    assert_eq!(h.post(&[("Origin", "null")], &ping).status, 403);
    // DNS rebinding: a foreign Host header is refused even without an Origin.
    assert_eq!(h.post(&[("Host", "attacker.example:8765")], &ping).status, 403);
    assert_eq!(h.post(&[("Host", "localhost:8765")], &ping).status, 200);
    let r = h.raw(
        "OPTIONS",
        "/mcp",
        &[("Origin", "http://127.0.0.1:3000"), ("Access-Control-Request-Method", "POST")],
        "",
    );
    assert_eq!(r.status, 204);
    assert!(r.header("access-control-allow-headers").unwrap().contains("Mcp-Method"));
}

#[test]
fn bearer_token() {
    let h = Http::start(HttpConfig { bearer_token: Some("s3cret".into()), ..HttpConfig::default() });
    let ping = rpc(1, "initialize", json!({ "protocolVersion": "2025-03-26" }));
    let r = h.post(&[], &ping);
    assert_eq!(r.status, 401);
    assert!(r.header("www-authenticate").unwrap().starts_with("Bearer"));
    assert_eq!(h.post(&[("Authorization", "Bearer wrong")], &ping).status, 401);
    assert_eq!(h.post(&[("Authorization", "Bearer s3cret")], &ping).status, 200);
}

#[test]
fn sse_stream_carries_progress_then_response() {
    let h = Http::start(HttpConfig::default());
    let params = with_meta(
        json!({ "name": "batch", "arguments": { "actions": [{ "tool": "press_key", "key": "a" }, { "tool": "press_key", "key": "b" }], "observe": "none" } }),
        json!({ "progressToken": 9 }),
    );
    let body = json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": params });
    let r = h.post(
        &[("MCP-Protocol-Version", MODERN), ("Mcp-Method", "tools/call"), ("Mcp-Name", "batch")],
        &body,
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("text/event-stream"));
    assert_eq!(r.header("x-accel-buffering"), Some("no"));
    let events = r.events();
    assert!(events.len() >= 3, "{events:?}");
    assert!(events[..events.len() - 1]
        .iter()
        .all(|e| e["method"] == "notifications/progress" && e["params"]["progressToken"] == 9));
    let last = events.last().unwrap();
    assert_eq!(last["id"], 7);
    assert_eq!(last["result"]["isError"], false);
}

#[test]
fn keep_alive_reuses_the_connection() {
    let h = Http::start(HttpConfig::default());
    let mut c = h.connect();
    for id in 1..=3 {
        let body = rpc(id, "tools/list", with_meta(json!({}), json!({}))).to_string();
        Http::send(
            &mut c,
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("MCP-Protocol-Version", MODERN),
                ("Mcp-Method", "tools/list"),
            ],
            &body,
        );
        let r = read_resp(&mut c);
        assert_eq!(r.status, 200);
        assert_eq!(r.header("connection"), Some("keep-alive"));
        assert_eq!(r.json()["id"], id);
    }
}

#[test]
fn chunked_request_bodies() {
    let h = Http::start(HttpConfig::default());
    let body = rpc(1, "initialize", json!({ "protocolVersion": "2025-03-26" })).to_string();
    let (a, b) = body.split_at(10);
    let raw = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{a}\r\n{:x}\r\n{b}\r\n0\r\n\r\n",
        a.len(),
        b.len()
    );
    let mut c = h.connect();
    c.get_mut().write_all(raw.as_bytes()).unwrap();
    let r = read_resp(&mut c);
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["result"]["protocolVersion"], "2025-03-26");
}

#[test]
fn disconnect_cancels_the_running_tool() {
    let h = Http::start(HttpConfig::default());
    let params = with_meta(
        json!({ "name": "batch", "arguments": { "actions": [{ "tool": "wait", "ms": 1500 }, { "tool": "press_key", "key": "x" }], "observe": "none" } }),
        json!({}),
    );
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params }).to_string();
    let mut c = h.connect();
    Http::send(
        &mut c,
        "POST",
        "/mcp",
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
            ("MCP-Protocol-Version", MODERN),
            ("Mcp-Method", "tools/call"),
            ("Mcp-Name", "batch"),
        ],
        &body,
    );
    std::thread::sleep(Duration::from_millis(150));
    drop(c);
    std::thread::sleep(Duration::from_millis(1800));
    assert!(h.mock.events().is_empty(), "the step after the wait must not run: {:?}", h.mock.events());
    // The server is still healthy.
    let t = Instant::now();
    assert_eq!(h.modern(2, "tools/list", json!({}), None).status, 200);
    assert!(t.elapsed() < Duration::from_secs(1));
}

#[test]
fn refuses_remote_bind_without_opt_in() {
    let server = Server::new(MockComputer::new().backend(), quiet());
    let err = server
        .serve_http(HttpConfig { addr: "0.0.0.0:0".parse().unwrap(), ..HttpConfig::default() })
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
}
