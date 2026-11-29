//! ScreenCaptureKit: shareable-content lookup, persistent display streams, one-shot captures.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use cu_core::{DisplayInfo, Error, Frame, Permission, PixelFormat, Rect, Result};
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{available, define_class, msg_send, AnyThread, DefinedClass};
use objc2_core_foundation::{CFDictionary, CFRetained};
use objc2_core_graphics::kCGColorSpaceSRGB;
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_foundation::{NSArray, NSError, NSNumber, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCRunningApplication, SCScreenshotManager, SCShareableContent,
    SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamFrameInfoDisplayTime, SCStreamFrameInfoStatus,
    SCStreamOutput, SCStreamOutputType, SCWindow,
};

use super::{clock, pixel_buffer};
use crate::config::{CaptureConfig, ColorSpace};
use crate::slot::FrameSlot;
use crate::stats::{bump, set_duration, Counters};

/// `SCStreamErrorUserDeclined`: the user has not granted Screen Recording.
const SC_ERROR_USER_DECLINED: isize = -3801;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An Objective-C object that may be used from any thread.
///
/// ScreenCaptureKit's content, filter, configuration and stream objects are documented for use
/// from arbitrary queues (its own callbacks arrive on private queues); the bindings just do not
/// encode that.
struct Shared<T: ?Sized>(Retained<T>);
// SAFETY: see the type's documentation; only immutable snapshot objects and SCStream (which
// serialises internally) are ever wrapped.
unsafe impl<T: ?Sized> Send for Shared<T> {}
unsafe impl<T: ?Sized> Sync for Shared<T> {}

/// A sample buffer handed across a completion handler.
struct SharedSample(CFRetained<CMSampleBuffer>);
// SAFETY: CMSampleBuffer is immutable once delivered and CoreMedia objects are thread-safe to
// retain, read and release.
unsafe impl Send for SharedSample {}

fn error_from_ns(error: *mut NSError, what: &str) -> Error {
    // SAFETY: a non-null error passed to a completion handler is a valid NSError for the
    // duration of the call.
    match unsafe { error.as_ref() } {
        Some(error) if error.code() == SC_ERROR_USER_DECLINED => {
            Error::PermissionDenied(Permission::ScreenRecording)
        }
        Some(error) => Error::platform(error.code() as i64, format!("{what}: {}", error.localizedDescription())),
        None => Error::other(format!("{what}: failed without an error")),
    }
}

fn error_from_retained(error: &NSError, what: &str) -> Error {
    error_from_ns(error as *const NSError as *mut NSError, what)
}

fn wait<T>(rx: &std::sync::mpsc::Receiver<T>, timeout: Duration, what: &str) -> Result<T> {
    rx.recv_timeout(timeout).map_err(|e| match e {
        RecvTimeoutError::Timeout => Error::Timeout(timeout, what.to_owned()),
        RecvTimeoutError::Disconnected => Error::other(format!("{what}: completion handler was dropped")),
    })
}

// ---------------------------------------------------------------------------------------------
// Shareable content
// ---------------------------------------------------------------------------------------------

/// The displays, windows and applications ScreenCaptureKit lets us capture, as of the last
/// refresh. Looked up by id when building content filters.
#[derive(Default)]
pub(crate) struct ContentCache {
    inner: Mutex<Content>,
}

#[derive(Default)]
struct Content {
    displays: HashMap<u32, Shared<SCDisplay>>,
    windows: HashMap<u32, Shared<SCWindow>>,
    own_app: Option<Shared<SCRunningApplication>>,
}

impl ContentCache {
    /// Forget everything (after a display reconfiguration).
    pub fn clear(&self) {
        *lock(&self.inner) = Content::default();
    }

