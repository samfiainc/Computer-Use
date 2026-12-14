//! Backend traits. Platform crates implement these; everything above them (MCP server, CLI,
//! daemon, FFI, LLM adapters) is written against [`Backend`] and never touches the OS directly.
//!
//! All methods are synchronous and must be callable from any thread. They are expected to be
//! fast (sub-millisecond to low milliseconds); async frontends should call them directly or via
//! a blocking pool rather than asking backends to be async.

use std::sync::Arc;
use std::time::Duration;

use crate::{
    Action, AppInfo, CaptureOptions, DisplayInfo, Element, ElementId, Error, Frame, Key, KeyChord, Modifiers,
    MouseButton, Pid, Point, Result, TextRegion, Tree, TreeOptions, WindowId, WindowInfo,
};

pub trait ScreenCapture: Send + Sync {
    fn displays(&self) -> Result<Vec<DisplayInfo>>;

    fn capture(&self, options: &CaptureOptions) -> Result<Frame>;

    /// Whether capture is permitted (Screen Recording on macOS), checked without ever
    /// prompting. `None` when the backend cannot tell, e.g. a remote client.
    fn has_permission(&self) -> Option<bool> {
        None
    }
}

pub trait InputDriver: Send + Sync {
    /// Current cursor location in global points.
    fn cursor_position(&self) -> Result<Point>;

    fn mouse_move(&self, to: Point) -> Result<()>;

    /// `click_count` is 1 for the first press of a multi-click, 2 for the second, and so on.
    fn mouse_down(&self, at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers)
        -> Result<()>;

    fn mouse_up(&self, at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers) -> Result<()>;

    /// Move with the button held, between `mouse_down` and `mouse_up`.
    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()>;

    /// Scroll by a delta in points at `at` (or under the cursor). See [`Action::Scroll`] for signs.
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()>;

    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()>;

    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()>;

    /// Type text as Unicode, independent of the active keyboard layout.
    fn type_text(&self, text: &str) -> Result<()>;

    /// Release every key and button this driver is holding. Frontends call this on shutdown
    /// and when a kill switch trips; the default does nothing.
    fn release_all(&self) -> Result<()> {
        Ok(())
    }

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        self.mouse_move(at)?;
        for n in 1..=count.max(1) {
            self.mouse_down(at, button, n, modifiers)?;
            self.mouse_up(at, button, n, modifiers)?;
        }
        Ok(())
    }

    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        self.key_down(chord.key, chord.modifiers)?;
        self.key_up(chord.key, chord.modifiers)
    }

    /// Press at the first point, move through the rest spending `duration` in total, release
    /// at the last. Implementations should pace with [`Interrupt::sleep`](crate::Interrupt::sleep)
    /// and stop early, still releasing the button, when an installed interrupt trips; this
    /// default does.
    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        let (&first, rest) =
            path.split_first().ok_or_else(|| Error::InvalidArgument("drag path is empty".into()))?;
        let pause = duration.checked_div(rest.len().max(1) as u32).unwrap_or_default();
        self.mouse_move(first)?;
        self.mouse_down(first, button, 1, Modifiers::NONE)?;
        // Interruptible pauses: inside `Interrupt::run`, a trip stops the drag between steps.
        let mut at = first;
        let moved = rest.iter().try_for_each(|&p| {
            crate::Interrupt::sleep(pause)?;
            self.mouse_drag_to(p, button)?;
            at = p;
            Ok(())
        });
        // Always release, even if a move failed or the drag was interrupted, so the button is
        // never left held; and where the pointer got to, so stopping never moves it on.
        let released = self.mouse_up(at, button, 1, Modifiers::NONE);
        moved.and(released)
    }

    /// Execute a pointer / keyboard action. Element actions are not handled here; use
    /// [`Backend::perform`], which routes them to the accessibility backend.
    fn perform(&self, action: &Action) -> Result<()> {
        let here = |at: &Option<Point>| at.map_or_else(|| self.cursor_position(), Ok);
        match action {
            Action::MouseMove { to } => self.mouse_move(*to),
            Action::Click { at, button, count, modifiers } => {
                self.click(here(at)?, *button, *count, *modifiers)
            }
            Action::MouseDown { at, button } => {
                let p = here(at)?;
                if at.is_some() {
                    self.mouse_move(p)?;
                }
                self.mouse_down(p, *button, 1, Modifiers::NONE)
            }
            Action::MouseUp { at, button } => {
                let p = here(at)?;
                if at.is_some() {
                    self.mouse_drag_to(p, *button)?;
                }
                self.mouse_up(p, *button, 1, Modifiers::NONE)
            }
            Action::Drag { path, button, duration_ms } => {
                self.drag(path, *button, Duration::from_millis(u64::from(*duration_ms)))
            }
            Action::Scroll { at, dx, dy } => self.scroll(*at, *dx, *dy),
            Action::TypeText { text } => self.type_text(text),
            Action::Key { chord } => self.key_chord(*chord),
            Action::KeyDown { key } => self.key_down(*key, Modifiers::NONE),
            Action::KeyUp { key } => self.key_up(*key, Modifiers::NONE),
            Action::Wait { ms } => {
                std::thread::sleep(Duration::from_millis(u64::from(*ms)));
                Ok(())
            }
            other => Err(Error::Unsupported(format!(
                "{} is an element action; route it through Backend::perform",
                other.kind()
            ))),
        }
    }
}

