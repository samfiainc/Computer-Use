//! The `cu` command-line binary at T2: one fresh `cu` process per call, the way a shell script
//! or an agent harness that shells out uses it.
//!
//! Two builds are measured when present, because their startup differs:
//!
//! * **default** (`cargo build -p cu-cli --release`): links the in-process macOS backend;
//! * **thin** (`--no-default-features`): links no Apple frameworks and reaches the machine only
//!   through a daemon (or the mock).
//!
//! Only read-only commands and `--mock` commands are ever run. Children run with
//! `CU_POLICY` / `CU_MOCK` cleared; cases that must not use a daemon pass `--no-daemon` and
//! point `CU_DAEMON_SOCKET` at a path that does not exist, so a daemon the owner happens to run
//! is never touched; daemon cases talk to the suite's own read-only daemon child.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use crate::runner::Outcome;
use crate::schema::Legs;

/// Environment variable naming the default `cu` binary.
pub const CU_ENV: &str = "CU_BENCH_CU";
/// Environment variable naming the thin `cu` binary.
pub const CU_THIN_ENV: &str = "CU_BENCH_CU_THIN";

/// Which `cu` build a case runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Build {
    Default,
    Thin,
}

impl Build {
    pub fn as_str(self) -> &'static str {
        match self {
            Build::Default => "default",
            Build::Thin => "thin",
        }
    }

    /// How to build it into the place [`locate`] looks.
    pub fn build_command(self) -> &'static str {
        match self {
            Build::Default => "CARGO_TARGET_DIR=target/cu-bench cargo build -p cu-cli --release",
            Build::Thin => {
                "cargo build -p cu-cli --release --no-default-features --target-dir target/cu-bench/thin"
            }
        }
    }
}

/// The `cu` binaries found for this run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CuBinaries {
    pub default: Option<PathBuf>,
    pub thin: Option<PathBuf>,
}

impl CuBinaries {
    pub fn get(&self, build: Build) -> Option<&Path> {
        match build {
            Build::Default => self.default.as_deref(),
            Build::Thin => self.thin.as_deref(),
        }
    }
}

#[cfg(unix)]
fn executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn executable(p: &Path) -> bool {
    p.is_file()
}

/// Candidate paths for each build, in order: the explicit path, the environment variable,
/// then next to this executable (`<target>/release/cu` and `<target>/thin/release/cu`, which
/// is where [`Build::build_command`] puts them when `cu-bench` itself was built in `<target>`).
pub fn candidates(build: Build, explicit: Option<&Path>, env: Option<&str>, exe: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = explicit.map(Path::to_path_buf).into_iter().collect();
    v.extend(env.filter(|s| !s.is_empty()).map(PathBuf::from));
    if let Some(dir) = exe.parent() {
        match build {
            Build::Default => v.push(dir.join("cu")),
            // <target>/<profile>/cu-bench → <target>/thin/<profile>/cu
            Build::Thin => {
                if let (Some(profile), Some(target)) = (dir.file_name(), dir.parent()) {
                    v.push(target.join("thin").join(profile).join("cu"));
                }
            }
        }
    }
    v
}

/// Find the `cu` binaries (see [`candidates`]).
pub fn locate(explicit_default: Option<&Path>, explicit_thin: Option<&Path>, exe: &Path) -> CuBinaries {
    let find = |b: Build, explicit: Option<&Path>, var: &str| {
        candidates(b, explicit, std::env::var(var).ok().as_deref(), exe).into_iter().find(|p| executable(p))
    };
    CuBinaries {
        default: find(Build::Default, explicit_default, CU_ENV),
        thin: find(Build::Thin, explicit_thin, CU_THIN_ENV),
    }
}

/// How a CLI case reaches the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// No backend at all (`version`).
    None,
    /// `--mock`: the in-memory mock computer.
    Mock,
    /// In-process system backend, `--no-daemon`.
    InProcess,
    /// The suite's read-only daemon child at this socket.
    Daemon(PathBuf),
}

/// One CLI invocation to time.
#[derive(Debug, Clone, PartialEq)]
pub struct CliCall {
    pub bench: &'static str,
    /// Variant suffix; the full variant is `cli-<suffix>` or `cli-thin-<suffix>`.
    pub suffix: &'static str,
    pub title: &'static str,
    /// Command and arguments after the global flags.
    pub args: &'static [&'static str],
    pub route: Route,
}

