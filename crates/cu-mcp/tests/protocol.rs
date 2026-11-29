//! Protocol conformance over the stdio transport (in-memory pipes).

mod common;

use std::time::{Duration, Instant};

use common::{quiet, with_meta, Client, MODERN};
use cu_mcp::Config;
use serde_json::{json, Value};

const LEGACY: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

#[test]
fn discover_advertises_versions_capabilities_and_cache_hints() {
    let mut c = Client::new();
    let r = c.modern("server/discover", Value::Null);
    let res = &r["result"];
    assert_eq!(res["resultType"], "complete");
    let versions: Vec<&str> =
        res["supportedVersions"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(versions, [MODERN, "2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"]);
    assert!(res["capabilities"]["tools"].is_object());
    assert!(res["capabilities"]["resources"].is_object());
    assert!(res["capabilities"]["prompts"].is_object());
    assert!(res["instructions"].as_str().unwrap().contains("screenshot"));
    assert!(res["ttlMs"].as_u64().unwrap() > 0);
    assert_eq!(res["cacheScope"], "public");
    assert_eq!(res["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "cu-mcp");
    c.close().unwrap();
}

#[test]
fn modern_requests_are_stateless_and_shaped() {
    let mut c = Client::new();
    let r = c.modern("tools/list", Value::Null);
    let res = &r["result"];
    assert_eq!(res["resultType"], "complete");
    assert_eq!(res["cacheScope"], "public");
    let tools = res["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    for n in [
        "screenshot",
        "click",
        "drag",
        "scroll",
        "type_text",
        "press_key",
        "get_ui_tree",
        "find_elements",
        "press_element",
        "set_value",
        "focus_element",
        "list_apps",
        "list_windows",
        "launch_app",
        "activate_app",
        "focus_window",
        "open_url",
        "find_text",
        "wait",
        "batch",
    ] {
        assert!(names.contains(&n), "missing {n}");
    }
    let shot = tools.iter().find(|t| t["name"] == "screenshot").unwrap();
    assert_eq!(shot["annotations"]["readOnlyHint"], true);
    assert!(shot["outputSchema"].is_object());
    let click = tools.iter().find(|t| t["name"] == "click").unwrap();
    assert_eq!(click["annotations"]["destructiveHint"], true);
    // Deterministic order across calls.
    let again = c.modern("tools/list", Value::Null);
    assert_eq!(again["result"]["tools"], res["tools"]);
    c.close().unwrap();
}

#[test]
fn initialize_handshake_across_legacy_versions() {
    for version in LEGACY {
        let mut c = Client::new();
        let r = c.initialize(version);
        let res = &r["result"];
        assert_eq!(res["protocolVersion"], version, "{r}");
        assert_eq!(res["serverInfo"]["name"], "cu-mcp");
        assert!(res["capabilities"]["tools"].is_object());
        assert!(res.get("resultType").is_none(), "legacy results carry no resultType");
        // The initialized notification gets no response; the next message answers the ping.
        let ping = c.request("ping", Value::Null);
        assert_eq!(ping["result"], json!({}));
        let list = c.request("tools/list", Value::Null);
        let tools = list["result"]["tools"].as_array().unwrap();
        let shot = tools.iter().find(|t| t["name"] == "screenshot").unwrap();
        let has_annotations = version != "2024-11-05";
        let has_structured = version >= "2025-06-18";
        assert_eq!(shot.get("annotations").is_some(), has_annotations, "{version}");
        assert_eq!(shot.get("outputSchema").is_some(), has_structured, "{version}");
        assert_eq!(shot.get("title").is_some(), has_structured, "{version}");
        assert!(list["result"].get("ttlMs").is_none());
        // structuredContent only for 2025-06-18+.
        let call = c.request("tools/call", json!({ "name": "list_apps", "arguments": {} }));
        assert_eq!(call["result"].get("structuredContent").is_some(), has_structured, "{version}: {call}");
        assert_eq!(call["result"]["isError"], false);
        c.close().unwrap();
    }
}

#[test]
fn initialize_negotiates_unknown_and_modern_versions_down() {
    for requested in ["1999-01-01", MODERN] {
        let mut c = Client::new();
        let r = c.initialize(requested);
        assert_eq!(r["result"]["protocolVersion"], "2025-11-25");
        c.close().unwrap();
    }
}

#[test]
fn per_request_meta_overrides_legacy_session() {
    let mut c = Client::new();
    c.initialize("2024-11-05");
    let r = c.modern("tools/list", Value::Null);
    assert_eq!(r["result"]["resultType"], "complete");
    assert!(r["result"]["tools"][0].get("annotations").is_some());
    c.close().unwrap();
}

#[test]
fn version_errors() {
    let mut c = Client::new();
    // No _meta and no initialize.
    let r = c.request("tools/list", Value::Null);
    assert_eq!(r["error"]["code"], -32602);
    assert!(r["error"]["data"]["supported"].as_array().unwrap().len() >= 5);
    // Unknown version.
    let r = c.request(
        "tools/list",
        json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "1900-01-01" } }),
    );
    assert_eq!(r["error"]["code"], -32022);
    assert_eq!(r["error"]["data"]["requested"], "1900-01-01");
    assert_eq!(r["error"]["data"]["supported"][0], MODERN);
    // Modern version without clientCapabilities.
    let r =
        c.request("tools/list", json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": MODERN } }));
    assert_eq!(r["error"]["code"], -32602);
    // Bad log level.
    let r =
        c.request("tools/list", with_meta(json!({}), json!({ "io.modelcontextprotocol/logLevel": "loud" })));
    assert_eq!(r["error"]["code"], -32602);
    // Legacy-only methods are not part of the modern protocol.
    let r = c.modern("logging/setLevel", json!({ "level": "info" }));
    assert_eq!(r["error"]["code"], -32601);
    c.close().unwrap();
}

#[test]
fn malformed_input() {
    let mut c = Client::new();
    c.send_raw("{not json");
    let r = c.recv();
    assert_eq!(r["error"]["code"], -32700);
    assert!(r.get("id").is_none());
    c.send_raw(r#"{"id": 3, "method": "ping"}"#);
    let r = c.recv();
    assert_eq!(r["error"]["code"], -32600);
    assert_eq!(r["id"], 3);
    c.send_raw(r#"{"jsonrpc":"2.0","id":{"x":1},"method":"ping"}"#);
    assert_eq!(c.recv()["error"]["code"], -32600);
    c.send_raw("[]");
    assert_eq!(c.recv()["error"]["code"], -32600);
    c.send_raw("   ");
    let r = c.modern("no/such/method", Value::Null);
    assert_eq!(r["error"]["code"], -32601);
    let r = c.modern("tools/call", json!({ "name": "nope", "arguments": {} }));
    assert_eq!(r["error"]["code"], -32602);
    assert!(r["error"]["message"].as_str().unwrap().contains("Unknown tool"));
    let r = c.modern("tools/call", json!({ "name": "click", "arguments": [1, 2] }));
    assert_eq!(r["error"]["code"], -32602);
    let r = c.modern("tools/call", json!({ "arguments": {} }));
    assert_eq!(r["error"]["code"], -32602);
    // Bad argument types are tool errors the model can read, not protocol errors.
    let r = c.call("click", json!({ "x": "left", "y": 3 }));
    assert_eq!(r["isError"], true);
    assert!(common::text(&r).contains("invalid arguments"));
    let r = c.call("click", json!({ "x": 1, "y": 2, "bogus": true }));
    assert_eq!(r["isError"], true);
    let r = c.modern("tools/list", json!({ "cursor": "abc" }));
    assert_eq!(r["error"]["code"], -32602);
    // Responses from the client are ignored silently.
    c.send_raw(r#"{"jsonrpc":"2.0","id":99,"result":{}}"#);
    assert_eq!(c.modern("server/discover", Value::Null)["result"]["resultType"], "complete");
    c.close().unwrap();
}

#[test]
fn json_rpc_batches_exist_only_in_2025_03_26() {
    // Before a handshake, and under any other revision, a batch is an invalid request.
    let mut c = Client::new();
    let meta = with_meta(json!({}), json!({}));
    c.send(&json!([{ "jsonrpc": "2.0", "id": "a", "method": "tools/list", "params": meta }]));
    assert_eq!(c.recv()["error"]["code"], -32600);
    c.initialize("2025-06-18");
    c.send(&json!([{ "jsonrpc": "2.0", "id": "a", "method": "ping" }]));
    assert_eq!(c.recv()["error"]["code"], -32600);
    c.close().unwrap();

    let mut c = Client::new();
    c.initialize("2025-03-26");
    c.send(&json!([
        { "jsonrpc": "2.0", "id": "a", "method": "ping" },
        { "jsonrpc": "2.0", "method": "notifications/initialized" },
        { "jsonrpc": "2.0", "id": "b", "method": "tools/list" },
        { "bad": true }
    ]));
    let r = c.recv();
    let arr = r.as_array().expect("array reply");
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["id"], "a");
    assert_eq!(arr[1]["id"], "b");
    assert_eq!(arr[2]["error"]["code"], -32600);
    c.close().unwrap();
}

#[test]
fn cancellation_suppresses_the_response_and_stops_work() {
    let mut c = Client::new();
    let started = Instant::now();
    c.send(&json!({
        "jsonrpc": "2.0", "id": "slow", "method": "tools/call",
        "params": with_meta(json!({ "name": "batch", "arguments": {
            "actions": [{ "tool": "wait", "ms": 3000 }, { "tool": "click", "x": 10, "y": 10 }],
            "observe": "none"
        } }), json!({}))
    }));
    std::thread::sleep(Duration::from_millis(100));
    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": "slow", "reason": "test" } }));
    // The next request is answered promptly and the cancelled one never is.
    let r = c.modern("server/discover", Value::Null);
    assert_eq!(r["result"]["resultType"], "complete");
    assert!(c.recv_timeout(Duration::from_millis(300)).is_none());
    assert!(started.elapsed() < Duration::from_secs(2));
    // The click after the wait never ran.
    std::thread::sleep(Duration::from_millis(100));
    assert!(c.mock.events().is_empty(), "{:?}", c.mock.events());
    // Cancelling unknown or finished requests is ignored.
    c.send(
        &json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 12345 } }),
    );
    assert!(c.modern("server/discover", Value::Null).get("result").is_some());
    c.close().unwrap();
}

