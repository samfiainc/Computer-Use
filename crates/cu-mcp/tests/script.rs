//! Scripting a task in few model turns: every action settles on its own (returning when the
//! screen has reacted and gone quiet, never after a fixed delay), targets named by text and role
//! are looked up when their step runs, and a batch is a script that stops at the first failed
//! step. Everything runs against a scripted app on a virtual clock, so the timings asserted
//! here are exact properties of the tool layer, not of the machine running the tests.
#![cfg(feature = "wait")]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::app::{blank, App, Input, SCREEN};
use common::{quiet, settling, text, Client};
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Backend, Element, ElementId, Key, Point, Rect, TextRegion, Tree};
use cu_mcp::cu_wait::Clock as _;
use cu_mcp::{Config, Server};
use serde_json::{json, Value};

const MS: Duration = Duration::from_millis(1);

fn element(role: &str, title: &str, frame: Rect) -> Element {
    let mut e = Element::new(role);
    e.id = Some(ElementId::new(format!("{role}/{title}")));
    e.title = Some(title.to_string());
    e.frame = Some(frame);
    e
}

/// An app with one window holding `children`.
fn tree(children: Vec<Element>) -> Tree {
    let mut window = element("AXWindow", "Example Domain", SCREEN);
    window.children = children;
    let mut root = Element::new("AXApplication");
    root.id = Some(ElementId::new("app"));
    root.title = Some("Browser".into());
    root.children = vec![window];
    Tree { pid: MockComputer::PID, app_name: "Browser".into(), root, truncated: false }
}

/// A server over `app` on its virtual clock, with points equal to screenshot pixels.
fn serve_with(app: &Arc<App>, config: Config, backend: Backend) -> Client {
    let waiter = Server::default_waiter(backend.clone()).with_clock(Arc::new(app.clock.clone()));
    let server = Server::new(backend, Config { max_dimension: 320, ..config }).with_waiter(waiter);
    Client::with_server(app.mock.clone(), server)
}

fn serve(app: &Arc<App>) -> Client {
    serve_with(app, settling(), app.backend())
}

fn mouse_downs(app: &App) -> Vec<Point> {
    app.mock
        .events()
        .into_iter()
        .filter_map(|e| match e {
            InputEvent::MouseDown { at, .. } => Some(at),
            _ => None,
        })
        .collect()
}

#[test]
fn an_action_returns_when_the_screen_has_reacted_and_gone_quiet() {
    let app = App::new();
    // Every click repaints 30 ms later, and again 40 ms after that.
    app.on_input(|app, input| {
        if matches!(input, Input::MouseDown(_)) {
            app.later(30 * MS, |a| a.repaint(Rect::new(0.0, 0.0, 100.0, 50.0), 200));
            app.later(70 * MS, |a| a.repaint(Rect::new(0.0, 0.0, 100.0, 50.0), 100));
        }
    });
    let mut c = serve(&app);
    let r = c.ok("click", json!({ "x": 10, "y": 10 }));
    let t = text(&r);
    assert!(t.starts_with("clicked (10, 10) = (10, 10) pt; settled after "), "{t}");
    assert!(t.ends_with(" ms; screen changed"), "{t}");
    // 70 ms until the last repaint, 100 ms of quiet, and at most one poll interval of slack.
    let elapsed = app.clock.now();
    assert!(elapsed >= 170 * MS && elapsed <= 240 * MS, "{elapsed:?}");
    assert_eq!(r["content"].as_array().unwrap().len(), 1, "no observation unless asked");

    // An action nothing reacts to costs the reaction window, no more, and says so.
    let before = app.clock.now();
    let r = c.ok("press_key", json!({ "key": "tab" }));
    assert_eq!(text(&r), "pressed tab; no visible change");
    assert_eq!(app.clock.now() - before, 250 * MS);
}

