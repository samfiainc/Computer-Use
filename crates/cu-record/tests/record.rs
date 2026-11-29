mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{record, scratch, session, small_frames_mock};
use cu_core::{mock::MockComputer, Action, Frame, Point};
use cu_record::{
    Call, EventKind, FrameEncoder, FrameReason, Outcome, RawEncoder, RawImage, RecordError, RecordOptions,
    RecordingBackend, Ret, Sink, Trajectory, TreeCapture, TrimRange,
};

fn ops(t: &Trajectory) -> Vec<&'static str> {
    t.calls().map(|(_, c)| c.call.op()).collect()
}

#[test]
fn records_every_trait_call() {
    let (mock, traj) = record(Sink::Memory, RecordOptions::default());
    let t = traj.unwrap();
    assert_eq!(
        ops(&t),
        [
            "capture",
            "tree",
            "perform",
            "perform",
            "set_value",
            "capture",
            "tree",
            "perform_action",
            "perform",
            "capture",
            "recognize",
            "windows",
            "perform_action",
            "scroll"
        ]
    );
    assert!(t.recovery.clean_end);
    let s = t.summary();
    assert_eq!((s.steps, s.notes, s.errors), (2, 2, 1));
    assert_eq!(s.actions, 7);
    // Every capture returns the same pixels: one stored blob, four references (3 captures + OCR arg).
    assert_eq!((s.frames_referenced, s.unique_frames, s.stored_frames), (4, 1, 1));
    // The two trees differ (the field's value changed in between).
    assert_eq!(s.trees, 2);

    // Context snapshot first, then the step.
    assert!(matches!(t.events[0].kind, EventKind::Context(ref c) if c.frontmost.is_some()));
    // Recorded frames decode to exactly the captured pixels.
    let (_, cap) = t.calls().find(|(_, c)| c.call.op() == "capture").unwrap();
    let Outcome::Ok(Ret::Frame(fr)) = &cap.result else { panic!("capture result {:?}", cap.result) };
    let frame = t.frame(fr).unwrap();
    let original = mock.backend().screenshot().unwrap();
    assert_eq!(frame.to_rgba(), original.to_rgba());
    assert_eq!(frame.bounds, original.bounds);
    // The failed press kept its error code.
    let (_, failed) = t.calls().find(|(_, c)| !c.result.is_ok()).unwrap();
    assert!(matches!(&failed.result, Outcome::Err(e) if e.code == "stale_element"));
    // Trees are recoverable.
    let (_, tree_call) = t.calls().filter(|(_, c)| c.call.op() == "tree").nth(1).unwrap();
    let Outcome::Ok(Ret::Tree(tr)) = &tree_call.result else { panic!() };
    let tree = t.tree(tr).unwrap();
    let field = tree.root.find_by_id(&cu_core::ElementId::new("mock:field")).unwrap();
    assert_eq!(field.value.as_deref(), Some("Sam"));
    // Timestamps are monotonic within one thread.
    assert!(t.events.windows(2).all(|w| w[0].seq < w[1].seq));
}

#[test]
fn dir_packed_and_memory_layouts_agree() {
    let dir = scratch("layouts");
    let (_, mem) = record(Sink::Memory, RecordOptions::default());
    record(Sink::Dir(dir.join("run")), RecordOptions::default());
    record(Sink::Packed(dir.join("run.cutraj")), RecordOptions::default());
    let mem = mem.unwrap();
    let d = Trajectory::open(dir.join("run")).unwrap();
    let p = Trajectory::open(dir.join("run.cutraj")).unwrap();
    // Opening events.jsonl directly works too.
    let j = Trajectory::open(dir.join("run").join("events.jsonl")).unwrap();
    for t in [&d, &p, &j] {
        assert!(t.recovery.is_clean() && t.recovery.clean_end, "{:?}", t.recovery);
        assert_eq!(ops(t), ops(&mem));
        assert_eq!(t.summary().stored_frames, 1);
    }
    assert!(std::fs::read_dir(dir.join("run/frames")).unwrap().count() == 1);

    // Save across layouts, then compare event-for-event (modulo timing, which differs per run).
    d.save(&Sink::Packed(dir.join("copy.cutraj"))).unwrap();
    let copy = Trajectory::open(dir.join("copy.cutraj")).unwrap();
    assert_eq!(copy.events, d.events);
    let back = copy.save(&Sink::Memory).unwrap().unwrap();
    assert_eq!(back.events, d.events);
    let fr = first_frame(&back);
    assert_eq!(back.frame(&fr).unwrap().to_rgba(), d.frame(&fr).unwrap().to_rgba());
}

