//! Readers against corrupt and hostile files: nothing may panic, hang, allocate without bound,
//! or touch paths outside the trajectory.

mod common;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::scratch;
use cu_core::{mock::MockComputer, CaptureOptions, Point, TreeOptions};
use cu_record::{
    osworld, Codecs, FrameEncoder, QoiEncoder, RecordError, RecordOptions, RecordingBackend, ReplayBackend,
    ReplayOptions, Replayer, ReplayerOptions, ReportOptions, ScriptOptions, Sink, Trajectory, TrimRange,
};

/// xorshift64*: deterministic, no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// Record the standard session with tiny frames and before/after screenshots.
fn sample(sink: Sink) {
    let mock = MockComputer::new();
    mock.set_frame(MockComputer::test_pattern(32, 20, MockComputer::DISPLAY));
    let opts =
        RecordOptions { frames_before_actions: true, frames_after_actions: true, ..RecordOptions::default() };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), sink, opts).unwrap();
    common::session(&b, &rec);
    mock.set_frame(MockComputer::test_pattern(32, 20, cu_core::Rect::new(0.0, 0.0, 640.0, 400.0)));
    b.input.mouse_down(Point::new(1.0, 2.0), cu_core::MouseButton::Left, 2, cu_core::Modifiers::CMD).unwrap();
    b.input.release_all().unwrap();
    // A keyframe and two delta frames (a 3x2 grid of tiles, one pixel changing).
    for i in 1..=3u8 {
        let mut data = vec![0x80u8; 160 * 96 * 4];
        let at = (40 * 160 + 100 + usize::from(i)) * 4;
        data[at..at + 4].copy_from_slice(&[i, 1, 2, 255]);
        mock.set_frame(cu_core::Frame::new(
            160,
            96,
            640,
            cu_core::PixelFormat::Bgra8,
            MockComputer::DISPLAY,
            data,
        ));
        b.screenshot().unwrap();
    }
    assert_eq!(rec.finish().unwrap().stats.delta_frames, 2);
}

const NASTY_NUMBERS: &[&str] = &[
    "18446744073709551615",
    "18446744073709551616",
    "9223372036854775807",
    "-1",
    "0",
    "4294967295",
    "1e308",
    "-1e308",
    "65535",
    "1e-320",
    "null",
    "\"x\"",
    "[]",
];

/// Replace one numeric token in a JSON-ish byte string with an extreme value.
fn mutate_number(data: &mut Vec<u8>, rng: &mut Rng) {
    let starts: Vec<usize> = (1..data.len())
        .filter(|&i| data[i].is_ascii_digit() && matches!(data[i - 1], b':' | b'[' | b','))
        .collect();
    if starts.is_empty() {
        return;
    }
    let s = starts[rng.below(starts.len())];
    let e = (s..data.len()).find(|&i| !matches!(data[i], b'0'..=b'9' | b'.' | b'e' | b'-')).unwrap_or(s);
    let new = NASTY_NUMBERS[rng.below(NASTY_NUMBERS.len())].as_bytes();
    data.splice(s..e, new.iter().copied());
}

fn mutate(original: &[u8], rng: &mut Rng) -> Vec<u8> {
    let mut data = original.to_vec();
    for _ in 0..1 + rng.below(4) {
        if data.is_empty() {
            break;
        }
        let i = rng.below(data.len());
        match rng.below(9) {
            0 => data[i] ^= 1 << rng.below(8),
            1 => data[i] = rng.next() as u8,
            2 => data.truncate(i),
            3 => {
                let n = 1 + rng.below(8);
                let junk: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
                data.splice(i..i, junk);
            }
            4 => {
                let end = (i + 1 + rng.below(64)).min(data.len());
                data.drain(i..end);
            }
            5 => {
                // Duplicate a slice somewhere else (repeated chunks, repeated lines).
                let end = (i + 1 + rng.below(200)).min(data.len());
                let piece = data[i..end].to_vec();
                let at = rng.below(data.len());
                data.splice(at..at, piece);
            }
            6 => {
                // Overwrite 4 bytes with an extreme little-endian length.
                let v = [0u32, 1, 16, 17, u32::MAX, u32::MAX - 8, 0x7fff_ffff][rng.below(7)];
                let end = (i + 4).min(data.len());
                data[i..end].copy_from_slice(&v.to_le_bytes()[..end - i]);
            }
            _ => mutate_number(&mut data, rng),
        }
    }
    data
}

