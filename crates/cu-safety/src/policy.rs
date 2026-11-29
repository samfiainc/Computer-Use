//! The declarative safety policy: plain data, loadable from TOML or JSON.
//!
//! Every section and field is optional in a policy file; anything left out takes the default
//! documented here. Unknown keys are rejected, so a typo cannot silently disable a rule.
//! Numeric limits use `0` for "unlimited".

use std::path::{Path, PathBuf};

use cu_core::{Error, KeyChord, Rect, Result};
use serde::{Deserialize, Serialize};

/// What the guard is allowed to do. Compile it with [`CompiledPolicy::new`](crate::CompiledPolicy::new)
/// (done for you by [`GuardedBackend`](crate::GuardedBackend)).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    /// Validate, rate-limit and log every action but perform none of them.
    pub dry_run: bool,
    pub actions: ActionToggles,
    pub apps: AppRules,
    pub windows: WindowRules,
    pub regions: RegionRules,
    pub keys: KeyRules,
    pub limits: Limits,
    pub urls: UrlRules,
    pub sensitive: SensitiveRules,
    pub screenshots: ScreenshotRules,
    pub resolution: Resolution,
    pub audit: AuditOptions,
}

/// Coarse on/off switches per kind of action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ActionToggles {
    /// Typing text and pressing keys.
    pub keyboard: bool,
    /// Moving, clicking, dragging and scrolling.
    pub mouse: bool,
    /// Accessibility actions on elements (press, set value, focus).
    pub element: bool,
    /// Launching applications.
    pub launch: bool,
    /// Bringing an application or window to the front.
    pub activate: bool,
    /// Quitting applications. Off by default.
    pub quit: bool,
    /// Opening URLs and files with their default handler (further restricted by [`UrlRules`]).
    pub open: bool,
    /// Capturing the screen.
    pub screenshot: bool,
}

impl Default for ActionToggles {
    fn default() -> Self {
        Self {
            keyboard: true,
            mouse: true,
            element: true,
            launch: true,
            activate: true,
            quit: false,
            open: true,
            screenshot: true,
        }
    }
}

/// Which applications may be targeted. Patterns are case-insensitive globs matched against
/// both the bundle id and the app name, e.g. `com.apple.Terminal`, `com.apple.*`, `Safari`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppRules {
    /// When non-empty, only matching apps may be targeted and everything else — including
    /// points that are over no window at all — is denied.
    pub allow: Vec<String>,
    /// Matching apps are always denied; wins over `allow`.
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WindowRules {
    /// Windows whose title matches are off-limits. A pattern without wildcards matches as a
    /// case-insensitive substring; with `*` or `?` it must match the whole title.
    pub deny_titles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RegionRules {
    /// Rectangles in global points that pointer actions may not touch. A drag may not start,
    /// end, or pass through one.
    pub deny: Vec<Rect>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KeyRules {
    /// Chords that are never sent. A chord is refused when its key matches and it holds *at
    /// least* the listed modifiers, so `cmd+q` also covers `cmd+shift+q` (log out) and
    /// `ctrl+cmd+q` (lock screen). Modifiers held through separate key-down actions count.
    pub deny_chords: Vec<KeyChord>,
    /// Raw virtual keycodes (`raw:NN`) bypass chord matching and can reach keys with no name
    /// (power, eject), so they are refused unless this is set.
    pub allow_raw_keycodes: bool,
}

impl Default for KeyRules {
    fn default() -> Self {
        // Quit / log out / lock, force quit, and empty trash.
        let deny_chords =
            ["cmd+q", "cmd+alt+escape", "cmd+shift+delete"].iter().filter_map(|s| s.parse().ok()).collect();
        Self { deny_chords, allow_raw_keycodes: false }
    }
}

/// Size, rate and session limits. `0` disables a limit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Longest text (in characters) a single type-text or set-value action may carry.
    pub max_text_len: usize,
    /// Sustained action rate (token bucket refill).
    pub actions_per_second: f64,
    /// Bucket size: how many actions may be issued back to back.
    pub burst: u32,
    /// The session ends this many seconds after the guard is created.
    pub max_session_secs: u64,
    /// The session ends after this many actions.
    pub max_actions: u64,
    /// Longest single wait action, in milliseconds.
    pub max_wait_ms: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_text_len: 10_000,
            actions_per_second: 30.0,
            burst: 60,
            max_session_secs: 0,
            max_actions: 0,
            max_wait_ms: 60_000,
        }
    }
}