#[test]
fn settling_is_configurable_per_call_and_per_server() {
    let app = App::new();
    let mut c = serve(&app);
    // Off for one call: no wait, no words.
    assert_eq!(text(&c.ok("press_key", json!({ "key": "tab", "settle": false }))), "pressed tab");
    assert_eq!(app.clock.now(), Duration::ZERO);
    // Other timings for one call.
    // With nothing changing, the wait is the reaction window (or the quiet period, if longer).
    let r = c.ok("press_key", json!({ "key": "tab", "settle": { "react_ms": 40, "quiet_ms": 40 } }));
    assert_eq!(text(&r), "pressed tab; no visible change");
    assert_eq!(app.clock.now(), 40 * MS);
    // A screen that never stops changing is cut off at the cap.
    let ticking = app.clone();
    fn tick(app: &Arc<App>, n: u8) {
        app.repaint(Rect::new(0.0, 0.0, 50.0, 50.0), n);
        app.later(20 * MS, move |a| tick(a, n.wrapping_add(1)));
    }
    tick(&ticking, 0);
    let before = app.clock.now();
    let r = c.ok("press_key", json!({ "key": "tab", "settle": { "max_ms": 300 } }));
    assert_eq!(text(&r), "pressed tab; not settled after 300 ms; screen still changing");
    assert_eq!(app.clock.now() - before, 300 * MS);
    assert!(c.tool_error("press_key", json!({ "key": "tab", "settle": "soon" })).contains("settle must be"));
    assert!(c
        .tool_error("press_key", json!({ "key": "tab", "settle": { "ms": 5 } }))
        .contains("settle must be"));

    // Off for the server, on for one call.
    let app = App::new();
    let mut c = serve_with(&app, quiet(), app.backend());
    assert_eq!(text(&c.ok("press_key", json!({ "key": "tab" }))), "pressed tab");
    assert_eq!(app.clock.now(), Duration::ZERO);
    assert_eq!(
        text(&c.ok("press_key", json!({ "key": "tab", "settle": true }))),
        "pressed tab; no visible change"
    );
    assert_eq!(app.clock.now(), 250 * MS);
}

/// A screen that hands out different pixels under one sequence number: by cu-core's contract
/// an equal sequence means the same frame, so the settle must not look at the pixels.
#[test]
fn frames_with_an_equal_sequence_are_unchanged_without_comparing_pixels() {
    use cu_core::{CaptureOptions, DisplayInfo, Frame, ScreenCapture};
    struct Liar(AtomicUsize);
    impl ScreenCapture for Liar {
        fn displays(&self) -> cu_core::Result<Vec<DisplayInfo>> {
            MockComputer::new().displays()
        }
        fn capture(&self, _: &CaptureOptions) -> cu_core::Result<Frame> {
            let n = self.0.fetch_add(1, Ordering::SeqCst) as u8;
            let mut frame = cu_mcp::cu_wait::testing::solid(64, 40, SCREEN, [n, n, n, 255]);
            frame.sequence = 7;
            Ok(frame)
        }
    }
    let mock = MockComputer::new();
    let liar = Arc::new(Liar(AtomicUsize::new(0)));
    let backend = Backend { screen: liar.clone(), ..mock.backend() };
    let config = Config { settle_reaction_ms: 60, ..settling() };
    let mut c = Client::with_server(mock, Server::new(backend, config));
    assert_eq!(text(&c.ok("press_key", json!({ "key": "tab" }))), "pressed tab; no visible change");
    assert!(liar.0.load(Ordering::SeqCst) >= 2, "the screen was polled");
}

