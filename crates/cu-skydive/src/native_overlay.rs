//! Native AppKit presentation for model-produced overlay commands.
//!
//! The handle contains no Objective-C objects. Producers update a small, coalescing mailbox and
//! the main queue owns every AppKit object for its entire lifetime. The annotation window ignores
//! the mouse; only the small status/stop window accepts mouse events.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use cu_core::{Point, Rect};

use crate::overlay::{OverlayCommand, OverlayStyle};

#[cfg(target_os = "macos")]
pub use platform::{NativeOverlay, NativeOverlayHandle};
#[cfg(not(target_os = "macos"))]
pub use platform::{NativeOverlay, NativeOverlayHandle};

/// An sRGB color. Four- and eight-digit values use `#ARGB` and `#AARRGGBB`, matching
/// `OverlayStyle`'s translucent `#CC101014` background default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rgba {
    red: u8,
    green: u8,
    blue: u8,
    alpha: u8,
}

impl Rgba {
    const FOREGROUND: Self = Self::new(0xff, 0xff, 0xff, 0xff);
    const BACKGROUND: Self = Self::new(0x10, 0x10, 0x14, 0xcc);
    const ACCENT: Self = Self::new(0x7c, 0x5c, 0xff, 0xff);

    const fn new(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self { red, green, blue, alpha }
    }

    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let bytes = text.as_bytes();
        let [b'#', digits @ ..] = bytes else {
            return None;
        };
        match digits {
            [r, g, b] => Some(Self::new(hex(*r)? * 17, hex(*g)? * 17, hex(*b)? * 17, 0xff)),
            [a, r, g, b] => Some(Self::new(hex(*r)? * 17, hex(*g)? * 17, hex(*b)? * 17, hex(*a)? * 17)),
            [r1, r0, g1, g0, b1, b0] => {
                Some(Self::new(hex_pair(*r1, *r0)?, hex_pair(*g1, *g0)?, hex_pair(*b1, *b0)?, 0xff))
            }
            [a1, a0, r1, r0, g1, g0, b1, b0] => Some(Self::new(
                hex_pair(*r1, *r0)?,
                hex_pair(*g1, *g0)?,
                hex_pair(*b1, *b0)?,
                hex_pair(*a1, *a0)?,
            )),
            _ => None,
        }
    }

    fn with_alpha_multiplier(self, multiplier: f64) -> Self {
        let alpha = (f64::from(self.alpha) * multiplier).round().clamp(0.0, 255.0) as u8;
        Self { alpha, ..self }
    }
}

fn hex(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

fn hex_pair(high: u8, low: u8) -> Option<u8> {
    Some(hex(high)? * 16 + hex(low)?)
}

#[derive(Debug, Clone, Copy)]
struct StyleColors {
    foreground: Rgba,
    background: Rgba,
    accent: Rgba,
}

impl StyleColors {
    fn new(style: &OverlayStyle) -> Self {
        Self {
            foreground: Rgba::parse(&style.foreground).unwrap_or(Rgba::FOREGROUND),
            background: Rgba::parse(&style.background).unwrap_or(Rgba::BACKGROUND),
            accent: Rgba::parse(&style.accent).unwrap_or(Rgba::ACCENT),
        }
    }
}

#[derive(Debug, Clone)]
enum DrawCommand {
    Text { text: String, at: Option<Point>, style: StyleColors },
    Highlight { rect: Rect, label: Option<String>, style: StyleColors },
    Arrow { from: Point, to: Point, style: StyleColors },
    Ellipse { rect: Rect, style: StyleColors },
    Path { points: Vec<Point>, style: StyleColors },
}

/// How long Skydive's cursor takes to glide to a new point.
const CURSOR_GLIDE: Duration = Duration::from_millis(110);
/// Click ripple duration after the cursor arrives.
const CURSOR_RIPPLE: Duration = Duration::from_millis(380);
/// How long the cursor stays visible after its last move.
const CURSOR_LINGER: Duration = Duration::from_millis(2_500);
/// Redraw interval while the cursor animates (~60 fps).
const CURSOR_FRAME: Duration = Duration::from_millis(16);

/// Skydive's own cursor animation, in global points.
#[derive(Debug, Clone, Copy)]
struct CursorAnim {
    from: Point,
    to: Point,
    start: Instant,
    click: bool,
}

impl CursorAnim {
    fn progress(&self, now: Instant) -> f64 {
        let t = now.saturating_duration_since(self.start).as_secs_f64() / CURSOR_GLIDE.as_secs_f64();
        let t = t.clamp(0.0, 1.0);
        // Ease-out cubic: fast start, gentle landing.
        1.0 - (1.0 - t).powi(3)
    }

    fn position(&self, now: Instant) -> Point {
        let p = self.progress(now);
        Point::new(self.from.x + (self.to.x - self.from.x) * p, self.from.y + (self.to.y - self.from.y) * p)
    }

    /// Ripple phase in 0..1 after arrival, when this move was a click.
    fn ripple(&self, now: Instant) -> Option<f64> {
        let arrived = self.start + CURSOR_GLIDE;
        if !self.click || now < arrived {
            return None;
        }
        let since = now - arrived;
        (since < CURSOR_RIPPLE).then(|| since.as_secs_f64() / CURSOR_RIPPLE.as_secs_f64())
    }

    fn animating(&self, now: Instant) -> bool {
        now < self.start + CURSOR_GLIDE + if self.click { CURSOR_RIPPLE } else { Duration::ZERO }
    }

    fn expired(&self, now: Instant) -> bool {
        now >= self.start + CURSOR_GLIDE + CURSOR_LINGER
    }
}

/// At most this many drawings are visible at once; the oldest is dropped first.
const MAX_DRAWINGS: usize = 48;

#[derive(Debug, Clone)]
struct Transient {
    command: DrawCommand,
    deadline: Instant,
}

impl Transient {
    fn from_command(command: OverlayCommand) -> Option<Self> {
        let (command, ttl_ms) = match command {
            OverlayCommand::Text { text, at, style, ttl_ms } => {
                if at.is_some_and(|point| !valid_point(point)) {
                    return None;
                }
                (DrawCommand::Text { text, at, style: StyleColors::new(&style) }, ttl_ms)
            }
            OverlayCommand::Highlight { rect, label, style, ttl_ms } => {
                let rect = normalized_rect(rect)?;
                (DrawCommand::Highlight { rect, label, style: StyleColors::new(&style) }, ttl_ms)
            }
            OverlayCommand::Arrow { from, to, style, ttl_ms } => {
                if !valid_point(from) || !valid_point(to) {
                    return None;
                }
                (DrawCommand::Arrow { from, to, style: StyleColors::new(&style) }, ttl_ms)
            }
            OverlayCommand::Ellipse { rect, style, ttl_ms } => {
                let rect = normalized_rect(rect)?;
                (DrawCommand::Ellipse { rect, style: StyleColors::new(&style) }, ttl_ms)
            }
            OverlayCommand::Path { points, style, ttl_ms } => {
                if points.len() < 2 || !points.iter().all(|point| valid_point(*point)) {
                    return None;
                }
                (DrawCommand::Path { points, style: StyleColors::new(&style) }, ttl_ms)
            }
            OverlayCommand::Status { .. }
            | OverlayCommand::Clear
            | OverlayCommand::Pen { .. }
            | OverlayCommand::Cursor { .. } => return None,
        };
        let ttl = Duration::from_millis(u64::from(ttl_ms));
        Some(Self { command, deadline: Instant::now() + ttl })
    }
}

fn valid_point(point: Point) -> bool {
    point.x.is_finite() && point.y.is_finite()
}

/// Normalize rectangle orientation and reject values that AppKit cannot safely draw.
fn normalized_rect(rect: Rect) -> Option<Rect> {
    if ![rect.x, rect.y, rect.width, rect.height].into_iter().all(f64::is_finite) {
        return None;
    }
    if rect.width == 0.0 || rect.height == 0.0 {
        return None;
    }
    let (x, width) = if rect.width < 0.0 { (rect.x + rect.width, -rect.width) } else { (rect.x, rect.width) };
    let (y, height) =
        if rect.height < 0.0 { (rect.y + rect.height, -rect.height) } else { (rect.y, rect.height) };
    Some(Rect::new(x, y, width, height))
}

/// Conversion from the toolkit's global top-left coordinates to one AppKit view's bottom-left
/// coordinates. `primary_top` is the top of the primary display in AppKit global coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CoordinateSpace {
    panel_x: f64,
    panel_y: f64,
    primary_top: f64,
}

