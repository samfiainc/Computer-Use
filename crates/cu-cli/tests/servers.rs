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
    #[cfg(not(windows))]
    {
        let plist = std::fs::read_to_string(dir.join("dev.cu.test.plist")).unwrap();
        assert!(
            plist.contains("<string>daemon</string>") && plist.contains("<string>run</string>"),
            "{plist}"
        );
    }
    // Windows: a login item, written as a script instead of the registry entry.
    #[cfg(windows)]
    {
        let script = std::fs::read_to_string(dir.join("dev.cu.test.cmd")).unwrap();
        assert!(script.contains(" daemon start --socket "), "{script}");
    }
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

    let v = mock_json(&["replay", t, "--yes", "--speed", "0"]);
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
    let v = mock_json(&["replay", private.to_str().unwrap(), "-y", "--speed", "0"]);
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

#[test]
fn mcp_flags_and_client_configs() {
    let tools = |args: &[&str]| -> Vec<String> {
        let mut full = vec!["--mock", "--json", "mcp", "--tools"];
        full.extend_from_slice(args);
        let o = command().args(&full).output().unwrap();
        json_of(&o)["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_str().unwrap().to_string())
            .collect()
    };
    let all = tools(&[]);
    let minimal = tools(&["--profile", "minimal"]);
    assert_eq!(minimal.len(), 8, "{minimal:?}");
    assert!(minimal.len() < all.len());
    assert_eq!(tools(&["--profile", "computer"]), ["computer"]);
    let read_only = tools(&["--read-only"]);
    assert!(read_only.contains(&"screenshot".to_string()) && !read_only.contains(&"click".to_string()));
    assert!(!tools(&["--deny", "click,drag"]).contains(&"click".to_string()));
    assert_eq!(tools(&["--allow", "screenshot,click"]).len(), 2);
    // A flag wins over its environment variable.
    let o = command()
        .args(["--mock", "--json", "mcp", "--tools", "--profile", "minimal"])
        .env("CU_MCP_PROFILE", "computer")
        .output()
        .unwrap();
    assert_eq!(json_of(&o)["result"]["tools"].as_array().unwrap().len(), 8);
    assert_eq!(code(&mock(&["mcp", "--tools", "--profile", "everything"])), 2);
    assert_eq!(code(&mock(&["mcp", "--tools", "--observe", "video"])), 2);

    // HTTP: a non-loopback bind needs --allow-remote and a real token.
    let o = mock(&["mcp", "--http", "--addr", "0.0.0.0:0"]);
    assert_eq!(code(&o), 2);
    assert!(stderr(&o).contains("--allow-remote"), "{}", stderr(&o));
    let o = mock(&["mcp", "--http", "--addr", "0.0.0.0:0", "--allow-remote", "--token", "short"]);
    assert_eq!(code(&o), 2);
    assert!(stderr(&o).contains("16+ characters"), "{}", stderr(&o));

    // Client configuration snippets point at this binary.
    let exe = std::fs::canonicalize(BIN).unwrap();
    let exe = exe.to_str().unwrap();
    // Windows: shown without the `\\?\` prefix `canonicalize` adds.
    let exe = exe.strip_prefix(r"\\?\").unwrap_or(exe);
    // A path with characters a POSIX shell treats specially (backslashes) is single-quoted.
    let shell_exe = if exe.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-=:,+@".contains(&b)) {
        exe.to_string()
    } else {
        format!("'{exe}'")
    };
    for client in ["claude-code", "claude-desktop", "cursor"] {
        let v = json_of(&raw(&["--json", "mcp", "config", client]));
        let snippet: Value = serde_json::from_str(v["result"]["snippet"].as_str().unwrap()).unwrap();
        assert_eq!(snippet["mcpServers"]["computer"]["command"], exe, "{client}");
        assert_eq!(snippet["mcpServers"]["computer"]["args"], json!(["mcp"]));
        assert!(v["result"]["verified"].as_str().unwrap().starts_with("verified against"));
    }
    let v = json_of(&raw(&["--json", "mcp", "config", "vscode", "--name", "mac"]));
    let snippet: Value = serde_json::from_str(v["result"]["snippet"].as_str().unwrap()).unwrap();
    assert_eq!(snippet["servers"]["mac"]["type"], "stdio");
    assert!(v["result"]["cli"].as_str().unwrap().starts_with("code --add-mcp "));
    let o = raw(&["mcp", "config", "codex", "--profile", "minimal", "--observe", "diff", "--read-only"]);
    let text = stdout(&o);
    assert!(text.contains("[mcp_servers.computer]"), "{text}");
    assert!(
        text.contains(
            "args = [\"mcp\", \"--profile\", \"minimal\", \"--observe\", \"diff\", \"--read-only\"]"
        ),
        "{text}"
    );
    assert!(text.contains(&format!("codex mcp add computer -- {shell_exe} mcp --profile minimal")), "{text}");
    let o = raw(&["mcp", "config", "claude-code", "--http", "--token", "0123456789abcdef"]);
    let text = stdout(&o);
    assert!(
        text.contains("claude mcp add --transport http computer http://127.0.0.1:8765/mcp --header"),
        "{text}"
    );
    assert!(text.contains("\"type\": \"http\""), "{text}");
    // The mock flag and a policy travel into the snippet.
    let v = json_of(&raw(&["--json", "--mock", "--policy", "read-only", "mcp", "config", "cursor"]));
    assert_eq!(v["result"]["args"], json!(["mcp", "--mock", "--policy", "read-only"]));
    assert_eq!(code(&raw(&["mcp", "config", "claude-desktop", "--http"])), 6);
    assert_eq!(code(&raw(&["mcp", "config", "emacs"])), 2);
    assert_eq!(code(&raw(&["mcp", "config"])), 2);
    assert_eq!(code(&raw(&["mcp", "serve"])), 2);
}

#[test]
fn mcp_serves_the_full_feature_set() {
    // `observe` on an acting tool and cu-query selectors come from cu-mcp's cargo features.
    let mut child = command()
        .args(["--mock", "mcp", "--profile", "minimal", "--observe", "tree", "--settle-ms", "50"])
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
    ask(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "cu-cli-test", "version": "1"}}}));
    let tools = ask(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 8, "{tools}");
    let call = ask(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
        "name": "press_key", "arguments": {"key": "return"}}}));
    let text = call["result"].to_string();
    assert!(
        text.contains("OK") && text.contains("Name"),
        "the default observe mode returns the UI tree: {call}"
    );
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn daemon_settle_status_and_permissions() {
    let dir = temp_dir("daemon3");
    let sock = dir.join("d.sock");
    let s = sock.to_str().unwrap();
    let v = json_of(&raw(&["--json", "--mock", "--socket", s, "daemon", "start"]));
    assert_eq!(v["ok"], true, "{v}");
    let pid = v["result"]["pid"].as_u64().unwrap();

    // Act, wait for stability and capture in one daemon round trip.
    let v = json_of(&raw(&["--json", "--daemon", "--socket", s, "click", "300", "410", "--settle"]));
    assert_eq!(v["ok"], true, "{v}");
    let settle = &v["result"]["settle"];
    assert_eq!(
        (settle["via"].clone(), settle["effect"].clone(), settle["nothing_changed"].clone()),
        (json!("daemon"), json!("no_change"), json!(true))
    );
    assert_eq!(settle["daemon_wait"]["met"], true, "{settle}");
    assert_eq!(v["result"]["actions"][0]["type"], "click");
    let v = json_of(&raw(&["--json", "--socket", s, "click-element", "2", "--observe", "tree"]));
    assert_eq!(v["result"]["target"], "[2] button \"OK\"");
    assert_eq!(v["result"]["observation"]["mode"], "tree");
    assert_eq!(v["result"]["settle"]["via"], "daemon");
    // Under a policy the guard must see every action, so the shortcut is not taken.
    let v = json_of(&raw(&[
        "--json",
        "--socket",
        s,
        "--policy",
        "single-app:com.example.MockApp",
        "click",
        "340",
        "415",
        "--settle",
    ]));
    assert_eq!(v["result"]["settle"]["via"], "local", "{v}");
    let o = raw(&["--socket", s, "--policy", "read-only", "click", "340", "415", "--settle"]);
    assert_eq!(code(&o), 7);
    // App commands are not cu-core actions: they settle locally over the daemon backend.
    let v = json_of(&raw(&["--json", "--socket", s, "activate", "MockApp", "--settle"]));
    assert_eq!(v["result"]["settle"]["via"], "local");
    // Background delivery needs the in-process backend.
    let o = raw(&["--json", "--socket", s, "click", "340", "415", "--window", "1"]);
    assert_eq!((code(&o), json_of(&o)["error"]["code"].clone()), (6, json!("unsupported")));

    // Status: connection and event counters.
    let v = json_of(&raw(&["--json", "--socket", s, "daemon", "status"]));
    assert!(v["result"]["connections"]["total"].as_u64().unwrap() >= 5, "{v}");
    assert_eq!(v["result"]["events"]["subscriptions"], 0);
    assert!(v["result"]["events"].get("dropped").is_some());
    assert!(v["result"]["stats"]["frames_shm"].as_u64().unwrap() >= 1);
    let text = stdout(&raw(&["--socket", s, "daemon", "status"]));
    assert!(text.contains("connections: ") && text.contains("events: 0 subscription(s)"), "{text}");

    // Permissions are the daemon's when commands go through it.
    let v = json_of(&raw(&["--json", "--socket", s, "permissions"]));
    let r = &v["result"];
    assert_eq!((r["scope"].clone(), r["daemon"]["pid"].clone()), (json!("daemon"), json!(pid)));
    assert_eq!(
        (r["accessibility"].clone(), r["screen_recording"].clone()),
        (json!("granted"), json!("granted"))
    );
    assert_eq!((r["post_events"].clone(), r["all_granted"].clone()), (json!("unknown"), json!(true)));
    let executable = r["daemon"]["executable"].as_str().unwrap();
    assert!(executable.ends_with("cu") || executable.ends_with("cu.exe"), "{r}");
    let text = stdout(&raw(&["--socket", s, "permissions"]));
    assert!(text.starts_with("permissions of the daemon at "), "{text}");
    let v = json_of(&raw(&["--json", "--socket", s, "doctor", "--no-latency"]));
    assert_eq!(v["result"]["permission_scope"], "daemon");

    // A daemon started without the change watcher works the same.
    assert_eq!(code(&raw(&["--socket", s, "daemon", "stop"])), 0);
    let v = json_of(&raw(&["--json", "--mock", "--socket", s, "daemon", "start", "--no-events"]));
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(json_of(&raw(&["--json", "--socket", s, "displays"]))["ok"], true);
    assert_eq!(code(&raw(&["--socket", s, "daemon", "stop"])), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn recording_options_checks_and_trajectory_tools() {
    let dir = temp_dir("traj3");
    let p = |name: &str| dir.join(name).to_str().unwrap().to_string();
    let script = write(&dir, "s.cu", "click 340 415\ntype hello\nkey return\n");
    let script = script.to_str().unwrap();

    // A re-executable baseline with screenshots around every action.
    let v = mock_json(&[
        "record",
        "--keep-text",
        "--action-frames",
        "--title",
        "baseline",
        "--keyframe-interval",
        "4",
        &p("a"),
        "run",
        script,
    ]);
    assert!(v["result"]["recording"]["frames_stored"].as_u64().unwrap() >= 1, "{v}");
    let events = std::fs::read_to_string(dir.join("a/events.jsonl")).unwrap();
    assert!(events.contains("baseline") && events.contains("hello"), "title and typed text are stored");
    // Strict redaction, whole frames, a painted-out region, no trees.
    let v = mock_json(&[
        "record",
        "--redact",
        "strict",
        "--no-delta",
        "--no-trees",
        "--redact-region",
        "0,0,100,100",
        &p("b"),
        "run",
        script,
    ]);
    assert_eq!(v["result"]["command"], "run");
    assert!(!std::fs::read_to_string(dir.join("b/events.jsonl")).unwrap().contains("hello"));
    assert_eq!(code(&mock(&["record", "--redact", "sometimes", &p("x"), "click", "1", "2"])), 2);
    assert_eq!(code(&mock(&["record", "--no-frames", "--action-frames", &p("x"), "click", "1", "2"])), 2);

    // Replay with assertions: evaluated against what the replay itself observes.
    let checks = write(
        &dir,
        "checks.txt",
        "# regression checks\nafter action 0: exists AXButton[title=\"OK\"]\nafter action 1: count AXTextField == 1\nat end: absent AXSheet\nat end: screen matches baseline within 0.02\nat end: no errors\n",
    );
    let v = mock_json(&["replay", &p("a"), "--yes", "--speed", "0", "--check", checks.to_str().unwrap()]);
    assert_eq!(v["result"]["checks_passed"], true, "{v}");
    let verdicts: Vec<&str> =
        v["result"]["checks"].as_array().unwrap().iter().map(|c| c["verdict"].as_str().unwrap()).collect();
    assert_eq!(verdicts, ["pass"; 5], "{v}");
    assert!(common::events(&v).contains("TypeText(\"hello\")"));
    let failing = write(&dir, "failing.txt", "at end: exists AXSheet\n");
    let o =
        mock(&["--json", "replay", &p("a"), "--yes", "--speed", "0", "--check", failing.to_str().unwrap()]);
    assert_eq!(code(&o), 1);
    assert!(json_of(&o)["error"]["message"].as_str().unwrap().contains("[fail]"), "{}", stdout(&o));
    let broken = write(&dir, "broken.txt", "after lunch: exists AXButton\n");
    assert_eq!(code(&mock(&["replay", &p("a"), "--check", broken.to_str().unwrap()])), 2);
    assert_eq!(code(&mock(&["replay", &p("a"), "--check", &p("missing.txt")])), 11);

    // diff: the same script twice is equivalent; a different one is not.
    mock_json(&["record", "--keep-text", &p("a2"), "run", script]);
    let v = json_of(&raw(&["--json", "trajectory", "diff", &p("a"), &p("a2"), "--no-observations"]));
    assert_eq!(
        (v["result"]["equivalent"].clone(), v["result"]["matched"].clone()),
        (json!(true), json!(3)),
        "{v}"
    );
    let other = write(&dir, "other.cu", "click 340 415\ntype goodbye\n");
    mock_json(&["record", "--keep-text", &p("c"), "run", other.to_str().unwrap()]);
    let v = json_of(&raw(&["--json", "traj", "diff", &p("a"), &p("c")]));
    assert_eq!(v["result"]["equivalent"], false);
    assert!(v["result"]["structural"].as_u64().unwrap() >= 1, "{v}");
    assert_eq!(code(&raw(&["trajectory", "diff", &p("a"), &p("c")])), 0);
    assert_eq!(code(&raw(&["trajectory", "diff", &p("a"), &p("c"), "--exit-code"])), 1);
    assert_eq!(code(&raw(&["trajectory", "diff", &p("a")])), 2);

    // scrub: a redacted copy; the original is untouched and nothing is overwritten.
    let v = json_of(&raw(&[
        "--json",
        "trajectory",
        "scrub",
        &p("a"),
        &p("clean"),
        "--literal",
        "hello",
        "--drop-frames",
        "--redact-region",
        "0,0,10,10",
    ]));
    assert_eq!(
        (v["result"]["literals"].clone(), v["result"]["drop_frames"].clone()),
        (json!(1), json!(true))
    );
    assert!(!std::fs::read_to_string(dir.join("clean/events.jsonl")).unwrap().contains("hello"));
    assert!(std::fs::read_to_string(dir.join("a/events.jsonl")).unwrap().contains("hello"));
    assert_eq!(code(&raw(&["trajectory", "scrub", &p("a"), &p("clean")])), 2);
    assert_eq!(code(&raw(&["trajectory", "scrub", &p("a"), &p("one.cutraj"), "--packed"])), 0);
    assert!(dir.join("one.cutraj").is_file());

    // view: a self-contained HTML viewer.
    let html = p("view.html");
    assert_eq!(code(&raw(&["trajectory", "view", &p("a"), "-o", &html, "--title", "Run A"])), 0);
    let page = std::fs::read_to_string(&html).unwrap();
    assert!(
        page.starts_with("<!doctype html>") && page.contains("Run A"),
        "{}",
        &page[..200.min(page.len())]
    );
    assert!(stdout(&raw(&["trajectory", "view", &p("a")])).starts_with("<!doctype html>"));
    assert_eq!(code(&raw(&["trajectory", "view", &p("missing")])), 11);
    assert_eq!(code(&raw(&["trajectory", "polish", &p("a")])), 2);
    let _ = std::fs::remove_dir_all(dir);
}
