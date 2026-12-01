//! One-shot subcommands, run through the built binary against the mock computer.

mod common;

use common::*;
use serde_json::json;

#[test]
fn help_version_and_usage_errors() {
    let o = raw(&["--help"]);
    assert_eq!(code(&o), 0);
    assert!(stdout(&o).contains("click-element"));
    let o = raw(&["help", "screenshot"]);
    assert!(stdout(&o).contains("--max-dim"), "{}", stdout(&o));
    let o = raw(&["tree", "-h"]);
    assert!(stdout(&o).contains("--format"));

    let o = raw(&["--version"]);
    assert_eq!(
        stdout(&o).trim(),
        format!("cu {} ({}-{})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH)
    );
    let v = json_of(&raw(&["version", "--json"]));
    assert_eq!(v["result"]["name"], "cu");
    assert_eq!(v["result"]["version"], env!("CARGO_PKG_VERSION"));

    let o = raw(&["clikc", "1", "2"]);
    assert_eq!(code(&o), 2);
    assert!(stderr(&o).contains("did you mean `click`"), "{}", stderr(&o));
    let o = raw(&["--json", "move", "1"]);
    assert_eq!(code(&o), 2);
    let v = json_of(&o);
    assert_eq!((v["ok"].clone(), v["error"]["code"].clone()), (json!(false), json!("invalid_argument")));
    assert_eq!(code(&mock(&["click", "--bogus"])), 2);
    assert_eq!(code(&mock(&["click", "x", "1"])), 2);
}

#[test]
fn osworld_target_is_global_persistent_in_mcp_config_and_validated_from_env() {
    let o = raw(&[
        "--osworld",
        "http://guest.example:15000",
        "--vnc",
        "guest.example:5900",
        "mcp",
        "config",
        "cursor",
        "--json",
    ]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let v = json_of(&o);
    let args = v["result"]["args"].as_array().unwrap();
    assert!(args.windows(2).any(|pair| pair == ["--osworld", "http://guest.example:15000"]));
    assert!(args.windows(2).any(|pair| pair == ["--vnc", "guest.example:5900"]));

    let o = command()
        .env("CU_OSWORLD_URL", "http://guest.example:15000")
        .env("CU_OSWORLD_VNC", "guest.example:5900")
        .args(["mcp", "config", "cursor", "--json"])
        .output()
        .unwrap();
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    let args = json_of(&o)["result"]["args"].as_array().unwrap().clone();
    assert!(args.windows(2).any(|pair| pair == ["--osworld", "http://guest.example:15000"]));
    assert!(args.windows(2).any(|pair| pair == ["--vnc", "guest.example:5900"]));

    let o = command()
        .env("CU_OSWORLD_URL", "http://guest.example:15000")
        .args(["--mock", "version"])
        .output()
        .unwrap();
    assert_eq!(code(&o), 2);
    assert!(stderr(&o).contains("different backends"));

    let o = raw(&["--osworld", "http://guest.example:15000", "permissions", "status", "--json"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert_eq!(json_of(&o)["result"]["scope"], "remote");
    let o = raw(&["--osworld", "http://guest.example:15000", "permissions", "request", "accessibility"]);
    assert_eq!(code(&o), 6);
    assert!(stderr(&o).contains("managed inside the guest"));
}

#[test]
fn doctor_uses_linux_diagnostics_without_macos_permissions() {
    if std::env::consts::OS != "linux" {
        return;
    }
    let v = mock_json(&["doctor", "--no-latency"]);
    let checks = v["result"]["checks"].as_array().unwrap();
    let names: Vec<_> = checks.iter().filter_map(|check| check["name"].as_str()).collect();
    assert!(names.contains(&"Linux"), "{names:?}");
    assert!(!names.contains(&"macOS"), "{names:?}");
    assert!(!names.iter().any(|name| name.starts_with("permission ")), "{names:?}");
}

#[test]
fn listing_commands() {
    let v = mock_json(&["displays"]);
    assert_eq!(v["result"]["displays"][0]["scale"], 2.0);
    assert_eq!(v["result"]["displays"][0]["is_main"], true);
    let v = mock_json(&["apps"]);
    assert_eq!(v["result"]["apps"][0]["name"], "MockApp");
    let v = mock_json(&["windows"]);
    assert_eq!(v["result"]["windows"][0]["title"], "Mock Window");
    let v = mock_json(&["windows", "--app", "MockApp"]);
    assert_eq!(v["result"]["windows"].as_array().unwrap().len(), 1);
    assert_eq!(code(&mock(&["windows", "--app", "Safari"])), 3);

    let o = mock(&["displays"]);
    assert_eq!(stdout(&o).trim(), "1 (main)  0,0 1280x800  @2x  \"Mock Display\"");
    let o = mock(&["apps"]);
    assert!(stdout(&o).contains("4242  MockApp  com.example.MockApp  (active)"));
}

#[test]
fn pointer_actions_reach_the_backend() {
    let v = mock_json(&["click", "10", "20"]);
    assert_eq!(
        v["result"]["actions"][0],
        json!({"type": "click", "at": {"x": 10.0, "y": 20.0}, "button": "left", "count": 1, "modifiers": {}})
    );
    let e = events(&v);
    assert!(e.contains("MouseMove(Point { x: 10.0, y: 20.0 })") && e.contains("MouseUp"), "{e}");

    let v = mock_json(&["click", "5", "6", "--right", "--double", "--mods", "cmd,shift"]);
    let a = &v["result"]["actions"][0];
    assert_eq!((a["button"].clone(), a["count"].clone()), (json!("right"), json!(2)));
    assert_eq!(a["modifiers"], json!({"cmd": true, "shift": true}));
    assert!(events(&v).contains("click_count: 2"));

    // No coordinates: click where the cursor is (the mock starts at 640,400).
    let v = mock_json(&["click"]);
    assert!(events(&v).contains("MouseDown { at: Point { x: 640.0, y: 400.0 }"), "{}", events(&v));

    let v = mock_json(&["move", "-5", "7.5"]);
    assert_eq!(events(&v), "MouseMove(Point { x: -5.0, y: 7.5 })");

    let v = mock_json(&["drag", "0", "0", "50", "50", "100", "100"]);
    let e = events(&v);
    assert!(
        e.contains("MouseDown")
            && e.contains("MouseDrag { to: Point { x: 100.0, y: 100.0 }")
            && e.contains("MouseUp"),
        "{e}"
    );
    assert_eq!(code(&mock(&["drag", "0", "0", "50"])), 2);

    let v = mock_json(&["scroll", "down", "--at", "100,200"]);
    assert_eq!(events(&v), "Scroll { at: Some(Point { x: 100.0, y: 200.0 }), dx: 0.0, dy: 100.0 }");
    let v = mock_json(&["scroll", "-30", "45"]);
    assert_eq!(events(&v), "Scroll { at: None, dx: -30.0, dy: 45.0 }");
}

#[test]
fn keyboard_actions_reach_the_backend() {
    let v = mock_json(&["type", "hello", "world", "--submit"]);
    let e = events(&v);
    assert!(e.starts_with("TypeText(\"hello world\")") && e.contains("KeyDown { key: Return"), "{e}");
    let v = mock_json(&["key", "cmd+shift+t", "escape", "--repeat", "2"]);
    assert_eq!(v["result"]["actions"].as_array().unwrap().len(), 4);
    assert!(events(&v).contains("key: Char('t'), modifiers: Modifiers { cmd: true, shift: true"));
    assert_eq!(code(&mock(&["key", "hyper+x"])), 2);
    assert_eq!(code(&mock(&["type"])), 2);

    let o = command()
        .args(["--mock", "--json", "type", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let mut child = o;
    child.stdin.take().unwrap().write_all("from stdin\n".as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(events(&json_of(&out)).contains("TypeText(\"from stdin\\n\")"));
}

#[test]
fn tree_formats() {
    let o = mock(&["tree"]);
    assert_eq!(code(&o), 0);
    let text = stdout(&o);
    assert!(text.contains("[1] textfield \"Name\"") && text.contains("[2] button \"OK\""), "{text}");
    let o = mock(&["tree", "--format", "compact", "--coords", "frame"]);
    assert!(stdout(&o).contains("300,400 80x30"), "{}", stdout(&o));
    let v = mock_json(&["tree"]);
    assert_eq!(v["result"]["marks_total"], 2);
    assert_eq!(v["result"]["observation"]["marks"][1]["label"], "OK");
    let v = mock_json(&["tree", "--format", "raw"]);
    assert_eq!(v["result"]["root"]["role"], "AXApplication");
    assert_eq!(v["result"]["pid"], 4242);
    let o = mock(&["tree", "--format", "json"]);
    let marks: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(marks[1], json!({"i": 2, "role": "button", "label": "OK"}));
    assert_eq!(code(&mock(&["tree", "--format", "yaml"])), 2);
    let o = mock(&["observe", "--ocr", "always"]);
    assert_eq!(code(&o), 0);
    assert!(stdout(&o).contains("button \"OK\""), "{}", stdout(&o));
}

#[test]
fn selectors() {
    let v = mock_json(&["find", "button"]);
    let m = &v["result"]["matches"][0];
    assert_eq!(
        (m["role"].clone(), m["label"].clone(), m["id"].clone()),
        (json!("AXButton"), json!("OK"), json!("mock:ok"))
    );
    assert_eq!(m["center"], json!({"x": 340.0, "y": 415.0}));
    let o = mock(&["find", r#"window[title~="mock"] button"OK":enabled"#]);
    assert_eq!(stdout(&o).trim(), "/0/1 button \"OK\" @300,400 80x30 id=mock:ok");
    let v = mock_json(&["find", "*", "--limit", "2"]);
    assert_eq!(v["result"]["count"], 2);
    assert_eq!(mock_json(&["find", "--fuzzy", "ok button"])["result"]["matches"][0]["label"], "OK");
    let o = mock(&["--json", "find", "*", "--one"]);
    assert_eq!((code(&o), json_of(&o)["error"]["code"].clone()), (2, json!("invalid_argument")));
    assert_eq!(code(&mock(&["find", "slider"])), 3);
    assert_eq!(code(&mock(&["find", "button[title"])), 2);
}

#[test]
fn element_actions() {
    // Mark index: press when the element supports it.
    let v = mock_json(&["click-element", "2"]);
    assert_eq!(events(&v), "ElementAction { id: ElementId(\"mock:ok\"), action: \"AXPress\" }");
    assert_eq!(v["result"]["target"], "[2] button \"OK\"");
    // Forced mouse click at the element's centre.
    let v = mock_json(&["click-element", "[2]", "--mouse"]);
    assert!(events(&v).contains("MouseDown { at: Point { x: 340.0, y: 415.0 }"), "{}", events(&v));
    // Selector.
    let v = mock_json(&["press", r#"button"OK""#]);
    assert!(events(&v).contains("AXPress"));
    let v = mock_json(&["set-value", "textfield", "Sam"]);
    assert_eq!(events(&v), "SetValue { id: ElementId(\"mock:field\"), value: \"Sam\" }");
    let v = mock_json(&["focus-element", "id:mock:field"]);
    assert_eq!(events(&v), "Focus(ElementId(\"mock:field\"))");
    // The mock button only supports AXPress: other actions are Unsupported (exit 6).
    assert_eq!(code(&mock(&["press", "2", "--action", "AXShowMenu"])), 6);
    // Errors: no such mark, stale id, ambiguous selector, unsupported action.
    assert_eq!(code(&mock(&["click-element", "9"])), 3);
    assert_eq!(code(&mock(&["press", "id:gone"])), 8);
    assert_eq!(code(&mock(&["press", "*"])), 2);
}

#[test]
fn ocr_commands() {
    let v = mock_json(&["ocr"]);
    assert_eq!(v["result"]["regions"][0]["text"], "OK");
    assert_eq!(mock_json(&["ocr", "--min-confidence", "1.1"])["result"]["regions"], json!([]));
    let o = mock(&["find-text", "ok"]);
    assert_eq!(stdout(&o).trim(), "340,415  \"OK\" @330,408 20x14 (1.00)");
    let v = mock_json(&["find-text", "OK", "--exact", "--case-sensitive", "--click"]);
    assert_eq!(v["result"]["clicked"], true);
    assert!(events(&v).contains("MouseDown { at: Point { x: 340.0, y: 415.0 }"));
    assert_eq!(code(&mock(&["find-text", "Cancel"])), 3);
    assert_eq!(code(&mock(&["ocr", "--window", "77"])), 3);
    assert_eq!(code(&mock(&["ocr", "--window", "1", "--region", "0,0,1,1"])), 2);
}

#[test]
fn screenshots() {
    let dir = temp_dir("shot");
    let path = dir.join("s.png");
    let v = mock_json(&["screenshot", "--max-dim", "320", "-o", path.to_str().unwrap()]);
    assert_eq!((v["result"]["width"].clone(), v["result"]["height"].clone()), (json!(320), json!(200)));
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(v["result"]["bytes"], bytes.len());

    // Piped stdout gets the raw image.
    let o = mock(&["screenshot", "--max-dim", "64", "--format", "qoi"]);
    assert_eq!(code(&o), 0);
    assert_eq!(&o.stdout[..4], b"qoif");

    let v = mock_json(&["screenshot", "--max-dim", "64", "--format", "jpeg", "--quality", "50"]);
    assert_eq!(v["result"]["format"], "image/jpeg");
    assert!(v["result"]["base64"].as_str().unwrap().starts_with("/9j/"));
    let o = mock(&["screenshot", "--max-dim", "32", "--data-url"]);
    assert!(stdout(&o).starts_with("data:image/png;base64,"));
    let o = mock(&["screenshot", "--max-dim", "32", "--base64", "--region", "10,10,100,100"]);
    assert!(stdout(&o).trim().starts_with("iVBOR"));
    assert_eq!(code(&mock(&["screenshot", "--format", "bmp"])), 2);
    assert_eq!(code(&mock(&["screenshot", "--display", "9", "-o", "-"])), 3);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn app_control() {
    let v = mock_json(&["launch", "com.example.MockApp"]);
    assert_eq!(v["result"]["pid"], 4242);
    assert_eq!(events(&v), "Launch(\"com.example.MockApp\")");
    assert_eq!(events(&mock_json(&["activate", "MockApp"])), "Activate(4242)");
    assert_eq!(events(&mock_json(&["quit", "4242"])), "Quit(4242)");
    assert_eq!(events(&mock_json(&["focus-window", "1"])), "FocusWindow(WindowId(1))");
    assert_eq!(events(&mock_json(&["open", "https://example.com"])), "Open(\"https://example.com\")");
    // The mock does not implement hide: Unsupported maps to exit code 6.
    let o = mock(&["--json", "hide", "MockApp"]);
    assert_eq!((code(&o), json_of(&o)["error"]["code"].clone()), (6, json!("unsupported")));
    assert_eq!(code(&mock(&["launch", "Nope"])), 3);
    assert_eq!(code(&mock(&["focus-window", "abc"])), 2);
}

#[test]
fn waiting() {
    let v = mock_json(&["wait", "1"]);
    assert!(v["result"]["waited_ms"].as_u64().unwrap() >= 1);
    let v = mock_json(&["wait", "--window", "mock", "--element", "button"]);
    assert_eq!(v["result"]["gone"], false);
    let v = mock_json(&["wait", "--text", "Cancel", "--gone"]);
    assert_eq!(v["ok"], true);
    let o = mock(&["--json", "wait", "--app", "Safari", "--timeout", "30", "--interval", "5"]);
    assert_eq!((code(&o), json_of(&o)["error"]["code"].clone()), (5, json!("timeout")));
    assert_eq!(code(&mock(&["wait"])), 2);
}

#[test]
fn permissions_and_doctor() {
    let v = mock_json(&["permissions"]);
    assert_eq!(v["result"]["accessibility"], "granted");
    assert_eq!(v["result"]["all_granted"], true);
    let v = mock_json(&["permissions", "open", "screen-recording"]);
    assert!(v["result"]["opened"].as_str().unwrap().contains("Privacy_ScreenCapture"));
    assert_eq!(mock_json(&["permissions", "request", "accessibility"])["result"]["state"], "granted");
    assert_eq!(code(&mock(&["permissions", "request"])), 2);
    assert_eq!(code(&mock(&["permissions", "request", "camera"])), 2);

    let v = mock_json(&["doctor", "--iterations", "3"]);
    assert_eq!(v["result"]["backend"], "mock");
    let names: Vec<&str> =
        v["result"]["latency"].as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap()).collect();
    for want in ["displays", "cursor_position", "windows", "tree(300 nodes)", "capture(main display)"] {
        assert!(names.contains(&want), "{names:?}");
    }
    let o = mock(&["doctor", "--iterations", "2"]);
    assert!(stdout(&o).contains("latency over 2 samples (mock)"), "{}", stdout(&o));
}

#[test]
fn completions() {
    for shell in ["bash", "zsh", "fish"] {
        let o = raw(&["completions", shell]);
        assert_eq!(code(&o), 0);
        assert!(stdout(&o).contains("click-element"));
    }
    assert!(stdout(&raw(&["completions", "bash"])).contains("complete -F _cu cu"));
    assert_eq!(code(&raw(&["completions", "powershell"])), 2);
}

#[test]
fn safety_flags() {
    // Dry run validates but performs nothing.
    let v = mock_json(&["--dry-run", "click", "1", "2"]);
    assert_eq!(events(&v), "");
    // A policy that forbids the mouse blocks clicks with exit code 7, but not keys.
    let dir = temp_dir("policy");
    let policy =
        write(&dir, "p.json", r#"{"actions": {"mouse": false}, "keys": {"deny_chords": ["cmd+q"]}}"#);
    let o = mock(&["--json", "--policy", policy.to_str().unwrap(), "click", "1", "2"]);
    assert_eq!((code(&o), json_of(&o)["error"]["code"].clone()), (7, json!("blocked")));
    let o = mock(&["--policy", policy.to_str().unwrap(), "key", "cmd+q"]);
    assert_eq!(code(&o), 7);
    let o = command().args(["--mock", "--json", "key", "return"]).env("CU_POLICY", &policy).output().unwrap();
    assert_eq!(code(&o), 0);
    let o = command().args(["--mock", "--json", "click"]).env("CU_POLICY", &policy).output().unwrap();
    assert_eq!(code(&o), 7);
    let bad = write(&dir, "bad.json", r#"{"nope": 1}"#);
    assert_eq!(code(&mock(&["--policy", bad.to_str().unwrap(), "click"])), 2);
    // CU_MOCK=1 is the same as --mock.
    let o = command().args(["--json", "displays"]).env("CU_MOCK", "1").output().unwrap();
    assert_eq!(json_of(&o)["result"]["displays"][0]["name"], "Mock Display");
    // --timing reports to stderr; -q silences stdout.
    let o = mock(&["--timing", "-q", "apps"]);
    assert!(stdout(&o).is_empty() && stderr(&o).contains("cu: apps took"), "{}", stderr(&o));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn forced_daemon_without_one_fails_cleanly() {
    let dir = temp_dir("nodaemon");
    let sock = dir.join("d.sock");
    let o = raw(&["--json", "--daemon", "--socket", sock.to_str().unwrap(), "displays"]);
    assert_ne!(code(&o), 0);
    assert_eq!(json_of(&o)["ok"], false);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn settle_reports_nothing_changed_distinctly() {
    // The mock screen never changes, so every action settles as "nothing changed".
    let v = mock_json(&["click", "10", "20", "--settle", "--settle-timeout", "1500"]);
    assert_eq!(v["result"]["actions"][0]["type"], "click");
    assert_eq!(v["result"]["changed"], false);
    let s = &v["result"]["settle"];
    assert_eq!(
        (s["effect"].clone(), s["nothing_changed"].clone(), s["stable"].clone(), s["via"].clone()),
        (json!("no_change"), json!(true), json!(true), json!("local"))
    );
    assert!(s["elapsed_ms"].as_f64().unwrap() >= 100.0, "{s}");
    assert!(events(&v).contains("MouseDown"), "the action was still performed");
    let o = mock(&["click", "10", "20", "--settle"]);
    assert!(stdout(&o).starts_with("nothing changed (waited "), "{}", stdout(&o));
    // Without the flags an action stays silent and its result has no settle fields.
    let v = mock_json(&["click", "10", "20"]);
    assert!(v["result"].get("settle").is_none() && v["result"].get("changed").is_none(), "{v}");
    assert_eq!(stdout(&mock(&["click", "10", "20"])), "");
    // Every kind of acting command takes the flags.
    for args in [
        vec!["key", "return", "--settle"],
        vec!["type", "hi", "--settle"],
        vec!["scroll", "down", "--settle"],
        vec!["move", "5", "5", "--settle"],
        vec!["drag", "0", "0", "5", "5", "--settle"],
        vec!["press", "2", "--settle"],
        vec!["set-value", "1", "Sam", "--settle"],
        vec!["focus-element", "1", "--settle"],
        vec!["activate", "MockApp", "--settle"],
        vec!["focus-window", "1", "--settle"],
        vec!["find-text", "OK", "--click", "--settle"],
    ] {
        let v = mock_json(&args);
        assert_eq!(v["result"]["settle"]["effect"], "no_change", "{args:?}: {v}");
    }
    assert_eq!(code(&mock(&["click", "1", "2", "--observe", "video"])), 2);
    assert_eq!(code(&mock(&["tree", "--settle"])), 2, "reading commands do not take --settle");
}

#[test]
fn observe_modes_after_acting() {
    let v = mock_json(&["click-element", "2", "--observe", "tree"]);
    assert_eq!(v["result"]["target"], "[2] button \"OK\"");
    assert_eq!(v["result"]["observation"]["mode"], "tree");
    assert!(v["result"]["observation"]["text"].as_str().unwrap().contains("[2] button \"OK\""));
    assert_eq!(v["result"]["settle"]["effect"], "no_change");
    let o = mock(&["click-element", "2", "--observe", "tree"]);
    let text = stdout(&o);
    assert!(text.starts_with("nothing changed") && text.contains("[1] textfield \"Name\""), "{text}");

    let v = mock_json(&["key", "return", "--observe", "diff"]);
    let obs = &v["result"]["observation"];
    assert_eq!(
        (obs["mode"].clone(), obs["empty"].clone(), obs["text"].clone()),
        (json!("diff"), json!(true), json!("no changes"))
    );

    let dir = temp_dir("observe");
    let png = dir.join("after.png");
    let v = mock_json(&["type", "hi", "--observe", "screenshot", "--observe-output", png.to_str().unwrap()]);
    assert_eq!(v["result"]["observation"]["path"], png.to_str().unwrap());
    assert_eq!(&std::fs::read(&png).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
    let v = mock_json(&["type", "hi", "--observe", "screenshot"]);
    assert!(v["result"]["observation"]["base64"].as_str().unwrap().starts_with("iVBOR"));
    // In text mode a screenshot needs somewhere to go, and says so before acting.
    let o = mock(&[
        "--json",
        "click",
        "1",
        "2",
        "--observe",
        "screenshot",
        "--observe-output",
        "/nonexistent/x.png",
    ]);
    assert_eq!(code(&o), 11);
    assert_eq!(code(&mock(&["type", "hi", "--observe", "screenshot"])), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn background_delivery_targets() {
    // The mock window is 200,200 600x400 with id 1.
    let v = mock_json(&["click", "340", "415", "--window", "1"]);
    let d = &v["result"]["delivery"];
    assert_eq!(
        (d["mode"].clone(), d["pid"].clone(), d["window"].clone()),
        (json!("background"), json!(4242), json!(1))
    );
    assert!(events(&v).contains("MouseDown"));
    let v = mock_json(&["type", "hello", "--app", "MockApp"]);
    assert_eq!(v["result"]["delivery"]["app"], "MockApp");
    assert!(v["result"]["delivery"]["window"].is_null());
    // Outside the window: refused before anything is sent.
    let o = mock(&["--json", "click", "10", "10", "--window", "1"]);
    let v = json_of(&o);
    assert_eq!((code(&o), v["error"]["code"].clone()), (7, json!("blocked")));
    assert_eq!(events(&v), "");
    assert_eq!(code(&mock(&["click", "340", "415", "--window", "99"])), 3);
    assert_eq!(code(&mock(&["click", "340", "415", "--window", "1", "--app", "Safari"])), 3);
    assert_eq!(code(&mock(&["key", "return", "--app", "Safari"])), 3);
    let help = stdout(&raw(&["click", "--help"]));
    assert!(
        help.contains("--window ID") && help.contains("UNVERIFIED") && help.contains("--settle"),
        "{help}"
    );
}

#[test]
fn waiting_on_cu_wait() {
    let v = mock_json(&["wait", "--element", "button", "--state", "enabled"]);
    assert_eq!((v["result"]["polls"].clone(), v["result"]["gone"].clone()), (json!(1), json!(false)));
    // The mock's text field is empty: every value contains "", none contains "Sam".
    let v = mock_json(&["wait", "--element", "textfield", "--value", ""]);
    assert_eq!(v["result"]["condition"], "element `textfield`");
    assert_eq!(code(&mock(&["wait", "--element", "textfield", "--value", "Sam", "--timeout", "40"])), 5);
    let v = mock_json(&["wait", "--stable", "--timeout", "2000"]);
    assert_eq!(
        (v["result"]["changed"].clone(), v["result"]["condition"].clone()),
        (json!(false), json!("screen stable"))
    );
    assert!(stdout(&mock(&["wait", "--stable"])).starts_with("stable: nothing changed"));
    for args in [
        vec!["wait", "--screen-change", "--timeout", "40"],
        vec!["wait", "--focus-change", "--timeout", "40"],
        vec!["wait", "--element", "button", "--gone", "--timeout", "40"],
        vec!["wait", "--element", "button", "--state", "disabled", "--timeout", "40", "--interval", "5"],
        vec!["wait", "--window", "nope", "--timeout", "40"],
    ] {
        let mut full = vec!["--json"];
        full.extend_from_slice(&args);
        let o = mock(&full);
        assert_eq!((code(&o), json_of(&o)["error"]["code"].clone()), (5, json!("timeout")), "{args:?}");
    }
    let o = mock(&["wait", "--element", "button", "--gone", "--timeout", "30"]);
    assert!(stderr(&o).contains("element `button` still present"), "{}", stderr(&o));
    assert_eq!(code(&mock(&["wait", "--state", "enabled"])), 2);
    assert_eq!(code(&mock(&["wait", "--element", "button", "--state", "shiny"])), 2);
}

#[test]
fn policy_presets_lint_and_confirmation() {
    // Presets by name, on the flag and in the environment.
    assert_eq!(code(&mock(&["--policy", "read-only", "click", "1", "2"])), 7);
    assert_eq!(code(&mock(&["--policy", "read-only", "tree"])), 0);
    let o = command().args(["--mock", "key", "return"]).env("CU_POLICY", "read-only").output().unwrap();
    assert_eq!(code(&o), 7);
    assert_eq!(code(&mock(&["--policy", "single-app:com.example.MockApp", "click", "340", "415"])), 0);
    assert_eq!(code(&mock(&["--policy", "single-app:com.apple.Notes", "click", "340", "415"])), 7);
    assert_eq!(code(&mock(&["--policy", "single-app:", "click", "340", "415"])), 2);
    assert_eq!(code(&mock(&["--policy", "browser-only", "click", "340", "415"])), 7);
    // `supervised` asks a person; with stdin not a terminal that means "no".
    let o = mock(&["--json", "--policy", "supervised", "click", "340", "415"]);
    let v = json_of(&o);
    assert_eq!((code(&o), v["error"]["code"].clone()), (7, json!("blocked")));
    assert!(v["error"]["message"].as_str().unwrap().contains("confirmation"), "{v}");
    assert_eq!(events(&v), "");
    // Hovering and reading need no confirmation.
    assert_eq!(code(&mock(&["--policy", "supervised", "move", "340", "415"])), 0);

    let v = json_of(&raw(&["--json", "policy", "lint", "supervised"]));
    assert_eq!((v["ok"].clone(), v["result"]["dangers"].clone()), (json!(true), json!(0)));
    let v = json_of(&raw(&["--json", "policy", "presets"]));
    assert_eq!(v["result"]["presets"].as_array().unwrap().len(), 4);
    let v = json_of(&raw(&["--json", "policy", "show", "read-only"]));
    assert_eq!(v["result"]["actions"]["mouse"], false);

    let dir = temp_dir("lint");
    let wide = write(&dir, "wide.json", r#"{"apps": {"allow": ["*"]}}"#);
    let v = json_of(&raw(&["--json", "policy", "lint", wide.to_str().unwrap()]));
    let lints = v["result"]["lints"].as_array().unwrap();
    assert!(lints.iter().any(|l| l["field"] == "apps.allow" && l["level"] == "warning"), "{v}");
    assert!(v["result"]["warnings"].as_u64().unwrap() >= 1);
    let o = raw(&["policy", "lint", "--strict", wide.to_str().unwrap()]);
    assert_eq!(code(&o), 7);
    assert!(stderr(&o).contains("warning: apps.allow"), "{}", stderr(&o));
    let bad = write(&dir, "bad.json", r#"{"nope": 1}"#);
    assert_eq!(code(&raw(&["policy", "lint", bad.to_str().unwrap()])), 2);
    assert_eq!(code(&raw(&["policy", "lint", dir.join("missing.toml").to_str().unwrap()])), 11);
    assert_eq!(code(&raw(&["policy", "lint"])), 2);
    assert_eq!(code(&raw(&["policy", "frobnicate", "x"])), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn doctor_guides_and_bench_passes_through() {
    let v = mock_json(&["doctor", "--iterations", "2"]);
    assert_eq!(v["result"]["permission_scope"], "mock");
    assert_eq!(v["result"]["grant"], json!([]));
    assert!(v["result"]["build"] == "full" || v["result"]["build"] == "thin");
    let o = mock(&["doctor", "--no-latency"]);
    let text = stdout(&o);
    let no_grants = if std::env::consts::OS == "linux" {
        text.contains("no host permission grants")
    } else {
        text.contains("nothing to grant")
    };
    assert!(no_grants && !text.contains("latency over"), "{text}");
    let v = mock_json(&["permissions"]);
    assert_eq!(v["result"]["scope"], "mock");
    let v = mock_json(&["permissions", "explain", "accessibility"]);
    assert_eq!(v["result"]["explanations"][0]["permission"], "accessibility");

    // `bench` hands its arguments to a cu-bench found on PATH, and its exit code back.
    let dir = temp_dir("bench");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let fake = write(&dir, "cu-bench", "#!/bin/sh\necho \"bench:$*\"\nexit 42\n");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        // CU_BENCH wins over a real cu-bench that a workspace build leaves beside `cu`.
        let o = command().args(["bench", "--quick", "--json"]).env("CU_BENCH", &fake).output().unwrap();
        assert_eq!((code(&o), stdout(&o).trim()), (42, "bench:--quick --json"));
    }
    let empty = temp_dir("nobench");
    // Only meaningful when no real cu-bench was built into the same directory as `cu`.
    let beside = std::path::Path::new(env!("CARGO_BIN_EXE_cu")).with_file_name("cu-bench");
    if !beside.is_file() {
        let o = command().args(["bench"]).env("PATH", &empty).output().unwrap();
        assert_eq!(code(&o), 3);
        assert!(stderr(&o).contains("cu-bench is not installed"), "{}", stderr(&o));
    }
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(empty);
}

/// `--policy supervised` on a real terminal: the prompt appears on the tty and the answer
/// decides. `script(1)` provides the pseudo-terminal; the computer is still the mock.
#[cfg(target_os = "macos")]
#[test]
fn supervised_policy_asks_on_the_terminal() {
    use std::io::{Read, Write};
    use std::process::Stdio;

    for (answer, allowed) in [("y\n", true), ("n\n", false), ("\n", false)] {
        let mut child = std::process::Command::new("/usr/bin/script")
            .args([
                "-q",
                "/dev/null",
                BIN,
                "--mock",
                "--json",
                "--policy",
                "supervised",
                "click",
                "340",
                "415",
            ])
            .env_remove("CU_MOCK")
            .env_remove("CU_POLICY")
            .env("CU_DAEMON_SOCKET", "/nonexistent/cu-cli-tests/daemon.sock")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut seen = String::new();
        let mut buf = [0u8; 1024];
        // Answer only once the question is on the terminal.
        while !seen.contains("allow? [y/N]") {
            let n = stdout.read(&mut buf).unwrap();
            assert!(n > 0, "no prompt; output so far: {seen}");
            seen.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        assert!(seen.contains("cu: confirm Click") && seen.contains("in MockApp"), "{seen}");
        stdin.write_all(answer.as_bytes()).unwrap();
        stdin.flush().unwrap();
        let mut rest = String::new();
        stdout.read_to_string(&mut rest).unwrap();
        drop(stdin);
        let status = child.wait().unwrap();
        assert_eq!(status.success(), allowed, "answer {answer:?}: {rest}");
        assert_eq!(rest.contains("\"ok\":true") && rest.contains("MouseDown"), allowed, "{rest}");
        assert_eq!(rest.contains("\"code\":\"blocked\""), !allowed, "{rest}");
    }
}

/// Screenshots, recordings and reports hold screen contents: owner-only files and directories.
#[cfg(unix)]
#[test]
fn screen_data_is_written_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &std::path::Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777;
    let dir = temp_dir("modes");
    let p = |name: &str| dir.join(name).to_str().unwrap().to_string();

    mock_json(&["screenshot", "-o", &p("shot.png")]);
    assert_eq!(mode(&dir.join("shot.png")), 0o600);
    mock_json(&["click", "1", "2", "--observe", "screenshot", "--observe-output", &p("after.png")]);
    assert_eq!(mode(&dir.join("after.png")), 0o600);

    mock_json(&["record", &p("rec/run"), "screenshot", "-o", &p("inner.png")]);
    for sub in ["rec", "rec/run", "rec/run/frames", "rec/run/trees"] {
        assert_eq!(mode(&dir.join(sub)), 0o700, "{sub}");
    }
    assert_eq!(mode(&dir.join("rec/run/events.jsonl")), 0o600);
    for f in std::fs::read_dir(dir.join("rec/run/frames")).unwrap() {
        assert_eq!(mode(&f.unwrap().path()), 0o600);
    }
    mock_json(&["report", &p("rec/run"), "--html", "--thumbnails", "-o", &p("report.html")]);
    assert_eq!(mode(&dir.join("report.html")), 0o600);
    mock_json(&["trajectory", "view", &p("rec/run"), "-o", &p("view.html")]);
    assert_eq!(mode(&dir.join("view.html")), 0o600);

    // scrub never writes through a dangling symlink at its output path.
    std::os::unix::fs::symlink(dir.join("elsewhere"), dir.join("dangling")).unwrap();
    let o = mock(&["trajectory", "scrub", &p("rec/run"), &p("dangling"), "--packed"]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    assert!(!dir.join("elsewhere").exists());

    // Nonsense replay speeds are refused; a tiny one does not panic.
    for speed in ["-1", "nan"] {
        assert_eq!(code(&mock(&["replay", &p("rec/run"), "--speed", speed])), 2, "{speed}");
    }
    std::fs::write(dir.join("two.cu"), "click 1 2\nclick 3 4\n").unwrap();
    mock_json(&["record", &p("acts"), "run", &p("two.cu")]);
    std::fs::write(dir.join("checks.txt"), "at end: no errors\n").unwrap();
    let v = mock_json(&["replay", &p("acts"), "--speed", "1e-300", "--check", &p("checks.txt")]);
    assert_eq!(v["result"]["checks_passed"], true, "{v}");
    let _ = std::fs::remove_dir_all(&dir);
}
