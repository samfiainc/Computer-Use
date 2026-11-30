//! [`InputDriver`] over RFB PointerEvent / KeyEvent.
//!
//! Events are written to the VNC socket and reach the guest through QEMU's emulated USB
//! tablet and keyboard: no HTTP round trip, no process started in the guest. What QEMU's
//! keyboard cannot express (see [`keysym`](super::keysym)) and horizontal scrolling (QEMU
//! maps only the vertical wheel buttons) fall back to the HTTP driver, [`GuestInput`].
//!
//! # Pacing
//!
//! The guest reads QEMU's USB keyboard once per 10 ms poll, one scancode per read. Events
//! sent faster pile up in QEMU, and past a few hundred they are dropped without notice. A
//! dropped key release is not just a lost character: QEMU believes the key is up, the guest
//! never hears of it, and the key auto-repeats until it is pressed again. Every event
//! therefore takes a token from a per-device bucket ([`Pacing`]): a click or a chord goes
//! out at once, a text or a run of calls is slowed to the rate the guest reads. The guest's
//! libinput adds one rule of its own for mouse buttons ([`Pacing::repress_gap`]).
//! `docs/vnc.md` in this crate has the measurements behind the defaults.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cu_core::{Error, InputDriver, Key, KeyChord, Modifiers, MouseButton, Point, Result};

use super::client::VncClient;
use super::keysym::{
    char_stroke, key_stroke, modifier_keysyms, scancodes, swallowed_by_qemu, Stroke, SHIFT_L,
};
use super::proto::{self, button};
use crate::guest::Guest;
use crate::input::{notches, GuestInput};

/// How fast events may be sent. The defaults are measured; see the module documentation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pacing {
    /// Keyboard scancodes that may be sent back to back (a key press or release is one
    /// scancode, two for the navigation keys and Super).
    pub key_burst: u32,
    /// After a burst, one more scancode is allowed per `key_interval`: the guest reads one
    /// per poll of the USB keyboard, measured at 10.9 ms.
    pub key_interval: Duration,
    /// Pointer events that may be sent back to back. QEMU's queue holds 15 button changes;
    /// moves between them are merged.
    pub pointer_burst: u32,
    /// After a burst, one more pointer event is allowed per `pointer_interval`.
    pub pointer_interval: Duration,
    /// Shortest time between releasing a mouse button and pressing it again. The guest's
    /// libinput treats a release followed by a press within 25 ms as contact bounce and
    /// swallows both, so the second click of a fast double click would vanish.
    pub repress_gap: Duration,
    /// What typing through the HTTP helper costs before its first character. With
    /// `http_type_per_char` this is how `type_text` decides which route gets a text there
    /// first; a huge value keeps all typable text on the VNC keyboard.
    pub http_type_start: Duration,
    /// What the HTTP helper needs per typed character.
    pub http_type_per_char: Duration,
    /// Dwell after pressing and before releasing in a drag, so the drag source and the drop
    /// target see the pointer rest.
    pub drag_hold: Duration,
    /// Pause between the interpolated moves of a drag.
    pub drag_step: Duration,
    /// Shortest total duration of a drag whose caller asked for "as fast as possible".
    pub drag_min: Duration,
}

impl Default for Pacing {
    fn default() -> Self {
        Self {
            key_burst: 8,
            key_interval: Duration::from_millis(12),
            pointer_burst: 8,
            pointer_interval: Duration::from_millis(2),
            repress_gap: Duration::from_millis(40),
            http_type_start: Duration::from_millis(160),
            http_type_per_char: Duration::from_micros(14_300),
            drag_hold: Duration::from_millis(60),
            drag_step: Duration::from_millis(8),
            drag_min: Duration::from_millis(200),
        }
    }
}

/// A token bucket for one HID device: `capacity` tokens, one more every `interval`.
#[derive(Debug, Default)]
struct Bucket {
    tokens: f64,
    at: Option<Instant>,
}

impl Bucket {
    fn refill(&mut self, capacity: u32, interval: Duration, now: Instant) {
        let capacity = f64::from(capacity.max(1));
        let interval = interval.as_secs_f64();
        self.tokens = match self.at {
            Some(at) if interval > 0.0 => {
                (self.tokens + now.saturating_duration_since(at).as_secs_f64() / interval).min(capacity)
            }
            _ => capacity,
        };
        self.at = Some(self.at.map_or(now, |at| at.max(now)));
    }

