//! Wire shapes pinned to the examples published with the MCP specification.
//!
//! `tests/fixtures/spec/2026-07-28` holds files copied verbatim from
//! `schema/2026-07-28/examples` of the specification repository. Requests are replayed as they
//! are; each response is compared with the spec's example of that response type: every member
//! the example has that this server also sends must have the same JSON type, and the members
//! the schema marks required must be present.

mod common;

use common::http::Http;
use common::{with_meta, Client, MODERN};
use cu_mcp::{Config, HttpConfig};
use serde_json::{json, Value};

fn fixture(path: &str) -> Value {
    let full = format!("{}/tests/fixtures/spec/2026-07-28/{path}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("{full}: {e}")))
        .unwrap_or_else(|e| panic!("{full}: {e}"))
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Members present on both sides must agree in JSON type (recursing into objects, and into the
/// first element of arrays); `required` members must be present in `actual`.
fn assert_same_shape(what: &str, actual: &Value, example: &Value, required: &[&str]) {
    for key in required {
        assert!(actual.get(key).is_some(), "{what}: required member `{key}` is missing in {actual}");
    }
    let (Some(a), Some(e)) = (actual.as_object(), example.as_object()) else {
        assert_eq!(kind(actual), kind(example), "{what}");
        return;
    };
    for (key, ev) in e {
        let Some(av) = a.get(key) else { continue };
        assert_eq!(kind(av), kind(ev), "{what}.{key}: {av} vs example {ev}");
        match (av, ev) {
            (Value::Object(_), Value::Object(_)) => assert_same_shape(&format!("{what}.{key}"), av, ev, &[]),
            (Value::Array(aa), Value::Array(ea)) => {
                if let (Some(a0), Some(e0)) = (aa.first(), ea.first()) {
                    assert_same_shape(&format!("{what}.{key}[0]"), a0, e0, &[]);
                }
            }
            _ => {}
        }
    }
}

/// Send a fixture request unchanged and return the response.
fn replay(c: &mut Client, path: &str) -> Value {
    let request = fixture(path);
    c.send(&request);
    c.wait_response(&request["id"])
}

#[test]
fn discover() {
    let mut c = Client::new();
    let r = replay(&mut c, "DiscoverRequest/server-discover-request");
    let example = fixture("DiscoverResultResponse/discover-result-response");
    assert_eq!(r["id"], "discover-1");
    assert_same_shape(
        "DiscoverResult",
        &r["result"],
        &example["result"],
        &["resultType", "supportedVersions", "capabilities", "ttlMs", "cacheScope"],
    );
    let result = &r["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"][0], MODERN);
    assert!(result["ttlMs"].as_u64().is_some());
    assert!(["public", "private"].contains(&result["cacheScope"].as_str().unwrap()));
    let info = &result["_meta"]["io.modelcontextprotocol/serverInfo"];
    assert!(info["name"].is_string() && info["version"].is_string());
    // Capabilities only use members the schema defines, with the schema's types.
    let caps = result["capabilities"].as_object().unwrap();
    for (name, value) in caps {
        assert!(
            ["tools", "prompts", "resources", "logging", "completions", "extensions", "experimental"]
                .contains(&name.as_str()),
            "{name}"
        );
        assert!(value.is_object(), "{name}");
    }
    assert_eq!(caps["tools"]["listChanged"], false);
    assert_eq!(caps["resources"], json!({ "listChanged": false, "subscribe": false }));
    assert_eq!(caps["completions"], json!({}));
}

#[test]
fn lists() {
    let mut c = Client::new();
    for (request, response, key, required) in [
        (
            "ListToolsRequest/list-tools-request",
            "ListToolsResultResponse/list-tools-result-response",
            "tools",
            &["name", "inputSchema"][..],
        ),
        (
            "ListResourcesRequest/list-resources-request",
            "ListResourcesResultResponse/list-resources-result-response",
            "resources",
            &["uri", "name"],
        ),
        (
            "ListPromptsRequest/list-prompts-request",
            "ListPromptsResultResponse/list-prompts-result-response",
            "prompts",
            &["name"],
        ),
        (
            "ListResourceTemplatesRequest/list-resource-templates-request",
            "ListResourceTemplatesResultResponse/list-resource-templates-result-response",
            "resourceTemplates",
            &["uriTemplate", "name"],
        ),
    ] {
        let mut req = fixture(request);
        // The example requests page with a cursor; ask for the first page instead.
        if let Some(p) = req["params"].as_object_mut() {
            p.remove("cursor");
        }
        c.send(&req);
        let r = c.wait_response(&req["id"]);
        let example = fixture(response);
        assert_same_shape(key, &r["result"], &example["result"], &["resultType", key, "ttlMs", "cacheScope"]);
        for item in r["result"][key].as_array().unwrap() {
            for member in required {
                assert!(item.get(member).is_some(), "{key} item lacks `{member}`: {item}");
            }
        }
        assert!(r["result"].get("nextCursor").is_none(), "{key}: a single page has no nextCursor");
    }
    // Every tool: `inputSchema.type` is "object"; annotations hold only the schema's hints.
    let tools = c.modern("tools/list", Value::Null)["result"]["tools"].clone();
    for t in tools.as_array().unwrap() {
        assert_eq!(t["inputSchema"]["type"], "object", "{}", t["name"]);
        let name = t["name"].as_str().unwrap();
        assert!(
            (1..=128).contains(&name.len())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
        );
        for (hint, v) in t["annotations"].as_object().unwrap() {
            assert!(
                ["readOnlyHint", "destructiveHint", "idempotentHint", "openWorldHint"]
                    .contains(&hint.as_str()),
                "{name}: {hint}"
            );
            assert!(v.is_boolean());
        }
        if let Some(out) = t.get("outputSchema") {
            assert_eq!(out["type"], "object", "{name}");
        }
    }
    // Deterministic order (the spec asks for it so clients and prompt caches can rely on it).
    assert_eq!(tools, c.modern("tools/list", Value::Null)["result"]["tools"]);
}

#[test]
fn pagination_cursors() {
    let mut c = Client::with_config(Config { page_size: Some(8), ..common::quiet() });
    let mut names = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let params = cursor.as_ref().map_or(json!({}), |c| json!({ "cursor": c }));
        let r = c.modern("tools/list", params);
        let result = &r["result"];
        assert_eq!(
            (&result["cacheScope"], result["ttlMs"].is_u64()),
            (&json!("public"), true),
            "every page carries cache hints"
        );
        let page = result["tools"].as_array().unwrap();
        assert!(!page.is_empty() && page.len() <= 8);
        names.extend(page.iter().map(|t| t["name"].as_str().unwrap().to_string()));
        pages += 1;
        match result.get("nextCursor") {
            Some(next) => cursor = Some(next.as_str().expect("cursor is a string").to_string()),
            None => break,
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(names, c.server.tool_names());
    // The spec's example cursor means nothing to this server: -32602, like its invalid-cursor example.
    let example = fixture("InvalidParamsError/invalid-cursor");
    // ("eyJwYWdlIjogM30=" is the cursor used in the spec's pagination examples.)
    for bad in [json!("eyJwYWdlIjogM30="), json!(""), json!(7), json!("AAAA")] {
        let r = c.modern("tools/list", json!({ "cursor": bad }));
        assert_eq!(r["error"]["code"], example["code"], "{bad}");
    }
    // Other lists paginate the same way.
    let r = c.modern("resources/list", Value::Null);
    assert!(
        r["result"].get("nextCursor").is_none() && r["result"]["resources"].as_array().unwrap().len() == 5
    );
}

#[test]
fn tool_calls_and_errors() {
    let mut c = Client::new();
    // The example calls a tool this server does not have: the spec's "unknown tool" error.
    let r = replay(&mut c, "CallToolRequest/call-tool-request");
    let example = fixture("InvalidParamsError/unknown-tool");
    assert_eq!(r["error"]["code"], example["code"]);
    let name = fixture("CallToolRequest/call-tool-request")["params"]["name"].as_str().unwrap().to_string();
    assert_eq!(
        r["error"]["message"],
        example["message"].as_str().unwrap().replace("invalid_tool_name", &name)
    );
    // A malformed call (arguments not an object) is a protocol error too.
    let r = c.modern("tools/call", json!({ "name": "click", "arguments": [1, 2] }));
    assert_eq!(r["error"]["code"], fixture("InvalidParamsError/malformed-tool-call")["code"]);
    // A successful call has the example's shape; so does a tool-execution error.
    let example = fixture("CallToolResultResponse/call-tool-result-response");
    let ok = c.modern("tools/call", json!({ "name": "list_apps", "arguments": {} }));
    assert_same_shape("CallToolResult", &ok["result"], &example["result"], &["resultType", "content"]);
    assert_eq!(ok["result"]["isError"], false);
    // structuredContent conforms to the declared outputSchema and is mirrored as JSON text.
    let structured = &ok["result"]["structuredContent"];
    assert!(structured["apps"].is_array());
    let mirrored: Value = serde_json::from_str(ok["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&mirrored, structured);
    // Invalid arguments are a tool execution error the model can read, not a protocol error.
    let bad = c.modern("tools/call", json!({ "name": "click", "arguments": { "x": "left" } }));
    assert_eq!(bad["result"]["isError"], true);
    assert_eq!(bad["result"]["content"][0]["type"], "text");
    // Unknown method: -32601, as in the example.
    let r = c.modern("tasks/get", json!({ "taskId": "x" }));
    assert_eq!(r["error"]["code"], fixture("MethodNotFoundError/prompts-not-supported")["code"]);
    // Unparseable input: -32700 with no id.
    c.send_raw("{not json");
    let r = c.recv();
    assert_eq!(r["error"]["code"], fixture("ParseError/invalid-json")["code"]);
    assert!(r.get("id").is_none());
}

#[test]
fn progress_tokens_and_per_request_logging() {
    let mut c = Client::new();
    let mut params = fixture("CallToolRequestParams/tool-call-params-with-progress-token");
    let token = params["_meta"]["progressToken"].clone();
    params["name"] = "batch".into();
    params["arguments"] =
        json!({ "actions": [{ "tool": "wait", "ms": 1 }, { "tool": "wait", "ms": 1 }], "observe": "none" });
    let meta =
        with_meta(params, json!({ "progressToken": token, "io.modelcontextprotocol/logLevel": "info" }));
    let r = c.request("tools/call", meta);
    assert_eq!(r["result"]["isError"], false, "{r}");
    let example = fixture("ProgressNotification/progress-message");
    let log_example = fixture("LoggingMessageNotification/log-database-connection-failed");
    let mut last = f64::NEG_INFINITY;
    let (mut progress, mut logs) = (0, 0);
    for n in &c.notifications {
        match n["method"].as_str().unwrap() {
            "notifications/progress" => {
                progress += 1;
                assert_same_shape(
                    "progress",
                    &n["params"],
                    &example["params"],
                    &["progressToken", "progress"],
                );
                assert_eq!(n["params"]["progressToken"], token);
                let p = n["params"]["progress"].as_f64().unwrap();
                assert!(p > last, "progress must increase");
                last = p;
            }
            "notifications/message" => {
                logs += 1;
                assert_same_shape("log", &n["params"], &log_example["params"], &["level", "data"]);
            }
            other => panic!("unexpected notification {other}"),
        }
    }
    assert!(progress >= 2 && logs >= 2, "{:?}", c.notifications);
    // Without the opt-ins, the same call is silent.
    c.notifications.clear();
    c.ok("batch", json!({ "actions": [{ "tool": "wait", "ms": 1 }], "observe": "none" }));
    assert!(c.notifications.is_empty());
}

#[test]
fn resources_prompts_and_completion() {
    let mut c = Client::new();
    // The example reads a file resource this server does not have: -32602 (not the legacy -32002).
    let r = replay(&mut c, "ReadResourceRequest/read-resource-request");
    assert_eq!(r["error"]["code"], -32602);
    assert!(r["error"]["data"]["uri"].is_string());
    let example = fixture("ReadResourceResultResponse/read-resource-result-response-with-ttl");
    let r = c.modern("resources/read", json!({ "uri": "computer://apps" }));
    assert_same_shape(
        "ReadResourceResult",
        &r["result"],
        &example["result"],
        &["resultType", "contents", "ttlMs", "cacheScope"],
    );
    assert_eq!(r["result"]["cacheScope"], "private");
    assert!(!r["result"]["contents"].as_array().unwrap().is_empty());
    // Handshake-era clients get the code their revisions define.
    let mut legacy = Client::new();
    legacy.initialize("2025-11-25");
    assert_eq!(
        legacy.request("resources/read", json!({ "uri": "computer://nope" }))["error"]["code"],
        -32002
    );

    let r = replay(&mut c, "GetPromptRequest/get-prompt-request");
    assert_eq!(r["error"]["code"], fixture("InvalidParamsError/unknown-prompt")["code"]);
    let example = fixture("GetPromptResultResponse/get-prompt-result-response");
    let r = c.modern(
        "prompts/get",
        json!({ "name": "operate_computer", "arguments": { "task": "t", "app": "Notes" } }),
    );
    assert_same_shape("GetPromptResult", &r["result"], &example["result"], &["resultType", "messages"]);
    assert!(r["result"]["messages"][0]["content"]["text"].as_str().unwrap().contains("\"Notes\""));

    // The example completes an argument of a prompt this server does not have.
    let r = replay(&mut c, "CompleteRequest/completion-request");
    assert_eq!(r["error"]["code"], -32602);
    let example = fixture("CompleteResultResponse/completion-result-response");
    let complete = |c: &mut Client, reference: Value, name: &str, value: &str| {
        c.modern(
            "completion/complete",
            json!({ "ref": reference, "argument": { "name": name, "value": value } }),
        )
    };
    let r = complete(&mut c, json!({ "type": "ref/prompt", "name": "operate_computer" }), "app", "mo");
    assert_same_shape("CompleteResult", &r["result"], &example["result"], &["resultType", "completion"]);
    assert_eq!(r["result"]["completion"], json!({ "values": ["MockApp"], "total": 1, "hasMore": false }));
    let r =
        complete(&mut c, json!({ "type": "ref/resource", "uri": "computer://app/{app}/ui-tree" }), "app", "");
    assert_eq!(r["result"]["completion"]["values"], json!(["MockApp"]));
    let r = complete(
        &mut c,
        json!({ "type": "ref/resource", "uri": "computer://window/{window_id}/screenshot" }),
        "window_id",
        "",
    );
    assert_eq!(r["result"]["completion"]["values"], json!(["1"]));
    let r = complete(&mut c, json!({ "type": "ref/prompt", "name": "operate_computer" }), "task", "x");
    assert_eq!(r["result"]["completion"]["values"], json!([]));
    assert_eq!(
        complete(&mut c, json!({ "type": "ref/resource", "uri": "file:///{path}" }), "path", "")["error"]
            ["code"],
        -32602
    );
    assert_eq!(
        c.modern("completion/complete", json!({ "ref": { "type": "ref/prompt" } }))["error"]["code"],
        -32602
    );
}

#[test]
fn subscriptions() {
    let c = Client::new();
    let request = fixture("SubscriptionsListenRequest/listen-for-list-changes");
    c.send(&request);
    let ack = c.recv();
    let example = fixture("SubscriptionsAcknowledgedNotification/listen-acknowledged");
    assert_eq!(ack["method"], example["method"]);
    assert_same_shape("ack", &ack["params"], &example["params"], &["notifications", "_meta"]);
    assert_eq!(ack["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"], request["id"]);
    assert!(ack.get("id").is_none());
    // Cancel it the way the spec's example does.
    let mut cancel = fixture("CancelledNotification/user-requested-cancellation");
    cancel["params"]["requestId"] = request["id"].clone();
    c.send(&cancel);
    assert!(c.recv_timeout(std::time::Duration::from_millis(100)).is_none());
    // Where a stream cannot stay open, the subscription is closed with the example's response.
    let conn = c.server.connection();
    let closed: Value = serde_json::from_str(&conn.handle_line(&request.to_string()).unwrap()).unwrap();
    let example = fixture("SubscriptionsListenResultResponse/listen-closed-response");
    assert_same_shape("listen result", &closed["result"], &example["result"], &["resultType", "_meta"]);
    assert_eq!(closed["result"]["_meta"]["io.modelcontextprotocol/subscriptionId"], request["id"]);
}

#[test]
fn version_and_header_errors_over_http() {
    let h = Http::start(HttpConfig::default());
    // Unsupported version: 400 with the example's error shape and the versions we do support.
    let example = fixture("UnsupportedProtocolVersionError/unsupported-version");
    let requested = example["error"]["data"]["requested"].as_str().unwrap();
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {
        "_meta": { "io.modelcontextprotocol/protocolVersion": requested, "io.modelcontextprotocol/clientCapabilities": {} } } });
    let r = h.post(&[("MCP-Protocol-Version", requested), ("Mcp-Method", "tools/list")], &body);
    assert_eq!(r.status, 400);
    let err = r.json();
    assert_same_shape(
        "UnsupportedProtocolVersion",
        &err["error"],
        &example["error"],
        &["code", "message", "data"],
    );
    assert_eq!(err["error"]["code"], example["error"]["code"]);
    assert_eq!(err["error"]["data"]["requested"], requested);
    assert_eq!(err["error"]["data"]["supported"][0], MODERN);

    // Header mismatch: 400, -32020, and the example's message format.
    let example = fixture("HeaderMismatchError/header-mismatch");
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": with_meta(json!({ "name": "bar", "arguments": {} }), json!({})) });
    let r =
        h.post(&[("MCP-Protocol-Version", MODERN), ("Mcp-Method", "tools/call"), ("Mcp-Name", "foo")], &body);
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"], example["error"]);

    // Unknown method: 404 with a JSON-RPC -32601 body, so a client can tell it from a plain 404.
    let r = h.modern(2, "ping", json!({}), None);
    assert_eq!((r.status, r.json()["error"]["code"].as_i64()), (404, Some(-32601)));
    // Missing required `_meta`: 400 with -32602.
    let body = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": { "_meta": { "io.modelcontextprotocol/protocolVersion": MODERN } } });
    let r = h.post(&[("MCP-Protocol-Version", MODERN), ("Mcp-Method", "tools/list")], &body);
    assert_eq!((r.status, r.json()["error"]["code"].as_i64()), (400, Some(-32602)));
    // GET and DELETE are not part of this revision; sessions are neither minted nor echoed.
    for method in ["GET", "DELETE"] {
        assert_eq!(
            h.raw(method, "/mcp", &[("Accept", "text/event-stream"), ("Mcp-Session-Id", "abc")], "").status,
            405
        );
    }
    let r = h.modern(4, "tools/list", json!({}), None);
    assert!(r.status == 200 && r.header("mcp-session-id").is_none());
}