/// Run every reader-side tool over a trajectory that opened. Results are irrelevant; panics are not.
fn exercise(t: Trajectory, out: &Path) {
    let _ = t.summary().to_string();
    let _ = t.stats();
    let _ = t.duration();
    let opts = ReportOptions { include_observations: true, thumbnail_max: 16, ..ReportOptions::default() };
    let _ = t.to_markdown(&opts);
    let _ = t.to_html(&opts);
    let _ = t.to_viewer_html(&cu_record::ViewerOptions::default());
    let script = t.to_script(&ScriptOptions { include_failed: true, ..ScriptOptions::default() });
    let _ = script.to_rust("f");
    let _ = cu_record::Script::from_json(&script.to_json());
    for range in [
        TrimRange::Seq(0..u64::MAX),
        TrimRange::Seq(3..9),
        TrimRange::Time(Duration::ZERO..Duration::from_secs(1)),
        TrimRange::Steps(0..=1),
        TrimRange::Steps(1..=u64::MAX),
    ] {
        let _ = t.trim(range).summary();
    }
    if let Ok(m) = Trajectory::merge(&[t.clone(), t.clone()], Duration::from_millis(5)) {
        let _ = m.summary();
        let _ = m.save(&Sink::Memory);
    }
    let _ = t.save(&Sink::Memory);
    let _ = t.save(&Sink::Dir(out.join("resaved")));
    let _ = t.save(&Sink::Packed(out.join("resaved.cutraj")));
    for item in t.frames() {
        let _ = item.frame;
    }
    for (_, c) in t.calls() {
        if let cu_record::Outcome::Ok(cu_record::Ret::Tree(r)) = &c.result {
            let _ = t.tree(r);
        }
    }
    let _ = t.diff(&t, &cu_record::DiffOptions::default()).to_string();
    let _ = cu_record::Assertions::parse("at end: no errors\nafter action 0: exists AXButton")
        .map(|a| a.evaluate(&t, Some(&t)).to_string());
    let _ = t.scrub(&cu_record::ScrubOptions::default(), &Sink::Memory);
    let _ = osworld::export_osworld(&t, out.join("osworld"), &osworld::OsWorldOptions::default());
    let t = Arc::new(t);
    let replayer = Replayer::new(t.clone(), ReplayerOptions::default());
    let _ = replayer.steps().len();
    for opts in [ReplayOptions::strict(), ReplayOptions::lenient()] {
        let (b, handle) = ReplayBackend::serve(t.clone(), opts);
        let _ = b.screenshot();
        let _ = b.accessibility.tree(&TreeOptions::default());
        let _ = b.screen.capture(&CaptureOptions::default()).map(|f| b.recognize_text(&f));
        let _ = b.input.cursor_position();
        let _ = b.apps.windows();
        let _ = b.screen.displays();
        let _ = b.accessibility.element_at(Point::new(340.0, 415.0));
        let _ = b.accessibility.element_pid(&cu_core::ElementId::new("mock:ok"));
        for _ in 0..4 {
            if let Some(next) = handle.next_expected() {
                let _ = next.execute(&b);
            }
        }
        let _ = b.input.release_all();
        let _ = handle.report();
    }
}

fn fuzz_one(path: &Path, out: &Path, what: &str) {
    let r = catch_unwind(AssertUnwindSafe(|| {
        if let Ok(t) = Trajectory::open(path) {
            exercise(t, out);
        }
    }));
    assert!(r.is_ok(), "reader panicked on {what}; reproduce with the file at {}", path.display());
}

fn iterations() -> usize {
    std::env::var("CU_RECORD_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(250)
}

#[test]
fn mutated_packed_files_never_panic() {
    let dir = scratch("fuzz-packed");
    let good = dir.join("good.cutraj");
    sample(Sink::Packed(good.clone()));
    let original = std::fs::read(&good).unwrap();
    assert!(Trajectory::open(&good).unwrap().recovery.is_clean());
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let bad = dir.join("bad.cutraj");
    for i in 0..iterations() {
        std::fs::write(&bad, mutate(&original, &mut rng)).unwrap();
        fuzz_one(&bad, &dir, &format!("packed mutation #{i}"));
    }
}

#[test]
fn mutated_directory_trajectories_never_panic() {
    let dir = scratch("fuzz-dir");
    let good = dir.join("good");
    sample(Sink::Dir(good.clone()));
    let files: Vec<PathBuf> = ["events.jsonl", "frames", "trees"]
        .iter()
        .flat_map(|n| {
            let p = good.join(n);
            if p.is_dir() {
                std::fs::read_dir(p).unwrap().map(|e| e.unwrap().path()).collect()
            } else {
                vec![p]
            }
        })
        .collect();
    let originals: Vec<Vec<u8>> = files.iter().map(|f| std::fs::read(f).unwrap()).collect();
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    for i in 0..iterations() {
        // Mostly the event log (the richest surface), sometimes a blob.
        let k = if rng.below(3) > 0 { 0 } else { rng.below(files.len()) };
        std::fs::write(&files[k], mutate(&originals[k], &mut rng)).unwrap();
        fuzz_one(&good, &dir, &format!("directory mutation #{i} of {}", files[k].display()));
        std::fs::write(&files[k], &originals[k]).unwrap();
    }
}

#[test]
fn hostile_header_values_never_panic() {
    // Every number in the log replaced, one at a time, by each extreme value.
    let dir = scratch("fuzz-numbers");
    let good = dir.join("good");
    sample(Sink::Dir(good.clone()));
    let events = good.join("events.jsonl");
    let original = std::fs::read(&events).unwrap();
    let mut rng = Rng(42);
    for i in 0..iterations() {
        let mut data = original.clone();
        for _ in 0..1 + rng.below(3) {
            mutate_number(&mut data, &mut rng);
        }
        std::fs::write(&events, data).unwrap();
        fuzz_one(&good, &dir, &format!("number mutation #{i}"));
    }
}

fn qoi_blob(w: u32, h: u32, body: &[u8]) -> Vec<u8> {
    let mut b = b"qoif".to_vec();
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&[4, 0]);
    b.extend_from_slice(body);
    b.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
    b
}

