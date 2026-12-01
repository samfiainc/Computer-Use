//! In-memory backends for tests and for developing frontends without touching the real machine.
//!
//! [`MockComputer`] bundles every mock and records each low-level input call as an
//! [`InputEvent`], so tests can assert on exactly what would have been sent to the OS.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::{
    Accessibility, AppControl, AppInfo, Backend, CaptureOptions, CaptureTarget, DisplayId, DisplayInfo,
    Element, ElementId, Error, Frame, InputDriver, Key, Modifiers, MouseButton, Pid, PixelFormat, Point,
    Rect, Result, ScreenCapture, TextRecognizer, TextRegion, Tree, TreeOptions, WindowId, WindowInfo,
};

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
#[non_exhaustive]
pub enum InputEvent {
    MouseMove(Point),
    MouseDown { at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers },
    MouseUp { at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers },
    MouseDrag { to: Point, button: MouseButton },
    Scroll { at: Option<Point>, dx: f64, dy: f64 },
    KeyDown { key: Key, modifiers: Modifiers },
    KeyUp { key: Key, modifiers: Modifiers },
    TypeText(String),
    ElementAction { id: ElementId, action: String },
    SetValue { id: ElementId, value: String },
    Focus(ElementId),
    Launch(String),
    Activate(Pid),
    Quit(Pid),
    FocusWindow(WindowId),
    Open(String),
}

#[derive(Debug)]
struct State {
    cursor: Point,
    events: Vec<InputEvent>,
    tree: Tree,
    apps: Vec<AppInfo>,
    windows: Vec<WindowInfo>,
    text: Vec<TextRegion>,
    frame: Frame,
    trusted: bool,
}

/// A fake computer: one 1280x800 @2x display, one app with a small window, all state in memory.
#[derive(Debug, Clone)]
pub struct MockComputer {
    state: Arc<Mutex<State>>,
    sequence: Arc<AtomicU64>,
    releases: Arc<AtomicU64>,
}

impl Default for MockComputer {
    fn default() -> Self {
        Self::new()
    }
}

impl MockComputer {
    pub const DISPLAY: Rect = Rect::new(0.0, 0.0, 1280.0, 800.0);
    pub const PID: Pid = 4242;

