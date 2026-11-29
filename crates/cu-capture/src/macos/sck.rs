//! ScreenCaptureKit: shareable-content lookup, persistent display streams, one-shot captures.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use cu_core::{Error, Frame, Permission, PixelFormat, Rect, Result};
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
use crate::engine::StreamShared;
use crate::stats::{bump, set_duration};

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
        Some(error) => {
            Error::platform(error.code() as i64, format!("{what}: {}", error.localizedDescription()))
        }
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
    fn display_filter(
        &self,
        display: u32,
        exclude_own: bool,
        timeout: Duration,
    ) -> Result<Shared<SCContentFilter>> {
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
        let filter = unsafe {
            SCContentFilter::initWithDesktopIndependentWindow(SCContentFilter::alloc(), &sc_window.0)
        };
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

fn configuration(
    width: u32,
    height: u32,
    show_cursor: bool,
    config: &CaptureConfig,
) -> Retained<SCStreamConfiguration> {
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

/// Handle one sample from a stream's queue: publish new pixels, or confirm the held frame.
/// Returns true when the stream has idled out and the caller must stop it.
fn on_sample(shared: &StreamShared, sample: &CMSampleBuffer) -> bool {
    if !shared.is_running() {
        return false;
    }
    let arrival = Instant::now();
    let (status, display_time) = frame_info(sample);
    let displayed_at = clock::display_instant(
        [display_time.map(clock::instant_from_mach), presentation_instant(sample)],
        arrival,
        shared.frame_interval,
    );
    // A sample without a status attachment but with pixels is a complete frame.
    let status = status.unwrap_or(SCFrameStatus::Complete);
    // SAFETY: plain accessor on a live sample buffer.
    let image = unsafe { sample.image_buffer() };
    match (status, image) {
        (SCFrameStatus::Complete | SCFrameStatus::Started, Some(image)) => {
            match pixel_buffer::publish(&shared.slot, &image, shared.bounds, shared.format, displayed_at) {
                Ok(_) => {
                    let done = Instant::now();
                    bump(&shared.counters.frames_received);
                    set_duration(&shared.counters.last_copy_time, done - arrival);
                    set_duration(
                        &shared.counters.last_frame_latency,
                        done.saturating_duration_since(displayed_at),
                    );
                }
                Err(_) => bump(&shared.counters.frames_rejected),
            }
        }
        (SCFrameStatus::Idle, _) => {
            // Nothing changed on screen: the frame we hold is still current.
            bump(&shared.counters.idle_frames);
            shared.slot.confirm(displayed_at);
        }
        _ => {}
    }
    shared.should_idle_stop(arrival)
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
            if kind == SCStreamOutputType::Screen && on_sample(&self.ivars().shared, sample) {
                // SAFETY: stopping is asynchronous and allowed from the sample queue.
                unsafe { stream.stopCaptureWithCompletionHandler(None) };
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop(&self, _stream: &SCStream, error: &NSError) {
            self.ivars().shared.fail(error_from_retained(error, "stream stopped").to_string());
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
    shared: Arc<StreamShared>,
    stream: Shared<SCStream>,
    /// The stream holds its delegate weakly; this keeps the callback object alive.
    _output: Shared<StreamOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Stream {
    /// Start capturing `shared.key.display` into `shared.slot`; returns once ScreenCaptureKit
    /// reports the stream as started.
    pub fn start(shared: &Arc<StreamShared>, config: &CaptureConfig, content: &ContentCache) -> Result<Self> {
        clock::init();
        let key = shared.key;
        let filter = content.display_filter(key.display, config.exclude_own_windows, config.timeout)?;
        let stream_config = configuration(key.width, key.height, key.show_cursor, config);
        let output = StreamOutput::new(shared.clone());
        let attr =
            DispatchQueueAttr::with_qos_class(DispatchQueueAttr::SERIAL, DispatchQoS::UserInteractive, 0);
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
        let this =
            Self { shared: shared.clone(), stream: Shared(stream), _output: Shared(output), _queue: queue };
        // If starting failed or timed out, dropping `this` stops whatever did start.
        wait(&rx, config.timeout, "starting stream")??;
        Ok(this)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        objc2::rc::autoreleasepool(|_| {
            if self.shared.stop() {
                // SAFETY: stopping a stream is always allowed; completion is not needed.
                unsafe { self.stream.0.stopCaptureWithCompletionHandler(None) };
            }
        });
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

fn sample_to_frame(
    sample: &CMSampleBuffer,
    bounds: Rect,
    format: PixelFormat,
    sequence: u64,
) -> Result<Frame> {
    // SAFETY: plain accessor on a live sample buffer.
    let image =
        unsafe { sample.image_buffer() }.ok_or_else(|| Error::other("screenshot contained no image"))?;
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

/// Pixels per point ScreenCaptureKit would use for `window`, if it knows the window.
pub(crate) fn window_scale(content: &ContentCache, window: u32, timeout: Duration) -> Option<f64> {
    let filter = content.window_filter(window, timeout).ok()?;
    // SAFETY: `filter` is a live content filter.
    let scale = f64::from(unsafe { filter.0.pointPixelScale() });
    (scale.is_finite() && scale > 0.0).then_some(scale)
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
    use crate::engine::StreamKey;

    fn test_shared() -> Arc<StreamShared> {
        shared_with(CaptureConfig::default())
    }

    fn shared_with(config: CaptureConfig) -> Arc<StreamShared> {
        let display = cu_core::DisplayInfo {
            id: cu_core::DisplayId(1),
            bounds: Rect::new(0.0, 0.0, 2.0, 2.0),
            scale: 2.0,
            is_main: true,
            name: None,
        };
        let key = StreamKey { display: 1, width: 4, height: 4, show_cursor: false };
        Arc::new(StreamShared::new(key, &display, &config, Arc::default(), Arc::default()))
    }

    /// A sample buffer like ScreenCaptureKit's: a BGRA image plus an attachment dictionary with
    /// the frame status and display time (omitted when `None`).
    fn sample(status: Option<SCFrameStatus>, display_time: Option<u64>) -> CFRetained<CMSampleBuffer> {
        use objc2_core_foundation::CFMutableDictionary;
        use objc2_core_media::{
            kCMTimeInvalid, CMSampleTimingInfo, CMVideoFormatDescriptionCreateForImageBuffer,
        };

        let image = pixel_buffer::tests::make_buffer(4, 4, pixel_buffer::PIXEL_FORMAT_BGRA);
        unsafe {
            let mut format = std::ptr::null();
            assert_eq!(
                CMVideoFormatDescriptionCreateForImageBuffer(None, &image, NonNull::from(&mut format)),
                0
            );
            let format = CFRetained::from_raw(NonNull::new(format.cast_mut()).unwrap());
            let timing = CMSampleTimingInfo {
                duration: kCMTimeInvalid,
                presentationTimeStamp: kCMTimeInvalid,
                decodeTimeStamp: kCMTimeInvalid,
            };
            let mut raw = std::ptr::null_mut();
            let status_code = CMSampleBuffer::create_ready_with_image_buffer(
                None,
                &image,
                &format,
                NonNull::from(&timing),
                NonNull::from(&mut raw),
            );
            assert_eq!(status_code, 0);
            let sample = CFRetained::from_raw(NonNull::new(raw).unwrap());

            let attachments = sample.sample_attachments_array(true).expect("attachments array");
            let info = attachments.value_at_index(0).cast::<CFMutableDictionary>().as_ref().unwrap();
            let set = |key: &'static NSString, value: Retained<NSNumber>| {
                CFMutableDictionary::set_value(
                    Some(info),
                    key as *const NSString as *const c_void,
                    Retained::as_ptr(&value).cast(),
                );
            };
            if let Some(status) = status {
                set(SCStreamFrameInfoStatus, NSNumber::new_isize(status.0));
            }
            if let Some(ticks) = display_time {
                set(SCStreamFrameInfoDisplayTime, NSNumber::new_u64(ticks));
            }
            sample
        }
    }

    #[test]
    fn sample_attachments_are_decoded() {
        let ticks = clock::mach_now();
        assert_eq!(
            frame_info(&sample(Some(SCFrameStatus::Idle), Some(ticks))),
            (Some(SCFrameStatus::Idle), Some(ticks))
        );
        assert_eq!(
            frame_info(&sample(Some(SCFrameStatus::Complete), None)),
            (Some(SCFrameStatus::Complete), None)
        );
        assert_eq!(frame_info(&sample(None, None)), (None, None));
        assert!(presentation_instant(&sample(None, None)).is_none(), "invalid timestamps are ignored");
    }

    #[test]
    fn complete_samples_are_published_with_their_display_time() {
        let shared = test_shared();
        let before = Instant::now();
        assert!(!on_sample(&shared, &sample(Some(SCFrameStatus::Complete), Some(clock::mach_now()))));
        let frame = shared.slot.latest().expect("frame published");
        assert_eq!((frame.width, frame.height, frame.sequence), (4, 4, 1));
        assert_eq!(frame.bounds, shared.bounds);
        assert_eq!(frame.rgba(3, 2), [3 ^ 2, 2, 3, 255]);
        let confirmed = shared.slot.confirmed_at().unwrap();
        assert!(confirmed >= before - Duration::from_millis(1) && confirmed <= Instant::now());
        let stats = shared.counters.snapshot(1);
        assert_eq!((stats.frames_received, stats.idle_frames, stats.frames_rejected), (1, 0, 0));
        assert!(stats.last_frame_latency.unwrap() < Duration::from_millis(100), "{stats:?}");
        assert!(stats.last_copy_time.is_some());

        // No status attachment at all (as from the screenshot manager) still counts as a frame.
        on_sample(&shared, &sample(None, None));
        assert_eq!(shared.slot.latest().unwrap().sequence, 2);
    }

    #[test]
    fn idle_samples_confirm_the_current_frame_without_replacing_it() {
        let shared = test_shared();
        on_sample(&shared, &sample(Some(SCFrameStatus::Complete), Some(clock::mach_now())));
        let first = shared.slot.latest().unwrap();
        std::thread::sleep(Duration::from_millis(5));
        let asked = Instant::now();
        assert!(!shared.slot.is_confirmed(asked));
        std::thread::sleep(Duration::from_millis(1));

        on_sample(&shared, &sample(Some(SCFrameStatus::Idle), Some(clock::mach_now())));
        assert!(shared.slot.is_confirmed(asked), "an idle sample vouches for the held frame");
        let still = shared.slot.latest().unwrap();
        assert_eq!(still.sequence, first.sequence);
        assert!(Arc::ptr_eq(&still.data, &first.data));
        assert_eq!(shared.counters.snapshot(1).idle_frames, 1);
    }

    #[test]
    fn other_statuses_and_stopped_streams_are_ignored() {
        let shared = test_shared();
        for status in [SCFrameStatus::Blank, SCFrameStatus::Suspended, SCFrameStatus::Stopped] {
            on_sample(&shared, &sample(Some(status), Some(clock::mach_now())));
        }
        assert!(shared.slot.latest().is_none() && shared.slot.confirmed_at().is_none());
        assert_eq!(
            shared.counters.snapshot(1),
            crate::CaptureStats { active_streams: 1, ..Default::default() }
        );

        shared.stop();
        on_sample(&shared, &sample(Some(SCFrameStatus::Complete), None));
        assert!(shared.slot.latest().is_none(), "a stopped stream must not publish");
    }

    #[test]
    fn a_frame_without_a_timestamp_is_dated_one_interval_back() {
        let shared = test_shared();
        let undated = sample(Some(SCFrameStatus::Complete), None);
        let before = Instant::now();
        on_sample(&shared, &undated);
        // Conservative: never claims the frame is newer than it can be shown to be.
        assert!(shared.slot.confirmed_at().unwrap() <= before);
        assert!(!shared.slot.is_confirmed(before));
    }

    #[test]
    fn an_unread_stream_asks_to_be_stopped() {
        let complete = sample(Some(SCFrameStatus::Complete), Some(clock::mach_now()));
        let config =
            CaptureConfig { idle_stop: Some(Duration::from_millis(150)), ..CaptureConfig::default() };
        let shared = shared_with(config);
        shared.touch(Instant::now());
        assert!(!on_sample(&shared, &complete));
        std::thread::sleep(Duration::from_millis(200));
        assert!(on_sample(&shared, &complete), "idle limit passed: caller must stop the stream");
        assert!(!shared.is_running());
        assert!(!on_sample(&shared, &complete));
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
        let shared = test_shared();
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
    fn user_declined_maps_to_permission_denied() {
        let declined =
            NSError::new(SC_ERROR_USER_DECLINED, objc2_foundation::ns_string!("SCStreamErrorDomain"));
        assert!(matches!(
            error_from_retained(&declined, "x"),
            Error::PermissionDenied(Permission::ScreenRecording)
        ));
        let other = NSError::new(-3802, objc2_foundation::ns_string!("SCStreamErrorDomain"));
        assert!(matches!(error_from_retained(&other, "x"), Error::Platform { code: -3802, .. }));
        assert!(matches!(error_from_ns(std::ptr::null_mut(), "x"), Error::Other(_)));
    }
}