#[test]
fn decompression_bombs_are_refused_before_allocating() {
    // 6 MB of maximal runs claims 20000x20000 pixels (1.6 GB decoded): over the default limit.
    let bomb = qoi_blob(20_000, 20_000, &vec![0xfdu8; 6_500_000]);
    let codecs = Codecs::default();
    let err = codecs.decode_checked("qoi", &bomb, None, cu_core::PixelFormat::Bgra8).unwrap_err();
    assert!(matches!(err, RecordError::Corrupt(ref m) if m.contains("pixel limit")), "{err}");
    // Within the limit but not what the event log says the frame is: refused by the header alone.
    let lying = qoi_blob(4000, 4000, &vec![0xfdu8; 300_000]);
    let err = codecs.decode_checked("qoi", &lying, Some((32, 20)), cu_core::PixelFormat::Bgra8).unwrap_err();
    assert!(matches!(err, RecordError::Corrupt(ref m) if m.contains("expected 32x20")), "{err}");
    // The limit is adjustable, and a header the payload cannot back is still refused.
    let mut small = Codecs::default();
    small.set_max_pixels(100);
    let frame = MockComputer::test_pattern(32, 20, MockComputer::DISPLAY);
    let mut ok = Vec::new();
    QoiEncoder.encode(&frame, &mut ok).unwrap();
    assert!(small.decode_checked("qoi", &ok, None, frame.format).is_err());
    assert!(codecs.decode_checked("qoi", &ok, Some((32, 20)), frame.format).is_ok());
    assert!(QoiEncoder.decode(&qoi_blob(60_000, 60_000, &[0xfd; 64])).is_err());

    // End to end: swap a recorded blob for the bomb; the frame is reported corrupt, not decoded.
    let dir = scratch("bomb");
    let run = dir.join("run");
    sample(Sink::Dir(run.clone()));
    let blob = std::fs::read_dir(run.join("frames")).unwrap().next().unwrap().unwrap().path();
    std::fs::write(&blob, &lying).unwrap();
    let t = Trajectory::open(&run).unwrap();
    let failed = t.frames().filter(|f| matches!(f.frame, Err(RecordError::Corrupt(_)))).count();
    assert!(failed > 0);
}

