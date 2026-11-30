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
    /// A handful of granular tools ([`crate::tools::MINIMAL`]) for clients with tight tool or
    /// context budgets. Each acting tool can still return an observation (`observe`), so the
    /// short list covers a full perceive-act loop.
    Minimal,
}

/// What an acting tool returns about the screen after it ran (the `observe` argument).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObserveMode {
    /// Only the action's own one-line result.
    #[default]
    None,
    /// The UI tree of the frontmost app after the UI settled.
    Tree,
    /// Only what changed in the UI tree since the last tree this server returned.
    Diff,
    /// A screenshot after the UI settled (registers a new coordinate mapping).
    Screenshot,
}

impl ObserveMode {
    pub fn parse(s: &str) -> Option<ObserveMode> {
        Some(match s {
            "none" => ObserveMode::None,
            "tree" | "ui_tree" => ObserveMode::Tree,
            "diff" => ObserveMode::Diff,
            "screenshot" => ObserveMode::Screenshot,
            _ => return None,
        })
    }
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
    /// What acting tools return when the call does not pass `observe`.
    pub observe: ObserveMode,
    /// Longest time to wait for the UI to settle before a post-action observation, in
    /// milliseconds; 0 turns settling off. With the `wait` feature the wait ends once the
    /// screen has been quiet for `settle_quiet_ms`; without it, as soon as two consecutive
    /// reads agree.
    pub settle_ms: u32,
    /// How long the screen must show no change to count as settled, in milliseconds (`wait`
    /// feature).
    pub settle_quiet_ms: u32,
    /// After an action, how long to wait for the screen to start changing before reporting
    /// that the action had no visible effect, in milliseconds (`wait` feature).
    pub settle_reaction_ms: u32,
    /// Settle after every acting tool call and batch step, whether or not it observes: the call
    /// returns once the screen has reacted and gone quiet (see `settle_reaction_ms`,
    /// `settle_quiet_ms`, `settle_ms`) and its result says how long that took, or that nothing
    /// changed. Off: only calls that return an observation settle. A call's `settle` argument
    /// overrides this either way. Needs the `wait` feature and a capturable screen.
    pub settle_actions: bool,
    /// How long a late-bound `target` (an element named by text and/or role) may take to
    /// appear before the call fails, in milliseconds, unless the target gives its own
    /// `timeout_ms`.
    pub target_timeout_ms: u32,
    /// Approximate token budget for one UI-tree observation (used by the `observe` feature's
    /// renderer; the built-in renderer is bounded by `tree_max_nodes`).
    pub tree_token_budget: u32,
    /// URL schemes `open_url` accepts, lower-case, without the colon. `file` also permits plain
    /// file paths; `*` permits everything. Opening a file or an app-specific scheme can run
    /// code, so the default is web and mail links only.
    pub open_url_schemes: Vec<String>,
    /// Page size for `tools/list`, `resources/list`, `prompts/list` and
    /// `resources/templates/list`. `None` returns each list in one page.
    pub page_size: Option<u32>,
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
            observe: ObserveMode::None,
            settle_ms: 600,
            settle_quiet_ms: 100,
            settle_reaction_ms: 250,
            settle_actions: true,
            target_timeout_ms: 3000,
            tree_token_budget: 4000,
            open_url_schemes: vec!["http".into(), "https".into(), "mailto".into()],
            page_size: None,
        }
    }
}

impl Config {
    /// Defaults overridden by `CU_MCP_*` environment variables:
    ///
    /// | Variable | Example |
    /// |---|---|
    /// | `CU_MCP_PROFILE` | `granular`, `minimal`, `computer`, `both` |
    /// | `CU_MCP_OBSERVE` | `none`, `tree`, `diff`, `screenshot` |
    /// | `CU_MCP_SETTLE_MS` | `600` |
    /// | `CU_MCP_SETTLE_QUIET_MS` | `100` |
    /// | `CU_MCP_SETTLE_REACTION_MS` | `250` |
    /// | `CU_MCP_SETTLE_ACTIONS` | `1` (default) or `0` |
    /// | `CU_MCP_TARGET_TIMEOUT_MS` | `3000` |
    /// | `CU_MCP_TREE_TOKENS` | `4000` |
    /// | `CU_MCP_OPEN_URL_SCHEMES` | `http,https,mailto` (`*` for any, `file` for paths) |
    /// | `CU_MCP_PAGE_SIZE` | `50` |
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
                "minimal" => ToolProfile::Minimal,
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
        if let Some(o) = get("CU_MCP_OBSERVE").and_then(|v| ObserveMode::parse(v.trim())) {
            self.observe = o;
        }
        if let Some(n) = get("CU_MCP_SETTLE_MS").and_then(|v| v.trim().parse().ok()) {
            self.settle_ms = n;
        }
        if let Some(n) = get("CU_MCP_SETTLE_QUIET_MS").and_then(|v| v.trim().parse().ok()) {
            self.settle_quiet_ms = n;
        }
        if let Some(n) = get("CU_MCP_SETTLE_REACTION_MS").and_then(|v| v.trim().parse().ok()) {
            self.settle_reaction_ms = n;
        }
        if let Some(v) = get("CU_MCP_SETTLE_ACTIONS") {
            self.settle_actions = !matches!(v.trim(), "0" | "false" | "no" | "off");
        }
        if let Some(n) = get("CU_MCP_TARGET_TIMEOUT_MS").and_then(|v| v.trim().parse().ok()) {
            self.target_timeout_ms = n;
        }
        if let Some(n) = get("CU_MCP_TREE_TOKENS").and_then(|v| v.trim().parse().ok()) {
            self.tree_token_budget = n;
        }
        if let Some(v) = get("CU_MCP_OPEN_URL_SCHEMES") {
            self.open_url_schemes = list(v).into_iter().map(|s| s.to_ascii_lowercase()).collect();
        }
        if let Some(n) = get("CU_MCP_PAGE_SIZE").and_then(|v| v.trim().parse::<u32>().ok()) {
            self.page_size = (n > 0).then_some(n);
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
            ("CU_MCP_OBSERVE", "diff"),
            ("CU_MCP_OPEN_URL_SCHEMES", "HTTPS, file"),
            ("CU_MCP_PAGE_SIZE", "10"),
            ("CU_MCP_SETTLE_ACTIONS", "off"),
            ("CU_MCP_TARGET_TIMEOUT_MS", "750"),
        ];
        let c =
            Config::default().with_vars(|k| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()));
        assert_eq!(c.profile, ToolProfile::Both);
        assert!(c.read_only);
        assert_eq!(c.deny, ["click", "drag"]);
        assert_eq!(c.log_level, None);
        assert_eq!(c.observe, ObserveMode::Diff);
        assert_eq!(c.open_url_schemes, ["https", "file"]);
        assert_eq!(c.page_size, Some(10));
        assert!(!c.settle_actions && Config::default().settle_actions);
        assert_eq!(c.target_timeout_ms, 750);
        let minimal = Config::default().with_vars(|k| (k == "CU_MCP_PROFILE").then(|| "minimal".into()));
        assert_eq!(minimal.profile, ToolProfile::Minimal);
        let c: Config = serde_json::from_str(r#"{"max_dimension": 1024, "image_format": "png"}"#).unwrap();
        assert_eq!((c.max_dimension, c.image_format), (1024, ImageFormat::Png));
        assert_eq!(c.name, "cu-mcp");
    }
}
