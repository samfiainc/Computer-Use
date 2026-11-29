//! Vision framework FFI: frame → `CGImage` without copying, `VNRecognizeTextRequest`
//! configuration and pooling, and conversion of observations into [`TextLine`]s.
//!
//! Everything `unsafe` in the crate lives here.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use cu_core::{Error, Frame, PixelFormat, Rect, Result};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{msg_send, sel, AllocAnyThread, ClassType};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSIndexSet, NSRange, NSString};
use objc2_vision::{
    VNDetectRectanglesRequest, VNDetectTextRectanglesRequest, VNImageRequestHandler, VNRecognizeTextRequest,
    VNRecognizedText, VNRectangleObservation, VNRequest, VNRequestTextRecognitionLevel,
};

use crate::geometry::{crop_span, Mapper, PixelRect};
use crate::layout::word_ranges;
use crate::types::{Candidate, ComputeDevice, OcrOptions, Quad, RecognitionLevel, TextLine, TextWord};

fn ns_error(e: &NSError) -> Error {
    Error::platform(e.code() as i64, format!("Vision: {}", e.localizedDescription()))
}

// ---------------------------------------------------------------------------------------------
// Frame → CGImage (zero copy)
// ---------------------------------------------------------------------------------------------

unsafe extern "C-unwind" fn release_frame_data(info: *mut c_void, _data: NonNull<c_void>, _size: usize) {
    // SAFETY: `info` is the `Box<Arc<[u8]>>` leaked in `cg_image`; CoreGraphics calls this
    // exactly once, when the provider (and every image using it) is gone.
    drop(unsafe { Box::from_raw(info.cast::<Arc<[u8]>>()) });
}

