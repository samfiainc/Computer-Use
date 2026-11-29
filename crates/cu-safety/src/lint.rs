//! A policy linter: configurations that defeat themselves or leave a door open.
//!
//! [`Policy::lint`] never changes what a policy means; it points out what a reviewer of the
//! policy file would want to know. Frontends should print the warnings when a policy is
//! loaded.

use std::fmt;

use crate::keys::canonical_key;
use crate::policy::{Policy, SensitiveMode};

/// How much a [`Lint`] matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LintLevel {
    /// Worth knowing; often intended.
    Info,
    /// Probably a mistake, or a rule that does not do what it looks like.
    Warning,
    /// Leaves a real path to harm open.
    Danger,
}

/// One finding of [`Policy::lint`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lint {
    pub level: LintLevel,
    /// The policy key concerned, e.g. `apps.allow`.
    pub field: &'static str,
    pub message: String,
}

impl fmt::Display for Lint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let level = match self.level {
            LintLevel::Info => "info",
            LintLevel::Warning => "warning",
            LintLevel::Danger => "danger",
        };
        write!(f, "{level}: {}: {}", self.field, self.message)
    }
}

fn is_wildcard_all(pattern: &str) -> bool {
    let p = pattern.trim();
    !p.is_empty() && p.chars().all(|c| c == '*')
}