fn first_frame(t: &Trajectory) -> cu_record::FrameRef {
    t.calls()
        .find_map(|(_, c)| match &c.result {
            Outcome::Ok(Ret::Frame(f)) => Some(f.clone()),
            _ => None,
        })
        .unwrap()
}

#[test]
fn packed_recovers_from_truncation_and_corruption() {
    let dir = scratch("packed-corrupt");
    let path = dir.join("run.cutraj");
    record(Sink::Packed(path.clone()), RecordOptions::default());
    let full = Trajectory::open(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();

    // Cut the file at many points: every prefix that keeps the header opens, with a prefix of events.
    let mut last_len = 0;
    for cut in (200..bytes.len()).step_by(bytes.len() / 37 + 1) {
        let p = dir.join("cut.cutraj");
        std::fs::write(&p, &bytes[..cut]).unwrap();
        match Trajectory::open(&p) {
            Ok(t) => {
                assert!(t.recovery.truncated_tail || t.events.len() == full.events.len());
                assert!(!t.recovery.clean_end || cut == bytes.len());
                assert_eq!(t.events[..], full.events[..t.events.len()]);
                assert!(t.events.len() >= last_len);
                last_len = t.events.len();
            }
            Err(RecordError::NotATrajectory(_)) => {
                assert_eq!(last_len, 0, "header lost after events were readable")
            }
            Err(e) => panic!("cut at {cut}: {e}"),
        }
    }

    // Flip a byte inside the last event chunk: that event is skipped, others survive.
    let mut damaged = bytes.clone();
    let n = damaged.len();
    damaged[n - 12] ^= 0x55;
    let p = dir.join("flip.cutraj");
    std::fs::write(&p, &damaged).unwrap();
    let t = Trajectory::open(&p).unwrap();
    assert_eq!(t.recovery.skipped.len(), 1);
    assert_eq!(t.events.len(), full.events.len() - 1);
    assert!(!t.recovery.clean_end);

    // Damage inside the frame blob is detected on access, not at open.
    let fr = first_frame(&full);
    let blob_at = find(&bytes, &fr.hash.unwrap().to_bytes()).unwrap();
    let mut damaged = bytes.clone();
    damaged[blob_at + 40] ^= 0xff;
    std::fs::write(&p, &damaged).unwrap();
    let t = Trajectory::open(&p).unwrap();
    assert!(matches!(t.frame(&fr), Err(RecordError::Corrupt(_))));

    // Garbage appended after the last chunk is reported, not fatal.
    let mut tail = bytes.clone();
    tail.extend_from_slice(b"\x00garbage!!!!!!!");
    std::fs::write(&p, &tail).unwrap();
    let t = Trajectory::open(&p).unwrap();
    assert_eq!(t.events.len(), full.events.len());
    assert!(t.recovery.unreadable_bytes > 0);
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[test]
fn dir_recovers_partial_and_bad_lines() {
    let dir = scratch("dir-corrupt");
    let run = dir.join("run");
    record(Sink::Dir(run.clone()), RecordOptions::default());
    let full = Trajectory::open(&run).unwrap();
    let events = run.join("events.jsonl");
    let text = std::fs::read_to_string(&events).unwrap();
    let lines: Vec<&str> = text.lines().collect();

    // Simulate a crash mid-write: the last line is cut and has no newline.
    let mut cut = lines[..lines.len() - 1].join("\n");
    cut.push('\n');
    cut.push_str(&lines[lines.len() - 1][..10]);
    std::fs::write(&events, &cut).unwrap();
    let t = Trajectory::open(&run).unwrap();
    assert!(t.recovery.truncated_tail);
    assert!(!t.recovery.clean_end);
    assert_eq!(t.events.len(), full.events.len() - 1);

    // A garbled middle line is skipped and reported by line number.
    let mut bad: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
    bad[3] = "{\"seq\": 3, garbage".into();
    std::fs::write(&events, bad.join("\n") + "\n").unwrap();
    let t = Trajectory::open(&run).unwrap();
    assert_eq!(t.recovery.skipped, vec![4]);
    assert_eq!(t.events.len(), full.events.len() - 1);
    assert!(t.recovery.clean_end);

    // A missing frame blob only affects that frame.
    for f in std::fs::read_dir(run.join("frames")).unwrap() {
        std::fs::remove_file(f.unwrap().path()).unwrap();
    }
    let t = Trajectory::open(&run).unwrap();
    assert!(matches!(t.frame(&first_frame(&t)), Err(RecordError::MissingBlob(_))));
    assert_eq!(t.summary().stored_frames, 0);
}

#[test]
fn version_handling() {
    let dir = scratch("versions");
    let run = dir.join("run");
    record(Sink::Dir(run.clone()), RecordOptions::default());
    let events = run.join("events.jsonl");
    let text = std::fs::read_to_string(&events).unwrap();
    let (header, rest) = text.split_once('\n').unwrap();

    let newer_major = header.replace("\"version\":1", "\"version\":2");
    std::fs::write(&events, format!("{newer_major}\n{rest}")).unwrap();
    assert!(matches!(
        Trajectory::open(&run),
        Err(RecordError::UnsupportedVersion { found: 2, supported: 1 })
    ));

    // A newer minor with an unknown event kind and extra fields still opens.
    let newer_minor = header.replace("\"minor\":1", "\"minor\":7,\"future_field\":true");
    let extra = r#"{"seq":999,"t_us":5,"kind":"gpu_sample","load":0.3}"#;
    std::fs::write(&events, format!("{newer_minor}\n{extra}\n{rest}")).unwrap();
    let t = Trajectory::open(&run).unwrap();
    assert_eq!(t.header.minor, 7);
    assert_eq!(t.events[0].kind.name(), "gpu_sample");
    // ...and the unknown event is preserved when saved.
    let copy = t.save(&Sink::Memory).unwrap().unwrap();
    assert_eq!(copy.events[0], t.events[0]);

    std::fs::write(&events, "{\"format\":\"something-else\",\"version\":1}\n").unwrap();
    assert!(matches!(Trajectory::open(&run), Err(RecordError::NotATrajectory(_))));
    let junk = dir.join("junk.bin");
    std::fs::write(&junk, b"\x00\x01\x02").unwrap();
    assert!(matches!(Trajectory::open(&junk), Err(RecordError::NotATrajectory(_))));
}

#[test]
fn before_after_frames_and_sampling() {
    let mock = small_frames_mock();
    let opts =
        RecordOptions { frames_before_actions: true, frames_after_actions: true, ..Default::default() };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, opts).unwrap();
    b.perform(&Action::click(Point::new(1.0, 1.0))).unwrap();
    let t = rec.finish().unwrap().trajectory.unwrap();
    let frames: Vec<_> = t
        .events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Frame(f) => Some((f.reason, f.call)),
            _ => None,
        })
        .collect();
    let (_, click) = t.calls().next().unwrap();
    assert_eq!(frames, [(FrameReason::Before, Some(click.id)), (FrameReason::After, Some(click.id))]);
    // Before, call, after — in that order.
    let kinds: Vec<_> = t.events.iter().map(|e| e.kind.name()).collect();
    assert_eq!(kinds, ["context", "frame", "call", "frame", "end"]);

    // Sampling: a long min interval stores only the first frame; a budget caps the count.
    let opts = RecordOptions { min_frame_interval: Duration::from_secs(3600), ..Default::default() };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, opts).unwrap();
    for i in 0..5u8 {
        mock.set_frame(Frame::new(2, 2, 8, cu_core::PixelFormat::Bgra8, MockComputer::DISPLAY, vec![i; 16]));
        b.screenshot().unwrap();
    }
    let t = rec.finish().unwrap().trajectory.unwrap();
    let s = t.summary();
    assert_eq!((s.frames_referenced, s.unique_frames, s.stored_frames), (5, 5, 1));

    let opts =
        RecordOptions { max_stored_frames: Some(2), trees: TreeCapture::HashOnly, ..Default::default() };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, opts).unwrap();
    for i in 0..5u8 {
        mock.set_frame(Frame::new(2, 2, 8, cu_core::PixelFormat::Bgra8, MockComputer::DISPLAY, vec![i; 16]));
        b.screenshot().unwrap();
        b.accessibility.tree(&Default::default()).unwrap();
    }
    let t = rec.finish().unwrap().trajectory.unwrap();
    let s = t.summary();
    assert_eq!((s.unique_frames, s.stored_frames, s.trees), (5, 2, 1));
    let (_, tc) = t.calls().find(|(_, c)| c.call.op() == "tree").unwrap();
    let Outcome::Ok(Ret::Tree(tr)) = &tc.result else { panic!() };
    assert!(tr.hash.is_some() && !tr.stored);
    assert!(t.tree(tr).is_err());
}

