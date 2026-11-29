//! Hot-path overhead of `RecordingBackend`, and frame codec / hashing throughput.
//!
//! Overhead benches time only the calls: every 1024 calls the recorder is flushed outside the
//! timed region, so the numbers are the cost an agent sees per call, not the writer thread's
//! sustained throughput.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use cu_core::mock::MockComputer;
use cu_core::{Action, Backend, CaptureOptions, Point, TreeOptions};
use cu_record::{ContentHash, FrameEncoder, QoiEncoder, RawEncoder, RecordOptions, RecordingBackend, Sink};

const CHUNK: u64 = 1024;

fn sink_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("cu-record-bench")
}

/// Time `iters` calls of `f` against a fresh recording backend (or the bare mock).
fn timed(
    mock: &MockComputer,
    recorded: bool,
    opts: impl Fn() -> RecordOptions,
    iters: u64,
    f: &dyn Fn(&Backend, u64),
) -> Duration {
    if !recorded {
        let b = mock.backend();
        let start = Instant::now();
        for i in 0..iters {
            f(&b, i);
        }
        return start.elapsed();
    }
    let dir = sink_dir();
    let _ = std::fs::remove_dir_all(&dir);
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Dir(dir.clone()), opts()).unwrap();
    let mut total = Duration::ZERO;
    let mut done = 0;
    while done < iters {
        let n = CHUNK.min(iters - done);
        let start = Instant::now();
        for i in done..done + n {
            f(&b, i);
        }
        total += start.elapsed();
        rec.flush().unwrap();
        done += n;
    }
    rec.finish().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    total
}

fn overhead(c: &mut Criterion) {
    let mock = MockComputer::new();
    mock.set_frame(MockComputer::test_pattern(320, 200, MockComputer::DISPLAY));
    let defaults = RecordOptions::default;
    type Case = (&'static str, Box<dyn Fn(&Backend, u64)>);
    let cases: Vec<Case> = vec![
        (
            "mouse_move",
            Box::new(|b: &Backend, i| b.input.mouse_move(Point::new((i % 1000) as f64, 5.0)).unwrap()),
        ),
        (
            "perform_click",
            Box::new(|b: &Backend, i| b.perform(&Action::click(Point::new((i % 1000) as f64, 5.0))).unwrap()),
        ),
        ("type_text", Box::new(|b: &Backend, _| b.perform(&Action::type_text("hello world")).unwrap())),
        ("capture", Box::new(|b: &Backend, _| drop(b.screen.capture(&CaptureOptions::default()).unwrap()))),
        ("tree", Box::new(|b: &Backend, _| drop(b.accessibility.tree(&TreeOptions::default()).unwrap()))),
    ];
    let mut g = c.benchmark_group("overhead");
    g.measurement_time(Duration::from_secs(3)).warm_up_time(Duration::from_millis(500));
    for (name, f) in &cases {
        for recorded in [false, true] {
            let label = if recorded { "recorded" } else { "direct" };
            g.bench_with_input(BenchmarkId::new(*name, label), &recorded, |bch, &recorded| {
                bch.iter_custom(|iters| timed(&mock, recorded, defaults, iters, f.as_ref()))
            });
        }
    }
    // An action bracketed by before/after screenshots (two extra captures per call).
    g.bench_function("perform_click/recorded_with_frames", |bch| {
        let opts = || RecordOptions {
            frames_before_actions: true,
            frames_after_actions: true,
            ..Default::default()
        };
        bch.iter_custom(|iters| timed(&mock, true, opts, iters, cases[1].1.as_ref()))
    });
    g.finish();
}

fn codecs(c: &mut Criterion) {
    let frame = MockComputer::test_pattern(2560, 1600, MockComputer::DISPLAY);
    let bytes = u64::from(frame.width) * u64::from(frame.height) * 4;
    let mut g = c.benchmark_group("frame_2560x1600");
    g.throughput(Throughput::Bytes(bytes)).sample_size(20);
    let mut out = Vec::new();
    g.bench_function("hash_xxh3_128", |b| b.iter(|| ContentHash::of_frame(&frame)));
    g.bench_function("qoi_encode", |b| {
        b.iter(|| {
            out.clear();
            QoiEncoder.encode(&frame, &mut out).unwrap();
        })
    });
    out.clear();
    QoiEncoder.encode(&frame, &mut out).unwrap();
    eprintln!("qoi: {} -> {} bytes ({:.1}x)", bytes, out.len(), bytes as f64 / out.len() as f64);
    let encoded = out.clone();
    g.bench_function("qoi_decode", |b| b.iter(|| QoiEncoder.decode(&encoded).unwrap()));
    g.bench_function("raw_encode", |b| {
        b.iter(|| {
            out.clear();
            RawEncoder.encode(&frame, &mut out).unwrap();
        })
    });
    g.finish();
}

/// Storing one more frame that differs slightly from the previous one: whole versus delta
/// (hashing, diffing, encoding, and the in-memory write).
fn delta(c: &mut Criterion) {
    use cu_record::{DeltaOptions, Header, TrajectoryWriter, WriterOptions};
    let base = MockComputer::test_pattern(2560, 1600, MockComputer::DISPLAY);
    // Alternate between two screens that differ in one 200x40 patch, so every add stores a
    // frame (the content hash changes each time through `variant`).
    let patched = |n: u8| {
        let mut data = base.data.to_vec();
        for y in 700..740usize {
            data[(y * 2560 + 1000) * 4..(y * 2560 + 1200) * 4].fill(n);
        }
        cu_core::Frame::new(2560, 1600, 2560 * 4, base.format, base.bounds, data)
    };
    let frames: Vec<_> = (0..64u8).map(patched).collect();
    let mut g = c.benchmark_group("store_frame_2560x1600");
    g.sample_size(20);
    for (name, delta) in
        [("whole", None), ("delta", Some(DeltaOptions { keyframe_interval: u32::MAX, ..Default::default() }))]
    {
        g.bench_function(name, |b| {
            b.iter_custom(|iters| {
                let opts = WriterOptions { delta, ..WriterOptions::default() };
                let mut w = TrajectoryWriter::with_options(&Sink::Memory, Header::new("qoi"), opts).unwrap();
                w.add_frame(&base, true).unwrap();
                let mut total = Duration::ZERO;
                for i in 0..iters {
                    // A fresh writer every 63 frames keeps every add a distinct, stored frame.
                    if i % 63 == 62 {
                        w = TrajectoryWriter::with_options(
                            &Sink::Memory,
                            Header::new("qoi"),
                            WriterOptions { delta, ..WriterOptions::default() },
                        )
                        .unwrap();
                        w.add_frame(&base, true).unwrap();
                    }
                    let f = &frames[(i % 63) as usize + 1];
                    let start = Instant::now();
                    w.add_frame(f, true).unwrap();
                    total += start.elapsed();
                }
                total
            })
        });
    }
    g.finish();
}

criterion_group!(benches, overhead, codecs, delta);
criterion_main!(benches);
