//! Streamable HTTP transport on a minimal HTTP/1.1 server (std only, thread per connection).
//!
//! * One endpoint (default `POST /mcp`). `GET`/`DELETE` get `405` (no standalone SSE stream and no
//!   sessions); `OPTIONS` answers CORS preflights for allowed origins.
//! * Each request is answered with `application/json`, or with a `text/event-stream` carrying
//!   progress/log notifications followed by the response when the client asked for those (a
//!   `progressToken` or log level) and accepts SSE.
//! * Modern (2026-07-28) requests must carry `MCP-Protocol-Version`, `Mcp-Method` and, for
//!   `tools/call` / `resources/read` / `prompts/get`, `Mcp-Name` headers matching the body;
//!   mismatches get `400` with `HeaderMismatch` (-32020). Legacy clients are served statelessly
//!   with the version from their `MCP-Protocol-Version` header (`2025-03-26` when absent).
//! * Security: binds to loopback unless [`HttpConfig::allow_remote`]; rejects foreign `Origin`s
//!   (403) and non-local `Host`s (DNS rebinding); optional bearer token (401).
//! * Closing the connection while a tool runs cancels it.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{json, Value};

use super::pool::Pool;
use crate::engine::CancelToken;
use crate::jsonrpc::{self, RpcError, HEADER_MISMATCH, INVALID_REQUEST};
use crate::log::LogLevel;
use crate::protocol::{self, Version, META_PROTOCOL_VERSION};
use crate::server::{classify, decode, Inbound, Server, Session};

/// Streamable HTTP settings.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpConfig {
    /// Address to bind. Port 0 picks a free port (see [`HttpHandle::local_addr`]).
    pub addr: SocketAddr,
    /// The MCP endpoint path.
    pub path: String,
    /// Require `Authorization: Bearer <token>` on every request.
    pub bearer_token: Option<String>,
    /// Extra allowed `Origin` values (exact match, e.g. `https://inspector.example`). Loopback
    /// origins are always allowed when bound to loopback.
    pub allowed_origins: Vec<String>,
    /// Permit binding a non-loopback address. Off by default: this server controls the machine.
    pub allow_remote: bool,
    /// Largest accepted request body.
    pub max_body_bytes: usize,
    /// Close idle keep-alive connections after this long.
    pub idle_timeout: Duration,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8765),
            path: "/mcp".into(),
            bearer_token: None,
            allowed_origins: Vec::new(),
            allow_remote: false,
            max_body_bytes: 8 << 20,
            idle_timeout: Duration::from_secs(120),
        }
    }
}

/// A running HTTP server. Dropping the handle leaves it running; call [`HttpHandle::shutdown`].
#[derive(Debug)]
pub struct HttpHandle {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl HttpHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// The endpoint URL, e.g. `http://127.0.0.1:8765/mcp`.
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    /// Stop accepting connections and wait for the accept loop to exit. Open connections finish
    /// their current request.
    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }

    /// Block on the accept loop; for binaries that serve until killed.
    pub fn join(mut self) {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

type Inflight = Arc<Mutex<HashMap<String, CancelToken>>>;

struct Shared {
    server: Server,
    config: HttpConfig,
    loopback: bool,
    inflight: Inflight,
    pool: Mutex<Pool>,
}

impl Server {
    /// Bind and serve Streamable HTTP on background threads.
    pub fn serve_http(&self, config: HttpConfig) -> io::Result<HttpHandle> {
        let loopback = config.addr.ip().is_loopback();
        if !loopback && !config.allow_remote {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to bind a non-loopback address without HttpConfig::allow_remote",
            ));
        }
        if !loopback && config.bearer_token.is_none() {
            self.engine.logger.log(
                LogLevel::Warning,
                "http_unauthenticated_remote",
                json!({ "addr": config.addr.to_string() }),
            );
        }
        let listener = TcpListener::bind(config.addr)?;
        let addr = listener.local_addr()?;
        self.engine.logger.log(
            LogLevel::Info,
            "listening",
            json!({ "transport": "http", "url": format!("http://{addr}{}", config.path) }),
        );
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            server: self.clone(),
            config,
            loopback,
            inflight: Arc::default(),
            pool: Mutex::new(Pool::new()),
        });
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new().name("cu-mcp-http".into()).spawn(move || {
            for conn in listener.incoming() {
                if stop2.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = conn else { continue };
                let shared = shared.clone();
                let _ = std::thread::Builder::new().name("cu-mcp-http-conn".into()).spawn(move || {
                    let _ = serve_connection(&shared, stream);
                });
            }
        })?;
        Ok(HttpHandle { addr, stop, thread: Some(thread) })
    }
}