pub trait Accessibility: Send + Sync {
    /// Whether this process has been granted the Accessibility permission.
    fn is_trusted(&self) -> bool;

    fn tree(&self, options: &TreeOptions) -> Result<Tree>;

    /// The deepest element at a global point (children are not populated).
    fn element_at(&self, point: Point) -> Result<Element>;

    /// The element with keyboard focus (children are not populated).
    fn focused_element(&self) -> Result<Element>;

    /// Re-read one element by handle (children are not populated).
    fn element(&self, id: &ElementId) -> Result<Element>;

    /// Perform a named accessibility action such as `AXPress`.
    fn perform_action(&self, id: &ElementId, action: &str) -> Result<()>;

    fn set_value(&self, id: &ElementId, value: &str) -> Result<()>;

    fn focus(&self, id: &ElementId) -> Result<()>;

    /// The process that owns an element, when the backend can tell without a round trip.
    fn element_pid(&self, _id: &ElementId) -> Result<Option<Pid>> {
        Ok(None)
    }
}

pub trait AppControl: Send + Sync {
    fn running_apps(&self) -> Result<Vec<AppInfo>>;

    fn frontmost_app(&self) -> Result<AppInfo>;

    /// All windows, front to back.
    fn windows(&self) -> Result<Vec<WindowInfo>>;

    /// Launch (or activate, if running) by bundle id, app name, or path. Returns its pid.
    fn launch(&self, app: &str) -> Result<Pid>;

    fn activate(&self, pid: Pid) -> Result<()>;

    fn quit(&self, pid: Pid) -> Result<()>;

    /// Raise a window and make it key.
    fn focus_window(&self, id: WindowId) -> Result<()>;

    /// Open a URL or file path with its default handler.
    fn open(&self, target: &str) -> Result<()>;

    fn hide(&self, _pid: Pid) -> Result<()> {
        Err(Error::Unsupported("hide".into()))
    }

    fn unhide(&self, _pid: Pid) -> Result<()> {
        Err(Error::Unsupported("unhide".into()))
    }
}

pub trait TextRecognizer: Send + Sync {
    fn recognize(&self, frame: &Frame) -> Result<Vec<TextRegion>>;
}

/// The full set of capabilities a frontend needs, behind trait objects so real and mock
/// backends are interchangeable.
#[derive(Clone)]
pub struct Backend {
    pub screen: Arc<dyn ScreenCapture>,
    pub input: Arc<dyn InputDriver>,
    pub accessibility: Arc<dyn Accessibility>,
    pub apps: Arc<dyn AppControl>,
    pub ocr: Option<Arc<dyn TextRecognizer>>,
}

impl Backend {
    /// Execute any [`Action`], routing element actions to accessibility and the rest to input.
    pub fn perform(&self, action: &Action) -> Result<()> {
        match action {
            Action::Press { element, action } => {
                self.accessibility.perform_action(element, action.as_deref().unwrap_or("AXPress"))
            }
            Action::SetValue { element, value } => self.accessibility.set_value(element, value),
            Action::Focus { element } => self.accessibility.focus(element),
            other => self.input.perform(other),
        }
    }

    pub fn screenshot(&self) -> Result<Frame> {
        self.screen.capture(&CaptureOptions::default())
    }

    pub fn recognize_text(&self, frame: &Frame) -> Result<Vec<TextRegion>> {
        match &self.ocr {
            Some(ocr) => ocr.recognize(frame),
            None => Err(Error::Unsupported("no text recognizer configured".into())),
        }
    }
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backend").field("ocr", &self.ocr.is_some()).finish_non_exhaustive()
    }
}
