//! The small instruction set every provider's tool calls are lowered to before execution.
//!
//! [`cu_core::Action`] covers input. Model tool calls also ask for things that are not input
//! (take a screenshot, zoom, report the cursor) or that need sequencing guarantees (hold these
//! keys while that happens, and always release them). [`Op`] adds exactly those.

use std::time::Duration;

use cu_core::{Action, Key, Modifiers, MouseButton, Point, Rect};

use crate::keys::{modifier_keys, Combo};

/// One step of a lowered tool call.
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Perform an input action through [`cu_core::Backend::perform`].
    Act(Action),
    /// Return a screenshot of the configured capture target.
    Screenshot,
    /// Return an image of this region (global points) at up to native resolution.
    Zoom(Rect),
    /// Report the cursor position in model coordinates.
    CursorPosition,
    /// Pause. Executed through the executor's sleeper, capped by its `max_wait`.
    Sleep(Duration),
    /// Hold `keys` down (pressed in order), run `body`, then release in reverse order. The
    /// release happens even when `body` fails.
    Held { keys: Vec<Key>, body: Vec<Op> },
    /// Open a URL or file with its default handler ([`cu_core::AppControl::open`]).
    Open(String),
    /// Launch or activate an application ([`cu_core::AppControl::launch`]).
    Launch(String),
}

impl Op {
    /// True when the op can change what is on screen (so a settle is due before observing).
    pub fn mutates(&self) -> bool {
        match self {
            Op::Act(_) | Op::Open(_) | Op::Launch(_) => true,
            Op::Held { body, .. } => body.iter().any(Op::mutates),
            Op::Screenshot | Op::Zoom(_) | Op::CursorPosition | Op::Sleep(_) => false,
        }
    }
}

/// Tunables shared by every provider's translation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InputTuning {
    /// Points scrolled per wheel "click" (Anthropic `scroll_amount`). 100 matches the pixel
    /// distance OpenAI's reference handler equates with one wheel unit.
    pub scroll_points_per_click: f64,
    /// Extra points inserted along each segment of a drag so targets see continuous motion.
    pub drag_steps: u32,
    /// Total duration of a drag gesture.
    pub drag_duration_ms: u32,
}

impl Default for InputTuning {
    fn default() -> Self {
        Self { scroll_points_per_click: 100.0, drag_steps: 8, drag_duration_ms: 200 }
    }
}

/// Wrap `body` so `modifiers` are held around it; no-op for an empty set.
pub fn with_modifiers(modifiers: Modifiers, body: Vec<Op>) -> Vec<Op> {
    if modifiers.is_empty() {
        body
    } else {
        vec![Op::Held { keys: modifier_keys(modifiers), body }]
    }
}

/// A click (`count` 1..=3) at `at`, or at the cursor when `None`.
pub fn click(at: Option<Point>, button: MouseButton, count: u8, modifiers: Modifiers) -> Op {
    Op::Act(Action::Click { at, button, count, modifiers })
}

/// A drag through `points` (at least two), densified per `tuning`, with `modifiers` held.
pub fn drag(points: &[Point], button: MouseButton, modifiers: Modifiers, tuning: &InputTuning) -> Vec<Op> {
    let mut path = Vec::with_capacity(points.len() * (tuning.drag_steps as usize + 1));
    for pair in points.windows(2) {
        path.push(pair[0]);
        for i in 1..=tuning.drag_steps {
            path.push(pair[0].lerp(pair[1], f64::from(i) / f64::from(tuning.drag_steps + 1)));
        }
    }
    path.extend(points.last().copied());
    with_modifiers(
        modifiers,
        vec![Op::Act(Action::Drag { path, button, duration_ms: tuning.drag_duration_ms })],
    )
}

/// The largest scroll, in points per axis, one model call may ask for (about a thousand wheel
/// clicks at the default tuning). Every provider's scroll goes through [`scroll`], which clamps
/// to it: a model-chosen amount is otherwise unbounded, and a backend that splits large
/// scrolls into paced chunks would spend practically forever posting one absurd request.
pub const MAX_SCROLL_POINTS: f64 = 100_000.0;

