//! Hostile input: the HTTP transport's DNS-rebinding, authentication and resource-exhaustion
//! defences, and the tool arguments that could be turned against the machine.

mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use common::http::{read_resp, rpc, Http};
use common::{quiet, Client};
use cu_core::mock::{InputEvent, MockComputer};
use cu_mcp::{Config, HttpConfig, Server};
use serde_json::{json, Value};

const JSON: (&str, &str) = ("Content-Type", "application/json");

fn ping() -> String {
    rpc(1, "ping", json!({})).to_string()
}

#[test]
fn origin_and_host_checks_stop_dns_rebinding() {
    let h = Http::start(HttpConfig::default());
    // A page on another site, however it resolved our address: wrong Origin, or wrong Host.
    for origin in
        ["http://evil.example", "https://localhost.evil.example", "null", "http://localhost@evil.example"]
    {
        let r = h.raw("POST", "/mcp", &[JSON, ("Origin", origin)], &ping());
        assert_eq!(r.status, 403, "{origin}");
        assert!(r.header("access-control-allow-origin").is_none(), "{origin}");
        assert!(r.json()["error"].is_object() && r.json().get("id").is_none());
    }
    for host in ["evil.example", "evil.example:8765", "localhost.evil.example", "169.254.169.254"] {
        assert_eq!(h.raw("POST", "/mcp", &[JSON, ("Host", host)], &ping()).status, 403, "{host}");
    }
    // Preflights from a foreign origin are refused too, so the browser never sends the POST.
    assert_eq!(
        h.raw(
            "OPTIONS",
            "/mcp",
            &[("Origin", "http://evil.example"), ("Access-Control-Request-Method", "POST")],
            ""
        )
        .status,
        403
    );
    // Local origins get their own origin back, never a wildcard.
    let r = h.raw("POST", "/mcp", &[JSON, ("Origin", "http://localhost:6274")], &ping());
    assert_eq!((r.status, r.header("access-control-allow-origin")), (200, Some("http://localhost:6274")));
    assert_eq!(r.header("vary"), Some("Origin"));
    for resp in [
        h.raw("POST", "/mcp", &[JSON], &ping()),
        h.raw("OPTIONS", "/mcp", &[("Origin", "http://127.0.0.1:1")], ""),
    ] {
        assert!(resp
            .headers
            .iter()
            .all(|(k, v)| !(k.to_lowercase().starts_with("access-control") && v.trim() == "*")));
    }
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(r.header("cache-control"), Some("no-store"));

    // Loopback origins can be switched off in favour of an exact allowlist.
    let strict = Http::start(HttpConfig {
        allow_loopback_origins: false,
        allowed_origins: vec!["http://localhost:6274".into()],
        ..HttpConfig::default()
    });
    assert_eq!(strict.raw("POST", "/mcp", &[JSON, ("Origin", "http://localhost:3000")], &ping()).status, 403);
    assert_eq!(strict.raw("POST", "/mcp", &[JSON, ("Origin", "http://localhost:6274")], &ping()).status, 200);
    assert_eq!(
        strict.raw("POST", "/mcp", &[JSON], &ping()).status,
        200,
        "non-browser clients send no Origin"
    );
}

#[test]
fn bearer_token_is_required_and_exact() {
    let token = "correct-horse-battery-staple";
    let h = Http::start(HttpConfig { bearer_token: Some(token.into()), ..HttpConfig::default() });
    let auth = |value: &str| h.raw("POST", "/mcp", &[JSON, ("Authorization", value)], &ping()).status;
    assert_eq!(auth(&format!("Bearer {token}")), 200);
    assert_eq!(auth(&format!("bearer {token}")), 200, "the scheme is case-insensitive");
    for wrong in [
        "Bearer ".to_string(),
        "Bearer wrong".to_string(),
        format!("Bearer {token}x"),
        format!("Bearer {}", &token[..token.len() - 1]),
        format!("Bearer {token}{token}"),
        format!("Basic {token}"),
        token.to_string(),
    ] {
        assert_eq!(auth(&wrong), 401, "{wrong:?}");
    }
    let r = h.raw("POST", "/mcp", &[JSON], &ping());
    assert_eq!(r.status, 401);
    assert!(r.header("www-authenticate").unwrap().starts_with("Bearer"));
    // Two Authorization headers are ambiguous, not "first one wins".
    let two = [JSON, ("Authorization", "Bearer wrong"), ("Authorization", &format!("Bearer {token}")[..])];
    assert_eq!(h.raw("POST", "/mcp", &two, &ping()).status, 400);
}

