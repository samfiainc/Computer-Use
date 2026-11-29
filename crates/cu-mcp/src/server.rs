//! Protocol dispatch: turns JSON-RPC requests into results, independent of transport.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use cu_core::Backend;
use serde_json::{json, Map, Value};

use crate::config::{Config, ToolProfile};
use crate::engine::{CancelToken, Ctx, Engine, Notifier};
use crate::image::{DefaultEncoder, ImageEncoder};
use crate::jsonrpc::{self, Message, RpcError, INVALID_PARAMS, INVALID_REQUEST, PARSE_ERROR};
use crate::log::LogLevel;
use crate::protocol::{self, Version, META_SERVER_INFO, META_SUBSCRIPTION_ID};
use crate::tools::ToolDef;
use crate::{prompts, resources, tools};

/// Freshness hint for list results, which only change when the server restarts.
const LIST_TTL_MS: u64 = 3_600_000;

/// An MCP server over a [`cu_core::Backend`]. Cheap to clone; clones share state (screenshot
/// coordinate mappings, element indices) and serialize input actions between them.
///
/// ```no_run
/// # let backend = cu_core::mock::MockComputer::new().backend();
/// let server = cu_mcp::Server::new(backend, cu_mcp::Config::from_env());
/// server.serve_stdio().unwrap();
/// ```
#[derive(Clone)]
pub struct Server {
    pub(crate) engine: Arc<Engine>,
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("name", &self.engine.config.name)
            .field("tools", &self.tool_names())
            .finish()
    }
}

/// Per-connection state used only by legacy (`initialize`-based) clients. Modern requests are
/// fully described by their own `_meta`.
#[derive(Debug, Default)]
pub(crate) struct Session {
    pub legacy: Option<Version>,
    pub log_level: Option<LogLevel>,
}

impl Session {
    pub fn legacy(version: Version) -> Self {
        Self { legacy: Some(version), log_level: None }
    }
}

/// A decoded inbound line.
pub(crate) enum Inbound {
    Request {
        id: Value,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    /// A JSON-RPC batch array (2025-03-26 only, accepted from any client).
    Batch(Vec<Value>),
    /// Send this error response back immediately.
    Reply(Value),
    Ignore,
}

pub(crate) fn decode(bytes: &[u8]) -> Inbound {
    match serde_json::from_slice::<Value>(bytes) {
        Err(e) => Inbound::Reply(jsonrpc::error_response(
            &Value::Null,
            &RpcError::new(PARSE_ERROR, format!("parse error: {e}")),
        )),
        Ok(Value::Array(items)) if items.is_empty() => Inbound::Reply(jsonrpc::error_response(
            &Value::Null,
            &RpcError::new(INVALID_REQUEST, "empty batch"),
        )),
        Ok(Value::Array(items)) => Inbound::Batch(items),
        Ok(v) => classify(v),
    }
}

pub(crate) fn classify(v: Value) -> Inbound {
    match jsonrpc::classify(v) {
        Ok(Message::Request { id, method, params }) => Inbound::Request { id, method, params },
        Ok(Message::Notification { method, params }) => Inbound::Notification { method, params },
        Ok(Message::Response) => Inbound::Ignore,
        Err(reply) => Inbound::Reply(reply),
    }
}

impl Server {
    /// A server using the built-in PNG/JPEG encoder.
    pub fn new(backend: Backend, config: Config) -> Self {
        Self::with_encoder(backend, config, Arc::new(DefaultEncoder))
    }

    /// A server using a custom screenshot encoder (e.g. a SIMD one from another crate).
    pub fn with_encoder(backend: Backend, config: Config, encoder: Arc<dyn ImageEncoder>) -> Self {
        let engine = Engine::new(backend, config, encoder);
        engine.logger.log(LogLevel::Debug, "server_created", json!({ "tools": engine.tools.len() }));
        Self { engine: Arc::new(engine) }
    }

    pub fn config(&self) -> &Config {
        &self.engine.config
    }

    /// The exposed tools, in `tools/list` order.
    pub fn tools(&self) -> &[ToolDef] {
        &self.engine.tools
    }

    pub fn tool_names(&self) -> Vec<&'static str> {
        self.engine.tools.iter().map(|t| t.name).collect()
    }

    /// A synchronous message handler with its own legacy-session state, for embedding the
    /// protocol in a custom transport (one per client connection).
    pub fn connection(&self) -> Connection {
        Connection { server: self.clone(), session: Mutex::new(Session::default()) }
    }

    fn server_info(&self) -> Value {
        let c = &self.engine.config;
        protocol::implementation(&c.name, &c.version, c.title.as_deref())
    }

