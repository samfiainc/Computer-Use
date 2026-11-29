//! A test client that plays each major MCP client's opening moves against the server.
//!
//! What is verified, and from where (checked against the sources on 2026-11-29):
//!
//! * **MCP TypeScript SDK v1** (`@modelcontextprotocol/sdk`, branch `v1.x`): `src/types.ts` has
//!   `LATEST_PROTOCOL_VERSION = '2025-11-25'` and accepts 2025-06-18, 2025-03-26, 2024-11-05
//!   and 2024-10-07 from servers; `src/client/index.ts` sends `initialize` with that version,
//!   throws when the server answers with a version outside the list, then sends
//!   `notifications/initialized`; `src/client/streamableHttp.ts` POSTs with
//!   `accept: application/json, text/event-stream`, adds `mcp-protocol-version` after the
//!   handshake and `mcp-session-id` only if the server issued one, treats `202` as "no body",
//!   opens a `GET` stream after `initialized` and accepts `405` for it, and requires a `200`
//!   body to be `application/json` or `text/event-stream`. *Verified from source.*
//! * **Claude Code**: its MCP docs say the v2 runtime "adds MCP protocol revision 2026-07-28"
//!   and "asks HTTP, stdio, and claude.ai connector servers whether they support the newer
//!   revision and uses it with those that do", that it tries HTTP before the deprecated SSE
//!   transport, and that after connecting it sends `tools/list`, `prompts/list` and
//!   `resources/list`. *The behaviour is verified from the docs; the exact bytes of its probe are
//!   not published, so the probe below follows the specification's stdio and HTTP
//!   backward-compatibility rules.*
//! * **Claude Desktop** (local servers from `claude_desktop_config.json`, stdio), **Cursor**
//!   (stdio, SSE, Streamable HTTP) and **VS Code** (stdio, Streamable HTTP with SSE fallback):
//!   transports verified from their docs. *Their `initialize` payloads are not documented; they
//!   are represented by the handshake-era flows below (`clientInfo` values are illustrative).*
//! * **Codex**: its docs list stdio and Streamable HTTP servers, and its source builds on the
//!   `rmcp` crate. *Which protocol version it requests was not verified; every handshake
//!   revision is exercised.*

mod common;

use common::http::{rpc, Http, Resp};
use common::{with_meta, Client, MODERN};
use cu_mcp::HttpConfig;
use serde_json::{json, Value};

/// The `initialize` params the TypeScript SDK v1 client sends (default capabilities of a host
/// that supports roots, sampling and elicitation).
fn ts_sdk_initialize(name: &str) -> Value {
    json!({
        "protocolVersion": "2025-11-25",
        "capabilities": { "roots": { "listChanged": true }, "sampling": {}, "elicitation": {} },
        "clientInfo": { "name": name, "version": "1.0.0" }
    })
}

/// Versions a TypeScript SDK v1 client accepts in an `InitializeResult`.
const TS_SDK_ACCEPTS: [&str; 5] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05", "2024-10-07"];

/// After the handshake every client lists what the server offers, then calls a tool.
fn discover_and_act(c: &mut Client, version: &str) {
    let tools = c.request("tools/list", Value::Null);
    let list = tools["result"]["tools"].as_array().expect("tools");
    assert!(list.iter().any(|t| t["name"] == "click"));
    assert!(tools["result"].get("nextCursor").is_none(), "one page: nothing to follow");
    assert!(c.request("prompts/list", Value::Null)["result"]["prompts"].is_array());
    assert!(c.request("resources/list", Value::Null)["result"]["resources"].is_array());
    // Handshake-era results never carry the 2026 members.
    assert!(tools["result"].get("resultType").is_none() && tools["result"].get("ttlMs").is_none());
    let shot = c.request("tools/call", json!({ "name": "screenshot", "arguments": {} }));
    let result = &shot["result"];
    assert_eq!(result["isError"], false);
    assert_eq!(result["content"][0]["type"], "image");
    assert!(result["content"][0]["mimeType"].as_str().unwrap().starts_with("image/"));
    // structuredContent exists from 2025-06-18 on; older clients get the JSON as text only.
    assert_eq!(result.get("structuredContent").is_some(), version >= "2025-06-18", "{version}");
    let click = c.request(
        "tools/call",
        json!({ "name": "click", "arguments": { "x": 10, "y": 10, "observe": "tree" } }),
    );
    assert_eq!(click["result"]["content"].as_array().unwrap().len(), 2);
    assert_eq!(c.request("ping", Value::Null)["result"], json!({}));
}