#[test]
fn long_tool_does_not_block_other_requests() {
    let mut c = Client::new();
    c.send(&json!({
        "jsonrpc": "2.0", "id": "w", "method": "tools/call",
        "params": with_meta(json!({ "name": "wait", "arguments": { "ms": 400 } }), json!({}))
    }));
    let t = Instant::now();
    let r = c.modern("tools/call", json!({ "name": "list_apps", "arguments": {} }));
    assert_eq!(r["result"]["isError"], false);
    assert!(t.elapsed() < Duration::from_millis(300));
    let w = c.wait_response(&json!("w"));
    assert_eq!(w["result"]["isError"], false);
    c.close().unwrap();
}

#[test]
fn progress_and_log_notifications_are_request_scoped() {
    let mut c = Client::new();
    let args = json!({ "actions": [{ "tool": "click", "x": 1, "y": 1 }, { "tool": "press_key", "key": "a" }], "observe": "none" });
    let r = c.request(
        "tools/call",
        with_meta(
            json!({ "name": "batch", "arguments": args }),
            json!({ "progressToken": "p1", "io.modelcontextprotocol/logLevel": "info" }),
        ),
    );
    assert_eq!(r["result"]["isError"], false);
    let progress: Vec<&Value> =
        c.notifications.iter().filter(|n| n["method"] == "notifications/progress").collect();
    assert!(progress.len() >= 3, "{:?}", c.notifications);
    let values: Vec<f64> = progress.iter().map(|n| n["params"]["progress"].as_f64().unwrap()).collect();
    assert!(values.windows(2).all(|w| w[1] > w[0]), "progress must increase: {values:?}");
    assert!(progress.iter().all(|n| n["params"]["progressToken"] == "p1"));
    let logs: Vec<&Value> =
        c.notifications.iter().filter(|n| n["method"] == "notifications/message").collect();
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0]["params"]["level"], "info");

    // Without a token or log level: no notifications at all.
    c.notifications.clear();
    c.call("batch", args);
    assert!(c.notifications.is_empty(), "{:?}", c.notifications);
    c.close().unwrap();
}