/// Wrap `crop` of `frame` in a `CGImage` that points straight into the frame's shared pixel
/// buffer (no copy): the crop is expressed as a pointer offset plus the frame's stride. The
/// image keeps the buffer alive through its own `Arc` clone.
pub(crate) fn cg_image(frame: &Frame, crop: PixelRect) -> Result<CFRetained<CGImage>> {
    let bpp = frame.format.bytes_per_pixel();
    let Some((offset, len)) = crop_span(frame.width, frame.height, frame.stride, bpp, frame.data.len(), crop)
    else {
        return Err(Error::InvalidArgument(format!(
            "crop {crop:?} outside {}x{} frame, or its pixel buffer ({} bytes, stride {}) is shorter \
             than its geometry",
            frame.width,
            frame.height,
            frame.data.len(),
            frame.stride
        )));
    };
    let keep: *mut Arc<[u8]> = Box::into_raw(Box::new(frame.data.clone()));
    // SAFETY: `crop_span` checked (without overflow) that `offset + len <= data.len()`, so the
    // pointer range is in bounds. The buffer is immutable (`Arc<[u8]>`) and kept alive by
    // `keep` until the release callback runs — which may be well after this call returns and
    // on another thread, since Vision releases its image asynchronously.
    let provider = unsafe {
        let ptr = frame.data.as_ptr().add(offset).cast::<c_void>();
        CGDataProvider::with_data(keep.cast(), ptr, len, Some(release_frame_data))
    };
    let Some(provider) = provider else {
        // Apple does not document whether the release callback runs when creation fails, so
        // freeing `keep` here could double-free. Leak the one `Arc` clone instead: this path
        // is only reachable when CoreGraphics cannot allocate.
        return Err(Error::other("CGDataProviderCreateWithData failed"));
    };
    // Screen pixels are opaque; telling CoreGraphics to ignore alpha avoids premultiply work.
    let info = match frame.format {
        PixelFormat::Bgra8 => CGImageAlphaInfo::NoneSkipFirst.0 | CGImageByteOrderInfo::Order32Little.0,
        PixelFormat::Rgba8 => CGImageAlphaInfo::NoneSkipLast.0 | CGImageByteOrderInfo::OrderDefault.0,
    };
    // SAFETY: `kCGColorSpaceSRGB` is an immutable framework constant.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }));
    // SAFETY: geometry matches the provider's byte range (`len` covers `height` rows of
    // `stride` bytes, the last one only `width * 4`); `decode` may be null.
    unsafe {
        CGImage::new(
            crop.width as usize,
            crop.height as usize,
            8,
            32,
            frame.stride,
            space.as_deref(),
            CGBitmapInfo(info),
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .ok_or_else(|| Error::other("CGImageCreate failed"))
}

/// `vImage_Buffer` from Accelerate's vImage.
#[repr(C)]
struct VImageBuffer {
    data: *mut c_void,
    height: usize,
    width: usize,
    row_bytes: usize,
}

#[link(name = "Accelerate", kind = "framework")]
extern "C" {
    /// `vImage_Error vImageScale_ARGB8888(const vImage_Buffer *src, const vImage_Buffer *dest,
    /// void *tempBuffer, vImage_Flags flags)`; works on any 4-channel 8-bit interleaved layout.
    fn vImageScale_ARGB8888(
        src: *const VImageBuffer,
        dest: *const VImageBuffer,
        temp_buffer: *mut c_void,
        flags: u32,
    ) -> isize;
}

/// Resample `crop` of `frame` to `out_w` x `out_h` tightly packed pixels with vImage (Lanczos,
/// vectorised and multi-threaded). `None` if the geometry is invalid or vImage reports an error.
pub(crate) fn vimage_scale(frame: &Frame, crop: PixelRect, out_w: u32, out_h: u32) -> Option<Vec<u8>> {
    let bpp = frame.format.bytes_per_pixel();
    if out_w == 0 || out_h == 0 {
        return None;
    }
    let (offset, _) = crop_span(frame.width, frame.height, frame.stride, bpp, frame.data.len(), crop)?;
    // Checked: a wrapped size would give vImage a buffer smaller than `dest` describes.
    let out_len = (out_w as usize).checked_mul(out_h as usize)?.checked_mul(bpp)?;
    let mut out = vec![0u8; out_len];
    // SAFETY: `crop_span` checked (without overflow) that the crop's rows — `height` rows of
    // `width * 4` bytes, `row_bytes` apart, with `row_bytes` at least a row — lie inside the
    // buffer; vImage never writes through `src`.
    let src = VImageBuffer {
        data: unsafe { frame.data.as_ptr().add(offset) } as *mut c_void,
        height: crop.height as usize,
        width: crop.width as usize,
        row_bytes: frame.stride,
    };
    let dest = VImageBuffer {
        data: out.as_mut_ptr().cast(),
        height: out_h as usize,
        width: out_w as usize,
        row_bytes: out_w as usize * bpp,
    };
    // SAFETY: both buffers describe live allocations of the stated geometry (`out` holds
    // exactly `out_h` rows of `out_w * 4` bytes); a null temp buffer lets vImage allocate its
    // own; flags 0 selects the default resampler and threading.
    let err = unsafe { vImageScale_ARGB8888(&src, &dest, std::ptr::null_mut(), 0) };
    (err == 0).then_some(out)
}

/// Run `requests` against `image`.
fn perform(image: &CGImage, requests: &[&VNRequest]) -> Result<()> {
    let options = NSDictionary::new();
    // SAFETY: an empty options dictionary is valid for any image handler.
    let handler = unsafe {
        VNImageRequestHandler::initWithCGImage_options(VNImageRequestHandler::alloc(), image, &options)
    };
    let array = NSArray::from_slice(requests);
    handler.performRequests_error(&array).map_err(|e| ns_error(&e))
}

// ---------------------------------------------------------------------------------------------
// Text recognition
// ---------------------------------------------------------------------------------------------

/// A `VNRecognizeTextRequest` plus a fingerprint of the configuration last applied to it, so
/// reusing a pooled request with unchanged options costs no Objective-C calls.
struct TextRequest {
    request: Retained<VNRecognizeTextRequest>,
    applied: Option<u64>,
}

// SAFETY: a `VNRequest` may be used from any thread as long as it is not used by two threads at
// once. A `TextRequest` is only ever owned by one thread at a time: it lives in the pool's
// mutex or is checked out by exactly one recognition call.
unsafe impl Send for TextRequest {}

impl TextRequest {
    fn new() -> Self {
        Self { request: VNRecognizeTextRequest::new(), applied: None }
    }

    fn configure(&mut self, opts: &OcrOptions, fingerprint: u64) {
        if self.applied == Some(fingerprint) {
            return;
        }
        let r = &self.request;
        // Revision first: it decides which languages and compute devices are valid.
        let (supported, default) = supported_revisions();
        let revision = opts.revision.filter(|r| supported.contains(r)).unwrap_or(default);
        // SAFETY: plain property accessors; the revision is one Vision reports as supported
        // (an unsupported one would raise).
        unsafe {
            if r.revision() != revision {
                r.setRevision(revision);
            }
        }
        r.setRecognitionLevel(match opts.level {
            RecognitionLevel::Fast => VNRequestTextRecognitionLevel::Fast,
            RecognitionLevel::Accurate => VNRequestTextRecognitionLevel::Accurate,
        });
        r.setUsesLanguageCorrection(opts.language_correction);
        let langs: Vec<Retained<NSString>> = opts.languages.iter().map(|l| NSString::from_str(l)).collect();
        r.setRecognitionLanguages(&NSArray::from_retained_slice(&langs));
        let words: Vec<Retained<NSString>> =
            opts.custom_words.iter().map(|w| NSString::from_str(w)).collect();
        r.setCustomWords(&NSArray::from_retained_slice(&words));
        // `automaticallyDetectsLanguage` only exists on macOS 13+.
        if r.respondsToSelector(sel!(setAutomaticallyDetectsLanguage:)) {
            r.setAutomaticallyDetectsLanguage(opts.auto_detect_language);
        }
        apply_compute_device(r, opts.compute);
        self.applied = Some(fingerprint);
    }
}

/// Which kind of `MLComputeDevice` an object is, from its class name (`MLCPUComputeDevice`,
/// `MLGPUComputeDevice`, `MLNeuralEngineComputeDevice`).
fn device_kind(device: &AnyObject) -> Option<ComputeDevice> {
    let name = device.class().name().to_str().ok()?;
    if name.contains("NeuralEngine") {
        Some(ComputeDevice::NeuralEngine)
    } else if name.contains("GPU") {
        Some(ComputeDevice::Gpu)
    } else if name.contains("CPU") {
        Some(ComputeDevice::Cpu)
    } else {
        None
    }
}

type StageDevices = NSDictionary<NSString, NSArray<AnyObject>>;

/// `-[VNRequest supportedComputeStageDevicesAndReturnError:]` (macOS 14+), sent by hand so the
/// crate does not need CoreML bindings. `None` on older systems or on error.
fn stage_devices(request: &VNRequest) -> Option<Retained<StageDevices>> {
    if !request.respondsToSelector(sel!(supportedComputeStageDevicesAndReturnError:)) {
        return None;
    }
    // SAFETY: the selector exists (checked), takes an NSError out-pointer and returns a
    // nullable NSDictionary<VNComputeStage (NSString), NSArray<id<MLComputeDevice>>>.
    let result: std::result::Result<Retained<StageDevices>, Retained<NSError>> =
        unsafe { msg_send![request, supportedComputeStageDevicesAndReturnError: _] };
    result.ok()
}

/// Pin every compute stage of `request` to `want` where the stage supports it, and clear any
/// earlier pin otherwise (pooled requests are reused across options).
fn apply_compute_device(request: &VNRequest, want: ComputeDevice) {
    let Some(stages) = stage_devices(request) else { return };
    for stage in stages.allKeys().iter() {
        let devices = stages.objectForKey(&stage);
        let pick = match want {
            ComputeDevice::Auto => None,
            _ => devices.as_ref().and_then(|d| d.iter().find(|dev| device_kind(dev) == Some(want))),
        };
        // SAFETY: the selector exists wherever `supportedComputeStageDevices` does; it takes a
        // nullable id<MLComputeDevice> (one Vision just listed for this stage, or nil to
        // unpin) and the stage key.
        let _: () =
            unsafe { msg_send![request, setComputeDevice: pick.as_deref(), forComputeStage: &*stage] };
    }
}

/// The compute devices each stage of text recognition can run on at `level`, as
/// `(stage name, devices)`. Empty before macOS 14.
pub(crate) fn supported_compute_devices(level: RecognitionLevel) -> Vec<(String, Vec<ComputeDevice>)> {
    autoreleasepool(|_| {
        let mut req = TextRequest::new();
        req.configure(&OcrOptions { level, ..OcrOptions::default() }, 0);
        let Some(stages) = stage_devices(&req.request) else { return Vec::new() };
        let mut out: Vec<(String, Vec<ComputeDevice>)> = stages
            .allKeys()
            .iter()
            .map(|stage| {
                let mut kinds: Vec<ComputeDevice> = stages
                    .objectForKey(&stage)
                    .map(|d| d.iter().filter_map(|dev| device_kind(&dev)).collect())
                    .unwrap_or_default();
                kinds.dedup();
                (stage.to_string(), kinds)
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    })
}

/// Revisions of `VNRecognizeTextRequest` this system supports, ascending, and the default.
pub(crate) fn supported_revisions() -> (Vec<usize>, usize) {
    static REVISIONS: OnceLock<(Vec<usize>, usize)> = OnceLock::new();
    REVISIONS
        .get_or_init(|| {
            // Callers (e.g. `VisionOcr::supported_revisions`) may be on a thread with no pool.
            autoreleasepool(|_| {
                let class = VNRecognizeTextRequest::class();
                // SAFETY: `+supportedRevisions` and `+defaultRevision` are class properties of
                // every VNRequest subclass; sent to the subclass so they describe text
                // recognition.
                let (set, default): (Retained<NSIndexSet>, usize) =
                    unsafe { (msg_send![class, supportedRevisions], msg_send![class, defaultRevision]) };
                ((1..=16).filter(|&r| set.containsIndex(r)).collect(), default)
            })
        })
        .clone()
}

/// Whether the Objective-C runtime has a class called `name` (used to report which Vision
/// request classes this OS ships).
pub(crate) fn class_exists(name: &str) -> bool {
    std::ffi::CString::new(name).is_ok_and(|c| objc2::runtime::AnyClass::get(&c).is_some())
}

/// Language codes Vision can recognise at `level` (macOS 12+).
pub(crate) fn supported_languages(level: RecognitionLevel) -> Result<Vec<String>> {
    autoreleasepool(|_| {
        let mut req = TextRequest::new();
        req.configure(&OcrOptions { level, ..OcrOptions::default() }, 0);
        // SAFETY: plain query on a configured request; errors are returned, not thrown.
        let langs =
            unsafe { req.request.supportedRecognitionLanguagesAndReturnError() }.map_err(|e| ns_error(&e))?;
        Ok(langs.iter().map(|l| l.to_string()).collect())
    })
}

/// A counting semaphore limiting how many Vision recognitions of one level run at once.
///
/// Measured on an M5 Pro (see `BENCHMARKS.md`): Vision does not scale with concurrent
/// requests. Two fast requests at once yield 1.2x the throughput of one and more yield
/// nothing; the accurate level yields 1.0x at any thread count. Extra parallel calls only add
/// latency and memory, so callers beyond the limit wait their turn here instead.
struct Gate {
    limit: usize,
    running: Mutex<usize>,
    freed: Condvar,
}

impl Gate {
    const fn new(limit: usize) -> Self {
        Self { limit, running: Mutex::new(0), freed: Condvar::new() }
    }

    fn enter(&self) -> GateGuard<'_> {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        while *running >= self.limit {
            running = self.freed.wait(running).unwrap_or_else(|e| e.into_inner());
        }
        *running += 1;
        GateGuard(self)
    }
}

struct GateGuard<'a>(&'a Gate);

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        *self.0.running.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        self.0.freed.notify_one();
    }
}