    /// Take `cost` tokens. If they are not available, returns how long the caller must sleep
    /// first (the tokens are taken either way, on the assumption that it does).
    fn take(&mut self, capacity: u32, interval: Duration, cost: u32, now: Instant) -> Duration {
        self.refill(capacity, interval, now);
        let cost = f64::from(cost);
        if self.tokens >= cost {
            self.tokens -= cost;
            return Duration::ZERO;
        }
        // Wait for a few tokens at once rather than sleeping before every event.
        let target = (f64::from(capacity.max(1)) / 2.0).clamp(1.0, 4.0).max(cost);
        let wait = Duration::from_secs_f64((target - self.tokens) * interval.as_secs_f64());
        self.tokens = target - cost;
        self.at = Some(now + wait);
        wait
    }

    /// Upper bound on how long the guest still needs to read what has been sent.
    fn backlog(&mut self, capacity: u32, interval: Duration, now: Instant) -> Duration {
        self.refill(capacity, interval, now);
        let pending = self.at.map_or(Duration::ZERO, |at| at.saturating_duration_since(now));
        pending
            + Duration::from_secs_f64(
                (f64::from(capacity.max(1)) - self.tokens).max(0.0) * interval.as_secs_f64(),
            )
    }
}

/// Distance in pixels between the interpolated moves of a drag.
const DRAG_STEP_PIXELS: f64 = 25.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Event {
    Key(u32, bool),
    /// Button mask, x, y.
    Pointer(u8, u16, u16),
    Sleep(Duration),
}

#[derive(Debug, Default)]
struct State {
    x: u16,
    y: u16,
    /// Whether `x`, `y` is where the guest's pointer is (false until the first move and after
    /// anything else may have moved it).
    known: bool,
    mask: u8,
    /// Keysyms this driver has pressed and not released.
    held: Vec<u32>,
    keyboard: Bucket,
    pointer: Bucket,
    /// When each of the three buttons was last released.
    released: [Option<Instant>; 3],
}

/// Synthetic input into the guest through its VNC server.
#[derive(Debug)]
pub struct VncInput {
    vnc: Arc<VncClient>,
    guest: Arc<Guest>,
    fallback: GuestInput,
    fallback_used: AtomicBool,
    pacing: Pacing,
    state: Mutex<State>,
}

fn button_bit(button: MouseButton) -> Result<u8> {
    match button {
        MouseButton::Left => Ok(button::LEFT),
        MouseButton::Middle => Ok(button::MIDDLE),
        MouseButton::Right => Ok(button::RIGHT),
        MouseButton::Other(n) => Err(Error::Unsupported(format!("mouse button {n} on the Linux guest"))),
    }
}

/// The events that type `stroke`, given whether shift is currently held (updated).
fn stroke_events(stroke: Stroke, shift_held: &mut bool, out: &mut Vec<Event>) {
    if stroke.shift != *shift_held {
        out.push(Event::Key(SHIFT_L, stroke.shift));
        *shift_held = stroke.shift;
    }
    out.push(Event::Key(stroke.keysym, true));
    out.push(Event::Key(stroke.keysym, false));
}

/// The key events that type `text`, or `None` if it contains a character the VNC keyboard
/// cannot produce. Shift is held across consecutive shifted characters.
fn text_events(text: &str) -> Option<Vec<Event>> {
    let mut keys = Vec::with_capacity(text.len() * 2 + 2);
    let mut shift = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        stroke_events(char_stroke(c)?, &mut shift, &mut keys);
    }
    if shift {
        keys.push(Event::Key(SHIFT_L, false));
    }
    Some(keys)
}

impl VncInput {
    /// `guest` is the same guest's HTTP control server, used for what VNC cannot do.
    pub fn new(vnc: Arc<VncClient>, guest: Arc<Guest>) -> Self {
        Self {
            vnc,
            fallback: GuestInput::new(guest.clone()),
            guest,
            fallback_used: AtomicBool::new(false),
            pacing: Pacing::default(),
            state: Mutex::new(State::default()),
        }
    }

