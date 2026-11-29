//! The protocol as seen from another language: the stdlib-only Python client in `examples/`
//! talks to an in-process daemon, including a zero-copy read of the shared-memory ring.
#![cfg(unix)]

mod common;

use std::process::Command;

use common::Daemon;
use cu_core::mock::InputEvent;
use cu_core::{CaptureOptions, ScreenCapture};

fn python() -> Option<&'static str> {
    ["python3", "/usr/bin/python3"]
        .into_iter()
        .find(|exe| Command::new(exe).arg("--version").output().is_ok_and(|o| o.status.success()))
}

#[test]
fn python_client_drives_the_daemon() {
    let Some(python) = python() else {
        eprintln!("skipping: no python3 on this machine");
        return;
    };
    let daemon = Daemon::start();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/client.py");
    let output = Command::new(python).arg(script).arg(&daemon.path).output().unwrap();
    assert!(output.status.success(), "client.py failed:\n{}", String::from_utf8_lossy(&output.stderr));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert_eq!(report["hello"]["type"], "hello_ok");
    assert_eq!(report["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(report["cursor"], serde_json::json!({"x": 640.0, "y": 400.0}));
    assert_eq!(report["displays"], 1);
    assert_eq!(report["tree_root"], "AXApplication");
    assert_eq!(report["windows"], serde_json::json!(["Mock Window"]));
    assert_eq!(report["error_code"], "stale_element");
    assert_eq!(report["pipelined"], serde_json::json!(["point", "point", "point"]));

    // The pixels Python read out of shared memory are the pixels the backend captured.
    let frame = daemon.mock.capture(&CaptureOptions::default()).unwrap();
    let checksum = frame.data.iter().step_by(4099).map(|&b| u64::from(b)).sum::<u64>() & 0xFFFF_FFFF;
    assert_eq!(report["frame"]["size"], serde_json::json!([2560, 1600]));
    assert_eq!(report["frame"]["transport"], "shm");
    assert_eq!(report["frame"]["bytes"], frame.data.len());
    assert_eq!(report["frame"]["first_pixel_bgra"], serde_json::json!(frame.data[..4]));
    assert_eq!(report["frame"]["checksum"], checksum);
    assert_eq!(daemon.mock.take_events(), Vec::<InputEvent>::new(), "the tour only observes");
}

/// A daemon for the reference clients' self-tests: mock backend, TCP with a token, and the
/// kill switch releasable over the wire (the self-tests engage and release it).
fn selftest_daemon() -> (Daemon, u16, &'static str) {
    let token = "reference-client-token";
    let daemon = Daemon::with(|c| {
        c.allow_client_kill_release = true;
        c.tcp = Some(cu_daemon::TcpConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            token: token.into(),
            allow_non_loopback: false,
        });
    });
    let port = daemon.handle().tcp_addr().unwrap().port();
    (daemon, port, token)
}

fn run_json(mut command: Command, what: &str) -> serde_json::Value {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{what} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!("{what} printed no JSON ({e}): {}", String::from_utf8_lossy(&output.stdout))
    })
}

fn runtime(exe: &str, arg: &str) -> bool {
    Command::new(exe).arg(arg).output().is_ok_and(|o| o.status.success())
}

#[test]
fn python_client_covers_the_whole_protocol() {
    let Some(python) = python() else {
        eprintln!("skipping: no python3 on this machine");
        return;
    };
    let (daemon, port, token) = selftest_daemon();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/client.py");
    let mut command = Command::new(python);
    command.arg(script).arg("--selftest").arg(&daemon.path).arg(port.to_string()).arg(token);
    let r = run_json(command, "client.py --selftest");

    assert!(r["capabilities"].as_array().unwrap().iter().any(|c| c == "act_and_observe"), "{r}");
    assert_eq!(r["methods_known"], true, "the daemon has methods client.py does not know: {r}");
    let o = &r["observed"];
    assert_eq!(o["frontmost_app"], "MockApp");
    assert_eq!(o["element"], "OK");
    assert_eq!(o["element_pid"], serde_json::Value::Null, "the mock cannot tell");
    assert_eq!(o["focused_element"], "not_found");
    assert_eq!(r["focused_after"], "Sam");
    assert_eq!(r["launch"], 4242);
    assert_eq!(r["hide"], "unsupported");
    assert_eq!(r["batch"]["completed"], 1);
    assert_eq!(r["batch"]["aborted"], "error");
    assert_eq!(r["observe"], serde_json::json!({"completed": 1, "met": true, "pixels": 2560 * 1600 * 4}));
    assert_eq!((r["shm"].as_bool(), r["inline_equal"].as_bool()), (Some(true), Some(true)));
    assert_eq!(r["metadata_only"], "none");
    for key in ["ocr_capture", "ocr_frame_id", "ocr_upload"] {
        assert_eq!(r[key], serde_json::json!(["OK"]), "{key}");
    }
    assert_eq!(r["invalid_request"], "invalid_request");
    assert_eq!(r["cancelled"], serde_json::json!(["cancelled", true]));
    assert_eq!(r["pipelined"], serde_json::json!(["pong", "point"]));
    assert_eq!(r["first_event"], serde_json::json!(["focus_changed", true, 1]));
    assert_eq!(r["kill_event"], serde_json::json!({"engaged": true, "reason": "selftest"}));
    assert_eq!(r["blocked"], "blocked");
    assert_eq!(r["frame_event"], serde_json::json!(["frame", true, 2560 * 1600 * 4]));
    assert_eq!(r["tcp"], serde_json::json!([false, true, 2560 * 1600 * 4]));
    assert_eq!(r["tcp_bad_token"], "unauthorized");
    let events = daemon.mock.take_events();
    assert!(events.contains(&InputEvent::TypeText("hi".into())), "{events:?}");
}