#[test]
fn a_target_is_found_by_text_and_role_when_the_step_runs() {
    let app = App::new();
    let save = Rect::new(200.0, 150.0, 60.0, 20.0);
    app.mock.set_tree(tree(vec![
        element("AXButton", "Save", save),
        element("AXButton", "Save As…", Rect::new(120.0, 150.0, 70.0, 20.0)),
        element("AXMenuItem", "Save", Rect::new(10.0, 10.0, 60.0, 16.0)),
        element("AXTextField", "Name", Rect::new(20.0, 100.0, 200.0, 20.0)),
    ]));
    let mut c = serve_with(&app, quiet(), app.backend());
    // Text and role name exactly one element; the click lands on its centre.
    let r = c.ok("click", json!({ "target": { "text": "Save", "role": "button" } }));
    assert_eq!(text(&r), "clicked button \"Save\" = (230, 160) pt");
    assert_eq!(mouse_downs(&app), [save.center()]);
    // Text alone is ambiguous between the button and the menu item ("Save As…" merely contains
    // it): an error with the candidates, and no click.
    let e = c.tool_error("click", json!({ "target": "save" }));
    assert!(e.starts_with("target \"save\" is ambiguous; nothing was done."), "{e}");
    assert!(
        e.contains("button \"Save\"") && e.contains("menuitem \"Save\"") && !e.contains("Save As"),
        "{e}"
    );
    assert_eq!(mouse_downs(&app).len(), 1);
    // The listing's indices work as `element`.
    let line = e.lines().find(|l| l.contains("menuitem")).unwrap();
    let index: u64 = line.trim_start_matches('[').split(']').next().unwrap().parse().unwrap();
    c.ok("click", json!({ "element": index }));
    assert_eq!(mouse_downs(&app)[1], Point::new(40.0, 18.0));
    // `name` is accepted for `text`; a contained match is fine when it is the only one.
    c.ok("click", json!({ "target": { "name": "save as" } }));
    // Element tools take targets too, and type_text clicks its target first.
    let r = c.ok("set_value", json!({ "target": { "role": "textfield" }, "value": "a.pdf" }));
    assert_eq!(text(&r), "set value of AXTextField/Name");
    app.mock.clear_events();
    let r = c.ok("type_text", json!({ "target": { "text": "Name", "role": "textfield" }, "text": "hi" }));
    assert_eq!(text(&r), "typed 2 characters into textfield \"Name\"");
    assert_eq!(mouse_downs(&app), [Point::new(120.0, 110.0)]);
    assert!(matches!(app.mock.events().last(), Some(InputEvent::TypeText(t)) if t == "hi"));
    // Arguments are checked.
    assert!(c.tool_error("click", json!({ "target": {} })).contains("text and/or role"));
    assert!(c
        .tool_error("click", json!({ "target": "Save", "x": 1, "y": 1 }))
        .contains("one of x/y, element or target"));
    assert!(c.tool_error("press_element", json!({})).contains("exactly one of element or target"));
}

#[test]
fn a_target_is_awaited_and_a_missing_one_fails_without_acting() {
    let app = App::new();
    app.mock.set_tree(tree(vec![]));
    let ok = Rect::new(100.0, 100.0, 40.0, 20.0);
    // The dialog's button shows up disabled after 400 ms and is enabled at 700 ms.
    app.later(400 * MS, move |a| {
        let mut button = element("AXButton", "Continue", ok);
        button.enabled = false;
        a.mock.set_tree(tree(vec![button]));
    });
    app.later(700 * MS, move |a| a.mock.set_tree(tree(vec![element("AXButton", "Continue", ok)])));
    let mut c = serve_with(&app, quiet(), app.backend());
    let r = c.ok("click", json!({ "target": { "text": "Continue", "role": "button" } }));
    assert_eq!(text(&r), "clicked button \"Continue\" = (120, 110) pt");
    let waited = app.clock.now();
    assert!(waited >= 700 * MS && waited <= 770 * MS, "clicked as soon as it was enabled: {waited:?}");
    // Nothing by that name: an error after the deadline, and no input.
    app.mock.clear_events();
    let before = app.clock.now();
    let e = c.tool_error("click", json!({ "target": { "text": "Cancel", "timeout_ms": 500 } }));
    assert_eq!(e, "no target \"Cancel\" on screen after 500 ms; nothing was done");
    assert_eq!(app.clock.now() - before, 500 * MS);
    // The text exists under another role: say so.
    let e =
        c.tool_error("click", json!({ "target": { "text": "Continue", "role": "link", "timeout_ms": 0 } }));
    assert!(
        e.starts_with("no usable target link \"Continue\" after 0 ms") && e.contains("button \"Continue\""),
        "{e}"
    );
    // A lone disabled match is reported as such.
    let mut off = element("AXButton", "Apply", ok);
    off.enabled = false;
    app.mock.set_tree(tree(vec![off]));
    let e = c.tool_error("click", json!({ "target": { "text": "Apply", "timeout_ms": 100 } }));
    assert_eq!(e, "target \"Apply\" is still disabled after 100 ms; nothing was done");
    assert!(app.mock.events().is_empty());
}