#[test]
fn typescript_sdk_v1_over_stdio() {
    // Claude Desktop's local servers, and stdio servers in Cursor / VS Code style hosts.
    for name in ["claude-ai", "cursor-vscode", "Visual Studio Code"] {
        let mut c = Client::new();
        let init = c.request("initialize", ts_sdk_initialize(name));
        let result = &init["result"];
        let version = result["protocolVersion"].as_str().unwrap();
        assert_eq!(version, "2025-11-25", "the requested version is supported, so it is echoed");
        assert!(TS_SDK_ACCEPTS.contains(&version));
        assert!(result["serverInfo"]["name"].is_string() && result["serverInfo"]["version"].is_string());
        assert!(result["capabilities"]["tools"].is_object());
        assert!(
            result["instructions"].as_str().is_some_and(|i| i.len() <= 4096),
            "within Claude Code's cut-off"
        );
        c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        discover_and_act(&mut c, version);
        // The SDK sends this after an abort; the request is gone, nothing comes back.
        c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 999, "reason": "AbortError" } }));
        assert_eq!(c.request("ping", Value::Null)["result"], json!({}));
        c.close().unwrap();
    }
}

#[test]
fn every_handshake_revision_over_stdio() {
    // Older SDKs, and clients whose requested revision could not be verified (Codex / rmcp).
    for version in ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"] {
        let mut c = Client::new();
        let init = c.request(
            "initialize",
            json!({ "protocolVersion": version, "capabilities": {}, "clientInfo": { "name": "codex-mcp-client", "version": "0.0.0" } }),
        );
        assert_eq!(init["result"]["protocolVersion"], version);
        c.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        discover_and_act(&mut c, version);
        c.close().unwrap();
    }
    // A client newer than this server (or one asking for a draft) is offered the newest
    // handshake revision, which the TypeScript SDK accepts.
    let mut c = Client::new();
    let init = c.request("initialize", json!({ "protocolVersion": "2099-01-01", "capabilities": {}, "clientInfo": { "name": "future", "version": "9" } }));
    assert!(TS_SDK_ACCEPTS.contains(&init["result"]["protocolVersion"].as_str().unwrap()));
}

#[test]
fn dual_era_probe_over_stdio() {
    // The specification's stdio rule for clients that speak both eras (Claude Code's v2
    // runtime): probe with server/discover carrying the preferred modern version.
    let mut c = Client::new();
    let probe = c.modern("server/discover", Value::Null);
    let result = &probe["result"];
    assert_eq!(
        result["resultType"], "complete",
        "a DiscoverResult: the server is modern; no initialize follows"
    );
    let versions: Vec<&str> =
        result["supportedVersions"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(versions.contains(&MODERN) && versions.contains(&"2025-11-25"));
    // Stateless from here: every request carries its own metadata, nothing was negotiated.
    let tools = c.modern("tools/list", Value::Null);
    assert_eq!(tools["result"]["cacheScope"], "public");
    assert!(tools["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"].is_string());
    let call = c
        .modern("tools/call", json!({ "name": "click", "arguments": { "x": 5, "y": 5, "observe": "diff" } }));
    assert_eq!(call["result"]["resultType"], "complete");
    // It listens for list changes on a long-lived request and gets an acknowledgement.
    c.send(&json!({ "jsonrpc": "2.0", "id": "sub", "method": "subscriptions/listen", "params": with_meta(json!({ "notifications": { "toolsListChanged": true, "promptsListChanged": true, "resourcesListChanged": true } }), json!({})) }));
    assert_eq!(c.recv()["method"], "notifications/subscriptions/acknowledged");
    c.close().unwrap();

    // A client preferring a revision this server lacks is told which ones exist (a recognised
    // modern error, so it must not fall back to initialize) and retries with one of them.
    let mut c = Client::new();
    let params = json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "2027-01-01", "io.modelcontextprotocol/clientCapabilities": {} } });
    let r = c.request("server/discover", params);
    assert_eq!(r["error"]["code"], -32022);
    let supported = r["error"]["data"]["supported"].as_array().unwrap();
    assert_eq!(supported[0], MODERN);
    assert_eq!(c.modern("server/discover", Value::Null)["result"]["resultType"], "complete");
}

fn post(h: &Http, headers: &[(&str, &str)], body: &Value) -> Resp {
    h.post(headers, body)
}

