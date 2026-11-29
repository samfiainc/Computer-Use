//! Hostile-input sweep with the workspace's shared deterministic mutator, complementing
//! `hostile.rs` (which fuzzes whole trajectories with this crate's own mutator): frame codecs
//! fed blobs directly, JSON action scripts, the assertion language, OSWorld imports, and
//! packed / directory trajectories. Every case must error or succeed without a panic (the
//! release profile aborts), a hang, or an outsized allocation. Raise `CU_FUZZ_ITERS` for a
//! longer run.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use common::{plain, record, scratch};
use cu_core::{mock::MockComputer, PixelFormat, Rect};
use cu_record::osworld::{export_osworld, import_osworld, OsWorldOptions};
use cu_record::{Assertions, Codecs, Script, ScriptOptions, Sink, Trajectory};
use cu_wait::testing::fuzz::{fuzz, nested, FuzzConfig, PeakAlloc};

#[global_allocator]
static A: PeakAlloc = PeakAlloc;

/// Pixel budget for fuzzed decodes: mutated headers may claim at most this many pixels.
const MAX_PIXELS: u64 = 1 << 20;

fn config(name: &str) -> FuzzConfig {
    FuzzConfig::new(name).iterations(1_000).max_alloc(24 << 20).max_case_time(Duration::from_secs(3))
}

fn codecs() -> Codecs {
    let mut codecs = Codecs::default();
    #[cfg(feature = "image-codecs")]
    for codec in
        [cu_record::ImageEncoder::png(), cu_record::ImageEncoder::qoi(), cu_record::ImageEncoder::webp()]
    {
        codecs.register(Arc::new(codec.single_threaded()));
    }
    codecs.set_max_pixels(MAX_PIXELS);
    codecs
}

#[test]
fn frame_codecs_survive_mutated_blobs() {
    let codecs = codecs();
    let frames = [
        MockComputer::test_pattern(1, 1, Rect::new(0.0, 0.0, 1.0, 1.0)),
        MockComputer::test_pattern(37, 11, MockComputer::DISPLAY),
        MockComputer::test_pattern(64, 64, MockComputer::DISPLAY),
    ];
    let names: Vec<String> = codecs.all().map(|c| c.name().to_string()).collect();
    assert!(names.len() >= 2);
    for name in &names {
        let codec = codecs.get(name).unwrap().clone();
        let corpus: Vec<Vec<u8>> = frames
            .iter()
            .map(|f| {
                let mut out = Vec::new();
                codec.encode(f, &mut out).unwrap();
                out
            })
            .collect();
        fuzz(&config(&format!("codec {name}")), &corpus, |bytes| {
            if let Ok(img) = codecs.decode_checked(name, bytes, None, PixelFormat::Bgra8) {
                assert!(u64::from(img.width) * u64::from(img.height) <= MAX_PIXELS);
                assert_eq!(img.data.len() as u64, u64::from(img.width) * u64::from(img.height) * 4);
            }
            let _ = codecs.decode_checked(name, bytes, Some((37, 11)), PixelFormat::Rgba8);
            let _ = codec.dimensions(bytes);
        });
    }
}

/// Regression: the `webp` codec cannot read its dimensions from the header, so the pixel
/// limit used to be checked only after decoding — a 30-byte blob claiming 16383x16383 made
/// the reader allocate a gigabyte. The limit now reaches the decoder itself.
#[cfg(feature = "image-codecs")]
#[test]
fn webp_blobs_claiming_huge_sizes_are_refused_before_allocating() {
    let bits: u32 = 16_382 | (16_382 << 14) | (1 << 28);
    let mut blob = b"RIFF\0\0\0\0WEBPVP8L".to_vec();
    blob.extend_from_slice(&64u32.to_le_bytes());
    blob.push(0x2f);
    blob.extend_from_slice(&bits.to_le_bytes());
    blob.extend_from_slice(&[0u8; 59]);
    let riff_len = (blob.len() - 8) as u32;
    blob[4..8].copy_from_slice(&riff_len.to_le_bytes());
    // The header really does claim 16383x16383 (so the old path would have allocated 1 GiB).
    let claim = cu_image::decode::decode_with_limit(&blob, 1).unwrap_err().to_string();
    assert!(claim.contains("16383x16383"), "{claim}");
    let codecs = codecs();
    let (result, stats) =
        PeakAlloc::measure(|| codecs.decode_checked("webp", &blob, None, PixelFormat::Bgra8));
    assert!(result.is_err());
    assert!(stats.largest < 1 << 20, "allocated {} bytes", stats.largest);
}