impl CoordinateSpace {
    fn point(self, point: Point) -> Option<Point> {
        valid_point(point)
            .then(|| Point::new(point.x - self.panel_x, self.primary_top - point.y - self.panel_y))
    }

    fn rect(self, rect: Rect) -> Option<Rect> {
        let rect = normalized_rect(rect)?;
        Some(Rect::new(
            rect.x - self.panel_x,
            self.primary_top - rect.bottom() - self.panel_y,
            rect.width,
            rect.height,
        ))
    }
}

/// Position a small AppKit window at the top center of a visible frame (also in AppKit
/// bottom-left coordinates).
fn top_centered_frame(visible: Rect, width: f64, height: f64) -> Rect {
    let width = width.min(visible.width).max(1.0);
    let height = height.min(visible.height).max(1.0);
    Rect::new(
        visible.x + (visible.width - width) / 2.0,
        visible.y + visible.height - height - 12.0,
        width,
        height,
    )
}

/// Compute a bounded text bubble in global top-left coordinates. Text measurement is deliberately
/// conservative; AppKit performs the actual wrapping inside the returned rectangle.
fn text_bubble(text: &str, at: Option<Point>, bounds: Rect) -> Rect {
    let max_width = (bounds.width - 24.0).clamp(160.0, 560.0);
    let characters = text.chars().count().max(1) as f64;
    let width = (characters * 7.5 + 28.0).ceil().clamp(160.0, max_width);
    let characters_per_line = ((width - 28.0) / 7.5).max(1.0);
    let lines = (characters / characters_per_line).ceil().clamp(1.0, 8.0);
    let height = 28.0 + lines * 19.0;
    let (mut x, mut y) = at.map_or_else(
        || (bounds.x + (bounds.width - width) / 2.0, bounds.y + 110.0),
        |point| (point.x + 16.0, point.y + 16.0),
    );
    x = x.clamp(bounds.x + 12.0, (bounds.right() - width - 12.0).max(bounds.x + 12.0));
    y = y.clamp(bounds.y + 12.0, (bounds.bottom() - height - 12.0).max(bounds.y + 12.0));
    Rect::new(x, y, width, height)
}

/// Return the two wing points of an arrow head, in either coordinate system.
fn arrow_head(from: Point, to: Point, length: f64) -> Option<(Point, Point)> {
    let dx = to.x - from.x;
    let dy = to.y - from.y;
    let magnitude = dx.hypot(dy);
    if !magnitude.is_finite() || magnitude <= f64::EPSILON {
        return None;
    }
    let ux = dx / magnitude;
    let uy = dy / magnitude;
    let base = Point::new(to.x - ux * length, to.y - uy * length);
    let wing = length * 0.55;
    Some((
        Point::new(base.x - uy * wing, base.y + ux * wing),
        Point::new(base.x + uy * wing, base.y - ux * wing),
    ))
}

#[derive(Debug, Clone)]
struct Mail {
    status: String,
    items: Vec<Transient>,
    cursor: Option<CursorAnim>,
    /// Pen color while the user is drawing with the mouse.
    pen: Option<Rgba>,
    /// Incremented by every `Clear`, so the view can drop user strokes.
    clears: u64,
    generation: u64,
    closed: bool,
}

/// Latest-state mailbox: drawings accumulate (one text bubble at a time) and expire on their
/// own deadlines, status remains persistent, and `generation` changes whenever the drawing set
/// does. `scheduled` coalesces main-queue submissions.
#[derive(Debug, Default)]
struct Mailbox {
    status: String,
    items: Vec<Transient>,
    cursor: Option<CursorAnim>,
    pen: Option<Rgba>,
    clears: u64,
    generation: u64,
    scheduled: bool,
    closed: bool,
}

impl Mailbox {
    /// Apply a command and return whether the caller must schedule a drain.
    fn apply(&mut self, command: OverlayCommand) -> bool {
        if self.closed {
            return false;
        }
        match command.sanitized() {
            OverlayCommand::Status { text } => self.status = text,
            OverlayCommand::Clear => {
                self.clears = self.clears.wrapping_add(1);
                self.clear_transient();
            }
            OverlayCommand::Cursor { at, click } => {
                if !valid_point(at) {
                    return false;
                }
                let now = Instant::now();
                let from = self.cursor.map_or(at, |cursor| cursor.position(now));
                self.cursor = Some(CursorAnim { from, to: at, start: now, click });
                self.generation = self.generation.wrapping_add(1);
            }
            OverlayCommand::Pen { enabled, color } => {
                self.pen = enabled.then(|| {
                    color.as_deref().and_then(Rgba::parse).unwrap_or(Rgba::new(0xff, 0x3b, 0x30, 0xff))
                });
                self.generation = self.generation.wrapping_add(1);
            }
            command => {
                let Some(transient) = Transient::from_command(command) else {
                    return false;
                };
                if matches!(transient.command, DrawCommand::Text { .. }) {
                    self.items.retain(|item| !matches!(item.command, DrawCommand::Text { .. }));
                }
                if self.items.len() >= MAX_DRAWINGS {
                    self.items.remove(0);
                }
                self.items.push(transient);
                self.generation = self.generation.wrapping_add(1);
            }
        }
        self.mark_dirty()
    }

