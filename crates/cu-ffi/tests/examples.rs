//! Compiles the example programs in `examples/` against the checked-in header and the library
//! cargo just built, then runs them. They only use the mock backend.
//!
//! * C — always, with the system `cc` (also checks the header as strict C11 and as C++).
//! * The same C program through the CMake package in `cmake/` — when `cmake` is installed.
//! * Swift — when `swiftc` is installed.
//! * Go (cgo) — when `go` is installed.
//!
//! A missing optional toolchain skips that test with a note on stderr rather than failing.
//!
//! Unix only: the build lines assume a `cc`-style driver with `-l`/rpath flags. On Windows the
//! library builds (`cu_ffi.dll` + import library) but the examples are not compiled here.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn include_dir() -> PathBuf {
    crate_dir().join("include")
}

/// A scratch directory under cargo's target dir for one test's build products.
fn out_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cu-ffi-examples").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The directory holding the `cu_ffi` dynamic library built alongside this test binary.
fn library_dir() -> PathBuf {
    let dylib = if cfg!(target_os = "macos") {
        "libcu_ffi.dylib"
    } else if cfg!(windows) {
        "cu_ffi.dll"
    } else {
        "libcu_ffi.so"
    };
    // target/<profile>/deps/<test binary> → look in deps/ and in the profile directory.
    let exe = std::env::current_exe().unwrap();
    let deps = exe.parent().unwrap();
    for dir in [deps, deps.parent().unwrap()] {
        if dir.join(dylib).exists() {
            return dir.to_path_buf();
        }
    }
    panic!("{dylib} not found next to {}; cargo should have built the cdylib", exe.display());
}

fn tool(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).map(|dir| dir.join(name)).find(|candidate| candidate.is_file())
}

/// Run a command to completion, returning its stdout; panics with full output on failure.
fn run(command: &mut Command) -> String {
    let output = command.output().unwrap_or_else(|e| panic!("could not start {command:?}: {e}"));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{command:?} failed with {}\n--- stdout ---\n{stdout}\n--- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
}

/// Run a built example with the library directory on the loader path.
fn run_example(binary: &Path) -> String {
    let lib = library_dir();
    let stdout = run(Command::new(binary)
        .env("DYLD_LIBRARY_PATH", &lib)
        .env("LD_LIBRARY_PATH", &lib)
        .env_remove("CU_LIVE_TESTS"));
    assert!(stdout.trim_end().ends_with("ok"), "example did not finish:\n{stdout}");
    stdout
}

fn rpath_flag() -> String {
    format!("-Wl,-rpath,{}", library_dir().display())
}

#[test]
#[cfg(unix)]
fn c_example_builds_and_runs() {
    let binary = out_dir("c").join("example");
    run(Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-pedantic"])
        .arg("-I")
        .arg(include_dir())
        .arg(crate_dir().join("examples/c/example.c"))
        .arg("-L")
        .arg(library_dir())
        .arg("-lcu_ffi")
        .arg(rpath_flag())
        .arg("-o")
        .arg(&binary));
    let stdout = run_example(&binary);
    assert!(stdout.contains("[2] button \"OK\""), "{stdout}");
    assert!(stdout.contains("expected failure: [stale_element]"), "{stdout}");
    assert!(stdout.contains("12 input events recorded"), "{stdout}");
}

/// The panic self-test and the step / annotate / cancel flow, as strict C11 against the
/// library built alongside this test (test profiles unwind, like an installed library).
#[test]
#[cfg(unix)]
fn c_selftest_contains_a_panic_and_runs_a_step() {
    let binary = out_dir("c").join("selftest");
    run(Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-pedantic"])
        .arg("-I")
        .arg(include_dir())
        .arg(crate_dir().join("examples/c/selftest.c"))
        .arg("-L")
        .arg(library_dir())
        .arg("-lcu_ffi")
        .arg(rpath_flag())
        .arg("-o")
        .arg(&binary));
    // The library prints the panic message to stderr (Rust's default hook); only stdout is checked.
    let stdout = run_example(&binary);
    assert!(stdout.contains("panic strategy: unwind"), "{stdout}");
    assert!(stdout.contains("contained: internal panic: cu_selftest_panic"), "{stdout}");
    assert!(stdout.contains("with marks"), "{stdout}");
}

