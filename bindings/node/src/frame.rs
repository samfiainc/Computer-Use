//! Captured frames: metadata, zero-copy pixel access and encoding.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cu_core::{Frame, PixelFormat};
use cu_image::{EncodeOptions, Filter, Fit, Format};
use napi::bindgen_prelude::{AsyncTask, Buffer};
use napi::{sys, Env, Unknown};
use napi_derive::napi;

use crate::bridge::value;
use crate::computer::{camel, NativeMarks};
use crate::error::{invalid, to_napi, Result};
use crate::num::{limit_u32, opt_limit};
use crate::task::Job;

/// A rectangle in global logical points.
#[napi(object)]
#[derive(Debug, Clone, Copy)]
pub struct NativeRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl From<cu_core::Rect> for NativeRect {
    fn from(r: cu_core::Rect) -> Self {
        Self { x: r.x, y: r.y, width: r.width, height: r.height }
    }
}

impl From<NativeRect> for cu_core::Rect {
    fn from(r: NativeRect) -> Self {
        cu_core::Rect::new(r.x, r.y, r.width, r.height)
    }
}

/// Size limits applied before encoding; unset limits do not apply and nothing is ever enlarged.
#[napi(object)]
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeFit {
    pub max_long_edge: Option<f64>,
    pub max_short_edge: Option<f64>,
    pub max_pixels: Option<f64>,
    pub max_pixels_per_point: Option<f64>,
}

impl NativeFit {
    /// `Infinity` means "no limit" for every field; `NaN`, negative limits and a density that
    /// is not positive are errors rather than silently "no limit".
    fn resolve(self) -> Result<Fit> {
        let max_pixels = match self.max_pixels {
            Some(p) if p.is_nan() || p < 0.0 => {
                return Err(invalid(format!("maxPixels must be a non-negative number, got {p}")))
            }
            Some(p) if p.is_finite() => Some(p.max(1.0) as u64),
            _ => None,
        };
        let max_pixels_per_point = match self.max_pixels_per_point {
            Some(p) if p.is_nan() || p <= 0.0 => {
                return Err(invalid(format!("maxPixelsPerPoint must be a positive number, got {p}")))
            }
            Some(p) if p.is_finite() => Some(p),
            _ => None,
        };
        let edge = |name, value: Option<f64>| opt_limit(name, value.filter(|v| *v != f64::INFINITY));
        Ok(Fit {
            max_long_edge: edge("maxLongEdge", self.max_long_edge)?,
            max_short_edge: edge("maxShortEdge", self.max_short_edge)?,
            max_pixels,
            max_pixels_per_point,
        })
    }
}

/// Encoder settings. `format` is `png` (default), `jpeg`, `qoi` or `webp`.
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct NativeEncodeOptions {
    pub format: Option<String>,
    /// JPEG quality, 1..=100 (default 80).
    pub quality: Option<f64>,
    pub fit: Option<NativeFit>,
}

impl NativeEncodeOptions {
    fn resolve(&self) -> Result<EncodeOptions> {
        let mut options = match self.format.as_deref().unwrap_or("png") {
            "png" => EncodeOptions::png(),
            "jpeg" | "jpg" => {
                EncodeOptions::jpeg(opt_limit("quality", self.quality)?.unwrap_or(80).clamp(1, 100) as u8)
            }
            "qoi" => EncodeOptions::qoi(),
            "webp" => EncodeOptions::webp(),
            other => return Err(invalid(format!("unknown image format {other:?}"))),
        };
        options.fit = self.fit.map(NativeFit::resolve).transpose()?.filter(|fit| *fit != Fit::NONE);
        options.filter = Filter::Auto;
        Ok(options)
    }
}

/// An encoded image and the size it ended up at.
#[napi(object)]
pub struct NativeEncoded {
    pub data: Buffer,
    pub width: u32,
    pub height: u32,
    pub mime_type: String,
}