    fn instructions(&self) -> String {
        if let Some(i) = &self.engine.config.instructions {
            return i.clone();
        }
        let mut s = String::from(
            "Sees and controls this Mac. Coordinates are pixels of the most recent screenshot; the server maps \
             them to the screen.",
        );
        if self.engine.config.profile != ToolProfile::Computer {
            s.push_str(
                " Prefer get_ui_tree / find_elements and act on element indices when the app exposes accessibility; \
                 use screenshot and find_text for visual content. Chain known steps with `batch` (one round trip, \
                 one screenshot at the end).",
            );
        }
        if self.engine.config.read_only {
            s.push_str(" This server is read-only: it can observe but not act.");
        }
        s
    }

    fn capabilities(&self) -> Value {
        let mut c = json!({
            "tools": { "listChanged": false },
            "prompts": { "listChanged": false },
            "logging": {},
        });
        if resources::any(&self.engine) {
            c["resources"] = json!({ "listChanged": false, "subscribe": false });
        }
        c
    }

    /// Serve one request. Returns `None` when the request was cancelled (nothing may be sent).
    pub(crate) fn handle_request(
        &self,
        id: &Value,
        method: &str,
        params: Option<&Value>,
        session: &Mutex<Session>,
        cancel: &CancelToken,
        notify: Notifier<'_>,
    ) -> Option<Value> {
        let started = Instant::now();
        let outcome = self.dispatch(id, method, params, session, cancel, notify);
        let log = &self.engine.logger;
        if log.enabled(LogLevel::Debug) {
            let ok = matches!(outcome, Ok(Some(_)));
            log.log(
                LogLevel::Debug,
                "request",
                json!({ "method": method, "us": started.elapsed().as_micros() as u64, "ok": ok }),
            );
        }
        if cancel.is_cancelled() {
            log.log(LogLevel::Info, "cancelled", json!({ "method": method, "id": id }));
            return None;
        }
        match outcome {
            Ok(Some(result)) => Some(jsonrpc::result_response(id, result)),
            Ok(None) => None,
            Err(e) => {
                log.log(
                    LogLevel::Debug,
                    "request_error",
                    json!({ "method": method, "code": e.code, "message": e.message }),
                );
                Some(jsonrpc::error_response(id, &e))
            }
        }
    }

    /// Handle a client notification other than `notifications/cancelled` (which needs the
    /// transport's map of in-flight requests).
    pub(crate) fn handle_notification(&self, method: &str, _params: Option<&Value>) {
        self.engine.logger.log(LogLevel::Debug, "notification", json!({ "method": method }));
    }

    fn dispatch(
        &self,
        id: &Value,
        method: &str,
        params: Option<&Value>,
        session: &Mutex<Session>,
        cancel: &CancelToken,
        notify: Notifier<'_>,
    ) -> Result<Option<Value>, RpcError> {
        if method == "initialize" {
            return self.initialize(params, session).map(Some);
        }
        let meta = protocol::read_meta(params)?;
        let (version, log_level) = match meta.version {
            Some(v) => (v, meta.log_level),
            None => {
                let s = session.lock().unwrap_or_else(|e| e.into_inner());
                match s.legacy {
                    Some(v) => (v, s.log_level),
                    None => return Err(protocol::missing_version()),
                }
            }
        };
        let p = params.and_then(Value::as_object);
        let str_param = |k: &str| p.and_then(|p| p.get(k)).and_then(Value::as_str);
        let reject_cursor = || match p.and_then(|p| p.get("cursor")) {
            Some(c) if !c.is_null() => {
                Err(RpcError::invalid_params("invalid cursor (this server does not paginate)"))
            }
            _ => Ok(()),
        };
        let engine = &*self.engine;
        let (mut result, cache) = match method {
            "server/discover" => (
                json!({
                    "supportedVersions": Version::supported_list(),
                    "capabilities": self.capabilities(),
                    "instructions": self.instructions(),
                }),
                Some((LIST_TTL_MS, "public")),
            ),
            "ping" => (json!({}), None),
            "tools/list" => {
                reject_cursor()?;
                let list: Vec<Value> = engine.tools.iter().map(|t| t.to_value(version)).collect();
                (json!({ "tools": list }), Some((LIST_TTL_MS, "public")))
            }
            "tools/call" => {
                let name = str_param("name").ok_or_else(|| RpcError::invalid_params("missing tool name"))?;
                if engine.tool(name).is_none() {
                    return Err(RpcError::invalid_params(format!("Unknown tool: {name}")));
                }
                let args = p.and_then(|p| p.get("arguments")).filter(|a| !a.is_null());
                if args.is_some_and(|a| !a.is_object()) {
                    return Err(RpcError::invalid_params("tool arguments must be an object"));
                }
                let ctx = Ctx::new(log_level, meta.progress_token.clone(), cancel, notify);
                match tools::call(engine, name, args, &ctx) {
                    Some(out) => (out.into_value(version), None),
                    None => return Ok(None),
                }
            }
            "resources/list" => {
                reject_cursor()?;
                (resources::list(engine), Some((LIST_TTL_MS, "public")))
            }
            "resources/templates/list" => {
                reject_cursor()?;
                (json!({ "resourceTemplates": [] }), Some((LIST_TTL_MS, "public")))
            }
            "resources/read" => {
                let uri = str_param("uri").ok_or_else(|| RpcError::invalid_params("missing uri"))?;
                (resources::read(engine, uri)?, Some((0, "private")))
            }
            "prompts/list" => {
                reject_cursor()?;
                (prompts::list(engine), Some((LIST_TTL_MS, "public")))
            }
            "prompts/get" => {
                let name =
                    str_param("name").ok_or_else(|| RpcError::invalid_params("missing prompt name"))?;
                (prompts::get(engine, name, p.and_then(|p| p.get("arguments")))?, None)
            }
            "logging/setLevel" if !version.is_modern() => {
                let level = str_param("level")
                    .and_then(LogLevel::parse)
                    .ok_or_else(|| RpcError::invalid_params("invalid or missing log level"))?;
                session.lock().unwrap_or_else(|e| e.into_inner()).log_level = Some(level);
                (json!({}), None)
            }
            "subscriptions/listen" if version.is_modern() => {
                // All lists are static, so no notification type is supported: acknowledge an empty
                // filter, then close the subscription gracefully.
                let ack = json!({ "_meta": { META_SUBSCRIPTION_ID: id }, "notifications": {} });
                notify(jsonrpc::notification("notifications/subscriptions/acknowledged", ack));
                (json!({ "_meta": { META_SUBSCRIPTION_ID: id } }), None)
            }
            other => return Err(RpcError::method_not_found(other)),
        };
        if version.is_modern() {
            let obj = result.as_object_mut().expect("results are objects");
            obj.insert("resultType".into(), "complete".into());
            let meta = obj.entry("_meta").or_insert_with(|| Value::Object(Map::new()));
            if let Some(m) = meta.as_object_mut() {
                m.insert(META_SERVER_INFO.into(), self.server_info());
            }
            if let Some((ttl, scope)) = cache {
                obj.insert("ttlMs".into(), ttl.into());
                obj.insert("cacheScope".into(), scope.into());
            }
        }
        Ok(Some(result))
    }

