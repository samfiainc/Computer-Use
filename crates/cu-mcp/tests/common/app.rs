//! A scripted application for tests and benches: a screen and an accessibility tree that change
//! in response to input, after delays on a virtual clock. Like a VNC or ScreenCaptureKit
//! backend, the screen's frame sequence only advances when its pixels change.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{
    Backend, CaptureOptions, DisplayId, DisplayInfo, Frame, InputDriver, Key, Modifiers, MouseButton, Point,
    Rect, Result, ScreenCapture,
};
use cu_mcp::cu_wait::testing::{paint, solid};
use cu_mcp::cu_wait::ManualClock;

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
