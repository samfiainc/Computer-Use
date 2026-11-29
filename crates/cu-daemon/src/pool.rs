//! A pool of daemon connections for multi-threaded callers.
//!
//! One [`Client`] serializes its calls (one connection, answers in order), so threads sharing
//! it wait on each other even for calls the daemon would happily run in parallel — a capture
//! on one thread and an accessibility walk on another. [`ClientPool`] hands each thread its own
//! connection, opened on demand up to a limit and reused afterwards. The daemon still
//! serializes everything that changes the machine, so pooling never interleaves input.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use cu_core::{
    Accessibility, Action, AppControl, AppInfo, Backend, CaptureOptions, DisplayInfo, Element, ElementId,
    Frame, InputDriver, Key, KeyChord, Modifiers, MouseButton, Pid, Point, Result, ScreenCapture,
    TextRecognizer, TextRegion, Tree, TreeOptions, WindowId, WindowInfo,
};

use crate::client::{Client, ClientOptions};
use crate::proto::capability;

struct Slots {
    idle: Vec<Client>,
    open: usize,
}

/// Up to `max` connections to one daemon, shared by any number of threads.
pub struct ClientPool {
    options: ClientOptions,
    max: usize,
    slots: Mutex<Slots>,
    freed: Condvar,
}

impl std::fmt::Debug for ClientPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientPool")
            .field("endpoint", &self.options.endpoint)
            .field("max", &self.max)
            .finish()
    }
}

/// A connection checked out of a [`ClientPool`]; derefs to [`Client`] and goes back to the
/// pool when dropped.
pub struct PooledClient<'a> {
    pool: &'a ClientPool,
    client: Option<Client>,
}

impl std::ops::Deref for PooledClient<'_> {
    type Target = Client;
    fn deref(&self) -> &Client {
        self.client.as_ref().expect("present until drop")
    }
}

impl Drop for PooledClient<'_> {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            self.pool.lock().idle.push(client);
            self.pool.freed.notify_one();
        }
    }
}

impl ClientPool {
    /// A pool of at most `max` connections (at least one), opened lazily.
    pub fn new(options: ClientOptions, max: usize) -> ClientPool {
        ClientPool {
            options,
            max: max.max(1),
            slots: Mutex::new(Slots { idle: Vec::new(), open: 0 }),
            freed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Check out a connection: an idle one, a new one if the pool is below its limit, or the
    /// next one returned by another thread.
    pub fn get(&self) -> Result<PooledClient<'_>> {
        let mut slots = self.lock();
        loop {
            if let Some(client) = slots.idle.pop() {
                return Ok(PooledClient { pool: self, client: Some(client) });
            }
            if slots.open < self.max {
                slots.open += 1;
                drop(slots);
                return match Client::with_options(self.options.clone()) {
                    Ok(client) => Ok(PooledClient { pool: self, client: Some(client) }),
                    Err(e) => {
                        self.lock().open -= 1;
                        self.freed.notify_one();
                        Err(e)
                    }
                };
            }
            slots = self.freed.wait(slots).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Connections currently open (idle or checked out).
    pub fn open_connections(&self) -> usize {
        self.lock().open
    }

    /// A [`Backend`] whose every call checks a connection out of the pool. Connects once to
    /// learn whether the daemon offers OCR.
    pub fn backend(self: &Arc<Self>) -> Result<Backend> {
        let ocr = self.get()?.has_capability(capability::OCR);
        Ok(Backend {
            screen: self.clone(),
            input: self.clone(),
            accessibility: self.clone(),
            apps: self.clone(),
            ocr: if ocr { Some(self.clone()) } else { None },
        })
    }
}

impl ScreenCapture for ClientPool {
    fn displays(&self) -> Result<Vec<DisplayInfo>> {
        self.get()?.displays()
    }
    fn capture(&self, options: &CaptureOptions) -> Result<Frame> {
        self.get()?.capture(options)
    }
    fn has_permission(&self) -> Option<bool> {
        self.get().ok()?.has_permission()
    }
}

impl InputDriver for ClientPool {
    fn cursor_position(&self) -> Result<Point> {
        self.get()?.cursor_position()
    }
    fn mouse_move(&self, to: Point) -> Result<()> {
        self.get()?.mouse_move(to)
    }
    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> Result<()> {
        self.get()?.mouse_down(at, button, click_count, modifiers)
    }
    fn mouse_up(&self, at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers) -> Result<()> {
        self.get()?.mouse_up(at, button, click_count, modifiers)
    }
    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()> {
        self.get()?.mouse_drag_to(to, button)
    }
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        self.get()?.scroll(at, dx, dy)
    }
    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.get()?.key_down(key, modifiers)
    }
    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.get()?.key_up(key, modifiers)
    }
    fn type_text(&self, text: &str) -> Result<()> {
        self.get()?.type_text(text)
    }
    fn release_all(&self) -> Result<()> {
        self.get()?.release_all()
    }
    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        self.get()?.click(at, button, count, modifiers)
    }
    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        self.get()?.key_chord(chord)
    }
    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        self.get()?.drag(path, button, duration)
    }
    fn perform(&self, action: &Action) -> Result<()> {
        InputDriver::perform(&*self.get()?, action)
    }
}