    fn refresh(&self, content: &mut Content, timeout: Duration) -> Result<()> {
        let (tx, rx) = sync_channel(1);
        let handler = RcBlock::new(move |shareable: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: a non-null content pointer is a valid object we may retain.
            let result = match unsafe { Retained::retain(shareable) } {
                Some(shareable) => Ok(Shared(shareable)),
                None => Err(error_from_ns(error, "listing shareable content")),
            };
            let _ = tx.try_send(result);
        });
        // SAFETY: the handler has the signature the method expects and is copied by the callee.
        unsafe {
            SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
                false, false, &handler,
            );
        }
        let shareable = wait(&rx, timeout, "listing shareable content")??.0;
        let pid = std::process::id() as i32;
        // SAFETY: plain property reads on an immutable snapshot.
        unsafe {
            content.displays = shareable.displays().iter().map(|d| (d.displayID(), Shared(d))).collect();
            content.windows = shareable.windows().iter().map(|w| (w.windowID(), Shared(w))).collect();
            content.own_app = shareable.applications().iter().find(|a| a.processID() == pid).map(Shared);
        }
        Ok(())
    }

    /// A filter capturing one whole display, optionally without this process's windows.
    fn display_filter(&self, display: u32, exclude_own: bool, timeout: Duration) -> Result<Shared<SCContentFilter>> {
        let mut content = lock(&self.inner);
        if !content.displays.contains_key(&display) {
            self.refresh(&mut content, timeout)?;
        }
        let sc_display = content
            .displays
            .get(&display)
            .ok_or_else(|| Error::NotFound(format!("display {display} is not capturable")))?;
        let no_windows = NSArray::<SCWindow>::new();
        // SAFETY: all arguments are live objects of the expected classes.
        let filter = unsafe {
            match content.own_app.as_ref().filter(|_| exclude_own) {
                Some(app) => SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                    SCContentFilter::alloc(),
                    &sc_display.0,
                    &NSArray::from_slice(&[&*app.0]),
                    &no_windows,
                ),
                None => SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &sc_display.0,
                    &no_windows,
                ),
            }
        };
        Ok(Shared(filter))
    }

    /// A filter capturing one window on its own, independent of what covers it.
    fn window_filter(&self, window: u32, timeout: Duration) -> Result<Shared<SCContentFilter>> {
        let mut content = lock(&self.inner);
        if !content.windows.contains_key(&window) {
            self.refresh(&mut content, timeout)?;
        }
        let sc_window = content
            .windows
            .get(&window)
            .ok_or_else(|| Error::NotFound(format!("window {window} is not capturable")))?;
        // SAFETY: `sc_window` is a live SCWindow.
        let filter =
            unsafe { SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &sc_window.0) };
        Ok(Shared(filter))
    }

    /// Drop a cached window (it disappeared or a capture of it failed).
    fn forget_window(&self, window: u32) {
        lock(&self.inner).windows.remove(&window);
    }
}

// ---------------------------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------------------------

fn configuration(width: u32, height: u32, show_cursor: bool, config: &CaptureConfig) -> Retained<SCStreamConfiguration> {
    // SAFETY: setters on a freshly created configuration object with in-range values.
    unsafe {
        let c = SCStreamConfiguration::new();
        c.setWidth(width as usize);
        c.setHeight(height as usize);
        c.setMinimumFrameInterval(CMTime::new(1, config.max_fps.clamp(1, 240) as i32));
        c.setPixelFormat(pixel_buffer::PIXEL_FORMAT_BGRA);
        c.setShowsCursor(show_cursor);
        c.setQueueDepth(config.queue_depth.clamp(3, 8) as isize);
        c.setScalesToFit(true);
        if available!(macos = 14.0) {
            // Fill the requested size exactly instead of letterboxing a rounding-error sliver,
            // and keep window captures the size of the window (no shadow margin).
            c.setPreservesAspectRatio(false);
            c.setIgnoreShadowsSingleWindow(true);
        }
        if config.color_space == ColorSpace::Srgb {
            c.setColorSpaceName(kCGColorSpaceSRGB);
        }
        c
    }
}

// ---------------------------------------------------------------------------------------------
// Sample inspection
// ---------------------------------------------------------------------------------------------

/// Status and display time (mach absolute time) attached to a stream sample.
fn frame_info(sample: &CMSampleBuffer) -> (Option<SCFrameStatus>, Option<u64>) {
    // SAFETY: `sample` is a live sample buffer; `false` means no array is created on demand.
    let Some(attachments) = (unsafe { sample.sample_attachments_array(false) }) else {
        return (None, None);
    };
    if attachments.count() < 1 {
        return (None, None);
    }
    // SAFETY: index 0 is in range and holds a CFDictionary kept alive by `attachments`.
    let Some(info) = (unsafe { attachments.value_at_index(0).cast::<CFDictionary>().as_ref() }) else {
        return (None, None);
    };
    let number = |key: &'static NSString| -> Option<Retained<NSNumber>> {
        // SAFETY: NSString keys are toll-free bridged to the CFString keys of this dictionary;
        // values are CF objects, which are valid Objective-C objects we may retain.
        let value = unsafe { info.value(key as *const NSString as *const c_void) } as *mut AnyObject;
        unsafe { Retained::retain(value) }?.downcast::<NSNumber>().ok()
    };
    // SAFETY: reading immutable extern constants.
    let (status_key, time_key) = unsafe { (SCStreamFrameInfoStatus, SCStreamFrameInfoDisplayTime) };
    (
        number(status_key).map(|n| SCFrameStatus(n.integerValue())),
        number(time_key).map(|n| n.unsignedLongLongValue()),
    )
}