/// Concurrent recognitions allowed per level, process-wide.
pub(crate) const FAST_CONCURRENCY: usize = 2;
pub(crate) const ACCURATE_CONCURRENCY: usize = 1;
static FAST_GATE: Gate = Gate::new(FAST_CONCURRENCY);
static ACCURATE_GATE: Gate = Gate::new(ACCURATE_CONCURRENCY);

/// A pool of idle requests; each recognition call checks one out and returns it.
pub(crate) struct RequestPool {
    free: Mutex<Vec<TextRequest>>,
}

impl RequestPool {
    pub(crate) fn new() -> Self {
        Self { free: Mutex::new(Vec::new()) }
    }

    fn take(&self) -> TextRequest {
        self.free.lock().unwrap_or_else(|e| e.into_inner()).pop().unwrap_or_else(TextRequest::new)
    }

    fn give(&self, r: TextRequest) {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        if free.len() < 8 {
            free.push(r);
        }
    }

    /// Recognise text in `crop` of `frame`, returning lines in global points (unsorted).
    pub(crate) fn recognize(
        &self,
        frame: &Frame,
        crop: PixelRect,
        opts: &OcrOptions,
        fingerprint: u64,
    ) -> Result<Vec<TextLine>> {
        Ok(self.recognize_rois(frame, crop, &[crop], opts, fingerprint)?.pop().unwrap_or_default())
    }