fn encode(frame: &Frame, options: &EncodeOptions) -> cu_core::Result<NativeEncoded> {
    let mut encoder = cu_image::Encoder::new();
    let info = encoder.encode(frame, options)?.info;
    let mime_type = match info.format {
        Format::Png => "image/png",
        Format::Jpeg => "image/jpeg",
        Format::Qoi => "image/qoi",
        Format::WebP => "image/webp",
    };
    Ok(NativeEncoded {
        data: encoder.bytes().to_vec().into(),
        width: info.width,
        height: info.height,
        mime_type: mime_type.into(),
    })
}

/// The size `fit` would shrink a `width` x `height` pixel image to, as `[width, height]`.
/// `pixels_per_point` is the display's backing scale.
#[napi(catch_unwind)]
pub fn fit_size(width: f64, height: f64, pixels_per_point: f64, fit: NativeFit) -> napi::Result<Vec<u32>> {
    let (width, height) = (limit_u32("width", width)?, limit_u32("height", height)?);
    if pixels_per_point.is_nan() || pixels_per_point <= 0.0 {
        return Err(invalid(format!("pixelsPerPoint must be a positive number, got {pixels_per_point}")));
    }
    let (w, h) = fit.resolve()?.size(width, height, pixels_per_point);
    Ok(vec![w, h])
}

/// One captured image. Cheap to hold: the pixels are shared with the capture backend.
#[napi]
pub struct NativeFrame {
    pub(crate) frame: Frame,
}

impl From<Frame> for NativeFrame {
    fn from(frame: Frame) -> Self {
        Self { frame }
    }
}

#[napi]
impl NativeFrame {
    /// Width in pixels.
    #[napi(catch_unwind, getter)]
    pub fn width(&self) -> u32 {
        self.frame.width
    }

    /// Height in pixels.
    #[napi(catch_unwind, getter)]
    pub fn height(&self) -> u32 {
        self.frame.height
    }

    /// Bytes per row of `pixels()`; may exceed `width * 4`.
    #[napi(catch_unwind, getter)]
    pub fn stride(&self) -> u32 {
        self.frame.stride as u32
    }