/// An encoder slow enough to back up the channel.
struct Slow;
impl FrameEncoder for Slow {
    fn name(&self) -> &str {
        "raw"
    }
    fn encode(&self, frame: &Frame, out: &mut Vec<u8>) -> cu_record::Result<()> {
        std::thread::sleep(Duration::from_millis(20));
        RawEncoder.encode(frame, out)
    }
    fn decode(&self, bytes: &[u8]) -> cu_record::Result<RawImage> {
        RawEncoder.decode(bytes)
    }
}

#[test]
fn backpressure_drops_frames_but_keeps_calls() {
    let mock = MockComputer::new();
    let opts = RecordOptions { channel_capacity: 2, encoder: Arc::new(Slow), ..Default::default() };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, opts).unwrap();
    for i in 0..40u8 {
        mock.set_frame(Frame::new(4, 4, 16, cu_core::PixelFormat::Bgra8, MockComputer::DISPLAY, vec![i; 64]));
        b.screenshot().unwrap();
        b.input.mouse_move(Point::new(f64::from(i), 0.0)).unwrap();
    }
    let summary = rec.finish().unwrap();
    let t = summary.trajectory.unwrap();
    assert_eq!(t.calls().count(), 80, "calls are never dropped");
    let dropped: u64 =
        t.events.iter().map(|e| if let EventKind::Dropped { frames } = e.kind { frames } else { 0 }).sum();
    assert!(dropped > 0, "the slow encoder should have forced drops");
    let unstored = t
        .calls()
        .filter(|(_, c)| matches!(&c.result, Outcome::Ok(Ret::Frame(f)) if f.hash.is_none()))
        .count() as u64;
    assert_eq!(unstored, dropped);

    // Blocking mode is lossless.
    let opts = RecordOptions {
        channel_capacity: 1,
        encoder: Arc::new(Slow),
        overflow: cu_record::Overflow::Block,
        ..Default::default()
    };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, opts).unwrap();
    for i in 0..5u8 {
        mock.set_frame(Frame::new(4, 4, 16, cu_core::PixelFormat::Bgra8, MockComputer::DISPLAY, vec![i; 64]));
        b.screenshot().unwrap();
    }
    let t = rec.finish().unwrap().trajectory.unwrap();
    assert_eq!(t.summary().stored_frames, 5);
}

