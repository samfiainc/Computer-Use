//! ScreenCaptureKit: shareable-content lookup, persistent display streams, one-shot captures.

use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::NonNull;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use block2::RcBlock;
use cu_core::{Error, Frame, Permission, PixelFormat, Rect, Result};
use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{available, define_class, msg_send, AnyThread, DefinedClass, Message};
use objc2_core_foundation::{CFDictionary, CFRetained, CGRect};
use objc2_core_graphics::{kCGColorSpaceSRGB, CGRectMakeWithDictionaryRepresentation};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_core_video::{CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString, NSValue,
};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCRunningApplication, SCScreenshotManager, SCShareableContent,
    SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamErrorDomain, SCStreamFrameInfoDirtyRects,
    SCStreamFrameInfoDisplayTime, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType, SCWindow,
};

use super::main_thread::wait;
use super::{clock, permission, pixel_buffer};
use crate::config::{CaptureConfig, ColorSpace, CopyMode};
use crate::engine::StreamShared;
use crate::layout::PixelRect;
use crate::stats::{bump, set_duration};
use crate::FrameSource;

/// `SCStreamErrorUserDeclined`: the user has not granted Screen Recording.
const SC_ERROR_USER_DECLINED: isize = -3801;

/// Whether ScreenCaptureKit exists on this system (macOS 12.3).
///
/// The bindings link the framework strongly, so a binary using this crate does not even load
/// on older systems and this is always true in practice; it is kept as a guard in case the
/// framework is ever weak-linked.
pub(crate) fn supported() -> bool {
    available!(macos = 12.3)
}

fn unsupported() -> Error {
    Error::Unsupported("ScreenCaptureKit needs macOS 12.3 or later".into())
}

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
    let error = unsafe { error.as_ref() };
    // SAFETY: reading an immutable extern constant.
    let declined = error.is_some_and(|e| {
        e.code() == SC_ERROR_USER_DECLINED && *e.domain() == *unsafe { SCStreamErrorDomain }
    });
    // Whatever the system chose to call it: a failure while the permission is (no longer)
    // granted is a permission problem. This asks the system again rather than a cached answer.
    if declined || !permission::recheck() {
        return Error::PermissionDenied(Permission::ScreenRecording);
    }
    match error {
        Some(error) => Error::platform(
            error.code() as i64,
            format!("{what}: {} ({})", error.localizedDescription(), error.domain()),
        ),
        None => Error::other(format!("{what}: failed without an error")),
    }
}

fn error_from_retained(error: &NSError, what: &str) -> Error {
    error_from_ns(error as *const NSError as *mut NSError, what)
}

/// The target exists (the caller looked it up through CoreGraphics) but ScreenCaptureKit does
/// not offer it. Not `NotFound`: the CoreGraphics fallback may still be able to capture it.
/// What ScreenCaptureKit's empty display list means (measured on macOS 26: it lists no
/// displays at all while the screen is locked or the displays sleep).
fn no_displays_offered() -> Error {
    Error::Unsupported(
        "ScreenCaptureKit offers no displays right now (the screen is locked or the displays are asleep)"
            .into(),
    )
}