    /// `bgra8` or `rgba8`.
    #[napi(catch_unwind, getter)]
    pub fn format(&self) -> &'static str {
        match self.frame.format {
            PixelFormat::Bgra8 => "bgra8",
            PixelFormat::Rgba8 => "rgba8",
        }
    }

    /// The region of the global point space this frame covers.
    #[napi(catch_unwind, getter)]
    pub fn bounds(&self) -> NativeRect {
        self.frame.bounds.into()
    }

    /// Pixels per point.
    #[napi(catch_unwind, getter)]
    pub fn scale(&self) -> f64 {
        self.frame.scale_x()
    }

    /// Capture counter; equal values mean the same frame.
    #[napi(catch_unwind, getter)]
    pub fn sequence(&self) -> f64 {
        self.frame.sequence as f64
    }

    /// Capture time in milliseconds since the Unix epoch.
    #[napi(catch_unwind, getter)]
    pub fn captured_at_ms(&self) -> f64 {
        self.frame
            .captured_at
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    }

    /// The raw pixels as a `Buffer` that aliases the native allocation (no copy). The memory is
    /// shared and must be treated as read-only.
    #[napi(catch_unwind, ts_return_type = "Buffer")]
    pub fn pixels<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
        let value = external_view(env.raw(), &self.frame.data)?;
        // SAFETY: `value` is a live Buffer handle created in `env`'s current scope.
        Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), value) })
    }

    /// The pixel at (`x`, `y`) as `[r, g, b, a]`.
    #[napi(catch_unwind)]
    pub fn pixel_at(&self, x: f64, y: f64) -> napi::Result<Vec<u32>> {
        // Fractional coordinates (as `toPixel` produces) round down.
        let in_range = |v: f64, size: u32| v >= 0.0 && v < f64::from(size);
        if !in_range(x, self.frame.width) || !in_range(y, self.frame.height) {
            return Err(invalid(format!("pixel ({x}, {y}) is outside the frame")));
        }
        let (x, y) = (x as u32, y as u32);
        Ok(self.frame.rgba(x, y).iter().map(|&c| u32::from(c)).collect())
    }

    /// A tightly packed RGBA copy, safe to mutate.
    #[napi(catch_unwind)]
    pub fn rgba(&self) -> Buffer {
        self.frame.to_rgba().into()
    }

    /// Encode off the event loop.
    #[napi(catch_unwind, ts_return_type = "Promise<NativeEncoded>")]
    pub fn encode(
        &self,
        options: Option<NativeEncodeOptions>,
    ) -> napi::Result<AsyncTask<Job<NativeEncoded>>> {
        let options = options.unwrap_or_default().resolve()?;
        let frame = self.frame.clone();
        Ok(Job::spawn(move || encode(&frame, &options).map_err(to_napi)))
    }

    /// Encode on the calling thread.
    #[napi(catch_unwind)]
    pub fn encode_sync(&self, options: Option<NativeEncodeOptions>) -> napi::Result<NativeEncoded> {
        encode(&self.frame, &options.unwrap_or_default().resolve()?).map_err(to_napi)
    }

    // --- Set-of-marks annotation and comparison (cu-bridge) ---------------------------------

    /// Draw a set-of-marks overlay on a copy of this frame, off the event loop. `marks` is a
    /// JSON array of `{rect, label}`; `style` is the annotate style as JSON.
    #[napi(catch_unwind, ts_return_type = "Promise<NativeFrame>")]
    pub fn annotate(
        &self,
        marks: String,
        style: Option<String>,
    ) -> napi::Result<AsyncTask<Job<NativeFrame>>> {
        let (marks, style) = (value(Some(&marks), "marks")?, value(style.as_deref(), "style")?);
        let frame = self.frame.clone();
        Ok(Job::spawn(move || {
            cu_bridge::annotate(&frame, &marks, &style).map(NativeFrame::from).map_err(to_napi)
        }))
    }

    /// [`NativeFrame::annotate`] on the calling thread.
    #[napi(catch_unwind)]
    pub fn annotate_sync(&self, marks: String, style: Option<String>) -> napi::Result<NativeFrame> {
        let (marks, style) = (value(Some(&marks), "marks")?, value(style.as_deref(), "style")?);
        cu_bridge::annotate(&self.frame, &marks, &style).map(NativeFrame::from).map_err(to_napi)
    }

    /// Draw the marks of an observation on a copy of this frame, off the event loop.
    #[napi(catch_unwind, ts_return_type = "Promise<NativeFrame>")]
    pub fn annotate_observation(
        &self,
        marks: &NativeMarks,
        style: Option<String>,
    ) -> napi::Result<AsyncTask<Job<NativeFrame>>> {
        let style = value(style.as_deref(), "style")?;
        let (frame, observation) = (self.frame.clone(), Arc::clone(&marks.observation));
        Ok(Job::spawn(move || {
            cu_bridge::annotate_observation(&frame, &observation, &style)
                .map(NativeFrame::from)
                .map_err(to_napi)
        }))
    }

    /// [`NativeFrame::annotate_observation`] on the calling thread.
    #[napi(catch_unwind)]
    pub fn annotate_observation_sync(
        &self,
        marks: &NativeMarks,
        style: Option<String>,
    ) -> napi::Result<NativeFrame> {
        let style = value(style.as_deref(), "style")?;
        cu_bridge::annotate_observation(&self.frame, &marks.observation, &style)
            .map(NativeFrame::from)
            .map_err(to_napi)
    }

    /// What changed between this frame and `other`, as JSON, computed off the event loop.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn diff(&self, other: &NativeFrame, options: Option<String>) -> napi::Result<AsyncTask<Job<String>>> {
        let options = value(options.as_deref(), "diff options")?;
        let (a, b) = (self.frame.clone(), other.frame.clone());
        Ok(Job::spawn(move || {
            cu_bridge::diff_frames(&a, &b, &options).and_then(|d| camel(&d)).map_err(to_napi)
        }))
    }

    /// [`NativeFrame::diff`] on the calling thread.
    #[napi(catch_unwind)]
    pub fn diff_sync(&self, other: &NativeFrame, options: Option<String>) -> napi::Result<String> {
        let options = value(options.as_deref(), "diff options")?;
        cu_bridge::diff_frames(&self.frame, &other.frame, &options).and_then(|d| camel(&d)).map_err(to_napi)
    }

    /// A 64-bit hash of the pixels as 16 lowercase hex digits, computed off the event loop.
    #[napi(catch_unwind, ts_return_type = "Promise<string>")]
    pub fn content_hash(&self) -> AsyncTask<Job<String>> {
        let frame = self.frame.clone();
        Job::spawn(move || Ok(cu_bridge::content_hash_hex(&frame)))
    }

    /// [`NativeFrame::content_hash`] on the calling thread.
    #[napi(catch_unwind)]
    pub fn content_hash_sync(&self) -> String {
        cu_bridge::content_hash_hex(&self.frame)
    }
}

