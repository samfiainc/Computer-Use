//! Captured frames: metadata, zero-copy pixel access and encoding.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex};

use cu_core::{Frame, PixelFormat};
use cu_image::{EncodeOptions, Filter, Fit, Format};
use napi::bindgen_prelude::{AsyncTask, Buffer};
use napi::{sys, Env, Unknown};
use napi_derive::napi;

use crate::error::{invalid, to_napi, Result};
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
    pub max_long_edge: Option<u32>,
    pub max_short_edge: Option<u32>,
    pub max_pixels: Option<f64>,
    pub max_pixels_per_point: Option<f64>,
}

impl From<NativeFit> for Fit {
    fn from(f: NativeFit) -> Self {
        Fit {
            max_long_edge: f.max_long_edge,
            max_short_edge: f.max_short_edge,
            max_pixels: f.max_pixels.filter(|p| p.is_finite() && *p >= 1.0).map(|p| p as u64),
            max_pixels_per_point: f.max_pixels_per_point.filter(|p| p.is_finite() && *p > 0.0),
        }
    }
}

/// Encoder settings. `format` is `png` (default), `jpeg`, `qoi` or `webp`.
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct NativeEncodeOptions {
    pub format: Option<String>,
    /// JPEG quality, 1..=100 (default 80).
    pub quality: Option<u32>,
    pub fit: Option<NativeFit>,
}

impl NativeEncodeOptions {
    fn resolve(&self) -> Result<EncodeOptions> {
        let mut options = match self.format.as_deref().unwrap_or("png") {
            "png" => EncodeOptions::png(),
            "jpeg" | "jpg" => EncodeOptions::jpeg(self.quality.unwrap_or(80).clamp(1, 100) as u8),
            "qoi" => EncodeOptions::qoi(),
            "webp" => EncodeOptions::webp(),
            other => return Err(invalid(format!("unknown image format {other:?}"))),
        };
        options.fit = self.fit.map(Fit::from).filter(|fit| *fit != Fit::NONE);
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
#[napi]
pub fn fit_size(width: u32, height: u32, pixels_per_point: f64, fit: NativeFit) -> Vec<u32> {
    let (w, h) = Fit::from(fit).size(width, height, pixels_per_point);
    vec![w, h]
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
    #[napi(getter)]
    pub fn width(&self) -> u32 {
        self.frame.width
    }

    /// Height in pixels.
    #[napi(getter)]
    pub fn height(&self) -> u32 {
        self.frame.height
    }

    /// Bytes per row of `pixels()`; may exceed `width * 4`.
    #[napi(getter)]
    pub fn stride(&self) -> u32 {
        self.frame.stride as u32
    }

    /// `bgra8` or `rgba8`.
    #[napi(getter)]
    pub fn format(&self) -> &'static str {
        match self.frame.format {
            PixelFormat::Bgra8 => "bgra8",
            PixelFormat::Rgba8 => "rgba8",
        }
    }

    /// The region of the global point space this frame covers.
    #[napi(getter)]
    pub fn bounds(&self) -> NativeRect {
        self.frame.bounds.into()
    }

    /// Pixels per point.
    #[napi(getter)]
    pub fn scale(&self) -> f64 {
        self.frame.scale_x()
    }

    /// Capture counter; equal values mean the same frame.
    #[napi(getter)]
    pub fn sequence(&self) -> f64 {
        self.frame.sequence as f64
    }

    /// Capture time in milliseconds since the Unix epoch.
    #[napi(getter)]
    pub fn captured_at_ms(&self) -> f64 {
        self.frame
            .captured_at
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64() * 1000.0)
            .unwrap_or(0.0)
    }

    /// The raw pixels as a `Buffer` that aliases the native allocation (no copy). The memory is
    /// shared and must be treated as read-only.
    #[napi(ts_return_type = "Buffer")]
    pub fn pixels<'env>(&self, env: &'env Env) -> napi::Result<Unknown<'env>> {
        let value = external_view(env.raw(), &self.frame.data)?;
        // SAFETY: `value` is a live Buffer handle created in `env`'s current scope.
        Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), value) })
    }

    /// The pixel at (`x`, `y`) as `[r, g, b, a]`.
    #[napi]
    pub fn pixel_at(&self, x: u32, y: u32) -> napi::Result<Vec<u32>> {
        if x >= self.frame.width || y >= self.frame.height {
            return Err(invalid(format!("pixel ({x}, {y}) is outside the frame")));
        }
        Ok(self.frame.rgba(x, y).iter().map(|&c| u32::from(c)).collect())
    }

    /// A tightly packed RGBA copy, safe to mutate.
    #[napi]
    pub fn rgba(&self) -> Buffer {
        self.frame.to_rgba().into()
    }

    /// Encode off the event loop.
    #[napi(ts_return_type = "Promise<NativeEncoded>")]
    pub fn encode(
        &self,
        options: Option<NativeEncodeOptions>,
    ) -> napi::Result<AsyncTask<Job<NativeEncoded>>> {
        let options = options.unwrap_or_default().resolve()?;
        let frame = self.frame.clone();
        Ok(Job::spawn(move || encode(&frame, &options).map_err(to_napi)))
    }

    /// Encode on the calling thread.
    #[napi]
    pub fn encode_sync(&self, options: Option<NativeEncodeOptions>) -> napi::Result<NativeEncoded> {
        encode(&self.frame, &options.unwrap_or_default().resolve()?).map_err(to_napi)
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

fn views<R>(f: impl FnOnce(&mut HashMap<usize, View>) -> R) -> R {
    let mut guard = VIEWS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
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
unsafe extern "C" fn release_view(env: sys::napi_env, _data: *mut c_void, hint: *mut c_void) {
    // SAFETY: `hint` is the `Box<Arc<[u8]>>` leaked in `external_view`, finalized exactly once.
    let data = unsafe { Box::from_raw(hint.cast::<Arc<[u8]>>()) };
    let key = data.as_ptr() as usize;
    let reference = views(|map| match map.get(&key) {
        Some(view) if view.env == env as usize => map.remove(&key).map(|v| v.reference),
        _ => None,
    });
    if let Some(reference) = reference.filter(|r| *r != 0) {
        // SAFETY: the reference was created in this environment and is deleted exactly once.
        unsafe { sys::napi_delete_reference(env, reference as sys::napi_ref) };
    }
    drop(data);
}

/// A Buffer over `data` without copying. Falls back to a copy when the runtime forbids external
/// buffers, or when another live view of the same allocation cannot be reused (it belongs to a
/// different environment, or was collected but not yet finalized).
fn external_view(env: sys::napi_env, data: &Arc<[u8]>) -> napi::Result<sys::napi_value> {
    if data.is_empty() {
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
            // SAFETY: `reference` is a live reference created in this environment.
            let status =
                unsafe { sys::napi_get_reference_value(env, reference as sys::napi_ref, &mut value) };
            if status == sys::Status::napi_ok && !value.is_null() {
                return Ok(value);
            }
        }
        return copied(env, data);
    }

    let hint = Box::into_raw(Box::new(Arc::clone(data)));
    let mut value = ptr::null_mut();
    // SAFETY: the pointer stays valid until `release_view` drops the `Arc` in `hint`; the bytes
    // are never written by Rust while any `Arc` is alive.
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