#[test]
fn text_the_tree_does_not_know_is_read_from_the_screen() {
    let app = App::new();
    app.mock.set_tree(tree(vec![element("AXButton", "Reload", Rect::new(0.0, 0.0, 40.0, 20.0))]));
    app.mock.set_text(vec![
        TextRegion {
            text: "Download PDF".into(),
            bounds: Rect::new(100.0, 60.0, 80.0, 12.0),
            confidence: 1.0,
        },
        TextRegion { text: "More".into(), bounds: Rect::new(10.0, 60.0, 30.0, 12.0), confidence: 1.0 },
        TextRegion { text: "More".into(), bounds: Rect::new(10.0, 90.0, 30.0, 12.0), confidence: 1.0 },
    ]);
    let mut c = serve_with(&app, quiet(), app.backend());
    let r = c.ok("click", json!({ "target": "Download PDF" }));
    assert_eq!(text(&r), "clicked text \"Download PDF\" (read from the screen) = (140, 66) pt");
    // Ambiguous on screen: candidates with their positions, no click.
    let e = c.tool_error("click", json!({ "target": "more" }));
    assert!(
        e.contains("is ambiguous") && e.contains("text \"More\" at x=25 y=66") && e.contains("y=96"),
        "{e}"
    );
    // Text on screen has no handle.
    let e = c.tool_error("press_element", json!({ "target": { "text": "Download PDF", "timeout_ms": 0 } }));
    assert!(e.starts_with("no target \"Download PDF\" on screen"), "{e}");
    assert_eq!(mouse_downs(&app).len(), 1);
    // Without a recogniser the tree is all there is, for targets and for text conditions.
    let mut c = serve_with(&app, quiet(), Backend { ocr: None, ..app.backend() });
    assert!(c
        .tool_error("click", json!({ "target": { "text": "Download PDF", "timeout_ms": 0 } }))
        .starts_with("no target"));
    assert_eq!(
        text(&c.ok("wait_for", json!({ "text": "reload" }))),
        "ok: text \"reload\" to appear on screen after 0 ms"
    );
    assert!(text(&c.ok("wait_for", json!({ "text": "Loading", "gone": true }))).starts_with("ok: "));
    assert!(text(&c.ok("wait_for", json!({ "element": "Reload", "role": "button" })))
        .starts_with("ok: button \"Reload\""));
    assert!(text(&c.ok("wait_for", json!({ "role": "dialog", "gone": true })))
        .starts_with("ok: a dialog to disappear"));
    assert!(c
        .tool_error("wait_for", json!({ "element": "Reload", "role": "link", "timeout_ms": 0 }))
        .starts_with("timed out"));
}

const PRINT_SAVE: Rect = Rect::new(240.0, 170.0, 60.0, 20.0);
const NAME_FIELD: Rect = Rect::new(40.0, 40.0, 200.0, 20.0);
const FILE_SAVE: Rect = Rect::new(250.0, 160.0, 50.0, 20.0);

fn page() -> Vec<Element> {
    vec![element("AXStaticText", "Example Domain", Rect::new(20.0, 20.0, 200.0, 20.0))]
}

/// A browser that prints to PDF the way the measured task did: ctrl+p opens a print dialog
/// whose preview takes a while to render, its Save button opens a file dialog, and saving
/// there takes a moment before the page reports the file.
fn browser() -> (Arc<App>, Arc<Mutex<String>>) {
    let app = App::new();
    app.mock.set_tree(tree(page()));
    let phase = AtomicUsize::new(0);
    let name = Arc::new(Mutex::new(String::new()));
    let typed = name.clone();
    app.on_input(move |app, input| match (phase.load(Ordering::SeqCst), input) {
        (0, Input::Key(Key::Char('p'), m)) if m.ctrl => {
            phase.store(1, Ordering::SeqCst);
            app.later(300 * MS, |a| {
                let mut dialog = element("AXSheet", "Print", Rect::new(20.0, 20.0, 290.0, 175.0));
                dialog.children = vec![
                    element("AXButton", "Save", PRINT_SAVE),
                    element("AXButton", "Cancel", Rect::new(170.0, 170.0, 60.0, 20.0)),
                ];
                let mut children = page();
                children.push(dialog);
                a.mock.set_tree(tree(children));
                a.repaint(Rect::new(20.0, 20.0, 290.0, 175.0), 90);
            });
            // The preview renders in two more passes.
            app.later(450 * MS, |a| a.repaint(Rect::new(30.0, 30.0, 150.0, 130.0), 140));
            app.later(600 * MS, |a| a.repaint(Rect::new(30.0, 30.0, 150.0, 130.0), 220));
        }
        (1, Input::MouseDown(p)) if PRINT_SAVE.contains(*p) => {
            phase.store(2, Ordering::SeqCst);
            app.later(200 * MS, |a| {
                let mut dialog = element("AXWindow", "Save File", Rect::new(10.0, 10.0, 300.0, 180.0));
                dialog.children = vec![
                    element("AXTextField", "Name", NAME_FIELD),
                    element("AXButton", "Cancel", Rect::new(190.0, 160.0, 50.0, 20.0)),
                    element("AXButton", "Save", FILE_SAVE),
                ];
                let mut children = page();
                children.push(dialog);
                a.mock.set_tree(tree(children));
                a.show(blank());
                a.repaint(Rect::new(10.0, 10.0, 300.0, 180.0), 60);
            });
        }
        (2, Input::Text(t)) => {
            *typed.lock().unwrap() = t.clone();
            app.later(20 * MS, |a| a.repaint(NAME_FIELD, 250));
        }
        (2, Input::MouseDown(p)) if FILE_SAVE.contains(*p) => {
            phase.store(3, Ordering::SeqCst);
            let file = typed.lock().unwrap().clone();
            app.later(400 * MS, move |a| {
                let mut children = page();
                children.push(element(
                    "AXStaticText",
                    &format!("{file} saved"),
                    Rect::new(20.0, 180.0, 200.0, 16.0),
                ));
                a.mock.set_tree(tree(children));
                a.show(blank());
                a.repaint(Rect::new(20.0, 180.0, 200.0, 16.0), 30);
            });
        }
        _ => {}
    });
    (app, name)
}

