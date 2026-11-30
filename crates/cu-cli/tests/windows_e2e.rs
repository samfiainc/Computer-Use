//! End to end on a real Windows desktop, the way a user runs the product: the `cu mcp` server
//! binary over stdio, driven only through MCP tool calls, against Notepad.
//!
//! Both tests are `#[ignore]`d and additionally need `CU_LIVE_TESTS=1` and `CU_E2E=1` on
//! Windows: they launch Notepad, type into it and close it. They run in the advisory
//! `windows-e2e` CI job on a throwaway runner VM, never on a developer's machine.
//!
//! * `notepad_end_to_end_through_mcp` — handshake, launch, UI tree, typing unicode, reading the
//!   value back, a ctrl+a chord, screenshot + OCR, `batch` with `target` and `wait_for`, and
//!   closing the app through its save prompt. Every tool call is asserted and timed.
//! * `speed_through_mcp` — latency of screenshot (cached and fresh), get_ui_tree, click, type
//!   and full-screen OCR, as p50/p95 over repeated calls.
//!
//! With `CU_E2E_OUT=<dir>` each test writes a JSON report there; with `GITHUB_STEP_SUMMARY`
//! set it appends a markdown table to the job summary.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Typed into Notepad: accented Latin, a dash, a check mark, CJK, the euro sign, two lines.
const MULTILINE: &str = "Héllo wörld — ünïcode ✓\nzweite Zeile: 日本語 €";
/// Replaces everything after ctrl+a; plain words so OCR reads it reliably.
const PROBE: &str = "Hello Windows probe 4217";

fn enabled() -> bool {
    let on = |k: &str| std::env::var(k).is_ok_and(|v| v == "1");
    if cfg!(windows) && on("CU_LIVE_TESTS") && on("CU_E2E") {
        return true;
    }
    eprintln!("skipped: needs Windows with CU_LIVE_TESTS=1 and CU_E2E=1 (CI runner only)");
    false
}

/// A `cu mcp` child process with a JSON-RPC client over its stdio.
struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
    /// (step label, tool, milliseconds) for every tool call made.
    calls: Vec<(String, String, f64)>,
}