    /// Recognise several regions of interest (`rois`, frame pixels inside `crop`) with one
    /// image and one `performRequests:` call: one request per region, each restricted with
    /// `regionOfInterest`. The result is aligned with `rois`; lines are in global points.
    pub(crate) fn recognize_rois(
        &self,
        frame: &Frame,
        crop: PixelRect,
        rois: &[PixelRect],
        opts: &OcrOptions,
        fingerprint: u64,
    ) -> Result<Vec<Vec<TextLine>>> {
        if rois.is_empty() {
            return Ok(Vec::new());
        }
        let image = cg_image(frame, crop)?;
        let mut reqs: Vec<TextRequest> = rois.iter().map(|_| self.take()).collect();
        let out = autoreleasepool(|_| {
            let mut mappers = Vec::with_capacity(rois.len());
            for (req, roi) in reqs.iter_mut().zip(rois) {
                let roi = roi.clamped_to(crop);
                let mapper = Mapper::new(frame.bounds, frame.width, frame.height, roi);
                req.configure(opts, fingerprint);
                let min_h = opts.min_text_height.map_or(0.0, |pt| mapper.min_text_height_fraction(pt));
                req.request.setMinimumTextHeight(min_h);
                // SAFETY: a rectangle within the unit square, as Vision requires.
                unsafe { req.request.setRegionOfInterest(normalized_roi(crop, roi)) };
                mappers.push(mapper);
            }
            let refs: Vec<&VNRequest> = reqs.iter().map(|r| -> &VNRequest { &r.request }).collect();
            {
                let _turn = match opts.level {
                    RecognitionLevel::Fast => FAST_GATE.enter(),
                    RecognitionLevel::Accurate => ACCURATE_GATE.enter(),
                };
                perform(&image, &refs)?;
            }
            Ok(reqs.iter().zip(&mappers).map(|(r, m)| extract(&r.request, m, opts)).collect())
        });
        reqs.into_iter().for_each(|r| self.give(r));
        out
    }
}

