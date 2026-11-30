//! Linux spellings for key names in incoming tool calls.
//!
//! The toolkit's key vocabulary follows macOS, where `delete` is the backward-delete key. On a
//! PC keyboard — and to a model told it is driving Linux — `Delete` is the *forward* delete key
//! and backward delete is `BackSpace`. Pressing the wrong one is not harmless: in LibreOffice
//! Calc, Delete clears the selected cells while Backspace opens a dialog. [`rewrite_line`]
//! fixes the spelling in `tools/call` requests before the MCP server parses them, and
//! [`LinuxKeyReader`] applies it to a whole stdio stream.

use std::io::{self, BufRead, Read};

use serde_json::Value;

/// `delete` -> `forward_delete` in the key part of a chord; everything else is untouched.
pub fn linux_chord(chord: &str) -> Option<String> {
    let (prefix, key) = match chord.rfind('+') {
        Some(i) if i + 1 < chord.len() => (&chord[..=i], &chord[i + 1..]),
        _ => ("", chord),
    };
    let replacement = match key.trim().to_ascii_lowercase().as_str() {
        "delete" | "del" | "kp_delete" => "forward_delete",
        _ => return None,
    };
    Some(format!("{prefix}{replacement}"))
}

fn fix_field(args: &mut Value, field: &str) -> bool {
    let Some(new) = args.get(field).and_then(Value::as_str).and_then(linux_chord) else {
        return false;
    };
    args[field] = Value::String(new);
    true
}

/// Fix key names in the arguments of one tool (`press_key`, `computer`'s `key`/`hold_key`,
/// and those tools as `batch` steps). Returns whether anything changed.
pub fn rewrite_arguments(tool: &str, args: &mut Value) -> bool {
    match tool {
        "press_key" => fix_field(args, "key"),
        "computer" => {
            matches!(args.get("action").and_then(Value::as_str), Some("key" | "hold_key"))
                && fix_field(args, "text")
        }
        "batch" => {
            let mut changed = false;
            if let Some(steps) = args.get_mut("actions").and_then(Value::as_array_mut) {
                for step in steps {
                    let tool = step.get("tool").and_then(Value::as_str).unwrap_or_default().to_string();
                    changed |= rewrite_arguments(&tool, step);
                }
            }
            changed
        }
        _ => false,
    }
}

/// Rewrite one JSON-RPC line if it is a `tools/call` that names a key; otherwise return it
/// unchanged (including lines that are not valid JSON, which the server will reject itself).
pub fn rewrite_line(line: &str) -> String {
    if !line.contains("tools/call") || !line.to_ascii_lowercase().contains("del") {
        return line.to_string();
    }
    let Ok(mut message) = serde_json::from_str::<Value>(line) else {
        return line.to_string();
    };
    if message.get("method").and_then(Value::as_str) != Some("tools/call") {
        return line.to_string();
    }
    let tool = message["params"]["name"].as_str().unwrap_or_default().to_string();
    let changed = match message.get_mut("params").and_then(|p| p.get_mut("arguments")) {
        Some(args) => rewrite_arguments(&tool, args),
        None => false,
    };
    if !changed {
        return line.to_string();
    }
    let mut out = message.to_string();
    if line.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// A line-oriented reader that applies [`rewrite_line`] to everything read through it.
pub struct LinuxKeyReader<R> {
    inner: R,
    buffer: Vec<u8>,
    position: usize,
}

impl<R: BufRead> LinuxKeyReader<R> {
    pub fn new(inner: R) -> Self {
        Self { inner, buffer: Vec::new(), position: 0 }
    }
}

impl<R: BufRead> BufRead for LinuxKeyReader<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.position >= self.buffer.len() {
            let mut line = String::new();
            self.inner.read_line(&mut line)?;
            self.buffer = rewrite_line(&line).into_bytes();
            self.position = 0;
        }
        Ok(&self.buffer[self.position..])
    }

    fn consume(&mut self, amount: usize) {
        self.position = (self.position + amount).min(self.buffer.len());
    }
}

impl<R: BufRead> Read for LinuxKeyReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chords() {
        assert_eq!(linux_chord("Delete").as_deref(), Some("forward_delete"));
        assert_eq!(linux_chord("ctrl+shift+Delete").as_deref(), Some("ctrl+shift+forward_delete"));
        assert_eq!(linux_chord("del").as_deref(), Some("forward_delete"));
        for untouched in ["BackSpace", "backspace", "forward_delete", "ctrl+d", "Return", "+", "ctrl++", ""] {
            assert_eq!(linux_chord(untouched), None, "{untouched:?}");
        }
    }

    fn call(name: &str, arguments: Value) -> String {
        json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": name, "arguments": arguments } })
            .to_string()
    }

    fn arguments(line: &str) -> Value {
        serde_json::from_str::<Value>(line).unwrap()["params"]["arguments"].clone()
    }

    #[test]
    fn press_key_batch_and_computer() {
        let out = rewrite_line(&call("press_key", json!({ "key": "Delete", "repeat": 2 })));
        assert_eq!(arguments(&out), json!({ "key": "forward_delete", "repeat": 2 }));

        let batch = json!({ "actions": [
            { "tool": "click", "x": 1, "y": 2 },
            { "tool": "press_key", "key": "shift+Delete" },
            { "tool": "type_text", "text": "Delete" },
        ] });
        let out = rewrite_line(&call("batch", batch));
        assert_eq!(arguments(&out)["actions"][1]["key"], "shift+forward_delete");
        // Typed text is never touched.
        assert_eq!(arguments(&out)["actions"][2]["text"], "Delete");

        let out = rewrite_line(&call("computer", json!({ "action": "key", "text": "Delete" })));
        assert_eq!(arguments(&out)["text"], "forward_delete");
        let typed = call("computer", json!({ "action": "type", "text": "Delete" }));
        assert_eq!(rewrite_line(&typed), typed);
    }

    #[test]
    fn everything_else_passes_through_byte_for_byte() {
        for line in [
            call("press_key", json!({ "key": "BackSpace" })),
            call("type_text", json!({ "text": "delete this" })),
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_string(),
            "not json tools/call delete".to_string(),
            String::new(),
        ] {
            assert_eq!(rewrite_line(&line), line);
        }
    }

    #[test]
    fn reader_rewrites_a_stream() {
        let input = format!(
            "{}\n{}\n",
            call("press_key", json!({ "key": "Delete" })),
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#
        );
        let reader = LinuxKeyReader::new(io::Cursor::new(input));
        let lines: Vec<String> = reader.lines().map(Result::unwrap).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(arguments(&lines[0])["key"], "forward_delete");
        assert_eq!(lines[1], r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#);
    }
}
