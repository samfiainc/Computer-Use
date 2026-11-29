//! Storage: delta frames, parallel encoding with ordered commit, shutdown without `finish`.

mod common;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::scratch;
use cu_core::{mock::MockComputer, Action, Frame, Point, Rect};
use cu_record::{
    DeltaOptions, FrameEncoder, Header, QoiEncoder, RawImage, RecordOptions, RecordingBackend, Sink,
    Trajectory, TrajectoryWriter, TrimRange, WriterOptions,
};

const W: u32 = 320;
const H: u32 = 200;

/// Screen `i` of a synthetic session: the same desktop with a small block that moves.
fn screen(i: u32) -> Frame {
    let base = MockComputer::test_pattern(W, H, MockComputer::DISPLAY);
    let mut data = base.data.to_vec();
    let (x0, y0) = ((i * 13) % (W - 12), (i * 7) % (H - 10));
    for y in y0..y0 + 10 {
        for x in x0..x0 + 12 {
            let at = (y * W + x) as usize * 4;
            data[at..at + 4].copy_from_slice(&[i as u8, 200, 30, 255]);
        }
    }
    Frame::new(W, H, W as usize * 4, base.format, base.bounds, data)
}

fn options(delta: Option<DeltaOptions>, threads: usize) -> RecordOptions {
    RecordOptions { delta, encode_threads: threads, ..common::plain() }
}

/// Record `n` screens, each followed by a click.
fn record_screens(sink: Sink, opts: RecordOptions, n: u32) -> cu_record::RecordSummary {
    let mock = MockComputer::new();
    let (b, rec) = RecordingBackend::wrap(mock.backend(), sink, opts).unwrap();
    for i in 0..n {
        mock.set_frame(screen(i));
        b.screenshot().unwrap();
        b.perform(&Action::click(Point::new(f64::from(i), 5.0))).unwrap();
    }
    rec.finish().unwrap()
}

fn assert_screens(t: &Trajectory, n: u32) {
    for (i, item) in (0..).zip(t.frames()) {
        let f = item.frame.unwrap_or_else(|e| panic!("frame {i}: {e}"));
        assert_eq!(&f.data[..], &screen(i).data[..], "frame {i} differs");
    }
    assert_eq!(t.frames().count(), n as usize);
}

fn size_of(path: &Path) -> u64 {
    if path.is_file() {
        return std::fs::metadata(path).unwrap().len();
    }
    std::fs::read_dir(path).unwrap().map(|e| size_of(&e.unwrap().path())).sum()
}

#[test]
fn delta_frames_round_trip_in_every_layout_and_shrink_the_file() {
    let dir = scratch("delta");
    let n = 70;
    let delta = Some(DeltaOptions { keyframe_interval: 8, ..DeltaOptions::default() });
    let mut sizes = Vec::new();
    for (name, d, threads) in [("whole", None, 0), ("delta", delta, 0), ("delta-pool", delta, 3)] {
        for packed in [true, false] {
            let path = dir.join(format!("{name}-{packed}"));
            let sink = if packed { Sink::Packed(path.clone()) } else { Sink::Dir(path.clone()) };
            let summary = record_screens(sink, options(d, threads), n);
            assert_eq!(summary.stats.frames_stored, u64::from(n));
            let t = Trajectory::open(&path).unwrap();
            assert!(t.recovery.is_clean() && t.recovery.clean_end);
            assert_screens(&t, n);
            if d.is_some() {
                // One keyframe, then seven deltas, repeating.
                assert_eq!(summary.stats.delta_frames, u64::from(n - n.div_ceil(8)), "{name}");
                assert_eq!((t.header.version, t.header.minor), (1, 1));
            } else {
                assert_eq!(summary.stats.delta_frames, 0);
            }
            if !packed && d.is_some() {
                let ext = |e: &str| {
                    std::fs::read_dir(path.join("frames"))
                        .unwrap()
                        .filter(|f| f.as_ref().unwrap().path().extension().is_some_and(|x| x == e))
                        .count() as u32
                };
                assert_eq!((ext("qoi"), ext("delta")), (n.div_ceil(8), n - n.div_ceil(8)));
            }
            if packed {
                // Bytes of frame blobs only: event lines vary with the digits of their timestamps.
                let blobs: usize =
                    chunks(&path).iter().filter(|(tag, _)| *tag == b'F').map(|(_, p)| p.len()).sum();
                sizes.push((name, blobs as u64));
            } else {
                assert!(size_of(&path) > 0);
            }
        }
    }
    let size = |n: &str| sizes.iter().find(|(name, _)| *name == n).unwrap().1;
    assert!(size("delta") * 3 < size("whole"), "{sizes:?}");
    // Worker threads change when bytes are produced, never what is written.
    assert_eq!(size("delta"), size("delta-pool"));

    // Frames decode in any order, not just front to back, and from a memory trajectory too.
    let t = record_screens(Sink::Memory, options(delta, 2), n).trajectory.unwrap();
    let refs: Vec<_> = t.frames().map(|f| f.frame_ref.clone()).collect();
    for i in [69usize, 3, 40, 41, 39, 0, 15, 16, 68] {
        assert_eq!(&t.frame(&refs[i]).unwrap().data[..], &screen(i as u32).data[..]);
    }
}

