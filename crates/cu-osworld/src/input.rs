//! [`InputDriver`] over the guest: pyautogui (as OSWorld's own agents use), driven through
//! the in-guest helper. Each trait call is one HTTP round trip; `click`, `key_chord`, `drag`
//! and [`GuestInput::send`] pack several low-level events into one.

use std::sync::Arc;
use std::time::Duration;

use cu_core::{Action, Error, InputDriver, Key, KeyChord, Modifiers, MouseButton, Point, Result};
use serde_json::{json, Value};

use crate::guest::Guest;
use crate::keys::{button_name, key_name, modifier_names};

/// Points per wheel notch, matching `cu_mcp`'s scroll tool.
pub const NOTCH_POINTS: f64 = 40.0;

/// Synthetic input into the guest.
#[derive(Debug, Clone)]
pub struct GuestInput {
    guest: Arc<Guest>,
    /// Seconds between typed characters.
    type_interval: f64,
}

fn px(v: f64) -> i64 {
    v.round() as i64
}

/// Wheel notches for a scroll delta in points: at least one notch for any non-zero delta.
pub fn notches(points: f64) -> i64 {
    if points == 0.0 {
        0
    } else {
        let n = (points / NOTCH_POINTS).round() as i64;
        if n == 0 {
            points.signum() as i64
        } else {
            n
        }
    }
}

/// The helper events for one [`Action`], or `None` for element actions (which are not input).
pub fn events_for(action: &Action, type_interval: f64) -> Result<Option<Vec<Value>>> {
    let at_or_null = |at: &Option<Point>| match at {
        Some(p) => (json!(px(p.x)), json!(px(p.y))),
        None => (Value::Null, Value::Null),
    };
    Ok(Some(match action {
        Action::MouseMove { to } => vec![json!(["move", px(to.x), px(to.y)])],
        Action::Click { at, button, count, modifiers } => {
            let (x, y) = at_or_null(at);
            vec![json!(["click", x, y, button_name(*button)?, (*count).max(1), modifier_names(*modifiers)])]
        }
        Action::MouseDown { at, button } => {
            let (x, y) = at_or_null(at);
            vec![json!(["down", x, y, button_name(*button)?, []])]
        }
        Action::MouseUp { at, button } => {
            let (x, y) = at_or_null(at);
            let mut events = Vec::new();
            if let Some(p) = at {
                events.push(json!(["drag_to", px(p.x), px(p.y), 120]));
            }
            events.push(json!(["up", x, y, button_name(*button)?, []]));
            events
        }
        Action::Drag { path, button, duration_ms } => drag_events(path, *button, *duration_ms)?,
        Action::Scroll { at, dx, dy } => {
            let (x, y) = at_or_null(at);
            vec![json!(["scroll", x, y, notches(*dx), notches(*dy)])]
        }
        Action::TypeText { text } => vec![json!(["type", text, type_interval])],
        Action::Key { chord } => vec![chord_event(*chord)?],
        Action::KeyDown { key } => vec![json!(["key_down", key_name(*key, false)?, []])],
        Action::KeyUp { key } => vec![json!(["key_up", key_name(*key, false)?, []])],
        Action::Wait { ms } => vec![json!(["sleep", ms])],
        _ => return Ok(None),
    }))
}

fn chord_event(chord: KeyChord) -> Result<Value> {
    let mods = modifier_names(chord.modifiers);
    Ok(json!(["chord", key_name(chord.key, !mods.is_empty())?, mods]))
}