#[test]
#[cfg(unix)]
fn header_is_valid_cxx() {
    let Some(cxx) = tool("c++") else {
        eprintln!("skipping: no c++ compiler on PATH");
        return;
    };
    let source = out_dir("cxx").join("include_header.cpp");
    std::fs::write(
        &source,
        "#include \"computer_use.h\"\n\
         static_assert(CU_ABI_VERSION >= 1, \"abi\");\n\
         int main() { cu_buffer_t b{}; cu_buffer_free(&b); return cu_abi_version() == CU_ABI_VERSION ? 0 : 1; }\n",
    )
    .unwrap();
    run(Command::new(cxx)
        .args(["-std=c++17", "-Wall", "-Wextra", "-Werror", "-fsyntax-only"])
        .arg("-I")
        .arg(include_dir())
        .arg(&source));
}

#[test]
#[cfg(unix)]
fn swift_example_builds_and_runs() {
    let Some(swiftc) = tool("swiftc") else {
        eprintln!("skipping: swiftc is not installed");
        return;
    };
    let out = out_dir("swift");
    let binary = out.join("example");
    run(Command::new(swiftc)
        .arg("-I")
        .arg(include_dir())
        .arg("-L")
        .arg(library_dir())
        .arg("-lcu_ffi")
        .args(["-Xlinker", "-rpath", "-Xlinker"])
        .arg(library_dir())
        .arg("-module-cache-path")
        .arg(out.join("module-cache"))
        .arg(crate_dir().join("examples/swift/main.swift"))
        .arg("-o")
        .arg(&binary));
    let stdout = run_example(&binary);
    assert!(stdout.contains("OK button mock:ok at (340.0, 415.0)"), "{stdout}");
    assert!(stdout.contains("expected failure: [stale_element]"), "{stdout}");
}

#[test]
#[cfg(unix)]
fn go_example_builds_and_runs() {
    let Some(go) = tool("go") else {
        eprintln!("skipping: go is not installed");
        return;
    };
    let out = out_dir("go");
    let binary = out.join("example");
    run(Command::new(go)
        .current_dir(crate_dir().join("examples/go"))
        .args(["build", "-o"])
        .arg(&binary)
        .arg(".")
        .env("CGO_ENABLED", "1")
        .env("CGO_CFLAGS", format!("-I{}", include_dir().display()))
        .env("CGO_LDFLAGS", format!("-L{} -lcu_ffi {}", library_dir().display(), rpath_flag()))
        // Keep every build product under target/, and never reach for the network.
        .env("GOCACHE", out.join("cache"))
        .env("GOFLAGS", "-mod=mod")
        .env("GOPROXY", "off")
        .env("GOTOOLCHAIN", "local"));
    let stdout = run_example(&binary);
    assert!(stdout.contains("[2] button \"OK\""), "{stdout}");
    assert!(stdout.contains("expected failure: [stale_element]"), "{stdout}");
}

#[test]
#[cfg(unix)]
fn cmake_package_finds_the_library() {
    let Some(cmake) = tool("cmake") else {
        eprintln!("skipping: cmake is not installed");
        return;
    };
    let build = out_dir("cmake");
    // A CMake cache remembers absolute paths; start clean so a moved checkout cannot break it.
    let _ = std::fs::remove_dir_all(&build);
    run(Command::new(&cmake)
        .arg("-S")
        .arg(crate_dir().join("cmake/example"))
        .arg("-B")
        .arg(&build)
        .arg(format!("-DComputerUse_DIR={}", crate_dir().join("cmake").display()))
        .arg(format!("-DComputerUse_LIBRARY_DIR={}", library_dir().display()))
        .arg("-DCMAKE_BUILD_TYPE=Debug"));
    run(Command::new(&cmake).arg("--build").arg(&build));
    run_example(&build.join("example"));
}