fn save_as_pdf() -> Value {
    json!([
        { "tool": "press_key", "key": "ctrl+p" },
        { "tool": "click", "target": { "text": "Save", "role": "button" } },
        { "tool": "type_text", "target": { "text": "Name", "role": "textfield" }, "text": "page.pdf" },
        { "tool": "click", "target": { "text": "Save", "role": "button" }, "wait_for": { "text": "page.pdf saved" } }
    ])
}

#[test]
fn a_whole_task_is_one_script_with_no_fixed_waits() {
    let (app, name) = browser();
    let mut c = serve(&app);
    // The tree as the model last saw it, so the final diff has something to compare with.
    c.ok("get_ui_tree", json!({}));
    let r = c.ok("batch", json!({ "actions": save_as_pdf(), "observe": "diff" }));
    let summary = r["content"][0]["text"].as_str().unwrap();
    let lines: Vec<&str> = summary.lines().collect();
    // The print dialog takes 300 ms to show up, longer than the 250 ms an action is given to
    // show an effect: the key press is reported as it looked, and the script still holds
    // because the next step waits for its target.
    assert_eq!(lines[0], "1. press_key: pressed ctrl+p; no visible change", "{summary}");
    assert!(
        lines[1].starts_with("2. click: clicked button \"Save\" = (270, 180) pt; settled after "),
        "{summary}"
    );
    assert!(
        lines[2].starts_with("3. type_text: typed 8 characters into textfield \"Name\"; settled after "),
        "{summary}"
    );
    assert!(lines[3].starts_with("4. click: clicked button \"Save\" = (275, 170) pt; ok: text \"page.pdf saved\" to appear on screen after "), "{summary}");
    assert!(lines[4].starts_with("step ms: ") && lines[4].contains("; total "), "{summary}");
    assert_eq!(lines[5], "effect: screen changed");
    assert_eq!(*name.lock().unwrap(), "page.pdf");
    assert_eq!(mouse_downs(&app), [PRINT_SAVE.center(), NAME_FIELD.center(), FILE_SAVE.center()]);
    // The observation is what changed, in one block.
    let observation = r["content"][1]["text"].as_str().unwrap();
    assert!(observation.contains("page.pdf saved"), "{observation}");
    assert_eq!(r["content"].as_array().unwrap().len(), 2);
    // What the app needed: 600 ms until the print preview was done (the file dialog opened
    // meanwhile), 20 ms to echo the name, 400 ms to save. The script adds one quiet period
    // (100 ms) after each of the three, and nothing else: no fixed waits, no guessed delays.
    let needed = (600 + 20 + 400 + 3 * 100) * MS;
    let elapsed = app.clock.now();
    assert!(elapsed >= needed && elapsed <= needed + 180 * MS, "{elapsed:?}");
}