#[test]
fn large_changes_and_size_changes_fall_back_to_keyframes() {
    let mut w =
        TrajectoryWriter::with_options(&Sink::Memory, Header::new("qoi"), WriterOptions::default()).unwrap();
    let a = screen(0);
    let b = screen(1);
    // Everything changed.
    let inverted: Vec<u8> = a.data.iter().map(|v| !v).collect();
    let c = Frame::new(W, H, W as usize * 4, a.format, a.bounds, inverted);
    // A different size.
    let d = MockComputer::test_pattern(64, 40, Rect::default());
    let e = MockComputer::test_pattern(64, 40, Rect::new(1.0, 1.0, 1.0, 1.0));
    let frames = [a, b, c, d, e.clone(), e];
    let refs: Vec<_> = frames.iter().map(|f| w.add_frame(f, true).unwrap()).collect();
    // a: key, b: delta, c: key (too different), d: key (new size), e: duplicate of d's pixels.
    assert_eq!((w.stats().frames_stored, w.stats().delta_frames), (4, 1));
    let t = w.finish(0).unwrap().unwrap();
    for (f, r) in frames.iter().zip(&refs) {
        assert_eq!(&t.frame(r).unwrap().data[..], &f.data[..]);
    }
    // Disabled outright: interval 1 or no options.
    for delta in [None, Some(DeltaOptions { keyframe_interval: 1, ..DeltaOptions::default() })] {
        let opts = WriterOptions { delta, ..WriterOptions::default() };
        let mut w = TrajectoryWriter::with_options(&Sink::Memory, Header::new("qoi"), opts).unwrap();
        w.add_frame(&screen(0), true).unwrap();
        w.add_frame(&screen(1), true).unwrap();
        assert_eq!(w.stats().delta_frames, 0);
    }
}

#[test]
fn trimming_and_saving_keep_the_bases_deltas_need() {
    let dir = scratch("delta-trim");
    let n = 30;
    let t = record_screens(Sink::Memory, options(Some(DeltaOptions::default()), 0), n).trajectory.unwrap();
    // Keep only the tail: its frames are deltas whose keyframe is referenced by no kept event.
    let last = t.events.len() as u64;
    let tail = t.trim(TrimRange::Seq(last - 9..last));
    assert_eq!(tail.frames().count(), 4);
    for (packed, name) in [(true, "tail.cutraj"), (false, "tail")] {
        let path = dir.join(name);
        tail.save(&if packed { Sink::Packed(path.clone()) } else { Sink::Dir(path.clone()) }).unwrap();
        let back = Trajectory::open(&path).unwrap();
        for (i, item) in (n - 4..).zip(back.frames()) {
            assert_eq!(&item.frame.unwrap().data[..], &screen(i).data[..]);
        }
    }
    // Merging two recordings keeps both chains intact.
    let merged = Trajectory::merge(&[tail.clone(), t.clone()], Duration::ZERO).unwrap();
    let saved = merged.save(&Sink::Memory).unwrap().unwrap();
    assert!(saved.frames().all(|f| f.frame.is_ok()));
    assert_eq!(saved.frames().count(), 4 + n as usize);
}