/// Restrictions on [`AppControl::open`](cu_core::AppControl::open) targets.
///
/// A target with no scheme is a file path and is treated as scheme `file`. Domain rules apply
/// to targets that have a host; a literal domain also covers its subdomains (`example.com`
/// matches `www.example.com`), and globs such as `*.corp.example` are accepted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UrlRules {
    /// When non-empty, only these schemes may be opened. Default: `http`, `https`.
    pub allow_schemes: Vec<String>,
    pub deny_schemes: Vec<String>,
    /// When non-empty, a URL with a host must match one of these.
    pub allow_domains: Vec<String>,
    pub deny_domains: Vec<String>,
}

impl Default for UrlRules {
    fn default() -> Self {
        Self {
            allow_schemes: vec!["http".into(), "https".into()],
            deny_schemes: Vec::new(),
            allow_domains: Vec::new(),
            deny_domains: Vec::new(),
        }
    }
}

/// What to do when an action lands in a sensitive context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveMode {
    /// Detection off.
    Allow,
    /// Ask the [`Confirmer`](crate::Confirmer); the default confirmer refuses.
    #[default]
    Confirm,
    /// Always refuse.
    Deny,
}

/// The sensitive-context detector: password fields, password managers, privacy settings and
/// windows whose title looks like banking or authentication.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SensitiveRules {
    pub mode: SensitiveMode,
    /// Treat keyboard input while a secure text field has focus, and element actions on one, as
    /// sensitive. Costs one focused-element query per keyboard action.
    pub secure_text_fields: bool,
    /// Apps that are sensitive as a whole (bundle id / name globs).
    pub apps: Vec<String>,
    /// The system settings app(s); only the panes below are sensitive.
    pub settings_apps: Vec<String>,
    /// Settings window titles (pane names) that are sensitive. Substring match unless the
    /// pattern has wildcards.
    pub settings_panes: Vec<String>,
    /// Window-title keywords that are sensitive in any app. Substring match unless the pattern
    /// has wildcards.
    pub titles: Vec<String>,
}

impl Default for SensitiveRules {
    fn default() -> Self {
        let list = |items: &[&str]| items.iter().map(|s| s.to_string()).collect();
        Self {
            mode: SensitiveMode::Confirm,
            secure_text_fields: true,
            apps: list(&[
                "com.apple.keychainaccess",
                "Keychain Access",
                "com.apple.Passwords",
                "com.apple.SecurityAgent",
                "SecurityAgent",
                "com.apple.LocalAuthentication.UIAgent",
                "coreautha",
                "com.1password.*",
                "com.agilebits.onepassword*",
                "com.bitwarden.desktop",
                "com.lastpass.*",
                "com.dashlane.*",
            ]),
            settings_apps: list(&["com.apple.systempreferences", "System Settings", "System Preferences"]),
            settings_panes: list(&[
                "Privacy",
                "Security",
                "Passwords",
                "Touch ID",
                "Login Password",
                "Users & Groups",
                "Sharing",
                "Apple Account",
                "Apple ID",
                "Wallet",
                "Internet Accounts",
                "Profiles",
            ]),
            titles: list(&[
                "bank",
                "paypal",
                "venmo",
                "brokerage",
                "wire transfer",
                "payment",
                "checkout",
                "credit card",
                "password",
                "passkey",
                "sign in",
                "log in",
                "login",
                "two-factor",
                "verification code",
                "keychain",
                "private key",
                "recovery phrase",
                "seed phrase",
            ]),
        }
    }
}

/// What the guarded [`ScreenCapture`](cu_core::ScreenCapture) blacks out before a frame
/// reaches the frontend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScreenshotRules {
    /// Black out windows the app / title rules deny (and, with an allow list, every window
    /// that is not allowed).
    pub redact_denied_windows: bool,
    /// Also black out windows the sensitive-context detector flags.
    pub redact_sensitive_windows: bool,
    /// Black out secure text fields of the frontmost app (walks its accessibility tree on
    /// every capture).
    pub redact_secure_fields: bool,
    /// Black out the off-limits regions of [`RegionRules`].
    pub redact_denied_regions: bool,
    /// Assume normal-layer windows are opaque, so a denied window is only blacked out where no
    /// permitted window covers it. Turn off to black out the full bounds of denied windows
    /// regardless of stacking (safer when translucent windows are in use).
    pub assume_opaque_windows: bool,
}

impl Default for ScreenshotRules {
    fn default() -> Self {
        Self {
            redact_denied_windows: true,
            redact_sensitive_windows: false,
            redact_secure_fields: false,
            redact_denied_regions: false,
            assume_opaque_windows: true,
        }
    }
}

