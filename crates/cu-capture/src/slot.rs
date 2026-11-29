//! The latest-frame slot shared between a capture stream and its readers.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use arc_swap::ArcSwapOption;
use cu_core::{Frame, PixelFormat, Rect};

use crate::pixels;

/// Retired pixel buffers kept for reuse. Two is enough for a steady producer: one being read,
/// one being written.
const POOL_CAPACITY: usize = 2;

/// Everything about a frame except its pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameMeta {
    pub width: u32,
    pub height: u32,
    /// Bytes per row of the published buffer.
    pub stride: usize,
    pub format: PixelFormat,
    /// The region of the global point space the frame covers.
    pub bounds: Rect,
    /// When the frame was on screen, on the monotonic clock.
    pub displayed_at: Instant,
}

/// Holds the newest frame from one producer for any number of readers.
///
/// * [`latest`](Self::latest) is wait-free for readers: no lock, no syscall, no copy — it hands
///   out a [`Frame`] sharing the published pixel buffer.
/// * [`publish`](Self::publish) writes straight into a recycled buffer when no reader still
///   holds it, so a steady stream allocates nothing after warm-up.
/// * A producer that has nothing new to show calls [`confirm`](Self::confirm) so readers can
///   tell "unchanged" from "stalled"; [`wait_confirmed`](Self::wait_confirmed) blocks until the
///   slot reflects the screen at or after a given instant.
///
/// One thread publishes at a time (a serial dispatch queue); readers are unrestricted.
#[derive(Debug)]
pub struct FrameSlot {
    latest: ArcSwapOption<Frame>,
    /// Nanoseconds since `epoch` (plus one) up to which the latest frame is known current.
    confirmed: AtomicU64,
    published: AtomicU64,
    sequence: Arc<AtomicU64>,
    epoch: Instant,
    pool: Mutex<Vec<Arc<[u8]>>>,
    waiters: AtomicUsize,
    gate: Mutex<()>,
    wake: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for FrameSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameSlot {
    /// An empty slot with its own sequence counter.
    pub fn new() -> Self {
        Self::with_sequence(Arc::new(AtomicU64::new(0)))
    }

    /// An empty slot numbering its frames from a counter shared with other slots, so sequence
    /// numbers stay unique across them.
    pub fn with_sequence(sequence: Arc<AtomicU64>) -> Self {
        Self {
            latest: ArcSwapOption::const_empty(),
            confirmed: AtomicU64::new(0),
            published: AtomicU64::new(0),
            sequence,
            epoch: Instant::now(),
            pool: Mutex::new(Vec::with_capacity(POOL_CAPACITY + 1)),
            waiters: AtomicUsize::new(0),
            gate: Mutex::new(()),
            wake: Condvar::new(),
        }
    }

    fn stamp(&self, at: Instant) -> u64 {
        let nanos = at.saturating_duration_since(self.epoch).as_nanos();
        u64::try_from(nanos).unwrap_or(u64::MAX - 1) + 1
    }

    /// The newest frame, if any has been published. Never blocks.
    #[inline]
    pub fn latest(&self) -> Option<Frame> {
        self.latest.load().as_deref().cloned()
    }

    /// The sequence number of the newest frame without touching its reference count.
    #[inline]
    pub fn latest_sequence(&self) -> Option<u64> {
        self.latest.load().as_deref().map(|f| f.sequence)
    }

    /// Number of frames published so far.
    pub fn published(&self) -> u64 {
        self.published.load(Ordering::Relaxed)
    }

    /// The most recent instant at which the latest frame was known to match the screen.
    pub fn confirmed_at(&self) -> Option<Instant> {
        match self.confirmed.load(Ordering::Acquire) {
            0 => None,
            stamp => Some(self.epoch + Duration::from_nanos(stamp - 1)),
        }
    }

    /// Publish a new frame. `fill` receives a buffer of `meta.stride * meta.height` bytes with
    /// unspecified contents and must write every pixel. Returns the frame's sequence number.
    pub fn publish(&self, meta: FrameMeta, fill: impl FnOnce(&mut [u8])) -> u64 {
        assert!(meta.stride >= meta.width as usize * 4, "stride smaller than a row");
        let mut data = self.take_buffer(meta.stride * meta.height as usize);
        fill(Arc::get_mut(&mut data).expect("pooled buffers are checked to be unshared"));

        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let captured_at = SystemTime::now()
            .checked_sub(meta.displayed_at.elapsed())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let frame = Frame {
            width: meta.width,
            height: meta.height,
            stride: meta.stride,
            format: meta.format,
            bounds: meta.bounds,
            data,
            captured_at,
            sequence,
        };
        let retired = self.latest.swap(Some(Arc::new(frame)));
        self.published.fetch_add(1, Ordering::Relaxed);
        self.recycle(retired);
        self.confirm(meta.displayed_at);
        sequence
    }

    /// Record that the latest frame still matched the screen at `at`, and wake waiters.
    pub fn confirm(&self, at: Instant) {
        self.confirmed.fetch_max(self.stamp(at), Ordering::AcqRel);
        self.notify();
    }

    /// Wake every waiter so it re-evaluates its condition (used when a stream stops).
    pub fn notify(&self) {
        if self.waiters.load(Ordering::SeqCst) > 0 {
            // Taking the gate orders this wake-up after a waiter's check-then-sleep.
            drop(lock(&self.gate));
            self.wake.notify_all();
        }
    }

    /// Whether the slot holds a frame known to be current at or after `after`. Never blocks.
    #[inline]
    pub fn is_confirmed(&self, after: Instant) -> bool {
        self.confirmed.load(Ordering::Acquire) >= self.stamp(after) && self.latest.load().is_some()
    }

    /// Block until the slot holds a frame known to be current at or after `after`, or until
    /// `timeout` passes. Returns whether the condition was met.
    pub fn wait_confirmed(&self, after: Instant, timeout: Duration) -> bool {
        self.wait_until(timeout, || self.is_confirmed(after))
    }

    /// Block until `ready` returns true (re-checked after every publish, confirm or notify) or
    /// `timeout` passes. Returns the final value of `ready`. `ready` must not block on this
    /// slot.
    pub fn wait_until(&self, timeout: Duration, ready: impl Fn() -> bool) -> bool {
        if ready() {
            return true;
        }
        let deadline = Instant::now() + timeout;
        self.waiters.fetch_add(1, Ordering::SeqCst);
        let mut guard = lock(&self.gate);
        let met = loop {
            if ready() {
                break true;
            }
            let now = Instant::now();
            if now >= deadline {
                break false;
            }
            guard = self
                .wake
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        };
        drop(guard);
        self.waiters.fetch_sub(1, Ordering::SeqCst);
        met
    }

    /// Drop the held frame and pooled buffers (the confirmation time is kept).
    pub fn clear(&self) {
        self.latest.store(None);
        lock(&self.pool).clear();
    }

    /// A buffer of exactly `len` bytes that nobody else references.
    fn take_buffer(&self, len: usize) -> Arc<[u8]> {
        let mut pool = lock(&self.pool);
        pool.retain(|buffer| buffer.len() == len);
        if let Some(index) = pool.iter_mut().position(|buffer| Arc::get_mut(buffer).is_some()) {
            return pool.swap_remove(index);
        }
        drop(pool);
        pixels::zeroed(len)
    }

    fn recycle(&self, retired: Option<Arc<Frame>>) {
        // A reader caught mid-`latest()` keeps the `Arc<Frame>` alive; that buffer is simply
        // not recycled.
        let Some(frame) = retired.and_then(|frame| Arc::try_unwrap(frame).ok()) else {
            return;
        };
        let mut pool = lock(&self.pool);
        if pool.len() >= POOL_CAPACITY {
            // Prefer evicting a buffer a reader still holds; it cannot be reused anyway.
            let index = pool.iter_mut().position(|b| Arc::get_mut(b).is_none()).unwrap_or(0);
            pool.swap_remove(index);
        }
        pool.push(frame.data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(width: u32, height: u32) -> FrameMeta {
        FrameMeta {
            width,
            height,
            stride: width as usize * 4,
            format: PixelFormat::Bgra8,
            bounds: Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
            displayed_at: Instant::now(),
        }
    }

    #[test]
    fn empty_slot_has_nothing() {
        let slot = FrameSlot::new();
        assert!(slot.latest().is_none());
        assert!(slot.latest_sequence().is_none());
        assert!(slot.confirmed_at().is_none());
        assert_eq!(slot.published(), 0);
        assert!(!slot.wait_confirmed(Instant::now(), Duration::from_millis(5)));
    }

    #[test]
    fn publish_replaces_the_frame_and_numbers_it() {
        let slot = FrameSlot::new();
        let before = SystemTime::now();
        assert_eq!(slot.publish(meta(4, 2), |b| b.fill(1)), 1);
        let first = slot.latest().unwrap();
        assert_eq!((first.width, first.height, first.stride, first.sequence), (4, 2, 16, 1));
        assert!(first.data.iter().all(|&b| b == 1));
        assert!(first.captured_at >= before - Duration::from_millis(50));
        assert!(first.captured_at <= SystemTime::now());

        assert_eq!(slot.publish(meta(4, 2), |b| b.fill(2)), 2);
        let second = slot.latest().unwrap();
        assert_eq!(second.sequence, 2);
        assert!(second.data.iter().all(|&b| b == 2));
        // A frame handed out earlier is immutable.
        assert!(first.data.iter().all(|&b| b == 1));
        assert_eq!(slot.published(), 2);
        assert_eq!(slot.latest_sequence(), Some(2));
    }

    #[test]
    fn repeated_reads_share_one_buffer() {
        let slot = FrameSlot::new();
        slot.publish(meta(8, 8), |b| b.fill(7));
        let (a, b) = (slot.latest().unwrap(), slot.latest().unwrap());
        assert!(Arc::ptr_eq(&a.data, &b.data));
        assert_eq!(a.sequence, b.sequence);
    }

    #[test]
    fn buffers_are_recycled_when_no_reader_holds_them() {
        let slot = FrameSlot::new();
        slot.publish(meta(16, 16), |b| b.fill(1));
        let first = slot.latest().unwrap().data.as_ptr();
        slot.publish(meta(16, 16), |b| b.fill(2)); // retires buffer 1 into the pool
        slot.publish(meta(16, 16), |b| b.fill(3)); // reuses buffer 1
        let third = slot.latest().unwrap();
        assert_eq!(third.data.as_ptr(), first, "third frame should reuse the first buffer");
        assert!(third.data.iter().all(|&b| b == 3));
    }

    #[test]
    fn buffers_held_by_readers_are_never_overwritten() {
        let slot = FrameSlot::new();
        let mut held = Vec::new();
        for value in 1..=8u8 {
            slot.publish(meta(16, 16), |b| b.fill(value));
            held.push((value, slot.latest().unwrap()));
        }
        for (value, frame) in &held {
            assert!(frame.data.iter().all(|b| b == value), "frame {value} was clobbered");
        }
        let pointers: std::collections::HashSet<_> = held.iter().map(|(_, f)| f.data.as_ptr()).collect();
        assert_eq!(pointers.len(), held.len());
    }

    #[test]
    fn a_size_change_drops_mismatched_buffers() {
        let slot = FrameSlot::new();
        slot.publish(meta(16, 16), |b| b.fill(1));
        slot.publish(meta(16, 16), |b| b.fill(2));
        slot.publish(meta(8, 4), |b| {
            assert_eq!(b.len(), 8 * 4 * 4);
            b.fill(3);
        });
        let frame = slot.latest().unwrap();
        assert_eq!((frame.width, frame.height, frame.data.len()), (8, 4, 128));
        slot.publish(meta(8, 4), |b| b.fill(4));
        assert!(lock(&slot.pool).iter().all(|b| b.len() == 128));
    }

    #[test]
    fn shared_sequence_is_unique_across_slots() {
        let counter = Arc::new(AtomicU64::new(0));
        let (a, b) = (FrameSlot::with_sequence(counter.clone()), FrameSlot::with_sequence(counter));
        assert_eq!(a.publish(meta(1, 1), |b| b.fill(0)), 1);
        assert_eq!(b.publish(meta(1, 1), |b| b.fill(0)), 2);
        assert_eq!(a.publish(meta(1, 1), |b| b.fill(0)), 3);
    }

    #[test]
    fn confirm_extends_freshness_without_a_new_frame() {
        let slot = FrameSlot::new();
        slot.publish(meta(2, 2), |b| b.fill(9));
        let published = slot.confirmed_at().unwrap();
        let later = Instant::now() + Duration::from_millis(1);
        assert!(!slot.wait_confirmed(later, Duration::ZERO));
        slot.confirm(later);
        assert!(slot.wait_confirmed(later, Duration::ZERO));
        assert!(slot.confirmed_at().unwrap() > published);
        assert_eq!(slot.latest().unwrap().sequence, 1, "confirm must not mint a frame");
        // Confirmation never moves backwards.
        slot.confirm(published);
        assert!(slot.wait_confirmed(later, Duration::ZERO));
    }

    #[test]
    fn confirm_alone_does_not_satisfy_a_wait_on_an_empty_slot() {
        let slot = FrameSlot::new();
        slot.confirm(Instant::now() + Duration::from_secs(1));
        assert!(!slot.wait_confirmed(Instant::now(), Duration::from_millis(1)));
    }

    #[test]
    fn wait_confirmed_wakes_on_a_later_publish() {
        let slot = Arc::new(FrameSlot::new());
        slot.publish(meta(2, 2), |b| b.fill(1));
        let asked = Instant::now();
        let producer = {
            let slot = slot.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                slot.publish(meta(2, 2), |b| b.fill(2));
            })
        };
        assert!(slot.wait_confirmed(asked, Duration::from_secs(5)));
        assert!(asked.elapsed() < Duration::from_secs(4), "waiter was not woken");
        assert_eq!(slot.latest().unwrap().sequence, 2);
        producer.join().unwrap();
    }

    #[test]
    fn wait_confirmed_ignores_frames_displayed_before_the_request() {
        let slot = FrameSlot::new();
        let stale = Instant::now();
        std::thread::sleep(Duration::from_millis(2));
        let asked = Instant::now();
        // Arrives after the request but shows the screen from before it.
        slot.publish(FrameMeta { displayed_at: stale, ..meta(2, 2) }, |b| b.fill(1));
        assert!(!slot.wait_confirmed(asked, Duration::from_millis(5)));
    }

    #[test]
    fn wait_until_times_out_and_notify_rechecks() {
        let slot = Arc::new(FrameSlot::new());
        let started = Instant::now();
        assert!(!slot.wait_until(Duration::from_millis(15), || false));
        assert!(started.elapsed() >= Duration::from_millis(15));

        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let waker = {
            let (slot, flag) = (slot.clone(), flag.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                flag.store(true, Ordering::SeqCst);
                slot.notify();
            })
        };
        let started = Instant::now();
        assert!(slot.wait_until(Duration::from_secs(5), || flag.load(Ordering::SeqCst)));
        assert!(started.elapsed() < Duration::from_secs(4));
        waker.join().unwrap();
    }

    #[test]
    fn concurrent_readers_always_see_whole_frames() {
        let slot = Arc::new(FrameSlot::new());
        slot.publish(meta(64, 64), |b| b.fill(0));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let (slot, stop) = (slot.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut last = 0;
                    while !stop.load(Ordering::Relaxed) {
                        let frame = slot.latest().unwrap();
                        let first = frame.data[0];
                        assert!(frame.data.iter().all(|&b| b == first), "torn frame");
                        assert!(frame.sequence >= last, "sequence went backwards");
                        last = frame.sequence;
                    }
                })
            })
            .collect();
        for value in 0..2000u32 {
            slot.publish(meta(64, 64), |b| b.fill(value as u8));
        }
        stop.store(true, Ordering::Relaxed);
        readers.into_iter().for_each(|r| r.join().unwrap());
    }

    #[test]
    fn clear_empties_the_slot() {
        let slot = FrameSlot::new();
        slot.publish(meta(2, 2), |b| b.fill(1));
        slot.clear();
        assert!(slot.latest().is_none());
        assert_eq!(slot.publish(meta(2, 2), |b| b.fill(2)), 2);
    }
}