#[test]
fn legacy_logging_set_level() {
    let mut c = Client::new();
    c.initialize("2025-06-18");
    assert_eq!(c.request("logging/setLevel", json!({ "level": "debug" }))["result"], json!({}));
    assert_eq!(c.request("logging/setLevel", json!({ "level": "nope" }))["error"]["code"], -32602);
    c.request("tools/call", json!({ "name": "batch", "arguments": { "actions": [{ "tool": "wait", "ms": 1 }], "observe": "none" } }));
    assert!(c.notifications.iter().any(|n| n["method"] == "notifications/message"));
    c.close().unwrap();
}

#[test]
fn subscriptions_listen_stays_open_until_cancelled() {
    let mut c = Client::new();
    let id = json!("listen-1");
    c.send(&json!({
        "jsonrpc": "2.0", "id": id, "method": "subscriptions/listen",
        "params": with_meta(json!({ "notifications": { "toolsListChanged": true } }), json!({}))
    }));
    // The acknowledgement is the first (and, with static lists, only) message on the stream;
    // nothing was requested that this server can honour, so the filter comes back empty.
    let ack = c.recv();
    assert_eq!(ack["method"], "notifications/subscriptions/acknowledged");
    assert_eq!(ack["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"], id);
    assert_eq!(ack["params"]["notifications"], json!({}));
    // No response: the subscription is open. Other requests are served meanwhile.
    assert!(c.recv_timeout(Duration::from_millis(150)).is_none());
    assert_eq!(c.modern("tools/list", Value::Null)["result"]["resultType"], "complete");
    // Cancelling ends it without a response.
    c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": id } }));
    assert!(c.recv_timeout(Duration::from_millis(150)).is_none());
    // A listen request without a filter is malformed.
    let bad = c.modern("subscriptions/listen", Value::Null);
    assert_eq!(bad["error"]["code"], -32602);
    // An open subscription does not keep the process alive after stdin closes.
    c.send(&json!({
        "jsonrpc": "2.0", "id": "listen-2", "method": "subscriptions/listen",
        "params": with_meta(json!({ "notifications": {} }), json!({}))
    }));
    assert_eq!(c.recv()["method"], "notifications/subscriptions/acknowledged");
    let started = Instant::now();
    c.close().unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn ping_is_legacy_only() {
    let mut c = Client::new();
    // Before any handshake (the legacy revisions allow that) and after one.
    assert_eq!(c.request("ping", Value::Null)["result"], json!({}));
    assert_eq!(c.modern("ping", Value::Null)["error"]["code"], -32601);
    c.initialize("2025-11-25");
    assert_eq!(c.request("ping", Value::Null)["result"], json!({}));
    c.close().unwrap();
}

#[test]
fn resources() {
    let mut c = Client::new();
    let list = c.modern("resources/list", Value::Null);
    let uris: Vec<&str> =
        list["result"]["resources"].as_array().unwrap().iter().map(|r| r["uri"].as_str().unwrap()).collect();
    assert_eq!(
        uris,
        [
            "computer://screen",
            "computer://ui-tree",
            "computer://windows",
            "computer://apps",
            "computer://displays"
        ]
    );
    let t = c.modern("resources/templates/list", Value::Null);
    let templates: Vec<&str> = t["result"]["resourceTemplates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uriTemplate"].as_str().unwrap())
        .collect();
    assert_eq!(templates, ["computer://app/{app}/ui-tree", "computer://window/{window_id}/screenshot"]);
    assert_eq!(
        (t["result"]["ttlMs"].as_u64().is_some(), &t["result"]["cacheScope"]),
        (true, &json!("public"))
    );
    let tree = c.modern("resources/read", json!({ "uri": "computer://app/MockApp/ui-tree" }));
    assert!(tree["result"]["contents"][0]["text"].as_str().unwrap().contains("button \"OK\""), "{tree}");
    let shot = c.modern("resources/read", json!({ "uri": "computer://window/1/screenshot" }));
    assert!(shot["result"]["contents"][0]["blob"].as_str().is_some_and(|b| b.len() > 100), "{shot}");
    for missing in
        ["computer://app/Nope/ui-tree", "computer://window/77/screenshot", "computer://window/x/screenshot"]
    {
        assert_eq!(
            c.modern("resources/read", json!({ "uri": missing }))["error"]["code"],
            -32602,
            "{missing}"
        );
    }

    let screen = c.modern("resources/read", json!({ "uri": "computer://screen" }));
    let content = &screen["result"]["contents"][0];
    assert_eq!(content["mimeType"], "image/jpeg");
    let jpeg = cu_mcp::base64::decode(content["blob"].as_str().unwrap()).unwrap();
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    assert_eq!(screen["result"]["ttlMs"], 0);
    assert_eq!(screen["result"]["cacheScope"], "private");

    let tree = c.modern("resources/read", json!({ "uri": "computer://ui-tree" }));
    assert!(tree["result"]["contents"][0]["text"].as_str().unwrap().contains("[4] button \"OK\""));
    let windows = c.modern("resources/read", json!({ "uri": "computer://windows" }));
    let parsed: Value =
        serde_json::from_str(windows["result"]["contents"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(parsed[0]["title"], "Mock Window");
    let displays = c.modern("resources/read", json!({ "uri": "computer://displays" }));
    assert!(displays["result"]["contents"][0]["text"].as_str().unwrap().contains("Mock Display"));

    let missing = c.modern("resources/read", json!({ "uri": "computer://nope" }));
    assert_eq!(missing["error"]["code"], -32602);
    assert_eq!(missing["error"]["data"]["uri"], "computer://nope");
    c.close().unwrap();
}

#[test]
fn resources_follow_tool_filters() {
    let mut c = Client::with_config(Config { deny: vec!["screenshot".into()], ..quiet() });
    let list = c.modern("resources/list", Value::Null);
    let uris: Vec<&str> =
        list["result"]["resources"].as_array().unwrap().iter().map(|r| r["uri"].as_str().unwrap()).collect();
    assert!(!uris.contains(&"computer://screen"));
    assert_eq!(c.modern("resources/read", json!({ "uri": "computer://screen" }))["error"]["code"], -32602);
    c.close().unwrap();
}

#[test]
fn prompts() {
    let mut c = Client::new();
    let list = c.modern("prompts/list", Value::Null);
    let names: Vec<&str> =
        list["result"]["prompts"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["operate_computer", "describe_screen"]);
    let p = c.modern(
        "prompts/get",
        json!({ "name": "operate_computer", "arguments": { "task": "rename the file" } }),
    );
    let msg = &p["result"]["messages"][0];
    assert_eq!(msg["role"], "user");
    assert!(msg["content"]["text"].as_str().unwrap().contains("rename the file"));
    assert!(msg["content"]["text"].as_str().unwrap().contains("batch"));
    assert_eq!(c.modern("prompts/get", json!({ "name": "operate_computer" }))["error"]["code"], -32602);
    assert_eq!(c.modern("prompts/get", json!({ "name": "nope" }))["error"]["code"], -32602);
    c.close().unwrap();
}

#[test]
fn read_only_mode_hides_and_refuses_actions() {
    let mut c = Client::with_config(Config { read_only: true, ..quiet() });
    let list = c.modern("tools/list", Value::Null);
    assert!(list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["annotations"]["readOnlyHint"] == true));
    let r = c.modern("tools/call", json!({ "name": "click", "arguments": { "x": 1, "y": 1 } }));
    assert_eq!(r["error"]["code"], -32602);
    let r = c.modern(
        "tools/call",
        json!({ "name": "batch", "arguments": { "actions": [{ "tool": "click", "x": 1, "y": 1 }] } }),
    );
    assert_eq!(r["error"]["code"], -32602);
    assert!(c.mock.events().is_empty());
    assert!(c.modern("server/discover", Value::Null)["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("read-only"));
    c.close().unwrap();
}

#[test]
fn connection_api_handles_lines_synchronously() {
    let mock = cu_core::mock::MockComputer::new();
    let server = cu_mcp::Server::new(mock.backend(), quiet());
    let conn = server.connection();
    let init = conn.handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}}"#).unwrap();
    assert!(init.contains("2025-06-18"));
    assert!(conn.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
    let r: Value = serde_json::from_str(&conn.handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"click","arguments":{"x":5,"y":5}}}"#).unwrap()).unwrap();
    assert_eq!(r["result"]["isError"], false);
    assert_eq!(mock.events().len(), 3);
}

#[test]
fn eof_ends_the_session() {
    let c = Client::new();
    let started = Instant::now();
    c.close().unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
}