#[test]
fn node_client_drives_the_daemon() {
    if !runtime("node", "--version") {
        eprintln!("skipping: node is not installed (the TypeScript client is unexecuted here)");
        return;
    }
    let (daemon, port, token) = selftest_daemon();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/client.ts");
    let mut command = Command::new("node");
    command.arg(script).arg("--selftest").arg(&daemon.path).arg(port.to_string()).arg(token);
    let r = run_json(command, "node client.ts --selftest");
    assert_eq!(r["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!((r["cursor"]["x"].as_f64(), r["cursor"]["y"].as_f64()), (Some(640.0), Some(400.0)));
    assert_eq!(r["tree"], "MockApp");
    assert_eq!(r["batch"], 1);
    assert_eq!(r["frame"], serde_json::json!([2560, 1600, 2560 * 1600 * 4, [0, 0, 0, 255]]));
    assert_eq!(r["observe"], serde_json::json!([1, true, 2560 * 1600 * 4]));
    assert_eq!(
        (r["ocr"].clone(), r["ocr_upload"].clone()),
        (serde_json::json!(["OK"]), serde_json::json!(["OK"]))
    );
    assert_eq!(r["error"], "stale_element");
    assert_eq!(r["pipelined"], serde_json::json!(["pong", "invalid_request", "point"]));
    assert_eq!(r["cancelled"], serde_json::json!(["cancelled", true]));
    assert_eq!(r["event"], serde_json::json!(["focus_changed", true, 1]));
    assert_eq!(r["tcp"], serde_json::json!([false, 2560 * 1600 * 4]));
    assert_eq!(r["tcp_bad_token"], "unauthorized");
    assert!(daemon.mock.take_events().contains(&InputEvent::TypeText("from node".into())));
}

#[test]
fn go_client_drives_the_daemon() {
    if !runtime("go", "version") {
        eprintln!("skipping: go is not installed (the Go client is unexecuted here)");
        return;
    }
    let (daemon, port, token) = selftest_daemon();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/client.go");
    // Keep Go's build cache inside the target directory and never download a toolchain.
    let cache = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("go-cache");
    let mut command = Command::new("go");
    command
        .env("GOCACHE", &cache)
        .env("GOTOOLCHAIN", "local")
        .env("GOFLAGS", "-mod=mod")
        .arg("run")
        .arg(script)
        .arg("--selftest")
        .arg(&daemon.path)
        .arg(port.to_string())
        .arg(token);
    let r = run_json(command, "go run client.go --selftest");
    assert_eq!(r["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!((r["cursor"]["x"].as_f64(), r["cursor"]["y"].as_f64()), (Some(640.0), Some(400.0)));
    assert_eq!(r["element_pid"], serde_json::Value::Null);
    assert_eq!(r["batch"], 1);
    assert_eq!(r["frame"][2], 2560 * 1600 * 4);
    assert_eq!(r["ocr"], "OK");
    assert_eq!(
        (r["error"].as_str(), r["invalid_request"].as_str()),
        (Some("stale_element"), Some("invalid_request"))
    );
    assert_eq!(r["pipelined"], 50);
    assert_eq!(r["cancelled"], serde_json::json!(["cancelled", true]));
    assert_eq!(r["event"], serde_json::json!(["focus_changed", true]));
    assert_eq!(r["tcp"], serde_json::json!([false, 2560 * 1600 * 4]));
    assert_eq!(r["tcp_bad_token"], "unauthorized");
    assert!(daemon.mock.take_events().contains(&InputEvent::TypeText("from go".into())));
}
