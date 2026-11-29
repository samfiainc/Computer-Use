//! Capture counters.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// A snapshot of what a capturer has done so far. See
/// [`ScreenCapturer::stats`](crate::ScreenCapturer::stats).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CaptureStats {
    /// Frames with new pixels received from streams.
    pub frames_received: u64,
    /// "Nothing changed" notifications received from streams.
    pub idle_frames: u64,
    /// Stream frames that could not be used (unexpected pixel format, failed buffer lock).
    pub frames_rejected: u64,
    /// Time from a frame being shown on screen to it being readable here, for the latest frame.
    pub last_frame_latency: Option<Duration>,
    /// Time spent copying the latest frame out of its capture buffer.
    pub last_copy_time: Option<Duration>,
    /// Captures answered from a running stream without waiting.
    pub cached_captures: u64,
    /// `max_age_ms == 0` captures answered by waiting for the stream.
    pub fresh_captures: u64,
    /// Of `fresh_captures`, those answered because the stream stayed quiet (delivered nothing
    /// newer) for a frame interval plus its delivery latency after the call: the screen had not
    /// changed, so the held frame was current.
    pub quiet_confirmations: u64,
    /// Captures that waited for the stream, gave up and used a one-shot instead.
    pub fresh_fallbacks: u64,
    /// One-shot captures performed (windows, fallbacks, or `streaming == false`).
    pub one_shot_captures: u64,
    /// Streams started, including restarts.
    pub streams_started: u64,
    /// Streams that ended with an error or failed to start.
    pub stream_errors: u64,
    /// Streams stopped for being idle or evicted.
    pub streams_stopped: u64,
    /// Streams running right now.
    pub active_streams: u64,
    /// Frames copied because a capture asked for them ([`CopyMode::OnDemand`](crate::CopyMode)).
    pub on_demand_copies: u64,
    /// Captures answered by lending pixels to
    /// [`ScreenCapturer::with_frame`](crate::ScreenCapturer::with_frame) straight from a stream.
    pub borrowed_views: u64,
    /// Region captures assembled from more than one display.
    pub composited_regions: u64,
}

/// Lock-free counters behind [`CaptureStats`].
#[derive(Debug, Default)]
pub(crate) struct Counters {
    pub frames_received: AtomicU64,
    pub idle_frames: AtomicU64,
    pub frames_rejected: AtomicU64,
    /// Nanoseconds plus one; zero means "no frame yet".
    pub last_frame_latency: AtomicU64,
    pub last_copy_time: AtomicU64,
    pub cached_captures: AtomicU64,
    pub fresh_captures: AtomicU64,
    pub quiet_confirmations: AtomicU64,
    pub fresh_fallbacks: AtomicU64,
    pub one_shot_captures: AtomicU64,
    pub streams_started: AtomicU64,
    pub stream_errors: AtomicU64,
    pub streams_stopped: AtomicU64,
    /// Shared with every stream's slot.
    pub on_demand_copies: std::sync::Arc<AtomicU64>,
    pub borrowed_views: AtomicU64,
    pub composited_regions: AtomicU64,
}

#[inline]
pub(crate) fn bump(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn set_duration(cell: &AtomicU64, value: Duration) {
    let nanos = u64::try_from(value.as_nanos()).unwrap_or(u64::MAX - 1);
    cell.store(nanos.saturating_add(1), Ordering::Relaxed);
}

fn get_duration(cell: &AtomicU64) -> Option<Duration> {
    match cell.load(Ordering::Relaxed) {
        0 => None,
        nanos => Some(Duration::from_nanos(nanos - 1)),
    }
}

impl Counters {
    pub fn snapshot(&self, active_streams: u64) -> CaptureStats {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        CaptureStats {
            frames_received: get(&self.frames_received),
            idle_frames: get(&self.idle_frames),
            frames_rejected: get(&self.frames_rejected),
            last_frame_latency: get_duration(&self.last_frame_latency),
            last_copy_time: get_duration(&self.last_copy_time),
            cached_captures: get(&self.cached_captures),
            fresh_captures: get(&self.fresh_captures),
            quiet_confirmations: get(&self.quiet_confirmations),
            fresh_fallbacks: get(&self.fresh_fallbacks),
            one_shot_captures: get(&self.one_shot_captures),
            streams_started: get(&self.streams_started),
            stream_errors: get(&self.stream_errors),
            streams_stopped: get(&self.streams_stopped),
            active_streams,
            on_demand_copies: get(&self.on_demand_copies),
            borrowed_views: get(&self.borrowed_views),
            composited_regions: get(&self.composited_regions),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_reports_counters_and_optional_durations() {
        let counters = Counters::default();
        assert_eq!(counters.snapshot(0), CaptureStats::default());
        bump(&counters.frames_received);
        bump(&counters.frames_received);
        bump(&counters.fresh_fallbacks);
        set_duration(&counters.last_frame_latency, Duration::ZERO);
        set_duration(&counters.last_copy_time, Duration::from_micros(750));
        let stats = counters.snapshot(2);
        assert_eq!((stats.frames_received, stats.fresh_fallbacks, stats.active_streams), (2, 1, 2));
        assert_eq!(stats.last_frame_latency, Some(Duration::ZERO));
        assert_eq!(stats.last_copy_time, Some(Duration::from_micros(750)));
    }
}
