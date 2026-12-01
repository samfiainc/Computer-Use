//! [`Driver`]: plans `cu_core::InputDriver` requests as Quartz events and hands them to an
//! [`EventSink`], tracking every held button and key so nothing is ever left stuck.

use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;

use cu_core::{Error, InputDriver, Interrupt, Key, KeyChord, Modifiers, MouseButton, Point, Result};

use crate::config::{InputConfig, KeyRepeat, PasteOptions, PasteRestore, TextOptions, TextStrategy};
use crate::event::{
    EventType, Flags, KeyEvent, MediaEvent, MouseEvent, ScrollEvent, SynthEvent, UnicodeChunk,
};
use crate::keycode::{implicit_flags, key_target, kvk, KeyTarget, ModMask, Modifier, UNICODE_KEYCODE};
use crate::motion::{eased_path, resample, Motion};
use crate::pasteboard::Pasteboard;
use crate::quirks::AppQuirks;
use crate::scroll::{self, ScrollAccumulator};
use crate::sink::EventSink;
use crate::text::{TextChunker, TextItem};

/// Event rate for timed drags when no eased motion rate is configured.
const DRAG_RATE_HZ: f64 = 120.0;

/// Highest CG mouse button number (`kCGMouseButton` values are 0..=31).
const MAX_BUTTON: u8 = 31;

/// Synthetic input driver, generic over where events go.
///
/// * All methods are callable from any thread; operations are serialized internally so two
///   threads can never interleave half a click with half a chord.
/// * Every multi-event operation is a transaction: if any event fails, everything it pressed is
///   released before the error is returned.
/// * Held buttons and keys are tracked; see [`Driver::held`] and [`Driver::release_all`].
///   Dropping the driver releases anything still held.
/// * A panic inside a sink mid-sequence rolls the operation back exactly like an error before
///   the panic resumes (with `panic = "abort"` there is nothing left to release).
/// * [`Driver::release_all`] (also reachable as [`InputDriver::release_all`]) interrupts an
///   operation running on another thread: that operation stops before its next press, move or
///   text event, rolls back with [`Error::Cancelled`], and then everything is released.
/// * So does tripping a [`cu_core::Interrupt`] the operation runs inside
///   ([`Interrupt::run`]), except that only what *that* operation pressed is released: a timed
///   drag stops within [`Interrupt::SLICE`] with its button let go where the pointer is.
pub struct Driver<S: EventSink> {
    sink: S,
    state: Mutex<State>,
    /// Bumped by `release_all`; an operation that started under an older value is cancelled.
    cancel_gen: AtomicU64,
    /// Used by [`TextStrategy::Paste`].
    pasteboard: RwLock<Option<Arc<dyn Pasteboard>>>,
}

/// What is currently held down through this driver.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeldInputs {
    pub buttons: Vec<MouseButton>,
    /// Virtual keycodes of held keyboard keys, modifier keys included, in press order. Keys
    /// typed through a Unicode payload report [`UNICODE_KEYCODE`].
    pub keys: Vec<u16>,
    /// `NX_KEYTYPE_*` codes of held media keys.
    pub media: Vec<u8>,
    /// Modifiers currently held.
    pub modifiers: Modifiers,
}

