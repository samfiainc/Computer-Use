//! A scripted application for tests and benches: a screen and an accessibility tree that change
//! in response to input, after delays on a virtual clock. Like a VNC or ScreenCaptureKit
//! backend, the screen's frame sequence only advances when its pixels change.
#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{
    Backend, CaptureOptions, DisplayId, DisplayInfo, Element, ElementId, Frame, InputDriver, Key, Modifiers,
    MouseButton, Point, Rect, Result, ScreenCapture, Tree,
};
use cu_mcp::cu_wait::testing::{paint, solid};
use cu_mcp::cu_wait::ManualClock;
use serde_json::{json, Value};

const MS: Duration = Duration::from_millis(1);

/// The display every scripted app runs on.
pub const SCREEN: Rect = Rect::new(0.0, 0.0, 320.0, 200.0);

/// Input the app can react to.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    MouseDown(Point),
    Key(Key, Modifiers),
    Text(String),
}

type Hook = Box<dyn FnMut(&Arc<App>, &Input) + Send>;

/// A mock computer whose screen and tree a test scripts.
pub struct App {
    pub mock: MockComputer,
    pub clock: ManualClock,
    frame: Mutex<Frame>,
    sequence: AtomicU64,
    captures: AtomicU64,
    hook: Mutex<Option<Hook>>,
    me: Mutex<Option<Arc<App>>>,
}

/// A blank screen.
pub fn blank() -> Frame {
    solid(320, 200, SCREEN, [40, 40, 40, 255])
}

impl App {
    pub fn new() -> Arc<App> {
        let app = Arc::new(App {
            mock: MockComputer::new(),
            clock: ManualClock::new(),
            frame: Mutex::new(blank()),
            sequence: AtomicU64::new(1),
            captures: AtomicU64::new(0),
            hook: Mutex::new(None),
            me: Mutex::new(None),
        });
        *app.me.lock().unwrap() = Some(app.clone());
        app
    }

    /// The mock's backend with this app's screen and input.
    pub fn backend(self: &Arc<App>) -> Backend {
        Backend { screen: self.clone(), input: self.clone(), ..self.mock.backend() }
    }

    /// Call `hook` for every mouse press, key press and typed text.
    pub fn on_input(&self, hook: impl FnMut(&Arc<App>, &Input) + Send + 'static) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }

    /// Show `frame` from now on.
    pub fn show(&self, frame: Frame) {
        *self.frame.lock().unwrap() = frame;
        self.sequence.fetch_add(1, Ordering::SeqCst);
    }

    /// Repaint `rect` with a colour derived from `shade`.
    pub fn repaint(&self, rect: Rect, shade: u8) {
        let next = paint(&self.frame.lock().unwrap(), rect, [shade, shade, 255, 255]);
        self.show(next);
    }

    /// Run `then` after `delay` of virtual time.
    pub fn later(self: &Arc<App>, delay: Duration, then: impl FnOnce(&Arc<App>) + Send + 'static) {
        let app = self.clone();
        self.clock.after(delay, move || then(&app));
    }

    /// How many times the screen has been captured.
    pub fn captures(&self) -> u64 {
        self.captures.load(Ordering::SeqCst)
    }

    fn input(&self, input: Input) {
        let me = self.me.lock().unwrap().clone().expect("built by App::new");
        // The hook is taken out while it runs so it may install another.
        let hook = self.hook.lock().unwrap().take();
        if let Some(mut hook) = hook {
            hook(&me, &input);
            self.hook.lock().unwrap().get_or_insert(hook);
        }
    }
}

impl ScreenCapture for App {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(vec![DisplayInfo { id: DisplayId(1), bounds: SCREEN, scale: 1.0, is_main: true, name: None }])
    }

    fn capture(&self, _: &CaptureOptions) -> Result<Frame> {
        self.captures.fetch_add(1, Ordering::SeqCst);
        let mut frame = self.frame.lock().unwrap().clone();
        frame.sequence = self.sequence.load(Ordering::SeqCst);
        Ok(frame)
    }

    fn has_permission(&self) -> Option<bool> {
        Some(true)
    }
}

impl InputDriver for App {
    fn cursor_position(&self) -> Result<Point> {
        self.mock.cursor_position()
    }
    fn mouse_move(&self, to: Point) -> Result<()> {
        self.mock.mouse_move(to)
    }
    fn mouse_down(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> Result<()> {
        self.mock.mouse_down(at, b, n, m)?;
        self.input(Input::MouseDown(at));
        Ok(())
    }
    fn mouse_up(&self, at: Point, b: MouseButton, n: u8, m: Modifiers) -> Result<()> {
        self.mock.mouse_up(at, b, n, m)
    }
    fn mouse_drag_to(&self, to: Point, b: MouseButton) -> Result<()> {
        self.mock.mouse_drag_to(to, b)
    }
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        self.mock.scroll(at, dx, dy)
    }
    fn key_down(&self, key: Key, m: Modifiers) -> Result<()> {
        self.mock.key_down(key, m)?;
        self.input(Input::Key(key, m));
        Ok(())
    }
    fn key_up(&self, key: Key, m: Modifiers) -> Result<()> {
        self.mock.key_up(key, m)
    }
    fn type_text(&self, text: &str) -> Result<()> {
        self.mock.type_text(text)?;
        self.input(Input::Text(text.to_string()));
        Ok(())
    }
}

pub fn element(role: &str, title: &str, frame: Rect) -> Element {
    let mut e = Element::new(role);
    e.id = Some(ElementId::new(format!("{role}/{title}")));
    e.title = Some(title.to_string());
    e.frame = Some(frame);
    e
}

/// The tree of an app with one window holding `children`.
pub fn tree(children: Vec<Element>) -> Tree {
    let mut window = element("AXWindow", "Example Domain", SCREEN);
    window.children = children;
    let mut root = Element::new("AXApplication");
    root.id = Some(ElementId::new("app"));
    root.title = Some("Browser".into());
    root.children = vec![window];
    Tree { pid: MockComputer::PID, app_name: "Browser".into(), root, truncated: false }
}

pub const PRINT_SAVE: Rect = Rect::new(240.0, 170.0, 60.0, 20.0);
pub const NAME_FIELD: Rect = Rect::new(40.0, 40.0, 200.0, 20.0);
pub const FILE_SAVE: Rect = Rect::new(250.0, 160.0, 50.0, 20.0);

pub fn page() -> Vec<Element> {
    vec![element("AXStaticText", "Example Domain", Rect::new(20.0, 20.0, 200.0, 20.0))]
}

/// A browser that prints to PDF the way the measured task did: ctrl+p opens a print dialog
/// whose preview takes a while to render, its Save button opens a file dialog, and saving
/// there takes a moment before the page reports the file.
pub fn browser() -> (Arc<App>, Arc<Mutex<String>>) {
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

pub fn save_as_pdf() -> Value {
    json!([
        { "tool": "press_key", "key": "ctrl+p" },
        { "tool": "click", "target": { "text": "Save", "role": "button" } },
        { "tool": "type_text", "target": { "text": "Name", "role": "textfield" }, "text": "page.pdf" },
        { "tool": "click", "target": { "text": "Save", "role": "button" }, "wait_for": { "text": "page.pdf saved" } }
    ])
}
