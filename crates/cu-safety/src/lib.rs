//! Guardrails for handing a model control of a Mac.
//!
//! Everything here wraps the `cu-core` backend traits, so any frontend gets the protection by
//! wrapping its [`Backend`](cu_core::Backend) once:
//!
//! ```
//! use cu_core::mock::MockComputer;
//! use cu_safety::{GuardedBackend, Policy};
//!
//! let real = MockComputer::new().backend(); // the platform backend in production
//! let guard = GuardedBackend::new(real, Policy::default()).unwrap();
//! let backend = guard.backend(); // hand this to the MCP server, CLI, daemon, ...
//! let kill_switch = guard.abort_handle(); // and this to whatever lets the human stop it
//! # let _ = (backend, kill_switch);
//! ```
//!
//! # What is enforced
//!
//! * **[`Policy`]** — plain serde data, loadable from TOML or JSON: per-kind action toggles,
//!   app allow / deny lists (globs over bundle id and name), window-title deny patterns,
//!   off-limits screen regions, denied key chords (matched in every spelling, plus built-in
//!   system shortcuts and, under allow lists, launchers), text / rate / session / count
//!   limits, URL scheme / domain / file-type rules for `open`, a sensitive-context detector
//!   (password fields, password managers, privacy panes of System Settings, banking-looking
//!   window titles), terminal-style apps where typing is code execution, element-title rules
//!   for menu items such as *Quit* and *Log Out*, rules for reads, and classes of action that
//!   always need confirmation. Presets: [`Policy::single_app`], [`Policy::browser_only`],
//!   [`Policy::read_only`], [`Policy::supervised`]. [`Policy::lint`] flags settings that
//!   defeat themselves or leave a door open.
//! * **[`GuardedBackend`]** — resolves what each action targets (point → window → app,
//!   keyboard → frontmost app and focused element, element → owning app via the backend's
//!   `element_pid` or geometry), evaluates the policy to a [`Decision`] (allow / confirm /
//!   deny), asks the pluggable [`Confirmer`] when needed (the default refuses), re-validates
//!   the target right before delivery when the decision came from a cached window list, and
//!   returns `Error::Blocked` with the reason otherwise. In dry-run mode everything is
//!   validated and logged but nothing is performed.
//! * **[`AbortHandle`]** — the kill switch: once tripped, every action fails fast with
//!   `Error::Cancelled`, long drags, waits and typing stop mid-way, and held buttons and keys
//!   are released (including through `InputDriver::release_all`). With the `watch` feature,
//!   `KillSwitchWatcher` trips it when the user presses Escape or takes the mouse.
//! * **[`AuditLog`]** — append-only JSONL of every request, decision, reason, target and
//!   timing, with typed text reduced to length + keyed hash by default; size-based rotation;
//!   detection of the file being deleted or replaced; [`AuditReader`] for tooling.
//! * **Screenshot redaction** — [`redaction_rects`] and [`apply_redactions`] black out denied
//!   apps' windows and password fields; the guarded screen capture applies them itself, and
//!   guarded OCR drops text found inside those rectangles whatever frame it is given.
//!
//! See `THREAT_MODEL.md` for the adversary, the promises, every bypass that was tried and the
//! residual risks, and `README.md` for a fully commented policy file.
//!
//! # A policy file
//!
//! ```toml
//! [apps]
//! deny = ["com.apple.Terminal", "Terminal", "com.apple.keychainaccess"]
//!
//! [keys]
//! deny_chords = ["cmd+q", "cmd+alt+escape", "cmd+shift+delete", "cmd+w"]
//!
//! [[regions.deny]]            # keep off the menu bar
//! x = 0.0
//! y = 0.0
//! width = 1728.0
//! height = 30.0
//!
//! [limits]
//! actions_per_second = 10.0
//! burst = 20
//! max_session_secs = 1800
//!
//! [urls]
//! allow_schemes = ["https"]
//! deny_domains = ["internal.example"]
//!
//! [sensitive]
//! mode = "confirm"            # "allow" | "confirm" | "deny"
//!
//! [audit]
//! path = "/Users/me/Library/Logs/computer-use/audit.jsonl"
//! ```
//!
//! # Cost
//!
//! Evaluating the policy is tens to a few hundred nanoseconds per action. Identifying the
//! target needs the window and app lists from the backend; they are cached (see
//! [`Resolution`]) and re-fetched after actions that can change focus. Keyboard actions also
//! ask for the focused element when password-field protection is on. `benches/overhead.rs`
//! measures each path.
//!
//! # Limits of what this can know
//!
//! The guard sees what the backend reports. Re-validation narrows, but cannot close, the
//! window between the check and the event (an app that comes to the front in between); it
//! only knows window titles if the backend can read them (on macOS that needs Screen
//! Recording), and it attributes elements to apps by geometry unless the backend implements
//! `element_pid` or an [`ElementOwner`] is supplied. It is a seat belt, not a sandbox: run
//! agents you would not trust at all in a separate user account or VM.

mod abort;
mod audit;
mod glob;
mod guard;
mod keys;
mod lint;
mod policy;
mod rate;
mod redact;
mod rules;
mod url;
#[cfg(feature = "watch")]
mod watch;

pub use abort::AbortHandle;
pub use audit::{AuditLog, AuditReader, AuditRecord, Outcome, TextDigest};
pub use glob::Pattern;
pub use guard::{ConfirmRequest, Confirmer, DenyAll, ElementOwner, GuardBuilder, GuardStats, GuardedBackend};
pub use lint::{Lint, LintLevel};
pub use policy::{
    ActionToggles, AppRules, AuditOptions, ConfirmRules, ElementRules, KeyRules, Limits, Policy, ReadRules,
    RegionRules, Resolution, ScreenshotRules, SensitiveMode, SensitiveRules, TerminalRules, UrlRules,
    WindowRules,
};
pub use rate::{Clock, ManualClock, RateLimiter, SessionLimits, SystemClock};
pub use redact::{apply_redactions, redact_frame, redaction_rects, secure_field_rects};
pub use rules::{ActionClass, CompiledPolicy, Decision, Op, ReadTarget, TargetView};
#[cfg(feature = "watch")]
pub use watch::{KillSwitchWatcher, WatchConfig, WatchMode, KEYCODE_ESCAPE, VK_ESCAPE};

#[cfg(test)]
pub(crate) mod test_util {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh, empty directory under the system temp dir, unique per call.
    pub fn temp_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("cu-safety-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
