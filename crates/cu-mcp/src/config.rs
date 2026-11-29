//! Server configuration.

use serde::{Deserialize, Serialize};

use crate::image::ImageFormat;
use crate::log::LogLevel;

/// Which tool surface to expose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolProfile {
    /// Small focused tools (`screenshot`, `click`, `get_ui_tree`, `batch`, ...). Best for most models.
    #[default]
    Granular,
    /// A single Anthropic-style `computer` tool with an `action` enum, for models trained on that shape.
    Computer,
    /// Both of the above.
    Both,
}

/// The coordinate space the model reads and writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordinateSpace {
    /// Pixels of the most recent screenshot (what the model actually sees). The server maps them
    /// back to global points. This is the right choice for vision models.
    #[default]
    Screenshot,
    /// Global logical points, as used by `cu-core`. Useful for clients that do their own mapping.
    Points,
}

/// Everything that shapes the server's behaviour. `Default` is a sensible production setup;
/// deserializes from JSON with every field optional.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// `serverInfo.name`.
    pub name: String,
    /// `serverInfo.title` (display name).
    pub title: Option<String>,
    /// `serverInfo.version`.
    pub version: String,
    /// Replaces the built-in usage instructions sent to clients.
    pub instructions: Option<String>,
    pub profile: ToolProfile,
    /// If set, only these tools are exposed.
    pub allow: Option<Vec<String>>,
    /// Tools never exposed (applied after `allow`).
    pub deny: Vec<String>,
    /// Expose only tools annotated `readOnlyHint` (screenshots, UI tree, listing, OCR, wait).
    pub read_only: bool,
    /// Default longest-edge limit for screenshots, in pixels.
    pub max_dimension: u32,
    pub image_format: ImageFormat,
    /// JPEG quality, 1-100.
    pub jpeg_quality: u8,
    pub coordinates: CoordinateSpace,
    /// Minimum level for the stderr log; `None` silences it.
    pub log_level: Option<LogLevel>,
    /// Upper bound on any single wait (wait tool, batch pauses, hold durations), in milliseconds.
    pub max_wait_ms: u32,
    /// Default node budget when walking the accessibility tree.
    pub tree_max_nodes: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            name: "cu-mcp".into(),
            title: Some("Computer Use".into()),
            version: env!("CARGO_PKG_VERSION").into(),
            instructions: None,
            profile: ToolProfile::Granular,
            allow: None,
            deny: Vec::new(),
            read_only: false,
            max_dimension: 1280,
            image_format: ImageFormat::Jpeg,
            jpeg_quality: 80,
            coordinates: CoordinateSpace::Screenshot,
            log_level: Some(LogLevel::Info),
            max_wait_ms: 60_000,
            tree_max_nodes: 400,
        }
    }
}

impl Config {
    /// Defaults overridden by `CU_MCP_*` environment variables:
    ///
    /// | Variable | Example |
    /// |---|---|
    /// | `CU_MCP_PROFILE` | `granular`, `computer`, `both` |
    /// | `CU_MCP_READ_ONLY` | `1` |
    /// | `CU_MCP_ALLOW` / `CU_MCP_DENY` | `screenshot,click` |
    /// | `CU_MCP_MAX_DIMENSION` | `1024` |
    /// | `CU_MCP_IMAGE_FORMAT` | `png`, `jpeg` |
    /// | `CU_MCP_JPEG_QUALITY` | `85` |
    /// | `CU_MCP_COORDINATES` | `screenshot`, `points` |
    /// | `CU_MCP_LOG` | `debug` … `emergency`, or `off` |
    pub fn from_env() -> Self {
        Self::default().with_vars(|k| std::env::var(k).ok())
    }

    /// Apply `CU_MCP_*` overrides from an arbitrary lookup (testable without touching the env).
    pub fn with_vars(mut self, get: impl Fn(&str) -> Option<String>) -> Self {
        let list = |s: String| {
            s.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect::<Vec<_>>()
        };
        if let Some(p) = get("CU_MCP_PROFILE") {
            self.profile = match p.trim() {
                "computer" => ToolProfile::Computer,
                "both" => ToolProfile::Both,
                _ => ToolProfile::Granular,
            };
        }
        if let Some(v) = get("CU_MCP_READ_ONLY") {
            self.read_only = matches!(v.trim(), "1" | "true" | "yes" | "on");
        }
        if let Some(v) = get("CU_MCP_ALLOW") {
            self.allow = Some(list(v));
        }
        if let Some(v) = get("CU_MCP_DENY") {
            self.deny = list(v);
        }
        if let Some(n) = get("CU_MCP_MAX_DIMENSION").and_then(|v| v.trim().parse().ok()) {
            self.max_dimension = n;
        }
        if let Some(f) = get("CU_MCP_IMAGE_FORMAT").and_then(|v| ImageFormat::parse(v.trim())) {
            self.image_format = f;
        }
        if let Some(q) = get("CU_MCP_JPEG_QUALITY").and_then(|v| v.trim().parse::<u8>().ok()) {
            self.jpeg_quality = q.clamp(1, 100);
        }
        if let Some(c) = get("CU_MCP_COORDINATES") {
            self.coordinates =
                if c.trim() == "points" { CoordinateSpace::Points } else { CoordinateSpace::Screenshot };
        }
        if let Some(l) = get("CU_MCP_LOG") {
            self.log_level =
                if l.trim() == "off" { None } else { LogLevel::parse(l.trim()).or(self.log_level) };
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_overrides_and_json() {
        let vars = [
            ("CU_MCP_PROFILE", "both"),
            ("CU_MCP_READ_ONLY", "1"),
            ("CU_MCP_DENY", "click, drag"),
            ("CU_MCP_LOG", "off"),
        ];
        let c =
            Config::default().with_vars(|k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()));
        assert_eq!(c.profile, ToolProfile::Both);
        assert!(c.read_only);
        assert_eq!(c.deny, ["click", "drag"]);
        assert_eq!(c.log_level, None);
        let c: Config = serde_json::from_str(r#"{"max_dimension": 1024, "image_format": "png"}"#).unwrap();
        assert_eq!((c.max_dimension, c.image_format), (1024, ImageFormat::Png));
        assert_eq!(c.name, "cu-mcp");
    }
}
