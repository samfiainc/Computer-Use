//! Policy, guardrails, kill switch and audit log for computer-use actions.

mod abort;
mod audit;
mod glob;
mod guard;
mod policy;
mod rate;
mod redact;
mod rules;

pub use abort::AbortHandle;
pub use audit::{AuditLog, AuditReader, AuditRecord, Outcome, TextDigest};
pub use glob::Pattern;
pub use guard::{ConfirmRequest, Confirmer, DenyAll, ElementOwner, GuardBuilder, GuardStats, GuardedBackend};
pub use policy::{
    ActionToggles, AppRules, AuditOptions, KeyRules, Limits, Policy, RegionRules, Resolution,
    ScreenshotRules, SensitiveMode, SensitiveRules, UrlRules, WindowRules,
};
pub use rate::{Clock, ManualClock, RateLimiter, SessionLimits, SystemClock};
pub use redact::{apply_redactions, redact_frame, redaction_rects, secure_field_rects};
pub use rules::{ActionClass, CompiledPolicy, Decision, Op, TargetView};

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
