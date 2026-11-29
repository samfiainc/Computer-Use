//! Vision framework FFI: frame → `CGImage` without copying, `VNRecognizeTextRequest`
//! configuration and pooling, and conversion of observations into [`TextLine`]s.
//!
//! Everything `unsafe` in the crate lives here.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use cu_core::{Error, Frame, PixelFormat, Rect, Result};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::NSObjectProtocol;
use objc2::{msg_send, sel, AllocAnyThread};
use objc2_core_foundation::{CFRetained, CGRect};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSRange, NSString};
use objc2_vision::{
    VNDetectRectanglesRequest, VNDetectTextRectanglesRequest, VNImageRequestHandler, VNRecognizeTextRequest,
    VNRecognizedText, VNRectangleObservation, VNRequest, VNRequestTextRecognitionLevel,
};

use crate::geometry::{Mapper, PixelRect};
use crate::layout::word_ranges;
use crate::types::{Candidate, OcrOptions, RecognitionLevel, TextLine, TextWord};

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
    if crop.is_empty() || crop.x + crop.width > frame.width || crop.y + crop.height > frame.height {
        return Err(Error::InvalidArgument(format!(
            "crop {crop:?} outside {}x{} frame",
            frame.width, frame.height
        )));
    }
    let bpp = frame.format.bytes_per_pixel();
    let offset = crop.y as usize * frame.stride + crop.x as usize * bpp;
    let len = (crop.height as usize - 1) * frame.stride + crop.width as usize * bpp;
    if frame.stride < frame.width as usize * bpp || offset + len > frame.data.len() {
        return Err(Error::InvalidArgument("frame pixel buffer is shorter than its geometry".into()));
    }
    let keep: *mut Arc<[u8]> = Box::into_raw(Box::new(frame.data.clone()));
    // SAFETY: `offset + len <= data.len()` was checked, so the pointer range is in bounds. The
    // buffer is immutable (`Arc<[u8]>`) and kept alive by `keep` until the release callback
    // runs; on failure CoreGraphics does not call the callback, so we free `keep` ourselves.
    let provider = unsafe {
        let ptr = frame.data.as_ptr().add(offset).cast::<c_void>();
        CGDataProvider::with_data(keep.cast(), ptr, len, Some(release_frame_data))
    };
    let Some(provider) = provider else {
        // SAFETY: the provider was not created, so `keep` is still exclusively ours.
        drop(unsafe { Box::from_raw(keep) });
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
        self.applied = Some(fingerprint);
    }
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
        let image = cg_image(frame, crop)?;
        let mapper = Mapper::new(frame.bounds, frame.width, frame.height, crop);
        let mut req = self.take();
        let out = autoreleasepool(|_| {
            req.configure(opts, fingerprint);
            let min_h = opts.min_text_height.map_or(0.0, |pt| mapper.min_text_height_fraction(pt));
            req.request.setMinimumTextHeight(min_h);
            perform(&image, &[&req.request])?;
            Ok(extract(&req.request, &mapper, opts))
        });
        self.give(req);
        out
    }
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
        // SAFETY: plain allocation and scalar property setters with in-range values.
        let req = unsafe {
            let req = VNDetectRectanglesRequest::new();
            req.setMinimumAspectRatio(0.0);
            req.setMaximumAspectRatio(1.0);
            req.setMinimumSize(min_size.clamp(0.0, 1.0));
            req.setQuadratureTolerance(5.0);
            req.setMinimumConfidence(min_confidence.clamp(0.0, 1.0));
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
}