    pub fn new() -> Self {
        let mut ok = Element::new("AXButton");
        ok.id = Some(ElementId::new("mock:ok"));
        ok.title = Some("OK".into());
        ok.frame = Some(Rect::new(300.0, 400.0, 80.0, 30.0));
        ok.actions = vec!["AXPress".into()];
        let mut field = Element::new("AXTextField");
        field.id = Some(ElementId::new("mock:field"));
        field.description = Some("Name".into());
        field.value = Some(String::new());
        field.frame = Some(Rect::new(300.0, 340.0, 200.0, 24.0));
        let mut window = Element::new("AXWindow");
        window.id = Some(ElementId::new("mock:window"));
        window.title = Some("Mock Window".into());
        window.frame = Some(Rect::new(200.0, 200.0, 600.0, 400.0));
        window.children = vec![field, ok];
        let mut root = Element::new("AXApplication");
        root.id = Some(ElementId::new("mock:app"));
        root.title = Some("MockApp".into());
        root.children = vec![window];

        let state = State {
            cursor: Point::new(640.0, 400.0),
            events: Vec::new(),
            tree: Tree { pid: Self::PID, app_name: "MockApp".into(), root, truncated: false },
            apps: vec![AppInfo {
                pid: Self::PID,
                name: "MockApp".into(),
                bundle_id: Some("com.example.MockApp".into()),
                path: Some("/Applications/MockApp.app".into()),
                active: true,
                hidden: false,
            }],
            windows: vec![WindowInfo {
                id: WindowId(1),
                pid: Self::PID,
                app_name: "MockApp".into(),
                title: "Mock Window".into(),
                bounds: Rect::new(200.0, 200.0, 600.0, 400.0),
                layer: 0,
                on_screen: true,
            }],
            text: vec![TextRegion {
                text: "OK".into(),
                bounds: Rect::new(330.0, 408.0, 20.0, 14.0),
                confidence: 1.0,
            }],
            frame: Self::default_frame(),
            trusted: true,
        };
        Self {
            state: Arc::new(Mutex::new(state)),
            sequence: Arc::new(AtomicU64::new(0)),
            releases: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The default 2560x1600 screen contents, painted once per process and shared.
    fn default_frame() -> Frame {
        static FRAME: std::sync::OnceLock<Frame> = std::sync::OnceLock::new();
        FRAME.get_or_init(|| Self::test_pattern(2560, 1600, Self::DISPLAY)).clone()
    }

    /// A deterministic BGRA gradient, useful for encoder and diff tests.
    pub fn test_pattern(width: u32, height: u32, bounds: Rect) -> Frame {
        let mut data = vec![0u8; width as usize * height as usize * 4];
        for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % width, i as u32 / width);
            px.copy_from_slice(&[(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255]);
        }
        Frame::new(width, height, width as usize * 4, PixelFormat::Bgra8, bounds, data)
    }

    /// A [`Backend`] whose every capability is served by this mock.
    pub fn backend(&self) -> Backend {
        let me = Arc::new(self.clone());
        Backend {
            screen: me.clone(),
            input: me.clone(),
            accessibility: me.clone(),
            apps: me.clone(),
            ocr: Some(me),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn record(&self, event: InputEvent) {
        self.lock().events.push(event);
    }

    /// Everything recorded so far, oldest first.
    pub fn events(&self) -> Vec<InputEvent> {
        self.lock().events.clone()
    }

    /// How many times `release_all` has been called. Kept out of [`events`](Self::events) so
    /// exact event-sequence assertions are not disturbed by cleanup calls.
    pub fn release_all_count(&self) -> u64 {
        self.releases.load(Ordering::Relaxed)
    }

    /// Forget everything recorded so far.
    pub fn clear_events(&self) {
        self.lock().events.clear();
    }

    pub fn take_events(&self) -> Vec<InputEvent> {
        std::mem::take(&mut self.lock().events)
    }

    pub fn set_tree(&self, tree: Tree) {
        self.lock().tree = tree;
    }

    pub fn set_frame(&self, frame: Frame) {
        self.lock().frame = frame;
    }

    pub fn set_text(&self, text: Vec<TextRegion>) {
        self.lock().text = text;
    }

    pub fn set_windows(&self, windows: Vec<WindowInfo>) {
        self.lock().windows = windows;
    }

    pub fn set_apps(&self, apps: Vec<AppInfo>) {
        self.lock().apps = apps;
    }

    /// Simulate the Accessibility permission being granted or revoked.
    pub fn set_trusted(&self, trusted: bool) {
        self.lock().trusted = trusted;
    }

    fn with_element<T>(&self, id: &ElementId, f: impl FnOnce(&mut Element) -> T) -> Result<T> {
        fn find<'a>(e: &'a mut Element, id: &ElementId) -> Option<&'a mut Element> {
            if e.id.as_ref() == Some(id) {
                return Some(e);
            }
            e.children.iter_mut().find_map(|c| find(c, id))
        }
        let mut state = self.lock();
        if !state.trusted {
            return Err(Error::PermissionDenied(crate::Permission::Accessibility));
        }
        find(&mut state.tree.root, id).map(f).ok_or_else(|| Error::StaleElement(id.to_string()))
    }
}

fn leaf(e: &Element) -> Element {
    Element { children: Vec::new(), ..e.clone() }
}

impl ScreenCapture for MockComputer {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        Ok(vec![DisplayInfo {
            id: DisplayId(1),
            bounds: Self::DISPLAY,
            scale: 2.0,
            is_main: true,
            name: Some("Mock Display".into()),
        }])
    }

    fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        match options.target {
            CaptureTarget::MainDisplay | CaptureTarget::Display(DisplayId(1)) => {}
            CaptureTarget::Display(id) => return Err(Error::NotFound(format!("display {}", id.0))),
            CaptureTarget::Window(id) => {
                if !self.lock().windows.iter().any(|w| w.id == id) {
                    return Err(Error::NotFound(format!("window {}", id.0)));
                }
            }
            CaptureTarget::Region(r) if r.is_empty() => {
                return Err(Error::InvalidArgument("empty capture region".into()))
            }
            CaptureTarget::Region(_) => {}
        }
        let mut frame = self.lock().frame.clone();
        frame.sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        frame.captured_at = std::time::SystemTime::now();
        Ok(frame)
    }
}

impl InputDriver for MockComputer {
    fn cursor_position(&self) -> Result<Point> {
        Ok(self.lock().cursor)
    }