/// `roi` (frame pixels, inside `crop`) as Vision's `regionOfInterest`: normalized to the image
/// with the origin at the bottom-left, clamped to the unit square.
fn normalized_roi(crop: PixelRect, roi: PixelRect) -> CGRect {
    if roi.is_empty() || crop.is_empty() {
        return CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(1.0, 1.0));
    }
    let (cw, ch) = (crop.width as f64, crop.height as f64);
    let x = ((roi.x - crop.x) as f64 / cw).clamp(0.0, 1.0);
    let w = (roi.width as f64 / cw).min(1.0 - x);
    let top = (roi.y - crop.y) as f64 / ch;
    let h = (roi.height as f64 / ch).min(1.0);
    let y = (1.0 - top - h).clamp(0.0, 1.0 - h);
    CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))
}

fn utf16_offsets(text: &str) -> Vec<usize> {
    // offsets[i] = UTF-16 index of byte i (only meaningful at char boundaries); one extra slot
    // for `text.len()`.
    let mut offsets = vec![0usize; text.len() + 1];
    let mut u = 0usize;
    for (b, c) in text.char_indices() {
        offsets[b] = u;
        u += c.len_utf16();
    }
    offsets[text.len()] = u;
    offsets
}

/// Normalized box of UTF-16 range `range` of `text`, via `-[VNRecognizedText
/// boundingBoxForRange:error:]` (not exposed by `objc2-vision`, so sent by hand).
fn range_box(text: &VNRecognizedText, range: NSRange) -> Option<CGRect> {
    // SAFETY: the selector exists on VNRecognizedText (macOS 10.15+), takes an NSRange and an
    // NSError out-pointer and returns a nullable VNRectangleObservation.
    let obs: std::result::Result<Retained<VNRectangleObservation>, Retained<NSError>> =
        unsafe { msg_send![text, boundingBoxForRange: range, error: _] };
    // SAFETY: plain property read.
    obs.ok().map(|o| unsafe { o.boundingBox() })
}

