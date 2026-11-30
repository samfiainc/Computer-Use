//! `act` as a script: late-bound targets, `wait_for` steps, and stopping at the first failure,
//! against a mock app that reacts to input a little later, the way real UI does.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cu_agent::fast::{FastOptions, FastTools, ACT, OBSERVE, WAIT_FOR};
use cu_agent::{Executor, ExecutorConfig, Settle};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Element, ElementId, Key, Modifiers, Rect, TextRegion, Tree, WindowId, WindowInfo};
use serde_json::json;

fn element(role: &str, id: &str, title: &str, frame: Rect) -> Element {
    let mut e = Element::new(role);
    e.id = Some(ElementId::new(id));
    e.title = (!title.is_empty()).then(|| title.to_string());
    e.frame = Some(frame);
    if role == "AXButton" {
        e.actions = vec!["AXPress".into()];
    }
    e
}

fn tree(window_title: &str, children: Vec<Element>) -> Tree {
    let mut window = element("AXWindow", "app:window", window_title, Rect::new(100.0, 100.0, 800.0, 500.0));
    window.children = children;
    let mut root = element("AXApplication", "app:root", "Editor", Rect::new(0.0, 0.0, 1280.0, 800.0));
    root.children = vec![window];
    Tree { pid: MockComputer::PID, app_name: "Editor".into(), root, truncated: false }
}

fn editor(window_title: &str) -> Tree {
    tree(window_title, vec![element("AXButton", "app:bold", "Bold", Rect::new(120.0, 120.0, 60.0, 24.0))])
}

fn save_dialog(save_enabled: bool) -> Tree {
    let mut name = element("AXTextField", "dlg:name", "Save As", Rect::new(300.0, 300.0, 300.0, 24.0));
    name.value = Some("Untitled".into());
    let mut save = element("AXButton", "dlg:save", "Save", Rect::new(540.0, 400.0, 80.0, 28.0));
    save.enabled = save_enabled;
    tree(
        "Untitled",
        vec![
            element("AXButton", "app:bold", "Bold", Rect::new(120.0, 120.0, 60.0, 24.0)),
            name,
            element("AXButton", "dlg:saveas", "Save As…", Rect::new(300.0, 400.0, 100.0, 28.0)),
            element("AXButton", "dlg:cancel", "Cancel", Rect::new(440.0, 400.0, 80.0, 28.0)),
            save,
        ],
    )
}

fn window(title: &str) -> Vec<WindowInfo> {
    vec![WindowInfo {
        id: WindowId(1),
        pid: MockComputer::PID,
        app_name: "Editor".into(),
        title: title.into(),
        bounds: Rect::new(100.0, 100.0, 800.0, 500.0),
        layer: 0,
        on_screen: true,
    }]
}

/// An editor that opens its save dialog `delay` after cmd+s (with Save disabled for another
/// `delay` when `slow_save`), and closes it, renaming the window, when Save is pressed.
struct App {
    mock: MockComputer,
    stop: Arc<AtomicBool>,
}