    /// Replace the default [`Pacing`].
    pub fn with_pacing(mut self, pacing: Pacing) -> Self {
        self.pacing = pacing;
        self
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Framebuffer pixel for a point, clamped onto the screen.
    fn pixel(&self, p: Point) -> (u16, u16) {
        let (w, h) = self.vnc.size().unwrap_or((u32::from(u16::MAX), u32::from(u16::MAX)));
        let clamp = |v: f64, n: u32| v.round().clamp(0.0, f64::from(n.saturating_sub(1))) as u16;
        (clamp(p.x, w), clamp(p.y, h))
    }

    /// Send events, tracking pointer and key state, paced so QEMU's HID queues do not overflow.
    /// Whatever fits the buckets goes out in one write.
    fn play(&self, state: &mut State, events: &[Event]) -> Result<()> {
        // Mark the UI dirty before and after, as the HTTP driver does: an observation cached
        // while the events were in flight must not pass for the state after them.
        self.guest.touch();
        // The VM may just have been restored: give the connection a chance to come back.
        self.vnc.wait_connected(VncClient::RECONNECT_PATIENCE);
        let p = &self.pacing;
        let mut wire = Vec::with_capacity(events.len() * 8);
        let mut result = Ok(());
        for event in events {
            let wait = match *event {
                Event::Key(keysym, _) => {
                    state.keyboard.take(p.key_burst, p.key_interval, scancodes(keysym), Instant::now())
                }
                Event::Pointer(mask, ..) => {
                    let now = Instant::now();
                    let pressed = mask & !state.mask;
                    let debounce = (0..3)
                        .filter(|bit| pressed & (1 << bit) != 0)
                        .filter_map(|bit| state.released[bit])
                        .map(|at| (at + p.repress_gap).saturating_duration_since(now))
                        .max()
                        .unwrap_or_default();
                    state.pointer.take(p.pointer_burst, p.pointer_interval, 1, now).max(debounce)
                }
                Event::Sleep(d) => d,
            };
            if !wait.is_zero() {
                if !wire.is_empty() {
                    result = self.vnc.send(&wire);
                    wire.clear();
                }
                if result.is_err() {
                    break;
                }
                std::thread::sleep(wait);
            }
            match *event {
                Event::Key(keysym, down) => {
                    wire.extend_from_slice(&proto::key_event(keysym, down));
                    state.held.retain(|k| *k != keysym);
                    if down {
                        state.held.push(keysym);
                    }
                }
                Event::Pointer(mask, x, y) => {
                    wire.extend_from_slice(&proto::pointer_event(mask, x, y));
                    let now = Instant::now();
                    for bit in (0..3).filter(|bit| state.mask & !mask & (1 << bit) != 0) {
                        state.released[bit] = Some(now);
                    }
                    (state.x, state.y, state.mask, state.known) = (x, y, mask, true);
                }
                Event::Sleep(_) => {}
            }
        }
        if result.is_ok() && !wire.is_empty() {
            result = self.vnc.send(&wire);
        }
        self.guest.touch();
        result
    }

    fn fall_back<T>(&self, state: &mut State, run: impl FnOnce(&GuestInput) -> Result<T>) -> Result<T> {
        self.fallback_used.store(true, Ordering::Relaxed);
        // pyautogui may move the pointer; ask the guest the next time the position matters.
        state.known = false;
        run(&self.fallback)
    }

    /// [`fall_back`](Self::fall_back) for keyboard input: first let the guest read the keys
    /// already sent over VNC, so the two streams cannot overtake each other. The helper
    /// itself needs over 100 ms before its first key, which covers a short backlog.
    fn keys_over_http<T>(&self, state: &mut State, run: impl FnOnce(&GuestInput) -> Result<T>) -> Result<T> {
        let p = &self.pacing;
        let backlog = state.keyboard.backlog(p.key_burst, p.key_interval, Instant::now());
        std::thread::sleep(backlog.saturating_sub(Duration::from_millis(100)));
        self.fall_back(state, run)
    }

    fn modifiers_down(m: Modifiers, out: &mut Vec<Event>) {
        out.extend(modifier_keysyms(m).map(|k| Event::Key(k, true)));
    }

    fn modifiers_up(m: Modifiers, out: &mut Vec<Event>) {
        let keys: Vec<u32> = modifier_keysyms(m).collect();
        out.extend(keys.into_iter().rev().map(|k| Event::Key(k, false)));
    }

    /// The stroke for `key` under `modifiers`, or `None` if it has to go over HTTP.
    fn chord_stroke(key: Key, modifiers: Modifiers) -> Option<Stroke> {
        if swallowed_by_qemu(key, modifiers) {
            return None;
        }
        key_stroke(key)
    }

    /// Press (or release) `key` with `modifiers`: modifiers go down before the key and come
    /// up after it. A character that needs shift on a US layout gets it.
    fn key_events(stroke: Stroke, modifiers: Modifiers, down: bool, up: bool, out: &mut Vec<Event>) {
        let implied = Modifiers { shift: stroke.shift && !modifiers.shift, ..Modifiers::NONE };
        if down {
            Self::modifiers_down(modifiers, out);
            Self::modifiers_down(implied, out);
            out.push(Event::Key(stroke.keysym, true));
        }
        if up {
            out.push(Event::Key(stroke.keysym, false));
            Self::modifiers_up(implied, out);
            Self::modifiers_up(modifiers, out);
        }
    }

    /// Moves from the current position to `to` in steps a toolkit recognises as a drag.
    fn drag_moves(mask: u8, from: (u16, u16), to: (u16, u16), pause: Duration, out: &mut Vec<Event>) {
        let (dx, dy) = (f64::from(to.0) - f64::from(from.0), f64::from(to.1) - f64::from(from.1));
        let steps = ((dx.abs().max(dy.abs()) / DRAG_STEP_PIXELS) as usize + 1).clamp(2, 40);
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let x = (f64::from(from.0) + dx * t).round() as u16;
            let y = (f64::from(from.1) + dy * t).round() as u16;
            out.push(Event::Pointer(mask, x, y));
            out.push(Event::Sleep(pause));
        }
    }
}

