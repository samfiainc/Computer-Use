mod common;

use common::{record, scratch};
use cu_core::{Action, Key, KeyChord, Modifiers, MouseButton, Point};
use cu_record::osworld::{export_osworld, import_osworld, OsWorldOptions};
use cu_record::{Call, EventKind, RecordOptions, Sink, Trajectory};
use serde_json::{json, Value};

fn actions(t: &Trajectory) -> Vec<Action> {
    t.calls()
        .filter_map(|(_, c)| match &c.call {
            Call::Perform { action } => Some(action.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn export_writes_computer_13_steps_and_screenshots() {
    let opts = RecordOptions { frames_after_actions: true, ..Default::default() };
    let (_, t) = record(Sink::Memory, opts);
    let t = t.unwrap();
    let dir = scratch("osworld-export");
    let ow = OsWorldOptions { pixels_per_point: 2.0, ..Default::default() };
    let report = export_osworld(&t, &dir, &ow).unwrap();
    assert_eq!(report.skipped, ["set mock:field = \"Sam\""]);

    let text = std::fs::read_to_string(dir.join("traj.jsonl")).unwrap();
    let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), report.steps);
    let acts: Vec<&Value> = lines.iter().map(|l| &l["action"]).collect();
    assert_eq!(
        acts,
        [
            &json!({"action_type": "CLICK", "parameters": {"button": "left", "x": 800, "y": 704}}),
            &json!({"action_type": "TYPING", "parameters": {"text": "Sam"}}),
            // Element press → click at the element's recorded centre (340, 415) in pixels.
            &json!({"action_type": "CLICK", "parameters": {"button": "left", "x": 680, "y": 830}}),
            &json!({"action_type": "HOTKEY", "parameters": {"keys": ["command", "s"]}}),
            &json!({"action_type": "MOVE_TO", "parameters": {"x": 1000, "y": 1000}}),
            &json!({"action_type": "SCROLL", "parameters": {"dx": 0, "dy": -6}}),
        ]
    );
    // Every line has OSWorld's fields; the reasoning lands on the first step; only the last is done.
    for (i, l) in lines.iter().enumerate() {
        assert_eq!(l["step_num"], json!(i + 1));
        assert!(l["action_timestamp"].as_str().unwrap().contains('@'));
        assert_eq!(l["reward"], json!(0));
        assert_eq!(l["done"], json!(i + 1 == lines.len()));
    }
    assert!(lines[0]["response"].as_str().unwrap().starts_with("The name field is empty"));
    // Screenshots follow each action (the scroll's two sub-steps share one, on the last).
    assert_eq!(report.screenshots, 5);
    assert!(lines[4].get("screenshot_file").is_none());
    let shot = lines[5]["screenshot_file"].as_str().unwrap();
    assert!(shot.starts_with("step_6_") && shot.ends_with(".png"));
    let png = std::fs::read(dir.join(shot)).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");

    // Import reverses the conversion.
    let back = import_osworld(&dir, &ow).unwrap();
    assert_eq!(
        actions(&back),
        [
            Action::click(Point::new(400.0, 352.0)),
            Action::type_text("Sam"),
            Action::click(Point::new(340.0, 415.0)),
            Action::key("cmd+s".parse::<KeyChord>().unwrap()),
            Action::MouseMove { to: Point::new(500.0, 500.0) },
            Action::Scroll { at: None, dx: 0.0, dy: 120.0 },
        ]
    );
    assert_eq!(back.summary().steps, lines.len());
    assert!(back.recovery.clean_end);
}

#[test]
fn import_reads_upstream_format() {
    // Lines in the shape lib_run_single.py writes, covering both action spaces.
    let dir = scratch("osworld-import");
    let lines = [
        json!({"step_num": 1, "action_timestamp": "20240102@030405000000", "action": {"action_type": "DOUBLE_CLICK", "parameters": {"x": 100, "y": 50}}, "response": "Open the file.", "reward": 0, "done": false, "info": {}, "screenshot_file": "step_1_20240102@030405000000.png"}),
        json!({"step_num": 2, "action_timestamp": "20240102@030406500000", "action": {"action_type": "HOTKEY", "parameters": {"keys": ["ctrl", "shift", "t"]}}, "response": "", "reward": 0, "done": false, "info": {}}),
        json!({"step_num": 3, "action_timestamp": "20240102@030407000000", "action": {"action_type": "DRAG_TO", "x": 300, "y": 400}, "response": "", "reward": 0, "done": false, "info": {}}),
        json!({"step_num": 4, "action_timestamp": "20240102@030408000000", "action": "pyautogui.click(10, 20)", "response": "", "reward": 0, "done": false, "info": {}}),
        json!({"step_num": 5, "action_timestamp": "20240102@030409000000", "action": {"action_type": "SCROLL", "parameters": {"dx": 0, "dy": 3}}, "response": "", "reward": 0, "done": false, "info": {}}),
        json!({"step_num": 6, "action_timestamp": "20240102@030410000000", "action": {"action_type": "PRESS", "parameters": {"key": "backspace"}}, "response": "", "reward": 0, "done": false, "info": {}}),
        json!({"step_num": 7, "action_timestamp": "20240102@030411000000", "action": {"action_type": "TELEPORT"}, "response": "", "reward": 0, "done": false, "info": {}}),
        json!({"step_num": 8, "action_timestamp": "20240102@030412000000", "action": "DONE", "response": "Finished.", "reward": 1, "done": true, "info": {}}),
        json!({"instruction": "Rename the file", "initial_state": "initial_state.png"}),
    ];
    let text: String = lines.iter().map(|l| l.to_string() + "\n").collect();
    std::fs::write(dir.join("traj.jsonl"), text).unwrap();
    let t = import_osworld(dir.join("traj.jsonl"), &OsWorldOptions::default()).unwrap();
    assert_eq!(t.header.title.as_deref(), Some("Rename the file"));
    assert_eq!(
        actions(&t),
        [
            Action::double_click(Point::new(100.0, 50.0)),
            Action::Key {
                chord: KeyChord::new(
                    Key::Char('t'),
                    Modifiers { ctrl: true, shift: true, ..Modifiers::NONE }
                )
            },
            Action::MouseDown { at: None, button: MouseButton::Left },
            Action::MouseUp { at: Some(Point::new(300.0, 400.0)), button: MouseButton::Left },
            Action::Scroll { at: None, dx: 0.0, dy: -60.0 },
            Action::key(Key::Delete),
        ]
    );
    // Timing comes from action_timestamp.
    let second = t.calls().nth(1).unwrap().0;
    assert_eq!(second.t_us, 1_500_000);
    let notes: Vec<(String, String)> = t
        .events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Note { text, tag } => Some((tag.clone().unwrap_or_default(), text.clone())),
            _ => None,
        })
        .collect();
    assert!(notes.contains(&("pyautogui".into(), "pyautogui.click(10, 20)".into())));
    assert!(notes.contains(&("screenshot_file".into(), "step_1_20240102@030405000000.png".into())));
    assert!(notes.contains(&("reward".into(), "1".into())));
    assert!(notes.iter().any(|(tag, text)| tag == "osworld" && text.contains("TELEPORT")));
    let last_end = t.events.iter().rev().find_map(|e| match &e.kind {
        EventKind::StepEnd { success, .. } => Some(*success),
        _ => None,
    });
    assert_eq!(last_end, Some(Some(true)));
    assert_eq!(t.summary().steps, 8);
}
