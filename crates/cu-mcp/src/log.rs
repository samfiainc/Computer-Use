//! Structured logging to stderr (stdout carries the protocol on the stdio transport).
//!
//! Each record is one JSON object per line: `{"ts":…,"level":"info","event":"…",…fields}`.

use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Syslog severities, as used by MCP's logging utility. Ordered from least to most severe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Notice,
    Warning,
    Error,
    Critical,
    Alert,
    Emergency,
}

impl LogLevel {
    pub fn parse(s: &str) -> Option<LogLevel> {
        Some(match s.to_ascii_lowercase().as_str() {
            "debug" | "trace" => LogLevel::Debug,
            "info" => LogLevel::Info,
            "notice" => LogLevel::Notice,
            "warning" | "warn" => LogLevel::Warning,
            "error" => LogLevel::Error,
            "critical" => LogLevel::Critical,
            "alert" => LogLevel::Alert,
            "emergency" => LogLevel::Emergency,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Debug => "debug",
            LogLevel::Info => "info",
            LogLevel::Notice => "notice",
            LogLevel::Warning => "warning",
            LogLevel::Error => "error",
            LogLevel::Critical => "critical",
            LogLevel::Alert => "alert",
            LogLevel::Emergency => "emergency",
        }
    }
}

/// A stderr logger with a minimum level. `None` disables logging entirely.
#[derive(Debug, Clone, Copy)]
pub struct Logger {
    min: Option<LogLevel>,
}

impl Logger {
    pub fn new(min: Option<LogLevel>) -> Self {
        Self { min }
    }

    #[inline]
    pub fn enabled(&self, level: LogLevel) -> bool {
        self.min.is_some_and(|m| level >= m)
    }

    /// Write one record. `fields` should be a JSON object; other values go under `"data"`.
    pub fn log(&self, level: LogLevel, event: &str, fields: Value) {
        if !self.enabled(level) {
            return;
        }
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        let mut rec = Map::new();
        rec.insert("ts".into(), (((ts * 1000.0).round()) / 1000.0).into());
        rec.insert("level".into(), level.as_str().into());
        rec.insert("target".into(), "cu-mcp".into());
        rec.insert("event".into(), event.into());
        match fields {
            Value::Object(m) => rec.extend(m),
            Value::Null => {}
            other => {
                rec.insert("data".into(), other);
            }
        }
        let mut line = Value::Object(rec).to_string();
        line.push('\n');
        // Logging must never take the server down.
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }
}
