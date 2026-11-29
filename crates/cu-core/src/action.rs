//! The provider-neutral action vocabulary every frontend (MCP, CLI, FFI, LLM adapters) lowers to.

use serde::{Deserialize, Serialize};

use crate::{ElementId, Key, KeyChord, Modifiers, MouseButton, Point};

fn one() -> u8 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Action {
    MouseMove {
        to: Point,
    },
    /// Click at `at`, or at the current cursor position when `None`.
    Click {
        #[serde(default)]
        at: Option<Point>,
        #[serde(default)]
        button: MouseButton,
        /// 1 = single, 2 = double, 3 = triple.
        #[serde(default = "one")]
        count: u8,
        #[serde(default)]
        modifiers: Modifiers,
    },
    MouseDown {
        #[serde(default)]
        at: Option<Point>,
        #[serde(default)]
        button: MouseButton,
    },
    MouseUp {
        #[serde(default)]
        at: Option<Point>,
        #[serde(default)]
        button: MouseButton,
    },
    /// Press at the first point, move through the rest, release at the last.
    Drag {
        path: Vec<Point>,
        #[serde(default)]
        button: MouseButton,
        /// Total time to spend moving; 0 means as fast as the target app tolerates.
        #[serde(default)]
        duration_ms: u32,
    },
    /// Scroll by a delta in points. Positive `dy` reveals content further down; positive `dx`
    /// reveals content further right.
    Scroll {
        #[serde(default)]
        at: Option<Point>,
        #[serde(default)]
        dx: f64,
        #[serde(default)]
        dy: f64,
    },
    /// Type text as Unicode, independent of keyboard layout.
    TypeText {
        text: String,
    },
    /// Press and release a chord such as `cmd+c`.
    Key {
        chord: KeyChord,
    },
    KeyDown {
        key: Key,
    },
    KeyUp {
        key: Key,
    },
    Wait {
        ms: u32,
    },
    /// Perform an accessibility action (default `AXPress`) on an element, without moving the mouse.
    Press {
        element: ElementId,
        #[serde(default)]
        action: Option<String>,
    },
    /// Set an element's value through accessibility.
    SetValue {
        element: ElementId,
        value: String,
    },
    /// Give an element keyboard focus through accessibility.
    Focus {
        element: ElementId,
    },
}

impl Action {
    pub fn click(at: Point) -> Self {
        Action::Click { at: Some(at), button: MouseButton::Left, count: 1, modifiers: Modifiers::NONE }
    }

    pub fn double_click(at: Point) -> Self {
        Action::Click { at: Some(at), button: MouseButton::Left, count: 2, modifiers: Modifiers::NONE }
    }

    pub fn right_click(at: Point) -> Self {
        Action::Click { at: Some(at), button: MouseButton::Right, count: 1, modifiers: Modifiers::NONE }
    }

    pub fn type_text(text: impl Into<String>) -> Self {
        Action::TypeText { text: text.into() }
    }

    pub fn key(chord: impl Into<KeyChord>) -> Self {
        Action::Key { chord: chord.into() }
    }

    /// The snake_case tag used on the wire.
    pub fn kind(&self) -> &'static str {
        match self {
            Action::MouseMove { .. } => "mouse_move",
            Action::Click { .. } => "click",
            Action::MouseDown { .. } => "mouse_down",
            Action::MouseUp { .. } => "mouse_up",
            Action::Drag { .. } => "drag",
            Action::Scroll { .. } => "scroll",
            Action::TypeText { .. } => "type_text",
            Action::Key { .. } => "key",
            Action::KeyDown { .. } => "key_down",
            Action::KeyUp { .. } => "key_up",
            Action::Wait { .. } => "wait",
            Action::Press { .. } => "press",
            Action::SetValue { .. } => "set_value",
            Action::Focus { .. } => "focus",
        }
    }

    /// True when the action goes through the accessibility API rather than synthetic input.
    pub fn is_element_action(&self) -> bool {
        matches!(self, Action::Press { .. } | Action::SetValue { .. } | Action::Focus { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shape() {
        let a: Action = serde_json::from_str(r#"{"type":"click","at":{"x":10,"y":20}}"#).unwrap();
        assert_eq!(a, Action::click(Point::new(10.0, 20.0)));
        let a: Action = serde_json::from_str(r#"{"type":"key","chord":"cmd+c"}"#).unwrap();
        assert_eq!(a.kind(), "key");
        let json = serde_json::to_value(Action::type_text("hi")).unwrap();
        assert_eq!(json, serde_json::json!({"type": "type_text", "text": "hi"}));
    }
}