#[test]
fn recorder_lifecycle() {
    let mock = small_frames_mock();
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, RecordOptions::default()).unwrap();
    let r2 = rec.clone();
    session(&b, &rec);
    r2.flush().unwrap();
    rec.finish().unwrap();
    // After finish the backend keeps working, unrecorded.
    b.perform(&Action::click(Point::new(3.0, 3.0))).unwrap();
    assert!(!r2.is_active());
    assert!(matches!(r2.flush(), Err(RecordError::Closed)));
    assert!(matches!(r2.finish(), Err(RecordError::Closed)));
    // Results pass through unchanged.
    assert_eq!(b.screenshot().unwrap().width, 320);
}

#[test]
fn trim_and_merge() {
    let (_, t) = record(Sink::Memory, RecordOptions::default());
    let t = t.unwrap();
    let step1 = t.trim(TrimRange::Steps(1..=1));
    assert_eq!(step1.events.first().unwrap().t_us, 0);
    assert!(matches!(step1.events.first().unwrap().kind, EventKind::StepBegin { step: 1, .. }));
    assert!(matches!(step1.events[step1.events.len() - 2].kind, EventKind::StepEnd { step: 1, .. }));
    assert_eq!(step1.summary().steps, 1);
    // Blobs remain reachable after trimming.
    let fr = first_frame(&step1);
    step1.frame(&fr).unwrap();
    let by_seq = t.trim(TrimRange::Seq(0..3));
    assert_eq!(by_seq.events.len(), 4); // 3 + end
    let early = t.trim(TrimRange::Time(Duration::ZERO..Duration::from_secs(3600)));
    assert_eq!(early.events.len(), t.events.len());

    let merged = Trajectory::merge(&[t.clone(), step1.clone()], Duration::from_millis(500)).unwrap();
    let s = merged.summary();
    assert_eq!(s.calls, t.summary().calls + step1.summary().calls);
    assert_eq!(s.steps, 3);
    let ids: std::collections::HashSet<u64> = merged.calls().map(|(_, c)| c.id).collect();
    assert_eq!(ids.len(), s.calls, "call ids stay unique");
    assert!(merged.events.windows(2).all(|w| w[0].seq + 1 == w[1].seq && w[0].t_us <= w[1].t_us + 1_000_000));
    let second_start =
        merged.events.iter().filter(|e| matches!(e.kind, EventKind::StepBegin { .. })).nth(2).unwrap();
    assert!(second_start.t_us >= t.duration().as_micros() as u64 + 500_000);
    assert_eq!(merged.events.iter().filter(|e| matches!(e.kind, EventKind::End(_))).count(), 1);
    // Saving a merged trajectory copies blobs from every source.
    let dir = scratch("merge");
    merged.save(&Sink::Dir(dir.join("m"))).unwrap();
    let back = Trajectory::open(dir.join("m")).unwrap();
    assert_eq!(back.events, merged.events);
    back.frame(&first_frame(&back)).unwrap();
    assert!(merged.calls().any(|(_, c)| matches!(c.call, Call::Recognize { .. })));
}

#[test]
fn handles_are_thread_safe_and_concurrent_calls_are_recorded() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<cu_record::Recorder>();
    send_sync::<Trajectory>();
    send_sync::<cu_record::ReplayHandle>();
    send_sync::<cu_record::ReplayControl>();
    fn send<T: Send>() {}
    send::<cu_record::Replayer>();
    send::<cu_record::TrajectoryWriter>();

    let mock = small_frames_mock();
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, RecordOptions::default()).unwrap();
    std::thread::scope(|s| {
        for t in 0..4 {
            let b = b.clone();
            let rec = rec.clone();
            s.spawn(move || {
                for i in 0..50 {
                    b.input.mouse_move(Point::new(f64::from(t), f64::from(i))).unwrap();
                    if i % 10 == 0 {
                        rec.note(format!("thread {t} at {i}"));
                    }
                }
            });
        }
    });
    let t = rec.finish().unwrap().trajectory.unwrap();
    let ids: std::collections::HashSet<u64> = t.calls().map(|(_, c)| c.id).collect();
    assert_eq!(ids.len(), 200);
    assert_eq!(t.summary().notes, 20);
    assert_eq!(mock.events().len(), 200);
}