impl Mcp {
    /// Start the server and complete the MCP handshake. Returns the client and the time from
    /// spawning the process to the `initialize` response.
    fn start() -> (Mcp, f64) {
        let t = Instant::now();
        let mut child = common::command()
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn cu mcp");
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut mcp = Mcp { child, stdin, lines, next_id: 1, calls: Vec::new() };
        let init = mcp.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {},
                   "clientInfo": {"name": "cu-windows-e2e", "version": "1"}}),
        );
        let startup = ms(t.elapsed());
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18", "{init}");
        assert!(init["result"]["capabilities"]["tools"].is_object(), "{init}");
        mcp.notify("notifications/initialized");
        (mcp, startup)
    }

    fn send(&mut self, msg: &Value) {
        let stdin = self.stdin.as_mut().expect("server stdin open");
        writeln!(stdin, "{msg}").expect("write to cu mcp");
        stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str) {
        self.send(&json!({"jsonrpc": "2.0", "method": method}));
    }

    /// Send a request and wait (at most 90 s) for the response with its id, skipping
    /// notifications the server sends meanwhile.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + Duration::from_secs(90);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("no response to {method} (id {id}) from cu mcp: {e}"));
            let msg: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"));
            if msg["id"] == json!(id) {
                return msg;
            }
        }
    }

    /// Call a tool; `Err` carries the error text when the call failed. Timed and recorded.
    fn call(&mut self, label: &str, tool: &str, args: Value) -> Result<Value, String> {
        let t = Instant::now();
        let msg = self.request("tools/call", json!({"name": tool, "arguments": args}));
        let took = ms(t.elapsed());
        self.calls.push((label.to_string(), tool.to_string(), took));
        if let Some(err) = msg.get("error") {
            return Err(format!("protocol error: {err}"));
        }
        let result = msg["result"].clone();
        if result["isError"] == json!(true) {
            return Err(text_of(&result));
        }
        Ok(result)
    }

    /// Call a tool that must succeed; prints the step and its latency.
    fn ok(&mut self, label: &str, tool: &str, args: Value) -> Value {
        match self.call(label, tool, args.clone()) {
            Ok(r) => {
                let took = self.calls.last().unwrap().2;
                eprintln!("ok   {took:>8.1} ms  {label}: {tool}");
                r
            }
            Err(e) => {
                let tree = self.call("diagnostics", "get_ui_tree", json!({})).map(|r| text_of(&r));
                panic!("step {label:?} ({tool} {args}) failed: {e}\n\nfrontmost UI tree:\n{tree:?}");
            }
        }
    }

    /// The same call `n` times, returning each latency in milliseconds.
    fn repeat(&mut self, label: &str, tool: &str, args: &Value, n: usize) -> Vec<f64> {
        self.repeat_with(label, tool, n, |_| args.clone())
    }

    /// `n` calls with the arguments `args(i)`, returning each latency in milliseconds.
    fn repeat_with(&mut self, label: &str, tool: &str, n: usize, args: impl Fn(usize) -> Value) -> Vec<f64> {
        (0..n)
            .map(|i| {
                self.call(label, tool, args(i)).unwrap_or_else(|e| panic!("{label}: {e}"));
                self.calls.last().unwrap().2
            })
            .collect()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// All text blocks of a tool result, joined.
fn text_of(result: &Value) -> String {
    result["content"]
        .as_array()
        .map(|blocks| blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}

/// One element line of a tree or find_elements listing: `[n] role "label" value="…" @…`.
#[derive(Debug, Clone)]
struct Line {
    index: u64,
    role: String,
    label: Option<String>,
    value: Option<String>,
    /// `@x,y wxh`, in pixels of the latest screenshot.
    frame: Option<[f64; 4]>,
}

/// The quoted string starting at `s` (just after the opening quote), unescaping `\"`.
fn quoted(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            '"' => break,
            c => out.push(c),
        }
    }
    out
}

fn parse_lines(text: &str) -> Vec<Line> {
    text.lines()
        .filter_map(|l| {
            let l = l.trim_start();
            let rest = l.strip_prefix('[')?;
            let close = rest.find(']')?;
            let index = rest[..close].parse().ok()?;
            let rest = rest[close + 1..].trim_start();
            let role_end = rest.find([' ', ':']).unwrap_or(rest.len());
            let role = rest[..role_end].to_string();
            let after_role = &rest[role_end..];
            let label = after_role.trim_start_matches(|c: char| c != ' ').strip_prefix(" \"").map(quoted);
            let value = after_role.find("value=\"").map(|i| quoted(&after_role[i + 7..]));
            let frame = after_role.rfind(" @").and_then(|i| {
                let geo = after_role[i + 2..].split(' ').take(2).collect::<Vec<_>>().join("x");
                let n: Vec<f64> = geo.split([',', 'x']).filter_map(|v| v.parse().ok()).collect();
                (n.len() == 4).then(|| [n[0], n[1], n[2], n[3]])
            });
            Some(Line { index, role, label, value, frame })
        })
        .collect()
}

/// Whitespace runs collapsed to one space (the listing prints `\r\n` as spaces).
fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The roles a text-editing area can have, best first.
const EDIT_ROLES: [&str; 2] = ["textarea", "textfield"];

/// Find Notepad's editing area in its UI tree: (index, role).
fn edit_area(mcp: &mut Mcp, label: &str, pid: i64) -> (u64, String) {
    let tree = mcp.ok(label, "get_ui_tree", json!({"pid": pid}));
    let text = text_of(&tree);
    let lines = parse_lines(&text);
    EDIT_ROLES
        .iter()
        .find_map(|r| lines.iter().find(|l| l.role == *r))
        .map(|l| (l.index, l.role.clone()))
        .unwrap_or_else(|| panic!("no text area in Notepad's tree:\n{text}"))
}