struct Request {
    method: String,
    path: String,
    keep_alive: bool,
    /// Lower-cased names.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

enum ReadError {
    Closed,
    Bad(u16, &'static str),
}

impl From<io::Error> for ReadError {
    fn from(_: io::Error) -> Self {
        ReadError::Closed
    }
}

const MAX_HEADER_BYTES: usize = 64 * 1024;

fn read_line(r: &mut impl BufRead, buf: &mut Vec<u8>, budget: &mut usize) -> Result<(), ReadError> {
    buf.clear();
    let n = r.by_ref().take((*budget as u64).saturating_add(1)).read_until(b'\n', buf)?;
    if n == 0 {
        return Err(ReadError::Closed);
    }
    if n > *budget {
        return Err(ReadError::Bad(431, "request header too large"));
    }
    *budget -= n;
    while buf.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
        buf.pop();
    }
    Ok(())
}

fn read_request(r: &mut impl BufRead, max_body: usize) -> Result<Request, ReadError> {
    let mut budget = MAX_HEADER_BYTES;
    let mut line = Vec::new();
    // Tolerate stray blank lines between keep-alive requests.
    loop {
        read_line(r, &mut line, &mut budget)?;
        if !line.is_empty() {
            break;
        }
    }
    let text = String::from_utf8(line.clone()).map_err(|_| ReadError::Bad(400, "bad request line"))?;
    let mut parts = text.split(' ');
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(ReadError::Bad(400, "bad request line"));
    };
    let path = target.split('?').next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    loop {
        read_line(r, &mut line, &mut budget)?;
        if line.is_empty() {
            break;
        }
        let h = std::str::from_utf8(&line).map_err(|_| ReadError::Bad(400, "bad header"))?;
        let (name, value) = h.split_once(':').ok_or(ReadError::Bad(400, "bad header"))?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
    let connection = get("connection").map(str::to_ascii_lowercase);
    let keep_alive = match version {
        "HTTP/1.1" => connection.as_deref() != Some("close"),
        "HTTP/1.0" => connection.as_deref() == Some("keep-alive"),
        _ => return Err(ReadError::Bad(505, "HTTP version not supported")),
    };
    let mut body = Vec::new();
    let mut unlimited = usize::MAX;
    if get("transfer-encoding").is_some_and(|te| te.to_ascii_lowercase().contains("chunked")) {
        loop {
            read_line(r, &mut line, &mut unlimited)?;
            let size_str =
                std::str::from_utf8(&line).unwrap_or("").split(';').next().unwrap_or("").trim().to_string();
            let size =
                usize::from_str_radix(&size_str, 16).map_err(|_| ReadError::Bad(400, "bad chunk size"))?;
            if size == 0 {
                // Trailers until a blank line.
                loop {
                    read_line(r, &mut line, &mut budget)?;
                    if line.is_empty() {
                        break;
                    }
                }
                break;
            }
            if body.len() + size > max_body {
                return Err(ReadError::Bad(413, "request body too large"));
            }
            let start = body.len();
            body.resize(start + size, 0);
            r.read_exact(&mut body[start..])?;
            read_line(r, &mut line, &mut unlimited)?;
        }
    } else if let Some(len) = get("content-length") {
        let len: usize = len.parse().map_err(|_| ReadError::Bad(400, "bad content-length"))?;
        if len > max_body {
            return Err(ReadError::Bad(413, "request body too large"));
        }
        body.resize(len, 0);
        r.read_exact(&mut body)?;
    }
    Ok(Request { method: method.to_string(), path, keep_alive, headers, body })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        505 => "HTTP Version Not Supported",
        _ => "Error",
    }
}

type Writer = Arc<Mutex<TcpStream>>;