impl App {
    fn start(delay: Duration, slow_save: bool) -> Self {
        let mock = MockComputer::new();
        mock.set_tree(editor("Untitled"));
        mock.set_windows(window("Untitled"));
        mock.set_text(Vec::new());
        let stop = Arc::new(AtomicBool::new(false));
        let (app, flag) = (mock.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut seen = 0;
            while !flag.load(Ordering::Relaxed) {
                let events = app.events();
                for event in &events[seen.min(events.len())..] {
                    match event {
                        InputEvent::KeyDown { key: Key::Char('s'), modifiers }
                            if *modifiers == Modifiers::CMD =>
                        {
                            std::thread::sleep(delay);
                            app.set_tree(save_dialog(!slow_save));
                            if slow_save {
                                std::thread::sleep(delay);
                                app.set_tree(save_dialog(true));
                            }
                        }
                        InputEvent::ElementAction { id, .. } if id.as_str() == "dlg:save" => {
                            std::thread::sleep(delay);
                            app.set_tree(editor("report.pdf"));
                            app.set_windows(window("report.pdf"));
                        }
                        _ => {}
                    }
                }
                seen = events.len();
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        Self { mock, stop }
    }

    fn tools(&self, settle: Settle) -> FastTools {
        let config = ExecutorConfig { settle, ..ExecutorConfig::default() };
        FastTools::new(Executor::new(self.mock.backend(), config))
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The whole save flow — shortcut, a field and a button in a dialog that is not on screen when
/// the turn is written, and the check that it worked — is one call.
#[test]
fn a_dialog_flow_runs_in_one_call() {
    for settle in [Settle::None, Settle::default()] {
        let app = App::start(Duration::from_millis(60), false);
        let mut tools = app.tools(settle);
        let seen = tools.handle(OBSERVE, &json!({})).unwrap();
        assert!(seen.text.contains("Bold") && !seen.text.contains("Save"), "{}", seen.text);
        app.mock.take_events();
        let started = Instant::now();
        let result = tools
            .handle(
                ACT,
                &json!({"actions": [
                    {"key": "cmd+s"},
                    {"set": {"role": "text field"}, "value": "report.pdf"},
                    {"click": "Save", "wait_for": {"window": "report.pdf"}}]}),
            )
            .unwrap();
        assert!(!result.is_error, "{}", result.text);
        assert!(result.text.starts_with("ok: 3 action(s) done"), "{}", result.text);
        let events = app.mock.events();
        assert!(matches!(events[0], InputEvent::KeyDown { key: Key::Char('s'), .. }));
        assert_eq!(
            events[2],
            InputEvent::SetValue { id: ElementId::new("dlg:name"), value: "report.pdf".into() }
        );
        // "Save" is the button labelled exactly that, not "Save As…".
        assert_eq!(
            events[3],
            InputEvent::ElementAction { id: ElementId::new("dlg:save"), action: "AXPress".into() }
        );
        assert_eq!(events.len(), 4);
        // The observation that comes back is the editor again, after the dialog closed.
        assert!(!result.text.contains("Cancel") || result.text.contains("- "), "{}", result.text);
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    }
}

#[test]
fn a_disabled_target_is_waited_for() {
    let app = App::start(Duration::from_millis(80), true);
    let mut tools = app.tools(Settle::None);
    let result = tools
        .handle(ACT, &json!({"actions": [{"key": "cmd+s"}, {"click": {"text": "save", "role": "button"}}], "observe": "none"}))
        .unwrap();
    assert!(!result.is_error, "{}", result.text);
    assert!(app
        .mock
        .events()
        .contains(&InputEvent::ElementAction { id: ElementId::new("dlg:save"), action: "AXPress".into() }));
}

#[test]
fn a_script_stops_at_the_first_step_that_fails() {
    let app = App::start(Duration::from_millis(20), false);
    let mut tools = app
        .tools(Settle::None)
        .with_options(FastOptions { target_timeout: Duration::from_millis(300), ..FastOptions::default() });
    // The target never appears: the step fails after its timeout, later steps do not run, and
    // the result carries the UI as it is.
    let result = tools
        .handle(ACT, &json!({"actions": [{"key": "cmd+s"}, {"click": "Export"}, {"type": "never typed"}]}))
        .unwrap();
    assert!(result.is_error);
    assert!(result.text.contains("action 2"), "{}", result.text);
    assert!(result.text.contains("no element \"export\" appeared within 300 ms"), "{}", result.text);
    assert!(result.text.contains("1 action(s) done, 1 not run"), "{}", result.text);
    assert!(
        result.text.contains("Cancel"),
        "the dialog that did open is in the observation: {}",
        result.text
    );
    assert!(!app.mock.events().iter().any(|e| matches!(e, InputEvent::TypeText(_))));

    // Two elements fit equally well: an error with the candidates, not a guess.
    let result = tools.handle(ACT, &json!({"actions": [{"click": {"role": "button"}}]})).unwrap();
    assert!(result.is_error && result.text.contains("is ambiguous"), "{}", result.text);
    assert!(
        result.text.contains("button \"Cancel\"") && result.text.contains("Use a mark number"),
        "{}",
        result.text
    );

    // A condition that does not come to hold fails its step.
    let result = tools
        .handle(
            ACT,
            &json!({"actions": [{"click": "Cancel", "wait_for": {"text": "never shown", "timeout_ms": 150}}, {"key": "tab"}]}),
        )
        .unwrap();
    assert!(result.is_error && result.text.contains("action 1"), "{}", result.text);
    assert!(result.text.contains("0 action(s) done, 1 not run"), "{}", result.text);
    // Malformed targets are argument errors.
    let result = tools.handle(ACT, &json!({"actions": [{"click": {"colour": "red"}}]})).unwrap();
    assert!(result.is_error && result.text.contains("unknown target field"), "{}", result.text);
}

#[test]
fn conditions_take_elements_and_roles_and_stand_alone() {
    let app = App::start(Duration::from_millis(40), false);
    let mut tools = app.tools(Settle::None);
    let result = tools
        .handle(
            ACT,
            &json!({"actions": [
                {"key": "cmd+s", "wait_for": {"element": "Save", "role": "button", "state": "enabled"}},
                {"wait_for": {"role": "textfield"}},
                {"click": "Save"},
                {"wait_for": {"label": "Cancel", "gone": true}}],
                "observe": "none"}),
        )
        .unwrap();
    assert!(!result.is_error, "{}", result.text);
    assert!(result.text.starts_with("ok: 4 action(s) done"), "{}", result.text);
    // The tool form takes the same input.
    let waited = tools.handle(WAIT_FOR, &json!({"element": "Bold", "role": "button"})).unwrap();
    assert!(!waited.is_error, "{}", waited.text);
    let wrong_role =
        tools.handle(WAIT_FOR, &json!({"element": "Bold", "role": "checkbox", "timeout_ms": 100})).unwrap();
    assert!(wrong_role.is_error && wrong_role.text.contains("checkbox \"bold\""), "{}", wrong_role.text);
}

#[test]
fn text_that_is_only_painted_is_found_by_ocr() {
    let app = App::start(Duration::from_millis(10), false);
    app.mock.set_text(vec![TextRegion {
        text: "Continue".into(),
        bounds: Rect::new(600.0, 500.0, 80.0, 20.0),
        confidence: 1.0,
    }]);
    let mut tools = app.tools(Settle::None);
    let result = tools.handle(ACT, &json!({"actions": [{"click": "Continue"}], "observe": "none"})).unwrap();
    assert!(!result.is_error, "{}", result.text);
    let at = cu_core::Point::new(640.0, 510.0);
    assert!(app.mock.events().contains(&InputEvent::MouseMove(at)), "{:?}", app.mock.events());
}