#[test]
fn typescript_sdk_v1_over_streamable_http() {
    // Claude Code (`--transport http`), Cursor (`url`), VS Code (`"type": "http"`).
    let h = Http::start(HttpConfig::default());
    // 1. initialize: no version header yet; both content types accepted.
    let r = post(&h, &[], &rpc(0, "initialize", ts_sdk_initialize("claude-code")));
    assert_eq!(r.status, 200);
    assert!(
        r.header("content-type").unwrap().starts_with("application/json"),
        "the SDK accepts JSON or SSE only"
    );
    assert!(r.header("mcp-session-id").is_none(), "stateless: the SDK then sends no session header");
    let version = r.json()["result"]["protocolVersion"].as_str().unwrap().to_string();
    assert!(TS_SDK_ACCEPTS.contains(&version.as_str()));
    // 2. notifications/initialized with the negotiated version: 202, empty body.
    let v = [("mcp-protocol-version", version.as_str())];
    let r = post(&h, &v, &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    assert_eq!((r.status, r.body.len()), (202, 0));
    // 3. The standalone GET stream is optional: 405 tells the SDK there is none.
    let r = h.raw("GET", "/mcp", &[("Accept", "text/event-stream"), ("mcp-protocol-version", &version)], "");
    assert_eq!(r.status, 405);
    assert!(r.header("allow").unwrap().contains("POST"));
    // 4. Discovery and a tool call, each its own POST.
    let tools = post(&h, &v, &rpc(1, "tools/list", json!({}))).json();
    assert!(tools["result"]["tools"].as_array().unwrap().len() > 5);
    assert!(post(&h, &v, &rpc(2, "prompts/list", json!({}))).json()["result"]["prompts"].is_array());
    assert!(post(&h, &v, &rpc(3, "resources/list", json!({}))).json()["result"]["resources"].is_array());
    let r = post(
        &h,
        &v,
        &rpc(
            4,
            "tools/call",
            json!({ "name": "click", "arguments": { "x": 4, "y": 4 }, "_meta": { "progressToken": 4 } }),
        ),
    );
    // A progress token makes the server stream; the SDK reads the response off the SSE body.
    assert!(r.header("content-type").unwrap().starts_with("text/event-stream"));
    let events = r.events();
    assert_eq!(events.last().unwrap()["id"], 4);
    assert_eq!(events.last().unwrap()["result"]["isError"], false);
    // 5. Cancellation arrives as a notification POST; unknown ids are ignored.
    let r = post(
        &h,
        &v,
        &json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 77 } }),
    );
    assert_eq!(r.status, 202);
    // 6. On close the SDK may DELETE its session; without one there is nothing to delete.
    assert_eq!(h.raw("DELETE", "/mcp", &v, "").status, 405);
}

#[test]
fn dual_era_probe_over_streamable_http() {
    // The specification's HTTP rule: try a modern request first and read the body of a 400.
    let h = Http::start(HttpConfig::default());
    let r = h.modern(1, "server/discover", json!({}), None);
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["result"]["supportedVersions"][0], MODERN);
    let r = h.modern(2, "tools/call", json!({ "name": "screenshot", "arguments": {} }), Some("screenshot"));
    assert_eq!(r.json()["result"]["structuredContent"]["screenshot_id"], 1);
    // A subscription is one long-lived POST whose SSE response starts with the acknowledgement.
    let mut conn = h.connect();
    let body = json!({ "jsonrpc": "2.0", "id": "sub", "method": "subscriptions/listen", "params": with_meta(json!({ "notifications": { "toolsListChanged": true } }), json!({})) }).to_string();
    Http::send(
        &mut conn,
        "POST",
        "/mcp",
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
            ("MCP-Protocol-Version", MODERN),
            ("Mcp-Method", "subscriptions/listen"),
        ],
        &body,
    );
    let mut head = String::new();
    let mut ack = String::new();
    {
        use std::io::BufRead;
        loop {
            let mut line = String::new();
            conn.read_line(&mut line).unwrap();
            if line.trim_end().is_empty() {
                break;
            }
            head.push_str(&line);
        }
        while !ack.contains("\n\n") {
            let mut line = String::new();
            assert!(conn.read_line(&mut line).unwrap() > 0, "stream closed before the acknowledgement");
            ack.push_str(&line);
        }
    }
    assert!(
        head.starts_with("HTTP/1.1 200") && head.to_lowercase().contains("content-type: text/event-stream"),
        "{head}"
    );
    assert!(head.to_lowercase().contains("x-accel-buffering: no"));
    let data: Value =
        serde_json::from_str(ack.lines().find_map(|l| l.strip_prefix("data: ")).unwrap()).unwrap();
    assert_eq!(data["method"], "notifications/subscriptions/acknowledged");
    assert_eq!(data["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"], "sub");
    // The stream is still open (no response yet); other requests are served meanwhile.
    conn.get_ref().set_read_timeout(Some(std::time::Duration::from_millis(150))).unwrap();
    let mut byte = [0u8; 1];
    assert!(std::io::Read::read(&mut conn, &mut byte).is_err(), "nothing more until something changes");
    assert_eq!(h.modern(3, "tools/list", json!({}), None).status, 200);
    // Closing the connection is how an HTTP client cancels the subscription.
    drop(conn);
    // A legacy-only client on the same endpoint still works (the server is dual-era).
    let r = post(&h, &[], &rpc(9, "initialize", ts_sdk_initialize("legacy")));
    assert_eq!(r.json()["result"]["protocolVersion"], "2025-11-25");
}