impl HeldInputs {
    pub fn is_empty(&self) -> bool {
        self.buttons.is_empty() && self.keys.is_empty() && self.media.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum HeldKind {
    Key {
        unicode: Option<UnicodeChunk>,
    },
    /// A modifier key, tracked as part of the modifier state.
    Modifier,
    /// A key that toggles state via `FlagsChanged` (Caps Lock).
    Toggle,
    Media(u8),
}

#[derive(Debug, Clone, Copy)]
struct HeldKey {
    id: u32,
    /// The requested key, or `None` for a modifier pressed implicitly for another input.
    key: Option<Key>,
    code: u16,
    kind: HeldKind,
    /// The held entry this was pressed on behalf of; released together with it.
    owner: Option<u32>,
}

#[derive(Debug, Default)]
struct State {
    cfg: InputConfig,
    /// Bit `n` set = CG button `n` held.
    buttons: u32,
    keys: Vec<HeldKey>,
    next_id: u32,
    scroll: ScrollAccumulator,
    /// Where the last mouse event went. Button releases go here (rather than to the live
    /// cursor) so a release lands where its press did — also for background targets, whose
    /// events never move the real cursor.
    last_mouse: Option<Point>,
}

impl State {
    fn modifier_flags(&self) -> Flags {
        self.keys
            .iter()
            .filter(|k| k.kind == HeldKind::Modifier)
            .fold(Flags::NONE, |f, k| f | Modifier::flags_for_keycode(k.code))
    }

    fn modifier_flags_without(&self, idx: usize) -> Flags {
        self.keys
            .iter()
            .enumerate()
            .filter(|(i, k)| *i != idx && k.kind == HeldKind::Modifier)
            .fold(Flags::NONE, |f, (_, k)| f | Modifier::flags_for_keycode(k.code))
    }

    fn mods(&self) -> ModMask {
        self.keys
            .iter()
            .filter(|k| k.kind == HeldKind::Modifier)
            .filter_map(|k| Modifier::from_keycode(k.code))
            .fold(ModMask::NONE, ModMask::with)
    }

    fn lowest_button(&self) -> Option<u32> {
        (self.buttons != 0).then(|| self.buttons.trailing_zeros())
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        id
    }
}

/// How a key resolves on the current layout.
#[derive(Debug, Clone, Copy)]
enum Resolved {
    Code { code: u16, needs: ModMask },
    Unicode(UnicodeChunk),
    Media(u8),
}

fn cg_button(button: MouseButton) -> Result<u32> {
    Ok(match button {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
        MouseButton::Other(n) if n <= MAX_BUTTON => u32::from(n),
        MouseButton::Other(n) => {
            return Err(Error::InvalidArgument(format!("mouse button {n} out of range 0..=31")))
        }
    })
}

fn mouse_button(n: u32) -> MouseButton {
    match n {
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        n => MouseButton::Other(n as u8),
    }
}

fn check_point(p: Point) -> Result<()> {
    if p.x.is_finite() && p.y.is_finite() {
        Ok(())
    } else {
        Err(Error::InvalidArgument(format!("non-finite point ({}, {})", p.x, p.y)))
    }
}

/// Planning context for one operation: the sink plus exclusive access to the state.
struct Ctx<'a, S: EventSink> {
    sink: &'a S,
    st: &'a mut State,
    cancel: &'a AtomicU64,
    /// The cancel generation this operation started under.
    generation: u64,
}

impl<S: EventSink> Ctx<'_, S> {
    /// Whether this operation should stop: `release_all` ran since it started, or an
    /// [`Interrupt`] installed around it on this thread tripped.
    #[inline]
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) != self.generation || Interrupt::interrupted()
    }

    #[inline]
    fn post(&mut self, event: SynthEvent) -> Result<()> {
        if !event.is_release() && self.cancelled() {
            if self.cancel.load(Ordering::Relaxed) != self.generation {
                return Err(Error::Cancelled("input released by release_all".into()));
            }
            return Err(Interrupt::error());
        }
        self.sink.post(&event)?;
        if let Some(p) = event.location() {
            self.st.last_mouse = Some(p);
        }
        if let SynthEvent::Mouse(m) = event {
            match m.kind {
                EventType::LeftMouseDown | EventType::RightMouseDown | EventType::OtherMouseDown => {
                    self.st.buttons |= 1 << m.button
                }
                EventType::LeftMouseUp | EventType::RightMouseUp | EventType::OtherMouseUp => {
                    self.st.buttons &= !(1 << m.button)
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Pause through the sink. Skipped once cancelled; inside [`Interrupt::run`] it is taken in
    /// slices of at most [`Interrupt::SLICE`] so a trip is noticed part way through.
    #[inline]
    fn sleep(&self, d: Duration) {
        if d.is_zero() || self.cancelled() {
            return;
        }
        if !Interrupt::active() {
            self.sink.sleep(d);
            return;
        }
        let mut left = d;
        while !left.is_zero() && !self.cancelled() {
            let slice = left.min(Interrupt::SLICE);
            self.sink.sleep(slice);
            left -= slice;
        }
    }

    /// Run `f`; if it fails or panics, release everything it pressed (keys and buttons) before
    /// returning the error or resuming the panic.
    fn transaction<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        let mark = self.st.next_id;
        let buttons_before = self.st.buttons;
        match panic::catch_unwind(AssertUnwindSafe(|| f(self))) {
            Ok(Ok(r)) => Ok(r),
            Ok(Err(e)) => {
                self.rollback(mark, buttons_before);
                Err(e)
            }
            Err(payload) => {
                self.rollback(mark, buttons_before);
                panic::resume_unwind(payload)
            }
        }
    }

    /// Release every key pressed since id `mark` and every button not held at `buttons_before`.
    fn rollback(&mut self, mark: u32, buttons_before: u32) {
        let ids: Vec<u32> = self
            .st
            .keys
            .iter()
            .rev()
            .filter(|k| k.id.wrapping_sub(mark) < u32::MAX / 2)
            .map(|k| k.id)
            .collect();
        self.release_ids(&ids);
        self.release_buttons(self.st.buttons & !buttons_before);
    }

    /// Best-effort release of the given held entries, each attempted once.
    fn release_ids(&mut self, ids: &[u32]) -> Option<Error> {
        let mut first_err = None;
        for &id in ids {
            if let Some(idx) = self.st.keys.iter().position(|k| k.id == id) {
                if let Err(e) = self.release_entry(idx) {
                    first_err.get_or_insert(e);
                }
            }
        }
        first_err
    }

    /// Best-effort release of every button in `mask`, where the last mouse event went (else
    /// at the cursor).
    fn release_buttons(&mut self, mask: u32) -> Option<Error> {
        if mask == 0 {
            return None;
        }
        let mut first_err = None;
        let at = match self.st.last_mouse {
            Some(p) => p,
            None => self.sink.cursor_position().unwrap_or(Point::ZERO),
        };
        let flags = self.st.modifier_flags();
        for b in 0..=u32::from(MAX_BUTTON) {
            if mask & (1 << b) != 0 {
                let ev = MouseEvent {
                    kind: EventType::mouse_up(b),
                    at,
                    button: b,
                    click_state: 1,
                    flags,
                    delta: (0.0, 0.0),
                };
                if let Err(e) = self.post(SynthEvent::Mouse(ev)) {
                    first_err.get_or_insert(e);
                }
            }
        }
        first_err
    }

    // ---- mouse -------------------------------------------------------------------------------

    fn post_mouse(
        &mut self,
        kind: EventType,
        at: Point,
        button: u32,
        click_state: i64,
        flags: Flags,
    ) -> Result<()> {
        self.post(SynthEvent::Mouse(MouseEvent { kind, at, button, click_state, flags, delta: (0.0, 0.0) }))
    }

    /// A move or drag from `from` to `to`, carrying the relative motion.
    fn post_motion(
        &mut self,
        kind: EventType,
        from: Point,
        to: Point,
        button: u32,
        click_state: i64,
        flags: Flags,
    ) -> Result<()> {
        let delta = (to.x - from.x, to.y - from.y);
        self.post(SynthEvent::Mouse(MouseEvent { kind, at: to, button, click_state, flags, delta }))
    }

    /// Move the pointer, as drag events for `button` if given, honouring the motion config.
    fn travel(&mut self, to: Point, kind: EventType, button: u32, click_state: i64) -> Result<()> {
        let flags = self.st.modifier_flags();
        let from = self.sink.cursor_position()?;
        match self.st.cfg.motion {
            Motion::Instant => self.post_motion(kind, from, to, button, click_state, flags),
            Motion::Eased(m) => {
                let (duration, steps) = m.plan(from.distance(to));
                let pause = duration / steps as u32;
                let mut prev = from;
                for (i, p) in eased_path(from, to, steps, m.curvature).enumerate() {
                    if i > 0 {
                        self.sleep(pause);
                    }
                    self.post_motion(kind, prev, p, button, click_state, flags)?;
                    prev = p;
                }
                Ok(())
            }
        }
    }

    /// A plain move — or, while a button is held, a drag of the lowest held button, exactly as
    /// the hardware reports it.
    fn move_pointer(&mut self, to: Point) -> Result<()> {
        match self.st.lowest_button() {
            Some(b) => self.travel(to, EventType::mouse_dragged(b), b, 1),
            None => self.travel(to, EventType::MouseMoved, 0, 0),
        }
    }

    fn button(&mut self, down: bool, at: Point, button: u32, click_state: u8, mods: ModMask) -> Result<()> {
        let kind = if down { EventType::mouse_down(button) } else { EventType::mouse_up(button) };
        let flags = self.st.modifier_flags() | mods.minus(self.st.mods()).flags();
        self.post_mouse(kind, at, button, i64::from(click_state.max(1)), flags)
    }

    fn click(&mut self, at: Point, button: u32, count: u8, mods: ModMask) -> Result<()> {
        let t = self.st.cfg.timing;
        self.move_pointer(at)?;
        self.sleep(t.settle);
        let owner = if self.st.cfg.click_modifier_keys && !mods.is_empty() {
            let id = self.st.alloc_id();
            self.press_modifiers(mods, id)?;
            Some(id)
        } else {
            None
        };
        for n in 1..=count.max(1) {
            if n > 1 {
                self.sleep(t.inter_click);
            }
            self.button(true, at, button, n, mods)?;
            self.sleep(t.click_hold);
            self.button(false, at, button, n, mods)?;
        }
        if let Some(id) = owner {
            self.release_owned(id)?;
        }
        Ok(())
    }

    fn drag(&mut self, path: &[Point], button: u32, duration: Duration) -> Result<()> {
        let (&first, rest) =
            path.split_first().ok_or_else(|| Error::InvalidArgument("drag path is empty".into()))?;
        let last = *path.last().unwrap_or(&first);
        let t = self.st.cfg.timing;
        self.move_pointer(first)?;
        self.sleep(t.settle);
        self.button(true, first, button, 1, ModMask::NONE)?;
        let kind = EventType::mouse_dragged(button);
        let flags = self.st.modifier_flags();
        let mut prev = first;
        if duration.is_zero() || rest.is_empty() {
            for &p in rest {
                self.post_motion(kind, prev, p, button, 1, flags)?;
                prev = p;
            }
        } else {
            let rate = match self.st.cfg.motion {
                Motion::Eased(m) if m.rate_hz > 0.0 => m.rate_hz,
                _ => DRAG_RATE_HZ,
            };
            let steps = ((duration.as_secs_f64() * rate).ceil() as usize).max(rest.len()).max(1);
            let points = resample(path, steps);
            let pause = duration / points.len() as u32;
            for p in points {
                self.sleep(pause);
                self.post_motion(kind, prev, p, button, 1, flags)?;
                prev = p;
            }
        }
        self.button(false, last, button, 1, ModMask::NONE)
    }

    fn scroll(&mut self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        if let Some(p) = at {
            self.move_pointer(p)?;
        }
        let (wy, wx) = scroll::to_wheel(dx, dy);
        let (iy, ix) = self.st.scroll.take(wy, wx);
        let flags = self.st.modifier_flags();
        let delay = self.st.cfg.timing.scroll_delay;
        for (i, (wheel_y, wheel_x)) in scroll::chunks(iy, ix, self.st.cfg.scroll_chunk_px).enumerate() {
            if i > 0 {
                self.sleep(delay);
            }
            self.post(SynthEvent::Scroll(ScrollEvent { at, wheel_y, wheel_x, flags }))?;
        }
        Ok(())
    }

    // ---- keyboard ----------------------------------------------------------------------------

    fn resolve(&self, key: Key) -> Result<Resolved> {
        Ok(match key_target(key)? {
            KeyTarget::Code(code) => Resolved::Code { code, needs: ModMask::NONE },
            KeyTarget::Media(nx) => Resolved::Media(nx),
            KeyTarget::Char(c) => match self.sink.layout_lookup(c) {
                Some(ks) => Resolved::Code { code: ks.code, needs: ks.mods },
                None => Resolved::Unicode(UnicodeChunk::from_char(c)),
            },
        })
    }

    fn push(&mut self, id: u32, key: Option<Key>, code: u16, kind: HeldKind, owner: Option<u32>) {
        self.st.keys.push(HeldKey { id, key, code, kind, owner });
    }

    /// Press a modifier key (left-hand variant) on behalf of `owner`.
    fn press_modifier(&mut self, m: Modifier, owner: u32) -> Result<()> {
        let code = m.keycode();
        let flags = self.st.modifier_flags() | Modifier::flags_for_keycode(code);
        self.post(SynthEvent::Key(KeyEvent {
            kind: EventType::FlagsChanged,
            keycode: code,
            down: true,
            flags,
            unicode: None,
        }))?;
        let id = self.st.alloc_id();
        self.push(id, None, code, HeldKind::Modifier, Some(owner));
        self.sleep(self.st.cfg.timing.modifier_delay);
        Ok(())
    }

    /// Press every modifier in `want` that is not already held, in chord order.
    fn press_modifiers(&mut self, want: ModMask, owner: u32) -> Result<()> {
        for m in want.minus(self.st.mods()).iter() {
            self.press_modifier(m, owner)?;
        }
        Ok(())
    }

    /// Post the release for held entry `idx`, drop it, then release what it owns.
    fn release_entry(&mut self, idx: usize) -> Result<()> {
        let h = self.st.keys[idx];
        let event = match h.kind {
            HeldKind::Modifier => SynthEvent::Key(KeyEvent {
                kind: EventType::FlagsChanged,
                keycode: h.code,
                down: false,
                flags: self.st.modifier_flags_without(idx),
                unicode: None,
            }),
            HeldKind::Toggle => SynthEvent::Key(KeyEvent {
                kind: EventType::FlagsChanged,
                keycode: h.code,
                down: false,
                flags: self.st.modifier_flags(),
                unicode: None,
            }),
            HeldKind::Key { unicode } => SynthEvent::Key(KeyEvent {
                kind: EventType::KeyUp,
                keycode: h.code,
                down: false,
                flags: self.st.modifier_flags() | implicit_flags(h.code),
                unicode,
            }),
            HeldKind::Media(nx) => SynthEvent::Media(MediaEvent { key: nx, down: false }),
        };
        self.post(event)?;
        self.st.keys.remove(idx);
        if h.kind == HeldKind::Modifier {
            self.sleep(self.st.cfg.timing.modifier_delay);
        }
        self.release_owned(h.id)
    }

    /// Release everything pressed on behalf of `owner`, most recent first.
    fn release_owned(&mut self, owner: u32) -> Result<()> {
        while let Some(idx) = self.st.keys.iter().rposition(|k| k.owner == Some(owner)) {
            self.release_entry(idx)?;
        }
        Ok(())
    }

    fn key_down(&mut self, key: Key, mods: ModMask) -> Result<()> {
        let resolved = self.resolve(key)?;
        let id = self.st.alloc_id();
        match resolved {
            Resolved::Code { code, needs } => {
                if let Some(m) = Modifier::from_keycode(code) {
                    self.press_modifiers(mods.union(needs).without(m), id)?;
                    let flags = self.st.modifier_flags() | Modifier::flags_for_keycode(code);
                    self.post(SynthEvent::Key(KeyEvent {
                        kind: EventType::FlagsChanged,
                        keycode: code,
                        down: true,
                        flags,
                        unicode: None,
                    }))?;
                    self.push(id, Some(key), code, HeldKind::Modifier, None);
                } else if code == kvk::CAPS_LOCK {
                    self.press_modifiers(mods.union(needs), id)?;
                    let flags = self.st.modifier_flags();
                    self.post(SynthEvent::Key(KeyEvent {
                        kind: EventType::FlagsChanged,
                        keycode: code,
                        down: true,
                        flags,
                        unicode: None,
                    }))?;
                    self.push(id, Some(key), code, HeldKind::Toggle, None);
                } else {
                    self.press_modifiers(mods.union(needs), id)?;
                    self.key_event(true, code, None)?;
                    self.push(id, Some(key), code, HeldKind::Key { unicode: None }, None);
                }
            }
            Resolved::Unicode(chunk) => {
                self.press_modifiers(mods, id)?;
                self.key_event(true, UNICODE_KEYCODE, Some(chunk))?;
                self.push(id, Some(key), UNICODE_KEYCODE, HeldKind::Key { unicode: Some(chunk) }, None);
            }
            Resolved::Media(nx) => {
                self.press_modifiers(mods, id)?;
                self.post(SynthEvent::Media(MediaEvent { key: nx, down: true }))?;
                self.push(id, Some(key), 0, HeldKind::Media(nx), None);
            }
        }
        Ok(())
    }

    fn key_event(&mut self, down: bool, code: u16, unicode: Option<UnicodeChunk>) -> Result<()> {
        let flags = self.st.modifier_flags() | implicit_flags(code);
        let kind = if down { EventType::KeyDown } else { EventType::KeyUp };
        self.post(SynthEvent::Key(KeyEvent { kind, keycode: code, down, flags, unicode }))
    }

    fn key_up(&mut self, key: Key, mods: ModMask) -> Result<()> {
        // Prefer the entry this key pressed, so the release matches the press even if the
        // layout changed in between; for modifier keys, accept an implicitly held one too.
        let idx = self.st.keys.iter().rposition(|k| k.key == Some(key)).or_else(|| match key_target(key) {
            Ok(KeyTarget::Code(code)) if Modifier::from_keycode(code).is_some() => {
                self.st.keys.iter().rposition(|k| {
                    k.kind == HeldKind::Modifier
                        && Modifier::from_keycode(k.code) == Modifier::from_keycode(code)
                })
            }
            _ => None,
        });
        if let Some(idx) = idx {
            return self.release_entry(idx);
        }
        // Not tracked (e.g. pressed before this driver existed): send a bare release.
        let extra = mods.minus(self.st.mods()).flags();
        let event = match self.resolve(key)? {
            Resolved::Code { code, .. }
                if Modifier::from_keycode(code).is_some() || code == kvk::CAPS_LOCK =>
            {
                KeyEvent {
                    kind: EventType::FlagsChanged,
                    keycode: code,
                    down: false,
                    flags: self.st.modifier_flags() | extra,
                    unicode: None,
                }
            }
            Resolved::Code { code, .. } => KeyEvent {
                kind: EventType::KeyUp,
                keycode: code,
                down: false,
                flags: self.st.modifier_flags() | extra | implicit_flags(code),
                unicode: None,
            },
            Resolved::Unicode(chunk) => KeyEvent {
                kind: EventType::KeyUp,
                keycode: UNICODE_KEYCODE,
                down: false,
                flags: self.st.modifier_flags() | extra,
                unicode: Some(chunk),
            },
            Resolved::Media(nx) => return self.post(SynthEvent::Media(MediaEvent { key: nx, down: false })),
        };
        self.post(SynthEvent::Key(event))
    }

    fn key_chord(&mut self, chord: KeyChord) -> Result<()> {
        let mods = ModMask::from(chord.modifiers);
        self.key_down(chord.key, mods)?;
        self.sleep(self.st.cfg.timing.key_hold);
        self.key_up(chord.key, mods)
    }

    /// Press `chord`, keep it down for `duration` (sending auto-repeat key-downs on the
    /// `repeat` schedule, as the keyboard driver does for a held key), then release it.
    fn hold_key(&mut self, chord: KeyChord, duration: Duration, repeat: Option<KeyRepeat>) -> Result<()> {
        let mods = ModMask::from(chord.modifiers);
        self.key_down(chord.key, mods)?;
        let held = self.st.keys.last().copied();
        let repeating = match (repeat, held) {
            (Some(r), Some(HeldKey { kind: HeldKind::Key { unicode }, code, .. }))
                if !r.interval.is_zero() =>
            {
                Some((r, code, unicode))
            }
            _ => None,
        };
        match repeating {
            Some((r, code, unicode)) if duration > r.initial_delay => {
                self.sleep(r.initial_delay);
                let mut left = duration - r.initial_delay;
                loop {
                    let flags = self.st.modifier_flags() | implicit_flags(code) | Flags::AUTOREPEAT;
                    self.post(SynthEvent::Key(KeyEvent {
                        kind: EventType::KeyDown,
                        keycode: code,
                        down: true,
                        flags,
                        unicode,
                    }))?;
                    if left < r.interval {
                        self.sleep(left);
                        break;
                    }
                    self.sleep(r.interval);
                    left -= r.interval;
                    if left.is_zero() {
                        break;
                    }
                }
            }
            _ => self.sleep(duration),
        }
        self.key_up(chord.key, mods)
    }

    /// Press and release one key with an optional Unicode payload and extra modifier keys.
    fn tap(
        &mut self,
        code: u16,
        needs: ModMask,
        extra_flags: Flags,
        unicode: Option<UnicodeChunk>,
    ) -> Result<()> {
        let id = self.st.alloc_id();
        self.press_modifiers(needs, id)?;
        let flags = self.st.modifier_flags() | implicit_flags(code) | extra_flags;
        self.post(SynthEvent::Key(KeyEvent {
            kind: EventType::KeyDown,
            keycode: code,
            down: true,
            flags,
            unicode,
        }))?;
        self.push(id, None, code, HeldKind::Key { unicode }, None);
        let idx = self.st.keys.len() - 1;
        if extra_flags.is_empty() {
            return self.release_entry(idx);
        }
        // Flags-only modifiers (layout-keycode typing) must be on the release too.
        self.post(SynthEvent::Key(KeyEvent {
            kind: EventType::KeyUp,
            keycode: code,
            down: false,
            flags,
            unicode,
        }))?;
        self.st.keys.remove(idx);
        self.release_owned(id)
    }

    /// Type `text` with `opts`, pasting when the strategy and pasteboard allow it.
    fn type_text(
        &mut self,
        text: &str,
        opts: TextOptions,
        delay: Duration,
        pasteboard: Option<&dyn Pasteboard>,
    ) -> Result<()> {
        if let (TextStrategy::Paste(paste), Some(pb)) = (opts.strategy, pasteboard) {
            let restore_ok = match paste.restore {
                PasteRestore::IfSilent => !pb.read_may_prompt(),
                PasteRestore::Always | PasteRestore::Never => true,
            };
            if restore_ok && text.chars().nth(paste.min_chars.saturating_sub(1)).is_some() {
                return self.paste_text(text, pb, paste);
            }
        }
        self.type_keys(text, opts, delay)
    }

    /// Clipboard round trip: save, write, Cmd+V, wait, restore if nobody else wrote since.
    fn paste_text(&mut self, text: &str, pb: &dyn Pasteboard, opts: PasteOptions) -> Result<()> {
        let saved = match opts.restore {
            PasteRestore::Never => None,
            PasteRestore::IfSilent | PasteRestore::Always => Some(pb.save()?),
        };
        let ours = pb.write_text(text)?;
        let pasted = self.key_chord(KeyChord::new(Key::Char('v'), Modifiers::CMD));
        let restored = match saved {
            Some(saved) => {
                if pasted.is_ok() {
                    self.sleep(opts.restore_delay);
                }
                // Someone copied something in the meantime: theirs wins, ours is gone anyway.
                if pb.change_count() == ours {
                    pb.restore(&saved).map(drop)
                } else {
                    Ok(())
                }
            }
            None => Ok(()),
        };
        pasted.and(restored)
    }

    fn type_keys(&mut self, text: &str, opts: TextOptions, delay: Duration) -> Result<()> {
        let max = if opts.layout_keycodes { 1 } else { opts.chunk_units };
        for (i, item) in TextChunker::new(text, max, opts.newline, opts.tab).enumerate() {
            if i > 0 {
                self.sleep(delay);
            }
            match item {
                TextItem::Text(chunk) => {
                    let stroke = if opts.layout_keycodes {
                        let mut chars = char::decode_utf16(chunk.units().iter().copied());
                        match (chars.next(), chars.next()) {
                            (Some(Ok(c)), None) => self.sink.layout_lookup(c),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    match stroke {
                        Some(ks) => self.tap(
                            ks.code,
                            ModMask::NONE,
                            ks.mods.minus(self.st.mods()).flags(),
                            Some(chunk),
                        )?,
                        None => self.tap(UNICODE_KEYCODE, ModMask::NONE, Flags::NONE, Some(chunk))?,
                    }
                }
                TextItem::Return { shift } => {
                    let needs = if shift { ModMask::SHIFT } else { ModMask::NONE };
                    self.tap(kvk::RETURN, needs, Flags::NONE, None)?
                }
                TextItem::Tab => self.tap(kvk::TAB, ModMask::NONE, Flags::NONE, None)?,
            }
        }
        Ok(())
    }
}

impl<S: EventSink> Driver<S> {
    /// A driver delivering to `sink`.
    pub fn with_sink(sink: S, config: InputConfig) -> Self {
        Self {
            sink,
            state: Mutex::new(State { cfg: config, ..State::default() }),
            cancel_gen: AtomicU64::new(0),
            pasteboard: RwLock::new(None),
        }
    }

    /// Use `pasteboard` for [`TextStrategy::Paste`] (`None` disables pasting: text is always
    /// typed). [`SystemInput`](crate::SystemInput) starts with the general pasteboard; drivers
    /// built with [`Driver::with_sink`] start with none.
    pub fn set_pasteboard(&self, pasteboard: Option<Arc<dyn Pasteboard>>) {
        *self.pasteboard.write().unwrap_or_else(|e| e.into_inner()) = pasteboard;
    }

    /// The pasteboard used for paste-based typing, if any.
    pub fn pasteboard(&self) -> Option<Arc<dyn Pasteboard>> {
        self.pasteboard.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// [`InputDriver::type_text`] with explicit text options for this call only (the driver's
    /// configured [`Timing::type_delay`](crate::Timing) still applies).
    pub fn type_text_with(&self, text: &str, options: TextOptions) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let pb = self.pasteboard();
        self.op(|cx| {
            let delay = cx.st.cfg.timing.type_delay;
            cx.type_text(text, options, delay, pb.as_deref())
        })
    }

    /// Type `text` adjusted for an app's [`AppQuirks`] (look them up by bundle id in a
    /// [`QuirkTable`](crate::quirks::QuirkTable)), without changing the driver's configuration.
    pub fn type_text_for_app(&self, text: &str, quirks: &AppQuirks) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let pb = self.pasteboard();
        self.op(|cx| {
            let mut cfg = cx.st.cfg;
            quirks.apply(&mut cfg);
            cx.type_text(text, cfg.text, cfg.timing.type_delay, pb.as_deref())
        })
    }

    /// The sink events are delivered to.
    pub fn sink(&self) -> &S {
        &self.sink
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run one operation: permission check, exclusive state, release-on-error.
    fn op<R>(&self, f: impl FnOnce(&mut Ctx<'_, S>) -> Result<R>) -> Result<R> {
        self.sink.check_access()?;
        let mut st = self.lock();
        // Read the generation under the lock: a release_all that queued behind us bumps it
        // before taking the lock, so only operations it raced with see the old value.
        let generation = self.cancel_gen.load(Ordering::Relaxed);
        let mut cx = Ctx { sink: &self.sink, st: &mut st, cancel: &self.cancel_gen, generation };
        cx.transaction(f)
    }

    pub fn config(&self) -> InputConfig {
        self.lock().cfg
    }

    pub fn set_config(&self, config: InputConfig) {
        self.lock().cfg = config;
    }

    /// Modify the configuration in place.
    pub fn update_config(&self, f: impl FnOnce(&mut InputConfig)) {
        f(&mut self.lock().cfg);
    }

    /// Buttons and keys currently held through this driver.
    pub fn held(&self) -> HeldInputs {
        let st = self.lock();
        let mut held = HeldInputs {
            buttons: (0..=u32::from(MAX_BUTTON))
                .filter(|b| st.buttons & (1 << b) != 0)
                .map(mouse_button)
                .collect(),
            modifiers: st.mods().to_modifiers(),
            ..HeldInputs::default()
        };
        for k in &st.keys {
            match k.kind {
                HeldKind::Media(nx) => held.media.push(nx),
                _ => held.keys.push(k.code),
            }
        }
        held
    }

    /// Release every held key (most recent first, modifiers after the keys they modify) and
    /// mouse button, and forget fractional scroll. Each release is attempted even if an earlier
    /// one fails; the first error is returned and anything that failed stays tracked.
    ///
    /// Safe to call from any thread at any time, including while another thread is in the
    /// middle of an operation: that operation is cancelled first (see [`Driver`]).
    pub fn release_all(&self) -> Result<()> {
        self.cancel_gen.fetch_add(1, Ordering::Relaxed);
        let mut st = self.lock();
        let generation = self.cancel_gen.load(Ordering::Relaxed);
        let mut cx = Ctx { sink: &self.sink, st: &mut st, cancel: &self.cancel_gen, generation };
        let ids: Vec<u32> = cx.st.keys.iter().rev().map(|k| k.id).collect();
        let key_err = cx.release_ids(&ids);
        let button_err = cx.release_buttons(cx.st.buttons);
        cx.st.scroll.reset();
        match key_err.or(button_err) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Type one character through the current layout when possible: the real key with the
    /// modifiers it needs, otherwise a Unicode event.
    pub fn type_char(&self, c: char) -> Result<()> {
        self.key_chord(KeyChord::new(Key::Char(c), Modifiers::NONE))
    }

    /// Hold `chord` down for `duration`, then release it — for games, "hold arrow to scroll",
    /// press-and-hold UI. With `repeat`, auto-repeat key-downs (`kCGKeyboardEventAutorepeat`
    /// = 1) follow the initial delay at the given interval, the way a held physical key
    /// behaves; with `None` only the initial press is sent. Modifier and media keys never
    /// repeat. One transaction: an error or [`Driver::release_all`] mid-hold releases the key.
    ///
    /// This blocks the calling thread for `duration` (through [`EventSink::sleep`]).
    pub fn hold_key(&self, chord: KeyChord, duration: Duration, repeat: Option<KeyRepeat>) -> Result<()> {
        self.op(|cx| cx.hold_key(chord, duration, repeat))
    }
}

impl<S: EventSink> Drop for Driver<S> {
    fn drop(&mut self) {
        let held = {
            let st = self.lock();
            st.buttons != 0 || !st.keys.is_empty()
        };
        if held {
            let _ = self.release_all();
        }
    }
}

impl<S: EventSink> std::fmt::Debug for Driver<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Driver").field("held", &self.held()).finish_non_exhaustive()
    }
}

impl<S: EventSink> InputDriver for Driver<S> {
    fn cursor_position(&self) -> Result<Point> {
        self.sink.cursor_position()
    }

    /// Same as [`Driver::release_all`]: interrupts any in-flight operation, then releases
    /// every held key, modifier, media key and button.
    fn release_all(&self) -> Result<()> {
        Driver::release_all(self)
    }

    /// While a button is held this sends drag events, as real hardware does.
    fn mouse_move(&self, to: Point) -> Result<()> {
        check_point(to)?;
        self.op(|cx| cx.move_pointer(to))
    }

    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        click_count: u8,
        modifiers: Modifiers,
    ) -> Result<()> {
        check_point(at)?;
        let b = cg_button(button)?;
        self.op(|cx| cx.button(true, at, b, click_count, modifiers.into()))
    }

    fn mouse_up(&self, at: Point, button: MouseButton, click_count: u8, modifiers: Modifiers) -> Result<()> {
        check_point(at)?;
        let b = cg_button(button)?;
        self.op(|cx| cx.button(false, at, b, click_count, modifiers.into()))
    }

    fn mouse_drag_to(&self, to: Point, button: MouseButton) -> Result<()> {
        check_point(to)?;
        let b = cg_button(button)?;
        self.op(|cx| cx.travel(to, EventType::mouse_dragged(b), b, 1))
    }

    /// Pixel-precise, momentum-free. Fractions of a pixel carry over to the next call.
    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        if let Some(p) = at {
            check_point(p)?;
        }
        if !dx.is_finite() || !dy.is_finite() {
            return Err(Error::InvalidArgument(format!("non-finite scroll delta ({dx}, {dy})")));
        }
        self.op(|cx| cx.scroll(at, dx, dy))
    }

    /// Presses any modifiers in `modifiers` (and any the layout needs for a `Key::Char`, e.g.
    /// Shift for `'A'`) as real modifier keys first; [`InputDriver::key_up`] releases them.
    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.op(|cx| cx.key_down(key, modifiers.into()))
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        self.op(|cx| cx.key_up(key, modifiers.into()))
    }

    /// Unicode events in grapheme-safe chunks; newlines and tabs per [`TextOptions`]. With
    /// [`TextStrategy::Paste`] and a pasteboard, long text is pasted instead.
    fn type_text(&self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let pb = self.pasteboard();
        self.op(|cx| {
            let (opts, delay) = (cx.st.cfg.text, cx.st.cfg.timing.type_delay);
            cx.type_text(text, opts, delay, pb.as_deref())
        })
    }

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        check_point(at)?;
        let b = cg_button(button)?;
        self.op(|cx| cx.click(at, b, count, modifiers.into()))
    }

    /// Modifier keys down (Control, Option, Shift, Command, Fn order), key down, key up,
    /// modifiers up in reverse — the sequence a person produces.
    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        self.op(|cx| cx.key_chord(chord))
    }

    /// With a non-zero `duration`, the path is resampled into evenly spaced drag events
    /// (~120 Hz, or the eased-motion rate) so the target sees continuous movement. Inside
    /// [`Interrupt::run`], a trip stops it between events and releases the button.
    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        path.iter().try_for_each(|&p| check_point(p))?;
        let b = cg_button(button)?;
        self.op(|cx| cx.drag(path, b, duration))
    }
}

#[cfg(test)]
#[path = "driver_tests.rs"]
mod tests;