impl InputDriver for VncInput {
    fn cursor_position(&self) -> Result<Point> {
        let mut state = self.state();
        if !state.known {
            let p = self.fallback.cursor_position()?;
            (state.x, state.y) = self.pixel(p);
            state.known = true;
        }
        Ok(Point::new(f64::from(state.x), f64::from(state.y)))
    }

    fn mouse_move(&self, to: Point) -> Result<()> {
        let (x, y) = self.pixel(to);
        let mut state = self.state();
        let mask = state.mask;
        self.play(&mut state, &[Event::Pointer(mask, x, y)])
    }

    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        _click_count: u8,
        modifiers: Modifiers,
    ) -> Result<()> {
        let bit = button_bit(button)?;
        let (x, y) = self.pixel(at);
        let mut state = self.state();
        let mut events = Vec::new();
        Self::modifiers_down(modifiers, &mut events);
        events.push(Event::Pointer(state.mask, x, y));
        events.push(Event::Pointer(state.mask | bit, x, y));
        self.play(&mut state, &events)
    }

    fn mouse_up(&self, at: Point, button: MouseButton, _click_count: u8, modifiers: Modifiers) -> Result<()> {
        let bit = button_bit(button)?;
        let (x, y) = self.pixel(at);
        let mut state = self.state();
        let mut events = vec![Event::Pointer(state.mask & !bit, x, y)];
        Self::modifiers_up(modifiers, &mut events);
        self.play(&mut state, &events)
    }

    fn mouse_drag_to(&self, to: Point, _button: MouseButton) -> Result<()> {
        let to = self.pixel(to);
        let mut state = self.state();
        let from = if state.known { (state.x, state.y) } else { to };
        let mut events = Vec::new();
        Self::drag_moves(state.mask, from, to, self.pacing.drag_step, &mut events);
        self.play(&mut state, &events)
    }

    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        let mut state = self.state();
        let vertical = notches(dy);
        if vertical != 0 || at.is_some() {
            let (x, y) = match at {
                Some(p) => self.pixel(p),
                None if state.known => (state.x, state.y),
                None => {
                    let p = self.fallback.cursor_position()?;
                    self.pixel(p)
                }
            };
            let mask = state.mask;
            let bit = if vertical > 0 { button::WHEEL_DOWN } else { button::WHEEL_UP };
            let mut events = vec![Event::Pointer(mask, x, y)];
            for _ in 0..vertical.unsigned_abs() {
                events.push(Event::Pointer(mask | bit, x, y));
                events.push(Event::Pointer(mask, x, y));
            }
            self.play(&mut state, &events)?;
        }
        if notches(dx) != 0 {
            // QEMU's VNC server has no horizontal wheel; the pointer is already in place.
            self.fall_back(&mut state, |http| http.scroll(None, dx, 0.0))?;
        }
        Ok(())
    }

    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        let mut state = self.state();
        match Self::chord_stroke(key, modifiers) {
            Some(stroke) => {
                let mut events = Vec::new();
                Self::key_events(stroke, modifiers, true, false, &mut events);
                self.play(&mut state, &events)
            }
            None => self.keys_over_http(&mut state, |http| http.key_down(key, modifiers)),
        }
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        let mut state = self.state();
        match Self::chord_stroke(key, modifiers) {
            Some(stroke) => {
                let mut events = Vec::new();
                Self::key_events(stroke, modifiers, false, true, &mut events);
                self.play(&mut state, &events)
            }
            None => self.keys_over_http(&mut state, |http| http.key_up(key, modifiers)),
        }
    }

    fn type_text(&self, text: &str) -> Result<()> {
        let mut state = self.state();
        let p = &self.pacing;
        // The guest reads one scancode per keyboard poll, so text over VNC arrives at about
        // 45 characters a second however fast it is sent. The HTTP helper types faster once
        // it runs; use whichever gets the last character there first.
        let http = p.http_type_start + p.http_type_per_char * text.chars().count() as u32;
        if let Some(events) = text_events(text) {
            let scancodes: u32 =
                events.iter().map(|e| if let Event::Key(k, _) = e { scancodes(*k) } else { 0 }).sum();
            if p.key_interval * scancodes <= http {
                return self.play(&mut state, &events);
            }
        }
        self.keys_over_http(&mut state, |http| http.type_text(text))
    }

    fn release_all(&self) -> Result<()> {
        let mut state = self.state();
        let mut events = vec![];
        if state.known {
            events.push(Event::Pointer(0, state.x, state.y));
        }
        let mut keys = std::mem::take(&mut state.held);
        for modifier in
            modifier_keysyms(Modifiers { cmd: true, shift: true, alt: true, ctrl: true, function: false })
        {
            if !keys.contains(&modifier) {
                keys.push(modifier);
            }
        }
        events.extend(keys.into_iter().rev().map(|k| Event::Key(k, false)));
        state.mask = 0;
        let sent = self.play(&mut state, &events);
        if self.fallback_used.load(Ordering::Relaxed) {
            self.fallback.release_all()?;
        }
        sent
    }

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        let bit = button_bit(button)?;
        let (x, y) = self.pixel(at);
        let mut state = self.state();
        let mask = state.mask;
        let mut events = Vec::new();
        Self::modifiers_down(modifiers, &mut events);
        events.push(Event::Pointer(mask, x, y));
        for _ in 0..count.max(1) {
            events.push(Event::Pointer(mask | bit, x, y));
            events.push(Event::Pointer(mask, x, y));
        }
        Self::modifiers_up(modifiers, &mut events);
        self.play(&mut state, &events)
    }

    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        let mut state = self.state();
        match Self::chord_stroke(chord.key, chord.modifiers) {
            Some(stroke) => {
                let mut events = Vec::new();
                Self::key_events(stroke, chord.modifiers, true, true, &mut events);
                self.play(&mut state, &events)
            }
            None => self.keys_over_http(&mut state, |http| http.key_chord(chord)),
        }
    }

    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        let (first, rest) =
            path.split_first().ok_or_else(|| Error::InvalidArgument("drag path is empty".into()))?;
        let bit = button_bit(button)?;
        let mut state = self.state();
        let start = self.pixel(*first);
        let mask = state.mask;
        let mut events = vec![
            Event::Pointer(mask, start.0, start.1),
            Event::Pointer(mask | bit, start.0, start.1),
            Event::Sleep(self.pacing.drag_hold),
        ];
        let total = duration.max(self.pacing.drag_min).saturating_sub(self.pacing.drag_hold * 2);
        let per_leg = total / rest.len().max(1) as u32;
        let mut from = start;
        for p in rest {
            let to = self.pixel(*p);
            let (dx, dy) = (f64::from(to.0) - f64::from(from.0), f64::from(to.1) - f64::from(from.1));
            let steps = ((dx.abs().max(dy.abs()) / DRAG_STEP_PIXELS) as u32 + 1).clamp(2, 40);
            Self::drag_moves(mask | bit, from, to, (per_leg / steps).max(self.pacing.drag_step), &mut events);
            from = to;
        }
        events.push(Event::Sleep(self.pacing.drag_hold));
        events.push(Event::Pointer(mask, from.0, from.1));
        self.play(&mut state, &events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_allows_a_burst_then_the_refill_rate() {
        let ms = Duration::from_millis;
        let mut bucket = Bucket::default();
        let start = Instant::now();
        // A full bucket: eight events at once.
        assert!((0..8).all(|_| bucket.take(8, ms(1), 1, start).is_zero()));
        assert_eq!(bucket.backlog(8, ms(1), start), ms(8));
        // Empty: wait for four tokens, three of which the next events use without waiting.
        assert_eq!(bucket.take(8, ms(1), 1, start), ms(4));
        let later = start + ms(4);
        assert!((0..3).all(|_| bucket.take(8, ms(1), 1, later).is_zero()));
        assert!(!bucket.take(8, ms(1), 1, later).is_zero());
        // 600 events take about 600 intervals, whatever the chunking.
        let mut bucket = Bucket::default();
        let mut now = start;
        for _ in 0..600 {
            now += bucket.take(8, ms(1), 1, now);
        }
        let total = now - start;
        assert!(total >= ms(588) && total <= ms(600), "{total:?}");
        // After a pause the bucket is full again, never more than full.
        let rested = now + Duration::from_secs(5);
        assert_eq!(bucket.backlog(8, ms(1), rested), Duration::ZERO);
        assert!((0..8).all(|_| bucket.take(8, ms(1), 1, rested).is_zero()));
        assert!(!bucket.take(8, ms(1), 1, rested).is_zero());
        // A two-scancode key costs two tokens.
        let mut bucket = Bucket::default();
        assert!((0..4).all(|_| bucket.take(8, ms(10), 2, start).is_zero()));
        assert_eq!(bucket.take(8, ms(10), 2, start), ms(40));
        // No interval: no pacing.
        let mut bucket = Bucket::default();
        assert!((0..1000).all(|_| bucket.take(8, Duration::ZERO, 1, start).is_zero()));
    }

    fn key(c: char, down: bool) -> Event {
        Event::Key(c as u32, down)
    }

    #[test]
    fn text_holds_shift_across_a_run_and_releases_it() {
        let expected = vec![
            key('a', true),
            key('a', false),
            Event::Key(SHIFT_L, true),
            key('B', true),
            key('B', false),
            key('C', true),
            key('C', false),
            Event::Key(SHIFT_L, false),
            key(' ', true),
            key(' ', false),
            key('d', true),
            key('d', false),
            Event::Key(SHIFT_L, true),
            key('!', true),
            key('!', false),
            Event::Key(SHIFT_L, false),
        ];
        assert_eq!(text_events("aBC d!"), Some(expected));
        // CR LF is one Return.
        assert_eq!(
            text_events("x\r\n"),
            Some(vec![key('x', true), key('x', false), Event::Key(0xff0d, true), Event::Key(0xff0d, false)])
        );
        assert_eq!(text_events(""), Some(vec![]));
    }

    #[test]
    fn text_the_keyboard_cannot_type_is_not_split() {
        assert_eq!(text_events("Zé€x"), None);
        assert_eq!(text_events("日本"), None);
    }

    #[test]
    fn chords_wrap_the_key_in_modifiers() {
        let chord: KeyChord = "ctrl+shift+T".parse().unwrap();
        let stroke = VncInput::chord_stroke(chord.key, chord.modifiers).unwrap();
        let mut events = Vec::new();
        VncInput::key_events(stroke, chord.modifiers, true, true, &mut events);
        assert_eq!(
            events,
            vec![
                Event::Key(0xffe3, true),
                Event::Key(SHIFT_L, true),
                key('T', true),
                key('T', false),
                Event::Key(SHIFT_L, false),
                Event::Key(0xffe3, false),
            ]
        );
        // A shifted character brings its own shift.
        let chord: KeyChord = "ctrl+plus".parse().unwrap();
        let stroke = VncInput::chord_stroke(chord.key, chord.modifiers).unwrap();
        let mut events = Vec::new();
        VncInput::key_events(stroke, chord.modifiers, true, true, &mut events);
        assert_eq!(events[1], Event::Key(SHIFT_L, true));
        assert_eq!(events.len(), 6);
        // Not expressible on QEMU's keyboard: HTTP.
        assert!(VncInput::chord_stroke(Key::VolumeUp, Modifiers::NONE).is_none());
        assert!(VncInput::chord_stroke(Key::Char('2'), Modifiers::CTRL.union(Modifiers::ALT)).is_none());
        assert!(VncInput::chord_stroke(Key::Char('é'), Modifiers::NONE).is_none());
    }
}
