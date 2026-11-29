//! A guard against the characteristic wrapper bug of this workspace: an `impl` of one of the
//! five `cu-core` backend traits that does not override a defaulted method, and so silently
//! answers with the default instead of forwarding.
//!
//! 1. The probe's list of defaulted methods must match `cu-core`'s source, so a defaulted
//!    method added to `cu-core` fails here until the probe covers it.
//! 2. Every trait `impl` in the library sources of the platform-independent crates must
//!    define every defaulted method of its trait.
//!
//! Runtime checks that the overrides really forward live next to each wrapper (cu-safety,
//! cu-record, cu-daemon) and use `cu_wait::testing::forwarding::unforwarded`.

use std::path::{Path, PathBuf};

use cu_wait::testing::forwarding::{defaulted_methods_in, missing_overrides, DEFAULTED_METHODS};

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates/").to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The crates whose wrappers this guard covers: the platform-independent library crates.
const LANE: [&str; 7] =
    ["cu-image", "cu-query", "cu-observe", "cu-safety", "cu-record", "cu-daemon", "cu-wait"];

#[test]
fn probe_covers_every_defaulted_method_in_cu_core() {
    let path = crates_dir().join("cu-core/src/traits.rs");
    let Ok(source) = std::fs::read_to_string(&path) else {
        eprintln!("skipping: {} not found (not built inside the workspace)", path.display());
        return;
    };
    let mut in_core = defaulted_methods_in(&source);
    let mut in_probe: Vec<String> = DEFAULTED_METHODS.iter().map(|s| s.to_string()).collect();
    in_core.sort();
    in_probe.sort();
    assert_eq!(
        in_core, in_probe,
        "cu-core's defaulted trait methods changed: update DEFAULTED_METHODS, ForwardingProbe and \
         `unforwarded` in cu-wait/src/testing/forwarding.rs, then override the new method in every \
         wrapper this test lists"
    );
}

#[test]
fn every_wrapper_in_the_lane_overrides_every_defaulted_method() {
    let crates = crates_dir();
    if !crates.join("cu-core/src/traits.rs").exists() {
        eprintln!("skipping: not built inside the workspace");
        return;
    }
    let mut files = Vec::new();
    for name in LANE {
        rust_files(&crates.join(name).join("src"), &mut files);
    }
    assert!(files.len() > 50, "found only {} source files under {}", files.len(), crates.display());
    let mut findings = Vec::new();
    let mut impls = 0;
    for file in &files {
        let source = std::fs::read_to_string(file).unwrap();
        impls += source.matches(" for ").count().min(1);
        for finding in missing_overrides(&source, DEFAULTED_METHODS) {
            findings.push(format!("{}: {finding}", file.strip_prefix(&crates).unwrap_or(file).display()));
        }
    }
    assert!(impls > 0);
    assert!(
        findings.is_empty(),
        "these backend-trait impls fall back to a defaulted method instead of forwarding it:\n  {}",
        findings.join("\n  ")
    );
}