/// QOI, slowly, counting how many encodes overlap.
struct Slow {
    active: AtomicUsize,
    peak: AtomicUsize,
}

impl FrameEncoder for Slow {
    fn name(&self) -> &str {
        "qoi"
    }

    fn encode(&self, frame: &Frame, out: &mut Vec<u8>) -> cu_record::Result<()> {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(15));
        let r = QoiEncoder.encode(frame, out);
        self.active.fetch_sub(1, Ordering::SeqCst);
        r
    }

    fn decode(&self, bytes: &[u8]) -> cu_record::Result<RawImage> {
        QoiEncoder.decode(bytes)
    }
}

/// `(tag, payload)` for each chunk of a packed file, in file order.
fn chunks(path: &Path) -> Vec<(u8, Vec<u8>)> {
    let data = std::fs::read(path).unwrap();
    let mut out = Vec::new();
    let mut at = 8;
    while at + 9 <= data.len() {
        let len = u32::from_le_bytes(data[at + 1..at + 5].try_into().unwrap()) as usize;
        out.push((data[at], data[at + 5..at + 5 + len].to_vec()));
        at += 5 + len + 4;
    }
    out
}

#[test]
fn parallel_encoding_commits_in_order() {
    let dir = scratch("ordered");
    let path = dir.join("run.cutraj");
    let slow = Arc::new(Slow { active: AtomicUsize::new(0), peak: AtomicUsize::new(0) });
    let opts = RecordOptions { encoder: slow.clone(), ..options(None, 4) };
    record_screens(Sink::Packed(path.clone()), opts, 24);
    assert!(slow.peak.load(Ordering::SeqCst) >= 2, "encodes never overlapped");
    // In the file, every frame blob precedes the first event that references it, and events
    // are in sequence order.
    let mut stored = std::collections::HashSet::new();
    let mut last_seq = None;
    let mut frames = 0;
    for (tag, payload) in chunks(&path) {
        match tag {
            b'F' => {
                stored.insert(payload[..16].iter().map(|b| format!("{b:02x}")).collect::<String>());
                frames += 1;
            }
            b'E' => {
                let v: serde_json::Value = serde_json::from_slice(&payload).unwrap();
                let seq = v["seq"].as_u64().unwrap();
                assert!(last_seq.map_or(true, |l| seq > l), "event {seq} out of order");
                last_seq = Some(seq);
                if let Some(hash) = v["result"]["ok"]["frame"]["hash"].as_str() {
                    assert!(stored.contains(hash), "event {seq} written before its frame");
                }
            }
            _ => {}
        }
    }
    assert_eq!(frames, 24);
    assert_screens(&Trajectory::open(&path).unwrap(), 24);
}

#[test]
fn dropping_every_handle_finishes_the_recording() {
    let dir = scratch("drop");
    for (name, threads) in [("inline", 0), ("pool", 2)] {
        let path = dir.join(format!("{name}.cutraj"));
        {
            let mock = MockComputer::new();
            let (b, rec) =
                RecordingBackend::wrap(mock.backend(), Sink::Packed(path.clone()), options(None, threads))
                    .unwrap();
            for i in 0..20 {
                mock.set_frame(screen(i));
                b.screenshot().unwrap();
                b.perform(&Action::click(Point::new(f64::from(i), 5.0))).unwrap();
            }
            rec.note("last words");
            // No finish(): both handles simply go out of scope.
        }
        let t = Trajectory::open(&path).unwrap();
        assert!(t.recovery.is_clean() && t.recovery.clean_end, "{name}: {:?}", t.recovery);
        assert_eq!(t.summary().actions, 20);
        assert_screens(&t, 20);
        assert!(t.events.iter().any(|e| e.to_json().unwrap().contains("last words")));
    }
    // A panic that unwinds through the owner takes the same path.
    let path = dir.join("panic.cutraj");
    let p = path.clone();
    let result = std::panic::catch_unwind(move || {
        let mock = MockComputer::new();
        let (b, _rec) = RecordingBackend::wrap(mock.backend(), Sink::Packed(p), options(None, 1)).unwrap();
        b.screenshot().unwrap();
        b.perform(&Action::click(Point::new(1.0, 1.0))).unwrap();
        panic!("agent bug");
    });
    assert!(result.is_err());
    let t = Trajectory::open(&path).unwrap();
    assert!(t.recovery.clean_end);
    assert_eq!(t.summary().actions, 1);
}

