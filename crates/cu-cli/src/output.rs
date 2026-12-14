//! Command results, their text and JSON renderings, and exit codes.

use std::io::Write;

use cu_core::Error;
use serde_json::{json, Value};

/// What a command produced.
#[derive(Debug, Default)]
pub struct Out {
    /// The structured result: the `result` field of `--json` output.
    pub value: Value,
    /// Human-readable rendering for text mode.
    pub text: String,
    /// Bytes for stdout in text mode instead of `text` (a screenshot piped somewhere).
    pub raw: Option<Vec<u8>>,
}

impl Out {
    pub fn new(value: Value, text: impl Into<String>) -> Self {
        Out { value, text: text.into(), raw: None }
    }

    /// A result with no data: `{}` in JSON, nothing in text mode.
    pub fn empty() -> Self {
        Out { value: json!({}), ..Out::default() }
    }
}

/// Write `bytes` to a file the user named (`-o PATH`). Screenshots and reports show what was
/// on screen, so a new file is created owner-only (`0600` on Unix). Like a shell redirect it
/// follows symlinks (`-o /dev/stdout` works) and leaves an existing file's permissions alone.
pub fn write_private(path: &str, bytes: &[u8]) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)?.write_all(bytes)
}

/// Process exit code for an error, derived from [`Error::code`] so it stays stable.
pub fn exit_code(e: &Error) -> i32 {
    match e.code() {
        "invalid_argument" => 2,
        "not_found" => 3,
        "permission_denied" => 4,
        "timeout" => 5,
        "unsupported" => 6,
        "blocked" => 7,
        "stale_element" => 8,
        "cancelled" => 9,
        "platform" => 10,
        "io" => 11,
        _ => 1,
    }
}

/// The JSON error object: `{"code": ..., "message": ...}`.
pub fn error_value(e: &Error) -> Value {
    json!({ "code": e.code(), "message": e.to_string() })
}

/// One `--json` document for a finished command.
pub fn envelope(command: &str, result: &Result<Out, Error>, extra: Option<(&str, Value)>) -> Value {
    let mut doc = match result {
        Ok(out) => json!({ "ok": true, "command": command, "result": out.value }),
        Err(e) => json!({ "ok": false, "command": command, "error": error_value(e) }),
    };
    if let (Some((key, value)), Some(map)) = (extra, doc.as_object_mut()) {
        map.insert(key.to_string(), value);
    }
    doc
}

/// Write a JSON value as one line and flush.
pub fn write_json_line(w: &mut impl Write, value: &Value) -> std::io::Result<()> {
    serde_json::to_writer(&mut *w, value)?;
    w.write_all(b"\n")?;
    w.flush()
}

/// Print an error for a human, with a hint for missing permissions.
pub fn print_error(e: &Error) {
    let mut err = std::io::stderr().lock();
    let _ = writeln!(err, "cu: {e}");
    if let Error::PermissionDenied(p) = e {
        let _ = writeln!(
            err,
            "hint: grant {p} to the app that runs cu (your terminal) in System Settings, \
             or run `cu permissions open {}`",
            permission_slug(*p)
        );
    }
}

/// The CLI spelling of a permission.
pub fn permission_slug(p: cu_core::Permission) -> &'static str {
    match p {
        cu_core::Permission::ScreenRecording => "screen-recording",
        cu_core::Permission::Accessibility => "accessibility",
        cu_core::Permission::InputMonitoring => "input-monitoring",
        cu_core::Permission::Automation => "automation",
    }
}

/// Format a number of points without a trailing `.0`.
pub fn num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{:.1}", v)
    }
}

/// `x,y wxh`.
pub fn rect(r: &cu_core::Rect) -> String {
    format!("{},{} {}x{}", num(r.x), num(r.y), num(r.width), num(r.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_are_distinct_and_stable() {
        let errors = [
            Error::InvalidArgument(String::new()),
            Error::NotFound(String::new()),
            Error::PermissionDenied(cu_core::Permission::Accessibility),
            Error::Timeout(std::time::Duration::ZERO, String::new()),
            Error::Unsupported(String::new()),
            Error::Blocked(String::new()),
            Error::StaleElement(String::new()),
            Error::Cancelled(String::new()),
            Error::platform(1, ""),
            Error::Io(std::io::Error::other("x")),
            Error::other(""),
        ];
        let codes: Vec<i32> = errors.iter().map(exit_code).collect();
        assert_eq!(codes, [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 1]);
    }

    #[test]
    fn envelopes() {
        let ok = envelope("click", &Ok(Out::empty()), None);
        assert_eq!(ok, json!({"ok": true, "command": "click", "result": {}}));
        let err = envelope("tree", &Err(Error::NotFound("x".into())), Some(("id", json!(3))));
        assert_eq!(err["error"]["code"], "not_found");
        assert_eq!(err["id"], 3);
        assert_eq!(num(3.0), "3");
        assert_eq!(num(-2.5), "-2.5");
    }
}