fn drag_events(path: &[Point], button: MouseButton, duration_ms: u32) -> Result<Vec<Value>> {
    let (first, rest) =
        path.split_first().ok_or_else(|| Error::InvalidArgument("drag path is empty".into()))?;
    let button = button_name(button)?;
    // "As fast as the app tolerates" still needs a visible motion for GTK to start a drag.
    let total = if duration_ms == 0 { 350 } else { duration_ms };
    let per_leg = total / rest.len().max(1) as u32;
    let mut events = vec![
        json!(["move", px(first.x), px(first.y)]),
        json!(["down", px(first.x), px(first.y), button, []]),
        json!(["sleep", 60]),
    ];
    events.extend(rest.iter().map(|p| json!(["drag_to", px(p.x), px(p.y), per_leg])));
    let last = rest.last().unwrap_or(first);
    events.push(json!(["sleep", 60]));
    events.push(json!(["up", px(last.x), px(last.y), button, []]));
    Ok(events)
}

impl GuestInput {
    pub fn new(guest: Arc<Guest>) -> Self {
        Self { guest, type_interval: 0.012 }
    }

    /// Seconds to pause between typed characters (default 0.012).
    pub fn with_type_interval(mut self, seconds: f64) -> Self {
        self.type_interval = seconds.clamp(0.0, 1.0);
        self
    }

    /// Send raw helper events in one round trip.
    pub fn send(&self, events: Vec<Value>) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        // Mark the UI dirty before and after: a cached observation taken while the events
        // were being played must not be mistaken for the state after them.
        self.guest.touch();
        let result = self.guest.call_one(json!({ "op": "input", "events": events }));
        self.guest.touch();
        result.map(|_| ())
    }

    /// Perform several pointer / keyboard actions in a single HTTP round trip. Element
    /// actions are refused, as in [`InputDriver::perform`].
    pub fn perform_many(&self, actions: &[Action]) -> Result<()> {
        let mut events = Vec::new();
        for action in actions {
            match events_for(action, self.type_interval)? {
                Some(e) => events.extend(e),
                None => {
                    return Err(Error::Unsupported(format!(
                        "{} is an element action; route it through Backend::perform",
                        action.kind()
                    )))
                }
            }
        }
        self.send(events)
    }
}

impl InputDriver for GuestInput {
    fn cursor_position(&self) -> Result<Point> {
        let v = self.guest.call_one(json!({ "op": "cursor" }))?;
        match (v.get(0).and_then(Value::as_f64), v.get(1).and_then(Value::as_f64)) {
            (Some(x), Some(y)) => Ok(Point::new(x, y)),
            _ => Err(Error::other("guest returned a malformed cursor position")),
        }
    }

    fn mouse_move(&self, to: Point) -> Result<()> {
        self.send(vec![json!(["move", px(to.x), px(to.y)])])
    }

    fn mouse_down(
        &self,
        at: Point,
        button: MouseButton,
        _click_count: u8,
        modifiers: Modifiers,
    ) -> Result<()> {
        self.send(vec![json!(["down", px(at.x), px(at.y), button_name(button)?, modifier_names(modifiers)])])
    }

    fn mouse_up(&self, at: Point, button: MouseButton, _click_count: u8, modifiers: Modifiers) -> Result<()> {
        self.send(vec![json!(["up", px(at.x), px(at.y), button_name(button)?, modifier_names(modifiers)])])
    }

    fn mouse_drag_to(&self, to: Point, _button: MouseButton) -> Result<()> {
        self.send(vec![json!(["drag_to", px(to.x), px(to.y), 120])])
    }

    fn scroll(&self, at: Option<Point>, dx: f64, dy: f64) -> Result<()> {
        self.perform_many(&[Action::Scroll { at, dx, dy }])
    }

    fn key_down(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        let mods = modifier_names(modifiers);
        self.send(vec![json!(["key_down", key_name(key, !mods.is_empty())?, mods])])
    }

    fn key_up(&self, key: Key, modifiers: Modifiers) -> Result<()> {
        let mods = modifier_names(modifiers);
        self.send(vec![json!(["key_up", key_name(key, !mods.is_empty())?, mods])])
    }

    fn type_text(&self, text: &str) -> Result<()> {
        self.send(vec![json!(["type", text, self.type_interval])])
    }

    fn release_all(&self) -> Result<()> {
        self.send(vec![json!(["release_all"])])
    }

