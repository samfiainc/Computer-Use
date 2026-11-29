//! stdio transport: newline-delimited JSON-RPC on stdin/stdout. Logs go to stderr.
//!
//! Tool calls and resource reads run on worker threads so a long `wait` does not block other
//! requests and `notifications/cancelled` is processed promptly. Everything else (including
//! `initialize`, which sets connection state) is answered inline, in order.

use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::pool::Pool;
use crate::engine::CancelToken;
use crate::jsonrpc::{self, RpcError, INVALID_REQUEST};
use crate::log::LogLevel;
use crate::server::{classify, decode, ClientRequest, Inbound, Server, Session};

/// Longest accepted message. A longer line is discarded and answered with an error, so a
/// runaway peer cannot make the server buffer without bound.
const MAX_LINE_BYTES: usize = 32 << 20;

/// How long to let in-flight requests finish after stdin closes before cancelling them.
const DRAIN: Duration = Duration::from_secs(2);

struct Out<W> {
    writer: Mutex<W>,
    broken: AtomicBool,
}

impl<W: Write> Out<W> {
    fn send(&self, v: &Value) {
        let mut line = serde_json::to_vec(v).unwrap_or_default();
        line.push(b'\n');
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        if w.write_all(&line).and_then(|_| w.flush()).is_err() {
            self.broken.store(true, Ordering::Release);
        }
    }
}

/// Longest a request to the client (a confirmation the user has to answer) is waited for.
const CLIENT_REQUEST_TIMEOUT: Duration = Duration::from_secs(600);

