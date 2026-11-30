//! Rate limiting and session limits, driven by an injectable clock.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A monotonic time source. The guard uses it for rate limiting, session duration and cache
/// expiry; tests substitute a [`ManualClock`].
pub trait Clock: Send + Sync {
    /// Time since an arbitrary fixed origin. Must never go backwards.
    fn now(&self) -> Duration;
}

/// The real monotonic clock.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock(Instant);

impl Default for SystemClock {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Clock for SystemClock {
    #[inline]
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// A clock that only moves when told to.
#[derive(Debug, Default)]
pub struct ManualClock(AtomicU64);

impl ManualClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn advance(&self, by: Duration) {
        self.0.fetch_add(by.as_nanos() as u64, Ordering::SeqCst);
    }

    pub fn set(&self, to: Duration) {
        self.0.store(to.as_nanos() as u64, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Duration {
        Duration::from_nanos(self.0.load(Ordering::SeqCst))
    }
}

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    updated: Duration,
}

/// A token bucket: `burst` actions may be issued back to back, refilled at `per_second`.
#[derive(Debug)]
pub struct RateLimiter {
    per_second: f64,
    burst: f64,
    bucket: Mutex<Bucket>,
}

impl RateLimiter {
    /// `per_second <= 0` means unlimited. A `burst` of 0 is treated as 1 (otherwise nothing
    /// could ever pass).
    pub fn new(per_second: f64, burst: u32, now: Duration) -> Self {
        let burst = f64::from(burst.max(1));
        Self { per_second, burst, bucket: Mutex::new(Bucket { tokens: burst, updated: now }) }
    }

    pub fn is_unlimited(&self) -> bool {
        self.per_second <= 0.0
    }

    /// Take one token, or report how long until one is available.
    pub fn try_acquire(&self, now: Duration) -> Result<(), Duration> {
        if self.is_unlimited() {
            return Ok(());
        }
        let mut bucket = self.bucket.lock().unwrap_or_else(|e| e.into_inner());
        let elapsed = now.saturating_sub(bucket.updated).as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.per_second).min(self.burst);
        bucket.updated = bucket.updated.max(now);
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - bucket.tokens) / self.per_second))
        }
    }

    /// Tokens currently available (after refilling to `now`), for diagnostics.
    pub fn available(&self, now: Duration) -> f64 {
        if self.is_unlimited() {
            return f64::INFINITY;
        }
        let bucket = self.bucket.lock().unwrap_or_else(|e| e.into_inner());
        let elapsed = now.saturating_sub(bucket.updated).as_secs_f64();
        (bucket.tokens + elapsed * self.per_second).min(self.burst)
    }
}

/// Session-wide limits: total actions and wall-clock duration since the guard was created.
#[derive(Debug)]
pub struct SessionLimits {
    started: Duration,
    max_duration: Option<Duration>,
    max_actions: Option<u64>,
    actions: AtomicU64,
    /// The latest clock reading seen, in nanoseconds: a clock that steps backwards cannot
    /// extend the session.
    latest: AtomicU64,
}

impl SessionLimits {
    /// `0` for either limit means unlimited.
    pub fn new(max_secs: u64, max_actions: u64, now: Duration) -> Self {
        Self {
            started: now,
            max_duration: (max_secs != 0).then(|| Duration::from_secs(max_secs)),
            max_actions: (max_actions != 0).then_some(max_actions),
            actions: AtomicU64::new(0),
            latest: AtomicU64::new(now.as_nanos() as u64),
        }
    }

