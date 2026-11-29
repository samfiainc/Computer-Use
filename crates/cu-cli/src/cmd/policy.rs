//! Safety policies: presets by name, the terminal confirmer, and `policy lint|show|presets`.

use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::path::Path;

use cu_core::{Error, Result};
use cu_safety::{ConfirmRequest, Confirmer, Lint, LintLevel, Policy};
use serde_json::{json, Value};

use crate::args::Parsed;
use crate::output::Out;

/// The presets `--policy` accepts by name, with what they do.
pub const PRESETS: &[(&str, &str)] = &[
    ("read-only", "observe but never act: no input, element actions, launches or opens"),
    (
        "single-app:<bundle id or name>",
        "confine reading and acting to one app; other windows are blacked out",
    ),
    ("browser-only", "confine the agent to the common web browsers and http(s) URLs"),
    ("supervised", "default rules plus a y/N prompt on the terminal for every consequential action"),
];

/// A preset by name, or `None` when `spec` is not a preset name.
pub fn preset(spec: &str) -> Option<Result<Policy>> {
    Some(Ok(match spec {
        "read-only" | "read_only" | "readonly" => Policy::read_only(),
        "browser-only" | "browser_only" => Policy::browser_only(),
        "supervised" => Policy::supervised(),
        _ => {
            let app = spec.strip_prefix("single-app:").or_else(|| spec.strip_prefix("single_app:"))?;
            if app.trim().is_empty() {
                return Some(Err(Error::InvalidArgument(
                    "--policy single-app:<bundle id or name> needs an app".into(),
                )));
            }
            Policy::single_app(app.trim())
        }
    }))
}

/// Resolve `--policy`: a preset name, else a TOML or JSON file. A file that happens to be
/// called like a preset is reached with a path (`./supervised`).
pub fn load(spec: &Path) -> Result<Policy> {
    if let Some(policy) = spec.to_str().and_then(preset) {
        return policy;
    }
    Policy::load(spec)
}

/// Whether `--policy` names a preset rather than a file.
pub fn is_preset(spec: &Path) -> bool {
    spec.to_str().and_then(preset).is_some()
}

/// Asks on the controlling terminal before an action the policy wants confirmed.
///
/// It refuses without asking when stdin is not a terminal: a script, a pipe or an agent
/// harness has nobody to ask, and "needs confirmation" must then mean "blocked". The prompt
/// itself goes through `/dev/tty`, so it works while stdin carries a session's steps and
/// while stdout carries JSON.
#[derive(Debug, Clone, Copy)]
pub struct TtyConfirmer;

impl Confirmer for TtyConfirmer {
    fn confirm(&self, request: &ConfirmRequest<'_>) -> bool {
        if !std::io::stdin().is_terminal() {
            return false;
        }
        ask(request).unwrap_or(false)
    }
}

fn describe(request: &ConfirmRequest<'_>) -> String {
    let t = &request.target;
    let mut target = String::new();
    if let Some(app) = t.app_name.or(t.bundle_id) {
        target.push_str(&format!(" in {app}"));
    }
    if let Some(title) = t.window_title.filter(|s| !s.is_empty()) {
        target.push_str(&format!(" (window {title:?})"));
    }
    if let Some(role) = t.element_role {
        target.push_str(&format!(" on {role}"));
    }
    format!("cu: confirm {:?}{target}\n    reason: {}\n    allow? [y/N] ", request.op, request.reason)
}

#[cfg(unix)]
fn ask(request: &ConfirmRequest<'_>) -> std::io::Result<bool> {
    let mut tty = std::fs::OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    tty.write_all(describe(request).as_bytes())?;
    tty.flush()?;
    let mut answer = String::new();
    BufReader::new(tty).read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

#[cfg(not(unix))]
fn ask(request: &ConfirmRequest<'_>) -> std::io::Result<bool> {
    let mut err = std::io::stderr().lock();
    err.write_all(describe(request).as_bytes())?;
    err.flush()?;
    let mut answer = String::new();
    BufReader::new(std::io::stdin()).read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

fn level(l: LintLevel) -> &'static str {
    match l {
        LintLevel::Info => "info",
        LintLevel::Warning => "warning",
        LintLevel::Danger => "danger",
    }
}

fn lint_value(l: &Lint) -> Value {
    json!({ "level": level(l.level), "field": l.field, "message": l.message })
}

/// `policy lint FILE|PRESET`, `policy show FILE|PRESET`, `policy presets`.
pub fn policy(p: &Parsed) -> Result<Out> {
    let spec = || {
        p.pos
            .get(1)
            .map(Path::new)
            .ok_or_else(|| Error::InvalidArgument(format!("usage: cu policy {} FILE|PRESET", p.arg(0))))
    };
    match p.arg(0) {
        "lint" | "check" => {
            let spec = spec()?;
            let policy = load(spec)?;
            // Compiling catches what parsing cannot: bad globs, chords and regions.
            cu_safety::CompiledPolicy::new(policy.clone())?;
            let lints = policy.lint();
            let count = |l: LintLevel| lints.iter().filter(|x| x.level == l).count();
            let (dangers, warnings) = (count(LintLevel::Danger), count(LintLevel::Warning));
            let value = json!({
                "policy": spec,
                "lints": lints.iter().map(lint_value).collect::<Vec<_>>(),
                "dangers": dangers,
                "warnings": warnings,
                "infos": count(LintLevel::Info),
            });
            let mut lines: Vec<String> = lints.iter().map(Lint::to_string).collect();
            lines.push(if lints.is_empty() {
                format!("{}: nothing stood out", spec.display())
            } else {
                format!("{}: {dangers} danger(s), {warnings} warning(s)", spec.display())
            });
            // Dangers fail the lint (exit 7), and so do warnings under --strict, so a CI job
            // can gate on it; the findings are the error message.
            if dangers > 0 || (p.has("strict") && warnings > 0) {
                return Err(Error::Blocked(format!("policy lint failed\n{}", lines.join("\n"))));
            }
            Ok(Out::new(value, lines.join("\n")))
        }
        "show" | "print" => {
            let policy = load(spec()?)?;
            let text = policy.to_json_string()?;
            let value: Value = serde_json::from_str(&text).map_err(|e| Error::other(e.to_string()))?;
            let pretty = serde_json::to_string_pretty(&value).map_err(|e| Error::other(e.to_string()))?;
            Ok(Out::new(value, pretty))
        }
        "presets" | "list" => {
            let width = PRESETS.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
            let text = PRESETS.iter().map(|(n, d)| format!("{n:width$}  {d}")).collect::<Vec<_>>().join("\n");
            let value = json!({ "presets": PRESETS.iter().map(|(n, d)| json!({ "name": n, "description": d })).collect::<Vec<_>>() });
            Ok(Out::new(value, text))
        }
        other => {
            Err(Error::InvalidArgument(format!("unknown policy action {other:?} (lint, show, presets)")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_by_name() {
        assert_eq!(preset("read-only").unwrap().unwrap(), Policy::read_only());
        assert_eq!(preset("supervised").unwrap().unwrap(), Policy::supervised());
        assert_eq!(preset("browser-only").unwrap().unwrap(), Policy::browser_only());
        assert_eq!(
            preset("single-app:com.apple.Notes").unwrap().unwrap(),
            Policy::single_app("com.apple.Notes")
        );
        assert!(preset("single-app:").unwrap().is_err());
        assert!(preset("policy.toml").is_none());
        assert!(preset("./supervised").is_none());
        assert!(is_preset(Path::new("read-only")) && !is_preset(Path::new("p.json")));
    }
}
