//! `replay` treats a trajectory file as untrusted: without a terminal to ask, it refuses unless
//! `--yes` is given; `--dry-run` never asks. Everything runs on the mock computer, with stdin
//! not a terminal, and writes only under a private temp dir.

mod common;

use std::io::Write;
use std::process::Stdio;

use common::*;

/// A trajectory that opens a URL, launches and quits an app and clicks.
fn risky_trajectory(dir: &std::path::Path) -> String {
    // A bare `quit` line ends a script, so the quit step is written as a JSON array.
    let steps = "open https://example.com/x\nlaunch MockApp\nclick 1 2\n[\"quit\", \"MockApp\"]\n";
    let script = write(dir, "risky.cu", steps);
    let traj = dir.join("risky");
    let v = mock_json(&["record", traj.to_str().unwrap(), "run", script.to_str().unwrap()]);
    assert_eq!(v["result"]["result"]["ran"], 4, "{v}");
    traj.to_str().unwrap().to_string()
}

#[test]
fn refuses_without_yes_when_stdin_is_not_a_terminal() {
    let dir = temp_dir("gate-refuse");
    let t = risky_trajectory(&dir);

    let o = mock(&["replay", &t, "--speed", "0"]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    let err = stderr(&o);
    for needle in [
        "replay needs confirmation",
        "--yes",
        "--dry-run",
        "launches or quits apps",
        "\"https://example.com/x\"",
        "launches 1 app(s):\n    \"MockApp\"",
        "pid 4242 (was \"MockApp\")",
        "1 pointer",
    ] {
        assert!(err.contains(needle), "missing {needle:?} in:\n{err}");
    }
    assert!(!err.contains("Replay these actions?"), "asked without a terminal:\n{err}");
    assert!(stdout(&o).is_empty(), "{}", stdout(&o));

    // Nothing reached the (mock) machine: the backend was never built.
    let v = json_of(&mock(&["--json", "replay", &t, "--speed", "0"]));
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["code"], "invalid_argument");
    assert!(v.get("mock_events").is_none(), "{v}");

    // An input-only trajectory needs consent too, but is not called risky.
    let clicks = write(&dir, "clicks.cu", "click 1 2\ntype hi\n");
    let plain = dir.join("plain");
    mock_json(&["record", "--keep-text", plain.to_str().unwrap(), "run", clicks.to_str().unwrap()]);
    let o = mock(&["replay", plain.to_str().unwrap(), "--speed", "0"]);
    assert_eq!(code(&o), 2);
    assert!(stderr(&o).contains("1 pointer, 1 keyboard"), "{}", stderr(&o));
    assert!(!stderr(&o).contains("launches or quits"), "{}", stderr(&o));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn yes_replays_and_reports_the_plan() {
    let dir = temp_dir("gate-yes");
    let t = risky_trajectory(&dir);
    for flag in ["--yes", "-y"] {
        let v = mock_json(&["replay", &t, flag, "--speed", "0"]);
        assert_eq!(v["result"]["completed"], true, "{v}");
        let ev = events(&v);
        assert!(ev.contains("Open(\"https://example.com/x\")"), "{ev}");
        assert!(ev.contains("Launch(\"MockApp\")") && ev.contains("Quit(4242)"), "{ev}");
        let plan = &v["result"]["plan"];
        assert_eq!(plan["risky"], true, "{plan}");
        assert_eq!(plan["opens"], serde_json::json!(["https://example.com/x"]));
        assert_eq!(plan["launches"], serde_json::json!(["MockApp"]));
        assert_eq!(plan["quits"][0]["pid"], 4242);
        assert_eq!(plan["quits"][0]["recorded_name"], "MockApp");
        assert_eq!(plan["pointer"], 1);
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn dry_run_never_asks_and_shows_the_plan() {
    let dir = temp_dir("gate-dry");
    let t = risky_trajectory(&dir);

    let v = mock_json(&["--dry-run", "replay", &t, "--speed", "0"]);
    assert_eq!(v["result"]["plan"]["risky"], true, "{v}");
    let ev = events(&v);
    assert!(!ev.contains("Open(") && !ev.contains("Launch(") && !ev.contains("Quit("), "{ev}");

    let o = mock(&["--dry-run", "replay", &t, "--speed", "0"]);
    assert_eq!(code(&o), 0, "{}", stderr(&o));
    assert!(!stderr(&o).contains("Replay these actions?"), "{}", stderr(&o));
    let out = stdout(&o);
    assert!(out.starts_with("replay of "), "{out}");
    assert!(out.contains("\"https://example.com/x\"") && out.contains("\"MockApp\""), "{out}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn replay_steps_in_scripts_and_sessions_are_gated_too() {
    let dir = temp_dir("gate-script");
    let t = risky_trajectory(&dir);

    let script = write(&dir, "replay.cu", &format!("replay '{t}' --speed 0\n"));
    let o = mock(&["run", script.to_str().unwrap()]);
    assert_eq!(code(&o), 2, "{}", stderr(&o));
    assert!(stderr(&o).contains("replay needs confirmation"), "{}", stderr(&o));

    let script = write(&dir, "replay-yes.cu", &format!("replay '{t}' --speed 0 --yes\n"));
    let v = mock_json(&["run", script.to_str().unwrap()]);
    assert_eq!(v["result"]["failed"], 0, "{v}");

    // A session's steps arrive on stdin, which is a pipe here: refused, the session goes on.
    let mut child = command()
        .args(["--mock", "run", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "replay '{t}' --speed 0").unwrap();
    writeln!(stdin, "replay '{t}' --speed 0 -y").unwrap();
    drop(stdin);
    let o = child.wait_with_output().unwrap();
    let answers: Vec<serde_json::Value> =
        stdout(&o).lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(answers.len(), 2, "{}", stdout(&o));
    assert_eq!(answers[0]["ok"], false, "{}", answers[0]);
    assert_eq!(answers[0]["error"]["code"], "invalid_argument");
    assert_eq!(answers[1]["ok"], true, "{}", answers[1]);
    let _ = std::fs::remove_dir_all(dir);
}

/// On a terminal the summary and the question appear and the answer decides. `script(1)`
/// provides the pseudo-terminal; the computer is still the mock.
#[cfg(target_os = "macos")]
#[test]
fn a_terminal_is_asked_and_the_answer_decides() {
    use std::io::Read;

    let dir = temp_dir("gate-tty");
    let t = risky_trajectory(&dir);
    for (answer, allowed) in [("y\n", true), ("yes\n", true), ("n\n", false), ("\n", false)] {
        let mut child = std::process::Command::new("/usr/bin/script")
            .args(["-q", "/dev/null", BIN, "--mock", "--json", "replay", &t, "--speed", "0"])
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
        while !seen.contains("Replay these actions? [y/N]") {
            let n = stdout.read(&mut buf).unwrap();
            assert!(n > 0, "no prompt; output so far: {seen}");
            seen.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        assert!(seen.contains("\"https://example.com/x\"") && seen.contains("pid 4242"), "{seen}");
        stdin.write_all(answer.as_bytes()).unwrap();
        stdin.flush().unwrap();
        let mut rest = String::new();
        stdout.read_to_string(&mut rest).unwrap();
        drop(stdin);
        let status = child.wait().unwrap();
        assert_eq!(status.success(), allowed, "answer {answer:?}: {rest}");
        assert_eq!(
            rest.contains("\"ok\":true") && rest.contains("Open(\\\"https://example.com/x\\\")"),
            allowed,
            "{rest}"
        );
        assert_eq!(rest.contains("\"code\":\"cancelled\""), !allowed, "{rest}");
    }
    let _ = std::fs::remove_dir_all(dir);
}
