mod common;

use std::time::Duration;

use common::{record, scratch, small_frames_mock};
use cu_core::mock::MockComputer;
use cu_core::{Action, ElementId, Key, KeyChord, Modifiers, MouseButton, Point};
use cu_record::{
    Call, CallRecord, EventKind, Header, Outcome, RecordOptions, ReportOptions, Ret, Script, ScriptOptions,
    Sink, Trajectory, TrajectoryWriter,
};

mod golden {
    include!("golden/script.rs");
}

/// A trajectory with fixed timings, built directly with the writer.
fn fixed() -> Trajectory {
    let mut header = Header::new("qoi");
    header.title = Some("fixed sample".into());
    let mut w = TrajectoryWriter::create(&Sink::Memory, header).unwrap();
    let mut t = 0u64;
    let mut id = 0u64;
    fn call(w: &mut TrajectoryWriter, (t, id): (&mut u64, &mut u64), call: Call, ok: bool) {
        *t += 150_000;
        *id += 1;
        let result = if ok {
            Outcome::Ok(Ret::Unit)
        } else {
            Outcome::Err(cu_record::ErrorInfo { code: "not_found".into(), message: "x".into() })
        };
        w.push(*t, EventKind::Call(CallRecord { id: *id, call, dur_us: 1_000, result })).unwrap();
    }
    w.push(0, EventKind::StepBegin { step: 0, label: Some("open and type".into()) }).unwrap();
    call(&mut w, (&mut t, &mut id), Call::Launch { app: "MockApp".into() }, true);
    call(&mut w, (&mut t, &mut id), Call::Perform { action: Action::click(Point::new(400.0, 352.5)) }, true);
    call(&mut w, (&mut t, &mut id), Call::TypeText { text: "Hello \"world\"\n".into() }, true);
    call(
        &mut w,
        (&mut t, &mut id),
        Call::KeyChord { chord: "cmd+shift+plus".parse::<KeyChord>().unwrap() },
        true,
    );
    call(&mut w, (&mut t, &mut id), Call::Open { target: "https://example.com".into() }, false);
    w.push(t + 10, EventKind::Reasoning { text: "Confirm the dialog.".into() }).unwrap();
    call(
        &mut w,
        (&mut t, &mut id),
        Call::PerformAction { id: ElementId::new("mock:ok"), action: "AXPress".into() },
        true,
    );
    call(
        &mut w,
        (&mut t, &mut id),
        Call::Click {
            at: Point::new(10.0, 20.0),
            button: MouseButton::Right,
            count: 2,
            modifiers: Modifiers::CMD,
        },
        true,
    );
    call(
        &mut w,
        (&mut t, &mut id),
        Call::Drag {
            path: vec![Point::new(1.0, 1.0), Point::new(5.0, 9.0)],
            button: MouseButton::Left,
            duration_ms: 0,
        },
        true,
    );
    call(&mut w, (&mut t, &mut id), Call::Scroll { at: None, dx: 0.0, dy: -3.5 }, true);
    call(&mut w, (&mut t, &mut id), Call::KeyDown { key: Key::Shift, modifiers: Modifiers::NONE }, true);
    call(&mut w, (&mut t, &mut id), Call::KeyUp { key: Key::Shift, modifiers: Modifiers::NONE }, true);
    call(
        &mut w,
        (&mut t, &mut id),
        Call::SetValue { id: ElementId::new("mock:field"), value: "Sam".into() },
        true,
    );
    call(&mut w, (&mut t, &mut id), Call::Perform { action: Action::Wait { ms: 0 } }, true);
    w.push(t + 1, EventKind::StepEnd { step: 0, success: Some(true), note: None }).unwrap();
    w.finish(t + 2).unwrap().unwrap()
}

