use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::{Error, Result};

const STOPPED: u64 = u64::MAX;

/// A cheap, cloneable generation counter used to reject stale model output.
///
/// Starting a new turn or interrupting invalidates every earlier generation. Stopping is terminal.
#[derive(Debug, Clone)]
pub struct CancellationToken {
    generation: Arc<AtomicU64>,
    notification: Arc<(Mutex<()>, Condvar)>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    /// Create a token with one active generation.
    pub fn new() -> Self {
        Self {
            generation: Arc::new(AtomicU64::new(1)),
            notification: Arc::new((Mutex::new(()), Condvar::new())),
        }
    }

    /// Start a new turn and return its generation.
    pub fn begin_turn(&self) -> u64 {
        loop {
            let current = self.generation.load(Ordering::Acquire);
            if current == STOPPED {
                return STOPPED;
            }
            let next = current.wrapping_add(1).max(1);
            if self.generation.compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                self.notify();
                return next;
            }
        }
    }

    /// Invalidate all work observed before this call.
    pub fn cancel(&self) {
        let _ = self.begin_turn();
    }

    /// Permanently invalidate all work.
    pub fn stop(&self) {
        self.generation.store(STOPPED, Ordering::Release);
        self.notify();
    }

    /// Wait until `generation` is invalidated or `timeout` expires.
    ///
    /// The notification mutex closes the check-to-sleep race, so a concurrent cancellation cannot
    /// strand a waiter until the deadline.
    pub fn wait_cancelled(&self, generation: u64, timeout: Duration) {
        let (lock, changed) = &*self.notification;
        let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        if self.is_cancelled(generation) {
            return;
        }
        let _ = changed.wait_timeout(guard, timeout).unwrap_or_else(|error| error.into_inner());
    }

    fn notify(&self) {
        let (lock, changed) = &*self.notification;
        let _guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        changed.notify_all();
    }

    /// The generation to attach to newly received provider events.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Whether `generation` is no longer current.
    pub fn is_cancelled(&self, generation: u64) -> bool {
        generation == STOPPED || self.generation() != generation
    }

    /// Whether the session has been permanently stopped.
    pub fn is_stopped(&self) -> bool {
        self.generation() == STOPPED
    }

    /// Fail if the supplied generation is stale.
    pub fn checkpoint(&self, generation: u64) -> Result<()> {
        if self.is_cancelled(generation) {
            Err(Error::Interrupted)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalidates_old_generations_and_stops() {
        let token = CancellationToken::new();
        let first = token.generation();
        let second = token.begin_turn();
        assert_ne!(first, second);
        assert!(token.is_cancelled(first));
        assert!(!token.is_cancelled(second));
        token.stop();
        assert!(token.is_stopped());
        assert_eq!(token.begin_turn(), STOPPED);
        assert!(token.checkpoint(second).is_err());
    }

    #[test]
    fn clones_share_cancellation() {
        let token = CancellationToken::new();
        let generation = token.generation();
        token.clone().cancel();
        assert!(token.is_cancelled(generation));
    }
}