/// One external `Buffer` that is currently alive in some JavaScript environment.
struct View {
    env: usize,
    /// A weak `napi_ref` to the Buffer, or 0 while it is being created.
    reference: usize,
}

/// Allocation address -> the Buffer viewing it. V8 must never hold two external backing stores
/// over the same address at once (nodejs/node#32463), and frames share allocations freely
/// (cloned frames, cached captures), so every view goes through this table.
static VIEWS: Mutex<Option<HashMap<usize, View>>> = Mutex::new(None);

/// Test hook: pretend the runtime forbids external buffers.
pub(crate) static FORCE_COPY: AtomicBool = AtomicBool::new(false);
/// Test hook: the next view finalizer panics once its cleanup is done.
pub(crate) static PANIC_IN_FINALIZER: AtomicBool = AtomicBool::new(false);

/// Number of live entries in the table.
pub(crate) fn view_count() -> usize {
    views(|map| map.len())
}

fn views<R>(f: impl FnOnce(&mut HashMap<usize, View>) -> R) -> R {
    let mut guard = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

/// Run `f` while the table is locked: lets the test hooks panic with the lock held.
pub(crate) fn with_views_locked<R>(f: impl FnOnce() -> R) -> R {
    views(|_| f())
}

fn check(status: sys::napi_status, what: &str) -> napi::Result<()> {
    if status == sys::Status::napi_ok {
        Ok(())
    } else {
        Err(napi::Error::new(napi::Status::from(status), what.to_string()))
    }
}

fn copied(env: sys::napi_env, data: &[u8]) -> napi::Result<sys::napi_value> {
    let mut out = ptr::null_mut();
    // SAFETY: `data` is valid for `data.len()` bytes and N-API copies it before returning.
    let status = unsafe {
        sys::napi_create_buffer_copy(env, data.len(), data.as_ptr().cast(), ptr::null_mut(), &mut out)
    };
    check(status, "failed to copy pixels into a Buffer")?;
    Ok(out)
}

/// Finalizer of an external view: forget it, then release the allocation it kept alive.
///
/// Node runs this on the JavaScript thread of the environment that created the Buffer, some time
/// after the Buffer's backing store was collected (from a `SetImmediate`, or at the latest when
/// the environment is torn down), never during garbage collection itself.
unsafe extern "C" fn release_view(env: sys::napi_env, _data: *mut c_void, hint: *mut c_void) {
    // Unwinding out of an `extern "C"` function aborts the process, so nothing may escape.
    let outcome = std::panic::catch_unwind(|| {
        // SAFETY: `hint` is the `Box<Arc<[u8]>>` leaked in `external_view`, finalized exactly once.
        let data = unsafe { Box::from_raw(hint.cast::<Arc<[u8]>>()) };
        let key = data.as_ptr() as usize;
        // The entry is still this view's: nothing replaces an entry while the `Arc` in `hint`
        // pins the address, and only this finalizer removes it. The env check is defensive.
        let reference = views(|map| match map.get(&key) {
            Some(view) if view.env == env as usize => map.remove(&key).map(|v| v.reference),
            _ => None,
        });
        if let Some(reference) = reference.filter(|r| *r != 0) {
            // SAFETY: the reference was created in this environment and is deleted exactly once.
            unsafe { sys::napi_delete_reference(env, reference as sys::napi_ref) };
        }
        drop(data);
        if PANIC_IN_FINALIZER.swap(false, Ordering::Relaxed) {
            panic!("test panic in a finalizer");
        }
    });
    if let Err(payload) = outcome {
        // A payload whose own `Drop` panics must not get a second chance to unwind.
        std::mem::forget(payload);
    }
}

/// Whether `value` is still a Buffer over all of `data`. A Buffer whose `ArrayBuffer` was
/// detached (`buffer.transfer()`, a failed `postMessage` transfer in some runtimes) reports a
/// zero length and must not be handed out again.
fn views_whole(env: sys::napi_env, value: sys::napi_value, data: &[u8]) -> bool {
    let mut pointer = ptr::null_mut();
    let mut length = 0usize;
    // SAFETY: `value` is a live handle in the current scope; both out-pointers are valid.
    let status = unsafe { sys::napi_get_buffer_info(env, value, &mut pointer, &mut length) };
    status == sys::Status::napi_ok && length == data.len() && pointer as *const u8 == data.as_ptr()
}

/// A Buffer over `data` without copying. Falls back to a copy when the runtime forbids external
/// buffers, or when another live view of the same allocation cannot be reused (it belongs to a
/// different environment, was detached, or was collected but not yet finalized).
///
/// Table invariants:
/// * an entry exists exactly from the moment an address is claimed until the finalizer of the
///   Buffer created for it has run, so at most one external backing store per address exists
///   in the process at any time;
/// * the `Arc` leaked into the finalizer hint keeps the allocation alive (and its address
///   unavailable to the allocator) for as long as the entry exists, so a key is never reused
///   for different memory;
/// * `reference` is only ever dereferenced on the thread of the environment in `env`.
fn external_view(env: sys::napi_env, data: &Arc<[u8]>) -> napi::Result<sys::napi_value> {
    if data.is_empty() || FORCE_COPY.load(Ordering::Relaxed) {
        return copied(env, data);
    }
    let key = data.as_ptr() as usize;
    // Claim the address, or learn who has it. The lock is never held across an N-API call.
    let existing = views(|map| match map.get(&key) {
        Some(view) => Some((view.env, view.reference)),
        None => {
            map.insert(key, View { env: env as usize, reference: 0 });
            None
        }
    });
    if let Some((owner, reference)) = existing {
        if owner == env as usize && reference != 0 {
            let mut value = ptr::null_mut();
            // SAFETY: `reference` is a live reference created in this environment; its entry
            // is removed (and the reference deleted) only by the finalizer, on this thread.
            let status =
                unsafe { sys::napi_get_reference_value(env, reference as sys::napi_ref, &mut value) };
            if status == sys::Status::napi_ok && !value.is_null() && views_whole(env, value, data) {
                return Ok(value);
            }
        }
        return copied(env, data);
    }

    let hint = Box::into_raw(Box::new(Arc::clone(data)));
    let mut value = ptr::null_mut();
    // SAFETY: the pointer stays valid until `release_view` drops the `Arc` in `hint`. Rust never
    // writes the bytes while any `Arc` is alive; JavaScript can (V8 has no read-only buffers),
    // which the package documents as forbidden. Such a write cannot break memory safety here:
    // no length, offset or branch target is ever derived from pixel values.
    let status = unsafe {
        sys::napi_create_external_buffer(
            env,
            data.len(),
            data.as_ptr() as *mut c_void,
            Some(release_view),
            hint.cast(),
            &mut value,
        )
    };
    if status != sys::Status::napi_ok {
        views(|map| map.remove(&key));
        // SAFETY: creation failed, so the finalizer will never run and `hint` is still ours.
        drop(unsafe { Box::from_raw(hint) });
        if status == sys::Status::napi_no_external_buffers_allowed {
            return copied(env, data);
        }
        return check(status, "failed to create an external Buffer").map(|()| value);
    }
    let mut reference = ptr::null_mut();
    // SAFETY: `value` is a live object handle; a zero count makes the reference weak.
    let status = unsafe { sys::napi_create_reference(env, value, 0, &mut reference) };
    if status == sys::Status::napi_ok {
        views(|map| {
            if let Some(view) = map.get_mut(&key) {
                view.reference = reference as usize;
            }
        });
    }
    Ok(value)
}
