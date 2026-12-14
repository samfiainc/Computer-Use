//! Opt-in real-machine backend assembly.

use cu_core::Backend;
use cu_safety::{AbortHandle, GuardedBackend, Policy};

use crate::Result;

/// Owns the policy guard for a real system backend.
///
/// Construction is cheap and does not inject input, launch applications, or request permissions.
/// Callers must explicitly select a policy and retain this owner for the session's lifetime.
#[derive(Debug, Clone)]
pub struct GuardedSystem {
    guard: GuardedBackend,
}

impl GuardedSystem {
    /// Construct the local system backend and wrap it in `policy`.
    pub fn new(policy: Policy) -> Result<Self> {
        let inner = computer_use::system_backend()?;
        let guard = GuardedBackend::new(inner, policy)?;
        Ok(Self { guard })
    }

    /// The only backend that should be passed to a realtime session.
    pub fn backend(&self) -> Backend {
        self.guard.backend()
    }

    /// Sticky emergency stop shared with the policy guard.
    pub fn abort_handle(&self) -> AbortHandle {
        self.guard.abort_handle()
    }
}