fn write_response(
    w: &Writer,
    status: u16,
    headers: &[(&str, String)],
    body: &[u8],
    keep_alive: bool,
) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {}\r\nContent-Length: {}\r\n", reason(status), body.len());
    head.push_str(if keep_alive { "Connection: keep-alive\r\n" } else { "Connection: close\r\n" });
    for (k, v) in headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    let mut s = w.lock().unwrap_or_else(|e| e.into_inner());
    s.write_all(&out)?;
    s.flush()
}

fn json_response(
    w: &Writer,
    status: u16,
    cors: &[(&str, String)],
    v: &Value,
    keep_alive: bool,
) -> io::Result<()> {
    let mut headers = vec![("Content-Type", "application/json".to_string())];
    headers.extend(cors.iter().cloned());
    write_response(w, status, &headers, &serde_json::to_vec(v).unwrap_or_default(), keep_alive)
}

fn rpc_error(code: i64, msg: impl Into<String>) -> Value {
    jsonrpc::error_response(&Value::Null, &RpcError::new(code, msg))
}

/// Is `host` (a URL host, possibly bracketed IPv6) a loopback name?
fn is_local_host(host: &str) -> bool {
    let h = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    h == "localhost" || h == "::1" || h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Split a `Host` header or URL authority into its host part.
fn authority_host(authority: &str) -> &str {
    if authority.starts_with('[') {
        return authority.split(']').next().map(|h| &h[1..]).unwrap_or(authority);
    }
    authority.rsplit_once(':').map_or(authority, |(h, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            authority
        }
    })
}

fn origin_allowed(shared: &Shared, origin: &str) -> bool {
    if shared.config.allowed_origins.iter().any(|o| o == origin) {
        return true;
    }
    let Some(rest) = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://")) else {
        return false;
    };
    shared.loopback && is_local_host(authority_host(rest))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn serve_connection(shared: &Shared, stream: TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(shared.config.idle_timeout))?;
    let probe = stream.try_clone()?;
    let writer: Writer = Arc::new(Mutex::new(stream.try_clone()?));
    let mut reader = BufReader::new(stream);
    loop {
        let req = match read_request(&mut reader, shared.config.max_body_bytes) {
            Ok(r) => r,
            Err(ReadError::Closed) => break,
            Err(ReadError::Bad(status, msg)) => {
                let _ = write_response(
                    &writer,
                    status,
                    &[("Content-Type", "text/plain".into())],
                    msg.as_bytes(),
                    false,
                );
                break;
            }
        };
        let keep = handle(shared, &req, &writer, &probe, reader.buffer().is_empty())?;
        if !keep || !req.keep_alive {
            break;
        }
    }
    let _ = probe.shutdown(Shutdown::Both);
    Ok(())
}