    fn mouse_move(&self, to: Point) -> Result<()> {
        let mut s = self.lock();
        s.cursor = to;
        s.events.push(InputEvent::MouseMove(to));
        Ok(())
    }

    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> Result<()> {
        self.record(InputEvent::MouseDown { at, button, click_count, modifiers });
        Ok(())
    }

    fn mouse_up(&self, at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers) -> Result<()> {
        self.record(InputEvent::MouseUp { at, button, click_count, modifiers });
        Ok(())
    }

    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()> {
        let mut s = self.lock();
        s.cursor = to;
        s.events.push(InputEvent::MouseDrag { to, button });
        Ok(())
    }

    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        self.record(InputEvent::Scroll { at, dx, dy });
        Ok(())
    }

    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.record(InputEvent::KeyDown { key, modifiers });
        Ok(())
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.record(InputEvent::KeyUp { key, modifiers });
        Ok(())
    }

    fn type_text(&self, text: &str) -> Result<()> {
        self.record(InputEvent::TypeText(text.to_string()));
        Ok(())
    }

    fn release_all(&self) -> Result<()> {
        self.releases.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

impl Accessibility for MockComputer {
    fn is_trusted(&self) -> bool {
        self.lock().trusted
    }

    fn tree(&self, _options: &TreeOptions) -> Result<Tree> {
        let s = self.lock();
        if !s.trusted {
            return Err(Error::PermissionDenied(crate::Permission::Accessibility));
        }
        Ok(s.tree.clone())
    }

    fn element_at(&self, point: Point) -> Result<Element> {
        let s = self.lock();
        s.tree
            .root
            .hit_test(point)
            .map(leaf)
            .ok_or_else(|| Error::NotFound(format!("no element at ({}, {})", point.x, point.y)))
    }

    fn focused_element(&self) -> Result<Element> {
        let s = self.lock();
        s.tree.root.find(|e| e.focused).map(leaf).ok_or_else(|| Error::NotFound("no focused element".into()))
    }

    fn element(&self, id: &ElementId) -> Result<Element> {
        self.with_element(id, |e| leaf(e))
    }

    fn perform_action(&self, id: &ElementId, action: &str) -> Result<()> {
        let supported = self.with_element(id, |e| e.actions.iter().any(|a| a == action))?;
        if !supported {
            return Err(Error::Unsupported(format!("{id} does not support {action}")));
        }
        self.record(InputEvent::ElementAction { id: id.clone(), action: action.to_string() });
        Ok(())
    }

    fn set_value(&self, id: &ElementId, value: &str) -> Result<()> {
        self.with_element(id, |e| e.value = Some(value.to_string()))?;
        self.record(InputEvent::SetValue { id: id.clone(), value: value.to_string() });
        Ok(())
    }

    fn focus(&self, id: &ElementId) -> Result<()> {
        self.with_element(id, |_| ())?;
        fn clear(e: &mut Element) {
            e.focused = false;
            e.children.iter_mut().for_each(clear);
        }
        clear(&mut self.lock().tree.root);
        self.with_element(id, |e| e.focused = true)?;
        self.record(InputEvent::Focus(id.clone()));
        Ok(())
    }
}

impl AppControl for MockComputer {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        Ok(self.lock().apps.clone())
    }

    fn frontmost_app(&self) -> Result<AppInfo> {
        let s = self.lock();
        s.apps.iter().find(|a| a.active).cloned().ok_or_else(|| Error::NotFound("no active app".into()))
    }

    fn windows(&self) -> Result<Vec<WindowInfo>> {
        Ok(self.lock().windows.clone())
    }

    fn launch(&self, app: &str) -> Result<Pid> {
        let mut s = self.lock();
        let pid = s
            .apps
            .iter()
            .find(|a| a.name == app || a.bundle_id.as_deref() == Some(app) || a.path.as_deref() == Some(app))
            .map(|a| a.pid)
            .ok_or_else(|| Error::NotFound(format!("application {app:?}")))?;
        s.events.push(InputEvent::Launch(app.to_string()));
        Ok(pid)
    }

    fn activate(&self, pid: Pid) -> Result<()> {
        let mut s = self.lock();
        if !s.apps.iter().any(|a| a.pid == pid) {
            return Err(Error::NotFound(format!("pid {pid}")));
        }
        s.apps.iter_mut().for_each(|a| a.active = a.pid == pid);
        s.events.push(InputEvent::Activate(pid));
        Ok(())
    }

    fn quit(&self, pid: Pid) -> Result<()> {
        let mut s = self.lock();
        if !s.apps.iter().any(|a| a.pid == pid) {
            return Err(Error::NotFound(format!("pid {pid}")));
        }
        s.apps.retain(|a| a.pid != pid);
        s.windows.retain(|w| w.pid != pid);
        s.events.push(InputEvent::Quit(pid));
        Ok(())
    }

    fn focus_window(&self, id: WindowId) -> Result<()> {
        let mut s = self.lock();
        let i = s
            .windows
            .iter()
            .position(|w| w.id == id)
            .ok_or_else(|| Error::NotFound(format!("window {}", id.0)))?;
        let w = s.windows.remove(i);
        s.windows.insert(0, w);
        s.events.push(InputEvent::FocusWindow(id));
        Ok(())
    }

    fn open(&self, target: &str) -> Result<()> {
        self.record(InputEvent::Open(target.to_string()));
        Ok(())
    }
}