impl Policy {
    /// Check the policy for self-defeating or dangerous settings, most severe first. An empty
    /// list means nothing stood out, not that the policy is safe for every purpose.
    pub fn lint(&self) -> Vec<Lint> {
        let mut out = Vec::new();
        let mut add = |level, field, message: String| out.push(Lint { level, field, message });
        use LintLevel::{Danger, Info, Warning};

        // Apps.
        if self.apps.allow.iter().any(|p| is_wildcard_all(p)) {
            add(
                Warning,
                "apps.allow",
                "contains \"*\", which allows every app: the allow list does nothing".into(),
            );
        }
        if self.apps.deny.iter().any(|p| is_wildcard_all(p)) {
            add(
                Warning,
                "apps.deny",
                "contains \"*\", which denies every app: no pointer or keyboard action can succeed".into(),
            );
        }
        for p in &self.apps.allow {
            if self.apps.deny.iter().any(|d| d.trim().eq_ignore_ascii_case(p.trim())) {
                add(Warning, "apps.allow", format!("{p:?} is also denied; deny wins, so it is unusable"));
            }
        }
        for (field, list) in [("apps.allow", &self.apps.allow), ("apps.deny", &self.apps.deny)] {
            for p in list.iter().filter(|p| p.contains('/')) {
                add(
                    Warning,
                    field,
                    format!("{p:?} looks like a path; app patterns match bundle ids and names, so it never matches a running app"),
                );
            }
        }
        if !self.apps.allow.is_empty() && self.actions.open {
            add(
                Warning,
                "actions.open",
                "open is on with an app allow list: URLs and files open in their default app, which the allow list does not cover".into(),
            );
        }
        if self.keys.deny_launchers == Some(false) && !self.apps.allow.is_empty() {
            add(
                Danger,
                "keys.deny_launchers",
                "off with an app allow list: Spotlight and the app switcher reach apps outside the list"
                    .into(),
            );
        }

        // Keys.
        if !self.keys.deny_system_shortcuts {
            add(Warning, "keys.deny_system_shortcuts", "off: lock screen, log out, force quit and screenshot-to-clipboard shortcuts are allowed unless listed".into());
        }
        if self.keys.allow_raw_keycodes {
            add(
                Warning,
                "keys.allow_raw_keycodes",
                "raw keycodes reach keys with no name (power, eject) and the media keys".into(),
            );
        }
        if self.keys.allow_text_control_chars {
            add(
                Warning,
                "keys.allow_text_control_chars",
                "typed text may carry escape, backspace and bidi overrides".into(),
            );
        }
        if !self.keys.deny_non_ascii_shortcuts {
            add(
                Info,
                "keys.deny_non_ascii_shortcuts",
                "off: on non-Latin layouts cmd+<letter> shortcuts can be reached by other characters".into(),
            );
        }
        for chord in &self.keys.deny_chords {
            if canonical_key(chord.key).is_modifier() {
                add(Warning, "keys.deny_chords", format!("{chord} is a modifier key alone; modifier presses are always allowed, so it never matches"));
            }
        }

        // URLs.
        let schemes = &self.urls.allow_schemes;
        if self.actions.open && schemes.is_empty() {
            add(
                if self.urls.deny_risky_schemes { Warning } else { Danger },
                "urls.allow_schemes",
                "empty: every URL scheme can be opened, including app-specific ones".into(),
            );
        }
        if !self.urls.deny_risky_schemes {
            add(
                Danger,
                "urls.deny_risky_schemes",
                "off: javascript:, file:, smb:, x-man-page: and similar schemes are not refused".into(),
            );
        }
        for scheme in schemes {
            let s = scheme.trim().to_ascii_lowercase();
            if matches!(s.as_str(), "javascript" | "vbscript" | "data") {
                add(
                    Danger,
                    "urls.allow_schemes",
                    format!("{scheme:?} lets the agent run script or render arbitrary content"),
                );
            } else if s == "file" {
                add(Warning, "urls.allow_schemes", "\"file\" lets the agent open local files; deny_file_types and the executable check are all that stand in the way".into());
            }
            if s.contains(':') || s.contains('/') {
                add(
                    Warning,
                    "urls.allow_schemes",
                    format!("{scheme:?} should be a bare scheme name such as \"https\""),
                );
            }
        }
        if self.urls.allow_executable_files {
            add(Danger, "urls.allow_executable_files", "opening an executable file runs it".into());
        }
        if self
            .urls
            .deny_file_types
            .iter()
            .all(|t| !t.trim().trim_start_matches('.').eq_ignore_ascii_case("app"))
            && schemes.iter().any(|s| s.eq_ignore_ascii_case("file"))
        {
            add(Warning, "urls.deny_file_types", "does not include \"app\": opening an app bundle launches it outside the launch rules' wording".into());
        }
        for (field, list) in
            [("urls.allow_domains", &self.urls.allow_domains), ("urls.deny_domains", &self.urls.deny_domains)]
        {
            for d in list.iter().filter(|d| d.contains("://") || d.contains('/')) {
                add(
                    Warning,
                    field,
                    format!("{d:?} should be a host name; with a scheme or path it never matches"),
                );
            }
        }
        if !self.urls.deny_idn && !self.urls.deny_domains.is_empty() {
            add(
                Warning,
                "urls.deny_idn",
                "off with a domain deny list: look-alike international domains slip past it".into(),
            );
        }

        // Sensitive contexts, terminals, elements.
        if self.sensitive.mode == SensitiveMode::Allow {
            add(
                Danger,
                "sensitive.mode",
                "\"allow\": password fields, password managers and privacy settings get no extra protection"
                    .into(),
            );
        } else if !self.sensitive.secure_text_fields {
            add(
                Warning,
                "sensitive.secure_text_fields",
                "off: typing into password fields is not detected".into(),
            );
        }
        if self.terminals.mode == SensitiveMode::Allow {
            add(
                Danger,
                "terminals.mode",
                "\"allow\": keystrokes into terminals and script editors run as code without confirmation"
                    .into(),
            );
        }
        if self.elements.deny_titles.is_empty() {
            add(
                Warning,
                "elements.deny_titles",
                "empty: Quit / Log Out / Shut Down menu items can be pressed, bypassing denied chords".into(),
            );
        }
        if !self.reads.sensitive && self.sensitive.mode != SensitiveMode::Allow {
            add(
                Warning,
                "reads.sensitive",
                "off: the accessibility tree of password managers and banking windows can be read freely"
                    .into(),
            );
        }

        // Limits.
        let l = &self.limits;
        if l.actions_per_second == 0.0 && l.max_actions == 0 && l.max_session_secs == 0 {
            add(
                Warning,
                "limits",
                "no rate, action or session limit: a runaway loop is bounded only by the kill switch".into(),
            );
        }
        if l.max_text_len == 0 {
            add(
                Info,
                "limits.max_text_len",
                "unlimited: one type-text action can be arbitrarily long".into(),
            );
        }
        if l.actions_per_second > 0.0 && l.burst == 0 {
            add(Info, "limits.burst", "0 is treated as 1: actions can only be issued one at a time".into());
        }

        // Regions and resolution.
        for r in &self.regions.deny {
            if r.is_empty() {
                add(
                    Warning,
                    "regions.deny",
                    format!("{}x{} at ({}, {}) has no area and blocks nothing", r.width, r.height, r.x, r.y),
                );
            }
        }
        let has_target_rules =
            !self.apps.allow.is_empty() || !self.apps.deny.is_empty() || !self.windows.deny_titles.is_empty();
        if has_target_rules && !self.screenshots.redact_denied_windows {
            add(
                Warning,
                "screenshots.redact_denied_windows",
                "off: denied apps' windows are visible in screenshots".into(),
            );
        }
        if !self.resolution.revalidate {
            add(
                Warning,
                "resolution.revalidate",
                "off: an app that comes to the front between the check and the event receives the input"
                    .into(),
            );
        }
        if self.resolution.cache_ms > 1000 && !self.resolution.invalidate_on_action {
            add(
                Warning,
                "resolution.cache_ms",
                "over a second with invalidate_on_action off: targets are judged from a stale window list"
                    .into(),
            );
        }

        // Audit.
        let a = &self.audit;
        if a.path.is_none() {
            add(Info, "audit.path", "no audit log configured (one may still be attached in code)".into());
        } else {
            if !a.required {
                add(
                    Warning,
                    "audit.required",
                    "off: actions continue silently when the log cannot be written".into(),
                );
            }
            if !a.redact_text {
                add(
                    Warning,
                    "audit.redact_text",
                    "off: typed text, passwords included, is written to the log".into(),
                );
            }
            if !a.detect_tampering {
                add(
                    Info,
                    "audit.detect_tampering",
                    "off: a deleted or replaced log file goes unnoticed".into(),
                );
            }
        }

        if self.actions.quit {
            add(Info, "actions.quit", "on: the agent can quit apps (unsaved work may be lost)".into());
        }
        if self.dry_run {
            add(Info, "dry_run", "on: nothing will be performed".into());
        }
        out.sort_by_key(|lint| std::cmp::Reverse(lint.level));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(policy: &Policy, level: LintLevel) -> Vec<&'static str> {
        policy.lint().into_iter().filter(|l| l.level == level).map(|l| l.field).collect()
    }