/// Returns whether the connection may be reused.
fn handle(
    shared: &Shared,
    req: &Request,
    w: &Writer,
    probe: &TcpStream,
    nothing_buffered: bool,
) -> io::Result<bool> {
    let ka = req.keep_alive;
    if req.path != shared.config.path {
        write_response(w, 404, &[("Content-Type", "text/plain".into())], b"not found", ka)?;
        return Ok(ka);
    }
    let origin = req.header("origin");
    if let Some(o) = origin {
        if !origin_allowed(shared, o) {
            json_response(
                w,
                403,
                &[],
                &rpc_error(INVALID_REQUEST, format!("origin not allowed: {o}")),
                false,
            )?;
            return Ok(false);
        }
    }
    if shared.loopback && !shared.config.allow_remote {
        let host_ok = req.header("host").is_some_and(|h| is_local_host(authority_host(h)));
        if !host_ok {
            json_response(
                w,
                403,
                &[],
                &rpc_error(INVALID_REQUEST, "Host header must name localhost"),
                false,
            )?;
            return Ok(false);
        }
    }
    let mut cors: Vec<(&str, String)> = Vec::new();
    if let Some(o) = origin {
        cors.push(("Access-Control-Allow-Origin", o.to_string()));
        cors.push(("Vary", "Origin".into()));
    }
    if req.method == "OPTIONS" {
        let mut h = cors.clone();
        h.push(("Access-Control-Allow-Methods", "POST, OPTIONS".into()));
        h.push((
            "Access-Control-Allow-Headers",
            "Content-Type, Accept, Authorization, MCP-Protocol-Version, Mcp-Method, Mcp-Name, Mcp-Session-Id, Last-Event-ID".into(),
        ));
        h.push(("Access-Control-Max-Age", "600".into()));
        write_response(w, 204, &h, b"", ka)?;
        return Ok(ka);
    }
    if let Some(token) = &shared.config.bearer_token {
        let given = req
            .header("authorization")
            .and_then(|a| a.strip_prefix("Bearer ").or_else(|| a.strip_prefix("bearer ")));
        if !given.is_some_and(|g| constant_time_eq(g.trim().as_bytes(), token.as_bytes())) {
            let mut h = cors.clone();
            h.push(("WWW-Authenticate", "Bearer realm=\"cu-mcp\"".into()));
            h.push(("Content-Type", "application/json".into()));
            let body = serde_json::to_vec(&rpc_error(INVALID_REQUEST, "missing or invalid bearer token"))
                .unwrap_or_default();
            write_response(w, 401, &h, &body, ka)?;
            return Ok(ka);
        }
    }
    if req.method != "POST" {
        let mut h = cors.clone();
        h.push(("Allow", "POST, OPTIONS".into()));
        write_response(w, 405, &h, b"", ka)?;
        return Ok(ka);
    }
    let ctype = req.header("content-type").unwrap_or("");
    if !ctype.to_ascii_lowercase().starts_with("application/json") {
        json_response(
            w,
            415,
            &cors,
            &rpc_error(INVALID_REQUEST, "Content-Type must be application/json"),
            ka,
        )?;
        return Ok(ka);
    }
    let accept = req.header("accept").map(str::to_ascii_lowercase);
    let accepts_sse = accept.as_deref().is_some_and(|a| a.contains("text/event-stream"));
    let accepts_json =
        accept.as_deref().map_or(true, |a| a.contains("application/json") || a.contains("*/*"));
    if !accepts_sse && !accepts_json {
        json_response(
            w,
            406,
            &cors,
            &rpc_error(INVALID_REQUEST, "Accept must include application/json or text/event-stream"),
            ka,
        )?;
        return Ok(ka);
    }
    match decode(&req.body) {
        Inbound::Reply(v) => json_response(w, 400, &cors, &v, ka).map(|_| ka),
        Inbound::Ignore => write_response(w, 202, &cors, b"", ka).map(|_| ka),
        Inbound::Notification { method, params } => {
            if method == "notifications/cancelled" {
                if let Some(id) = params.as_ref().and_then(|p| p.get("requestId")) {
                    if let Some(t) =
                        shared.inflight.lock().unwrap_or_else(|e| e.into_inner()).get(&jsonrpc::id_key(id))
                    {
                        t.cancel();
                    }
                }
            }
            shared.server.handle_notification(&method, params.as_ref());
            write_response(w, 202, &cors, b"", ka).map(|_| ka)
        }
        Inbound::Batch(items) => {
            let session = Mutex::new(legacy_session(req).unwrap_or_default());
            let replies: Vec<Value> = items
                .into_iter()
                .filter_map(|item| match classify(item) {
                    Inbound::Request { id, method, params } => shared.server.handle_request(
                        &id,
                        &method,
                        params.as_ref(),
                        &session,
                        &CancelToken::new(),
                        &|_| {},
                    ),
                    Inbound::Reply(v) => Some(v),
                    _ => None,
                })
                .collect();
            if replies.is_empty() {
                write_response(w, 202, &cors, b"", ka).map(|_| ka)
            } else {
                json_response(w, 200, &cors, &Value::Array(replies), ka).map(|_| ka)
            }
        }
        Inbound::Request { id, method, params } => serve_rpc(
            shared,
            req,
            w,
            probe,
            &cors,
            id,
            method,
            params,
            accepts_sse,
            accepts_json,
            nothing_buffered,
        ),
    }
}

/// Legacy session for a request without modern `_meta`, from its `MCP-Protocol-Version` header.
/// `None` when the header names a version that is not a legacy one.
fn legacy_session(req: &Request) -> Option<Session> {
    match req.header("mcp-protocol-version") {
        None => Some(Session::legacy(Version::V2025_03_26)),
        Some(v) => Version::parse(v).filter(|v| !v.is_modern()).map(Session::legacy),
    }
}