/// Sends requests to the client over `out` and waits for the matching response, which the
/// reader loop hands over through `pending`. Waiting ends early when the request being
/// served is cancelled.
fn requester<W: Write + Send + 'static>(
    out: Arc<Out<W>>,
    pending: Arc<Mutex<HashMap<String, Sender<Option<Value>>>>>,
) -> ClientRequest {
    let next = AtomicU64::new(1);
    Arc::new(move |method: &str, params: Value, cancel: &CancelToken| {
        let id = format!("cu-mcp-{}", next.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = channel();
        pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(jsonrpc::id_key(&Value::from(id.as_str())), tx);
        out.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let deadline = Instant::now() + CLIENT_REQUEST_TIMEOUT;
        let answer = loop {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Disconnected) => break None,
                Err(RecvTimeoutError::Timeout) if cancel.is_cancelled() || Instant::now() >= deadline => {
                    break None
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&jsonrpc::id_key(&Value::from(id.as_str())));
        answer
    })
}

fn runs_on_worker(method: &str) -> bool {
    matches!(method, "tools/call" | "resources/read")
}

impl Server {
    /// Serve MCP on this process's stdin/stdout until stdin closes.
    pub fn serve_stdio(&self) -> io::Result<()> {
        self.engine.logger.log(LogLevel::Info, "listening", json!({ "transport": "stdio" }));
        self.serve_io(io::stdin().lock(), io::stdout())
    }

    /// Serve MCP over any newline-delimited byte stream pair (pipes, sockets, in-memory
    /// channels in tests). Returns when `reader` reaches end of file or `writer` fails.
    pub fn serve_io<R: BufRead, W: Write + Send + 'static>(
        &self,
        mut reader: R,
        writer: W,
    ) -> io::Result<()> {
        let out = Arc::new(Out { writer: Mutex::new(writer), broken: AtomicBool::new(false) });
        let session = Arc::new(Mutex::new(Session::default()));
        // Requests this server sent the client (elicitation), by id, waiting for responses.
        let pending: Arc<Mutex<HashMap<String, Sender<Option<Value>>>>> = Arc::default();
        session.lock().unwrap_or_else(|e| e.into_inner()).requester =
            Some(requester(out.clone(), pending.clone()));
        let inflight: Arc<Mutex<HashMap<String, CancelToken>>> = Arc::default();
        let pool = Pool::new();
        // Keys of open `subscriptions/listen` requests (also present in `inflight`).
        let mut listens: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut buf = Vec::with_capacity(4096);
        loop {
            if out.broken.load(Ordering::Acquire) {
                break;
            }
            buf.clear();
            if reader.by_ref().take(MAX_LINE_BYTES as u64 + 1).read_until(b'\n', &mut buf)? == 0 {
                break;
            }
            if buf.len() > MAX_LINE_BYTES && buf.last() != Some(&b'\n') {
                // Drop the rest of the oversized line without keeping it.
                loop {
                    buf.clear();
                    let n = reader.by_ref().take(1 << 16).read_until(b'\n', &mut buf)?;
                    if n == 0 || buf.last() == Some(&b'\n') {
                        break;
                    }
                }
                out.send(&jsonrpc::error_response(
                    &Value::Null,
                    &RpcError::new(INVALID_REQUEST, format!("message exceeds {MAX_LINE_BYTES} bytes")),
                ));
                continue;
            }
            let line = buf.trim_ascii();
            if line.is_empty() {
                continue;
            }
            match decode(line) {
                Inbound::Reply(v) => out.send(&v),
                Inbound::Ignore => {}
                Inbound::Response { id, result } => {
                    let waiter =
                        pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&jsonrpc::id_key(&id));
                    if let Some(tx) = waiter {
                        let _ = tx.send(result);
                    }
                }
                Inbound::Notification { method, params } => {
                    if method == "notifications/cancelled" {
                        if let Some(id) = params.as_ref().and_then(|p| p.get("requestId")) {
                            let key = jsonrpc::id_key(id);
                            let mut map = inflight.lock().unwrap_or_else(|e| e.into_inner());
                            if listens.remove(&key) {
                                // A cancelled subscription simply ends: nothing more is sent.
                                map.remove(&key);
                            } else if let Some(token) = map.get(&key) {
                                token.cancel();
                            }
                        }
                    }
                    self.handle_notification(&method, params.as_ref());
                }
                Inbound::Request { id, method, params }
                    if self.open_listen(&id, &method, params.as_ref()).is_some() =>
                {
                    // A subscription stays open until the client cancels it or stdin closes.
                    // Nothing this server lists can change, so after the acknowledgement the
                    // stream is silent and needs no thread.
                    match self.open_listen(&id, &method, params.as_ref()) {
                        Some(Ok((ack, _close))) => {
                            let key = jsonrpc::id_key(&id);
                            inflight
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(key.clone(), CancelToken::new());
                            listens.insert(key);
                            out.send(&ack);
                        }
                        Some(Err(error)) => out.send(&error),
                        None => {}
                    }
                }
                Inbound::Request { id, method, params } if runs_on_worker(&method) => {
                    let token = CancelToken::new();
                    let key = jsonrpc::id_key(&id);
                    inflight.lock().unwrap_or_else(|e| e.into_inner()).insert(key.clone(), token.clone());
                    let (server, out, session, inflight) =
                        (self.clone(), out.clone(), session.clone(), inflight.clone());
                    pool.execute(move || {
                        let notify = |v: Value| out.send(&v);
                        let resp =
                            server.handle_request(&id, &method, params.as_ref(), &session, &token, &notify);
                        let mut map = inflight.lock().unwrap_or_else(|e| e.into_inner());
                        // Send while holding the map lock so a racing cancel either lands before
                        // the response or finds nothing to cancel.
                        if let Some(r) = resp.filter(|_| !token.is_cancelled()) {
                            out.send(&r);
                        }
                        map.remove(&key);
                    });
                }
                Inbound::Request { id, method, params } => {
                    let notify = |v: Value| out.send(&v);
                    if let Some(r) = self.handle_request(
                        &id,
                        &method,
                        params.as_ref(),
                        &session,
                        &CancelToken::new(),
                        &notify,
                    ) {
                        out.send(&r);
                    }
                }
                Inbound::Batch(_) if Server::batch_error(&session).is_some() => {
                    if let Some(refusal) = Server::batch_error(&session) {
                        out.send(&refusal);
                    }
                }
                Inbound::Batch(items) => {
                    let notify = |v: Value| out.send(&v);
                    let replies: Vec<Value> = items
                        .into_iter()
                        .filter_map(|item| match classify(item) {
                            Inbound::Request { id, method, params } => self.handle_request(
                                &id,
                                &method,
                                params.as_ref(),
                                &session,
                                &CancelToken::new(),
                                &notify,
                            ),
                            Inbound::Notification { method, params } => {
                                self.handle_notification(&method, params.as_ref());
                                None
                            }
                            Inbound::Reply(v) => Some(v),
                            _ => None,
                        })
                        .collect();
                    if !replies.is_empty() {
                        out.send(&Value::Array(replies));
                    }
                }
            }
        }
        // Input closed: subscriptions end with the transport; let quick in-flight requests
        // finish, then cancel the rest.
        {
            let mut map = inflight.lock().unwrap_or_else(|e| e.into_inner());
            for key in listens.drain() {
                map.remove(&key);
            }
        }
        let deadline = Instant::now() + DRAIN;
        while Instant::now() < deadline && !inflight.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            std::thread::sleep(Duration::from_millis(2));
        }
        for token in inflight.lock().unwrap_or_else(|e| e.into_inner()).values() {
            token.cancel();
        }
        self.engine.logger.log(LogLevel::Info, "stdio_closed", Value::Null);
        Ok(())
    }
}