fn extract(req: &VNRecognizeTextRequest, mapper: &Mapper, opts: &OcrOptions) -> Vec<TextLine> {
    let Some(results) = req.results() else { return Vec::new() };
    let n = opts.candidates.clamp(1, 10);
    let mut lines = Vec::with_capacity(results.len());
    for obs in results.iter() {
        let cands = obs.topCandidates(n);
        let Some(best) = cands.firstObject() else { continue };
        let confidence = best.confidence();
        if confidence < opts.min_confidence {
            continue;
        }
        let text = best.string().to_string();
        if text.trim().is_empty() {
            continue;
        }
        // SAFETY: plain property read.
        let bb = unsafe { obs.boundingBox() };
        let bounds = mapper.normalized_to_points(bb.origin.x, bb.origin.y, bb.size.width, bb.size.height);
        let mut line = TextLine::new(text, bounds, confidence);
        // SAFETY: plain property reads of the observation's corner points.
        let corners = unsafe { [obs.topLeft(), obs.topRight(), obs.bottomRight(), obs.bottomLeft()] };
        let [tl, tr, br, bl] = corners.map(|p| mapper.normalized_point_to_points(p.x, p.y));
        let quad = Quad { top_left: tl, top_right: tr, bottom_right: br, bottom_left: bl };
        if quad.angle_degrees().abs() > 1.0 {
            line.rotated = Some(quad);
        }
        if opts.word_boxes && line.words.len() > 1 {
            measure_words(&best, &mut line, mapper);
        }
        if n > 1 {
            line.candidates = cands
                .iter()
                .map(|c| Candidate { text: c.string().to_string(), confidence: c.confidence() })
                .collect();
        }
        lines.push(line);
    }
    lines
}

