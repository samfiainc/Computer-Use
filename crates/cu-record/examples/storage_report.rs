//! Measure what a recording costs: file size, CPU, and time on the calling thread, for a
//! synthetic 200-step session on a Retina-sized screen.
//!
//! ```sh
//! cargo run --release -p cu-record --example storage_report            # built-in codecs
//! cargo run --release -p cu-record --example storage_report --features image-codecs
//! ```
//!
//! Each step is what an agent loop does: screenshot, act, screenshot. The screen is a flat
//! desktop with windows, text-like noise, and a caret; each action types a few "glyphs", and
//! every 25th step swaps a whole window. Nothing touches the real machine (it is all
//! `MockComputer`), and files go to a temporary directory that is removed afterwards.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cu_core::{mock::MockComputer, Action, Frame, PixelFormat, Point};
use cu_record::{DeltaOptions, FrameEncoder, QoiEncoder, RecordOptions, RecordingBackend, Sink, Trajectory};

const W: u32 = 2560;
const H: u32 = 1600;
const STEPS: u32 = 200;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

struct Screen {
    px: Vec<u8>,
    rng: Rng,
    caret: (u32, u32),
}

impl Screen {
    fn new() -> Self {
        let mut s = Screen { px: vec![0; (W * H * 4) as usize], rng: Rng(0x5EED), caret: (120, 240) };
        s.fill(0, 0, W, H, [236, 236, 236, 255]);
        s.fill(0, 0, W, 50, [200, 200, 205, 255]);
        s.window(80, 120, 1500, 1100);
        s.window(1400, 300, 1000, 900);
        s
    }

    fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, c: [u8; 4]) {
        for yy in y..(y + h).min(H) {
            let row = (yy * W) as usize * 4;
            for p in self.px[row + x as usize * 4..row + (x + w).min(W) as usize * 4].as_chunks_mut::<4>().0 {
                p.copy_from_slice(&c);
            }
        }
    }

    /// A white window with a title bar and lines of text-like marks.
    fn window(&mut self, x: u32, y: u32, w: u32, h: u32) {
        self.fill(x, y, w, h, [255, 255, 255, 255]);
        self.fill(x, y, w, 56, [228, 228, 232, 255]);
        let mut ty = y + 90;
        while ty + 30 < y + h {
            let mut tx = x + 40;
            let end = x + 40 + (self.rng.next() % u64::from(w - 100)) as u32;
            while tx < end {
                self.glyph(tx, ty);
                tx += 18;
            }
            ty += 44;
        }
    }

    /// A 14x26 blob of dark antialiased-looking pixels.
    fn glyph(&mut self, x: u32, y: u32) {
        for yy in y..(y + 26).min(H) {
            for xx in x..(x + 14).min(W) {
                let r = self.rng.next();
                if r.is_multiple_of(3) {
                    let v = (r >> 8) as u8 % 120;
                    let at = (yy * W + xx) as usize * 4;
                    self.px[at..at + 4].copy_from_slice(&[v, v, v, 255]);
                }
            }
        }
    }

    /// One action's worth of change.
    fn step(&mut self, i: u32) {
        if i % 25 == 24 {
            let x = 200 + (self.rng.next() % 600) as u32;
            self.window(x, 200, 1200, 1000);
            self.caret = (x + 40, 290);
        }
        for _ in 0..6 {
            self.glyph(self.caret.0, self.caret.1);
            self.caret.0 += 18;
            if self.caret.0 > 1400 {
                self.caret = (120, self.caret.1 + 44);
            }
        }
    }

    fn frame(&self) -> Frame {
        Frame::new(W, H, W as usize * 4, PixelFormat::Bgra8, MockComputer::DISPLAY, self.px.clone())
    }
}

/// User + system CPU time of this process so far.
fn cpu_time() -> Duration {
    #[cfg(unix)]
    {
        extern "C" {
            fn getrusage(who: i32, usage: *mut [i64; 18]) -> i32;
        }
        let mut usage = [0i64; 18];
        // SAFETY: `struct rusage` is 144 bytes on macOS and Linux (two timevals, then 14
        // longs), which `[i64; 18]` covers exactly; RUSAGE_SELF is 0.
        if unsafe { getrusage(0, &mut usage) } == 0 {
            // tv_usec is 32 bits wide on macOS; the upper half of the word is padding.
            let t = |sec: i64, usec: i64| {
                Duration::from_secs(sec.max(0) as u64) + Duration::from_micros((usec & 0xffff_ffff) as u64)
            };
            return t(usage[0], usage[1]) + t(usage[2], usage[3]);
        }
    }
    Duration::ZERO
}

fn size_of(path: &Path) -> u64 {
    if path.is_file() {
        return std::fs::metadata(path).map_or(0, |m| m.len());
    }
    std::fs::read_dir(path).map_or(0, |d| d.flatten().map(|e| size_of(&e.path())).sum())
}

struct Row {
    name: String,
    bytes: u64,
    /// CPU spent by the recorder (process CPU minus what generating the screens costs).
    cpu: Duration,
    /// Wall time from the first call to `finish` returning.
    wall: Duration,
    /// Median and 99th-percentile time one step's recorded calls spent on the caller's thread.
    call_p50: Duration,
    call_p99: Duration,
    deltas: u64,
    read: Duration,
}