fn recorded() -> Trajectory {
    record(Sink::Memory, plain()).1.expect("in-memory trajectory")
}

#[test]
fn json_scripts_survive_mutation() {
    let t = recorded();
    let script = t.to_script(&ScriptOptions { include_failed: true, ..ScriptOptions::default() });
    // Whole script, plus every step as a one-step script: small files keep more mutants valid.
    let mut corpus: Vec<Vec<u8>> = script
        .steps
        .iter()
        .map(|step| {
            Script { version: 1, title: Some("t".into()), steps: vec![step.clone()] }.to_json().into_bytes()
        })
        .collect();
    corpus.extend([
        script.to_json().into_bytes(),
        br#"{"version":1,"steps":[{"delay_ms":5,"action":{"type":"wait","ms":1}},{"app":{"open":{"target":"x"}}}]}"#
            .to_vec(),
    ]);
    assert!(Script::from_json(&script.to_json()).is_ok());
    let mut loaded = 0;
    let n = fuzz(&config("Script::from_json").iterations(2_000), &corpus, |bytes| {
        let Ok(script) = Script::from_json(&String::from_utf8_lossy(bytes)) else { return };
        loaded += 1;
        // Generated Rust must stay one statement or comment per line, whatever the strings
        // and comments in the file say: nothing in a script may inject code.
        let rust = script.to_rust("replay");
        for line in rust.lines() {
            let l = line.trim_start();
            let indent = line.len() - l.len();
            let ok = (indent == 0 && (l.starts_with("//") || l.starts_with("#[") || l.starts_with("use ")))
                || (indent == 0 && (l.starts_with("pub fn replay(") || l == "}" || l.is_empty()))
                || (indent == 4
                    && (l.starts_with("// ")
                        || l == "//"
                        || l.starts_with("backend.")
                        || l.starts_with("std::thread::sleep(")
                        || l == "Ok(())"));
            assert!(ok, "unexpected generated line {line:?}");
        }
        let _ = Script::from_json(&script.to_json()).unwrap();
    });
    assert!(loaded * 100 >= n, "only {loaded} of {n} mutated scripts loaded");
}

/// Scripts whose strings and comments are built to break out of the generated Rust.
#[test]
fn hostile_script_strings_cannot_inject_code() {
    use cu_core::{Action, ElementId};
    use cu_record::{AppOp, ScriptOp, ScriptStep};
    const NASTY: &[&str] = &[
        "\"); std::process::exit(1); (\"",
        "a\nb\r\nc\rd",
        "*/ fn evil() {} /*",
        "\u{2028}line\u{2029}sep\u{85}nel",
        "/ doc",
        "! inner",
        "\\\"\\",
        "\0\u{7f}\u{feff}",
        "} fn x() {",
        "admin\u{202e}\u{2066} // }\u{2069}\u{2066}",
    ];
    for (i, nasty) in NASTY.iter().enumerate() {
        let steps = vec![
            ScriptStep {
                delay_ms: 0,
                op: ScriptOp::Action(Action::type_text(*nasty)),
                comment: Some(nasty.to_string()),
            },
            ScriptStep {
                delay_ms: 1,
                op: ScriptOp::Action(Action::SetValue {
                    element: ElementId::new(*nasty),
                    value: nasty.to_string(),
                }),
                comment: None,
            },
            ScriptStep {
                delay_ms: 0,
                op: ScriptOp::App(AppOp::Open { target: nasty.to_string() }),
                comment: None,
            },
            ScriptStep {
                delay_ms: 0,
                op: ScriptOp::App(AppOp::Launch { app: nasty.to_string() }),
                comment: None,
            },
        ];
        let script = Script { version: 1, title: Some(nasty.to_string()), steps };
        let rust = script.to_rust("replay");
        let statements = rust.lines().filter(|l| l.starts_with("    backend.")).count();
        assert_eq!(statements, 4, "case {i}: {rust}");
        assert!(
            !rust.contains("fn evil") || rust.lines().all(|l| !l.trim_start().starts_with("fn evil")),
            "{rust}"
        );
        // No raw control, line-separator or bidi character survives into the source, where it
        // could make the code read differently than it compiles (rustc also rejects bidi
        // controls in comments).
        let raw =
            |c: char| c != '\n' && !matches!(c, '\\' | '"' | '\'') && c.escape_debug().next() == Some('\\');
        assert!(!rust.chars().any(raw), "case {i}: raw control characters in output: {rust:?}");
    }
}