fn measure_words(best: &VNRecognizedText, line: &mut TextLine, mapper: &Mapper) {
    let offsets = utf16_offsets(&line.text);
    let mut measured = Vec::with_capacity(line.words.len());
    for (s, e) in word_ranges(&line.text) {
        let range = NSRange::new(offsets[s], offsets[e] - offsets[s]);
        let Some(bb) = range_box(best, range) else { return };
        let r = mapper.normalized_to_points(bb.origin.x, bb.origin.y, bb.size.width, bb.size.height);
        measured.push(TextWord {
            text: line.text[s..e].to_string(),
            bounds: r,
            start: s,
            end: e,
            measured: true,
        });
    }
    // Some revisions answer every range with the whole line box; that is no better than the
    // interpolated boxes we already have.
    let all_line = measured.iter().all(|w| (w.bounds.width - line.bounds.width).abs() < 0.5);
    if !all_line && measured.len() == line.words.len() {
        line.words = measured;
    }
}

// ---------------------------------------------------------------------------------------------
// Detectors
// ---------------------------------------------------------------------------------------------

/// `VNDetectTextRectanglesRequest`: where text is, without reading it.
pub(crate) fn detect_text_boxes(frame: &Frame, crop: PixelRect) -> Result<Vec<Rect>> {
    let image = cg_image(frame, crop)?;
    let mapper = Mapper::new(frame.bounds, frame.width, frame.height, crop);
    autoreleasepool(|_| {
        // SAFETY: plain allocation; property setters below are simple scalars.
        let req = unsafe { VNDetectTextRectanglesRequest::new() };
        perform(&image, &[&req])?;
        // SAFETY: plain property reads.
        let Some(results) = (unsafe { req.results() }) else { return Ok(Vec::new()) };
        Ok(results
            .iter()
            .map(|o| {
                let bb = unsafe { o.boundingBox() };
                mapper.normalized_to_points(bb.origin.x, bb.origin.y, bb.size.width, bb.size.height)
            })
            .collect())
    })
}

/// `v` clamped to `0.0..=1.0`, with NaN mapped to 0.
fn unit(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(0.0, 1.0)
    }
}