    fn click(&self, at: Point, button: MouseButton, count: u8, modifiers: Modifiers) -> Result<()> {
        self.perform_many(&[Action::Click { at: Some(at), button, count, modifiers }])
    }

    fn key_chord(&self, chord: KeyChord) -> Result<()> {
        self.send(vec![chord_event(chord)?])
    }

    fn drag(&self, path: &[Point], button: MouseButton, duration: Duration) -> Result<()> {
        self.send(drag_events(path, button, duration.as_millis().min(u128::from(u32::MAX)) as u32)?)
    }

    fn perform(&self, action: &Action) -> Result<()> {
        if let Action::Wait { ms } = action {
            // Sleep here, not in the guest: nothing to send.
            std::thread::sleep(Duration::from_millis(u64::from(*ms)));
            return Ok(());
        }
        self.perform_many(std::slice::from_ref(action))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::ElementId;

    fn ev(action: Action) -> Vec<Value> {
        events_for(&action, 0.01).unwrap().unwrap()
    }

    #[test]
    fn click_is_one_event_with_modifiers() {
        let a = Action::Click {
            at: Some(Point::new(10.4, 20.6)),
            button: MouseButton::Right,
            count: 2,
            modifiers: Modifiers::CTRL.union(Modifiers::SHIFT),
        };
        assert_eq!(ev(a), vec![json!(["click", 10, 21, "right", 2, ["ctrl", "shift"]])]);
        // No position: click where the pointer is.
        let here =
            Action::Click { at: None, button: MouseButton::Left, count: 1, modifiers: Modifiers::NONE };
        assert_eq!(ev(here), vec![json!(["click", null, null, "left", 1, []])]);
    }

    #[test]
    fn keys_and_text() {
        assert_eq!(
            ev(Action::key("ctrl+shift+T".parse::<KeyChord>().unwrap())),
            vec![json!(["chord", "t", ["ctrl", "shift"]])]
        );
        assert_eq!(ev(Action::key(Key::Return)), vec![json!(["chord", "enter", []])]);
        assert_eq!(ev(Action::type_text("héllo")), vec![json!(["type", "héllo", 0.01])]);
        assert_eq!(ev(Action::KeyDown { key: Key::Shift }), vec![json!(["key_down", "shift", []])]);
        assert!(events_for(&Action::key(Key::Function), 0.0).is_err());
    }

    #[test]
    fn scroll_units() {
        // Positive dy reveals content further down; 40 points per notch, never rounded to nothing.
        assert_eq!(notches(120.0), 3);
        assert_eq!(notches(-80.0), -2);
        assert_eq!(notches(5.0), 1);
        assert_eq!(notches(-5.0), -1);
        assert_eq!(notches(0.0), 0);
        let a = Action::Scroll { at: Some(Point::new(5.0, 6.0)), dx: 0.0, dy: 200.0 };
        assert_eq!(ev(a), vec![json!(["scroll", 5, 6, 0, 5])]);
    }

    #[test]
    fn drag_presses_moves_and_releases() {
        let path = [Point::new(0.0, 0.0), Point::new(100.0, 0.0), Point::new(100.0, 50.0)];
        let events = ev(Action::Drag { path: path.to_vec(), button: MouseButton::Left, duration_ms: 400 });
        let kinds: Vec<&str> = events.iter().map(|e| e[0].as_str().unwrap()).collect();
        assert_eq!(kinds, ["move", "down", "sleep", "drag_to", "drag_to", "sleep", "up"]);
        assert_eq!(events[3], json!(["drag_to", 100, 0, 200]));
        assert_eq!(events[6], json!(["up", 100, 50, "left", []]));
        assert!(events_for(&Action::Drag { path: vec![], button: MouseButton::Left, duration_ms: 0 }, 0.0)
            .is_err());
    }

    #[test]
    fn element_actions_are_not_input() {
        let a = Action::Press { element: ElementId::new("1:/0"), action: None };
        assert!(events_for(&a, 0.0).unwrap().is_none());
    }
}