/// Launch Notepad through MCP and wait for its window; returns its pid.
fn launch_notepad(mcp: &mut Mcp) -> i64 {
    let r = mcp.ok("launch Notepad", "launch_app", json!({"app": "notepad"}));
    let launched = r["structuredContent"]["pid"].as_i64().expect("launch_app returns a pid");
    // A packaged Notepad can hand its window to another process: take the pid that owns a
    // Notepad window.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let r = mcp.ok("list windows", "list_windows", json!({}));
        let windows = r["structuredContent"]["windows"].as_array().cloned().unwrap_or_default();
        let found = windows.iter().find(|w| w["pid"].as_i64() == Some(launched)).or_else(|| {
            windows.iter().find(|w| w["app"].as_str().is_some_and(|a| a.to_lowercase().contains("notepad")))
        });
        if let Some(w) = found {
            return w["pid"].as_i64().unwrap();
        }
        assert!(Instant::now() < deadline, "no Notepad window after 20 s: {windows:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Close Notepad by its title-bar Close button and answer the save prompt with "Don't Save",
/// both found in the UI tree; then wait until its windows are gone.
fn close_notepad(mcp: &mut Mcp, pid: i64) {
    let r = mcp.ok(
        "close window, wait for the save prompt",
        "batch",
        json!({"observe": "none", "actions": [
            {"tool": "press_element", "target": {"text": "Close", "role": "button"},
             "wait_for": {"element": "Cancel", "role": "button", "timeout_ms": 10000}}
        ]}),
    );
    eprintln!("{}", text_of(&r));
    let r = mcp.ok("find the save prompt's buttons", "find_elements", json!({"role": "button", "pid": pid}));
    let text = text_of(&r);
    let dont = parse_lines(&text)
        .into_iter()
        .find(|l| l.label.as_deref().is_some_and(|s| s.to_lowercase().starts_with("don")))
        .unwrap_or_else(|| panic!("no \"Don't Save\" button in the save prompt:\n{text}"));
    mcp.ok("press Don't Save", "press_element", json!({"element": dont.index}));
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let r = mcp.ok("windows of Notepad", "list_windows", json!({"pid": pid}));
        if r["structuredContent"]["windows"].as_array().is_some_and(|w| w.is_empty()) {
            return;
        }
        assert!(Instant::now() < deadline, "Notepad still has windows 15 s after Don't Save: {r}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Append markdown to the GitHub job summary, when there is one.
fn summary(md: &str) {
    let Ok(path) = std::env::var("GITHUB_STEP_SUMMARY") else { return };
    let mut f = std::fs::OpenOptions::new().append(true).create(true).open(path).unwrap();
    f.write_all(md.as_bytes()).unwrap();
}

/// Write a JSON report into `CU_E2E_OUT`, when set.
fn report(name: &str, v: &Value) {
    let Ok(dir) = std::env::var("CU_E2E_OUT") else { return };
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(std::path::Path::new(&dir).join(name), serde_json::to_string_pretty(v).unwrap()).unwrap();
}

#[test]
#[ignore = "launches Notepad and types into it through `cu mcp`; CI runner only (CU_LIVE_TESTS=1 CU_E2E=1)"]
fn notepad_end_to_end_through_mcp() {
    if !enabled() {
        return;
    }
    let (mut mcp, startup) = Mcp::start();
    eprintln!("ok   {startup:>8.1} ms  start + initialize");

    let tools = mcp.request("tools/list", json!({}));
    let names: Vec<&str> =
        tools["result"]["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    for want in
        ["launch_app", "get_ui_tree", "find_elements", "type_text", "press_key", "screenshot", "find_text"]
    {
        assert!(names.contains(&want), "tools/list lacks {want}: {names:?}");
    }
    for want in ["batch", "wait_for", "press_element", "focus_element", "list_windows"] {
        assert!(names.contains(&want), "tools/list lacks {want}: {names:?}");
    }

    let pid = launch_notepad(&mut mcp);
    let (edit, role) = edit_area(&mut mcp, "read Notepad's UI tree", pid);
    eprintln!("Notepad pid {pid}: edit area [{edit}] {role}");

    mcp.ok("focus the edit area", "focus_element", json!({"element": edit}));
    let r = mcp.ok("type multi-line unicode", "type_text", json!({"text": MULTILINE}));
    assert!(text_of(&r).starts_with("typed"), "{r}");
    mcp.ok(
        "wait for the second line",
        "wait_for",
        json!({"role": role, "value": "zweite zeile: 日本語", "timeout_ms": 5000}),
    );
    let r = mcp.ok("read the value back", "find_elements", json!({"role": role, "pid": pid}));
    let text = text_of(&r);
    let line = parse_lines(&text).into_iter().find(|l| l.role == role).unwrap_or_else(|| panic!("{text}"));
    assert_eq!(squash(line.value.as_deref().unwrap_or_default()), squash(MULTILINE), "{text}");

    // batch: click the area by target, select everything with the chord, type over it, and
    // wait for the new value before the batch returns.
    let r = mcp.ok(
        "batch: click target, ctrl+a, type over, wait_for value",
        "batch",
        json!({"observe": "none", "actions": [
            {"tool": "click", "target": {"role": role}},
            {"tool": "press_key", "key": "ctrl+a"},
            {"tool": "type_text", "text": PROBE,
             "wait_for": {"role": role, "value": PROBE.to_lowercase(), "timeout_ms": 5000}}
        ]}),
    );
    eprintln!("{}", text_of(&r));
    let r = mcp.ok("read the replaced value", "find_elements", json!({"role": role, "pid": pid}));
    let text = text_of(&r);
    let line = parse_lines(&text).into_iter().find(|l| l.role == role).unwrap_or_else(|| panic!("{text}"));
    assert_eq!(line.value.as_deref().map(str::trim), Some(PROBE), "ctrl+a selected everything: {text}");

    let r = mcp.ok("screenshot", "screenshot", json!({}));
    let image =
        r["content"].as_array().unwrap().iter().find(|b| b["type"] == "image").expect("an image block");
    assert!(image["data"].as_str().is_some_and(|d| d.len() > 1000), "image data");
    assert!(image["mimeType"].as_str().is_some_and(|m| m.starts_with("image/")), "{}", image["mimeType"]);

    let r = mcp.ok("find_text (OCR) for the probe", "find_text", json!({"text": "probe"}));
    let matches = r["structuredContent"]["matches"].as_array().cloned().unwrap_or_default();
    assert!(!matches.is_empty(), "OCR finds the typed text: {r}");
    assert!(matches[0]["center"].as_array().is_some_and(|c| c.len() == 2), "{r}");

    mcp.ok(
        "wait_for the probe as screen text",
        "wait_for",
        json!({"text": "windows probe", "timeout_ms": 5000}),
    );

    close_notepad(&mut mcp, pid);

    let steps: Vec<Value> = mcp
        .calls
        .iter()
        .map(|(l, t, m)| json!({"step": l, "tool": t, "ms": (m * 10.0).round() / 10.0}))
        .collect();
    let mut md = String::from(
        "### Notepad end to end through `cu mcp`\n\n| step | tool | ms |\n| --- | --- | ---: |\n",
    );
    md.push_str(&format!("| start server + initialize | — | {startup:.1} |\n"));
    for (l, t, m) in &mcp.calls {
        md.push_str(&format!("| {l} | `{t}` | {m:.1} |\n"));
    }
    md.push('\n');
    summary(&md);
    report("e2e.json", &json!({"startup_ms": startup, "steps": steps}));
}

/// p50 / p95 / min / max of a sample, in milliseconds.
fn stats(v: &[f64]) -> Value {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let at = |q: f64| s[((s.len() as f64 - 1.0) * q).round() as usize];
    let r = |x: f64| (x * 100.0).round() / 100.0;
    json!({"n": s.len(), "p50": r(at(0.5)), "p95": r(at(0.95)), "min": r(s[0]), "max": r(s[s.len() - 1])})
}

/// Width and height of a base64 PNG, from its IHDR chunk.
fn png_size(b64: &str) -> (u32, u32) {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::new();
    for chunk in b64.as_bytes()[..32].chunks(4) {
        let n = chunk
            .iter()
            .fold(0u32, |acc, c| (acc << 6) | ALPHABET.iter().position(|a| a == c).unwrap() as u32);
        bytes.extend_from_slice(&n.to_be_bytes()[1..]);
    }
    let be = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
    assert_eq!(&bytes[12..16], b"IHDR", "a PNG");
    (be(16), be(20))
}

#[test]
#[ignore = "launches Notepad, clicks and types into it through `cu mcp`; CI runner only (CU_LIVE_TESTS=1 CU_E2E=1)"]
fn speed_through_mcp() {
    if !enabled() {
        return;
    }
    let (mut mcp, startup) = Mcp::start();
    let pid = launch_notepad(&mut mcp);
    let (edit, role) = edit_area(&mut mcp, "tree", pid);
    mcp.ok("focus", "focus_element", json!({"element": edit}));
    mcp.ok("type", "type_text", json!({"text": "Speed run on the Windows runner\nsecond line"}));

    // The screen's real size: a PNG at full resolution.
    let r = mcp.ok("full-size screenshot", "screenshot", json!({"format": "png", "max_dimension": 4096}));
    let data = r["content"].as_array().unwrap().iter().find_map(|b| b["data"].as_str()).unwrap();
    let (w, h) = png_size(data);
    eprintln!("screen {w}x{h}");

    let shot = json!({});
    // Warm up, then the screen is unchanged between calls.
    mcp.repeat("warm-up", "screenshot", &shot, 3);
    let cached = mcp.repeat("screenshot (unchanged screen)", "screenshot", &shot, 50);
    // Something changed before every capture: one typed character (not timed).
    let mut fresh = Vec::with_capacity(50);
    for _ in 0..50 {
        mcp.call("change", "type_text", json!({"text": "x"})).unwrap();
        fresh.extend(mcp.repeat("screenshot (after a change)", "screenshot", &shot, 1));
    }
    let tree = mcp.repeat("get_ui_tree", "get_ui_tree", &json!({"pid": pid}), 30);
    // Clicks alternate between two points of the text area, far enough apart that Windows
    // would not join them into a double-click (cu-input waits out the double-click time
    // before a click that would).
    let r = mcp.ok("frame of the text area", "find_elements", json!({"role": role, "pid": pid}));
    let text = text_of(&r);
    let [x, y, w, _] = parse_lines(&text)
        .into_iter()
        .find_map(|l| (l.role == role).then_some(l.frame).flatten())
        .unwrap_or_else(|| panic!("no frame for the text area: {text}"));
    let at = |i: usize| {
        let fx = [0.3, 0.7][i % 2];
        json!({"x": (x + w * fx).round(), "y": (y + 20.0).round()})
    };
    let click = mcp.repeat_with("click", "click", 30, at);
    let typed = mcp.repeat("type 1 char", "type_text", &json!({"text": "y"}), 30);
    let key = mcp.repeat("press_key", "press_key", &json!({"key": "end"}), 30);
    // The same actions without waiting for the screen to settle: what the input itself costs
    // through MCP (one batch step each).
    let raw = |step: Value| json!({"settle": false, "observe": "none", "actions": [step]});
    let click_raw = mcp.repeat_with("click, no settle", "batch", 30, |i| {
        let mut step = at(i);
        step["tool"] = json!("click");
        raw(step)
    });
    let typed_raw =
        mcp.repeat("type, no settle", "batch", &raw(json!({"tool": "type_text", "text": "z"})), 30);
    // The first OCR call creates the engine; the rest reuse it.
    let ocr_first = mcp.repeat("find_text (first)", "find_text", &json!({}), 1);
    let ocr = mcp.repeat("find_text (full-screen OCR)", "find_text", &json!({}), 20);

    close_notepad(&mut mcp, pid);

    let rows = [
        ("server start + initialize", None, vec![startup]),
        ("screenshot, unchanged screen", Some("screenshot"), cached),
        ("screenshot, after a change", Some("screenshot"), fresh),
        ("get_ui_tree (Notepad)", Some("get_ui_tree"), tree),
        ("click at x/y (round trip incl. settle)", Some("click"), click),
        ("type_text 1 char (round trip incl. settle)", Some("type_text"), typed),
        ("press_key (round trip incl. settle)", Some("press_key"), key),
        ("click, settle off (batch step)", Some("batch"), click_raw),
        ("type_text 1 char, settle off (batch step)", Some("batch"), typed_raw),
        ("find_text, whole screen OCR, first call", Some("find_text"), ocr_first),
        ("find_text, whole screen OCR", Some("find_text"), ocr),
    ];
    let mut md = format!(
        "### Speed through `cu mcp` on {}x{} (windows-latest)\n\n\
         Wall time per MCP tool call, measured by the client over stdio.\n\n\
         | call | n | p50 ms | p95 ms | min ms | max ms |\n| --- | ---: | ---: | ---: | ---: | ---: |\n",
        w, h
    );
    let mut json_rows = Vec::new();
    for (name, tool, v) in &rows {
        let s = stats(v);
        md.push_str(&format!(
            "| {name} | {} | {} | {} | {} | {} |\n",
            s["n"], s["p50"], s["p95"], s["min"], s["max"]
        ));
        eprintln!("{name:<44} {s}");
        json_rows.push(json!({"name": name, "tool": tool, "stats": s, "samples_ms": v}));
    }
    md.push('\n');
    summary(&md);
    report("speed.json", &json!({"screen": [w, h], "results": json_rows}));
}

#[test]
fn listing_lines_parse() {
    let text = "window \"Untitled - Notepad\"\n  [3] textarea \"Text Editor\" value=\"a \\\"b\\\"  c\" @1,2 3x4 focused\n\
                [12] button \"Don't Save\" @5,6 7x8\n  [4] button:close \"Close\"\n";
    let l = parse_lines(text);
    assert_eq!(l.len(), 3);
    assert_eq!((l[0].index, l[0].role.as_str()), (3, "textarea"));
    assert_eq!(l[0].label.as_deref(), Some("Text Editor"));
    assert_eq!(l[0].value.as_deref(), Some("a \"b\"  c"));
    assert_eq!((l[1].index, l[1].label.as_deref(), l[1].value.as_deref()), (12, Some("Don't Save"), None));
    assert_eq!((l[2].role.as_str(), l[2].label.as_deref()), ("button", Some("Close")));
    assert_eq!(l[0].frame, Some([1.0, 2.0, 3.0, 4.0]));
    assert_eq!(l[2].frame, None);
    assert_eq!(squash("a\r\n b"), "a b");
    // A 2x3 PNG header.
    assert_eq!(
        png_size(
            "iVBORw0KGgoAAAANSUhEUgAAAAIAAAADCAYAAAC56t6BAAAAC0lEQVR4nGNgwAkAABsAAco8Sg0AAAAASUVORK5CYII="
        ),
        (2, 3)
    );
    let s = stats(&[3.0, 1.0, 2.0]);
    assert_eq!((s["p50"].as_f64(), s["min"].as_f64(), s["max"].as_f64()), (Some(2.0), Some(1.0), Some(3.0)));
}
