//! The protocol as seen from another language: the stdlib-only Python client in `examples/`
//! talks to an in-process daemon, including a zero-copy read of the shared-memory ring.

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
