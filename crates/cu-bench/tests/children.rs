//! End-to-end checks of the child processes the suite spawns (mock backends only: nothing here
//! touches the real machine).

use std::path::Path;

use cu_bench::child::{cold_outcome, spawn_once_outcome, BackendKind, DaemonChild, McpChild};
use serde_json::json;

fn exe() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_cu-bench"))
}

#[test]
fn once_child_reports_cold_and_spawn_times() {
    let cold = cold_outcome(exe(), "noop");
    assert!(cold.ok, "{cold:?}");
    let spawn = spawn_once_outcome(exe(), "observe-mock");
    assert!(spawn.ok, "{spawn:?}");
    assert!(spawn.tokens.unwrap() > 0);
    // Spawn-per-call includes process start, so it is slower than the in-child first call.
    assert!(spawn.legs.unwrap().e2e > cold.legs.unwrap().e2e);
    assert!(!spawn_once_outcome(exe(), "no-such-op").ok);
}

#[test]
fn daemon_child_round_trips_on_the_mock() {
    let d = DaemonChild::spawn(exe(), BackendKind::Mock).expect("daemon starts");
    assert!(d.client.ping().is_ok());
    let b = d.backend();
    let f = b.screenshot().expect("capture through shm");
    assert_eq!((f.width, f.height), (2560, 1600));
    b.perform(&cu_core::Action::click(cu_core::Point::new(1.0, 2.0))).expect("mock click");
}

#[test]
fn mcp_child_handshakes_and_calls_tools() {
    let mut m = McpChild::spawn(exe(), BackendKind::Mock).expect("mcp starts");
    let tools = m.request("tools/list", json!({})).unwrap();
    let names: Vec<&str> =
        tools["tools"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"click") && names.contains(&"screenshot"), "{names:?}");
    m.call_tool("click", json!({"x": 10, "y": 10})).unwrap();
    assert!(m.last_response_len() > 10);
    assert!(m.request("ping", json!({})).is_ok());
}

#[test]
fn compare_cli_exit_codes() {
    use std::process::Command;
    let dir = std::env::temp_dir().join(format!("cu-bench-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mk = |name: &str, base: u64| {
        let key = cu_bench::schema::Key::new(
            "X1",
            "noop",
            "cu",
            cu_bench::schema::Tier::T0,
            cu_bench::schema::Mode::Warm,
        );
        let samples: Vec<_> =
            (0..200).map(|i| cu_bench::schema::Sample::ok(&key, i, base + (i % 7) * base / 100)).collect();
        let results = vec![cu_bench::runner::CaseResult { key, meta: Default::default(), samples }];
        let summary = cu_bench::results::summarize(name, &results, Vec::new(), 200);
        let d = dir.join(name);
        cu_bench::results::write_dir(&d, &Default::default(), &results, &summary).unwrap();
        d
    };
    let a = mk("a", 100_000);
    let b = mk("b", 200_000);
    let same = Command::new(exe()).args(["compare"]).arg(&a).arg(&a).output().unwrap();
    assert_eq!(same.status.code(), Some(0), "{}", String::from_utf8_lossy(&same.stderr));
    let worse = Command::new(exe()).args(["compare"]).arg(&a).arg(&b).output().unwrap();
    assert_eq!(worse.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&worse.stdout).contains("REGRESSED"));
    let report = Command::new(exe()).arg("report").arg(&a).status().unwrap();
    assert!(report.success());
    assert!(a.join("REPORT.md").exists() && a.join("report.html").exists());
    let live = Command::new(exe()).arg("live").env_remove("CU_LIVE_TESTS").output().unwrap();
    assert_eq!(live.status.code(), Some(1));
    if cfg!(unix) {
        // The live command refuses without the flag and the environment variable.
        assert!(String::from_utf8_lossy(&live.stderr).contains("--live"));
        let live = Command::new(exe()).args(["live", "--live"]).env_remove("CU_LIVE_TESTS").output().unwrap();
        assert!(String::from_utf8_lossy(&live.stderr).contains("CU_LIVE_TESTS=1"));
    } else {
        // The live scenarios drive the macOS fixture app; elsewhere the command says so.
        assert!(String::from_utf8_lossy(&live.stderr).contains("not available on this OS"));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
