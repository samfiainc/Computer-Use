//! Privacy: what reaches the disk under each redaction policy, and scrubbing after the fact.

mod common;

use std::path::Path;
use std::sync::Arc;

use common::scratch;
use cu_core::{
    mock::MockComputer, Action, Backend, Element, ElementId, Key, KeyChord, Modifiers, Point, Rect, Tree,
    TreeOptions,
};
use cu_record::{
    Call, EventKind, Outcome, RecordOptions, RecordingBackend, Redaction, ReplayBackend, ReplayOptions,
    Replayer, ReplayerOptions, Ret, ScriptOptions, ScrubOptions, Sink, StepStatus, TextPolicy, Trajectory,
};

const PASSWORD: &str = "correct horse battery staple";
const TYPED: &str = "meet me at 4pm";

/// A login window: a name field, a password field (secure), and a button.
fn login_mock() -> MockComputer {
    let mock = MockComputer::new();
    mock.set_frame(MockComputer::test_pattern(64, 40, MockComputer::DISPLAY));
    let mut name = Element::new("AXTextField");
    name.id = Some(ElementId::new("name"));
    name.value = Some("sam@example.com".into());
    name.frame = Some(Rect::new(100.0, 60.0, 200.0, 20.0));
    let mut pw = Element::new("AXTextField");
    pw.subrole = Some("AXSecureTextField".into());
    pw.id = Some(ElementId::new("pw"));
    pw.value = Some(PASSWORD.into());
    pw.frame = Some(Rect::new(100.0, 100.0, 200.0, 20.0));
    let mut root = Element::new("AXWindow");
    root.id = Some(ElementId::new("win"));
    root.frame = Some(Rect::new(0.0, 0.0, 400.0, 300.0));
    root.children = vec![name, pw];
    mock.set_tree(Tree { pid: MockComputer::PID, app_name: "Login".into(), root, truncated: false });
    mock
}

/// Log in: type a note, then the password by text, by keys, and by set_value.
fn login(b: &Backend) {
    b.screenshot().unwrap();
    b.accessibility.tree(&TreeOptions::default()).unwrap();
    b.perform(&Action::click(Point::new(150.0, 70.0))).unwrap();
    b.perform(&Action::type_text(TYPED)).unwrap();
    b.accessibility.element(&ElementId::new("pw")).unwrap();
    b.perform(&Action::click(Point::new(150.0, 110.0))).unwrap();
    b.perform(&Action::type_text(PASSWORD)).unwrap();
    b.input.key_chord(KeyChord::new(Key::Char('Z'), Modifiers::SHIFT)).unwrap();
    b.input.key_chord(KeyChord::new(Key::Return, Modifiers::NONE)).unwrap();
    b.accessibility.set_value(&ElementId::new("pw"), PASSWORD).unwrap();
    b.accessibility.set_value(&ElementId::new("name"), "sam@example.com").unwrap();
    let frame = b.screenshot().unwrap();
    b.recognize_text(&frame).unwrap();
}

fn record_login(sink: Sink, redaction: Redaction) -> (MockComputer, Option<Trajectory>) {
    let mock = login_mock();
    let opts = RecordOptions { redaction, ..RecordOptions::default() };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), sink, opts).unwrap();
    rec.reasoning("Type the note, then log in.");
    login(&b);
    let t = rec.finish().unwrap().trajectory;
    (mock, t)
}

