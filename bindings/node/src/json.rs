//! Re-casing of JSON object keys.
//!
//! The toolkit's serde types use `snake_case` field names; JavaScript wants `camelCase`. Large
//! results (accessibility trees, observations) cross the boundary as one JSON string that V8
//! parses natively, which is several times faster than building the same object graph through
//! N-API property calls. These two passes rewrite only object *keys*, in one scan and without
//! parsing: a string token is a key exactly when the next significant byte is `:`.

/// `snake_case` keys to `camelCase`. Values (including enum tags such as `"main_display"`) are
/// left alone.
pub fn camel_keys(json: &str) -> String {
    recase(json, |key, out| {
        let mut upper = false;
        for (i, c) in key.char_indices() {
            if c == '_' && i > 0 {
                upper = true;
            } else if upper {
                out.extend(c.to_uppercase());
                upper = false;
            } else {
                out.push(c);
            }
        }
    })
}

/// `camelCase` keys to `snake_case`, the inverse of [`camel_keys`] for the toolkit's field names.
pub fn snake_keys(json: &str) -> String {
    recase(json, |key, out| {
        for c in key.chars() {
            if c.is_ascii_uppercase() {
                out.push('_');
                out.push(c.to_ascii_lowercase());
            } else {
                out.push(c);
            }
        }
    })
}

fn recase(json: &str, convert: impl Fn(&str, &mut String)) -> String {
    let bytes = json.as_bytes();
    let mut out = String::with_capacity(json.len() + json.len() / 16);
    let mut i = 0;
    let mut copied = 0;
    while i < bytes.len() {
        if bytes[i] != b'"' {
            i += 1;
            continue;
        }
        // Find the closing quote, honouring escapes.
        let start = i + 1;
        let mut end = start;
        while end < bytes.len() && bytes[end] != b'"' {
            end += if bytes[end] == b'\\' { 2 } else { 1 };
        }
        if end >= bytes.len() {
            break;
        }
        let mut next = end + 1;
        while next < bytes.len() && bytes[next].is_ascii_whitespace() {
            next += 1;
        }
        if next < bytes.len() && bytes[next] == b':' {
            out.push_str(&json[copied..start]);
            convert(&json[start..end], &mut out);
            copied = end;
        }
        i = end + 1;
    }
    out.push_str(&json[copied..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_only() {
        let src = r#"{"app_name":"my_app","is_main":true,"a":{"on_screen":"x_y: z","b_c_d":[{"e_f":1}]}}"#;
        let camel = camel_keys(src);
        assert_eq!(camel, r#"{"appName":"my_app","isMain":true,"a":{"onScreen":"x_y: z","bCD":[{"eF":1}]}}"#);
        assert_eq!(snake_keys(&camel), src);
    }

    #[test]
    fn escapes_and_whitespace() {
        let src = "{ \"duration_ms\" : 5, \"text\": \"say \\\"hi_there\\\":\", \"k\\\\\": \"v_w\" }";
        let camel = camel_keys(src);
        assert!(camel.contains("\"durationMs\" : 5"));
        assert!(camel.contains("\"say \\\"hi_there\\\":\""));
        assert!(camel.contains("\"v_w\""));
        assert_eq!(
            snake_keys(r#"{"durationMs":1,"text":"durationMs"}"#),
            r#"{"duration_ms":1,"text":"durationMs"}"#
        );
    }

    #[test]
    fn malformed_input_is_passed_through() {
        assert_eq!(camel_keys(r#"{"a_b"#), r#"{"a_b"#);
        assert_eq!(camel_keys(""), "");
        assert_eq!(camel_keys("\"x_y\\"), "\"x_y\\");
    }
}