#[test]
fn an_idle_recorder_has_everything_on_disk() {
    // What an abort (no unwinding, no destructors) would leave behind: read the file while the
    // recorder is still open and has not been flushed by the caller.
    let dir = scratch("idle");
    let path = dir.join("run.cutraj");
    let mock = MockComputer::new();
    let (b, rec) =
        RecordingBackend::wrap(mock.backend(), Sink::Packed(path.clone()), options(None, 2)).unwrap();
    for i in 0..5 {
        mock.set_frame(screen(i));
        b.screenshot().unwrap();
        b.perform(&Action::click(Point::new(f64::from(i), 5.0))).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let t = Trajectory::open(&path).unwrap();
        if t.summary().actions == 5 && t.frames().filter(|f| f.frame.is_ok()).count() == 5 {
            assert!(!t.recovery.clean_end, "still recording");
            break;
        }
        assert!(Instant::now() < deadline, "the writer never flushed while idle: {}", t.summary());
        std::thread::sleep(Duration::from_millis(10));
    }
    rec.finish().unwrap();
}

/// Panics on the third frame.
struct Explosive(AtomicUsize);

impl FrameEncoder for Explosive {
    fn name(&self) -> &str {
        "qoi"
    }

    fn encode(&self, frame: &Frame, out: &mut Vec<u8>) -> cu_record::Result<()> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 2 {
            panic!("encoder bug");
        }
        QoiEncoder.encode(frame, out)
    }

    fn decode(&self, bytes: &[u8]) -> cu_record::Result<RawImage> {
        QoiEncoder.decode(bytes)
    }
}

#[test]
fn an_encoder_panic_is_reported_and_leaves_a_readable_file() {
    let dir = scratch("encoder-panic");
    for threads in [0, 2] {
        let path = dir.join(format!("run{threads}.cutraj"));
        let mock = MockComputer::new();
        let opts =
            RecordOptions { encoder: Arc::new(Explosive(AtomicUsize::new(0))), ..options(None, threads) };
        let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Packed(path.clone()), opts).unwrap();
        for i in 0..6 {
            mock.set_frame(screen(i));
            // The calls being recorded are never affected.
            b.screenshot().unwrap();
            b.perform(&Action::click(Point::new(f64::from(i), 5.0))).unwrap();
        }
        assert!(rec.finish().is_err(), "threads={threads}");
        let t = Trajectory::open(&path).unwrap();
        assert!(t.summary().actions >= 2, "threads={threads}: {}", t.summary());
        assert!(t.frames().filter(|f| f.frame.is_ok()).count() >= 2);
    }
}

#[test]
fn queued_frame_bytes_are_bounded() {
    // A slow encoder and a budget of two frames: the hot path must not queue the whole session.
    let frame_bytes = u64::from(W * H * 4);
    let slow = || Arc::new(Slow { active: AtomicUsize::new(0), peak: AtomicUsize::new(0) });
    let budget = |overflow| RecordOptions {
        encoder: slow(),
        max_queued_frame_bytes: frame_bytes * 2,
        overflow,
        ..options(None, 0)
    };
    // Dropping: every call is kept, some pixels are not, and the file says how many.
    let summary = record_screens(Sink::Memory, budget(cu_record::Overflow::DropFrames), 30);
    let t = summary.trajectory.unwrap();
    assert_eq!(t.summary().actions, 30);
    let dropped = summary.stats.dropped_frames;
    assert!(dropped > 0 && dropped < 30, "dropped {dropped}");
    assert_eq!(summary.stats.frames_stored + dropped, 30);
    assert_eq!(t.frames().filter(|f| f.frame.is_err()).count() as u64, dropped);
    // Blocking: slower, lossless.
    let summary = record_screens(Sink::Memory, budget(cu_record::Overflow::Block), 12);
    assert_eq!((summary.stats.frames_stored, summary.stats.dropped_frames), (12, 0));
    assert_screens(&summary.trajectory.unwrap(), 12);
}