fn presentation_instant(sample: &CMSampleBuffer) -> Option<Instant> {
    // SAFETY: plain accessors on a live sample buffer.
    let time = unsafe { sample.presentation_time_stamp() };
    if !time.flags.contains(CMTimeFlags::Valid) || time.timescale <= 0 {
        return None;
    }
    clock::instant_from_host_seconds(time.value as f64 / f64::from(time.timescale))
}

// ---------------------------------------------------------------------------------------------
// Streams
// ---------------------------------------------------------------------------------------------

pub(crate) const STATE_RUNNING: u8 = 1;
pub(crate) const STATE_STOPPED: u8 = 2;
pub(crate) const STATE_FAILED: u8 = 3;

/// What identifies a stream: one display at one output size with or without the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct StreamKey {
    pub display: u32,
    pub width: u32,
    pub height: u32,
    pub show_cursor: bool,
}

/// State shared between a stream's callback object and the capturer.
pub(crate) struct StreamShared {
    pub key: StreamKey,
    /// Bounds of the display in global points when the stream was started.
    pub bounds: Rect,
    /// Pixels per point of the display when the stream was started.
    pub scale: f64,
    pub slot: FrameSlot,
    state: AtomicU8,
    /// Nanoseconds since `epoch` of the last capture served from this stream.
    last_access: AtomicU64,
    epoch: Instant,
    format: PixelFormat,
    frame_interval: Duration,
    idle_stop: Option<Duration>,
    counters: Arc<Counters>,
    error: Mutex<Option<String>>,
}

impl StreamShared {
    /// Whether this stream was started for `display` as it is laid out now.
    pub fn matches(&self, display: &DisplayInfo) -> bool {
        display.id.0 == self.key.display && display.bounds == self.bounds && display.scale == self.scale
    }

    pub fn is_running(&self) -> bool {
        self.state.load(Ordering::Acquire) == STATE_RUNNING
    }

    /// Note that a capture was just served, keeping the stream from idling out.
    #[inline]
    pub fn touch(&self, now: Instant) {
        let nanos = now.saturating_duration_since(self.epoch).as_nanos() as u64;
        self.last_access.store(nanos, Ordering::Relaxed);
    }

    pub fn last_access(&self) -> u64 {
        self.last_access.load(Ordering::Relaxed)
    }

    /// The reason the stream stopped, if it failed.
    pub fn error(&self) -> Option<String> {
        lock(&self.error).clone()
    }

    fn idle_for(&self, now: Instant) -> Duration {
        let nanos = now.saturating_duration_since(self.epoch).as_nanos() as u64;
        Duration::from_nanos(nanos.saturating_sub(self.last_access()))
    }

    /// Leave the running state. Returns false if something else already ended the stream.
    fn finish(&self, state: u8) -> bool {
        let ended = self
            .state
            .compare_exchange(STATE_RUNNING, state, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if ended {
            self.slot.clear();
            self.slot.notify();
        }
        ended
    }

    /// Handle one sample from the stream's queue.
    fn on_sample(&self, stream: &SCStream, sample: &CMSampleBuffer) {
        if !self.is_running() {
            return;
        }
        let arrival = Instant::now();
        let (status, display_time) = frame_info(sample);
        let displayed_at = clock::display_instant(
            [display_time.map(clock::instant_from_mach), presentation_instant(sample)],
            arrival,
            self.frame_interval,
        );
        // A sample without a status attachment but with pixels is a complete frame.
        let status = status.unwrap_or(SCFrameStatus::Complete);
        // SAFETY: plain accessor on a live sample buffer.
        let image = unsafe { sample.image_buffer() };
        match (status, image) {
            (SCFrameStatus::Complete | SCFrameStatus::Started, Some(image)) => {
                match pixel_buffer::publish(&self.slot, &image, self.bounds, self.format, displayed_at) {
                    Ok(_) => {
                        let done = Instant::now();
                        bump(&self.counters.frames_received);
                        set_duration(&self.counters.last_copy_time, done - arrival);
                        set_duration(&self.counters.last_frame_latency, done.saturating_duration_since(displayed_at));
                    }
                    Err(_) => bump(&self.counters.frames_rejected),
                }
            }
            (SCFrameStatus::Idle, _) => {
                // Nothing changed on screen: the frame we hold is still current.
                bump(&self.counters.idle_frames);
                self.slot.confirm(displayed_at);
            }
            _ => {}
        }
        if self.idle_stop.is_some_and(|limit| self.idle_for(arrival) > limit) && self.finish(STATE_STOPPED) {
            bump(&self.counters.streams_stopped);
            // SAFETY: stopping is asynchronous and allowed from the sample queue.
            unsafe { stream.stopCaptureWithCompletionHandler(None) };
        }
    }

    fn on_stopped(&self, error: &NSError) {
        *lock(&self.error) = Some(error_from_retained(error, "stream stopped").to_string());
        if self.finish(STATE_FAILED) {
            bump(&self.counters.stream_errors);
        }
    }
}

struct OutputIvars {
    shared: Arc<StreamShared>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and `StreamOutput` does not implement
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "CUCaptureStreamOutput"]
    #[ivars = OutputIvars]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output(&self, stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind == SCStreamOutputType::Screen {
                self.ivars().shared.on_sample(stream, sample);
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop(&self, _stream: &SCStream, error: &NSError) {
            self.ivars().shared.on_stopped(error);
        }
    }
);