impl Accessibility for ClientPool {
    fn is_trusted(&self) -> bool {
        self.get().is_ok_and(|c| c.is_trusted())
    }
    fn tree(&self, options: &TreeOptions) -> Result<Tree> {
        self.get()?.tree(options)
    }
    fn element_at(&self, point: Point) -> Result<Element> {
        self.get()?.element_at(point)
    }
    fn focused_element(&self) -> Result<Element> {
        self.get()?.focused_element()
    }
    fn element(&self, id: &ElementId) -> Result<Element> {
        self.get()?.element(id)
    }
    fn perform_action(&self, id: &ElementId, action: &str) -> Result<()> {
        self.get()?.perform_action(id, action)
    }
    fn set_value(&self, id: &ElementId, value: &str) -> Result<()> {
        self.get()?.set_value(id, value)
    }
    fn focus(&self, id: &ElementId) -> Result<()> {
        self.get()?.focus(id)
    }
    fn element_pid(&self, id: &ElementId) -> Result<Option<Pid>> {
        self.get()?.element_pid(id)
    }
}

impl AppControl for ClientPool {
    fn running_apps(&self) -> Result<Vec<AppInfo>> {
        self.get()?.running_apps()
    }
    fn frontmost_app(&self) -> Result<AppInfo> {
        self.get()?.frontmost_app()
    }
    fn windows(&self) -> Result<Vec<WindowInfo>> {
        self.get()?.windows()
    }
    fn launch(&self, app: &str) -> Result<Pid> {
        self.get()?.launch(app)
    }
    fn activate(&self, pid: Pid) -> Result<()> {
        self.get()?.activate(pid)
    }
    fn quit(&self, pid: Pid) -> Result<()> {
        self.get()?.quit(pid)
    }
    fn focus_window(&self, id: WindowId) -> Result<()> {
        self.get()?.focus_window(id)
    }
    fn open(&self, target: &str) -> Result<()> {
        self.get()?.open(target)
    }
    fn hide(&self, pid: Pid) -> Result<()> {
        self.get()?.hide(pid)
    }
    fn unhide(&self, pid: Pid) -> Result<()> {
        self.get()?.unhide(pid)
    }
}

impl TextRecognizer for ClientPool {
    /// A client recognizes a frame it captured by reference (no upload); the pool may pick a
    /// different connection than the one that captured, in which case the frame is uploaded.
    fn recognize(&self, frame: &Frame) -> Result<Vec<TextRegion>> {
        self.get()?.recognize(frame)
    }
}