#[test]
fn assertion_language_survives_mutation() {
    let t = recorded();
    let corpus: Vec<Vec<u8>> = [
        "after step 0: exists AXButton[title=\"OK\"]\nafter action 3: absent AXSheet",
        "after step 1: region 200,200,600,400 matches baseline within 0.02",
        "at end: no errors\n# comment\nafter action 18446744073709551615: count [label~=\"x\", role=\"AXButton\"] == 2",
        "after step 0: screen matches baseline within 1e308\nafter step 0: text \"OK\\\"\"",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect();
    fuzz(&config("Assertions::parse").iterations(3_000), &corpus, |bytes| {
        if let Ok(a) = Assertions::parse(&String::from_utf8_lossy(bytes)) {
            let _ = a.evaluate(&t, Some(&t)).to_string();
        }
    });
    let deep = format!("at end: exists {}", nested("[", "role=\"x\"", "]", 100_000));
    assert!(Assertions::parse(&deep).is_err());
}

#[test]
fn osworld_imports_survive_mutation() {
    let dir = scratch("sweep-osworld");
    let t = recorded();
    let opts = OsWorldOptions { screenshots: false, ..OsWorldOptions::default() };
    export_osworld(&t, dir.join("export"), &opts).unwrap();
    let traj = std::fs::read(dir.join("export/traj.jsonl")).unwrap();
    assert!(import_osworld(dir.join("export"), &opts).is_ok());
    let corpus = vec![
        traj,
        br#"{"instruction":"do it"}
{"step_num":1,"action_timestamp":"20240101@000000123456","action":"pyautogui.click(10, 20)","reward":0,"done":false}"#
            .to_vec(),
    ];
    let path = dir.join("traj.jsonl");
    fuzz(&config("import_osworld"), &corpus, |bytes| {
        std::fs::write(&path, bytes).unwrap();
        if let Ok(t) = import_osworld(&path, &opts) {
            let _ = t.summary().to_string();
            let _ = t.to_script(&ScriptOptions::default()).to_rust("f");
        }
    });
    std::fs::write(&path, nested("[", "1", "]", 100_000)).unwrap();
    assert!(import_osworld(&path, &opts).is_err());
}

/// Reader-side work for a trajectory that opened (the full tool sweep is in `hostile.rs`).
fn exercise(t: &Trajectory) {
    let _ = t.summary().to_string();
    let _ = t.stats();
    for item in t.frames() {
        let _ = item.frame;
    }
    for (_, c) in t.calls() {
        if let cu_record::Outcome::Ok(cu_record::Ret::Tree(r)) = &c.result {
            let _ = t.tree(r);
        }
    }
    let _ = t.to_script(&ScriptOptions::default()).to_json();
    let _ = t.save(&Sink::Memory);
}

fn open(path: &Path) {
    let mut codecs = codecs();
    codecs.set_max_pixels(MAX_PIXELS);
    if let Ok(t) = Trajectory::open_with(path, codecs) {
        exercise(&t);
    }
}

#[test]
fn packed_trajectories_survive_mutation() {
    let dir = scratch("sweep-packed");
    let good = dir.join("good.cutraj");
    record(Sink::Packed(good.clone()), plain());
    let corpus = vec![std::fs::read(&good).unwrap()];
    let bad = dir.join("bad.cutraj");
    fuzz(&config("packed trajectory").iterations(300), &corpus, |bytes| {
        std::fs::write(&bad, bytes).unwrap();
        open(&bad);
    });
}

#[test]
fn directory_event_logs_survive_mutation() {
    let dir = scratch("sweep-dir");
    let good = dir.join("good");
    record(Sink::Dir(good.clone()), plain());
    let events = good.join("events.jsonl");
    let original = std::fs::read(&events).unwrap();
    // Seed with the whole log and with each line on its own after the header.
    let lines: Vec<&[u8]> = original.split(|&b| b == b'\n').filter(|l| !l.is_empty()).collect();
    let mut corpus = vec![original.clone()];
    for line in &lines[1..] {
        let mut one = lines[0].to_vec();
        one.push(b'\n');
        one.extend_from_slice(line);
        corpus.push(one);
    }
    fuzz(&config("events.jsonl").iterations(800), &corpus, |bytes| {
        std::fs::write(&events, bytes).unwrap();
        open(&good);
    });
    // A deeply nested event line is skipped or refused, never a stack overflow.
    let mut deep = lines[0].to_vec();
    deep.push(b'\n');
    deep.extend_from_slice(nested(r#"{"seq":1,"kind":"#, "1", "}", 100_000).as_bytes());
    std::fs::write(&events, deep).unwrap();
    open(&good);
    std::fs::write(&events, &original).unwrap();
}
