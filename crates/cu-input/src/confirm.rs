//! Delivery confirmation: learn that a posted event was seen by the system, so a settle layer
//! can stop waiting early instead of sleeping a fixed time.
//!
//! This crate never creates an event tap: taps need the Input Monitoring / Accessibility
//! permission, cost a hop through the window server per event, and belong to whoever owns the
//! run loop. Instead it offers two halves of a contract that a caller with a listen-only tap
//! (`CGEventTapCreate` with `kCGEventTapOptionListenOnly`) can join:
//!
//! * **Posting side.** [`CgSink`](crate::CgSink) hands every posted event to an optional
//!   [`DeliveryObserver`] as a [`DeliveryTicket`]: a per-sink sequence number, the event type,
//!   the route used, and the event's `CGEventTimestamp`.
//! * **Seeing side.** The tap callback reports each event it sees to
//!   [`ConfirmationTracker::saw`] with the event's `kCGEventSourceUserData`, type and
//!   timestamp. The tracker ignores everything not carrying
//!   [`SYNTHETIC_USER_DATA`](crate::SYNTHETIC_USER_DATA) and wakes anyone in
//!   [`ConfirmationTracker::wait_seen`].
//!
//! # The contract
//!
//! 1. Every event this crate creates carries `kCGEventSourceUserData ==
//!    SYNTHETIC_USER_DATA` (`0x4355_2D49_4E50_5554`, ASCII `"CU-INPUT"`). The value is fixed
//!    and is never used for anything else, so taps can always tell our input from the user's.
//! 2. Each event's `CGEventTimestamp` is set when it is built, immediately before posting, from
//!    the system's monotonic clock (`CLOCK_UPTIME_RAW` in ns). One sink posts in order from one
//!    lock, so its timestamps increase with its sequence numbers.
//! 3. Events at one tap location are delivered in posting order. Seeing a synthetic event with
//!    timestamp `t` therefore means every event from the same sink with timestamp `≤ t` has
//!    passed that location — the tracker keeps a high-water mark rather than matching events
//!    one by one, so a dropped or filtered sighting never blocks a later confirmation.
//! 4. "Seen" means *the tap saw it*, not that the target app handled it. HID- and
//!    session-level taps see events posted at those levels. Events posted to a process
//!    (`CGEventPostToPid`, background delivery) bypass those taps; observe them with a tap
//!    created for that process (`CGEventTapCreateForPid`).
//!
//! Points 2 and 3 describe documented Quartz behaviour but are unverified by this crate's
//! tests, which never post events. With several sinks posting concurrently the high-water mark
//! can confirm an event from one sink on the strength of a later event from another.

use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::background::DeliveryRoute;
use crate::event::EventType;

/// Identifies one posted event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryTicket {
    /// Per-sink sequence number, starting at 1.
    pub seq: u64,
    pub event_type: EventType,
    /// The event's `CGEventTimestamp` (ns of `CLOCK_UPTIME_RAW`).
    pub timestamp: u64,
    /// How the event was handed to the system.
    pub route: DeliveryRoute,
}

/// Receives a [`DeliveryTicket`] for every event a sink posts. Called on the posting thread
/// right after the post, inside the driver's operation lock: keep it to a few hundred
/// nanoseconds (record and return).
pub trait DeliveryObserver: Send + Sync {
    fn posted(&self, ticket: &DeliveryTicket);
}

#[derive(Debug, Default)]
struct TrackerState {
    last_posted: Option<DeliveryTicket>,
    /// Highest synthetic timestamp seen.
    seen_through: Option<u64>,
    seen_count: u64,
}

/// Joins posted tickets with sightings from a caller-owned listen-only tap. Install it as a
/// sink's observer ([`CgSink::set_observer`](crate::CgSink::set_observer)) and call
/// [`ConfirmationTracker::saw`] from the tap.
#[derive(Debug, Default)]
pub struct ConfirmationTracker {
    state: Mutex<TrackerState>,
    seen: Condvar,
}