impl StreamOutput {
    fn new(shared: Arc<StreamShared>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars { shared });
        // SAFETY: NSObject's `init` is the designated initialiser of the superclass.
        unsafe { msg_send![super(this), init] }
    }
}

/// A running ScreenCaptureKit stream for one display. Stops when dropped.
pub(crate) struct Stream {
    pub shared: Arc<StreamShared>,
    stream: Shared<SCStream>,
    /// The stream holds its delegate weakly; this keeps the callback object alive.
    _output: Shared<StreamOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Stream {
    /// Start capturing `key.display` and wait for its first frame.
    pub fn start(
        key: StreamKey,
        display: &DisplayInfo,
        config: &CaptureConfig,
        content: &ContentCache,
        counters: Arc<Counters>,
        sequence: Arc<AtomicU64>,
    ) -> Result<Self> {
        clock::init();
        let filter = content.display_filter(key.display, config.exclude_own_windows, config.timeout)?;
        let stream_config = configuration(key.width, key.height, key.show_cursor, config);
        let epoch = Instant::now();
        let shared = Arc::new(StreamShared {
            key,
            bounds: display.bounds,
            scale: display.scale,
            slot: FrameSlot::with_sequence(sequence),
            state: AtomicU8::new(STATE_RUNNING),
            last_access: AtomicU64::new(0),
            epoch,
            format: config.pixel_format,
            frame_interval: config.frame_interval(),
            idle_stop: config.idle_stop,
            counters: counters.clone(),
            error: Mutex::new(None),
        });
        let output = StreamOutput::new(shared.clone());
        let attr = DispatchQueueAttr::with_qos_class(DispatchQueueAttr::SERIAL, DispatchQoS::UserInteractive, 0);
        let queue = DispatchQueue::new("cu-capture.stream", Some(&attr));

        // SAFETY: filter, configuration and delegate are live objects of the expected types.
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter.0,
                &stream_config,
                Some(ProtocolObject::from_ref(&*output)),
            )
        };
        // SAFETY: `output` implements SCStreamOutput and `queue` is a serial queue, so samples
        // are delivered one at a time.
        unsafe {
            stream.addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&*output),
                SCStreamOutputType::Screen,
                Some(&queue),
            )
        }
        .map_err(|e| error_from_retained(&e, "adding stream output"))?;

        let (tx, rx) = sync_channel(1);
        let started = RcBlock::new(move |error: *mut NSError| {
            let result = if error.is_null() { Ok(()) } else { Err(error_from_ns(error, "starting stream")) };
            let _ = tx.try_send(result);
        });
        // SAFETY: the handler matches the expected signature and is copied by the callee.
        unsafe { stream.startCaptureWithCompletionHandler(Some(&started)) };
        let this = Self { shared, stream: Shared(stream), _output: Shared(output), _queue: queue };
        // On any failure below `this` is dropped, which stops the stream.
        wait(&rx, config.timeout, "starting stream")??;
        bump(&counters.streams_started);

        let shared = &this.shared;
        let got_frame =
            shared.slot.wait_until(config.timeout, || shared.slot.latest_sequence().is_some() || !shared.is_running());
        if !shared.is_running() {
            return Err(Error::other(shared.error().unwrap_or_else(|| "stream stopped while starting".into())));
        }
        if !got_frame {
            return Err(Error::Timeout(config.timeout, "waiting for the first stream frame".into()));
        }
        Ok(this)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if self.shared.finish(STATE_STOPPED) {
            bump(&self.shared.counters.streams_stopped);
            // SAFETY: stopping a started stream; completion is not needed.
            unsafe { self.stream.0.stopCaptureWithCompletionHandler(None) };
        }
    }
}

