//! Mapping of toolkit errors onto JavaScript exceptions.
//!
//! N-API async work can only reject with a status and a message, so the structured error
//! travels as a tagged JSON message. The JavaScript wrapper (`lib/errors.cjs`) recognises the
//! tag and rebuilds an `Error` subclass with a stable `.code`.

use cu_core::Error;
use serde_json::json;

/// Prefix of every message produced by [`to_napi`].
pub const TAG: &str = "cu-error:";

fn encode(code: &str, message: &str, extra: serde_json::Value) -> napi::Error {
    let mut payload = json!({ "code": code, "message": message });
    if let (Some(map), serde_json::Value::Object(extra)) = (payload.as_object_mut(), extra) {
        map.extend(extra);
    }
    napi::Error::from_reason(format!("{TAG}{payload}"))
}

/// Convert a toolkit error. The code is [`cu_core::Error::code`]; permission, timeout and
/// platform-code details ride along as extra fields.
pub fn to_napi(e: Error) -> napi::Error {
    let extra = match &e {
        Error::PermissionDenied(p) => json!({ "permission": p }),
        Error::Timeout(d, _) => json!({ "timeoutMs": d.as_secs_f64() * 1000.0 }),
        Error::Platform { code, .. } => json!({ "platformCode": code }),
        _ => json!({}),
    };
    encode(e.code(), &e.to_string(), extra)
}

/// Convert a selector error. Parse errors are `invalid_argument`, no match is `not_found`, and
/// more than one match where one was required is `ambiguous` (a code local to these bindings).
pub fn query_to_napi(e: cu_query::QueryError) -> napi::Error {
    let message = e.to_string();
    match e {
        cu_query::QueryError::Parse(_) => encode("invalid_argument", &message, json!({})),
        cu_query::QueryError::NotFound { .. } => encode("not_found", &message, json!({})),
        cu_query::QueryError::Ambiguous { count, .. } => {
            encode("ambiguous", &message, json!({ "count": count }))
        }
    }
}

/// An `invalid_argument` error raised by the bindings themselves.
pub fn invalid(message: impl AsRef<str>) -> napi::Error {
    to_napi(Error::InvalidArgument(message.as_ref().to_string()))
}

/// The code of failures that are bugs in the native layer rather than conditions of the machine:
/// a Rust panic (contained at the boundary) or an N-API call that failed unexpectedly.
pub const INTERNAL: &str = "internal";

/// An `internal` error describing a contained panic. Consumes the payload without running a
/// destructor that could panic again.
pub fn panicked(payload: Box<dyn std::any::Any + Send>) -> napi::Error {
    let detail = if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        // An arbitrary payload may panic again when dropped; leaking it is the lesser evil.
        std::mem::forget(payload);
        return encode(INTERNAL, "internal error: native code panicked", json!({}));
    };
    encode(INTERNAL, &format!("internal error: native code panicked: {detail}"), json!({}))
}

/// What the task machinery passes around: either error kind, already encoded.
pub type Result<T> = std::result::Result<T, napi::Error>;

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(e: napi::Error) -> serde_json::Value {
        serde_json::from_str(e.reason.strip_prefix(TAG).expect("tagged")).expect("json")
    }

    #[test]
    fn carries_code_and_details() {
        let p = payload(to_napi(Error::PermissionDenied(cu_core::Permission::ScreenRecording)));
        assert_eq!(p["code"], "permission_denied");
        assert_eq!(p["permission"], "screen_recording");
        let p = payload(to_napi(Error::Timeout(std::time::Duration::from_millis(250), "tree".into())));
        assert_eq!((p["code"].as_str(), p["timeoutMs"].as_f64()), (Some("timeout"), Some(250.0)));
        let p = payload(to_napi(Error::platform(-25204, "AX failure")));
        assert_eq!((p["code"].as_str(), p["platformCode"].as_i64()), (Some("platform"), Some(-25204)));
        assert_eq!(payload(invalid("nope"))["message"], "invalid argument: nope");
    }

    #[test]
    fn every_variant_keeps_its_code_and_message() {
        let cases: Vec<(Error, &str)> = vec![
            (Error::PermissionDenied(cu_core::Permission::Accessibility), "permission_denied"),
            (Error::NotFound("x".into()), "not_found"),
            (Error::Timeout(std::time::Duration::from_secs(1), "x".into()), "timeout"),
            (Error::Unsupported("x".into()), "unsupported"),
            (Error::InvalidArgument("x".into()), "invalid_argument"),
            (Error::StaleElement("x".into()), "stale_element"),
            (Error::Blocked("x".into()), "blocked"),
            (Error::Cancelled("x".into()), "cancelled"),
            (Error::platform(1, "x"), "platform"),
            (Error::Io(std::io::Error::other("x")), "io"),
            (Error::other("x"), "other"),
        ];
        for (error, code) in cases {
            let text = error.to_string();
            let p = payload(to_napi(error));
            assert_eq!(p["code"], code);
            assert_eq!(p["message"], text);
        }
    }

    #[test]
    fn panics_become_internal_errors() {
        let caught = std::panic::catch_unwind(|| panic!("boom {}", 1)).unwrap_err();
        let p = payload(panicked(caught));
        assert_eq!(p["code"], "internal");
        assert_eq!(p["message"], "internal error: native code panicked: boom 1");
        let caught = std::panic::catch_unwind(|| std::panic::panic_any(7_u8)).unwrap_err();
        assert_eq!(payload(panicked(caught))["message"], "internal error: native code panicked");
    }
}
