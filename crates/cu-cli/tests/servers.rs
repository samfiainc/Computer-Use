//! `mcp` and `daemon` through the built binary, served by the mock computer.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};

#[test]
fn mcp_stdio_smoke() {
    let mut child = command()
        .args(["--mock", "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut ask = |msg: Value| -> Value {
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    };
    let init = ask(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "cu-cli-test", "version": "1"}}}));
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let tools = ask(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    let names: Vec<&str> =
        tools["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"click") && names.contains(&"screenshot"), "{names:?}");
    let call = ask(
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "list_apps", "arguments": {}}}),
    );
    assert!(call["result"].to_string().contains("MockApp"), "{call}");
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());
    let mut rest = String::new();
    std::io::Read::read_to_string(&mut stdout, &mut rest).unwrap();
    assert_eq!(rest, "", "nothing but protocol on stdout");
}

#[test]
fn mcp_tool_listing_honours_env() {
    let o = command().args(["--mock", "--json", "mcp", "--tools"]).output().unwrap();
    let all = json_of(&o)["result"]["tools"].as_array().unwrap().len();
    let o =
        command().args(["--mock", "--json", "mcp", "--tools"]).env("CU_MCP_READ_ONLY", "1").output().unwrap();
    let tools = json_of(&o)["result"]["tools"].clone();
    let names: Vec<&str> = tools.as_array().unwrap().iter().map(|t| t.as_str().unwrap()).collect();
    assert!(names.len() < all, "{names:?}");
    assert!(names.contains(&"screenshot") && !names.contains(&"click"), "{names:?}");
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn daemon_start_status_use_stop() {
    let dir = temp_dir("daemon");
    let sock = dir.join("d.sock");
    let s = sock.to_str().unwrap();

    let o = raw(&["--json", "--socket", s, "daemon", "status"]);
    assert_eq!((code(&o), json_of(&o)["error"]["code"].clone()), (3, json!("not_found")));

    let v = json_of(&raw(&["--json", "--mock", "--socket", s, "daemon", "start"]));
    assert_eq!(v["ok"], true, "{v}");
    let pid = v["result"]["pid"].as_u64().unwrap();
    assert_eq!(v["result"]["already_running"], false);
    // Starting again is a no-op.
    let v = json_of(&raw(&["--json", "--mock", "--socket", s, "daemon", "start"]));
    assert_eq!(
        (v["result"]["already_running"].clone(), v["result"]["pid"].clone()),
        (json!(true), json!(pid))
    );

    let v = json_of(&raw(&["--json", "--socket", s, "daemon", "status"]));
    assert_eq!(v["result"]["running"], true);
    assert_eq!(v["result"]["pid"], pid);

    // Commands go through the (mock) daemon when forced...
    let o = raw(&["--json", "--daemon", "--socket", s, "click", "300", "410"]);
    assert_eq!(json_of(&o)["ok"], true, "{}", stdout(&o));
    let v = json_of(&raw(&["--json", "--daemon", "--socket", s, "tree", "--format", "raw"]));
    assert_eq!(v["result"]["app_name"], "MockApp");
    // ...and automatically when the socket is live (the mock daemon answers, not this Mac).
    let v = json_of(&raw(&["--json", "--socket", s, "displays"]));
    assert_eq!(v["result"]["displays"][0]["name"], "Mock Display");
    let v = json_of(&raw(&["--json", "--socket", s, "doctor", "--iterations", "2"]));
    assert_eq!(v["result"]["backend"], "daemon");
    let shot = json_of(&raw(&["--json", "--daemon", "--socket", s, "screenshot", "--max-dim", "40"]));
    assert_eq!(shot["result"]["width"], 40);

    let v = json_of(&raw(&["--json", "--socket", s, "daemon", "status"]));
    assert!(v["result"]["stats"]["requests"].as_u64().unwrap() > 0);

    let v = json_of(&raw(&["--json", "--socket", s, "daemon", "stop"]));
    assert_eq!((v["result"]["stopped"].clone(), v["result"]["pid"].clone()), (json!(true), json!(pid)));
    assert_eq!(code(&raw(&["--socket", s, "daemon", "status"])), 3);
    assert_eq!(code(&raw(&["--socket", s, "daemon", "stop"])), 3);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn daemon_run_in_foreground() {
    let dir = temp_dir("fg");
    let sock = dir.join("d.sock");
    let s = sock.to_str().unwrap().to_string();
    let mut child = command()
        .args(["--mock", "--socket", &s, "daemon", "run", "--idle-timeout", "60"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_until("daemon socket", || code(&raw(&["--socket", &s, "daemon", "status"])) == 0);
    let o = raw(&["--socket", &s, "daemon", "status"]);
    assert!(stdout(&o).starts_with("running: pid"), "{}", stdout(&o));
    assert_eq!(code(&raw(&["--socket", &s, "daemon", "stop"])), 0);
    let status = child.wait().unwrap();
    assert!(status.success(), "{status}");
    let mut err = String::new();
    std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut err).unwrap();
    assert!(err.contains("listening on") && err.contains("(mock)"), "{err}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn launchd_plist_to_a_directory() {
    let dir = temp_dir("launchd");
    let d = dir.to_str().unwrap();
    let v = json_of(&raw(&["--json", "daemon", "install-launchd", "--dir", d, "--label", "dev.cu.test"]));
    assert_eq!(v["result"]["loaded"], false);
    let plist = std::fs::read_to_string(dir.join("dev.cu.test.plist")).unwrap();
    assert!(plist.contains("<string>daemon</string>") && plist.contains("<string>run</string>"), "{plist}");
    let v = json_of(&raw(&["--json", "daemon", "uninstall", "--dir", d, "--label", "dev.cu.test"]));
    assert_eq!(v["result"]["removed"], true);
    let v = json_of(&raw(&["--json", "daemon", "uninstall", "--dir", d, "--label", "dev.cu.test"]));
    assert_eq!(v["result"]["removed"], false);
    assert_eq!(code(&raw(&["daemon", "bounce"])), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn record_replay_report() {
    let dir = temp_dir("traj");
    let traj = dir.join("traj");
    let t = traj.to_str().unwrap();
    let script = write(&dir, "s.cu", "click 340 415\ntype hello\nkey return\n");
    let v = mock_json(&["record", "--keep-text", t, "run", script.to_str().unwrap()]);
    assert_eq!(v["result"]["command"], "run");
    assert_eq!(v["result"]["result"]["ran"], 3);
    assert!(v["result"]["recording"]["calls"].as_u64().unwrap() >= 3, "{v}");
    assert!(traj.join("events.jsonl").exists());

    let v = mock_json(&["replay", t, "--speed", "0"]);
    assert_eq!(v["result"]["completed"], true);
    assert!(events(&v).contains("TypeText(\"hello\")"), "{}", events(&v));

    let v = json_of(&raw(&["--json", "report", t]));
    assert!(v["result"]["summary"]["actions"].as_u64().unwrap() >= 3);
    let o = raw(&["report", t, "--markdown"]);
    assert!(stdout(&o).starts_with('#'), "{}", stdout(&o));
    let html = dir.join("r.html");
    assert_eq!(code(&raw(&["report", t, "--html", "-o", html.to_str().unwrap()])), 0);
    assert!(std::fs::read_to_string(&html).unwrap().contains("<html"));

    // By default typed text is stored as a hash: replay skips retyping it.
    let private = dir.join("private");
    mock_json(&["record", private.to_str().unwrap(), "run", script.to_str().unwrap()]);
    let v = mock_json(&["replay", private.to_str().unwrap(), "--speed", "0"]);
    assert_eq!(v["result"]["steps"][1]["status"], "skipped", "{v}");
    assert!(!events(&v).contains("TypeText"));

    // Packed single-file recordings work too.
    let packed = dir.join("one.cutraj");
    let v = mock_json(&["record", "--packed", packed.to_str().unwrap(), "click", "1", "2"]);
    assert_eq!(v["result"]["command"], "click");
    assert!(packed.is_file());
    assert_eq!(code(&raw(&["report", dir.join("missing").to_str().unwrap()])), 11);
    assert_eq!(code(&mock(&["record", t, "mcp"])), 2);
    let _ = std::fs::remove_dir_all(dir);
}