// ---------------------------------------------------------------------------------------------
// One-shot captures
// ---------------------------------------------------------------------------------------------

/// Whether `SCScreenshotManager` exists on this system.
pub(crate) fn has_screenshot_manager() -> bool {
    available!(macos = 14.0)
}

fn screenshot(
    filter: &SCContentFilter,
    configuration: &SCStreamConfiguration,
    timeout: Duration,
) -> Result<CFRetained<CMSampleBuffer>> {
    let (tx, rx) = sync_channel(1);
    let handler = RcBlock::new(move |sample: *mut CMSampleBuffer, error: *mut NSError| {
        let result = match NonNull::new(sample) {
            // SAFETY: a non-null sample is a valid CMSampleBuffer we may retain.
            Some(sample) => Ok(SharedSample(unsafe { CFRetained::retain(sample) })),
            None => Err(error_from_ns(error, "taking screenshot")),
        };
        let _ = tx.try_send(result);
    });
    // SAFETY: live arguments; the handler matches the expected signature.
    unsafe {
        SCScreenshotManager::captureSampleBufferWithFilter_configuration_completionHandler(
            filter,
            configuration,
            Some(&handler),
        );
    }
    Ok(wait(&rx, timeout, "taking screenshot")??.0)
}

fn sample_to_frame(sample: &CMSampleBuffer, bounds: Rect, format: PixelFormat, sequence: u64) -> Result<Frame> {
    // SAFETY: plain accessor on a live sample buffer.
    let image = unsafe { sample.image_buffer() }.ok_or_else(|| Error::other("screenshot contained no image"))?;
    pixel_buffer::to_frame(&image, bounds, format, sequence)
}

/// One-shot capture of a whole display, scaled by ScreenCaptureKit to `width` × `height`.
pub(crate) fn display_shot(
    content: &ContentCache,
    display: u32,
    bounds: Rect,
    (width, height): (u32, u32),
    show_cursor: bool,
    config: &CaptureConfig,
    sequence: u64,
) -> Result<Frame> {
    let filter = content.display_filter(display, config.exclude_own_windows, config.timeout)?;
    let sample = screenshot(&filter.0, &configuration(width, height, show_cursor, config), config.timeout)?;
    sample_to_frame(&sample, bounds, config.pixel_format, sequence)
}

/// Pixels per point ScreenCaptureKit would use for `window`.
pub(crate) fn window_scale(content: &ContentCache, window: u32, timeout: Duration) -> Result<f64> {
    let filter = content.window_filter(window, timeout)?;
    // SAFETY: `filter` is a live content filter.
    let scale = f64::from(unsafe { filter.0.pointPixelScale() });
    Ok(if scale.is_finite() && scale > 0.0 { scale } else { 1.0 })
}