fn session(mut each: impl FnMut(&Screen, u32)) {
    let mut screen = Screen::new();
    for i in 0..STEPS {
        each(&screen, i);
        screen.step(i);
        each(&screen, i);
    }
}

fn run(
    name: &str,
    dir: &Path,
    baseline_cpu: Duration,
    opts: RecordOptions,
    codecs: cu_record::Codecs,
) -> Row {
    let path: PathBuf = dir.join(format!("{}.cutraj", name.replace([' ', '+', ','], "_")));
    let mock = MockComputer::new();
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Packed(path.clone()), opts).unwrap();
    let (cpu0, t0) = (cpu_time(), Instant::now());
    let mut times = Vec::with_capacity(STEPS as usize * 2);
    let mut before = true;
    session(|screen, i| {
        mock.set_frame(screen.frame());
        let t = Instant::now();
        b.screenshot().unwrap();
        if before {
            b.perform(&Action::click(Point::new(f64::from(i), 300.0))).unwrap();
        }
        before = !before;
        times.push(t.elapsed());
    });
    let summary = rec.finish().unwrap();
    // Each step's "after" screenshot is the next step's "before": stored once.
    assert_eq!(summary.stats.frames_stored, u64::from(STEPS) + 1);
    let (wall, cpu) = (t0.elapsed(), cpu_time().saturating_sub(cpu0).saturating_sub(baseline_cpu));
    // Streaming read: every frame decoded once, in order, one at a time.
    let t = Trajectory::open_with(&path, codecs).unwrap();
    let r0 = Instant::now();
    let mut n = 0;
    for item in t.frames() {
        item.frame.unwrap();
        n += 1;
    }
    assert_eq!(n, STEPS * 2);
    times.sort();
    Row {
        name: name.to_string(),
        bytes: size_of(&path),
        cpu,
        wall,
        call_p50: times[times.len() / 2],
        call_p99: times[times.len() * 99 / 100],
        deltas: summary.stats.delta_frames,
        read: r0.elapsed(),
    }
}

fn main() {
    let dir = std::env::temp_dir().join(format!("cu-record-storage-report-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // What generating the screens costs on its own, to subtract from each run.
    let cpu0 = cpu_time();
    let mut sink = 0u64;
    session(|screen, _| sink += u64::from(screen.frame().data[0]));
    let baseline = cpu_time().saturating_sub(cpu0);
    std::hint::black_box(sink);

    let qoi: Arc<dyn FrameEncoder> = Arc::new(QoiEncoder);
    let base = |encoder: &Arc<dyn FrameEncoder>, delta: bool, threads: usize| RecordOptions {
        encoder: encoder.clone(),
        delta: delta.then(DeltaOptions::default),
        encode_threads: threads,
        // Lossless backpressure, so every configuration stores the same 400 frames.
        overflow: cu_record::Overflow::Block,
        ..RecordOptions::default()
    };
    #[allow(unused_mut)]
    let mut codecs = cu_record::Codecs::default();
    #[allow(unused_mut)]
    let mut configs: Vec<(String, RecordOptions)> = vec![
        ("qoi whole, 0 threads (format 1.0)".into(), base(&qoi, false, 0)),
        ("qoi whole, 3 threads".into(), base(&qoi, false, 3)),
        ("qoi delta, 0 threads".into(), base(&qoi, true, 0)),
        ("qoi delta, 3 threads (default)".into(), base(&qoi, true, 3)),
    ];
    #[cfg(feature = "image-codecs")]
    for (name, enc) in [
        ("png", cu_record::ImageEncoder::png().single_threaded()),
        ("qoi-rgba", cu_record::ImageEncoder::qoi().single_threaded()),
    ] {
        let enc: Arc<dyn FrameEncoder> = Arc::new(enc);
        codecs.register(enc.clone());
        configs.push((format!("{name} whole, 3 threads"), base(&enc, false, 3)));
        configs.push((format!("{name} delta, 3 threads"), base(&enc, true, 3)));
    }

    let raw = u64::from(W) * u64::from(H) * 4 * u64::from(STEPS) * 2;
    println!(
        "{STEPS} steps, {} screenshots of {W}x{H} ({:.1} GB raw), {} of them distinct\n",
        STEPS * 2,
        raw as f64 / 1e9,
        STEPS + 1
    );
    println!(
        "| configuration | size | vs raw | deltas | recorder CPU | wall | call p50 | call p99 | read all |"
    );
    println!("|---|---:|---:|---:|---:|---:|---:|---:|---:|");
    for (name, opts) in configs {
        let r = run(&name, &dir, baseline, opts, codecs.clone());
        println!(
            "| {} | {:.1} MB | {:.0}x | {} | {:.2} s | {:.2} s | {:.1} µs | {:.1} µs | {:.2} s |",
            r.name,
            r.bytes as f64 / 1e6,
            raw as f64 / r.bytes as f64,
            r.deltas,
            r.cpu.as_secs_f64(),
            r.wall.as_secs_f64(),
            r.call_p50.as_secs_f64() * 1e6,
            r.call_p99.as_secs_f64() * 1e6,
            r.read.as_secs_f64(),
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
