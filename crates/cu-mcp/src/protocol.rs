//! MCP protocol revisions and per-request metadata.
//!
//! The server is *dual-era*:
//!
//! * **Modern** (`2026-07-28`): stateless. Every request carries its protocol version and client
//!   capabilities in `params._meta` (`io.modelcontextprotocol/protocolVersion`,
//!   `io.modelcontextprotocol/clientCapabilities`); `server/discover` replaces `initialize`.
//! * **Legacy** (`2024-11-05` through `2025-11-25`): an `initialize` handshake negotiates a version
//!   for the connection (the stdio process, or per request over HTTP via the
//!   `MCP-Protocol-Version` header).

use serde_json::{Map, Value};

use crate::jsonrpc::{RpcError, INVALID_PARAMS, UNSUPPORTED_PROTOCOL_VERSION};
use crate::log::LogLevel;

pub const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
pub const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";
pub const META_LOG_LEVEL: &str = "io.modelcontextprotocol/logLevel";
pub const META_SUBSCRIPTION_ID: &str = "io.modelcontextprotocol/subscriptionId";

/// A protocol revision this server speaks, oldest first so `Ord` follows time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Version {
    V2024_11_05,
    V2025_03_26,
    V2025_06_18,
    V2025_11_25,
    V2026_07_28,
}

impl Version {
    /// Newest first, as advertised in `supportedVersions`.
    pub const ALL: [Version; 5] = [
        Version::V2026_07_28,
        Version::V2025_11_25,
        Version::V2025_06_18,
        Version::V2025_03_26,
        Version::V2024_11_05,
    ];
    pub const LATEST: Version = Version::V2026_07_28;
    pub const LATEST_LEGACY: Version = Version::V2025_11_25;

    pub fn parse(s: &str) -> Option<Version> {
        Some(match s {
            "2024-11-05" => Version::V2024_11_05,
            "2025-03-26" => Version::V2025_03_26,
            "2025-06-18" => Version::V2025_06_18,
            "2025-11-25" => Version::V2025_11_25,
            "2026-07-28" => Version::V2026_07_28,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Version::V2024_11_05 => "2024-11-05",
            Version::V2025_03_26 => "2025-03-26",
            Version::V2025_06_18 => "2025-06-18",
            Version::V2025_11_25 => "2025-11-25",
            Version::V2026_07_28 => "2026-07-28",
        }
    }

    /// Per-request metadata instead of an `initialize` handshake.
    pub fn is_modern(self) -> bool {
        self >= Version::V2026_07_28
    }

    /// Tool annotations and audio content arrived in 2025-03-26.
    pub fn has_annotations(self) -> bool {
        self >= Version::V2025_03_26
    }

    /// `structuredContent`, `outputSchema`, `title`, and resource links arrived in 2025-06-18.
    pub fn has_structured_output(self) -> bool {
        self >= Version::V2025_06_18
    }

    pub fn supported_list() -> Vec<Value> {
        Version::ALL.iter().map(|v| Value::from(v.as_str())).collect()
    }
}

/// The version to answer an `initialize` request with: the client's, if this server supports
/// it as a handshake version, otherwise the newest handshake version.
pub fn negotiate_initialize(requested: Option<&str>) -> Version {
    match requested.and_then(Version::parse) {
        Some(v) if !v.is_modern() => v,
        _ => Version::LATEST_LEGACY,
    }
}

/// Error for a version this server does not implement.
pub fn unsupported_version(requested: &str) -> RpcError {
    RpcError::new(UNSUPPORTED_PROTOCOL_VERSION, "Unsupported protocol version").with_data(serde_json::json!({
        "supported": Version::supported_list(),
        "requested": requested,
    }))
}

/// What a request's `_meta` says about how to serve it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequestMeta {
    /// `Some` when the request declared a protocol version in `_meta` (modern style).
    pub version: Option<Version>,
    pub log_level: Option<LogLevel>,
    pub progress_token: Option<Value>,
    /// `io.modelcontextprotocol/clientCapabilities` of a modern request.
    pub client_capabilities: Option<Value>,
}

/// Whether a client's capabilities allow form-mode elicitation: `elicitation` is declared and
/// either lists `form` or, as clients before 2025-11-25 do, lists no mode at all.
pub fn supports_form_elicitation(capabilities: Option<&Value>) -> bool {
    capabilities
        .and_then(|c| c.get("elicitation"))
        .and_then(Value::as_object)
        .is_some_and(|e| e.contains_key("form") || !e.contains_key("url"))
}