/// How action targets are resolved.
///
/// Deciding which app a click or keystroke lands in needs the window and app lists, which on a
/// real Mac cost on the order of a millisecond to fetch. They are cached briefly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Resolution {
    /// How long a window / app list may be reused, in milliseconds. `0` re-queries for every
    /// action.
    pub cache_ms: u32,
    /// Also drop the cache after every action that can change focus or window stacking
    /// (clicks, key presses, element actions, app control), so the next action sees the
    /// result. Turning this off trades accuracy within `cache_ms` for speed.
    pub invalidate_on_action: bool,
}

impl Default for Resolution {
    fn default() -> Self {
        Self { cache_ms: 100, invalidate_on_action: true }
    }
}

/// Audit log settings. See [`AuditLog`](crate::AuditLog).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuditOptions {
    /// Where to append the JSONL log. `None` disables logging unless a log is attached in code.
    pub path: Option<PathBuf>,
    /// Record only the length and a keyed hash of typed text and set values.
    pub redact_text: bool,
    /// Strip the query string and fragment from logged URLs.
    pub redact_urls: bool,
    /// Record window titles. Turn off if document names are confidential.
    pub log_window_titles: bool,
    /// Rotate once the file would exceed this many bytes (`0` = never).
    pub max_bytes: u64,
    /// How many rotated files (`log.1`, `log.2`, ...) to keep.
    pub max_files: u32,
    /// Refuse further actions if a record cannot be written.
    pub required: bool,
    /// `0` (the default) writes every record to the file immediately, one `write` call each.
    /// A positive value batches records of *performed* actions in memory until this many
    /// bytes are pending, trading durability on a crash for speed; refusals and aborts are
    /// always written at once, together with everything pending.
    pub buffer_bytes: usize,
}

impl Default for AuditOptions {
    fn default() -> Self {
        Self {
            path: None,
            redact_text: true,
            redact_urls: true,
            log_window_titles: true,
            max_bytes: 16 * 1024 * 1024,
            max_files: 5,
            required: true,
            buffer_bytes: 0,
        }
    }
}

impl Policy {
    /// A policy with every rule, limit and detector switched off. Useful as a base for tests
    /// and for measuring overhead; not a sensible production default.
    pub fn permissive() -> Self {
        Self {
            dry_run: false,
            actions: ActionToggles { quit: true, ..ActionToggles::default() },
            apps: AppRules::default(),
            windows: WindowRules::default(),
            regions: RegionRules::default(),
            keys: KeyRules { deny_chords: Vec::new(), allow_raw_keycodes: true },
            limits: Limits {
                max_text_len: 0,
                actions_per_second: 0.0,
                burst: 0,
                max_session_secs: 0,
                max_actions: 0,
                max_wait_ms: 0,
            },
            urls: UrlRules { allow_schemes: Vec::new(), ..UrlRules::default() },
            sensitive: SensitiveRules { mode: SensitiveMode::Allow, ..SensitiveRules::default() },
            screenshots: ScreenshotRules { redact_denied_windows: false, ..ScreenshotRules::default() },
            resolution: Resolution::default(),
            audit: AuditOptions::default(),
        }
    }

    pub fn from_json_str(json: &str) -> Result<Self> {
        serde_json::from_str(json).map_err(|e| Error::InvalidArgument(format!("invalid policy JSON: {e}")))
    }

    #[cfg(feature = "toml")]
    pub fn from_toml_str(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(|e| Error::InvalidArgument(format!("invalid policy TOML: {e}")))
    }

