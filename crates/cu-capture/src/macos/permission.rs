//! Screen Recording (TCC) permission checks that never prompt by accident.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use cu_core::{Error, Permission, Result};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};

/// How long a "denied" answer is reused before asking the system again.
const DENIED_TTL: Duration = Duration::from_millis(500);

static GRANTED: AtomicBool = AtomicBool::new(false);
static REQUESTED: AtomicBool = AtomicBool::new(false);
/// Nanoseconds (plus one) since `epoch()` of the last check that came back denied.
static DENIED_AT: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Whether this process may record the screen. Never shows a prompt. A grant is remembered for
/// the life of the process; a denial is re-checked at most every half second.
pub(crate) fn has_permission() -> bool {
    if GRANTED.load(Ordering::Relaxed) {
        return true;
    }
    let now = u64::try_from(epoch().elapsed().as_nanos()).unwrap_or(u64::MAX - 1) + 1;
    let denied_at = DENIED_AT.load(Ordering::Relaxed);
    if denied_at != 0 && now.saturating_sub(denied_at) < DENIED_TTL.as_nanos() as u64 {
        return false;
    }
    let granted = CGPreflightScreenCaptureAccess();
    if granted {
        GRANTED.store(true, Ordering::Relaxed);
    } else {
        DENIED_AT.store(now, Ordering::Relaxed);
    }
    granted
}

/// Ask the system again, bypassing both caches. Used after a capture call failed: a grant can
/// be revoked while the process runs, and the failure should then say so.
pub(crate) fn recheck() -> bool {
    let granted = CGPreflightScreenCaptureAccess();
    GRANTED.store(granted, Ordering::Relaxed);
    if !granted {
        let now = u64::try_from(epoch().elapsed().as_nanos()).unwrap_or(u64::MAX - 1) + 1;
        DENIED_AT.store(now, Ordering::Relaxed);
    }
    granted
}

/// Ask the user for Screen Recording access. The system prompt is shown at most once per
/// process; later calls only report the current state.
pub(crate) fn request_permission() -> bool {
    if has_permission() {
        return true;
    }
    if REQUESTED.swap(true, Ordering::SeqCst) {
        return false;
    }
    let granted = CGRequestScreenCaptureAccess();
    if granted {
        GRANTED.store(true, Ordering::Relaxed);
    }
    granted
}

/// `Ok` when recording is allowed, otherwise the error every capture path returns.
pub(crate) fn ensure() -> Result<()> {
    if has_permission() {
        Ok(())
    } else {
        Err(Error::PermissionDenied(Permission::ScreenRecording))
    }
}