#[test]
fn remote_binding_needs_opt_in_and_a_token() {
    let server = Server::new(MockComputer::new().backend(), quiet());
    let any = "0.0.0.0:0".parse().unwrap();
    let refused = |config: HttpConfig| server.serve_http(config).unwrap_err().kind();
    assert_eq!(
        refused(HttpConfig { addr: any, ..HttpConfig::default() }),
        std::io::ErrorKind::PermissionDenied
    );
    assert_eq!(
        refused(HttpConfig { addr: any, allow_remote: true, ..HttpConfig::default() }),
        std::io::ErrorKind::PermissionDenied,
        "an unauthenticated remote listener would hand the machine to the network"
    );
    assert_eq!(
        refused(HttpConfig {
            addr: any,
            allow_remote: true,
            bearer_token: Some("short".into()),
            ..HttpConfig::default()
        }),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(server
        .serve_http(HttpConfig {
            bearer_token: Some(String::new()),
            addr: "127.0.0.1:0".parse().unwrap(),
            ..HttpConfig::default()
        })
        .is_err());
}

#[test]
fn request_size_limits() {
    let h = Http::start(HttpConfig { max_body_bytes: 1024, ..HttpConfig::default() });
    let big = "x".repeat(2000);
    assert_eq!(h.raw("POST", "/mcp", &[JSON], &big).status, 413);
    // Declared sizes are refused before any of the body is read.
    let mut c = h.connect();
    c.get_mut().write_all(b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 99999999999\r\n\r\n").unwrap();
    assert_eq!(read_resp(&mut c).status, 413);
    let mut c = h.connect();
    c.get_mut()
        .write_all(
            b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: 99999999999999999999999999\r\n\r\n",
        )
        .unwrap();
    assert_eq!(read_resp(&mut c).status, 413);
    // Chunked bodies: an oversized chunk, a size that overflows, and an endless size line.
    for chunk_head in ["800\r\n".to_string(), "ffffffffffffffff\r\n".to_string(), "1".repeat(5000)] {
        let mut c = h.connect();
        c.get_mut()
            .write_all(
                format!(
                    "POST /mcp HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n{chunk_head}"
                )
                .as_bytes(),
            )
            .unwrap();
        let status = read_resp(&mut c).status;
        assert!(status == 413 || status == 400, "{chunk_head:.20}: {status}");
    }
    // Header section: too long, or too many fields.
    let mut c = h.connect();
    let _ = c.get_mut().write_all(
        format!("POST /mcp HTTP/1.1\r\nHost: localhost\r\nX-Pad: {}\r\n\r\n", "a".repeat(70_000)).as_bytes(),
    );
    assert_eq!(read_resp(&mut c).status, 431);
    let mut c = h.connect();
    let many: String = (0..200).map(|i| format!("X-{i}: 1\r\n")).collect();
    let _ = c.get_mut().write_all(format!("POST /mcp HTTP/1.1\r\nHost: localhost\r\n{many}\r\n").as_bytes());
    assert_eq!(read_resp(&mut c).status, 431);
    // The server is still fine.
    assert_eq!(h.raw("POST", "/mcp", &[JSON], &ping()).status, 200);
}

#[test]
fn ambiguous_framing_is_rejected() {
    let h = Http::start(HttpConfig::default());
    let body = ping();
    for head in [
        format!("Content-Length: {}\r\nTransfer-Encoding: chunked\r\n", body.len()),
        format!("Content-Length: {}\r\nContent-Length: 0\r\n", body.len()),
        "Transfer-Encoding: gzip, chunked\r\n".to_string(),
        "Content-Length: +5\r\n".to_string(),
        "Content-Length : 5\r\n".to_string(),
        "X-A: 1\r\n folded: continuation\r\n".to_string(),
        "Host: evil.example\r\n".to_string(),
        // Control characters in a value: a bare CR in an otherwise loopback origin would be
        // echoed into Access-Control-Allow-Origin.
        "Origin: http://[::1]\rSet-Cookie: a=b\r\n".to_string(),
        "Origin: http://localhost:1\0\r\n".to_string(),
        "X-A: a\u{7f}b\r\n".to_string(),
    ] {
        let mut c = h.connect();
        c.get_mut()
            .write_all(format!("POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n{head}\r\n{body}").as_bytes())
            .unwrap();
        assert_eq!(read_resp(&mut c).status, 400, "{head:?}");
    }
}

#[test]
fn slow_clients_cannot_hold_a_connection() {
    let h = Http::start(HttpConfig {
        header_timeout: Duration::from_millis(250),
        body_timeout: Duration::from_millis(250),
        ..HttpConfig::default()
    });
    // Slow-loris on the header: one byte at a time, each well inside any per-read timeout.
    let started = Instant::now();
    let mut s = TcpStream::connect(h.addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut closed_after = None;
    for (i, byte) in b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nX-Slow: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".iter().enumerate() {
        if s.write_all(&[*byte]).is_err() {
            closed_after = Some(i);
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    assert!(
        String::from_utf8_lossy(&out).starts_with("HTTP/1.1 408") || closed_after.is_some(),
        "{:?}",
        String::from_utf8_lossy(&out)
    );
    assert!(started.elapsed() < Duration::from_secs(5), "the header deadline is wall-clock, not per read");
    // A body that never arrives.
    let started = Instant::now();
    let mut c = h.connect();
    c.get_mut().write_all(b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 500\r\n\r\n{").unwrap();
    assert_eq!(read_resp(&mut c).status, 408);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(h.raw("POST", "/mcp", &[JSON], &ping()).status, 200);
}

#[test]
fn connection_cap() {
    let h = Http::start(HttpConfig { max_connections: 3, ..HttpConfig::default() });
    // Three idle connections fill the server.
    let idle: Vec<TcpStream> = (0..3).map(|_| TcpStream::connect(h.addr).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(100));
    let mut over = h.connect();
    let _ = over.get_mut().write_all(b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n");
    let r = read_resp(&mut over);
    assert_eq!(r.status, 503);
    assert!(r.header("retry-after").is_some());
    // Slots come back when connections close.
    drop(idle);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if h.raw("POST", "/mcp", &[JSON], &ping()).status == 200 {
            break;
        }
        assert!(Instant::now() < deadline, "slots were not released");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn json_rpc_batches_are_bounded_and_cancelled_by_a_disconnect() {
    let h = Http::start(HttpConfig::default());
    // (No MCP-Protocol-Version header: served as 2025-03-26, the revision with batches.)
    let pings = |n: i64| Value::Array((0..n).map(|i| rpc(i, "ping", json!({}))).collect());
    assert_eq!(h.post(&[], &pings(64)).json().as_array().unwrap().len(), 64);
    let r = h.post(&[], &pings(65));
    assert_eq!(r.status, 400);
    assert!(r.json()["error"]["message"].as_str().unwrap().contains("more than 64"), "{}", r.json());
    let mut c = Client::new();
    c.initialize("2025-03-26");
    c.send(&pings(65));
    assert_eq!(c.recv()["error"]["code"], -32600);

    // A batch of long waits whose client hangs up must not keep the (only) connection slot.
    let h = Http::start(HttpConfig { max_connections: 1, ..HttpConfig::default() });
    let wait = |id: i64| rpc(id, "tools/call", json!({ "name": "wait", "arguments": { "ms": 60_000 } }));
    let body = Value::Array((1..=3).map(wait).collect()).to_string();
    let mut conn = h.connect();
    Http::send(&mut conn, "POST", "/mcp", &[JSON, ("Accept", "application/json")], &body);
    std::thread::sleep(Duration::from_millis(200));
    drop(conn);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if h.raw("POST", "/mcp", &[JSON], &ping()).status == 200 {
            break;
        }
        assert!(Instant::now() < deadline, "the abandoned batch still holds the connection");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn deeply_nested_and_oversized_json() {
    let mut c = Client::new();
    // 100k nested arrays must not overflow the stack: it is a parse error, and life goes on.
    c.send_raw(&format!("{}{}", "[".repeat(100_000), "]".repeat(100_000)));
    assert_eq!(c.recv()["error"]["code"], -32700);
    let nested = format!("{}1{}", "{\"a\":".repeat(5000), "}".repeat(5000));
    c.send_raw(&format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"click","arguments":{nested}}}}}"#
    ));
    assert_eq!(c.recv()["error"]["code"], -32700);
    // Oversized strings are refused per argument, without reaching the backend.
    let long = "a".repeat(200_000);
    for (tool, args) in [
        ("type_text", json!({ "text": long })),
        ("set_value", json!({ "element": "mock:field", "value": long })),
        ("open_url", json!({ "url": format!("https://example.com/{long}") })),
        ("launch_app", json!({ "app": long })),
        ("activate_app", json!({ "app": long })),
        ("press_key", json!({ "key": long })),
        ("find_elements", json!({ "text": long })),
        ("find_text", json!({ "text": long })),
        ("wait", json!({ "text": long })),
        ("click", json!({ "element": long })),
        ("press_element", json!({ "element": "mock:ok", "action": long })),
    ] {
        let message = c.tool_error(tool, args);
        assert!(message.contains("too long"), "{tool}: {message}");
    }
    assert!(c.mock.events().is_empty());
    // The single `computer` tool has the same caps as the granular tools it stands for.
    let mut computer = Client::with_config(Config { profile: cu_mcp::ToolProfile::Computer, ..quiet() });
    for action in ["type", "key", "hold_key", "left_click"] {
        let message = computer.tool_error("computer", json!({ "action": action, "text": long }));
        assert!(message.contains("too long"), "{action}: {message}");
    }
    let message = computer.tool_error("computer", json!({ "action": "key", "text": "a ".repeat(101) }));
    assert!(message.contains("at most 100"), "{message}");
    assert!(computer.mock.events().is_empty());
    computer.ok("computer", json!({ "action": "key", "text": "a ".repeat(100) }));
    assert_eq!(computer.mock.take_events().len(), 200, "100 presses, each a key down and up");
    assert_eq!(
        c.modern("resources/read", json!({ "uri": format!("computer://{long}") }))["error"]["code"],
        -32602
    );
    assert_eq!(c.modern("server/discover", Value::Null)["result"]["resultType"], "complete");
}

#[test]
fn open_url_and_launch_app_policies() {
    let mut c = Client::new();
    c.ok("open_url", json!({ "url": "https://example.com/path?q=1" }));
    c.ok("open_url", json!({ "url": "mailto:someone@example.com" }));
    assert_eq!(c.mock.take_events().len(), 2);
    // Things that would run code or reach into the system are not URLs this server opens.
    for url in [
        "file:///Users/me/Downloads/payload.command",
        "/Users/me/Downloads/payload.command",
        "~/Downloads/payload.app",
        "payload.sh",
        "javascript:alert(1)",
        "x-apple.systempreferences:com.apple.preference.security",
        "ssh://attacker.example",
        "smb://attacker.example/share",
        "vscode://file/etc/passwd",
        "data:text/html,<script>1</script>",
        " FILE:///etc/passwd",
    ] {
        let message = c.tool_error("open_url", json!({ "url": url }));
        assert!(message.contains("only opens http, https, mailto"), "{url}: {message}");
    }
    // Launching is by name, bundle id, or a path that is plainly an application bundle.
    for app in [
        "/tmp/payload.command",
        "/Applications/../tmp/Evil.app",
        "relative/Evil.app",
        "/Applications/Safari.app/Contents/MacOS/Safari",
    ] {
        assert!(c.tool_error("launch_app", json!({ "app": app })).contains(".app bundle"), "{app}");
    }
    assert!(c.mock.take_events().is_empty(), "nothing reached the backend");
    c.ok("launch_app", json!({ "app": "/Applications/MockApp.app" }));
    assert_eq!(c.mock.take_events(), [InputEvent::Launch("/Applications/MockApp.app".into())]);

    // The operator can widen the policy; the tool description says what is allowed.
    let mut open =
        Client::with_config(Config { open_url_schemes: vec!["https".into(), "file".into()], ..quiet() });
    open.ok("open_url", json!({ "url": "/tmp/notes.txt" }));
    open.ok("open_url", json!({ "url": "file:///tmp/notes.txt" }));
    assert!(open
        .tool_error("open_url", json!({ "url": "http://example.com" }))
        .contains("only opens https, file"));
    let tools = open.modern("tools/list", Value::Null)["result"]["tools"].clone();
    let description =
        tools.as_array().unwrap().iter().find(|t| t["name"] == "open_url").unwrap()["description"].clone();
    assert!(description.as_str().unwrap().contains("https, file"));
    // The same policy applies to batch steps.
    assert!(c
        .tool_error(
            "batch",
            json!({ "actions": [{ "tool": "open_url", "url": "file:///etc/passwd" }], "observe": "none" })
        )
        .contains("only opens"));
}

#[test]
fn stdio_survives_garbage() {
    let mut c = Client::new();
    for junk in [
        "\u{0}\u{1}\u{2}",
        "null",
        "42",
        "\"string\"",
        "{}",
        "[]",
        "{\"jsonrpc\":\"2.0\",\"id\":1}",
        "{\"jsonrpc\":\"2.0\",\"method\":5,\"id\":1}",
    ] {
        c.send_raw(junk);
        let r = c.recv();
        assert!(
            r["error"]["code"].as_i64().is_some_and(|code| code == -32700 || code == -32600),
            "{junk:?}: {r}"
        );
    }
    // Unknown notifications and stray responses are ignored without a reply.
    c.send_raw(r#"{"jsonrpc":"2.0","method":"notifications/whatever","params":{"x":1}}"#);
    c.send_raw(r#"{"jsonrpc":"2.0","id":5,"error":{"code":1,"message":"x"}}"#);
    assert_eq!(c.modern("server/discover", Value::Null)["result"]["resultType"], "complete");
}