fn not_shareable(kind: &str, id: u32) -> Error {
    Error::Unsupported(format!("{kind} {id} is not offered for capture by ScreenCaptureKit"))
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
        if !supported() {
            return Err(unsupported());
        }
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
        let sc_display = content.displays.get(&display).ok_or_else(|| {
            if content.displays.is_empty() {
                no_displays_offered()
            } else {
                not_shareable("display", display)
            }
        })?;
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
        let sc_window = content.windows.get(&window).ok_or_else(|| not_shareable("window", window))?;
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

/// Surfaces the stream may have outstanding. An on-demand stream parks one of them
/// indefinitely, so it gets one more than asked for (within the system's limit of 8) to leave
/// the pipeline the depth the caller configured.
fn queue_depth(config: &CaptureConfig) -> u32 {
    let parked = u32::from(config.copy_mode == CopyMode::OnDemand);
    (config.queue_depth.clamp(3, 8) + parked).min(8)
}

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
        c.setQueueDepth(queue_depth(config) as isize);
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

/// What ScreenCaptureKit attaches to a stream sample.
#[derive(Debug, Default, PartialEq)]
struct FrameInfo {
    status: Option<SCFrameStatus>,
    /// When the frame was displayed, as mach absolute time.
    display_time: Option<u64>,
    /// The rectangles that changed since the previous frame, as attached (documented to be in
    /// pixels). Only read when asked for.
    dirty: Option<Vec<CGRect>>,
}

fn frame_info(sample: &CMSampleBuffer, want_dirty: bool) -> FrameInfo {
    // SAFETY: `sample` is a live sample buffer; `false` means no array is created on demand.
    let Some(attachments) = (unsafe { sample.sample_attachments_array(false) }) else {
        return FrameInfo::default();
    };
    if attachments.count() < 1 {
        return FrameInfo::default();
    }
    // SAFETY: index 0 is in range and holds a CFDictionary kept alive by `attachments`.
    let Some(info) = (unsafe { attachments.value_at_index(0).cast::<CFDictionary>().as_ref() }) else {
        return FrameInfo::default();
    };
    let object = |key: &'static NSString| -> Option<Retained<AnyObject>> {
        // SAFETY: NSString keys are toll-free bridged to the CFString keys of this dictionary;
        // values are CF objects, which are valid Objective-C objects we may retain.
        let value = unsafe { info.value(key as *const NSString as *const c_void) } as *mut AnyObject;
        unsafe { Retained::retain(value) }
    };
    let number = |key| object(key)?.downcast::<NSNumber>().ok();
    // SAFETY: reading immutable extern constants.
    let (status_key, time_key, dirty_key) =
        unsafe { (SCStreamFrameInfoStatus, SCStreamFrameInfoDisplayTime, SCStreamFrameInfoDirtyRects) };
    FrameInfo {
        status: number(status_key).map(|n| SCFrameStatus(n.integerValue())),
        display_time: number(time_key).map(|n| n.unsignedLongLongValue()),
        dirty: if want_dirty { object(dirty_key).and_then(rect_list) } else { None },
    }
}

/// Decode an attached list of rectangles. The header documents `NSValue`-wrapped `CGRect`s;
/// in practice the entries arrive as `CGRect` dictionary representations. Both are accepted,
/// anything else makes the whole list unknown.
fn rect_list(value: Retained<AnyObject>) -> Option<Vec<CGRect>> {
    let array = value.downcast::<NSArray>().ok()?;
    let mut rects = Vec::with_capacity(array.len());
    for item in array.iter() {
        if let Some(dictionary) = item.downcast_ref::<NSDictionary>() {
            let mut rect = CGRect::default();
            // SAFETY: NSDictionary is toll-free bridged to CFDictionary; `rect` is a valid
            // out-pointer.
            let ok = unsafe {
                let dictionary = &*(dictionary as *const NSDictionary).cast::<CFDictionary>();
                CGRectMakeWithDictionaryRepresentation(Some(dictionary), &mut rect)
            };
            if !ok {
                return None;
            }
            rects.push(rect);
        } else {
            rects.push(item.downcast_ref::<NSValue>()?.get_rect()?);
        }
    }
    Some(rects)
}

