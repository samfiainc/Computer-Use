//! A per-application circuit breaker for applications that have stopped answering.
//!
//! Every accessibility request is a synchronous message to the target application; one that is
//! hung costs the full messaging timeout per request. The walker already abandons a walk on the
//! first such timeout, but a caller polling a frozen application would pay that timeout again
//! on every call. The breaker remembers: after [`threshold`](Breaker::new) consecutive hangs the
//! application's circuit *opens* and requests fail immediately, without IPC, until a cool-down
//! has passed. The first request after the cool-down is let through as a probe; if it hangs
//! too the circuit reopens with the cool-down doubled (up to a maximum), and the first answer
//! closes it again.
//!
//! Pure bookkeeping with the clock passed in, so it is testable without the OS.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use cu_core::Pid;

#[derive(Debug, Clone, Copy, Default)]
struct State {
    /// Hangs since the last answer.
    hangs: u32,
    /// Times the circuit has opened since the last answer; scales the cool-down.
    trips: u32,
    open_until: Option<Instant>,
}

/// See the [module docs](self).
#[derive(Debug)]
pub struct Breaker {
    threshold: u32,
    cooldown: Duration,
    max_cooldown: Duration,
    apps: Mutex<HashMap<Pid, State>>,
}

/// Applications tracked before closed circuits are pruned.
const PRUNE_ABOVE: usize = 64;

impl Breaker {
    /// `threshold` consecutive hangs open a circuit (`0` disables the breaker entirely). The
    /// first cool-down is `cooldown`; each further failed probe doubles it up to `max_cooldown`.
    pub fn new(threshold: u32, cooldown: Duration, max_cooldown: Duration) -> Self {
        Self {
            threshold,
            cooldown,
            max_cooldown: max_cooldown.max(cooldown),
            apps: Mutex::new(HashMap::new()),
        }
    }

    fn apps(&self) -> std::sync::MutexGuard<'_, HashMap<Pid, State>> {
        self.apps.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a request to `pid` may be made now. `Err` carries how long until the next
    /// probe is allowed.
    pub fn admit(&self, pid: Pid, now: Instant) -> Result<(), Duration> {
        if self.threshold == 0 {
            return Ok(());
        }
        match self.apps().get(&pid).and_then(|s| s.open_until) {
            Some(until) if until > now => Err(until - now),
            _ => Ok(()),
        }
    }

    /// The application answered: close its circuit and forget its history.
    pub fn record_answer(&self, pid: Pid) {
        if self.threshold == 0 {
            return;
        }
        let mut apps = self.apps();
        if apps.contains_key(&pid) {
            apps.remove(&pid);
        }
    }

    /// A request to the application ran into the messaging timeout. Returns the cool-down if
    /// this opened (or reopened) the circuit.
    pub fn record_hang(&self, pid: Pid, now: Instant) -> Option<Duration> {
        if self.threshold == 0 {
            return None;
        }
        let mut apps = self.apps();
        if apps.len() > PRUNE_ABOVE {
            apps.retain(|_, s| s.open_until.is_some_and(|until| until > now));
        }
        let state = apps.entry(pid).or_default();
        state.hangs = state.hangs.saturating_add(1);
        if state.hangs < self.threshold {
            return None;
        }
        let cooldown = self
            .cooldown
            .checked_mul(1u32.checked_shl(state.trips).unwrap_or(u32::MAX))
            .map_or(self.max_cooldown, |c| c.min(self.max_cooldown));
        state.trips = state.trips.saturating_add(1);
        state.open_until = Some(now + cooldown);
        Some(cooldown)
    }

    /// Whether the circuit for `pid` is open at `now`.
    pub fn is_open(&self, pid: Pid, now: Instant) -> bool {
        self.admit(pid, now).is_err()
    }

    /// Forget everything about `pid` (for example because the caller knows it was relaunched).
    pub fn reset(&self, pid: Pid) {
        self.apps().remove(&pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn opens_after_the_threshold_and_fails_fast_until_the_cooldown_passes() {
        let breaker = Breaker::new(2, 500 * MS, 4000 * MS);
        let t0 = Instant::now();
        assert!(breaker.admit(7, t0).is_ok());
        assert_eq!(breaker.record_hang(7, t0), None, "one hang is not a pattern");
        assert!(breaker.admit(7, t0).is_ok());
        assert_eq!(breaker.record_hang(7, t0), Some(500 * MS));
        assert_eq!(breaker.admit(7, t0 + 100 * MS), Err(400 * MS));
        assert!(breaker.is_open(7, t0 + 499 * MS));
        // Other applications are unaffected.
        assert!(breaker.admit(8, t0).is_ok());
        // After the cool-down one probe goes through...
        assert!(breaker.admit(7, t0 + 500 * MS).is_ok());
        // ... and if it hangs the circuit reopens at once, for twice as long.
        let t1 = t0 + 600 * MS;
        assert_eq!(breaker.record_hang(7, t1), Some(1000 * MS));
        assert!(breaker.is_open(7, t1 + 999 * MS));
        assert_eq!(breaker.record_hang(7, t1 + 1000 * MS), Some(2000 * MS));
        assert_eq!(breaker.record_hang(7, t1 + 3000 * MS), Some(4000 * MS));
        assert_eq!(breaker.record_hang(7, t1 + 7000 * MS), Some(4000 * MS), "capped");
    }

    #[test]
    fn an_answer_closes_the_circuit_and_resets_the_backoff() {
        let breaker = Breaker::new(2, 500 * MS, 4000 * MS);
        let t0 = Instant::now();
        breaker.record_hang(7, t0);
        breaker.record_answer(7);
        assert_eq!(breaker.record_hang(7, t0), None, "the count starts over after an answer");
        assert_eq!(breaker.record_hang(7, t0), Some(500 * MS));
        assert_eq!(breaker.record_hang(7, t0 + 500 * MS), Some(1000 * MS));
        breaker.record_answer(7);
        assert!(breaker.admit(7, t0 + 501 * MS).is_ok());
        breaker.record_hang(7, t0 + 600 * MS);
        assert_eq!(breaker.record_hang(7, t0 + 600 * MS), Some(500 * MS), "back to the first cool-down");
        breaker.reset(7);
        assert!(breaker.admit(7, t0 + 601 * MS).is_ok());
    }

    #[test]
    fn disabled_and_degenerate_configurations() {
        let off = Breaker::new(0, 500 * MS, 4000 * MS);
        let t0 = Instant::now();
        for _ in 0..10 {
            assert_eq!(off.record_hang(1, t0), None);
        }
        assert!(off.admit(1, t0).is_ok());

        // A threshold of one opens on the first hang; a maximum below the base is raised to it.
        let eager = Breaker::new(1, 100 * MS, MS);
        assert_eq!(eager.record_hang(1, t0), Some(100 * MS));
        assert_eq!(eager.record_hang(1, t0), Some(100 * MS));
        // Huge trip counts do not overflow.
        let breaker = Breaker::new(1, 100 * MS, Duration::from_secs(30));
        for _ in 0..100 {
            breaker.record_hang(1, t0);
        }
        assert_eq!(breaker.record_hang(1, t0), Some(Duration::from_secs(30)));
    }

    #[test]
    fn closed_circuits_of_forgotten_applications_are_pruned() {
        let breaker = Breaker::new(3, 500 * MS, 4000 * MS);
        let t0 = Instant::now();
        for pid in 0..200 {
            breaker.record_hang(pid, t0);
        }
        assert!(breaker.apps().len() <= PRUNE_ABOVE + 1);
    }
}