impl ConfirmationTracker {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, TrackerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Report an event the tap saw. Returns whether it was ours (carried
    /// [`SYNTHETIC_USER_DATA`](crate::SYNTHETIC_USER_DATA)) and was counted.
    pub fn saw(&self, user_data: i64, event_type: u32, timestamp: u64) -> bool {
        let _ = event_type;
        if user_data != SYNTHETIC_MARK {
            return false;
        }
        {
            let mut st = self.lock();
            st.seen_count += 1;
            if st.seen_through.map_or(true, |t| timestamp > t) {
                st.seen_through = Some(timestamp);
            }
        }
        self.seen.notify_all();
        true
    }

    /// The most recent ticket posted through a sink observing into this tracker.
    pub fn last_posted(&self) -> Option<DeliveryTicket> {
        self.lock().last_posted
    }

    /// Highest synthetic timestamp seen so far.
    pub fn seen_through(&self) -> Option<u64> {
        self.lock().seen_through
    }

    /// How many synthetic events the tap has reported.
    pub fn seen_count(&self) -> u64 {
        self.lock().seen_count
    }

    /// Whether `ticket` (or a later event from the same sink) has been seen.
    pub fn is_seen(&self, ticket: &DeliveryTicket) -> bool {
        self.lock().seen_through.is_some_and(|t| t >= ticket.timestamp)
    }

    /// Block until `ticket` has been seen or `timeout` passes. Returns whether it was seen.
    pub fn wait_seen(&self, ticket: &DeliveryTicket, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut st = self.lock();
        loop {
            if st.seen_through.is_some_and(|t| t >= ticket.timestamp) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            st = self.seen.wait_timeout(st, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Wait for the last posted event (if any) to be seen. `true` when nothing was posted.
    pub fn wait_last_seen(&self, timeout: Duration) -> bool {
        match self.last_posted() {
            Some(t) => self.wait_seen(&t, timeout),
            None => true,
        }
    }
}

impl DeliveryObserver for ConfirmationTracker {
    fn posted(&self, ticket: &DeliveryTicket) {
        self.lock().last_posted = Some(*ticket);
    }
}

/// [`crate::SYNTHETIC_USER_DATA`], repeated here so this module also builds off macOS.
const SYNTHETIC_MARK: i64 = 0x4355_2D49_4E50_5554;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn ticket(seq: u64, timestamp: u64) -> DeliveryTicket {
        DeliveryTicket { seq, event_type: EventType::KeyDown, timestamp, route: DeliveryRoute::Hid }
    }

    #[test]
    fn high_water_mark_confirms_earlier_events() {
        let t = ConfirmationTracker::new();
        let a = ticket(1, 1_000);
        let b = ticket(2, 2_000);
        t.posted(&a);
        t.posted(&b);
        assert_eq!(t.last_posted(), Some(b));
        assert!(!t.is_seen(&a));
        assert!(!t.saw(0x1234, 10, 5_000), "the user's own input is ignored");
        assert!(!t.is_seen(&a));
        assert!(t.saw(SYNTHETIC_MARK, 10, 2_000));
        assert!(t.is_seen(&a) && t.is_seen(&b), "seeing b implies a passed too");
        // An older sighting arriving late does not lower the mark.
        t.saw(SYNTHETIC_MARK, 10, 1_500);
        assert_eq!(t.seen_through(), Some(2_000));
        assert_eq!(t.seen_count(), 2);
        assert!(!t.is_seen(&ticket(3, 2_001)));
    }

    #[test]
    fn wait_seen_wakes_early_and_times_out() {
        let t = Arc::new(ConfirmationTracker::new());
        let k = ticket(1, 42);
        t.posted(&k);
        assert!(!t.wait_seen(&k, Duration::from_millis(20)), "times out when nothing is seen");
        let t2 = t.clone();
        let tap = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            t2.saw(SYNTHETIC_MARK, 10, 42);
        });
        let started = Instant::now();
        assert!(t.wait_last_seen(Duration::from_secs(5)));
        assert!(started.elapsed() < Duration::from_secs(2), "woke on the sighting, not the timeout");
        tap.join().unwrap();
        assert!(ConfirmationTracker::new().wait_last_seen(Duration::ZERO), "nothing posted");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mark_matches_the_stamped_value() {
        assert_eq!(SYNTHETIC_MARK, crate::SYNTHETIC_USER_DATA);
    }
}