impl TextRecognizer for MockComputer {
    fn recognize(&self, _frame: &Frame) -> Result<Vec<TextRegion>> {
        Ok(self.lock().text.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Action;

    #[test]
    fn backend_routes_actions() {
        let mock = MockComputer::new();
        let backend = mock.backend();
        backend.perform(&Action::double_click(Point::new(5.0, 6.0))).unwrap();
        backend.perform(&Action::key("cmd+a".parse::<crate::KeyChord>().unwrap())).unwrap();
        backend.perform(&Action::Press { element: ElementId::new("mock:ok"), action: None }).unwrap();
        backend
            .perform(&Action::SetValue { element: ElementId::new("mock:field"), value: "Sam".into() })
            .unwrap();
        let events = mock.take_events();
        assert_eq!(events.len(), 1 + 4 + 2 + 1 + 1);
        assert_eq!(events[0], InputEvent::MouseMove(Point::new(5.0, 6.0)));
        assert!(matches!(events[3], InputEvent::MouseDown { click_count: 2, .. }));
        assert_eq!(
            backend.accessibility.element(&ElementId::new("mock:field")).unwrap().value.as_deref(),
            Some("Sam")
        );
        assert!(matches!(
            backend.perform(&Action::Press { element: ElementId::new("nope"), action: None }),
            Err(Error::StaleElement(_))
        ));
    }

    #[test]
    fn drag_always_releases() {
        let mock = MockComputer::new();
        let path = [Point::new(0.0, 0.0), Point::new(5.0, 5.0), Point::new(10.0, 10.0)];
        mock.drag(&path, MouseButton::Left, std::time::Duration::ZERO).unwrap();
        let events = mock.events();
        assert!(matches!(events[1], InputEvent::MouseDown { .. }));
        assert!(matches!(events.last(), Some(InputEvent::MouseUp { at, .. }) if *at == path[2]));
        assert_eq!(mock.cursor_position().unwrap(), Point::new(10.0, 10.0));
    }

    #[test]
    fn an_interrupt_stops_a_drag_mid_path_and_releases() {
        let mock = MockComputer::new();
        let interrupt = crate::Interrupt::new();
        let remote = interrupt.clone();
        let tripper = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            remote.trip();
        });
        let path = [Point::new(0.0, 0.0), Point::new(5.0, 5.0), Point::new(10.0, 10.0)];
        let started = std::time::Instant::now();
        let dragged =
            interrupt.run(|| mock.drag(&path, MouseButton::Left, std::time::Duration::from_secs(60)));
        tripper.join().unwrap();
        assert!(matches!(dragged, Err(Error::Cancelled(_))), "{dragged:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
        // Pressed, never moved on, released where it went down.
        let events = mock.events();
        assert_eq!(events.len(), 3, "{events:?}");
        assert!(matches!(events[1], InputEvent::MouseDown { .. }));
        assert!(matches!(events[2], InputEvent::MouseUp { at, .. } if at == path[0]), "{events:?}");
        assert_eq!(mock.cursor_position().unwrap(), Point::new(0.0, 0.0));
    }

    #[test]
    fn capture_and_permissions() {
        let mock = MockComputer::new();
        let backend = mock.backend();
        let a = backend.screenshot().unwrap();
        let b = backend.screenshot().unwrap();
        assert_eq!((a.width, a.height), (2560, 1600));
        assert!(b.sequence > a.sequence);
        mock.set_trusted(false);
        assert!(matches!(
            backend.accessibility.tree(&TreeOptions::default()),
            Err(Error::PermissionDenied(_))
        ));
    }
}