/// A daemon socket path that never exists, for cases that must not find one.
pub fn no_daemon_socket() -> PathBuf {
    std::env::temp_dir().join(format!("cu-bench-no-daemon-{}.sock", std::process::id()))
}

/// The argument vector for `call` with `cu` at `cu` (global flags first).
pub fn argv(cu: &Path, call: &CliCall) -> Vec<String> {
    let mut v = vec![cu.display().to_string(), "--json".to_string()];
    match &call.route {
        Route::None => {}
        Route::Mock => v.push("--mock".into()),
        Route::InProcess => v.push("--no-daemon".into()),
        Route::Daemon(sock) => {
            v.push("--daemon".into());
            v.push("--socket".into());
            v.push(sock.display().to_string());
        }
    }
    v.extend(call.args.iter().map(|s| s.to_string()));
    v
}

/// Shell-quoted command line for the report.
pub fn display(argv: &[String]) -> String {
    argv.iter().map(|a| crate::baselines::shell_quote(a)).collect::<Vec<_>>().join(" ")
}

/// Did a `--json` invocation succeed? Exit status 0 and an envelope saying `"ok": true`.
pub fn json_ok(status_ok: bool, stdout: &[u8]) -> Result<(), String> {
    let text = String::from_utf8_lossy(stdout);
    let line = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
    let v: serde_json::Value =
        serde_json::from_str(line).map_err(|_| format!("no JSON envelope on stdout: {:.120}", line))?;
    if status_ok && v.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        Ok(())
    } else {
        Err(v
            .pointer("/error/message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("cu reported failure")
            .to_string())
    }
}

/// Spawn `argv` once with a clean `cu` environment and time spawn → exit (stdout read).
pub fn run_once(argv: &[String], no_daemon_socket: &Path) -> Outcome {
    let Some((program, args)) = argv.split_first() else {
        return Outcome::err("empty argv");
    };
    let start = Instant::now();
    let out = Command::new(program)
        .args(args)
        .env_remove("CU_POLICY")
        .env_remove("CU_MOCK")
        .env("CU_DAEMON_SOCKET", no_daemon_socket)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let elapsed = start.elapsed();
    match out {
        Ok(out) => match json_ok(out.status.success(), &out.stdout) {
            Ok(()) => Outcome {
                bytes: Some(out.stdout.len() as u64),
                legs: Some(Legs { e2e: elapsed.as_nanos() as u64, ..Legs::default() }),
                ..Outcome::ok()
            },
            Err(e) => Outcome::err(e),
        },
        Err(e) => Outcome::err(e),
    }
}

/// The calls measured for a build. `daemon` is the suite's read-only system daemon socket,
/// when one is running. The thin build has no in-process backend, so it gets no such cases.
pub fn calls(build: Build, daemon: Option<&Path>) -> Vec<CliCall> {
    let mut v = vec![
        CliCall {
            bench: "X1",
            suffix: "version",
            title: "`cu version`: process start, argument parsing, output, exit (no backend)",
            args: &["version"],
            route: Route::None,
        },
        CliCall {
            bench: "X1",
            suffix: "click-mock",
            title: "`cu --mock click 100 100`: a click recorded by the mock computer (nothing is posted)",
            args: &["click", "100", "100"],
            route: Route::Mock,
        },
        CliCall {
            bench: "F1",
            suffix: "tree-mock",
            title: "`cu --mock tree`: observe + outline render of the mock computer's tree",
            args: &["tree"],
            route: Route::Mock,
        },
    ];
    if build == Build::Default {
        v.extend([
            CliCall {
                bench: "C1",
                suffix: "displays",
                title: "`cu --no-daemon displays`: build the in-process system backend, list displays",
                args: &["displays"],
                route: Route::InProcess,
            },
            CliCall {
                bench: "P1",
                suffix: "apps",
                title: "`cu --no-daemon apps`: build the in-process system backend, list running apps",
                args: &["apps"],
                route: Route::InProcess,
            },
            CliCall {
                bench: "P1",
                suffix: "windows",
                title: "`cu --no-daemon windows`: build the in-process system backend, list windows",
                args: &["windows"],
                route: Route::InProcess,
            },
        ]);
    }
    if let Some(sock) = daemon {
        v.push(CliCall {
            bench: "P1",
            suffix: "windows-daemon",
            title: "`cu --daemon windows`: connect to a resident read-only daemon, list windows",
            args: &["windows"],
            route: Route::Daemon(sock.to_path_buf()),
        });
    }
    v
}

