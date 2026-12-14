use cu_core::{Point, Rect};
use serde::{Deserialize, Serialize};

fn default_ttl() -> u32 {
    4_000
}

/// Colors and opacity requested for an overlay. Values are CSS-style hexadecimal colors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayStyle {
    #[serde(default = "default_foreground")]
    pub foreground: String,
    #[serde(default = "default_background")]
    pub background: String,
    #[serde(default = "default_accent")]
    pub accent: String,
}

fn default_foreground() -> String {
    "#FFFFFF".into()
}
fn default_background() -> String {
    "#CC101014".into()
}
fn default_accent() -> String {
    "#7C5CFF".into()
}

impl Default for OverlayStyle {
    fn default() -> Self {
        Self { foreground: default_foreground(), background: default_background(), accent: default_accent() }
    }
}

/// Platform-independent drawing commands for a native overlay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum OverlayCommand {
    /// Show a short response or instruction, optionally at a screen location.
    Text {
        text: String,
        #[serde(default)]
        at: Option<Point>,
        #[serde(default)]
        style: OverlayStyle,
        #[serde(default = "default_ttl")]
        ttl_ms: u32,
    },
    /// Outline an element or region in global logical points.
    Highlight {
        rect: Rect,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        style: OverlayStyle,
        #[serde(default = "default_ttl")]
        ttl_ms: u32,
    },
    /// Draw an arrow between two global logical points.
    Arrow {
        from: Point,
        to: Point,
        #[serde(default)]
        style: OverlayStyle,
        #[serde(default = "default_ttl")]
        ttl_ms: u32,
    },
    /// Outline an ellipse (a "circle around" something) inscribed in `rect`, global points.
    Ellipse {
        rect: Rect,
        #[serde(default)]
        style: OverlayStyle,
        #[serde(default = "default_ttl")]
        ttl_ms: u32,
    },
    /// A freehand stroke through global points (underline, scribble, check mark, ...).
    Path {
        points: Vec<Point>,
        #[serde(default)]
        style: OverlayStyle,
        #[serde(default = "default_ttl")]
        ttl_ms: u32,
    },
    /// Move Skydive's own on-screen cursor to a global point (it glides there), optionally
    /// showing a click ripple. It fades out shortly after the last move.
    Cursor {
        at: Point,
        #[serde(default)]
        click: bool,
    },
    /// Let the user draw freehand with the mouse (`enabled`), or give the screen back. While
    /// enabled the annotation layer captures mouse input. Strokes stay until `Clear`.
    Pen {
        enabled: bool,
        #[serde(default)]
        color: Option<String>,
    },
    /// Replace the persistent session status shown by the control bar.
    Status { text: String },
    /// Remove all transient drawings.
    Clear,
}

impl OverlayCommand {
    /// Bound model-provided text and expiry before forwarding a command to a UI.
    pub fn sanitized(mut self) -> Self {
        const MAX_TEXT: usize = 4_096;
        const MAX_PATH_POINTS: usize = 512;
        match &mut self {
            OverlayCommand::Text { text, ttl_ms, .. } => {
                truncate_utf8(text, MAX_TEXT);
                *ttl_ms = (*ttl_ms).clamp(100, 60_000);
            }
            OverlayCommand::Highlight { label, ttl_ms, .. } => {
                if let Some(label) = label {
                    truncate_utf8(label, 256);
                }
                *ttl_ms = (*ttl_ms).clamp(100, 60_000);
            }
            OverlayCommand::Arrow { ttl_ms, .. } | OverlayCommand::Ellipse { ttl_ms, .. } => {
                *ttl_ms = (*ttl_ms).clamp(100, 60_000)
            }
            OverlayCommand::Path { points, ttl_ms, .. } => {
                points.truncate(MAX_PATH_POINTS);
                *ttl_ms = (*ttl_ms).clamp(100, 60_000);
            }
            OverlayCommand::Status { text } => truncate_utf8(text, 256),
            OverlayCommand::Pen { color: Some(color), .. } => truncate_utf8(color, 16),
            OverlayCommand::Pen { .. } => {}
            OverlayCommand::Cursor { .. } => {}
            OverlayCommand::Clear => {}
        }
        self
    }
}

fn truncate_utf8(text: &mut String, max_bytes: usize) {
    if text.len() > max_bytes {
        let mut boundary = max_bytes;
        while !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        text.truncate(boundary);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_model_output() {
        let command = OverlayCommand::Text {
            text: "x".repeat(5_000),
            at: None,
            style: OverlayStyle::default(),
            ttl_ms: u32::MAX,
        }
        .sanitized();
        let OverlayCommand::Text { text, ttl_ms, .. } = command else { panic!("wrong command") };
        assert_eq!(text.len(), 4_096);
        assert_eq!(ttl_ms, 60_000);
    }

    #[test]
    fn truncation_preserves_utf8() {
        let command = OverlayCommand::Status { text: "🙂".repeat(100) }.sanitized();
        let OverlayCommand::Status { text } = command else { panic!("wrong command") };
        assert_eq!(text.len(), 256);
        assert_eq!(text.chars().count(), 64);
    }
}