/// A packed file whose frame chunk names its codec `../../escape`.
fn packed_with_codec_name(path: &Path, name: &[u8]) {
    fn chunk(out: &mut Vec<u8>, tag: u8, payload: &[u8]) {
        let start = out.len();
        out.push(tag);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        let sum = xxhash_rust::xxh3::xxh3_64(&out[start..]) as u32;
        out.extend_from_slice(&sum.to_le_bytes());
    }
    let frame = MockComputer::test_pattern(4, 2, MockComputer::DISPLAY);
    let hash = cu_record::ContentHash::of_frame(&frame);
    let mut qoi = Vec::new();
    QoiEncoder.encode(&frame, &mut qoi).unwrap();
    let mut out = b"CUTRAJ\0\x01".to_vec();
    chunk(
        &mut out,
        b'H',
        br#"{"format":"cu-trajectory","version":1,"minor":0,"created_unix_ms":0,"encoder":"qoi"}"#,
    );
    let mut f = hash.to_bytes().to_vec();
    f.push(name.len() as u8);
    f.extend_from_slice(name);
    f.extend_from_slice(&qoi);
    chunk(&mut out, b'F', &f);
    let event = format!(
        r#"{{"seq":0,"t_us":0,"kind":"frame","frame":{{"hash":"{hash}","width":4,"height":2,"format":"bgra8","bounds":{{"x":0,"y":0,"width":4,"height":2}},"stored":true}},"reason":"manual"}}"#
    );
    chunk(&mut out, b'E', event.as_bytes());
    std::fs::write(path, out).unwrap();
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

#[test]
fn codec_names_cannot_escape_the_output_directory() {
    let dir = scratch("traversal");
    let inner = dir.join("sandbox/deep/er");
    std::fs::create_dir_all(&inner).unwrap();
    for (i, name) in
        ["../../../escaped", "x/../../../escaped", "/tmp/cu-record-escaped", ".."].iter().enumerate()
    {
        let packed = dir.join(format!("hostile{i}.cutraj"));
        packed_with_codec_name(&packed, name.as_bytes());
        let t = Trajectory::open(&packed).unwrap();
        let out = inner.join(format!("out{i}"));
        t.save(&Sink::Dir(out.clone())).unwrap();
        // Everything written lives under the requested directory, under a neutral extension.
        let written = files_under(&dir.join("sandbox"));
        assert!(written.iter().all(|p| p.starts_with(&out) || p.starts_with(&inner)), "{written:?}");
        assert!(files_under(&out).iter().any(|p| p.extension().is_some_and(|e| e == "bin")), "{name}");
        assert!(!dir.join("sandbox/escaped").exists() && !dir.join("escaped").exists());
        assert!(!Path::new("/tmp/cu-record-escaped").exists());
    }
    // Not UTF-8, or longer than the chunk: the chunk is skipped, not misread.
    let packed = dir.join("badname.cutraj");
    packed_with_codec_name(&packed, &[0xff, 0xfe, b'q']);
    let t = Trajectory::open(&packed).unwrap();
    assert_eq!(t.recovery.skipped.len(), 1);
    assert!(t.frames().all(|f| f.frame.is_err()));
}

#[cfg(unix)]
#[test]
fn symlinked_blobs_are_not_followed() {
    let dir = scratch("symlinks");
    let run = dir.join("run");
    sample(Sink::Dir(run.clone()));
    let secret = dir.join("secret.txt");
    std::fs::write(&secret, b"{\"pid\":1,\"app_name\":\"secret\",\"root\":{\"role\":\"AXSecret\"}}").unwrap();
    // Replace every blob with a symlink: trees to a readable JSON file, frames to a device that
    // never ends.
    for (sub, target) in [("trees", secret.as_path()), ("frames", Path::new("/dev/zero"))] {
        for e in std::fs::read_dir(run.join(sub)).unwrap() {
            let p = e.unwrap().path();
            std::fs::remove_file(&p).unwrap();
            std::os::unix::fs::symlink(target, &p).unwrap();
        }
    }
    let t = Trajectory::open(&run).unwrap();
    let s = t.summary();
    assert_eq!(s.stored_frames, 0, "symlinked frames must not count as stored");
    assert!(t.frames().all(|f| matches!(f.frame, Err(RecordError::MissingBlob(_)))));
    for (_, c) in t.calls() {
        if let cu_record::Outcome::Ok(cu_record::Ret::Tree(r)) = &c.result {
            assert!(matches!(t.tree(r), Err(RecordError::MissingBlob(_))));
        }
    }
    // An events file that is a device or FIFO is refused rather than read forever.
    let weird = dir.join("weird");
    std::fs::create_dir_all(&weird).unwrap();
    std::os::unix::fs::symlink("/dev/zero", weird.join("events.jsonl")).unwrap();
    assert!(matches!(Trajectory::open(&weird), Err(RecordError::NotATrajectory(_))));
    assert!(matches!(Trajectory::open("/dev/zero"), Err(RecordError::NotATrajectory(_))));
}

#[cfg(unix)]
#[test]
fn recording_into_a_directory_does_not_write_through_planted_links() {
    // Someone left a symlink where a blob's temporary file will be written.
    let dir = scratch("planted");
    let run = dir.join("run");
    std::fs::create_dir_all(run.join("frames")).unwrap();
    let victim = dir.join("victim.txt");
    std::fs::write(&victim, b"precious").unwrap();
    let frame = MockComputer::test_pattern(32, 20, MockComputer::DISPLAY);
    let hash = cu_record::ContentHash::of_frame(&frame);
    std::os::unix::fs::symlink(&victim, run.join(format!("frames/{hash}.tmp"))).unwrap();
    let mock = MockComputer::new();
    mock.set_frame(frame);
    let (b, rec) =
        RecordingBackend::wrap(mock.backend(), Sink::Dir(run.clone()), RecordOptions::default()).unwrap();
    b.screenshot().unwrap();
    rec.finish().unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
    let t = Trajectory::open(&run).unwrap();
    assert!(t.frames().all(|f| f.frame.is_ok()));
}