/// One-shot capture of a single window (without shadow) at `width` × `height` pixels.
pub(crate) fn window_shot(
    content: &ContentCache,
    window: u32,
    bounds: Rect,
    (width, height): (u32, u32),
    show_cursor: bool,
    config: &CaptureConfig,
    sequence: u64,
) -> Result<Frame> {
    let filter = content.window_filter(window, config.timeout)?;
    let result = screenshot(&filter.0, &configuration(width, height, show_cursor, config), config.timeout)
        .and_then(|sample| sample_to_frame(&sample, bounds, config.pixel_format, sequence));
    if result.is_err() {
        // The cached SCWindow may be stale; look it up again next time.
        content.forget_window(window);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_shared(idle_stop: Option<Duration>) -> Arc<StreamShared> {
        Arc::new(StreamShared {
            key: StreamKey { display: 1, width: 4, height: 4, show_cursor: false },
            bounds: Rect::new(0.0, 0.0, 2.0, 2.0),
            scale: 2.0,
            slot: FrameSlot::new(),
            state: AtomicU8::new(STATE_RUNNING),
            last_access: AtomicU64::new(0),
            epoch: Instant::now(),
            format: PixelFormat::Bgra8,
            frame_interval: Duration::from_millis(16),
            idle_stop,
            counters: Arc::new(Counters::default()),
            error: Mutex::new(None),
        })
    }

    #[test]
    fn configuration_carries_the_requested_settings() {
        let config = CaptureConfig { max_fps: 30, queue_depth: 5, ..CaptureConfig::default() };
        let c = configuration(1512, 982, true, &config);
        unsafe {
            assert_eq!((c.width(), c.height()), (1512, 982));
            assert_eq!(c.pixelFormat(), pixel_buffer::PIXEL_FORMAT_BGRA);
            assert!(c.showsCursor() && c.scalesToFit());
            assert_eq!(c.queueDepth(), 5);
            let interval = c.minimumFrameInterval();
            assert_eq!((interval.value, interval.timescale), (1, 30));
            assert_eq!(c.colorSpaceName().to_string(), kCGColorSpaceSRGB.to_string());
            if available!(macos = 14.0) {
                assert!(!c.preservesAspectRatio());
            }
        }
        let c = configuration(10, 10, false, &CaptureConfig::default());
        assert!(unsafe { !c.showsCursor() });
    }

    #[test]
    fn callback_object_responds_to_the_stream_selectors() {
        let shared = test_shared(None);
        let output = StreamOutput::new(shared.clone());
        // These are the casts handed to SCStream; they must compile and not disturb the object.
        let _: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*output);
        let _: &ProtocolObject<dyn SCStreamDelegate> = ProtocolObject::from_ref(&*output);
        assert!(output.respondsToSelector(objc2::sel!(stream:didOutputSampleBuffer:ofType:)));
        assert!(output.respondsToSelector(objc2::sel!(stream:didStopWithError:)));
        assert_eq!(Arc::strong_count(&shared), 2);
        drop(output);
        assert_eq!(Arc::strong_count(&shared), 1, "ivars are released with the object");
    }

    #[test]
    fn stop_with_error_marks_the_stream_failed_and_wakes_waiters() {
        let shared = test_shared(None);
        let error = NSError::new(-3805, objc2_foundation::ns_string!("CUTestDomain"));
        let waiter = {
            let shared = shared.clone();
            std::thread::spawn(move || shared.slot.wait_until(Duration::from_secs(5), || !shared.is_running()))
        };
        std::thread::sleep(Duration::from_millis(20));
        shared.on_stopped(&error);
        assert!(waiter.join().unwrap());
        assert!(!shared.is_running());
        assert_eq!(shared.state.load(Ordering::Acquire), STATE_FAILED);
        assert!(shared.error().unwrap().contains("-3805"));
        assert_eq!(shared.counters.snapshot(0).stream_errors, 1);
        // A second notification is not counted twice.
        shared.on_stopped(&error);
        assert_eq!(shared.counters.snapshot(0).stream_errors, 1);
    }

    #[test]
    fn user_declined_maps_to_permission_denied() {
        let declined = NSError::new(SC_ERROR_USER_DECLINED, objc2_foundation::ns_string!("SCStreamErrorDomain"));
        assert!(matches!(
            error_from_retained(&declined, "x"),
            Error::PermissionDenied(Permission::ScreenRecording)
        ));
        let other = NSError::new(-3802, objc2_foundation::ns_string!("SCStreamErrorDomain"));
        assert!(matches!(error_from_retained(&other, "x"), Error::Platform { code: -3802, .. }));
        assert!(matches!(error_from_ns(std::ptr::null_mut(), "x"), Error::Other(_)));
    }

    #[test]
    fn touch_resets_the_idle_clock() {
        let shared = test_shared(Some(Duration::from_millis(10)));
        std::thread::sleep(Duration::from_millis(15));
        let now = Instant::now();
        assert!(shared.idle_for(now) >= Duration::from_millis(15));
        shared.touch(now);
        assert_eq!(shared.idle_for(now), Duration::ZERO);
    }

    #[test]
    fn finishing_clears_the_slot_once() {
        let shared = test_shared(None);
        let meta = crate::slot::FrameMeta {
            width: 1,
            height: 1,
            stride: 4,
            format: PixelFormat::Bgra8,
            bounds: Rect::default(),
            displayed_at: Instant::now(),
        };
        shared.slot.publish(meta, |b| b.fill(1));
        assert!(shared.finish(STATE_STOPPED));
        assert!(shared.slot.latest().is_none());
        assert!(!shared.finish(STATE_FAILED));
        assert_eq!(shared.state.load(Ordering::Acquire), STATE_STOPPED);
    }
}