    fn initialize(&self, params: Option<&Value>, session: &Mutex<Session>) -> Result<Value, RpcError> {
        let p = params
            .and_then(Value::as_object)
            .ok_or_else(|| RpcError::new(INVALID_PARAMS, "initialize needs params"))?;
        let requested = p.get("protocolVersion").and_then(Value::as_str);
        let version = protocol::negotiate_initialize(requested);
        session.lock().unwrap_or_else(|e| e.into_inner()).legacy = Some(version);
        let client = p.get("clientInfo").cloned().unwrap_or(Value::Null);
        self.engine.logger.log(
            LogLevel::Info,
            "initialize",
            json!({ "requested": requested, "negotiated": version.as_str(), "client": client }),
        );
        let mut info = self.server_info();
        if !version.has_structured_output() {
            if let Some(o) = info.as_object_mut() {
                o.remove("title");
            }
        }
        Ok(json!({
            "protocolVersion": version.as_str(),
            "capabilities": self.capabilities(),
            "serverInfo": info,
            "instructions": self.instructions(),
        }))
    }
}

/// A synchronous protocol endpoint for one client connection; see [`Server::connection`].
///
/// Requests run on the calling thread; there is no cancellation. Use the built-in transports
/// ([`Server::serve_stdio`], [`Server::serve_http`]) unless you are writing your own.
pub struct Connection {
    server: Server,
    session: Mutex<Session>,
}

impl Connection {
    /// Handle one JSON-RPC message (or batch). Returns the serialized response, if any.
    pub fn handle_line(&self, line: &str) -> Option<String> {
        self.handle_line_with(line, &|_| {})
    }

    /// Like [`Connection::handle_line`], also passing request-scoped notifications (progress,
    /// log messages) to `notify` as serialized JSON.
    pub fn handle_line_with(&self, line: &str, notify: &(dyn Fn(String) + Sync)) -> Option<String> {
        let forward = |v: Value| notify(v.to_string());
        let one = |inbound: Inbound| -> Option<Value> {
            match inbound {
                Inbound::Request { id, method, params } => self.server.handle_request(
                    &id,
                    &method,
                    params.as_ref(),
                    &self.session,
                    &CancelToken::new(),
                    &forward,
                ),
                Inbound::Notification { method, params } => {
                    self.server.handle_notification(&method, params.as_ref());
                    None
                }
                Inbound::Reply(v) => Some(v),
                Inbound::Batch(_) | Inbound::Ignore => None,
            }
        };
        match decode(line.as_bytes()) {
            Inbound::Batch(items) => {
                let out: Vec<Value> = items.into_iter().filter_map(|v| one(classify(v))).collect();
                (!out.is_empty()).then(|| Value::Array(out).to_string())
            }
            inbound => one(inbound).map(|v| v.to_string()),
        }
    }
}
