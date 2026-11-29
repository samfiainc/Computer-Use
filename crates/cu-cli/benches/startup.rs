//! What a caller of `cu` pays: a process start per one-shot command, or one JSON line per step
//! in a session. Everything runs on the mock computer (`--mock`), so nothing touches the machine.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use criterion::{criterion_group, criterion_main, Criterion};

const BIN: &str = env!("CARGO_BIN_EXE_cu");

fn cu() -> Command {
    let mut c = Command::new(BIN);
    c.env_remove("CU_POLICY")
        .env("CU_DAEMON_SOCKET", "/nonexistent/cu-bench/daemon.sock")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    c
}

fn one_shot(c: &mut Criterion) {
    let mut g = c.benchmark_group("one_shot");
    g.bench_function("version", |b| b.iter(|| cu().arg("--version").output().unwrap()));
    g.bench_function("parse_error", |b| b.iter(|| cu().args(["move", "1"]).output().unwrap()));
    g.bench_function("mock_click", |b| b.iter(|| cu().args(["--mock", "click", "1", "2"]).output().unwrap()));
    g.bench_function("mock_tree", |b| b.iter(|| cu().args(["--mock", "tree"]).output().unwrap()));
    g.finish();
}

fn session(c: &mut Criterion) {
    let mut child = cu().args(["--mock", "session"]).stdin(Stdio::piped()).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    let mut ask = |step: &str| {
        stdin.write_all(step.as_bytes()).unwrap();
        stdin.flush().unwrap();
        line.clear();
        stdout.read_line(&mut line).unwrap();
        assert!(line.contains("\"ok\":true"), "{line}");
    };
    let mut g = c.benchmark_group("session_step");
    g.bench_function("command_line_move", |b| b.iter(|| ask("move 1 2\n")));
    g.bench_function("action_json_move", |b| {
        b.iter(|| ask("{\"type\":\"mouse_move\",\"to\":{\"x\":1,\"y\":2}}\n"))
    });
    g.bench_function("tree_compact", |b| b.iter(|| ask("tree --format compact\n")));
    g.finish();
    drop(stdin);
    let _ = child.wait();
}

criterion_group!(benches, one_shot, session);
criterion_main!(benches);