/// Decode the `=?base64?…?=` sentinel used for non-ASCII header values.
fn decode_header_value(v: &str) -> Option<String> {
    match v.strip_prefix("=?base64?").and_then(|r| r.strip_suffix("?=")) {
        Some(b64) => crate::base64::decode(b64).and_then(|b| String::from_utf8(b).ok()),
        None => Some(v.to_string()),
    }
}

/// Validate the 2026-07-28 request headers against the body.
fn check_modern_headers(
    req: &Request,
    method: &str,
    params: Option<&Value>,
    meta_version: &str,
) -> Result<(), RpcError> {
    let mismatch = |m: String| Err(RpcError::new(HEADER_MISMATCH, format!("Header mismatch: {m}")));
    match req.header("mcp-protocol-version") {
        None => return mismatch("missing MCP-Protocol-Version header".into()),
        Some(h) if h != meta_version => {
            return mismatch(format!(
                "MCP-Protocol-Version header '{h}' does not match body value '{meta_version}'"
            ))
        }
        _ => {}
    }
    match req.header("mcp-method") {
        None => return mismatch("missing Mcp-Method header".into()),
        Some(h) if h != method => {
            return mismatch(format!("Mcp-Method header '{h}' does not match body value '{method}'"))
        }
        _ => {}
    }
    let name_field = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    if let Some(field) = name_field {
        let body = params.and_then(|p| p.get(field)).and_then(Value::as_str).unwrap_or("");
        match req.header("mcp-name").map(decode_header_value) {
            None => return mismatch("missing Mcp-Name header".into()),
            Some(None) => return mismatch("Mcp-Name header has an invalid base64 value".into()),
            Some(Some(h)) if h != body => {
                return mismatch(format!("Mcp-Name header '{h}' does not match body value '{body}'"))
            }
            _ => {}
        }
    }
    Ok(())
}

/// HTTP status for a JSON-RPC response body.
fn status_for(resp: &Value, modern: bool) -> u16 {
    let Some(err) = resp.get("error") else { return 200 };
    let code = err["code"].as_i64().unwrap_or(0);
    let msg = err["message"].as_str().unwrap_or("");
    match code {
        jsonrpc::METHOD_NOT_FOUND if modern => 404,
        HEADER_MISMATCH | jsonrpc::MISSING_CLIENT_CAPABILITY | jsonrpc::UNSUPPORTED_PROTOCOL_VERSION => 400,
        jsonrpc::INVALID_PARAMS if msg.starts_with("missing required _meta") => 400,
        _ => 200,
    }
}

