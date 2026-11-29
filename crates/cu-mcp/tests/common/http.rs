//! A raw HTTP/1.1 client and a server on an ephemeral localhost port, for transport tests.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_mcp::{HttpConfig, HttpHandle, Server};
use serde_json::{json, Value};

use super::{quiet, with_meta, MODERN};

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("bad JSON ({e}): {}", String::from_utf8_lossy(&self.body)))
    }

    /// Parse an SSE body into its `data:` payloads.
    pub fn events(&self) -> Vec<Value> {
        String::from_utf8_lossy(&self.body)
            .split("\n\n")
            .filter_map(|ev| ev.lines().find_map(|l| l.strip_prefix("data: ")))
            .map(|d| serde_json::from_str(d).unwrap())
            .collect()
    }
}

pub fn read_resp(r: &mut BufReader<TcpStream>) -> Resp {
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

pub struct Http {
    pub addr: SocketAddr,
    handle: Option<HttpHandle>,
    pub mock: MockComputer,
}

impl Http {
    pub fn start(config: HttpConfig) -> Self {
        Self::start_with(config, quiet())
    }

    pub fn start_with(config: HttpConfig, server_config: cu_mcp::Config) -> Self {
        let mock = MockComputer::new();
        let server = Server::new(mock.backend(), server_config);
        let handle =
            server.serve_http(HttpConfig { addr: "127.0.0.1:0".parse().unwrap(), ..config }).unwrap();
        Self { addr: handle.local_addr(), handle: Some(handle), mock }
    }

    pub fn connect(&self) -> BufReader<TcpStream> {
        let s = TcpStream::connect(self.addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        BufReader::new(s)
    }

    pub fn send(
        conn: &mut BufReader<TcpStream>,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) {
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

    pub fn raw(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Resp {
        let mut c = self.connect();
        Self::send(&mut c, method, path, headers, body);
        read_resp(&mut c)
    }

    /// POST a JSON-RPC message with JSON content type and the standard Accept header.
    pub fn post(&self, extra: &[(&str, &str)], body: &Value) -> Resp {
        let mut h =
            vec![("Content-Type", "application/json"), ("Accept", "application/json, text/event-stream")];
        h.extend_from_slice(extra);
        self.raw("POST", "/mcp", &h, &body.to_string())
    }

    /// A modern request with correct headers.
    pub fn modern(&self, id: i64, method: &str, params: Value, name: Option<&str>) -> Resp {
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

pub fn rpc(id: i64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}
