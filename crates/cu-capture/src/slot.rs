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

/// Pixels that stay where the capture system put them until somebody asks for them.
///
/// A producer hands one to [`FrameSlot::publish_lazy`] instead of copying every frame; the slot
/// copies at most once per frame, when a reader first wants it, or not at all when readers use
/// [`FrameSlot::with_latest`].
pub trait PixelSource: Send + Sync {
    /// Write the frame into `out`, laid out as the [`FrameMeta`] given to
    /// [`FrameSlot::publish_lazy`] (`meta.stride * meta.height` bytes). Returns false if the
    /// pixels can no longer be read; `out` is then discarded.
    fn fill(&self, out: &mut [u8]) -> bool;

    /// Lend the pixels in their native layout to `visit` without copying. `layout` describes
    /// them (it may differ from the published meta in stride and channel order). Returns false,
    /// without calling `visit`, if the pixels can no longer be read.
    fn lend(&self, visit: &mut dyn FnMut(&FrameMeta, &[u8])) -> bool;
}

/// A frame whose pixels are borrowed for the duration of a call, see
/// [`FrameSlot::with_latest`] and [`ScreenCapturer::with_frame`](crate::ScreenCapturer::with_frame).
#[derive(Debug, Clone, Copy)]
pub struct FrameView<'a> {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes per row; may exceed `width * 4`.
    pub stride: usize,
    pub format: PixelFormat,
    /// The region of the global point space the frame covers.
    pub bounds: Rect,
    /// When the pixels were on screen.
    pub captured_at: SystemTime,
    /// Same numbering as [`Frame::sequence`].
    pub sequence: u64,
    /// At least `stride * (height - 1) + width * 4` bytes.
    pub data: &'a [u8],
}

impl<'a> FrameView<'a> {
    /// A view of an owned frame.
    pub fn of(frame: &'a Frame) -> Self {
        Self {
            width: frame.width,
            height: frame.height,
            stride: frame.stride,
            format: frame.format,
            bounds: frame.bounds,
            captured_at: frame.captured_at,
            sequence: frame.sequence,
            data: &frame.data,
        }
    }

    /// The pixels of row `y`, without padding.
    #[inline]
    pub fn row(&self, y: u32) -> &'a [u8] {
        let start = y as usize * self.stride;
        &self.data[start..start + self.width as usize * 4]
    }

    /// The pixel at (`x`, `y`) as `[r, g, b, a]` regardless of the stored format.
    #[inline]
    pub fn rgba(&self, x: u32, y: u32) -> [u8; 4] {
        let i = y as usize * self.stride + x as usize * 4;
        let p = &self.data[i..i + 4];
        match self.format {
            PixelFormat::Rgba8 => [p[0], p[1], p[2], p[3]],
            PixelFormat::Bgra8 => [p[2], p[1], p[0], p[3]],
        }
    }

    /// Copy the view into an owned, tightly packed frame.
    pub fn to_frame(&self) -> Frame {
        let stride = self.width as usize * 4;
        let mut data = pixels::zeroed(stride * self.height as usize);
        let out = Arc::get_mut(&mut data).expect("fresh buffer is unique");
        pixels::copy_rows(self.data, self.stride, out, stride, self.width, self.height, false);
        Frame {
            width: self.width,
            height: self.height,
            stride,
            format: self.format,
            bounds: self.bounds,
            data,
            captured_at: self.captured_at,
            sequence: self.sequence,
        }
    }
}

/// A published frame whose pixels have not been copied yet.
struct Lazy {
    meta: FrameMeta,
    sequence: u64,
    captured_at: SystemTime,
    source: Box<dyn PixelSource>,
}

impl std::fmt::Debug for Lazy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lazy").field("meta", &self.meta).field("sequence", &self.sequence).finish()
    }
}