    fn clear_transient(&mut self) {
        self.items.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    /// Remove drawings whose deadline has passed.
    fn prune(&mut self, now: Instant) -> bool {
        if self.closed {
            return false;
        }
        let before = self.items.len();
        self.items.retain(|item| item.deadline > now);
        let mut changed = self.items.len() != before;
        if let Some(cursor) = self.cursor {
            if cursor.expired(now) {
                self.cursor = None;
                changed = true;
            } else if cursor.animating(now) {
                changed = true;
            }
        }
        if !changed {
            return false;
        }
        self.generation = self.generation.wrapping_add(1);
        self.mark_dirty()
    }

    /// Time until the earliest drawing expires.
    fn next_deadline(items: &[Transient], cursor: Option<CursorAnim>, now: Instant) -> Option<Duration> {
        let cursor = cursor.map(|cursor| {
            if cursor.animating(now) {
                CURSOR_FRAME
            } else {
                (cursor.start + CURSOR_GLIDE + CURSOR_LINGER).saturating_duration_since(now)
            }
        });
        items.iter().map(|item| item.deadline.saturating_duration_since(now)).chain(cursor).min()
    }

    fn close(&mut self) -> bool {
        if self.closed {
            return false;
        }
        self.closed = true;
        self.clear_transient();
        self.mark_dirty()
    }

    fn mark_dirty(&mut self) -> bool {
        if self.scheduled {
            return false;
        }
        self.scheduled = true;
        true
    }

    fn drain(&mut self) -> Mail {
        self.scheduled = false;
        Mail {
            status: self.status.clone(),
            items: self.items.clone(),
            cursor: self.cursor,
            pen: self.pen,
            clears: self.clears,
            generation: self.generation,
            closed: self.closed,
        }
    }
}

/// A once-only callback kept independent of AppKit so it can be tested without creating UI.
struct StopCallback(Mutex<Option<Box<dyn FnOnce() + Send + 'static>>>);

impl StopCallback {
    fn new(callback: impl FnOnce() + Send + 'static) -> Self {
        Self(Mutex::new(Some(Box::new(callback))))
    }

    fn fire(&self) {
        let callback = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(callback) = callback {
            // Do not unwind a client callback through an Objective-C action message.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback));
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::cell::RefCell;
    use std::fmt;
    use std::marker::PhantomData;
    use std::sync::{Arc, Weak};

    use dispatch2::{DispatchQueue, DispatchTime, MainThreadBound};
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::{AnyObject, NSObject};
    use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{
        NSApplication, NSBackingStoreType, NSBezierPath, NSButton, NSColor, NSEvent, NSFont, NSLineBreakMode,
        NSLineCapStyle, NSLineJoinStyle, NSPanel, NSScreen, NSStatusWindowLevel, NSTextAlignment,
        NSTextField, NSView, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSDate, NSDefaultRunLoopMode, NSObjectProtocol, NSPoint, NSRect, NSRunLoop, NSSize, NSString,
    };

    use super::*;
    use crate::error::{Error, Result};

    const CONTROL_WIDTH: f64 = 620.0;
    const CONTROL_HEIGHT: f64 = 60.0;

    /// Main-thread owner of the two panels. Dropping it requests closure through the same mailbox.
    pub struct NativeOverlay {
        shared: Arc<Shared>,
        // Construction and destruction stay on the thread that owns AppKit. The separate handle is
        // the intentionally thread-safe half of the API.
        _main_thread: PhantomData<*const ()>,
    }

    impl fmt::Debug for NativeOverlay {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.debug_struct("NativeOverlay").finish_non_exhaustive()
        }
    }

    /// Sendable command producer. Commands after `close` are ignored.
    #[derive(Clone)]
    pub struct NativeOverlayHandle {
        shared: Arc<Shared>,
    }

    impl fmt::Debug for NativeOverlayHandle {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.debug_struct("NativeOverlayHandle").finish_non_exhaustive()
        }
    }

    impl NativeOverlay {
        /// Create the nonactivating overlay panels.
        ///
        /// This must be called on the main thread. The process must service its main run loop for
        /// commands sent from other threads and for TTL expiry. No activation policy is changed and
        /// the application is never activated. `on_stop` runs once, on the main thread, when the
        /// stop button is clicked.
        pub fn new(on_stop: impl FnOnce() + Send + 'static) -> Result<(Self, NativeOverlayHandle)> {
            let mtm = MainThreadMarker::new().ok_or_else(|| {
                Error::Core(cu_core::Error::InvalidArgument(
                    "NativeOverlay::new must be called on the main thread".into(),
                ))
            })?;
            autoreleasepool(|_| {
                // Initializes AppKit if necessary, without finishing launching, activating, or
                // changing the host application's activation policy.
                let _application = NSApplication::sharedApplication(mtm);
                let shared = Arc::new(Shared {
                    mailbox: Mutex::new(Mailbox::default()),
                    ui: MainThreadBound::new(RefCell::new(None), mtm),
                    stop: StopCallback::new(on_stop),
                });
                let ui = Ui::new(mtm, Arc::downgrade(&shared))?;
                *shared.ui.get(mtm).borrow_mut() = Some(ui);
                let handle = NativeOverlayHandle { shared: shared.clone() };
                Ok((Self { shared, _main_thread: PhantomData }, handle))
            })
        }

        /// Service AppKit and the main dispatch queue for at most `duration`.
        ///
        /// Embedders with their own `NSApplication` run loop do not need this method. A CLI can call
        /// it periodically on the main thread to deliver overlay commands, TTL expiry, and Stop
        /// button events without taking over the process run loop.
        pub fn pump(&self, duration: Duration) {
            let Some(_mtm) = MainThreadMarker::new() else { return };
            let until = NSDate::dateWithTimeIntervalSinceNow(duration.as_secs_f64().max(0.001));
            autoreleasepool(|_| {
                // SAFETY: AppKit defines this immutable process-wide run-loop mode constant.
                let mode = unsafe { NSDefaultRunLoopMode };
                let _ = NSRunLoop::mainRunLoop().runMode_beforeDate(mode, &until);
            });
        }
    }

    impl Drop for NativeOverlay {
        fn drop(&mut self) {
            self.shared.close();
        }
    }

    impl NativeOverlayHandle {
        /// Sanitize and display a command. Rapid transient commands coalesce to the latest one.
        pub fn apply(&self, command: OverlayCommand) {
            self.shared.change(|mailbox| mailbox.apply(command));
        }

        /// Remove the transient text, highlight, or arrow without changing persistent status.
        pub fn clear(&self) {
            self.shared.change(|mailbox| {
                if mailbox.closed {
                    false
                } else {
                    mailbox.clear_transient();
                    mailbox.mark_dirty()
                }
            });
        }

        /// Close both panels. This is idempotent and does not invoke the stop callback.
        pub fn close(&self) {
            self.shared.close();
        }
    }

    struct Shared {
        mailbox: Mutex<Mailbox>,
        ui: MainThreadBound<RefCell<Option<Ui>>>,
        stop: StopCallback,
    }

    impl Shared {
        fn change(self: &Arc<Self>, update: impl FnOnce(&mut Mailbox) -> bool) {
            let schedule = {
                let mut mailbox = self.mailbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                update(&mut mailbox)
            };
            if schedule {
                self.schedule_drain();
            }
        }

        fn close(self: &Arc<Self>) {
            self.change(Mailbox::close);
        }

        fn prune(self: &Arc<Self>) {
            self.change(|mailbox| mailbox.prune(Instant::now()));
        }

        fn stop(self: &Arc<Self>) {
            // Close first so the UI is gone even if the callback panics.
            self.close();
            self.stop.fire();
        }

        fn schedule_drain(self: &Arc<Self>) {
            if let Some(mtm) = MainThreadMarker::new() {
                self.drain(mtm);
                return;
            }
            let shared = self.clone();
            DispatchQueue::main().exec_async(move || {
                // SAFETY: blocks submitted to the main dispatch queue execute on the main thread.
                let mtm = unsafe { MainThreadMarker::new_unchecked() };
                shared.drain(mtm);
            });
        }

        fn drain(self: &Arc<Self>, mtm: MainThreadMarker) {
            let mail = {
                let mut mailbox = self.mailbox.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                mailbox.drain()
            };
            autoreleasepool(|_| {
                let expiry = {
                    let mut slot = self.ui.get(mtm).borrow_mut();
                    slot.as_mut().and_then(|ui| ui.render(mtm, &mail))
                };
                if let Some(wait) = expiry {
                    let when = DispatchTime::try_from(wait + Duration::from_millis(5))
                        .unwrap_or(DispatchTime::FOREVER);
                    let shared = self.clone();
                    let result = DispatchQueue::main().after(when, move || shared.prune());
                    debug_assert!(result.is_ok(), "bounded overlay TTL must be representable");
                }
            });
        }
    }

    #[derive(Debug, Clone)]
    enum Drawing {
        Text { bubble: Rect, style: StyleColors },
        Highlight { rect: Rect, style: StyleColors },
        Arrow { from: Point, to: Point, style: StyleColors },
        Ellipse { rect: Rect, style: StyleColors },
        Path { points: Vec<Point>, style: StyleColors },
        Cursor { at: Point, ripple: Option<f64> },
    }

    define_class!(
        // SAFETY: NSView's drawing contract is upheld; ivars contain only plain Rust geometry and
        // all access is main-thread-only.
        #[unsafe(super(NSView))]
        #[thread_kind = MainThreadOnly]
        #[ivars = RefCell<ViewState>]
        struct AnnotationView;

        impl AnnotationView {
            #[unsafe(method(acceptsFirstMouse:))]
            fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
                true
            }

            #[unsafe(method(mouseDown:))]
            fn mouse_down(&self, event: &NSEvent) {
                self.stroke_event(event, true);
            }

            #[unsafe(method(mouseDragged:))]
            fn mouse_dragged(&self, event: &NSEvent) {
                self.stroke_event(event, false);
            }

            #[unsafe(method(mouseUp:))]
            fn mouse_up(&self, event: &NSEvent) {
                self.stroke_event(event, false);
                self.ivars().borrow_mut().drawing_stroke = false;
            }

            #[unsafe(method(drawRect:))]
            fn draw_rect(&self, _dirty_rect: NSRect) {
                let state = self.ivars().borrow().clone();
                for (rgba, points) in &state.strokes {
                    if points.len() < 2 {
                        continue;
                    }
                    let path = NSBezierPath::bezierPath();
                    path.setLineWidth(5.0);
                    path.setLineCapStyle(NSLineCapStyle::Round);
                    path.setLineJoinStyle(NSLineJoinStyle::Round);
                    path.moveToPoint(ns_point(points[0]));
                    for point in &points[1..] {
                        path.lineToPoint(ns_point(*point));
                    }
                    color(*rgba).setStroke();
                    path.stroke();
                }
                for drawing in state.drawings {
                match Some(drawing) {
                    Some(Drawing::Text { bubble, style }) => {
                        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                            ns_rect(bubble),
                            10.0,
                            10.0,
                        );
                        color(style.background).setFill();
                        path.fill();
                        color(style.accent.with_alpha_multiplier(0.75)).setStroke();
                        path.setLineWidth(1.5);
                        path.stroke();
                    }
                    Some(Drawing::Highlight { rect, style }) => {
                        let path = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
                            ns_rect(rect),
                            6.0,
                            6.0,
                        );
                        color(style.accent.with_alpha_multiplier(0.12)).setFill();
                        path.fill();
                        color(style.accent).setStroke();
                        path.setLineWidth(3.0);
                        path.stroke();
                    }
                    Some(Drawing::Arrow { from, to, style }) => {
                        let path = NSBezierPath::bezierPath();
                        path.setLineWidth(4.0);
                        path.setLineCapStyle(NSLineCapStyle::Round);
                        path.setLineJoinStyle(NSLineJoinStyle::Round);
                        if let Some((left, right)) = arrow_head(from, to, 15.0) {
                            path.moveToPoint(ns_point(from));
                            path.lineToPoint(ns_point(to));
                            path.moveToPoint(ns_point(left));
                            path.lineToPoint(ns_point(to));
                            path.lineToPoint(ns_point(right));
                        } else {
                            path.appendBezierPathWithOvalInRect(NSRect::new(
                                NSPoint::new(to.x - 4.0, to.y - 4.0),
                                NSSize::new(8.0, 8.0),
                            ));
                        }
                        color(style.accent).setStroke();
                        path.stroke();
                    }
                    Some(Drawing::Ellipse { rect, style }) => {
                        let path = NSBezierPath::bezierPathWithOvalInRect(ns_rect(rect));
                        path.setLineWidth(4.0);
                        color(style.accent).setStroke();
                        path.stroke();
                    }
                    Some(Drawing::Path { points, style }) => {
                        let path = NSBezierPath::bezierPath();
                        path.setLineWidth(4.0);
                        path.setLineCapStyle(NSLineCapStyle::Round);
                        path.setLineJoinStyle(NSLineJoinStyle::Round);
                        let mut points = points.iter();
                        if let Some(first) = points.next() {
                            path.moveToPoint(ns_point(*first));
                            for point in points {
                                path.lineToPoint(ns_point(*point));
                            }
                        }
                        color(style.accent).setStroke();
                        path.stroke();
                    }
                    Some(Drawing::Cursor { at, ripple }) => draw_cursor(at, ripple),
                    None => {}
                }
                }
            }
        }
    );

    /// Everything the annotation view paints: model drawings plus the user's pen strokes.
    #[derive(Debug, Clone, Default)]
    struct ViewState {
        drawings: Vec<Drawing>,
        strokes: Vec<(Rgba, Vec<Point>)>,
        pen: Option<Rgba>,
        drawing_stroke: bool,
    }

    impl AnnotationView {
        fn new(mtm: MainThreadMarker, frame: NSRect) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(RefCell::new(ViewState::default()));
            // SAFETY: standard NSView designated initializer on a freshly allocated subclass.
            unsafe { msg_send![super(this), initWithFrame: frame] }
        }

        fn set_drawings(&self, drawings: Vec<Drawing>) {
            self.ivars().borrow_mut().drawings = drawings;
            self.setNeedsDisplay(true);
        }

        fn set_pen(&self, pen: Option<Rgba>) {
            let mut state = self.ivars().borrow_mut();
            state.pen = pen;
            state.drawing_stroke = false;
        }

        fn clear_strokes(&self) {
            self.ivars().borrow_mut().strokes.clear();
            self.setNeedsDisplay(true);
        }

        fn has_strokes(&self) -> bool {
            !self.ivars().borrow().strokes.is_empty()
        }

        fn local_point(&self, event: &NSEvent) -> Point {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            Point::new(point.x, point.y)
        }

        fn stroke_event(&self, event: &NSEvent, begin: bool) {
            let point = self.local_point(event);
            let mut state = self.ivars().borrow_mut();
            let Some(pen) = state.pen else { return };
            if begin || !state.drawing_stroke {
                if state.strokes.len() >= 256 {
                    state.strokes.remove(0);
                }
                state.strokes.push((pen, Vec::with_capacity(64)));
                state.drawing_stroke = true;
            }
            if let Some((_, points)) = state.strokes.last_mut() {
                if points.len() < 4_096 {
                    points.push(point);
                }
            }
            drop(state);
            self.setNeedsDisplay(true);
        }
    }

    define_class!(
        // SAFETY: NSObject has no extra subclassing requirements. The weak owner prevents a cycle
        // through the retained target and its panel.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[ivars = Weak<Shared>]
        struct StopTarget;

        unsafe impl NSObjectProtocol for StopTarget {}

        impl StopTarget {
            #[unsafe(method(stop:))]
            fn stop(&self, _sender: Option<&AnyObject>) {
                if let Some(shared) = self.ivars().upgrade() {
                    shared.stop();
                }
            }
        }
    );

    impl StopTarget {
        fn new(mtm: MainThreadMarker, shared: Weak<Shared>) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(shared);
            // SAFETY: plain NSObject initializer on a freshly allocated instance.
            unsafe { msg_send![super(this), init] }
        }
    }

    #[derive(Clone, PartialEq)]
    struct ScreenLayout {
        /// One AppKit frame (bottom-left origin) per display. A single window spanning displays
        /// is shown on only one of them when displays have separate Spaces, so every display gets
        /// its own annotation panel.
        screens: Vec<Rect>,
        control_frame: Rect,
        /// Global (top-left origin) rect of the display showing the control bar; untargeted text
        /// bubbles appear here.
        main_global: Rect,
        primary_top: f64,
    }

    /// One transparent annotation panel covering one display.
    struct Surface {
        panel: Retained<NSPanel>,
        view: Retained<AnnotationView>,
        text_label: Retained<NSTextField>,
        highlight_label: Retained<NSTextField>,
        space: CoordinateSpace,
        /// This display in global top-left coordinates.
        global: Rect,
    }

    impl Surface {
        fn new(mtm: MainThreadMarker, frame: Rect, primary_top: f64) -> Self {
            let panel = make_panel(mtm, frame, true, Rgba::new(0, 0, 0, 0));
            let view_frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(frame.width, frame.height));
            let view = AnnotationView::new(mtm, view_frame);
            view.setAutoresizingMask(
                objc2_app_kit::NSAutoresizingMaskOptions::ViewWidthSizable
                    | objc2_app_kit::NSAutoresizingMaskOptions::ViewHeightSizable,
            );
            panel.setContentView(Some(&view));

            let text_label = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
            text_label.setFont(Some(&NSFont::systemFontOfSize(15.0)));
            text_label.setMaximumNumberOfLines(8);
            text_label.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
            text_label.setAlignment(NSTextAlignment::Left);
            text_label.setHidden(true);
            view.addSubview(&text_label);

            let highlight_label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            highlight_label.setFont(Some(&NSFont::boldSystemFontOfSize(12.0)));
            highlight_label.setMaximumNumberOfLines(1);
            highlight_label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            highlight_label.setAlignment(NSTextAlignment::Center);
            highlight_label.setHidden(true);
            view.addSubview(&highlight_label);

            Self {
                panel,
                view,
                text_label,
                highlight_label,
                space: CoordinateSpace { panel_x: frame.x, panel_y: frame.y, primary_top },
                global: Rect::new(frame.x, primary_top - frame.y - frame.height, frame.width, frame.height),
            }
        }

        fn contains(&self, point: Point) -> bool {
            point.x >= self.global.x
                && point.x < self.global.x + self.global.width
                && point.y >= self.global.y
                && point.y < self.global.y + self.global.height
        }

        /// Convert global drawings to this panel's coordinates.
        fn local(&self, command: &DrawCommand, bubble: Option<Rect>) -> Option<Drawing> {
            let space = &self.space;
            Some(match command {
                DrawCommand::Text { style, .. } => {
                    Drawing::Text { bubble: space.rect(bubble?)?, style: *style }
                }
                DrawCommand::Highlight { rect, style, .. } => {
                    Drawing::Highlight { rect: space.rect(*rect)?, style: *style }
                }
                DrawCommand::Arrow { from, to, style } => {
                    Drawing::Arrow { from: space.point(*from)?, to: space.point(*to)?, style: *style }
                }
                DrawCommand::Ellipse { rect, style } => {
                    Drawing::Ellipse { rect: space.rect(*rect)?, style: *style }
                }
                DrawCommand::Path { points, style } => {
                    let points: Vec<Point> = points.iter().filter_map(|p| space.point(*p)).collect();
                    if points.len() < 2 {
                        return None;
                    }
                    Drawing::Path { points, style: *style }
                }
            })
        }

        fn close(&self) {
            self.panel.close();
        }
    }

    struct Ui {
        surfaces: Vec<Surface>,
        control_panel: Retained<NSPanel>,
        status_label: Retained<NSTextField>,
        _stop_target: Retained<StopTarget>,
        layout: ScreenLayout,
        rendered_generation: u64,
        rendered_clears: u64,
        closed: bool,
    }

    impl Ui {
        fn new(mtm: MainThreadMarker, shared: Weak<Shared>) -> Result<Self> {
            let layout = screen_layout(mtm).ok_or_else(|| {
                Error::Core(cu_core::Error::NotFound("no displays available for the native overlay".into()))
            })?;
            let surfaces =
                layout.screens.iter().map(|frame| Surface::new(mtm, *frame, layout.primary_top)).collect();
            let control_panel = make_panel(mtm, layout.control_frame, false, Rgba::BACKGROUND);
            control_panel.setLevel(NSStatusWindowLevel + 1);

            let status_label = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
            status_label.setFont(Some(&NSFont::systemFontOfSize(13.0)));
            status_label.setTextColor(Some(&color(Rgba::FOREGROUND)));
            status_label.setMaximumNumberOfLines(2);
            status_label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            status_label.setFrame(NSRect::new(
                NSPoint::new(14.0, 8.0),
                NSSize::new(CONTROL_WIDTH - 14.0 - 74.0 - 26.0, CONTROL_HEIGHT - 16.0),
            ));

            let stop_target = StopTarget::new(mtm, shared);
            // SAFETY: StopTarget implements the provided selector and remains retained by Ui.
            let stop_button = unsafe {
                NSButton::buttonWithTitle_target_action(
                    &NSString::from_str("Stop"),
                    Some(&stop_target),
                    Some(sel!(stop:)),
                    mtm,
                )
            };
            stop_button.setFrame(NSRect::new(
                NSPoint::new(CONTROL_WIDTH - 74.0 - 12.0, (CONTROL_HEIGHT - 30.0) / 2.0),
                NSSize::new(74.0, 30.0),
            ));

            let content = control_panel.contentView().ok_or_else(|| {
                Error::Core(cu_core::Error::Other("AppKit control panel has no content view".into()))
            })?;
            content.addSubview(&status_label);
            content.addSubview(&stop_button);
            control_panel.orderFrontRegardless();

            Ok(Self {
                surfaces,
                control_panel,
                status_label,
                _stop_target: stop_target,
                layout,
                rendered_generation: 0,
                rendered_clears: 0,
                closed: false,
            })
        }

        /// Returns the delay until the next drawing expires when a new drawing set was rendered.
        fn render(&mut self, mtm: MainThreadMarker, mail: &Mail) -> Option<Duration> {
            if self.closed {
                return None;
            }
            if mail.closed {
                self.close();
                return None;
            }
            if let Some(layout) = screen_layout(mtm) {
                if layout.screens != self.layout.screens {
                    // Displays changed: rebuild one panel per display and force a redraw.
                    for surface in &self.surfaces {
                        surface.close();
                    }
                    self.surfaces = layout
                        .screens
                        .iter()
                        .map(|frame| Surface::new(mtm, *frame, layout.primary_top))
                        .collect();
                    self.rendered_generation = mail.generation.wrapping_sub(1);
                }
                self.layout = layout;
            }
            self.control_panel.setFrame_display(ns_rect(self.layout.control_frame), true);
            self.status_label.setStringValue(&NSString::from_str(&mail.status));
            self.control_panel.orderFrontRegardless();

            if mail.generation == self.rendered_generation {
                return None;
            }
            self.rendered_generation = mail.generation;
            let clear_strokes = mail.clears != self.rendered_clears;
            self.rendered_clears = mail.clears;

            let labeled = mail.items.iter().rposition(
                |item| matches!(&item.command, DrawCommand::Highlight { label: Some(l), .. } if !l.is_empty()),
            );
            let main_global = self.layout.main_global;
            // Text bubbles are laid out once in global coordinates.
            let bubbles: Vec<Option<Rect>> = mail
                .items
                .iter()
                .map(|item| match &item.command {
                    DrawCommand::Text { text, at, .. } => {
                        let bounds = at
                            .and_then(|at| self.surfaces.iter().find(|s| s.contains(at)).map(|s| s.global))
                            .unwrap_or(main_global);
                        Some(text_bubble(text, *at, bounds))
                    }
                    _ => None,
                })
                .collect();

            for surface in &self.surfaces {
                if clear_strokes {
                    surface.view.clear_strokes();
                }
                surface.view.set_pen(mail.pen);
                surface.panel.setIgnoresMouseEvents(mail.pen.is_none());
                surface.text_label.setHidden(true);
                surface.highlight_label.setHidden(true);

                let mut drawings = Vec::with_capacity(mail.items.len());
                for (index, item) in mail.items.iter().enumerate() {
                    let Some(drawing) = surface.local(&item.command, bubbles[index]) else { continue };
                    match (&item.command, &drawing) {
                        (DrawCommand::Text { text, style, .. }, Drawing::Text { bubble, .. }) => {
                            let global = bubbles[index].unwrap_or(main_global);
                            if surface.contains(Point::new(global.x + 1.0, global.y + 1.0)) {
                                surface.text_label.setStringValue(&NSString::from_str(text));
                                surface.text_label.setTextColor(Some(&color(style.foreground)));
                                surface.text_label.setFrame(inset(ns_rect(*bubble), 12.0, 8.0));
                                surface.text_label.setHidden(false);
                            }
                        }
                        (
                            DrawCommand::Highlight { rect: global, label: Some(label), style },
                            Drawing::Highlight { rect, .. },
                        ) if labeled == Some(index) && surface.contains(Point::new(global.x, global.y)) => {
                            let width = (label.chars().count() as f64 * 7.0 + 20.0).clamp(60.0, 320.0);
                            let local = NSRect::new(
                                NSPoint::new(rect.x, rect.y + rect.height + 6.0),
                                NSSize::new(width, 24.0),
                            );
                            surface.highlight_label.setStringValue(&NSString::from_str(label));
                            surface.highlight_label.setTextColor(Some(&color(style.foreground)));
                            surface.highlight_label.setBackgroundColor(Some(&color(style.background)));
                            surface.highlight_label.setDrawsBackground(true);
                            surface.highlight_label.setFrame(local);
                            surface.highlight_label.setHidden(false);
                        }
                        _ => {}
                    }
                    drawings.push(drawing);
                }
                if let Some(cursor) = mail.cursor {
                    let now = Instant::now();
                    let at = cursor.position(now);
                    if surface.contains(at) {
                        if let Some(local) = surface.space.point(at) {
                            drawings.push(Drawing::Cursor { at: local, ripple: cursor.ripple(now) });
                        }
                    }
                }
                let visible = !drawings.is_empty() || mail.pen.is_some() || surface.view.has_strokes();
                surface.view.set_drawings(drawings);
                if visible {
                    surface.panel.orderFrontRegardless();
                } else {
                    surface.panel.orderOut(None);
                }
            }
            Mailbox::next_deadline(&mail.items, mail.cursor, Instant::now())
        }

        fn close(&mut self) {
            if self.closed {
                return;
            }
            self.closed = true;
            for surface in &self.surfaces {
                surface.close();
            }
            self.control_panel.close();
        }
    }

    impl Drop for Ui {
        fn drop(&mut self) {
            self.close();
        }
    }

    /// Skydive's pointer: a violet arrow with a white outline, tip at `at` (AppKit coordinates,
    /// y up), plus an expanding ring for clicks.
    fn draw_cursor(at: Point, ripple: Option<f64>) {
        let accent = Rgba::ACCENT;
        if let Some(phase) = ripple {
            let radius = 6.0 + 22.0 * phase;
            let ring = NSBezierPath::bezierPathWithOvalInRect(NSRect::new(
                NSPoint::new(at.x - radius, at.y - radius),
                NSSize::new(radius * 2.0, radius * 2.0),
            ));
            ring.setLineWidth(3.0);
            color(accent.with_alpha_multiplier(1.0 - phase)).setStroke();
            ring.stroke();
        }
        // Classic arrow outline, about 24 pt tall, hanging down-right from the tip.
        const SHAPE: [(f64, f64); 7] = [
            (0.0, 0.0),
            (0.0, -20.0),
            (5.0, -15.5),
            (9.0, -23.5),
            (12.5, -22.0),
            (8.5, -14.0),
            (15.0, -14.0),
        ];
        let path = NSBezierPath::bezierPath();
        path.moveToPoint(NSPoint::new(at.x, at.y));
        for (dx, dy) in &SHAPE[1..] {
            path.lineToPoint(NSPoint::new(at.x + dx, at.y + dy));
        }
        path.closePath();
        path.setLineJoinStyle(NSLineJoinStyle::Round);
        path.setLineWidth(2.0);
        color(accent).setFill();
        path.fill();
        color(Rgba::FOREGROUND).setStroke();
        path.stroke();
    }

    fn make_panel(
        mtm: MainThreadMarker,
        frame: Rect,
        ignores_mouse: bool,
        background: Rgba,
    ) -> Retained<NSPanel> {
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            ns_rect(frame),
            NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: we hold our own strong reference, so AppKit must not release it on close.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&color(background)));
        panel.setLevel(NSStatusWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
        panel.setHidesOnDeactivate(false);
        panel.setMovable(false);
        panel.setMovableByWindowBackground(false);
        panel.setIgnoresMouseEvents(ignores_mouse);
        panel.setExcludedFromWindowsMenu(true);
        panel.setFloatingPanel(true);
        panel.setBecomesKeyOnlyIfNeeded(true);
        panel
    }

    fn screen_layout(mtm: MainThreadMarker) -> Option<ScreenLayout> {
        let screens = NSScreen::screens(mtm);
        let primary = screens.firstObject()?;
        let primary_frame = from_ns_rect(primary.frame());
        let primary_top = primary_frame.y + primary_frame.height;
        let frames: Vec<Rect> = screens.iter().map(|screen| from_ns_rect(screen.frame())).collect();
        let status_screen = NSScreen::mainScreen(mtm).unwrap_or(primary);
        let status_frame = from_ns_rect(status_screen.frame());
        let visible = from_ns_rect(status_screen.visibleFrame());
        let control_frame = top_centered_frame(visible, CONTROL_WIDTH, CONTROL_HEIGHT);
        let main_global = Rect::new(
            status_frame.x,
            primary_top - status_frame.y - status_frame.height,
            status_frame.width,
            status_frame.height,
        );
        Some(ScreenLayout { screens: frames, control_frame, main_global, primary_top })
    }

    fn color(rgba: Rgba) -> Retained<NSColor> {
        NSColor::colorWithSRGBRed_green_blue_alpha(
            f64::from(rgba.red) / 255.0,
            f64::from(rgba.green) / 255.0,
            f64::from(rgba.blue) / 255.0,
            f64::from(rgba.alpha) / 255.0,
        )
    }

    fn ns_point(point: Point) -> NSPoint {
        NSPoint::new(point.x, point.y)
    }

    fn ns_rect(rect: Rect) -> NSRect {
        NSRect::new(NSPoint::new(rect.x, rect.y), NSSize::new(rect.width, rect.height))
    }

    fn from_ns_rect(rect: NSRect) -> Rect {
        Rect::new(rect.origin.x, rect.origin.y, rect.size.width, rect.size.height)
    }

    fn inset(rect: NSRect, horizontal: f64, vertical: f64) -> NSRect {
        NSRect::new(
            NSPoint::new(rect.origin.x + horizontal, rect.origin.y + vertical),
            NSSize::new(
                (rect.size.width - horizontal * 2.0).max(1.0),
                (rect.size.height - vertical * 2.0).max(1.0),
            ),
        )
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::{Duration, OverlayCommand};
    use crate::error::{Error, Result};

    /// Unsupported non-macOS fallback type; construction always returns an error.
    #[derive(Debug)]
    pub struct NativeOverlay;

    /// Non-macOS handles are never successfully constructed.
    #[derive(Clone, Debug)]
    pub struct NativeOverlayHandle;

    impl NativeOverlay {
        /// Native overlays require macOS AppKit.
        pub fn new(on_stop: impl FnOnce() + Send + 'static) -> Result<(Self, NativeOverlayHandle)> {
            drop(on_stop);
            Err(Error::Core(cu_core::Error::Unsupported(
                "native overlays are only available on macOS".into(),
            )))
        }

        /// Non-macOS fallback; there is no AppKit run loop to service.
        pub fn pump(&self, _duration: Duration) {}
    }

    impl NativeOverlayHandle {
        pub fn apply(&self, _command: OverlayCommand) {}
        pub fn clear(&self) {}
        pub fn close(&self) {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use super::*;

    fn text(value: &str) -> OverlayCommand {
        OverlayCommand::Text { text: value.into(), at: None, style: OverlayStyle::default(), ttl_ms: 1_000 }
    }

    fn arrow(y: f64) -> OverlayCommand {
        OverlayCommand::Arrow {
            from: Point::new(0.0, y),
            to: Point::new(100.0, y),
            style: OverlayStyle::default(),
            ttl_ms: 1_000,
        }
    }

    #[test]
    fn parses_hex_colors_without_indexing_non_utf8_text() {
        assert_eq!(Rgba::parse("#fff"), Some(Rgba::new(255, 255, 255, 255)));
        assert_eq!(Rgba::parse("#1234"), Some(Rgba::new(0x22, 0x33, 0x44, 0x11)));
        assert_eq!(Rgba::parse("#CC101014"), Some(Rgba::BACKGROUND));
        assert_eq!(Rgba::parse(" #7c5Cff "), Some(Rgba::ACCENT));
        for invalid in ["", "ffffff", "#12", "#ggg", "#ééé", "#0011223344"] {
            assert_eq!(Rgba::parse(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn validates_and_normalizes_geometry() {
        assert_eq!(normalized_rect(Rect::new(10.0, 20.0, -4.0, -8.0)), Some(Rect::new(6.0, 12.0, 4.0, 8.0)));
        assert_eq!(normalized_rect(Rect::new(0.0, 0.0, 0.0, 2.0)), None);
        assert_eq!(normalized_rect(Rect::new(f64::NAN, 0.0, 1.0, 1.0)), None);

        let space = CoordinateSpace { panel_x: -100.0, panel_y: -50.0, primary_top: 1_000.0 };
        assert_eq!(space.point(Point::new(20.0, 30.0)), Some(Point::new(120.0, 1_020.0)));
        assert_eq!(space.rect(Rect::new(20.0, 30.0, 40.0, 50.0)), Some(Rect::new(120.0, 970.0, 40.0, 50.0)));
    }

    #[test]
    fn positions_controls_and_arrow_heads() {
        let frame = top_centered_frame(Rect::new(0.0, 0.0, 1_000.0, 800.0), 400.0, 50.0);
        assert_eq!(frame, Rect::new(300.0, 738.0, 400.0, 50.0));
        let (left, right) = arrow_head(Point::new(0.0, 0.0), Point::new(100.0, 0.0), 10.0).unwrap();
        assert_eq!(left, Point::new(90.0, 5.5));
        assert_eq!(right, Point::new(90.0, -5.5));
        assert_eq!(arrow_head(Point::ZERO, Point::ZERO, 10.0), None);
    }

    #[test]
    fn mailbox_coalesces_transients_and_preserves_status() {
        let mut mailbox = Mailbox::default();
        assert!(mailbox.apply(OverlayCommand::Status { text: "Working".into() }));
        assert!(!mailbox.apply(text("first")));
        assert!(!mailbox.apply(text("latest")));
        assert!(mailbox.scheduled);

        let mail = mailbox.drain();
        assert_eq!(mail.status, "Working");
        assert!(!mailbox.scheduled);
        assert_eq!(mail.items.len(), 1, "text bubbles replace one another");
        let DrawCommand::Text { text, .. } = &mail.items[0].command else {
            panic!("latest text was not retained");
        };
        assert_eq!(text, "latest");
    }

    #[test]
    fn drawings_accumulate_and_expire_individually() {
        let mut mailbox = Mailbox::default();
        assert!(mailbox.apply(arrow(1.0)));
        mailbox.drain();
        mailbox.apply(OverlayCommand::Ellipse {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            style: OverlayStyle::default(),
            ttl_ms: 60_000,
        });
        mailbox.apply(OverlayCommand::Path {
            points: vec![Point::new(0.0, 0.0), Point::new(5.0, 5.0)],
            style: OverlayStyle::default(),
            ttl_ms: 60_000,
        });
        assert!(!mailbox.apply(OverlayCommand::Path {
            points: vec![Point::new(0.0, 0.0)],
            style: OverlayStyle::default(),
            ttl_ms: 1_000,
        }));
        assert_eq!(mailbox.drain().items.len(), 3);

        let later = Instant::now() + Duration::from_secs(5);
        assert!(mailbox.prune(later), "the 1 s arrow expires");
        let mail = mailbox.drain();
        assert_eq!(mail.items.len(), 2);
        assert!(Mailbox::next_deadline(&mail.items, None, later).unwrap() > Duration::from_secs(50));
        assert!(!mailbox.prune(later), "nothing else is due");

        mailbox.apply(OverlayCommand::Clear);
        assert!(mailbox.drain().items.is_empty());
        for y in 0..100 {
            mailbox.apply(arrow(f64::from(y)));
        }
        assert_eq!(mailbox.drain().items.len(), MAX_DRAWINGS);
    }

    #[test]
    fn cursor_glides_ripples_and_fades() {
        let mut mailbox = Mailbox::default();
        mailbox.apply(OverlayCommand::Cursor { at: Point::new(100.0, 100.0), click: false });
        mailbox.apply(OverlayCommand::Cursor { at: Point::new(300.0, 100.0), click: true });
        let cursor = mailbox.drain().cursor.unwrap();
        assert!(cursor.from.x <= 100.5, "second glide starts where the cursor is");
        let start = cursor.start;
        assert_eq!(cursor.position(start + CURSOR_GLIDE), Point::new(300.0, 100.0));
        let mid = cursor.position(start + CURSOR_GLIDE / 2);
        assert!(mid.x > 200.0 && mid.x < 300.0, "ease-out covers most of the way early");
        assert!(cursor.ripple(start).is_none());
        assert!(cursor.ripple(start + CURSOR_GLIDE + Duration::from_millis(100)).is_some());
        assert_eq!(Mailbox::next_deadline(&[], Some(cursor), start), Some(CURSOR_FRAME));
        assert!(mailbox.prune(start + Duration::from_millis(50)), "animation frames redraw");
        mailbox.drain();
        assert!(mailbox.prune(start + CURSOR_GLIDE + CURSOR_LINGER), "cursor fades out");
        assert!(mailbox.drain().cursor.is_none());
    }

    #[test]
    fn close_is_terminal_and_idempotent() {
        let mut mailbox = Mailbox::default();
        assert!(mailbox.apply(text("visible")));
        // The pending drain will observe closure; no duplicate main-queue submission is needed.
        assert!(!mailbox.close());
        let mail = mailbox.drain();
        assert!(mail.closed);
        assert!(mail.items.is_empty());
        assert!(!mailbox.close());
        assert!(!mailbox.apply(text("ignored")));
        assert!(!mailbox.prune(Instant::now() + Duration::from_secs(60)));

        let mut idle = Mailbox::default();
        assert!(idle.close());
        assert!(idle.drain().closed);
    }

    #[test]
    fn stop_callback_runs_at_most_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let observed = calls.clone();
        let callback = StopCallback::new(move || {
            observed.fetch_add(1, Ordering::Relaxed);
        });
        callback.fire();
        callback.fire();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn handle_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<NativeOverlayHandle>();
    }
}