/// A scroll by a delta in points, with `modifiers` held. Each axis is clamped to
/// ±[`MAX_SCROLL_POINTS`]; a non-finite delta counts as zero.
pub fn scroll(at: Option<Point>, dx: f64, dy: f64, modifiers: Modifiers) -> Vec<Op> {
    let bound = |v: f64| if v.is_finite() { v.clamp(-MAX_SCROLL_POINTS, MAX_SCROLL_POINTS) } else { 0.0 };
    with_modifiers(modifiers, vec![Op::Act(Action::Scroll { at, dx: bound(dx), dy: bound(dy) })])
}

/// Press and release each combination in turn, the whole sequence `repeat` times.
pub fn press(combos: &[Combo], repeat: u32) -> Vec<Op> {
    let mut once = Vec::with_capacity(combos.len());
    for combo in combos {
        match combo.chord() {
            Some(chord) => once.push(Op::Act(Action::Key { chord })),
            // Several non-modifier keys at once: hold all but the last, tap the last.
            None => {
                let mut held = combo.held_keys();
                if let Some(last) = held.pop() {
                    once.push(Op::Held {
                        keys: held,
                        body: vec![Op::Act(Action::Key { chord: last.into() })],
                    });
                }
            }
        }
    }
    let repeat = repeat.max(1) as usize;
    let mut ops = Vec::with_capacity(once.len() * repeat);
    for _ in 0..repeat {
        ops.extend(once.iter().cloned());
    }
    ops
}

/// Hold a combination down for `duration`.
pub fn hold(combo: &Combo, duration: Duration) -> Op {
    Op::Held { keys: combo.held_keys(), body: vec![Op::Sleep(duration)] }
}

/// Convert a model-supplied number of seconds to a duration, treating junk as zero.
pub fn seconds(value: f64) -> Duration {
    if value.is_finite() && value > 0.0 {
        Duration::from_secs_f64(value.min(86_400.0))
    } else {
        Duration::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{parse_combo, parse_sequence, KeyOptions};

    #[test]
    fn drag_is_densified_and_wrapped() {
        let tuning = InputTuning { drag_steps: 1, drag_duration_ms: 0, ..Default::default() };
        let ops = drag(
            &[Point::new(0.0, 0.0), Point::new(10.0, 20.0)],
            MouseButton::Left,
            Modifiers::SHIFT,
            &tuning,
        );
        let Op::Held { keys, body } = &ops[0] else { panic!("expected held modifiers") };
        assert_eq!(keys, &[Key::Shift]);
        assert_eq!(
            body[0],
            Op::Act(Action::Drag {
                path: vec![Point::new(0.0, 0.0), Point::new(5.0, 10.0), Point::new(10.0, 20.0)],
                button: MouseButton::Left,
                duration_ms: 0
            })
        );
        assert!(ops[0].mutates());
        assert!(!Op::Held { keys: vec![Key::Shift], body: vec![Op::Sleep(Duration::ZERO)] }.mutates());
    }

    #[test]
    fn scroll_deltas_are_bounded() {
        let only = |ops: Vec<Op>| match ops.as_slice() {
            [Op::Act(Action::Scroll { dx, dy, .. })] => (*dx, *dy),
            other => panic!("expected one scroll, got {other:?}"),
        };
        assert_eq!(only(scroll(None, 3.0, -250.0, Modifiers::NONE)), (3.0, -250.0));
        assert_eq!(
            only(scroll(None, -1e300, 1e300, Modifiers::NONE)),
            (-MAX_SCROLL_POINTS, MAX_SCROLL_POINTS)
        );
        assert_eq!(only(scroll(None, f64::NAN, f64::INFINITY, Modifiers::NONE)), (0.0, 0.0));
    }

    #[test]
    fn press_repeats_and_handles_multi_key() {
        let seq = parse_sequence("ctrl+a Tab", KeyOptions::default()).unwrap();
        let ops = press(&seq, 2);
        assert_eq!(ops.len(), 4);
        assert_eq!(ops[0], ops[2]);
        assert_eq!(ops[1], Op::Act(Action::key(Key::Tab)));
        let multi = parse_combo("ctrl+a+b", KeyOptions::default()).unwrap();
        assert_eq!(
            press(&[multi], 1),
            [Op::Held {
                keys: vec![Key::Control, Key::Char('a')],
                body: vec![Op::Act(Action::key(Key::Char('b')))]
            }]
        );
        assert_eq!(seconds(f64::NAN), Duration::ZERO);
        assert_eq!(seconds(-1.0), Duration::ZERO);
        assert_eq!(seconds(1.5), Duration::from_millis(1500));
    }
}
