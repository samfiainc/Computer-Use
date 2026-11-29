//! Glue to cu-wait (`wait` feature): a clock that sleeps through the executor's sleeper, and
//! the mapping from a settle report to an [`Effect`].

use std::sync::{Arc, Mutex};
use std::time::Duration;

use cu_wait::{Clock, Notify, SettleOutcome, SettleReport};

use crate::exec::Effect;

/// A [`Clock`] whose time only moves when it sleeps, and which sleeps through an injected
/// sleeper. With a recording or no-op sleeper (tests, cooperative runtimes) settles stay
/// deterministic and terminate; with `std::thread::sleep` it tracks real time closely.
pub(crate) struct SleeperClock {
    sleeper: Arc<dyn Fn(Duration) + Send + Sync>,
    now: Mutex<Duration>,
}

impl SleeperClock {
    pub(crate) fn new(sleeper: Arc<dyn Fn(Duration) + Send + Sync>) -> Self {
        Self { sleeper, now: Mutex::new(Duration::ZERO) }
    }
}

impl Clock for SleeperClock {
    fn now(&self) -> Duration {
        *self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait(&self, notify: &Notify, seen: u64, timeout: Duration) {
        if notify.generation() != seen || timeout.is_zero() {
            return;
        }
        (self.sleeper)(timeout);
        *self.now.lock().unwrap_or_else(|e| e.into_inner()) += timeout;
    }
}

/// What a settle that started from a pre-input baseline says the input did. `None` when the
/// settle was cancelled.
pub(crate) fn effect(report: &SettleReport) -> Option<Effect> {
    Some(match report.outcome {
        SettleOutcome::Cancelled => return None,
        _ if !report.changed => Effect::NoChange,
        SettleOutcome::Stable => Effect::Settled,
        _ => Effect::Unsettled,
    })
}