/// Every byte under `path` (a file or a directory tree), concatenated.
fn all_bytes(path: &Path) -> Vec<u8> {
    if path.is_file() {
        return std::fs::read(path).unwrap();
    }
    let mut out = Vec::new();
    let mut entries: Vec<_> = std::fs::read_dir(path).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for p in entries {
        out.extend(all_bytes(&p));
    }
    out
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

fn typed_texts(t: &Trajectory) -> Vec<String> {
    t.calls()
        .filter_map(|(_, c)| match &c.call {
            Call::Perform { action: Action::TypeText { text } } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn default_recording_keeps_typed_text_and_secrets_off_disk() {
    let dir = scratch("privacy-default");
    for (name, sink) in
        [("dir", Sink::Dir(dir.join("run"))), ("packed", Sink::Packed(dir.join("run.cutraj")))]
    {
        let (mock, _) = record_login(sink.clone(), Redaction::default());
        // The machine got the real input.
        let events = format!("{:?}", mock.events());
        assert!(events.contains(PASSWORD) && events.contains(TYPED));
        let path = match &sink {
            Sink::Dir(p) | Sink::Packed(p) => p.clone(),
            Sink::Memory => unreachable!(),
        };
        let bytes = all_bytes(&path);
        assert!(!contains(&bytes, PASSWORD), "{name}: password on disk");
        assert!(!contains(&bytes, TYPED), "{name}: typed text on disk");
        assert!(!contains(&bytes, "\"Z\""), "{name}: a key typed into the password field is on disk");
        // What is deliberately kept: non-secure element values, and non-text keys.
        assert!(contains(&bytes, "sam@example.com") && contains(&bytes, "return"));

        let t = Trajectory::open(&path).unwrap();
        let texts = typed_texts(&t);
        assert!(texts[0].starts_with("[redacted:"), "{texts:?}");
        assert_eq!(texts[1], "[redacted]", "typed into the secure field: elided, not hashed");
        let sets: Vec<_> = t
            .calls()
            .filter_map(|(_, c)| match &c.call {
                Call::SetValue { id, value } => Some((id.as_str().to_string(), value.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(sets[0], ("pw".to_string(), "[redacted]".to_string()));
        assert!(sets[1].1.starts_with("[redacted:"));
        assert_eq!(t.header.meta["redaction"]["typed_text"], "hash");
        assert_eq!(t.header.meta["redaction"]["secure_fields"], true);
    }
}

#[test]
fn redacted_recordings_still_replay_and_detect_different_text() {
    let (_, t) = record_login(Sink::Memory, Redaction::default());
    let t = Arc::new(t.unwrap());
    // The same session matches exactly, in strict mode, without the file knowing the text.
    let (b, handle) = ReplayBackend::serve(t.clone(), ReplayOptions::strict());
    login(&b);
    assert!(handle.report().is_exact(), "{:?}", handle.report());
    // Different text where a hash was recorded is a divergence...
    let (b, handle) = ReplayBackend::serve(t.clone(), ReplayOptions::strict());
    b.perform(&Action::click(Point::new(150.0, 70.0))).unwrap();
    assert!(b.perform(&Action::type_text("something else")).is_err());
    assert_eq!(handle.report().divergences.len(), 1);
    // ...while elided text (the password) matches anything.
    b.perform(&Action::type_text(TYPED)).unwrap();
    b.perform(&Action::click(Point::new(150.0, 110.0))).unwrap();
    b.perform(&Action::type_text("not the password")).unwrap();
    // Keys typed into it match any character, but the modifiers still have to agree.
    assert!(b.input.key_chord(KeyChord::new(Key::Char('q'), Modifiers::NONE)).is_err());
    b.input.key_chord(KeyChord::new(Key::Char('q'), Modifiers::SHIFT)).unwrap();

    // Re-executing on a live machine cannot type what was never stored: such steps are skipped
    // with a reason, never typed as the marker.
    let target = login_mock();
    let mut replayer = Replayer::new(t.clone(), ReplayerOptions { speed: 0.0, ..Default::default() });
    let run = replayer.run(&target.backend());
    let skipped = run
        .outcomes
        .iter()
        .filter(|o| matches!(&o.status, StepStatus::Skipped(why) if why.contains("redacted")))
        .count();
    assert_eq!(skipped, 5, "{:?}", run.outcomes);
    assert!(!format!("{:?}", target.events()).contains("redacted"));
    let script = t.to_script(&ScriptOptions::default());
    let err = script.run(&login_mock().backend(), 0.0).unwrap_err();
    assert!(matches!(err.1, cu_core::Error::InvalidArgument(_)), "{err:?}");
}

#[test]
fn policies_are_selectable() {
    let (_, t) = record_login(Sink::Memory, Redaction::keep_text());
    let t = t.unwrap();
    let json: String = t.events.iter().map(|e| e.to_json().unwrap()).collect();
    assert!(json.contains(TYPED), "keep_text keeps ordinary typing");
    assert!(!json.contains(PASSWORD), "but never the password");
    let tree_json: String = t
        .calls()
        .filter_map(|(_, c)| match &c.result {
            Outcome::Ok(Ret::Tree(r)) => Some(serde_json::to_string(&t.tree(r).unwrap()).unwrap()),
            _ => None,
        })
        .collect();
    assert!(!tree_json.contains(PASSWORD) && tree_json.contains("sam@example.com"));

    let (_, t) = record_login(Sink::Memory, Redaction::none());
    let json: String = t.unwrap().events.iter().map(|e| e.to_json().unwrap()).collect();
    assert!(json.contains(PASSWORD) && json.contains(TYPED), "none() stores everything");

    let (_, t) = record_login(Sink::Memory, Redaction::strict());
    let t = t.unwrap();
    assert!(typed_texts(&t).iter().all(|x| x == "[redacted]"));
    let strict = Redaction { element_values: TextPolicy::Hash, ..Redaction::default() };
    let (_, t) = record_login(Sink::Memory, strict);
    let t = t.unwrap();
    for (_, c) in t.calls() {
        if let Outcome::Ok(Ret::Tree(r)) = &c.result {
            assert!(!serde_json::to_string(&t.tree(r).unwrap()).unwrap().contains("sam@example.com"));
        }
    }
}

#[test]
fn frame_regions_are_painted_before_anything_is_stored() {
    let dir = scratch("privacy-frames");
    // The password field, as the caller-supplied policy sees it.
    let secret = Rect::new(100.0, 100.0, 200.0, 20.0);
    let redaction = Redaction::default().with_frame_regions(move |_| vec![secret]);
    let path = dir.join("run.cutraj");
    let (mock, _) = record_login(Sink::Packed(path.clone()), redaction);
    mock.set_text(vec![]);
    let t = Trajectory::open(&path).unwrap();
    let original = MockComputer::test_pattern(64, 40, MockComputer::DISPLAY);
    let mut seen = 0;
    for item in t.frames() {
        let f = item.frame.unwrap();
        seen += 1;
        // 64x40 px over 1280x800 pt: 0.05 px/pt, so the rect covers x 5..15, y 5..6.
        for y in 0..40 {
            for x in 0..64 {
                let inside = (5..15).contains(&x) && (5..6).contains(&y);
                let want = if inside { [0, 0, 0, 255] } else { original.rgba(x, y) };
                assert_eq!(f.rgba(x, y), want, "({x}, {y})");
            }
        }
    }
    assert_eq!(seen, 3, "two captures and the recognized frame");
    // The recognized frame and the capture it came from are the same stored blob, and a replay
    // serves the painted frame, whose recognition result is found again.
    assert_eq!(t.summary().unique_frames, 1);
    let (b, handle) = ReplayBackend::serve(Arc::new(t), ReplayOptions::strict());
    assert_eq!(b.screenshot().unwrap().rgba(5, 5), [0, 0, 0, 255]);
    handle.reset();
    login(&b);
    assert!(handle.report().is_exact(), "{:?}", handle.report());
}

#[test]
fn ocr_text_under_a_redacted_region_is_dropped() {
    let mock = login_mock();
    mock.set_text(vec![
        cu_core::TextRegion {
            text: "hunter2".into(),
            bounds: Rect::new(110.0, 102.0, 60.0, 14.0),
            confidence: 1.0,
        },
        cu_core::TextRegion {
            text: "Sign in".into(),
            bounds: Rect::new(110.0, 200.0, 60.0, 14.0),
            confidence: 1.0,
        },
    ]);
    let redaction = Redaction::default().with_frame_regions(|_| vec![Rect::new(100.0, 100.0, 200.0, 20.0)]);
    let opts = RecordOptions { redaction, ..RecordOptions::default() };
    let (b, rec) = RecordingBackend::wrap(mock.backend(), Sink::Memory, opts).unwrap();
    let frame = b.screenshot().unwrap();
    // The caller still gets everything.
    assert_eq!(b.recognize_text(&frame).unwrap().len(), 2);
    let t = rec.finish().unwrap().trajectory.unwrap();
    let json: String = t.events.iter().map(|e| e.to_json().unwrap()).collect();
    assert!(!json.contains("hunter2") && json.contains("Sign in"));
}

#[test]
fn scrub_rewrites_an_existing_trajectory() {
    let dir = scratch("privacy-scrub");
    let raw = dir.join("raw.cutraj");
    record_login(Sink::Packed(raw.clone()), Redaction::none());
    let raw_bytes = all_bytes(&raw);
    assert!(contains(&raw_bytes, PASSWORD) && contains(&raw_bytes, TYPED));
    let original = Trajectory::open(&raw).unwrap();

    // Default policy plus a literal and a painted region, into each layout.
    let secret = Rect::new(100.0, 100.0, 200.0, 20.0);
    let opts = ScrubOptions {
        redaction: Redaction::default().with_frame_regions(move |_| vec![secret]),
        literals: vec!["sam@example.com".into(), "log in".into()],
        ..ScrubOptions::default()
    };
    for sink in [Sink::Dir(dir.join("clean")), Sink::Packed(dir.join("clean.cutraj"))] {
        original.scrub(&opts, &sink).unwrap();
        let path = match &sink {
            Sink::Dir(p) | Sink::Packed(p) => p.clone(),
            Sink::Memory => unreachable!(),
        };
        let bytes = all_bytes(&path);
        for secret in [PASSWORD, TYPED, "sam@example.com", "log in"] {
            assert!(!contains(&bytes, secret), "{secret:?} survived the scrub into {}", path.display());
        }
        let clean = Trajectory::open(&path).unwrap();
        assert!(clean.recovery.is_clean() && clean.recovery.clean_end);
        assert_eq!(clean.events.len(), original.events.len());
        assert_eq!(clean.summary().actions, original.summary().actions);
        assert_eq!(clean.header.meta["scrubbed"], true);
        assert_eq!(clean.header.meta["redaction"]["frames"], true);
        assert!(clean.events.iter().any(
            |e| matches!(&e.kind, EventKind::Reasoning { text } if text == "Type the note, then [redacted].")
        ));
        // Frames were repainted and re-stored under new hashes; the originals are not copied.
        let mut frames = 0;
        for item in clean.frames() {
            assert_eq!(item.frame.unwrap().rgba(5, 5), [0, 0, 0, 255]);
            frames += 1;
        }
        assert_eq!(frames, 3);
        let old: Vec<_> = original.frames().filter_map(|f| f.frame_ref.hash).collect();
        assert!(clean.frames().all(|f| !old.contains(&f.frame_ref.hash.unwrap())));
        // The scrubbed copy still replays the session.
        let (b, handle) = ReplayBackend::serve(Arc::new(clean), ReplayOptions::strict());
        login(&b);
        assert!(handle.report().is_exact(), "{:?}", handle.report());
    }

    // Dropping everything heavy.
    let opts = ScrubOptions {
        redaction: Redaction::strict(),
        drop_frames: true,
        drop_trees: true,
        drop_annotations: true,
        ..ScrubOptions::default()
    };
    let bare = original.scrub(&opts, &Sink::Memory).unwrap().unwrap();
    let s = bare.summary();
    assert_eq!((s.stored_frames, s.unique_frames, s.trees), (0, 0, 0));
    assert!(bare.frames().all(|f| f.frame_ref.hash.is_none() && f.frame.is_err()));
    let json: String = bare.events.iter().map(|e| e.to_json().unwrap()).collect();
    assert!(!json.contains("Type the note") && !json.contains(PASSWORD) && !json.contains(TYPED));

    // Scrubbing is idempotent and never loosens: a second pass with weaker settings changes no text.
    let once = original.scrub(&ScrubOptions::default(), &Sink::Memory).unwrap().unwrap();
    let weak = ScrubOptions { redaction: Redaction::none(), ..ScrubOptions::default() };
    let twice = once.scrub(&weak, &Sink::Memory).unwrap().unwrap();
    assert_eq!(typed_texts(&once), typed_texts(&twice));
    assert_eq!(twice.header.meta["redaction"]["typed_text"], "hash");

    // A literal that collides with the format's own vocabulary removes the event rather than
    // corrupting it or leaving the literal behind.
    let opts = ScrubOptions {
        redaction: Redaction::none(),
        literals: vec!["type_text".into()],
        ..ScrubOptions::default()
    };
    let odd = original.scrub(&opts, &Sink::Memory).unwrap().unwrap();
    assert_eq!(odd.events.len(), original.events.len());
    assert!(odd.events.iter().all(|e| !e.to_json().unwrap().contains("type_text")));
    assert!(odd
        .events
        .iter()
        .any(|e| matches!(&e.kind, EventKind::Note { tag: Some(t), .. } if t == "scrub")));
}