/// Read `params._meta`. Validates the modern fields when a protocol version is present.
pub fn read_meta(params: Option<&Value>) -> Result<RequestMeta, RpcError> {
    let Some(meta) = params.and_then(|p| p.get("_meta")).and_then(Value::as_object) else {
        return Ok(RequestMeta::default());
    };
    let mut out = RequestMeta {
        progress_token: meta
            .get("progressToken")
            .filter(|t| t.is_string() || t.is_i64() || t.is_u64())
            .cloned(),
        ..RequestMeta::default()
    };
    if let Some(v) = meta.get(META_PROTOCOL_VERSION) {
        let s = v.as_str().ok_or_else(|| {
            RpcError::new(INVALID_PARAMS, format!("{META_PROTOCOL_VERSION} must be a string"))
        })?;
        let version = Version::parse(s).ok_or_else(|| unsupported_version(s))?;
        if version.is_modern() && !meta.get(META_CLIENT_CAPABILITIES).is_some_and(Value::is_object) {
            return Err(RpcError::new(
                INVALID_PARAMS,
                format!("missing required _meta field {META_CLIENT_CAPABILITIES}"),
            ));
        }
        out.version = Some(version);
        out.client_capabilities = meta.get(META_CLIENT_CAPABILITIES).cloned();
    }
    if let Some(level) = meta.get(META_LOG_LEVEL) {
        let parsed = level.as_str().and_then(LogLevel::parse);
        out.log_level =
            Some(parsed.ok_or_else(|| {
                RpcError::new(INVALID_PARAMS, format!("invalid {META_LOG_LEVEL}: {level}"))
            })?);
    }
    Ok(out)
}

/// Error for a request that has neither modern `_meta` nor a prior `initialize`.
pub fn missing_version() -> RpcError {
    RpcError::new(
        INVALID_PARAMS,
        format!(
            "missing required _meta field {META_PROTOCOL_VERSION} (and no initialize handshake on this connection); \
             supported protocol versions: {}",
            Version::ALL.map(Version::as_str).join(", ")
        ),
    )
    .with_data(serde_json::json!({ "supported": Version::supported_list() }))
}

/// `{ name, version, title? }` for `serverInfo`.
pub fn implementation(name: &str, version: &str, title: Option<&str>) -> Value {
    let mut m = Map::new();
    m.insert("name".into(), name.into());
    m.insert("version".into(), version.into());
    if let Some(t) = title {
        m.insert("title".into(), t.into());
    }
    Value::Object(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_and_meta() {
        assert!(Version::V2026_07_28 > Version::V2025_11_25);
        assert_eq!(negotiate_initialize(Some("2025-06-18")), Version::V2025_06_18);
        assert_eq!(negotiate_initialize(Some("2026-07-28")), Version::V2025_11_25);
        assert_eq!(negotiate_initialize(Some("1999-01-01")), Version::V2025_11_25);
        assert_eq!(negotiate_initialize(None), Version::V2025_11_25);

        let p = json!({"_meta": {META_PROTOCOL_VERSION: "2026-07-28", META_CLIENT_CAPABILITIES: {}, "progressToken": 7, META_LOG_LEVEL: "debug"}});
        let m = read_meta(Some(&p)).unwrap();
        assert_eq!(m.version, Some(Version::V2026_07_28));
        assert_eq!(m.progress_token, Some(json!(7)));
        assert_eq!(m.log_level, Some(LogLevel::Debug));

        let missing_caps = json!({"_meta": {META_PROTOCOL_VERSION: "2026-07-28"}});
        assert_eq!(read_meta(Some(&missing_caps)).unwrap_err().code, INVALID_PARAMS);
        let bad = json!({"_meta": {META_PROTOCOL_VERSION: "1900-01-01"}});
        let e = read_meta(Some(&bad)).unwrap_err();
        assert_eq!(e.code, UNSUPPORTED_PROTOCOL_VERSION);
        assert_eq!(e.data.unwrap()["requested"], "1900-01-01");
        let bad_level = json!({"_meta": {META_PROTOCOL_VERSION: "2026-07-28", META_CLIENT_CAPABILITIES: {}, META_LOG_LEVEL: "loud"}});
        assert_eq!(read_meta(Some(&bad_level)).unwrap_err().code, INVALID_PARAMS);
        assert_eq!(read_meta(None).unwrap(), RequestMeta::default());
    }
}