    /// Count one action, or explain why the session is over. A refused action is not counted.
    pub fn admit(&self, now: Duration) -> Result<(), String> {
        self.check_duration(now)?;
        match self.max_actions {
            None => {
                self.actions.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            // `fetch_update` is deprecated in favour of `try_update` on newer toolchains, which
            // the MSRV does not have yet.
            #[allow(deprecated)]
            Some(max) => self
                .actions
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < max).then_some(n + 1))
                .map(drop)
                .map_err(|_| format!("session action limit reached ({max} actions)")),
        }
    }

    /// The duration limit alone, for operations that are not counted. Measured against the
    /// latest time seen, so a clock going backwards does not buy more session time.
    pub fn check_duration(&self, now: Duration) -> Result<(), String> {
        let Some(max) = self.max_duration else { return Ok(()) };
        let seen = self.latest.fetch_max(now.as_nanos() as u64, Ordering::Relaxed);
        let now = now.max(Duration::from_nanos(seen));
        if now.saturating_sub(self.started) >= max {
            return Err(format!("session time limit reached ({} s)", max.as_secs()));
        }
        Ok(())
    }

    /// Actions admitted so far.
    pub fn actions(&self) -> u64 {
        self.actions.load(Ordering::Relaxed)
    }

    pub fn elapsed(&self, now: Duration) -> Duration {
        now.saturating_sub(self.started)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn bucket_allows_burst_then_refills() {
        let clock = ManualClock::new();
        let limiter = RateLimiter::new(10.0, 3, clock.now());
        for _ in 0..3 {
            assert!(limiter.try_acquire(clock.now()).is_ok());
        }
        // Empty: the next token is 100 ms away.
        let wait = limiter.try_acquire(clock.now()).unwrap_err();
        assert!((wait.as_secs_f64() - 0.1).abs() < 1e-9, "{wait:?}");
        clock.advance(50 * MS);
        let wait = limiter.try_acquire(clock.now()).unwrap_err();
        assert!((wait.as_secs_f64() - 0.05).abs() < 1e-9, "{wait:?}");
        clock.advance(50 * MS);
        assert!(limiter.try_acquire(clock.now()).is_ok());
        assert!(limiter.try_acquire(clock.now()).is_err());
        // A long idle period refills only up to the burst size.
        clock.advance(Duration::from_secs(60));
        assert!((limiter.available(clock.now()) - 3.0).abs() < 1e-9);
        for _ in 0..3 {
            assert!(limiter.try_acquire(clock.now()).is_ok());
        }
        assert!(limiter.try_acquire(clock.now()).is_err());
    }

    #[test]
    fn sustained_rate_matches_configuration() {
        let clock = ManualClock::new();
        let limiter = RateLimiter::new(20.0, 5, clock.now());
        let mut admitted = 0;
        // Ten simulated seconds of an agent hammering every millisecond.
        for _ in 0..10_000 {
            if limiter.try_acquire(clock.now()).is_ok() {
                admitted += 1;
            }
            clock.advance(MS);
        }
        // burst + rate * time, give or take rounding at the edges.
        assert!((204..=206).contains(&admitted), "{admitted}");
    }

    #[test]
    fn unlimited_and_degenerate_settings() {
        let limiter = RateLimiter::new(0.0, 0, Duration::ZERO);
        assert!(limiter.is_unlimited());
        for _ in 0..1000 {
            assert!(limiter.try_acquire(Duration::ZERO).is_ok());
        }
        assert_eq!(limiter.available(Duration::ZERO), f64::INFINITY);
        // burst 0 still lets one action through at a time.
        let limiter = RateLimiter::new(1.0, 0, Duration::ZERO);
        assert!(limiter.try_acquire(Duration::ZERO).is_ok());
        assert_eq!(limiter.try_acquire(Duration::ZERO), Err(Duration::from_secs(1)));
        // A clock reading older than the last update neither panics nor mints tokens.
        let limiter = RateLimiter::new(1.0, 1, Duration::from_secs(10));
        assert!(limiter.try_acquire(Duration::from_secs(10)).is_ok());
        assert!(limiter.try_acquire(Duration::from_secs(5)).is_err());
    }

    #[test]
    fn session_action_and_time_limits() {
        let clock = ManualClock::new();
        clock.set(Duration::from_secs(100));
        let session = SessionLimits::new(60, 3, clock.now());
        for _ in 0..3 {
            assert!(session.admit(clock.now()).is_ok());
        }
        assert_eq!(session.admit(clock.now()).unwrap_err(), "session action limit reached (3 actions)");
        assert_eq!(session.actions(), 3);

        let session = SessionLimits::new(60, 0, clock.now());
        clock.advance(Duration::from_secs(59));
        assert!(session.admit(clock.now()).is_ok());
        assert_eq!(session.elapsed(clock.now()), Duration::from_secs(59));
        clock.advance(Duration::from_secs(1));
        assert_eq!(session.admit(clock.now()).unwrap_err(), "session time limit reached (60 s)");
        assert!(session.check_duration(clock.now()).is_err());
        assert_eq!(session.actions(), 1);

        let unlimited = SessionLimits::new(0, 0, Duration::ZERO);
        for _ in 0..100 {
            assert!(unlimited.admit(Duration::from_secs(1_000_000)).is_ok());
        }
        assert_eq!(unlimited.actions(), 100);
    }

    #[test]
    fn system_clock_is_monotonic() {
        let clock = SystemClock::default();
        let a = clock.now();
        let b = clock.now();
        assert!(b >= a);
    }
}