    #[test]
    fn default_has_no_dangers_and_permissive_has_many() {
        assert!(fields(&Policy::default(), LintLevel::Danger).is_empty(), "{:?}", Policy::default().lint());
        let dangers = fields(&Policy::permissive(), LintLevel::Danger);
        for field in
            ["sensitive.mode", "terminals.mode", "urls.deny_risky_schemes", "urls.allow_executable_files"]
        {
            assert!(dangers.contains(&field), "{field} missing from {dangers:?}");
        }
        // Most severe first.
        let lints = Policy::permissive().lint();
        assert!(lints.windows(2).all(|w| w[0].level >= w[1].level));
    }

    #[test]
    fn presets_lint_clean_of_dangers() {
        for policy in [
            Policy::read_only(),
            Policy::single_app("com.apple.TextEdit"),
            Policy::browser_only(),
            Policy::supervised(),
        ] {
            assert!(fields(&policy, LintLevel::Danger).is_empty(), "{:?}", policy.lint());
        }
        // A browser allow list keeps `open` on, and says so.
        assert!(fields(&Policy::browser_only(), LintLevel::Warning).contains(&"actions.open"));
        assert!(!fields(&Policy::single_app("x"), LintLevel::Warning).contains(&"actions.open"));
    }

    #[test]
    fn self_defeating_settings_are_flagged() {
        let mut p = Policy::default();
        p.apps.allow = vec!["*".into(), "com.apple.Safari".into()];
        p.apps.deny = vec!["com.apple.safari".into(), "/Applications/Terminal.app".into()];
        p.keys.deny_chords.push("cmd".parse().unwrap());
        p.keys.deny_launchers = Some(false);
        p.urls.allow_domains = vec!["https://example.com".into()];
        p.urls.allow_schemes = vec!["https".into(), "javascript".into()];
        p.regions.deny = vec![cu_core::Rect::new(0.0, 0.0, 0.0, 10.0)];
        p.audit.path = Some("/tmp/x.jsonl".into());
        p.audit.required = false;
        p.audit.redact_text = false;
        let lints = p.lint();
        let text: Vec<String> = lints.iter().map(|l| l.to_string()).collect();
        for needle in [
            "apps.allow: contains \"*\"",
            "\"com.apple.Safari\" is also denied",
            "looks like a path",
            "keys.deny_chords: cmd is a modifier key alone",
            "danger: keys.deny_launchers",
            "urls.allow_domains: \"https://example.com\" should be a host name",
            "danger: urls.allow_schemes: \"javascript\"",
            "regions.deny: 0x10",
            "audit.required",
            "audit.redact_text",
            "actions.open",
        ] {
            assert!(text.iter().any(|t| t.contains(needle)), "{needle:?} not in {text:#?}");
        }
    }
}