#[test]
fn a_failed_step_stops_the_script_and_says_where() {
    let (app, name) = browser();
    let mut c = serve(&app);
    let mut steps = save_as_pdf();
    // The model misremembers the field's label.
    steps[2]["target"] = json!({ "text": "Filename", "role": "textfield", "timeout_ms": 300 });
    let r = c.call("batch", json!({ "actions": steps, "observe": "tree" }));
    assert_eq!(r["isError"], true);
    let summary = r["content"][0]["text"].as_str().unwrap();
    assert!(summary.contains("2. click: clicked button \"Save\""), "{summary}");
    assert!(summary.contains("3. type_text: ERROR: no target textfield \"Filename\" on screen after 300 ms; nothing was done\n"), "{summary}");
    assert!(
        summary.contains("step 3 (type_text) failed: stopped; 1 remaining step(s) skipped\n"),
        "{summary}"
    );
    assert!(!summary.contains("4. click"), "{summary}");
    // The observation shows the screen at the point of failure: the file dialog, with the
    // field's real name.
    let observation = r["content"][1]["text"].as_str().unwrap();
    assert!(observation.contains("Save File") && observation.contains("Name"), "{observation}");
    assert_eq!(*name.lock().unwrap(), "", "nothing was typed");
    assert_eq!(mouse_downs(&app), [PRINT_SAVE.center()]);
    // A condition that does not come true fails its step the same way, after the action ran.
    let r = c.call(
        "batch",
        json!({ "actions": [
            { "tool": "type_text", "target": { "role": "textfield" }, "text": "a.pdf", "wait_for": { "text": "never", "timeout_ms": 200 } },
            { "tool": "press_key", "key": "return" }
        ], "observe": "none" }),
    );
    let summary = text(&r);
    assert!(summary.contains("1. type_text: ERROR: typed 5 characters into a textfield; timed out after 200 ms waiting for text \"never\" to appear on screen"), "{summary}");
    assert!(summary.contains("step 1 (type_text) failed: stopped; 1 remaining step(s) skipped"), "{summary}");
    assert_eq!(*name.lock().unwrap(), "a.pdf");
    // A malformed condition is refused before its action runs.
    app.mock.clear_events();
    let e =
        c.tool_error("press_key", json!({ "key": "return", "wait_for": { "text": "x", "stable": true } }));
    assert!(e.contains("give exactly one of"), "{e}");
    assert!(app.mock.events().is_empty());
}

#[test]
fn batch_settle_and_stop_on_error_options() {
    let app = App::new();
    let mut c = serve(&app);
    // `settle` on the batch applies to every step; a step's own wins.
    let r = c.ok(
        "batch",
        json!({ "actions": [
            { "tool": "press_key", "key": "a" },
            { "tool": "press_key", "key": "b", "settle": { "react_ms": 30, "quiet_ms": 30 } },
            { "tool": "wait_for", "element": "OK" }
        ], "settle": false, "observe": "none" }),
    );
    let summary = text(&r);
    assert!(
        summary.starts_with(
            "1. press_key: pressed a\n2. press_key: pressed b; no visible change\n3. wait_for: ok: "
        ),
        "{summary}"
    );
    assert_eq!(app.clock.now(), 30 * MS);
    // Without stop_on_error every failure is listed.
    let r = c.call(
        "batch",
        json!({ "actions": [
            { "tool": "click", "target": { "text": "Nope", "timeout_ms": 0 } },
            { "tool": "press_key", "key": "c", "settle": false },
            { "tool": "bogus" }
        ], "stop_on_error": false, "observe": "none" }),
    );
    assert_eq!(r["isError"], true);
    assert!(text(&r).contains("failed steps: 1, 3\n"), "{}", text(&r));
    assert!(c
        .tool_error("batch", json!({ "actions": [{ "tool": "wait", "ms": 1 }], "settle": 3 }))
        .contains("settle must be"));
}

#[test]
fn consecutive_steps_share_frames_instead_of_capturing_twice() {
    let app = App::new();
    let mut c =
        serve_with(&app, Config { settle_reaction_ms: 0, settle_quiet_ms: 0, ..settling() }, app.backend());
    let actions: Vec<Value> = (0..10).map(|_| json!({ "tool": "press_key", "key": "tab" })).collect();
    c.ok("batch", json!({ "actions": actions, "observe": "none" }));
    // One capture per step proves each settle; the "before" picture of a step is the frame the
    // previous step's settle ended on.
    assert!(app.captures() <= 11, "{} captures for 10 steps", app.captures());
}
