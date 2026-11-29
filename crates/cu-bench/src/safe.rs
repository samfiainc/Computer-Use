//! A read-only view of a [`Backend`], so non-live benchmarks cannot inject input by mistake.
//!
//! Every system backend used outside the `--live` harness is wrapped with [`read_only`]:
//! observation calls (displays, capture, cursor position, AX reads, app and window listing, OCR)
//! pass through; anything that would move the mouse, press a key, perform an accessibility
//! action, or launch / activate / quit / focus / open an app returns [`Error::Blocked`]
//! without reaching the OS. The daemon and MCP server children that benchmarks start are given
//! this wrapped backend too, so even a stray request over IPC cannot act.

use std::sync::Arc;

use cu_core::{
    Accessibility, AppControl, AppInfo, Backend, Element, ElementId, Error, InputDriver, Key, Modifiers,
    MouseButton, Pid, Point, Result, Tree, TreeOptions, WindowId, WindowInfo,
};

fn blocked<T>(what: &str) -> Result<T> {
    Err(Error::Blocked(format!("cu-bench is read-only outside --live: refused {what}")))
}

struct ReadOnlyInput(Arc<dyn InputDriver>);

impl InputDriver for ReadOnlyInput {
    fn cursor_position(&self) -> Result<Point> {
        self.0.cursor_position()
    }
    fn mouse_move(&self, _to: Point) -> Result<()> {
        blocked("mouse_move")
    }
    fn mouse_down(&self, _: Point, _: MouseButton, _: u8, _: Modifiers) -> Result<()> {
        blocked("mouse_down")
    }
    fn mouse_up(&self, _: Point, _: MouseButton, _: u8, _: Modifiers) -> Result<()> {
        blocked("mouse_up")
    }
    fn mouse_drag_to(&self, _: Point, _: MouseButton) -> Result<()> {
        blocked("mouse_drag_to")
    }
    fn scroll(&self, _: Option<Point>, _: f64, _: f64) -> Result<()> {
        blocked("scroll")
    }
    fn key_down(&self, _: Key, _: Modifiers) -> Result<()> {
        blocked("key_down")
    }
    fn key_up(&self, _: Key, _: Modifiers) -> Result<()> {
        blocked("key_up")
    }
    fn type_text(&self, _: &str) -> Result<()> {
        blocked("type_text")
    }
    fn release_all(&self) -> Result<()> {
        // Nothing can be held through this wrapper.
        Ok(())
    }
}

struct ReadOnlyAx(Arc<dyn Accessibility>);

impl Accessibility for ReadOnlyAx {
    fn is_trusted(&self) -> bool {
        self.0.is_trusted()
    }
    fn tree(&self, options: &TreeOptions) -> Result<Tree> {
        self.0.tree(options)
    }
    fn element_at(&self, point: Point) -> Result<Element> {
        self.0.element_at(point)
    }
    fn focused_element(&self) -> Result<Element> {
        self.0.focused_element()
    }
    fn element(&self, id: &ElementId) -> Result<Element> {
        self.0.element(id)
    }
    fn perform_action(&self, _: &ElementId, _: &str) -> Result<()> {
        blocked("perform_action")
    }
    fn set_value(&self, _: &ElementId, _: &str) -> Result<()> {
        blocked("set_value")
    }
    fn focus(&self, _: &ElementId) -> Result<()> {
        blocked("focus")
    }
    fn element_pid(&self, id: &ElementId) -> Result<Option<Pid>> {
        self.0.element_pid(id)
    }
}

struct ReadOnlyApps(Arc<dyn AppControl>);

impl AppControl for ReadOnlyApps {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        self.0.running_apps()
    }
    fn frontmost_app(&self) -> Result<AppInfo> {
        self.0.frontmost_app()
    }
    fn windows(&self) -> Result<Vec<WindowInfo>> {
        self.0.windows()
    }
    fn launch(&self, _: &str) -> Result<Pid> {
        blocked("launch")
    }
    fn activate(&self, _: Pid) -> Result<()> {
        blocked("activate")
    }
    fn quit(&self, _: Pid) -> Result<()> {
        blocked("quit")
    }
    fn focus_window(&self, _: WindowId) -> Result<()> {
        blocked("focus_window")
    }
    fn open(&self, _: &str) -> Result<()> {
        blocked("open")
    }
    fn hide(&self, _: Pid) -> Result<()> {
        blocked("hide")
    }
    fn unhide(&self, _: Pid) -> Result<()> {
        blocked("unhide")
    }
}

/// Wrap `backend` so that only observation calls reach it. See the module docs.
pub fn read_only(backend: Backend) -> Backend {
    Backend {
        screen: backend.screen,
        input: Arc::new(ReadOnlyInput(backend.input)),
        accessibility: Arc::new(ReadOnlyAx(backend.accessibility)),
        apps: Arc::new(ReadOnlyApps(backend.apps)),
        ocr: backend.ocr,
    }
}

/// The system backend, wrapped read-only.
pub fn system_read_only() -> Result<Backend> {
    computer_use::system_backend().map(read_only)
}

#[cfg(test)]
mod tests {
    use cu_core::mock::MockComputer;
    use cu_core::{Action, KeyChord};

    use super::*;

    #[test]
    fn blocks_every_action_and_passes_reads() {
        let mock = MockComputer::new();
        let ro = read_only(mock.backend());
        let actions = [
            Action::click(Point::new(1.0, 1.0)),
            Action::MouseMove { to: Point::new(2.0, 2.0) },
            Action::type_text("x"),
            Action::key("cmd+q".parse::<KeyChord>().unwrap()),
            Action::Scroll { at: None, dx: 0.0, dy: 5.0 },
            Action::Drag {
                path: vec![Point::ZERO, Point::new(5.0, 5.0)],
                button: MouseButton::Left,
                duration_ms: 0,
            },
            Action::Press { element: ElementId::new("mock:ok"), action: None },
            Action::SetValue { element: ElementId::new("mock:field"), value: "x".into() },
            Action::Focus { element: ElementId::new("mock:field") },
        ];
        for a in &actions {
            assert!(matches!(ro.perform(a), Err(Error::Blocked(_))), "{a:?} was not blocked");
        }
        assert!(matches!(ro.apps.launch("MockApp"), Err(Error::Blocked(_))));
        assert!(matches!(ro.apps.activate(MockComputer::PID), Err(Error::Blocked(_))));
        assert!(matches!(ro.apps.quit(MockComputer::PID), Err(Error::Blocked(_))));
        assert!(matches!(ro.apps.focus_window(WindowId(1)), Err(Error::Blocked(_))));
        assert!(matches!(ro.apps.open("https://example.com"), Err(Error::Blocked(_))));
        assert!(mock.events().is_empty(), "nothing reached the backend: {:?}", mock.events());

        // Reads pass through.
        assert!(ro.screenshot().is_ok());
        assert!(ro.input.cursor_position().is_ok());
        assert!(ro.accessibility.tree(&TreeOptions::default()).is_ok());
        assert_eq!(ro.apps.running_apps().unwrap().len(), 1);
        assert!(ro.recognize_text(&ro.screenshot().unwrap()).is_ok());
    }
}