#[allow(clippy::too_many_arguments)]
fn serve_rpc(
    shared: &Shared,
    req: &Request,
    w: &Writer,
    probe: &TcpStream,
    cors: &[(&str, String)],
    id: Value,
    method: String,
    params: Option<Value>,
    accepts_sse: bool,
    accepts_json: bool,
    nothing_buffered: bool,
) -> io::Result<bool> {
    let ka = req.keep_alive;
    let meta_version = params
        .as_ref()
        .and_then(|p| p.get("_meta"))
        .and_then(|m| m.get(META_PROTOCOL_VERSION))
        .and_then(Value::as_str)
        .map(str::to_string);
    let modern = meta_version.as_deref().and_then(Version::parse).is_some_and(Version::is_modern);
    let session = match (&meta_version, method.as_str()) {
        (Some(v), _) => {
            if modern || req.header("mcp-protocol-version").is_some() {
                if let Err(e) = check_modern_headers(req, &method, params.as_ref(), v) {
                    json_response(w, 400, cors, &jsonrpc::error_response(&id, &e), ka)?;
                    return Ok(ka);
                }
            }
            Session::default()
        }
        (None, "initialize") => Session::default(),
        (None, _) => match legacy_session(req) {
            Some(s) => s,
            None => {
                let h = req.header("mcp-protocol-version").unwrap_or_default();
                let e = if Version::parse(h).is_some() {
                    protocol::missing_version()
                } else {
                    protocol::unsupported_version(h)
                };
                json_response(w, 400, cors, &jsonrpc::error_response(&id, &e), ka)?;
                return Ok(ka);
            }
        },
    };
    let session = Arc::new(Mutex::new(session));
    let wants_notifications = params
        .as_ref()
        .and_then(|p| p.get("_meta"))
        .is_some_and(|m| m.get("progressToken").is_some() || m.get(protocol::META_LOG_LEVEL).is_some());
    let sse = accepts_sse && (!accepts_json || wants_notifications);
    let long_running = matches!(method.as_str(), "tools/call" | "resources/read");

    if sse {
        let mut head = vec![
            ("Content-Type", "text/event-stream".to_string()),
            ("Cache-Control", "no-cache".to_string()),
            ("X-Accel-Buffering", "no".to_string()),
        ];
        head.extend(cors.iter().cloned());
        write_sse_head(w, &head)?;
    }
    let token = CancelToken::new();
    let key = jsonrpc::id_key(&id);
    shared.inflight.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), token.clone());
    let notify_writer = w.clone();
    let notify_token = token.clone();
    let notify = move |v: Value| {
        if sse && write_sse_event(&notify_writer, &v).is_err() {
            notify_token.cancel();
        }
    };

    let resp = if long_running && nothing_buffered {
        // Run on a worker while this thread watches the socket: a client disconnect cancels.
        let (tx, rx) = channel();
        let (server, token2, session2) = (shared.server.clone(), token.clone(), session.clone());
        let notify2 = notify.clone();
        shared.pool.lock().unwrap_or_else(|e| e.into_inner()).execute(move || {
            let r = server.handle_request(&id, &method, params.as_ref(), &session2, &token2, &notify2);
            let _ = tx.send(r);
        });
        probe.set_read_timeout(Some(Duration::from_millis(1)))?;
        let mut byte = [0u8; 1];
        let resp = loop {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(r) => break r,
                Err(RecvTimeoutError::Disconnected) => break None,
                Err(RecvTimeoutError::Timeout) => {}
            }
            match probe.peek(&mut byte) {
                Ok(0) => token.cancel(),
                Ok(_) => {}
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                Err(_) => token.cancel(),
            }
        };
        probe.set_read_timeout(Some(shared.config.idle_timeout))?;
        resp
    } else {
        shared.server.handle_request(&id, &method, params.as_ref(), &session, &token, &notify)
    };
    shared.inflight.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);

    let Some(resp) = resp.filter(|_| !token.is_cancelled()) else {
        // Cancelled: send nothing further and drop the connection.
        return Ok(false);
    };
    if sse {
        write_sse_event(w, &resp)?;
        return Ok(false);
    }
    json_response(w, status_for(&resp, modern || meta_version.is_some()), cors, &resp, ka)?;
    Ok(ka)
}

fn write_sse_head(w: &Writer, headers: &[(&str, String)]) -> io::Result<()> {
    let mut head = String::from("HTTP/1.1 200 OK\r\nConnection: close\r\n");
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let mut s = w.lock().unwrap_or_else(|e| e.into_inner());
    s.write_all(head.as_bytes())?;
    s.flush()
}

fn write_sse_event(w: &Writer, v: &Value) -> io::Result<()> {
    let mut ev = b"event: message\ndata: ".to_vec();
    ev.extend_from_slice(&serde_json::to_vec(v).unwrap_or_default());
    ev.extend_from_slice(b"\n\n");
    let mut s = w.lock().unwrap_or_else(|e| e.into_inner());
    s.write_all(&ev)?;
    s.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_origin_parsing() {
        assert_eq!(authority_host("localhost:8765"), "localhost");
        assert_eq!(authority_host("[::1]:80"), "::1");
        assert_eq!(authority_host("127.0.0.1"), "127.0.0.1");
        assert!(is_local_host("127.0.0.1") && is_local_host("[::1]") && is_local_host("LOCALHOST"));
        assert!(!is_local_host("evil.example") && !is_local_host("localhost.evil.example"));
        assert_eq!(decode_header_value("=?base64?SGVsbG8sIOS4lueVjA==?=").unwrap(), "Hello, 世界");
        assert_eq!(decode_header_value("click").unwrap(), "click");
        assert!(
            constant_time_eq(b"abc", b"abc")
                && !constant_time_eq(b"abc", b"abd")
                && !constant_time_eq(b"a", b"ab")
        );
    }
}
