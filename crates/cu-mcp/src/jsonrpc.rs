//! JSON-RPC 2.0 framing: parsing incoming messages and building responses.

use serde_json::{json, Map, Value};

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
/// HTTP headers disagree with the body, or a required header is missing (2026-07-28).
pub const HEADER_MISMATCH: i64 = -32020;
/// The request needs a client capability the client did not declare (2026-07-28).
pub const MISSING_CLIENT_CAPABILITY: i64 = -32021;
/// The requested protocol version is not supported (2026-07-28).
pub const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

/// Resource not found, in protocol revisions up to 2025-11-25 (2026-07-28 uses `-32602` and
/// forbids emitting this code).
pub const RESOURCE_NOT_FOUND_LEGACY: i64 = -32002;

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::new(METHOD_NOT_FOUND, format!("method not found: {method}"))
    }

    pub fn to_value(&self) -> Value {
        let mut obj = Map::with_capacity(3);
        obj.insert("code".into(), self.code.into());
        obj.insert("message".into(), self.message.clone().into());
        if let Some(data) = &self.data {
            obj.insert("data".into(), data.clone());
        }
        Value::Object(obj)
    }
}

/// One decoded JSON-RPC message.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Request {
        id: Value,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    /// A response from the peer. This server never sends requests, so these are ignored.
    Response,
}

/// Classify a parsed JSON value. Returns the error response to send when it is not a valid
/// JSON-RPC 2.0 message.
pub fn classify(value: Value) -> Result<Message, Value> {
    let Value::Object(mut obj) = value else {
        return Err(error_response(&Value::Null, &RpcError::new(INVALID_REQUEST, "expected a JSON object")));
    };
    let id = obj.remove("id");
    let bad = |id: Option<&Value>, msg: &str| {
        Err(error_response(id.unwrap_or(&Value::Null), &RpcError::new(INVALID_REQUEST, msg)))
    };
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return bad(id.as_ref(), "missing or wrong \"jsonrpc\": \"2.0\"");
    }
    let method = match obj.remove("method") {
        Some(Value::String(m)) => m,
        Some(_) => return bad(id.as_ref(), "\"method\" must be a string"),
        None if obj.contains_key("result") || obj.contains_key("error") => return Ok(Message::Response),
        None => return bad(id.as_ref(), "missing \"method\""),
    };
    let params = obj.remove("params");
    if let Some(p) = &params {
        if !p.is_object() && !p.is_array() {
            return bad(id.as_ref(), "\"params\" must be an object or array");
        }
    }
    match id {
        None => Ok(Message::Notification { method, params }),
        Some(id @ (Value::String(_) | Value::Number(_))) => Ok(Message::Request { id, method, params }),
        Some(_) => bad(None, "\"id\" must be a string or integer"),
    }
}

/// Serialize a success response.
pub fn result_response(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// Serialize an error response. A `Null` id produces a response without an id (used when the
/// request id could not be read).
pub fn error_response(id: &Value, error: &RpcError) -> Value {
    if id.is_null() {
        json!({ "jsonrpc": "2.0", "error": error.to_value() })
    } else {
        json!({ "jsonrpc": "2.0", "id": id, "error": error.to_value() })
    }
}

/// Build a notification message.
pub fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

/// A stable string key for an id, for maps of in-flight requests.
pub fn id_key(id: &Value) -> String {
    match id {
        Value::String(s) => format!("s:{s}"),
        other => format!("n:{other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_messages() {
        let m = classify(json!({"jsonrpc":"2.0","id":1,"method":"ping"})).unwrap();
        assert_eq!(m, Message::Request { id: json!(1), method: "ping".into(), params: None });
        let m = classify(json!({"jsonrpc":"2.0","method":"notifications/initialized"})).unwrap();
        assert!(matches!(m, Message::Notification { .. }));
        assert_eq!(classify(json!({"jsonrpc":"2.0","id":1,"result":{}})).unwrap(), Message::Response);
        let e = classify(json!({"id":1,"method":"x"})).unwrap_err();
        assert_eq!(e["error"]["code"], INVALID_REQUEST);
        assert_eq!(e["id"], 1);
        let e = classify(json!({"jsonrpc":"2.0","id":null,"method":"x"})).unwrap_err();
        assert!(e.get("id").is_none());
        let e = classify(json!([1])).unwrap_err();
        assert_eq!(e["error"]["code"], INVALID_REQUEST);
        let e = classify(json!({"jsonrpc":"2.0","id":2,"method":"x","params":3})).unwrap_err();
        assert_eq!(e["error"]["code"], INVALID_REQUEST);
    }
}