#[test]
fn stats_cover_ops_and_phases() {
    let (_, t) = record(Sink::Memory, RecordOptions::default());
    let t = t.unwrap();
    let st = t.stats();
    assert_eq!(st.per_op["capture"].count, 3);
    assert_eq!(st.per_op["perform_action"].errors, 1);
    assert_eq!(st.actions.count, 7);
    assert_eq!(st.phases.len(), 2);
    assert_eq!(st.phases[0].label.as_deref(), Some("fill the form"));
    assert_eq!(st.phases[1].success, Some(true));
    assert_eq!(st.phases[0].actions + st.phases[1].actions, 7);
    assert!(st.per_op.values().all(|l| l.p50 <= l.p90 && l.p90 <= l.p99 && l.p99 <= l.max));
    assert!(st.idle_time <= st.total);
    let text = st.to_string();
    assert!(text.contains("perform_action") && text.contains("step 1 (confirm)"), "{text}");

    let f = fixed();
    let st = f.stats();
    assert_eq!(st.actions.count, 13);
    assert_eq!(st.actions.p50, Duration::from_millis(1));
    assert_eq!(st.phases.len(), 1);
    assert_eq!(st.phases[0].action_time, Duration::from_millis(13));
}

#[test]
fn markdown_and_html_reports() {
    let opts = RecordOptions { frames_before_actions: true, ..Default::default() };
    let (_, t) = record(Sink::Memory, opts);
    let t = t.unwrap();
    let dir = scratch("report");
    let path = t.write_markdown_report(&dir, &ReportOptions::default()).unwrap();
    let md = std::fs::read_to_string(&path).unwrap();
    assert!(md.contains("### Step 0: fill the form ✅"), "{md}");
    assert!(md.contains("**reasoning:** The name field is empty"));
    assert!(md.contains("**click at (400, 352)**"));
    assert!(md.contains("**(failed)**"));
    assert!(md.contains("| capture | 3 |"));
    // One distinct screen → one thumbnail file, referenced once (unchanged screens are not repeated).
    let pngs: Vec<_> = std::fs::read_dir(dir.join("frames")).unwrap().collect();
    assert_eq!(pngs.len(), 1);
    assert_eq!(md.matches("![screen before]").count(), 1);
    let png = std::fs::read(pngs[0].as_ref().unwrap().path()).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");

    let html = t.to_html(&ReportOptions { title: Some("A <b>run</b>".into()), ..Default::default() });
    assert!(html.starts_with("<!doctype html>"));
    assert!(html.contains("<title>A &lt;b&gt;run&lt;/b&gt;</title>"));
    assert_eq!(html.matches("data:image/png;base64,").count(), 1);
    assert!(html.contains("prefers-color-scheme:dark"));
    // Without thumbnails, no images.
    let plain =
        t.to_markdown(&ReportOptions { thumbnails: false, include_observations: true, ..Default::default() });
    assert!(!plain.contains("!["));
    assert!(plain.contains("**capture MainDisplay**"));
}

#[test]
fn json_script_round_trip_and_run() {
    let (original, t) = record(Sink::Memory, RecordOptions::default());
    let t = t.unwrap();
    let script = t.to_script(&ScriptOptions { keep_timing: false, ..Default::default() });
    // The failed press is left out by default.
    assert_eq!(script.steps.len(), 6);
    assert_eq!(script.steps[0].comment.as_deref(), Some("The name field is empty; fill it, then press OK."));
    let json = script.to_json();
    let back = Script::from_json(&json).unwrap();
    assert_eq!(back, script);
    let target = small_frames_mock();
    back.run(&target.backend(), 0.0).unwrap();
    assert_eq!(target.events(), original.events());
    // Errors report the failing step.
    let mut bad = back.clone();
    bad.steps[0].op =
        cu_record::ScriptOp::Action(Action::Press { element: ElementId::new("nope"), action: None });
    assert_eq!(bad.run(&target.backend(), 0.0).unwrap_err().0, 0);
}

#[test]
fn rust_script_matches_golden_and_runs() {
    let script = fixed().to_script(&ScriptOptions::default());
    // Failed `open` dropped; delays kept (150ms gaps minus 1ms durations).
    assert_eq!(script.steps.len(), 12);
    assert_eq!(script.steps[1].delay_ms, 149);
    let code = script.to_rust("replay");
    let golden_path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/script.rs");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(golden_path, &code).unwrap();
    }
    assert_eq!(code, std::fs::read_to_string(golden_path).unwrap(), "rerun with UPDATE_GOLDEN=1 to accept");

    // The checked-in generated code compiles (it is included above) and does what the
    // JSON script does.
    let a = MockComputer::new();
    let b = MockComputer::new();
    golden::replay(&a.backend()).unwrap();
    script.run(&b.backend(), 0.0).unwrap();
    assert_eq!(a.events(), b.events());
    assert!(a.events().len() > 10);
}