/// Variant name of a call for a build: `cli-<suffix>` or `cli-thin-<suffix>`.
pub fn variant(build: Build, call: &CliCall) -> String {
    match build {
        Build::Default => format!("cli-{}", call.suffix),
        Build::Thin => format!("cli-thin-{}", call.suffix),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_order_and_thin_layout() {
        let exe = Path::new("/t/cu-bench/release/cu-bench");
        let c = candidates(Build::Default, Some(Path::new("/x/cu")), Some("/env/cu"), exe);
        assert_eq!(c, vec![PathBuf::from("/x/cu"), "/env/cu".into(), "/t/cu-bench/release/cu".into()]);
        let t = candidates(Build::Thin, None, Some(""), exe);
        assert_eq!(t, vec![PathBuf::from("/t/cu-bench/thin/release/cu")]);
        let none = locate(Some(Path::new("/definitely/not/here")), None, Path::new("/nope/release/cu-bench"));
        assert_eq!(none.get(Build::Default), None);
    }

    #[test]
    fn argv_puts_globals_first_and_isolates_daemon() {
        let cu = Path::new("/bin/cu");
        let calls = calls(Build::Default, Some(Path::new("/tmp/d.sock")));
        let names: Vec<_> = calls.iter().map(|c| variant(Build::Default, c)).collect();
        assert!(
            names.contains(&"cli-windows".to_string()) && names.contains(&"cli-windows-daemon".to_string())
        );
        let w = calls.iter().find(|c| c.suffix == "windows").unwrap();
        assert_eq!(argv(cu, w), ["/bin/cu", "--json", "--no-daemon", "windows"]);
        let d = calls.iter().find(|c| c.suffix == "windows-daemon").unwrap();
        assert_eq!(argv(cu, d), ["/bin/cu", "--json", "--daemon", "--socket", "/tmp/d.sock", "windows"]);
        let m = calls.iter().find(|c| c.suffix == "click-mock").unwrap();
        assert_eq!(argv(cu, m), ["/bin/cu", "--json", "--mock", "click", "100", "100"]);
        // The thin build gets no in-process cases.
        let thin = super::calls(Build::Thin, None);
        assert!(thin.iter().all(|c| c.route != Route::InProcess));
        assert_eq!(variant(Build::Thin, &thin[0]), "cli-thin-version");
        // No input command ever runs against a real backend.
        for c in super::calls(Build::Default, Some(Path::new("/s"))) {
            if ["click", "move", "type", "key", "drag", "scroll"].contains(&c.args[0]) {
                assert_eq!(c.route, Route::Mock, "{c:?}");
            }
        }
        assert!(no_daemon_socket().to_string_lossy().contains("no-daemon"));
    }

    #[test]
    fn json_envelope_checks() {
        assert!(json_ok(true, b"{\"ok\":true,\"command\":\"version\"}\n").is_ok());
        let e = json_ok(false, br#"{"ok":false,"error":{"code":"x","message":"denied"}}"#).unwrap_err();
        assert_eq!(e, "denied");
        assert!(json_ok(false, br#"{"ok":true}"#).is_err(), "non-zero exit is a failure");
        assert!(json_ok(true, b"cu 0.1.0").is_err());
        // A child that prints exactly `{"ok":true}\n` (12 bytes).
        let argv: Vec<String> = if cfg!(windows) {
            let file = std::env::temp_dir().join(format!("cu-bench-envelope-{}.json", std::process::id()));
            std::fs::write(&file, "{\"ok\":true}\n").unwrap();
            vec!["cmd.exe".into(), "/d".into(), "/c".into(), "type".into(), file.display().to_string()]
        } else {
            vec!["/bin/sh".into(), "-c".into(), "echo '{\"ok\":true}'".into()]
        };
        let out = run_once(&argv, Path::new("/x"));
        assert!(out.ok && out.bytes == Some(12) && out.legs.unwrap().e2e > 0, "{out:?}");
        assert!(!run_once(&[], Path::new("/x")).ok);
    }
}