/// `VNDetectRectanglesRequest` tuned for UI: axis-aligned boxes, any aspect ratio.
pub(crate) fn detect_rectangles(
    frame: &Frame,
    crop: PixelRect,
    min_size: f32,
    max_results: usize,
    min_confidence: f32,
) -> Result<Vec<(Rect, f32)>> {
    let image = cg_image(frame, crop)?;
    let mapper = Mapper::new(frame.bounds, frame.width, frame.height, crop);
    autoreleasepool(|_| {
        // SAFETY: plain allocation and scalar property setters with in-range values (`unit`
        // maps NaN to 0, which `f32::clamp` alone would pass through).
        let req = unsafe {
            let req = VNDetectRectanglesRequest::new();
            req.setMinimumAspectRatio(0.0);
            req.setMaximumAspectRatio(1.0);
            req.setMinimumSize(unit(min_size));
            req.setQuadratureTolerance(5.0);
            req.setMinimumConfidence(unit(min_confidence));
            req.setMaximumObservations(max_results);
            req
        };
        perform(&image, &[&req])?;
        // SAFETY: plain property reads.
        let Some(results) = (unsafe { req.results() }) else { return Ok(Vec::new()) };
        Ok(results
            .iter()
            .map(|o| {
                let (bb, c) = unsafe { (o.boundingBox(), o.confidence()) };
                (mapper.normalized_to_points(bb.origin.x, bb.origin.y, bb.size.width, bb.size.height), c)
            })
            .collect())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_limits_concurrency() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let gate = Gate::new(2);
        let (inside, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..50 {
                        let _turn = gate.enter();
                        let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        std::thread::yield_now();
                        inside.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            }
        });
        assert_eq!(*gate.running.lock().unwrap(), 0);
        let peak = peak.load(Ordering::SeqCst);
        assert!((1..=2).contains(&peak), "peak {peak}");
    }

    #[test]
    fn unit_interval_never_passes_nan() {
        assert_eq!(unit(f32::NAN), 0.0);
        assert_eq!(unit(-1.0), 0.0);
        assert_eq!(unit(0.25), 0.25);
        assert_eq!(unit(f32::INFINITY), 1.0);
    }

    #[test]
    fn roi_normalization_flips_y() {
        let crop = PixelRect::new(100, 200, 400, 200);
        let r = normalized_roi(crop, PixelRect::new(200, 250, 100, 50));
        assert_eq!((r.origin.x, r.origin.y, r.size.width, r.size.height), (0.25, 0.5, 0.25, 0.25));
        let whole = normalized_roi(crop, crop);
        assert_eq!(
            (whole.origin.x, whole.origin.y, whole.size.width, whole.size.height),
            (0.0, 0.0, 1.0, 1.0)
        );
    }

    #[test]
    fn utf16_offsets_handle_surrogates() {
        let s = "a😀b é";
        let o = utf16_offsets(s);
        assert_eq!(o[0], 0);
        assert_eq!(o[1], 1); // after 'a'
        assert_eq!(o[5], 3); // 'b' after a 2-unit emoji
        assert_eq!(o[s.len()], 6);
    }

    #[test]
    fn cg_image_is_zero_copy_and_stride_aware() {
        // 4x3 BGRA with 8 bytes of row padding.
        let stride = 4 * 4 + 8;
        let data = vec![0x7fu8; stride * 3];
        let f = Frame::new(4, 3, stride, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 4.0, 3.0), data);
        let before = Arc::strong_count(&f.data);
        let img = cg_image(&f, PixelRect::new(1, 1, 2, 2)).unwrap();
        assert_eq!(CGImage::width(Some(&img)), 2);
        assert_eq!(CGImage::height(Some(&img)), 2);
        assert_eq!(CGImage::bytes_per_row(Some(&img)), stride);
        assert_eq!(Arc::strong_count(&f.data), before + 1, "image holds the shared buffer");
        drop(img);
        assert_eq!(Arc::strong_count(&f.data), before, "released with the image");
        assert!(cg_image(&f, PixelRect::new(3, 0, 2, 1)).is_err());
    }

    /// A frame whose public fields disagree with its buffer: a stride so large that row
    /// offsets wrap around `usize`. The bounds checks must reject it instead of handing
    /// CoreGraphics or vImage a pointer outside the buffer.
    fn inconsistent_frame() -> Frame {
        let mut f = Frame::new(1, 1, 4, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 1.0, 3.0), vec![0u8; 4]);
        f.height = 3;
        f.stride = 1usize << (usize::BITS - 1);
        f
    }

    #[test]
    fn cg_image_rejects_wrapping_geometry() {
        let f = inconsistent_frame();
        assert!(cg_image(&f, PixelRect::new(0, 2, 1, 1)).is_err());
        assert!(cg_image(&f, PixelRect::new(0, 0, 1, 3)).is_err());
        let ok = Frame::new(4, 4, 16, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 4.0, 4.0), vec![0u8; 64]);
        assert!(cg_image(&ok, PixelRect::new(u32::MAX, 0, 2, 1)).is_err());
    }

    #[test]
    fn vimage_scale_rejects_bad_geometry() {
        let f = inconsistent_frame();
        assert!(vimage_scale(&f, PixelRect::new(0, 0, 1, 3), 1, 1).is_none());
        // A stride shorter than a row (rows would overlap) is not a valid source either.
        let mut short =
            Frame::new(4, 4, 16, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 4.0, 4.0), vec![0u8; 64]);
        short.stride = 0;
        assert!(vimage_scale(&short, PixelRect::new(0, 0, 4, 4), 2, 2).is_none());
        let ok = Frame::new(4, 4, 16, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 4.0, 4.0), vec![9u8; 64]);
        assert_eq!(vimage_scale(&ok, PixelRect::new(0, 0, 4, 4), 3, 3).map(|v| v.len()), Some(36));
    }
}