/// Snap attached dirty rectangles to the pixel grid of a `width` × `height` frame.
///
/// Returns `None` (changed area unknown) when any rectangle is not finite or reaches outside
/// the frame: then they are not in this frame's pixels after all, and guessing a conversion
/// would report the wrong area.
fn dirty_pixels(rects: &[CGRect], width: u32, height: u32) -> Option<Vec<PixelRect>> {
    const SLACK: f64 = 1.0;
    let (w, h) = (f64::from(width), f64::from(height));
    let mut out = Vec::with_capacity(rects.len());
    for rect in rects {
        let (x0, y0) = (rect.origin.x, rect.origin.y);
        let (x1, y1) = (x0 + rect.size.width, y0 + rect.size.height);
        if ![x0, y0, x1, y1].iter().all(|v| v.is_finite())
            || x0 < -SLACK
            || y0 < -SLACK
            || x1 > w + SLACK
            || y1 > h + SLACK
        {
            return None;
        }
        let (x0, y0) = (x0.floor().clamp(0.0, w) as u32, y0.floor().clamp(0.0, h) as u32);
        let (x1, y1) = (x1.ceil().clamp(0.0, w) as u32, y1.ceil().clamp(0.0, h) as u32);
        if x1 > x0 && y1 > y0 {
            out.push(PixelRect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 });
        }
    }
    Some(out)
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
    let info = frame_info(sample, shared.wants_dirty());
    let displayed_at = clock::display_instant(
        [info.display_time.map(clock::instant_from_mach), presentation_instant(sample)],
        arrival,
        shared.frame_interval,
    );
    // A sample without a status attachment but with pixels is a complete frame.
    let status = info.status.unwrap_or(SCFrameStatus::Complete);
    // SAFETY: plain accessor on a live sample buffer.
    let image = unsafe { sample.image_buffer() };
    let vouches = match status {
        SCFrameStatus::Complete | SCFrameStatus::Started => image.is_some(),
        SCFrameStatus::Idle => true,
        _ => false,
    };
    shared.note_sample(arrival, displayed_at, vouches);
    match (status, image) {
        (SCFrameStatus::Complete | SCFrameStatus::Started, Some(image)) => {
            let size = (CVPixelBufferGetWidth(&image), CVPixelBufferGetHeight(&image));
            let dirty = info.dirty.and_then(|rects| dirty_pixels(&rects, size.0 as u32, size.1 as u32));
            match pixel_buffer::publish(shared, image, displayed_at, dirty.as_deref()) {
                Ok(_) => {
                    let done = Instant::now();
                    set_duration(&shared.counters.last_copy_time, done - arrival);
                    set_duration(
                        &shared.counters.last_frame_latency,
                        done.saturating_duration_since(displayed_at),
                    );
                }
                Err(_) => {
                    bump(&shared.counters.frames_rejected);
                    // The screen shows something the slot does not hold.
                    shared.note_sample(arrival, displayed_at, false);
                }
            }
        }
        // Nothing changed on screen: the frame we hold is still current.
        (SCFrameStatus::Idle, _) => shared.confirm_idle(displayed_at),
        _ => {}
    }
    shared.should_idle_stop(arrival)
}

/// Objects a stream needs until ScreenCaptureKit has finished stopping it. Moved into the stop
/// completion handler, so they are released only once the stop is done (or abandoned).
struct KeepAlive {
    _stream: Retained<SCStream>,
    _output: Retained<StreamOutput>,
    _queue: Option<DispatchRetained<DispatchQueue>>,
}