    /// Load a policy file, choosing the format by extension (`.json`, otherwise TOML).
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)?;
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) {
            return Self::from_json_str(&text);
        }
        #[cfg(feature = "toml")]
        {
            Self::from_toml_str(&text)
        }
        #[cfg(not(feature = "toml"))]
        {
            Err(Error::Unsupported(format!(
                "{}: TOML policies need the `toml` feature of cu-safety",
                path.display()
            )))
        }
    }

    pub fn to_json_string(&self) -> Result<String> {
        serde_json::to_string_pretty(self).map_err(|e| Error::other(format!("cannot serialize policy: {e}")))
    }

    #[cfg(feature = "toml")]
    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| Error::other(format!("cannot serialize policy: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_conservative() {
        let p = Policy::default();
        assert!(!p.actions.quit);
        assert!(!p.keys.allow_raw_keycodes);
        assert_eq!(p.keys.deny_chords.len(), 3);
        assert_eq!(p.sensitive.mode, SensitiveMode::Confirm);
        assert_eq!(p.urls.allow_schemes, ["http", "https"]);
        assert!(p.audit.redact_text);
        assert!(!p.dry_run);
    }

    #[test]
    fn json_round_trip_and_partial() {
        let p = Policy::default();
        let json = p.to_json_string().unwrap();
        assert_eq!(Policy::from_json_str(&json).unwrap(), p);

        let p = Policy::from_json_str(
            r#"{"apps": {"deny": ["com.apple.Terminal"]}, "keys": {"deny_chords": ["cmd+w"]},
                "regions": {"deny": [{"x": 0, "y": 0, "width": 1280, "height": 24}]}}"#,
        )
        .unwrap();
        assert_eq!(p.apps.deny, ["com.apple.Terminal"]);
        assert_eq!(p.keys.deny_chords, ["cmd+w".parse::<KeyChord>().unwrap()]);
        assert_eq!(p.regions.deny[0].height, 24.0);
        // Untouched sections keep their defaults.
        assert_eq!(p.limits, Limits::default());
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let err = Policy::from_json_str(r#"{"apps": {"denny": ["x"]}}"#).unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)), "{err}");
        assert!(Policy::from_json_str(r#"{"dryrun": true}"#).is_err());
        assert!(Policy::from_json_str(r#"{"keys": {"deny_chords": ["hyper+x"]}}"#).is_err());
    }

    /// The example in the crate documentation must stay a valid policy.
    #[cfg(feature = "toml")]
    #[test]
    fn documented_example_parses() {
        let docs = include_str!("lib.rs");
        let start = docs.find("//! ```toml").expect("toml example in crate docs");
        let example: String = docs[start..]
            .lines()
            .skip(1)
            .take_while(|line| !line.starts_with("//! ```"))
            .map(|line| line.trim_start_matches("//!").strip_prefix(' ').unwrap_or("").to_string() + "\n")
            .collect();
        let p = Policy::from_toml_str(&example).unwrap();
        assert_eq!(p.apps.deny.len(), 3);
        assert_eq!(p.keys.deny_chords.len(), 4);
        assert_eq!(p.regions.deny[0].height, 30.0);
        assert_eq!(p.limits.max_session_secs, 1800);
        assert_eq!(p.sensitive.mode, SensitiveMode::Confirm);
        assert!(p.audit.path.is_some());
        crate::CompiledPolicy::new(p).unwrap();
    }

    #[cfg(feature = "toml")]
    #[test]
    fn toml_round_trip_and_load() {
        let text = r#"
            dry_run = true

            [actions]
            quit = true
            open = false

            [apps]
            allow = ["com.apple.Safari", "com.apple.TextEdit"]
            deny = ["com.apple.Terminal"]

            [windows]
            deny_titles = ["Private"]

            [[regions.deny]]
            x = 0.0
            y = 0.0
            width = 100.0
            height = 50.0

            [keys]
            deny_chords = ["cmd+q", "cmd+w"]

            [limits]
            actions_per_second = 5.0
            burst = 10
            max_actions = 500

            [urls]
            allow_schemes = ["https"]
            deny_domains = ["evil.example"]

            [sensitive]
            mode = "deny"

            [audit]
            path = "/tmp/cu-audit.jsonl"
            max_bytes = 4096
        "#;
        let p = Policy::from_toml_str(text).unwrap();
        assert!(p.dry_run && p.actions.quit && !p.actions.open && p.actions.mouse);
        assert_eq!(p.apps.allow.len(), 2);
        assert_eq!(p.regions.deny, [Rect::new(0.0, 0.0, 100.0, 50.0)]);
        assert_eq!(p.limits.burst, 10);
        assert_eq!(p.limits.max_text_len, 10_000);
        assert_eq!(p.sensitive.mode, SensitiveMode::Deny);
        assert_eq!(p.audit.path.as_deref(), Some(Path::new("/tmp/cu-audit.jsonl")));
        assert_eq!(Policy::from_toml_str(&p.to_toml_string().unwrap()).unwrap(), p);
        assert!(Policy::from_toml_str("[apps]\nallows = []").is_err());

        let dir = crate::test_util::temp_dir("policy-load");
        let toml_path = dir.join("policy.toml");
        std::fs::write(&toml_path, text).unwrap();
        assert_eq!(Policy::load(&toml_path).unwrap(), p);
        let json_path = dir.join("policy.json");
        std::fs::write(&json_path, p.to_json_string().unwrap()).unwrap();
        assert_eq!(Policy::load(&json_path).unwrap(), p);
        assert!(matches!(Policy::load(dir.join("missing.toml")), Err(Error::Io(_))));
    }
}