/// Holds the newest frame from one producer for any number of readers.
///
/// * [`latest`](Self::latest) is wait-free for readers: no lock, no syscall, no copy — it hands
///   out a [`Frame`] sharing the published pixel buffer.
/// * [`publish`](Self::publish) writes straight into a recycled buffer when no reader still
///   holds it, so a steady stream allocates nothing after warm-up.
/// * [`publish_lazy`](Self::publish_lazy) defers the copy: the producer only parks a
///   [`PixelSource`], the first [`latest`](Self::latest) of that frame copies it (later ones
///   share the copy) and [`with_latest`](Self::with_latest) reads it in place.
/// * A producer that has nothing new to show calls [`confirm`](Self::confirm) so readers can
///   tell "unchanged" from "stalled"; [`wait_confirmed`](Self::wait_confirmed) blocks until the
///   slot reflects the screen at or after a given instant.
///
/// One thread publishes at a time (a serial dispatch queue); readers are unrestricted.
#[derive(Debug)]
pub struct FrameSlot {
    latest: ArcSwapOption<Frame>,
    /// The newest frame when it was published lazily; takes precedence over `latest`, which
    /// then holds its copy once somebody asked for one.
    pending: ArcSwapOption<Lazy>,
    /// Serialises copying a pending frame.
    materializing: Mutex<()>,
    copies: Arc<AtomicU64>,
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
        Self::with_counters(sequence, Arc::new(AtomicU64::new(0)))
    }

    /// Like [`with_sequence`](Self::with_sequence), also sharing the on-demand copy counter.
    pub(crate) fn with_counters(sequence: Arc<AtomicU64>, copies: Arc<AtomicU64>) -> Self {
        Self {
            latest: ArcSwapOption::const_empty(),
            pending: ArcSwapOption::const_empty(),
            materializing: Mutex::new(()),
            copies,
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

    /// The newest frame, if any has been published.
    ///
    /// Never blocks for eagerly published frames. The first call after a
    /// [`publish_lazy`](Self::publish_lazy) copies that frame (concurrent callers wait for the
    /// one copy); later calls share it.
    #[inline]
    pub fn latest(&self) -> Option<Frame> {
        let pending = self.pending.load();
        let Some(lazy) = pending.as_deref() else {
            return self.latest.load().as_deref().cloned();
        };
        if let Some(frame) = self.latest.load().as_deref() {
            if frame.sequence == lazy.sequence {
                return Some(frame.clone());
            }
        }
        drop(pending);
        self.materialize()
    }

    /// Copy the pending frame out of its source. Falls back to the last copied frame (or
    /// nothing) when the source can no longer be read.
    #[cold]
    fn materialize(&self) -> Option<Frame> {
        let _one_at_a_time = lock(&self.materializing);
        // Always copy the newest pending frame, so `latest` never moves backwards.
        let Some(lazy) = self.pending.load_full() else {
            return self.latest.load().as_deref().cloned();
        };
        if let Some(frame) = self.latest.load().as_deref() {
            if frame.sequence == lazy.sequence {
                return Some(frame.clone());
            }
        }
        let meta = lazy.meta;
        let mut data = self.take_buffer(meta.stride * meta.height as usize);
        if !lazy.source.fill(Arc::get_mut(&mut data).expect("pooled buffers are checked to be unshared")) {
            // Unreadable: forget it (unless a newer one arrived) and serve what we had.
            self.pending.compare_and_swap(&Some(lazy), None);
            return self.latest.load().as_deref().cloned();
        }
        self.copies.fetch_add(1, Ordering::Relaxed);
        let frame = Frame {
            width: meta.width,
            height: meta.height,
            stride: meta.stride,
            format: meta.format,
            bounds: meta.bounds,
            data,
            captured_at: lazy.captured_at,
            sequence: lazy.sequence,
        };
        let retired = self.latest.swap(Some(Arc::new(frame.clone())));
        self.recycle(retired);
        Some(frame)
    }

    /// Run `visit` on the newest frame without copying it, if there is one.
    ///
    /// For a lazily published frame the pixels are read where the capture system keeps them (in
    /// their native layout, which `view.format` and `view.stride` describe); for an eagerly
    /// published one the view borrows the published buffer. Do not block in `visit`: it may
    /// hold a capture buffer the system wants back.
    pub fn with_latest<R>(&self, visit: impl FnOnce(FrameView<'_>) -> R) -> Option<R> {
        let mut visit = Some(visit);
        let mut result = None;
        if let Some(lazy) = self.pending.load_full() {
            let copied = self.latest.load_full().filter(|frame| frame.sequence == lazy.sequence);
            if let Some(frame) = copied {
                return visit.take().map(|visit| visit(FrameView::of(&frame)));
            }
            let lent = lazy.source.lend(&mut |layout, data| {
                if let Some(visit) = visit.take() {
                    result = Some(visit(FrameView {
                        width: layout.width,
                        height: layout.height,
                        stride: layout.stride,
                        format: layout.format,
                        bounds: lazy.meta.bounds,
                        captured_at: lazy.captured_at,
                        sequence: lazy.sequence,
                        data,
                    }));
                }
            });
            if lent {
                return result;
            }
        }
        let frame = self.latest()?;
        visit.take().map(|visit| visit(FrameView::of(&frame)))
    }

    /// The sequence number of the newest frame without touching its reference count.
    #[inline]
    pub fn latest_sequence(&self) -> Option<u64> {
        match self.pending.load().as_deref() {
            Some(lazy) => Some(lazy.sequence),
            None => self.latest.load().as_deref().map(|f| f.sequence),
        }
    }

    /// Whether any frame is held, copied or not.
    #[inline]
    pub fn has_frame(&self) -> bool {
        self.pending.load().is_some() || self.latest.load().is_some()
    }

    /// Number of lazily published frames that were copied because a reader asked for them
    /// (counted across every slot of one capturer).
    pub fn copies(&self) -> u64 {
        self.copies.load(Ordering::Relaxed)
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
        let captured_at =
            SystemTime::now().checked_sub(meta.displayed_at.elapsed()).unwrap_or(SystemTime::UNIX_EPOCH);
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
        if self.pending.load().is_some() {
            self.pending.store(None);
        }
        self.published.fetch_add(1, Ordering::Relaxed);
        self.recycle(retired);
        self.confirm(meta.displayed_at);
        sequence
    }

    /// Publish a new frame without copying it: `source` is kept until the next publish and
    /// read only if somebody asks for the frame. `meta` is the layout
    /// [`PixelSource::fill`] must produce. Returns the frame's sequence number.
    pub fn publish_lazy(&self, meta: FrameMeta, source: Box<dyn PixelSource>) -> u64 {
        assert!(meta.stride >= meta.width as usize * 4, "stride smaller than a row");
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let captured_at =
            SystemTime::now().checked_sub(meta.displayed_at.elapsed()).unwrap_or(SystemTime::UNIX_EPOCH);
        self.pending.store(Some(Arc::new(Lazy { meta, sequence, captured_at, source })));
        // The previous frame's copy (if one was made) goes back to the pool for the next copy.
        if self.latest.load().is_some() {
            let _one_at_a_time = lock(&self.materializing);
            let stale = self.latest.load().as_deref().is_some_and(|frame| frame.sequence != sequence);
            if stale {
                let retired = self.latest.swap(None);
                self.recycle(retired);
            }
        }
        self.published.fetch_add(1, Ordering::Relaxed);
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
        self.confirmed.load(Ordering::Acquire) >= self.stamp(after) && self.has_frame()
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
        // `None`: so far off it cannot be represented, i.e. wait without a deadline.
        let deadline = Instant::now().checked_add(timeout);
        self.waiters.fetch_add(1, Ordering::SeqCst);
        let mut guard = lock(&self.gate);
        let met = loop {
            if ready() {
                break true;
            }
            let left = match deadline {
                Some(deadline) => match deadline.checked_duration_since(Instant::now()) {
                    Some(left) if !left.is_zero() => left,
                    _ => break false,
                },
                None => timeout,
            };
            guard = self.wake.wait_timeout(guard, left).unwrap_or_else(PoisonError::into_inner).0;
        };
        drop(guard);
        self.waiters.fetch_sub(1, Ordering::SeqCst);
        met
    }

    /// Drop the held frame and pooled buffers (the confirmation time is kept).
    pub fn clear(&self) {
        self.pending.store(None);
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
    fn wait_until_accepts_an_unrepresentable_timeout() {
        let slot = Arc::new(FrameSlot::new());
        let producer = {
            let slot = slot.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                slot.publish(meta(2, 2), |b| b.fill(1));
            })
        };
        // Used to panic adding the timeout to `Instant::now()`.
        assert!(slot.wait_until(Duration::MAX, || slot.has_frame()));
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

    /// A lazy source backed by a byte vector, counting how often it is copied or lent.
    struct Bytes {
        value: u8,
        stride: usize,
        height: u32,
        fills: Arc<AtomicU64>,
        lends: Arc<AtomicU64>,
        readable: bool,
    }

    impl PixelSource for Bytes {
        fn fill(&self, out: &mut [u8]) -> bool {
            if self.readable {
                self.fills.fetch_add(1, Ordering::SeqCst);
                out.fill(self.value);
            }
            self.readable
        }

        fn lend(&self, visit: &mut dyn FnMut(&FrameMeta, &[u8])) -> bool {
            if self.readable {
                self.lends.fetch_add(1, Ordering::SeqCst);
                let width = (self.stride / 4) as u32;
                // Native layout: padded rows.
                let layout = FrameMeta { stride: self.stride + 16, ..meta(width, self.height) };
                visit(&layout, &vec![self.value; layout.stride * self.height as usize]);
            }
            self.readable
        }
    }

    fn lazy(slot: &FrameSlot, value: u8, fills: &Arc<AtomicU64>, lends: &Arc<AtomicU64>) -> u64 {
        let m = meta(8, 4);
        let source = Bytes {
            value,
            stride: m.stride,
            height: m.height,
            fills: fills.clone(),
            lends: lends.clone(),
            readable: true,
        };
        slot.publish_lazy(m, Box::new(source))
    }

    #[test]
    fn lazy_frames_are_copied_once_and_only_on_demand() {
        let slot = FrameSlot::new();
        let (fills, lends) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        for value in 1..=5 {
            assert_eq!(lazy(&slot, value, &fills, &lends), u64::from(value));
        }
        assert_eq!(fills.load(Ordering::SeqCst), 0, "nobody asked: nothing is copied");
        assert_eq!((slot.latest_sequence(), slot.published(), slot.copies()), (Some(5), 5, 0));
        assert!(slot.has_frame() && slot.is_confirmed(slot.confirmed_at().unwrap()));

        let (a, b) = (slot.latest().unwrap(), slot.latest().unwrap());
        assert_eq!((a.sequence, a.width, a.height, a.stride), (5, 8, 4, 32));
        assert!(a.data.iter().all(|&v| v == 5));
        assert!(Arc::ptr_eq(&a.data, &b.data), "the copy is shared by later readers");
        assert_eq!((fills.load(Ordering::SeqCst), slot.copies()), (1, 1));

        lazy(&slot, 6, &fills, &lends);
        assert_eq!(fills.load(Ordering::SeqCst), 1);
        assert_eq!(slot.latest().unwrap().sequence, 6);
        assert!(a.data.iter().all(|&v| v == 5), "a frame handed out earlier is untouched");
        assert_eq!(fills.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn lazy_copies_reuse_pooled_buffers() {
        let slot = FrameSlot::new();
        let (fills, lends) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        lazy(&slot, 1, &fills, &lends);
        let first = slot.latest().unwrap().data.as_ptr();
        lazy(&slot, 2, &fills, &lends); // retires the copy of frame 1 into the pool
        let second = slot.latest().unwrap();
        assert_eq!(second.data.as_ptr(), first);
        assert!(second.data.iter().all(|&v| v == 2));
    }

    #[test]
    fn views_borrow_lazy_pixels_without_copying() {
        let slot = FrameSlot::new();
        assert!(slot.with_latest(|_| ()).is_none());
        let (fills, lends) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        lazy(&slot, 9, &fills, &lends);
        let seen = slot
            .with_latest(|view| {
                assert!(view.data.iter().all(|&v| v == 9));
                assert_eq!(view.rgba(7, 3), [9, 9, 9, 9]);
                assert_eq!(view.row(3).len(), 32);
                let owned = view.to_frame();
                assert_eq!((owned.stride, owned.data.len()), (32, 128));
                (view.sequence, view.width, view.height, view.stride, view.bounds)
            })
            .unwrap();
        assert_eq!(seen, (1, 8, 4, 48, meta(8, 4).bounds), "native stride, published bounds");
        assert_eq!((fills.load(Ordering::SeqCst), lends.load(Ordering::SeqCst)), (0, 1));

        // Once a copy exists, views use it rather than locking the source again.
        slot.latest().unwrap();
        assert_eq!(slot.with_latest(|view| view.stride), Some(32));
        assert_eq!(lends.load(Ordering::SeqCst), 1);

        // Eagerly published frames are viewed in place too.
        slot.publish(meta(2, 2), |b| b.fill(4));
        assert_eq!(slot.with_latest(|view| (view.sequence, view.data[0])), Some((2, 4)));
    }

    #[test]
    fn an_unreadable_lazy_frame_falls_back_to_the_last_copy() {
        let slot = FrameSlot::new();
        let counter = Arc::new(AtomicU64::new(0));
        slot.publish(meta(8, 4), |b| b.fill(1));
        let m = meta(8, 4);
        let dead = Bytes {
            value: 2,
            stride: m.stride,
            height: m.height,
            fills: counter.clone(),
            lends: counter.clone(),
            readable: false,
        };
        slot.publish_lazy(m, Box::new(dead));
        assert!(slot.latest().is_none(), "the stale eager frame was retired by the lazy publish");
        assert!(slot.with_latest(|_| ()).is_none());
        assert!(!slot.has_frame());
        // The slot recovers with the next frame.
        lazy(&slot, 3, &counter, &counter);
        assert_eq!(slot.latest().unwrap().sequence, 3);
    }

    #[test]
    fn concurrent_readers_of_lazy_frames_never_go_backwards() {
        let slot = Arc::new(FrameSlot::new());
        let (fills, lends) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        lazy(&slot, 0, &fills, &lends);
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
            lazy(&slot, value as u8, &fills, &lends);
        }
        stop.store(true, Ordering::Relaxed);
        readers.into_iter().for_each(|r| r.join().unwrap());
        assert!(fills.load(Ordering::SeqCst) <= 2001);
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
