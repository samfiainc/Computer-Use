//! Mapping capture timestamps (mach absolute time, CoreMedia host time) onto `Instant`.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
}

/// One simultaneous reading of both clocks, taken once per process.
struct Anchor {
    instant: Instant,
    /// Host time in nanoseconds since boot at `instant`.
    host_nanos: u128,
    numer: u32,
    denom: u32,
}

fn anchor() -> &'static Anchor {
    static ANCHOR: OnceLock<Anchor> = OnceLock::new();
    ANCHOR.get_or_init(|| {
        let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
        // SAFETY: `info` is a valid out-pointer; both functions are always available.
        let (ticks, instant) = unsafe {
            mach_timebase_info(&mut info);
            (mach_absolute_time(), Instant::now())
        };
        let (numer, denom) = if info.denom == 0 { (1, 1) } else { (info.numer, info.denom) };
        Anchor { instant, host_nanos: ticks_to_nanos(ticks, numer, denom), numer, denom }
    })
}

fn ticks_to_nanos(ticks: u64, numer: u32, denom: u32) -> u128 {
    u128::from(ticks) * u128::from(numer) / u128::from(denom.max(1))
}

/// Shift `base` by a signed number of nanoseconds, saturating at `base` if it cannot go back.
fn offset(base: Instant, host_nanos: u128, base_host_nanos: u128) -> Instant {
    let to_duration = |n: u128| Duration::from_nanos(u64::try_from(n).unwrap_or(u64::MAX));
    if host_nanos >= base_host_nanos {
        base.checked_add(to_duration(host_nanos - base_host_nanos)).unwrap_or(base)
    } else {
        base.checked_sub(to_duration(base_host_nanos - host_nanos)).unwrap_or(base)
    }
}

/// The `Instant` corresponding to a `mach_absolute_time` reading.
pub(crate) fn instant_from_mach(ticks: u64) -> Instant {
    let a = anchor();
    offset(a.instant, ticks_to_nanos(ticks, a.numer, a.denom), a.host_nanos)
}

/// The `Instant` corresponding to a CoreMedia host-clock time in seconds since boot.
pub(crate) fn instant_from_host_seconds(seconds: f64) -> Option<Instant> {
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let a = anchor();
    Some(offset(a.instant, (seconds * 1e9) as u128, a.host_nanos))
}

/// The current `mach_absolute_time`.
#[cfg(test)]
pub(crate) fn mach_now() -> u64 {
    // SAFETY: always available, no preconditions.
    unsafe { mach_absolute_time() }
}

/// Make sure the clock anchor exists before timestamps start arriving.
pub(crate) fn init() {
    anchor();
}

/// Choose the time a frame was on screen from the candidates a sample offers.
///
/// A candidate is trusted only if it lies within a second before `arrival`; anything else (a
/// timestamp on a different clock, or none at all) falls back to one frame interval before
/// arrival, which errs on the side of calling the frame older than it is.
pub(crate) fn display_instant(
    candidates: impl IntoIterator<Item = Option<Instant>>,
    arrival: Instant,
    frame_interval: Duration,
) -> Instant {
    const TRUST_WINDOW: Duration = Duration::from_secs(1);
    candidates
        .into_iter()
        .flatten()
        .find(|at| *at <= arrival && arrival.duration_since(*at) <= TRUST_WINDOW)
        .unwrap_or_else(|| arrival.checked_sub(frame_interval).unwrap_or(arrival))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mach_now_maps_to_instant_now() {
        // SAFETY: always available.
        let ticks = unsafe { mach_absolute_time() };
        let mapped = instant_from_mach(ticks);
        let now = Instant::now();
        let skew = if now >= mapped { now - mapped } else { mapped - now };
        assert!(skew < Duration::from_millis(5), "clock skew {skew:?}");
    }

    #[test]
    fn host_seconds_map_like_mach_ticks() {
        let a = anchor();
        let ticks = unsafe { mach_absolute_time() };
        let seconds = ticks_to_nanos(ticks, a.numer, a.denom) as f64 / 1e9;
        let (via_mach, via_seconds) = (instant_from_mach(ticks), instant_from_host_seconds(seconds).unwrap());
        let skew = if via_mach >= via_seconds { via_mach - via_seconds } else { via_seconds - via_mach };
        assert!(skew < Duration::from_micros(50), "skew {skew:?}");
        assert!(instant_from_host_seconds(f64::NAN).is_none());
        assert!(instant_from_host_seconds(-1.0).is_none());
    }

    #[test]
    fn offset_moves_both_ways_and_saturates() {
        let base = Instant::now();
        assert_eq!(offset(base, 2_000, 1_000), base + Duration::from_nanos(1_000));
        assert_eq!(
            offset(base + Duration::from_secs(1), 0, 500),
            base + Duration::from_secs(1) - Duration::from_nanos(500)
        );
        assert_eq!(ticks_to_nanos(3, 125, 3), 125);
        assert_eq!(ticks_to_nanos(10, 1, 0), 10);
    }

    #[test]
    fn display_instant_prefers_the_first_plausible_candidate() {
        let arrival = Instant::now();
        let interval = Duration::from_millis(16);
        let good = arrival - Duration::from_millis(4);
        let other = arrival - Duration::from_millis(9);
        assert_eq!(display_instant([Some(good), Some(other)], arrival, interval), good);
        assert_eq!(display_instant([None, Some(other)], arrival, interval), other);
        // In the future, or implausibly old: ignored.
        let future = arrival + Duration::from_millis(1);
        let ancient = arrival - Duration::from_secs(30);
        assert_eq!(display_instant([Some(future), Some(ancient), Some(good)], arrival, interval), good);
        assert_eq!(display_instant([Some(future), None], arrival, interval), arrival - interval);
        assert_eq!(display_instant([], arrival, interval), arrival - interval);
    }
}
