//! [`InputDriver`] over RFB PointerEvent / KeyEvent.
//!
//! Events are written to the VNC socket and reach the guest through QEMU's emulated USB
//! tablet and keyboard: no HTTP round trip, no process started in the guest. What QEMU's
//! keyboard cannot express (see [`keysym`](super::keysym)) and horizontal scrolling (QEMU
//! maps only the vertical wheel buttons) fall back to the HTTP driver, [`GuestInput`].
//!
//! # Pacing
//!
//! QEMU queues input for its USB HID devices in rings of 16 events (1024 for the keyboard)
//! and the guest drains them one report per interrupt transfer. The numbers in [`Pacing`]
//! are what a live Ubuntu 22.04 guest needed; see `docs/vnc.md` for the measurements.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cu_core::{Error, InputDriver, Key, KeyChord, Modifiers, MouseButton, Point, Result};

use super::client::VncClient;
use super::keysym::{char_stroke, key_stroke, modifier_keysyms, swallowed_by_qemu, Stroke, SHIFT_L};
use super::proto::{self, button};
use crate::guest::Guest;
use crate::input::{notches, GuestInput};

/// How fast events may be sent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pacing {
    /// After this many events without a pause, wait `gap`.
    pub burst: usize,
    /// The pause that lets the guest drain QEMU's HID queue.
    pub gap: Duration,
    /// Pause between the clicks of a double or triple click.
    pub multi_click_gap: Duration,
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
            burst: 8,
            gap: Duration::from_millis(4),
            multi_click_gap: Duration::from_millis(0),
            drag_hold: Duration::from_millis(60),
            drag_step: Duration::from_millis(8),
            drag_min: Duration::from_millis(200),
        }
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

/// Text split into runs the VNC keyboard can type (as events) and runs it cannot (as text).
#[derive(Debug, PartialEq)]
enum TextRun {
    Keys(Vec<Event>),
    Other(String),
}

fn text_runs(text: &str) -> Vec<TextRun> {
    let mut runs = Vec::new();
    let mut keys = Vec::new();
    let mut other = String::new();
    let mut shift = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' && chars.peek() == Some(&'\n') {
            continue;
        }
        match char_stroke(c) {
            Some(stroke) => {
                if !other.is_empty() {
                    runs.push(TextRun::Other(std::mem::take(&mut other)));
                }
                stroke_events(stroke, &mut shift, &mut keys);
            }
            None => {
                if !keys.is_empty() {
                    if shift {
                        keys.push(Event::Key(SHIFT_L, false));
                        shift = false;
                    }
                    runs.push(TextRun::Keys(std::mem::take(&mut keys)));
                }
                other.push(c);
            }
        }
    }
    if shift {
        keys.push(Event::Key(SHIFT_L, false));
    }
    if !keys.is_empty() {
        runs.push(TextRun::Keys(keys));
    }
    if !other.is_empty() {
        runs.push(TextRun::Other(other));
    }
    runs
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
    fn play(&self, state: &mut State, events: &[Event]) -> Result<()> {
        // Mark the UI dirty before and after, as the HTTP driver does: an observation cached
        // while the events were in flight must not pass for the state after them.
        self.guest.touch();
        let mut wire = Vec::with_capacity(events.len() * 8);
        let mut in_burst = 0usize;
        let mut result = Ok(());
        for event in events {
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
                    (state.x, state.y, state.mask, state.known) = (x, y, mask, true);
                }
                Event::Sleep(d) => {
                    result = self.vnc.send(&wire);
                    wire.clear();
                    in_burst = 0;
                    std::thread::sleep(d);
                    if result.is_err() {
                        break;
                    }
                    continue;
                }
            }
            in_burst += 1;
            if in_burst >= self.pacing.burst.max(1) {
                result = self.vnc.send(&wire);
                wire.clear();
                in_burst = 0;
                if result.is_err() {
                    break;
                }
                std::thread::sleep(self.pacing.gap);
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
            None => self.fall_back(&mut state, |http| http.key_down(key, modifiers)),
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
            None => self.fall_back(&mut state, |http| http.key_up(key, modifiers)),
        }
    }

    fn type_text(&self, text: &str) -> Result<()> {
        let mut state = self.state();
        for run in text_runs(text) {
            match run {
                TextRun::Keys(events) => self.play(&mut state, &events)?,
                // The helper needs well over 100 ms to start, far longer than the guest takes
                // to drain the keys sent before it, so the order of the text is kept.
                TextRun::Other(text) => self.fall_back(&mut state, |http| http.type_text(&text))?,
            }
        }
        Ok(())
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
        for n in 0..count.max(1) {
            if n > 0 && !self.pacing.multi_click_gap.is_zero() {
                events.push(Event::Sleep(self.pacing.multi_click_gap));
            }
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
            None => self.fall_back(&mut state, |http| http.key_chord(chord)),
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

    fn key(c: char, down: bool) -> Event {
        Event::Key(c as u32, down)
    }

    #[test]
    fn text_holds_shift_across_a_run_and_releases_it() {
        let runs = text_runs("aBC d!");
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
        assert_eq!(runs, vec![TextRun::Keys(expected)]);
    }

    #[test]
    fn text_the_keyboard_cannot_type_is_split_out_in_order() {
        let runs = text_runs("Zé€x\r\n");
        assert_eq!(runs.len(), 3);
        assert_eq!(
            runs[0],
            TextRun::Keys(vec![
                Event::Key(SHIFT_L, true),
                key('Z', true),
                key('Z', false),
                Event::Key(SHIFT_L, false)
            ])
        );
        assert_eq!(runs[1], TextRun::Other("é€".into()));
        assert_eq!(
            runs[2],
            TextRun::Keys(vec![
                key('x', true),
                key('x', false),
                Event::Key(0xff0d, true),
                Event::Key(0xff0d, false)
            ])
        );
        assert!(text_runs("").is_empty());
        assert_eq!(text_runs("日本"), vec![TextRun::Other("日本".into())]);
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