/// Stop `stream`, keeping `keep` alive until the system reports the stop as finished.
fn stop_capture(stream: &SCStream, keep: KeepAlive) {
    let finished = RcBlock::new(move |_error: *mut NSError| {
        let _ = &keep;
    });
    // SAFETY: stopping is asynchronous, allowed from any queue and at most reports an error for
    // a stream that is not running; the handler matches the expected signature.
    unsafe { stream.stopCaptureWithCompletionHandler(Some(&finished)) };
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
            if kind != SCStreamOutputType::Screen {
                return;
            }
            let shared = &self.ivars().shared;
            // A panic must not unwind into ScreenCaptureKit's queue.
            match catch_unwind(AssertUnwindSafe(|| on_sample(shared, sample))) {
                Ok(false) => {}
                Ok(true) => {
                    let keep = KeepAlive { _stream: stream.retain(), _output: self.retain(), _queue: None };
                    stop_capture(stream, keep);
                }
                Err(_) => shared.fail("capture callback panicked".into()),
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop(&self, _stream: &SCStream, error: &NSError) {
            let shared = &self.ivars().shared;
            let _ = catch_unwind(AssertUnwindSafe(|| {
                shared.fail(error_from_retained(error, "stream stopped").to_string());
            }));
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

/// A running ScreenCaptureKit stream for one display or window. Stops when dropped.
pub(crate) struct Stream {
    shared: Arc<StreamShared>,
    stream: Shared<SCStream>,
    /// The stream holds its delegate weakly; this keeps the callback object alive.
    _output: Shared<StreamOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Stream {
    /// Start capturing `shared.key.source` into `shared`; returns once ScreenCaptureKit reports
    /// the stream as started.
    pub fn start(shared: &Arc<StreamShared>, config: &CaptureConfig, content: &ContentCache) -> Result<Self> {
        if !supported() {
            return Err(unsupported());
        }
        clock::init();
        let key = shared.key;
        let filter = match key.source {
            FrameSource::Display(id) => {
                content.display_filter(id.0, config.exclude_own_windows, config.timeout)?
            }
            // On its own, independent of the desktop: keeps delivering while covered.
            FrameSource::Window(id) => content.window_filter(id.0, config.timeout)?,
        };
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

        // Not waited for: the start completion arrives together with the first frame (measured
        // 100–150 ms after the call, the frame 5–8 ms later), and the engine already waits a
        // bounded time for that frame before serving the capture another way. A start that
        // fails later marks the stream failed; one that never finishes is retired by the engine
        // once it has stayed silent for the configured timeout.
        let failed = shared.clone();
        let started = RcBlock::new(move |error: *mut NSError| {
            if !error.is_null() {
                let reason = error_from_ns(error, "starting stream").to_string();
                let _ = catch_unwind(AssertUnwindSafe(|| failed.fail(reason)));
            }
        });
        // SAFETY: the handler matches the expected signature and is copied by the callee.
        unsafe { stream.startCaptureWithCompletionHandler(Some(&started)) };
        // Dropping `this` (e.g. when the engine gives up on the stream) stops whatever started.
        let this =
            Self { shared: shared.clone(), stream: Shared(stream), _output: Shared(output), _queue: queue };
        Ok(this)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        objc2::rc::autoreleasepool(|_| {
            // False when the stream already ended by itself (idle stop from its own queue, or
            // an error): there is nothing left to stop then.
            if self.shared.stop() {
                let keep = KeepAlive {
                    _stream: self.stream.0.clone(),
                    _output: self._output.0.clone(),
                    _queue: Some(self._queue.clone()),
                };
                stop_capture(&self.stream.0, keep);
            }
        });
    }
}

// ---------------------------------------------------------------------------------------------
// One-shot captures
// ---------------------------------------------------------------------------------------------

/// Whether `SCScreenshotManager` (and the macOS 14 filter and configuration properties used
/// with it) exists on this system.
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
    if !available!(macos = 14.0) {
        return None; // `pointPixelScale` does not exist before macOS 14.
    }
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
    use super::pixel_buffer::tests::shared_with;
    use super::*;

    fn test_shared() -> Arc<StreamShared> {
        shared_with(CaptureConfig::default())
    }

    /// A sample buffer like ScreenCaptureKit's: a BGRA image plus an attachment dictionary with
    /// the frame status and display time (omitted when `None`).
    fn sample(status: Option<SCFrameStatus>, display_time: Option<u64>) -> CFRetained<CMSampleBuffer> {
        sample_with(status, display_time, None)
    }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> CGRect {
        CGRect::new(
            objc2_core_foundation::CGPoint::new(x, y),
            objc2_core_foundation::CGSize::new(width, height),
        )
    }

    /// Dirty rectangles the way ScreenCaptureKit delivers them: dictionary representations.
    fn as_dictionaries(rects: &[CGRect]) -> Retained<AnyObject> {
        let items: Vec<Retained<AnyObject>> = rects
            .iter()
            .map(|r| {
                let dictionary = objc2_core_graphics::CGRectCreateDictionaryRepresentation(*r);
                // SAFETY: CFDictionary is toll-free bridged to NSDictionary.
                unsafe { Retained::retain(CFRetained::as_ptr(&dictionary).as_ptr().cast::<AnyObject>()) }
                    .unwrap()
            })
            .collect();
        Retained::into_super(Retained::into_super(NSArray::from_retained_slice(&items)))
    }

    /// Dirty rectangles the way the header documents them: `NSValue`s.
    fn as_values(rects: &[CGRect]) -> Retained<AnyObject> {
        let items: Vec<Retained<NSValue>> =
            rects.iter().map(|r| unsafe { NSValue::valueWithRect(*r) }).collect();
        Retained::into_super(Retained::into_super(NSArray::from_retained_slice(&items)))
    }

    fn sample_with(
        status: Option<SCFrameStatus>,
        display_time: Option<u64>,
        dirty: Option<Retained<AnyObject>>,
    ) -> CFRetained<CMSampleBuffer> {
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
            let set = |key: &'static NSString, value: &AnyObject| {
                CFMutableDictionary::set_value(
                    Some(info),
                    key as *const NSString as *const c_void,
                    (value as *const AnyObject).cast(),
                );
            };
            if let Some(status) = status {
                set(SCStreamFrameInfoStatus, &NSNumber::new_isize(status.0));
            }
            if let Some(ticks) = display_time {
                set(SCStreamFrameInfoDisplayTime, &NSNumber::new_u64(ticks));
            }
            if let Some(dirty) = dirty {
                set(SCStreamFrameInfoDirtyRects, &dirty);
            }
            sample
        }
    }

    #[test]
    fn sample_attachments_are_decoded() {
        let ticks = clock::mach_now();
        let info = frame_info(&sample(Some(SCFrameStatus::Idle), Some(ticks)), true);
        assert_eq!(
            (info.status, info.display_time, info.dirty),
            (Some(SCFrameStatus::Idle), Some(ticks), None)
        );
        let info = frame_info(&sample(Some(SCFrameStatus::Complete), None), false);
        assert_eq!((info.status, info.display_time), (Some(SCFrameStatus::Complete), None));
        assert_eq!(frame_info(&sample(None, None), true), FrameInfo::default());
        assert!(presentation_instant(&sample(None, None)).is_none(), "invalid timestamps are ignored");
    }

    #[test]
    fn dirty_rectangles_are_decoded_in_either_encoding() {
        let rects = [rect(0.0, 1.0, 2.0, 2.0), rect(2.5, 0.0, 1.5, 4.0)];
        for encoded in [as_dictionaries(&rects), as_values(&rects)] {
            let sample = sample_with(Some(SCFrameStatus::Complete), None, Some(encoded));
            assert_eq!(frame_info(&sample, true).dirty.as_deref(), Some(&rects[..]));
            assert_eq!(frame_info(&sample, false).dirty, None, "not decoded unless somebody listens");
        }
        // Not a list of rectangles: unknown rather than wrong.
        let numbers: Vec<Retained<NSNumber>> = vec![NSNumber::new_i32(1)];
        let junk = Retained::into_super(Retained::into_super(NSArray::from_retained_slice(&numbers)));
        let sample = sample_with(Some(SCFrameStatus::Complete), None, Some(junk));
        assert_eq!(frame_info(&sample, true).dirty, None);
        let not_a_list =
            Retained::into_super(Retained::into_super(Retained::into_super(NSNumber::new_i32(1))));
        let sample = sample_with(Some(SCFrameStatus::Complete), None, Some(not_a_list));
        assert_eq!(frame_info(&sample, true).dirty, None);
    }

    #[test]
    fn dirty_rectangles_snap_outward_to_frame_pixels() {
        let px = |x, y, width, height| PixelRect { x, y, width, height };
        assert_eq!(
            dirty_pixels(&[rect(0.0, 1.0, 2.0, 2.0), rect(2.5, 0.2, 1.2, 3.8)], 4, 4),
            Some(vec![px(0, 1, 2, 2), px(2, 0, 2, 4)])
        );
        // Empty rectangles vanish; an empty list is still a known (empty) answer.
        assert_eq!(dirty_pixels(&[rect(1.0, 1.0, 0.0, 3.0)], 4, 4), Some(Vec::new()));
        assert_eq!(dirty_pixels(&[], 4, 4), Some(Vec::new()));
        // Half a pixel of slack is absorbed, anything beyond the frame is not this frame's
        // coordinate space: unknown.
        assert_eq!(dirty_pixels(&[rect(-0.5, 0.0, 4.9, 4.0)], 4, 4), Some(vec![px(0, 0, 4, 4)]));
        assert_eq!(dirty_pixels(&[rect(0.0, 0.0, 8.0, 8.0)], 4, 4), None);
        assert_eq!(dirty_pixels(&[rect(0.0, 0.0, f64::NAN, 1.0)], 4, 4), None);
    }

    #[test]
    fn changed_frames_notify_watchers_with_dirty_areas_in_points() {
        for copy_mode in [CopyMode::Eager, CopyMode::OnDemand] {
            let shared = shared_with(CaptureConfig { copy_mode, ..CaptureConfig::default() });
            assert!(!shared.wants_dirty());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let _subscription = {
                let seen = seen.clone();
                shared.hub_for_tests().subscribe(move |change| lock(&seen).push(change.clone()))
            };
            assert!(shared.wants_dirty());

            let dirty = as_dictionaries(&[rect(2.0, 0.0, 2.0, 4.0)]);
            on_sample(
                &shared,
                &sample_with(Some(SCFrameStatus::Complete), Some(clock::mach_now()), Some(dirty)),
            );
            on_sample(&shared, &sample(Some(SCFrameStatus::Idle), Some(clock::mach_now())));
            on_sample(&shared, &sample(Some(SCFrameStatus::Complete), Some(clock::mach_now())));

            let seen = lock(&seen);
            assert_eq!(seen.len(), 2, "idle samples are not changes");
            assert_eq!(seen[0].source, FrameSource::Display(cu_core::DisplayId(1)));
            assert_eq!((seen[0].sequence, seen[0].bounds), (1, shared.bounds));
            // 4x4 px over 2x2 pt: the right half.
            assert_eq!(seen[0].dirty.as_deref(), Some(&[Rect::new(1.0, 0.0, 1.0, 2.0)][..]));
            assert_eq!((seen[1].sequence, &seen[1].dirty), (2, &None), "no attachment: unknown");
            assert_eq!(shared.slot.latest().unwrap().sequence, 2);
        }
    }

    #[test]
    fn on_demand_streams_do_not_copy_samples_nobody_reads() {
        let shared = shared_with(CaptureConfig { copy_mode: CopyMode::OnDemand, ..CaptureConfig::default() });
        for _ in 0..5 {
            on_sample(&shared, &sample(Some(SCFrameStatus::Complete), Some(clock::mach_now())));
        }
        assert_eq!((shared.slot.published(), shared.slot.copies()), (5, 0));
        let frame = shared.slot.latest().unwrap();
        assert_eq!((frame.sequence, frame.rgba(3, 2)), (5, [3 ^ 2, 2, 3, 255]));
        assert_eq!(shared.slot.copies(), 1);
        assert_eq!(shared.counters.snapshot(1).frames_received, 5);
    }

    #[test]
    fn complete_samples_are_published_with_their_display_time() {
        let shared = test_shared();
        // Building the first sample loads CoreMedia and CoreVideo, which must not count as
        // frame latency.
        drop(sample(None, None));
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
        // An on-demand stream parks one surface, so it asks for one more.
        let on_demand =
            |queue_depth| CaptureConfig { copy_mode: CopyMode::OnDemand, queue_depth, ..config.clone() };
        assert_eq!(unsafe { configuration(10, 10, false, &on_demand(3)).queueDepth() }, 4);
        assert_eq!(unsafe { configuration(10, 10, false, &on_demand(8)).queueDepth() }, 8);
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
        let domain = unsafe { SCStreamErrorDomain };
        let declined = NSError::new(SC_ERROR_USER_DECLINED, domain);
        assert!(matches!(
            error_from_retained(&declined, "x"),
            Error::PermissionDenied(Permission::ScreenRecording)
        ));
        let other = error_from_retained(&NSError::new(-3802, domain), "x");
        let foreign = error_from_retained(
            &NSError::new(SC_ERROR_USER_DECLINED, objc2_foundation::ns_string!("NSCocoaErrorDomain")),
            "x",
        );
        let none = error_from_ns(std::ptr::null_mut(), "x");
        if permission::has_permission() {
            assert!(matches!(other, Error::Platform { code: -3802, .. }), "{other}");
            assert!(matches!(foreign, Error::Platform { code: -3801, .. }), "another domain's -3801");
            assert!(matches!(none, Error::Other(_)));
        } else {
            // Without the permission, every failure is reported as the missing permission.
            for error in [other, foreign, none] {
                assert!(matches!(error, Error::PermissionDenied(Permission::ScreenRecording)), "{error}");
            }
        }
    }
}
