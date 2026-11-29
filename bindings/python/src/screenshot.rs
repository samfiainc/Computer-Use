//! `Screenshot`: an immutable captured frame with encoders and zero-copy pixel access.

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void};
use std::time::UNIX_EPOCH;

use cu_core::{Frame, PixelFormat, Point, Rect};
use cu_image::{EncodeOptions, Encoder, Filter, Fit, Format, PngCompression};
use pyo3::exceptions::PyBufferError;
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

use crate::convert::{finite_rect, rect_tuple, RectTuple};
use crate::errors::{invalid, OrRaise};
use crate::gil::detach;
use crate::json::{json_from, options_from};
use crate::observe::Observation;

thread_local! {
    /// One encoder per thread, so repeated encodes reuse their scratch and output buffers.
    static ENCODER: RefCell<Encoder> = RefCell::new(Encoder::new());
}

/// A captured screen image.
///
/// Pixels are 8-bit, 4 channels, in `format` order (`"bgra"` on macOS). The object supports
/// the buffer protocol: `memoryview(shot)` and `numpy.asarray(shot)` give a read-only
/// `(height, width, 4)` view of the captured pixels without copying; a flat (`PyBUF_SIMPLE`)
/// request gets the raw rows, including any `stride` padding.
#[pyclass(frozen, module = "computer_use._native")]
pub struct Screenshot {
    frame: Frame,
    shape: [ffi::Py_ssize_t; 3],
    strides: [ffi::Py_ssize_t; 3],
}

/// The most pixels a derived image (`resize`) or a mock screen may have: 2^28, i.e. 1 GiB of
/// BGRA. Far beyond any display, and small enough that a typo cannot exhaust memory (Rust
/// aborts the process, interpreter included, when an allocation fails).
pub const MAX_PIXELS: u64 = 1 << 28;

/// `Err` unless a `width` x `height` image is within [`MAX_PIXELS`].
pub fn check_pixel_count(width: u32, height: u32) -> cu_core::Result<()> {
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(cu_core::Error::InvalidArgument(format!(
            "{width}x{height} is more than the {MAX_PIXELS} pixels an image may have"
        )));
    }
    Ok(())
}

/// The number of bytes a frame's pixel buffer must have, or `None` if the geometry is
/// impossible (stride shorter than a row, or sizes that overflow).
pub fn required_len(width: u32, height: u32, stride: usize) -> Option<usize> {
    let row = (width as usize).checked_mul(4)?;
    if stride < row || isize::try_from(stride).is_err() {
        return None;
    }
    if height == 0 {
        return Some(0);
    }
    let len = stride.checked_mul(height as usize - 1)?.checked_add(row)?;
    isize::try_from(len).ok().map(|_| len)
}

impl Screenshot {
    /// Wrap a frame, checking the invariant every pixel accessor and the buffer protocol rely
    /// on: `data` holds `height` rows of `stride` bytes (the last one may stop after its
    /// pixels). Frames come from backends, including a daemon on the other end of a socket, so
    /// this is verified once here instead of trusted at every exported pointer.
    pub fn new(frame: Frame) -> cu_core::Result<Self> {
        match required_len(frame.width, frame.height, frame.stride) {
            Some(needed) if needed <= frame.data.len() => {}
            _ => {
                return Err(cu_core::Error::other(format!(
                    "malformed frame from the backend: {} bytes cannot hold {}x{} pixels with stride {}",
                    frame.data.len(),
                    frame.width,
                    frame.height,
                    frame.stride
                )))
            }
        }
        let shape = [frame.height as isize, frame.width as isize, 4];
        let strides = [frame.stride as isize, 4, 1];
        Ok(Self { frame, shape, strides })
    }

    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    fn is_empty(&self) -> bool {
        self.frame.width == 0 || self.frame.height == 0
    }

    /// True when the `(height, width, 4)` array is C-contiguous: no row padding (or no pixels).
    fn contiguous(&self) -> bool {
        self.frame.stride == self.frame.width as usize * 4 || self.is_empty()
    }

    /// True when the array is also Fortran-contiguous, which a 3-D pixel array only is when it
    /// has at most one pixel.
    fn f_contiguous(&self) -> bool {
        self.is_empty() || (self.frame.width == 1 && self.frame.height == 1)
    }

    /// Length of the meaningful part of the buffer.
    fn data_len(&self) -> usize {
        let f = &self.frame;
        if f.height == 0 {
            return 0;
        }
        (f.stride * f.height as usize).min(f.data.len())
    }

    fn encode_with(&self, py: Python<'_>, options: &EncodeOptions) -> PyResult<Py<PyBytes>> {
        let frame = &self.frame;
        ENCODER.with(|cell| {
            let mut encoder = cell.borrow_mut();
            let encoder = &mut *encoder;
            let result = detach(py, || encoder.encode(frame, options).map(|e| e.bytes.len()));
            if result.is_err() {
                *encoder = Encoder::new();
            }
            let bytes = result.or_raise()?;
            Ok(PyBytes::new(py, &encoder.bytes()[..bytes]).unbind())
        })
    }
}

/// Run `f` on this thread's encoder with the GIL released. If `f` panics the encoder is
/// replaced, because its scratch buffers may have been left half-written.
fn with_encoder<T: Send>(
    py: Python<'_>,
    f: impl FnOnce(&mut Encoder) -> cu_core::Result<T> + Send,
) -> PyResult<T> {
    ENCODER.with(|cell| {
        let mut encoder = cell.borrow_mut();
        let encoder = &mut *encoder;
        let result = detach(py, || f(encoder));
        if result.is_err() {
            *encoder = Encoder::new();
        }
        result.or_raise()
    })
}

fn format_from(name: &str) -> PyResult<Format> {
    Ok(match name.to_ascii_lowercase().trim_start_matches('.') {
        "png" => Format::Png,
        "jpeg" | "jpg" => Format::Jpeg,
        "qoi" => Format::Qoi,
        "webp" => Format::WebP,
        other => return Err(invalid(format!("unknown image format {other:?} (png, jpeg, qoi, webp)"))),
    })
}

fn options_for(
    format: Format,
    quality: u8,
    compression: Option<&Bound<'_, PyAny>>,
) -> PyResult<EncodeOptions> {
    let mut options = match format {
        Format::Png => EncodeOptions::png(),
        Format::Jpeg => EncodeOptions::jpeg(quality.clamp(1, 100)),
        Format::Qoi => EncodeOptions::qoi(),
        Format::WebP => EncodeOptions::webp(),
    };
    if let Some(c) = compression.filter(|c| !c.is_none()) {
        options.png.compression = if let Ok(level) = c.extract::<u8>() {
            PngCompression::Level(level)
        } else {
            match c.extract::<String>()?.as_str() {
                "fast" | "fastest" => PngCompression::Fastest,
                "none" | "stored" => PngCompression::Stored,
                "small" | "best" => PngCompression::Level(6),
                other => return Err(invalid(format!("unknown PNG compression {other:?}"))),
            }
        };
    }
    Ok(options)
}

#[pymethods]
impl Screenshot {
    /// Width in pixels.
    #[getter]
    fn width(&self) -> u32 {
        self.frame.width
    }

    /// Height in pixels.
    #[getter]
    fn height(&self) -> u32 {
        self.frame.height
    }

    /// `(width, height)` in pixels.
    #[getter]
    fn size(&self) -> (u32, u32) {
        (self.frame.width, self.frame.height)
    }

    /// Bytes per row (may exceed `width * 4`).
    #[getter]
    fn stride(&self) -> usize {
        self.frame.stride
    }

    /// Channel order of the pixels: `"bgra"` or `"rgba"`.
    #[getter]
    fn format(&self) -> &'static str {
        match self.frame.format {
            PixelFormat::Bgra8 => "bgra",
            PixelFormat::Rgba8 => "rgba",
        }
    }

    /// The region of the screen this image covers, in global points: `(x, y, width, height)`.
    #[getter]
    fn bounds(&self) -> RectTuple {
        rect_tuple(self.frame.bounds)
    }

    /// Pixels per point (2.0 for a native Retina capture).
    #[getter]
    fn scale(&self) -> f64 {
        self.frame.scale_x()
    }

    /// Capture counter from the backend; equal values mean the same frame.
    #[getter]
    fn sequence(&self) -> u64 {
        self.frame.sequence
    }

    /// Capture time as a Unix timestamp in seconds.
    #[getter]
    fn captured_at(&self) -> f64 {
        self.frame.captured_at.duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
    }

    /// Encode as PNG. `compression` is `"fast"` (default), `"none"`, `"small"`, or a zlib
    /// level 1-9.
    #[pyo3(signature = (compression=None))]
    fn png(&self, py: Python<'_>, compression: Option<&Bound<'_, PyAny>>) -> PyResult<Py<PyBytes>> {
        self.encode_with(py, &options_for(Format::Png, 80, compression)?)
    }

    /// Encode as JPEG at `quality` 1-100.
    #[pyo3(signature = (quality=80))]
    fn jpeg(&self, py: Python<'_>, quality: u8) -> PyResult<Py<PyBytes>> {
        self.encode_with(py, &options_for(Format::Jpeg, quality, None)?)
    }

    /// Encode as `format` (`"png"`, `"jpeg"`, `"qoi"`, `"webp"`), optionally shrinking first so
    /// neither side exceeds `max_dimension` pixels.
    #[pyo3(signature = (format="png", *, quality=80, max_dimension=None))]
    fn encode(
        &self,
        py: Python<'_>,
        format: &str,
        quality: u8,
        max_dimension: Option<u32>,
    ) -> PyResult<Py<PyBytes>> {
        let mut options = options_for(format_from(format)?, quality, None)?;
        options.fit = max_dimension.map(Fit::max_dimension);
        self.encode_with(py, &options)
    }

    /// Encode and base64 the result (no `data:` prefix).
    #[pyo3(signature = (format="png", *, quality=80))]
    fn base64(&self, py: Python<'_>, format: &str, quality: u8) -> PyResult<String> {
        let options = options_for(format_from(format)?, quality, None)?;
        let frame = &self.frame;
        with_encoder(py, |encoder| encoder.encode_base64(frame, &options).map(|e| e.text.to_owned()))
    }

    /// Encode as a `data:image/...;base64,` URL.
    #[pyo3(signature = (format="png", *, quality=80))]
    fn data_url(&self, py: Python<'_>, format: &str, quality: u8) -> PyResult<String> {
        let options = options_for(format_from(format)?, quality, None)?;
        let frame = &self.frame;
        with_encoder(py, |encoder| encoder.encode_data_url(frame, &options).map(|e| e.text.to_owned()))
    }

    /// Write the image to `path`; the format comes from `format` or the file extension.
    #[pyo3(signature = (path, format=None, *, quality=80))]
    fn save(
        &self,
        py: Python<'_>,
        path: std::path::PathBuf,
        format: Option<&str>,
        quality: u8,
    ) -> PyResult<()> {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png").to_owned();
        let options = options_for(format_from(format.unwrap_or(&ext))?, quality, None)?;
        let frame = &self.frame;
        with_encoder(py, |encoder| {
            let encoded = encoder.encode(frame, &options)?;
            std::fs::write(&path, encoded.bytes).map_err(cu_core::Error::from)
        })
    }

    /// Resample to exactly `width` x `height` pixels (same screen bounds).
    fn resize(&self, py: Python<'_>, width: u32, height: u32) -> PyResult<Screenshot> {
        check_pixel_count(width, height).or_raise()?;
        let frame = &self.frame;
        detach(py, || cu_image::scale::resize(frame, width, height, Filter::Auto))
            .or_raise()
            .and_then(|f| Screenshot::new(f).or_raise())
    }

    /// Shrink (never enlarge) to satisfy every given limit, keeping the aspect ratio.
    /// `points=True` caps the image at one pixel per point (undoes Retina scaling).
    #[pyo3(signature = (*, max_dimension=None, max_pixels=None, points=false))]
    fn fit(
        &self,
        py: Python<'_>,
        max_dimension: Option<u32>,
        max_pixels: Option<u64>,
        points: bool,
    ) -> PyResult<Screenshot> {
        let limits = Fit {
            max_long_edge: max_dimension,
            max_pixels,
            max_pixels_per_point: points.then_some(1.0),
            ..Fit::NONE
        };
        let frame = &self.frame;
        detach(py, || cu_image::scale::fit(frame, &limits, Filter::Auto))
            .or_raise()
            .and_then(|s| Screenshot::new(s.frame).or_raise())
    }

    /// Crop to a region given in global points `(x, y, width, height)`.
    fn crop(&self, py: Python<'_>, x: f64, y: f64, width: f64, height: f64) -> PyResult<Screenshot> {
        let frame = &self.frame;
        let region = finite_rect(Rect::new(x, y, width, height))?;
        detach(py, || cu_image::crop(frame, region)).or_raise().and_then(|f| Screenshot::new(f).or_raise())
    }

    /// A copy with a set-of-marks overlay drawn on it: an outline and a label tag per mark,
    /// so a model can say "click 12" about the picture.
    ///
    /// `marks` is an `Observation` (its numbered marks are drawn) or a list of
    /// `{"rect": {"x", "y", "width", "height"}, "label": "12"}` dicts with rectangles in global
    /// points (`Observation.overlay()` items fit as they are; a numeric `index` stands in for
    /// a missing label). Style keyword arguments (or one dict): `thickness`, `font_scale`
    /// (1-16), `fill_alpha` (0-255), `palette` (`"#rrggbb"` strings or `[r, g, b]` lists).
    /// Marks outside the image are clipped away.
    #[pyo3(signature = (marks, style=None, **kwargs))]
    fn annotate(
        &self,
        py: Python<'_>,
        marks: &Bound<'_, PyAny>,
        style: Option<&Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Screenshot> {
        let style = options_from(style, kwargs)?;
        let frame = &self.frame;
        let marked = if let Ok(observation) = marks.cast::<Observation>() {
            let observation = &observation.get().obs;
            detach(py, || cu_bridge::annotate_observation(frame, observation, &style))
        } else {
            let marks = json_from(marks)?;
            detach(py, || cu_bridge::annotate(frame, &marks, &style))
        };
        marked.or_raise().and_then(|f| Screenshot::new(f).or_raise())
    }

    /// What changed between this image and `other` (same size and format required):
    /// `{"identical", "changed_fraction", "changed_tiles", "total_tiles", "rects", "bounding",
    /// "bounds"}`. `rects` and `bounding` are in pixels, `bounds` is `bounding` in global
    /// points (through `other`). Options (keyword arguments or one dict): `tile` (pixels,
    /// default 32), `tolerance` (per-channel, 0-255), `max_rects`, `merge_slack`.
    #[pyo3(signature = (other, options=None, **kwargs))]
    fn diff<'py>(
        &self,
        py: Python<'py>,
        other: &Bound<'py, Screenshot>,
        options: Option<&Bound<'py, PyAny>>,
        kwargs: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let options = options_from(options, kwargs)?;
        let (a, b) = (&self.frame, &other.get().frame);
        let diff = detach(py, || cu_bridge::diff_frames(a, b, &options)).or_raise()?;
        crate::convert::to_py(py, &diff)
    }

    /// A 64-bit hash of the pixels (size, format and every visible byte; row padding, bounds
    /// and capture time do not count) as 16 lowercase hex digits. Equal images hash equal
    /// across processes and across the toolkit's language bindings.
    fn content_hash(&self, py: Python<'_>) -> PyResult<String> {
        let frame = &self.frame;
        detach(py, || cu_bridge::content_hash_hex(frame))
    }

    /// Whether `other` shows exactly the same pixels (same size and format). `==` stays
    /// object identity.
    fn same_pixels(&self, py: Python<'_>, other: &Bound<'_, Screenshot>) -> PyResult<bool> {
        let (a, b) = (&self.frame, &other.get().frame);
        detach(py, || cu_bridge::frames_equal(a, b))
    }

    /// The pixel at pixel coordinates `(x, y)` as `(r, g, b, a)`.
    fn pixel(&self, x: u32, y: u32) -> PyResult<(u8, u8, u8, u8)> {
        if x >= self.frame.width || y >= self.frame.height {
            return Err(invalid(format!(
                "pixel ({x}, {y}) is outside the {}x{} image",
                self.frame.width, self.frame.height
            )));
        }
        let [r, g, b, a] = self.frame.rgba(x, y);
        Ok((r, g, b, a))
    }

    /// Tightly packed pixels in `format` order (a copy; use the buffer protocol to avoid it).
    fn tobytes<'py>(&self, py: Python<'py>) -> Bound<'py, PyBytes> {
        let f = &self.frame;
        if self.contiguous() {
            return PyBytes::new(py, &f.data[..f.width as usize * 4 * f.height as usize]);
        }
        let row = f.width as usize * 4;
        let rows = f.height as usize;
        PyBytes::new_with(py, row * rows, |out| {
            for (y, chunk) in out.chunks_exact_mut(row).enumerate() {
                chunk.copy_from_slice(f.row(y as u32));
            }
            Ok(())
        })
        .expect("filling a bytes object cannot fail")
    }

    /// Tightly packed RGBA pixels (a converted copy).
    fn rgba<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let frame = &self.frame;
        let data = detach(py, || frame.to_rgba())?;
        Ok(PyBytes::new(py, &data))
    }

    /// Map pixel coordinates in this image to a global point `(x, y)`.
    fn pixel_to_point(&self, x: f64, y: f64) -> (f64, f64) {
        let p = self.frame.pixel_to_point(x, y);
        (p.x, p.y)
    }

    /// Map a global point to pixel coordinates in this image (may be out of range).
    fn point_to_pixel(&self, x: f64, y: f64) -> (f64, f64) {
        self.frame.point_to_pixel(Point::new(x, y))
    }

    /// A NumPy array of shape `(height, width, channels)`. `order="native"` (default) is a
    /// zero-copy read-only view in `format` order; `"rgb"`, `"rgba"`, `"bgr"`, `"bgra"`
    /// reorder (views where possible, copies otherwise). Requires numpy.
    #[pyo3(signature = (order="native"))]
    fn to_numpy<'py>(slf: &Bound<'py, Self>, order: &str) -> PyResult<Bound<'py, PyAny>> {
        slf.py().import("computer_use._array")?.getattr("to_numpy")?.call1((slf, order))
    }

    /// A `PIL.Image.Image` in RGBA mode (one conversion copy). Requires Pillow.
    fn to_pil<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        slf.py().import("computer_use._array")?.getattr("to_pil")?.call1((slf,))
    }

    fn __repr__(&self) -> String {
        let b = self.frame.bounds;
        format!(
            "<Screenshot {}x{} {} bounds=({}, {}, {}, {}) seq={}>",
            self.frame.width,
            self.frame.height,
            self.format(),
            b.x,
            b.y,
            b.width,
            b.height,
            self.frame.sequence
        )
    }

    /// # Safety
    /// Called by CPython with a valid `view` pointer; the view keeps `slf` alive through
    /// `view.obj`, and `slf` is frozen, so the pixel data and the shape / stride arrays stay
    /// valid and unchanged until the view is released.
    unsafe fn __getbuffer__(slf: Bound<'_, Self>, view: *mut ffi::Py_buffer, flags: c_int) -> PyResult<()> {
        if view.is_null() {
            return Err(PyBufferError::new_err("view is null"));
        }
        // The protocol requires `view.obj == NULL` whenever the request fails (PyO3 does not
        // do it for us); a consumer that releases the view anyway must not decref garbage.
        // SAFETY: `view` is non-null and valid for writes for the duration of this call.
        unsafe { (*view).obj = std::ptr::null_mut() };
        if flags & ffi::PyBUF_WRITABLE == ffi::PyBUF_WRITABLE {
            return Err(PyBufferError::new_err("screenshot pixels are read-only"));
        }
        let me = slf.get();
        let wants_shape = flags & ffi::PyBUF_ND == ffi::PyBUF_ND;
        let wants_strides = flags & ffi::PyBUF_STRIDES == ffi::PyBUF_STRIDES;
        if wants_shape && !wants_strides && !me.contiguous() {
            return Err(PyBufferError::new_err("rows are padded; request a strided buffer"));
        }
        if flags & ffi::PyBUF_C_CONTIGUOUS == ffi::PyBUF_C_CONTIGUOUS && !me.contiguous() {
            return Err(PyBufferError::new_err("rows are padded; the buffer is not C-contiguous"));
        }
        if flags & ffi::PyBUF_F_CONTIGUOUS == ffi::PyBUF_F_CONTIGUOUS && !me.f_contiguous() {
            return Err(PyBufferError::new_err("pixel rows are not Fortran-contiguous"));
        }
        if flags & ffi::PyBUF_ANY_CONTIGUOUS == ffi::PyBUF_ANY_CONTIGUOUS
            && !(me.contiguous() || me.f_contiguous())
        {
            return Err(PyBufferError::new_err("rows are padded; the buffer is not contiguous"));
        }
        let len = me.data_len();
        // SAFETY: `view` is non-null and owned by the caller for the duration of this call;
        // every pointer written into it targets memory owned by `slf`, which `view.obj` keeps
        // alive (and immutable, the class being frozen) until `PyBuffer_Release`.
        unsafe {
            (*view).buf = me.frame.data.as_ptr() as *mut c_void;
            (*view).len = len as isize;
            (*view).readonly = 1;
            (*view).itemsize = 1;
            (*view).format = if flags & ffi::PyBUF_FORMAT == ffi::PyBUF_FORMAT {
                c"B".as_ptr() as *mut c_char
            } else {
                std::ptr::null_mut()
            };
            if wants_shape {
                (*view).ndim = 3;
                (*view).shape = me.shape.as_ptr() as *mut ffi::Py_ssize_t;
                (*view).strides = if wants_strides {
                    me.strides.as_ptr() as *mut ffi::Py_ssize_t
                } else {
                    std::ptr::null_mut()
                };
                // For a shaped view `len` is the product of the shape, padding excluded.
                (*view).len = (me.frame.width as usize * 4 * me.frame.height as usize) as isize;
            } else {
                (*view).ndim = 1;
                (*view).shape = std::ptr::null_mut();
                (*view).strides = std::ptr::null_mut();
            }
            (*view).suboffsets = std::ptr::null_mut();
            (*view).internal = std::ptr::null_mut();
            (*view).obj = slf.into_any().into_ptr();
        }
        Ok(())
    }

    /// Nothing to free: the format string is static and the shape lives in the object.
    unsafe fn __releasebuffer__(&self, _view: *mut ffi::Py_buffer) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_len_is_checked() {
        assert_eq!(required_len(3, 2, 12), Some(24));
        assert_eq!(required_len(3, 2, 16), Some(16 + 12)); // the last row may omit its padding
        assert_eq!(required_len(3, 0, 16), Some(0));
        assert_eq!(required_len(0, 2, 0), Some(0));
        // A stride shorter than a row.
        assert_eq!(required_len(3, 2, 11), None);
        // stride * (height - 1) wraps to 0 in 64-bit arithmetic: must not pass as "fits".
        assert_eq!(required_len(2, 3, 1 << 63), None);
        assert_eq!(required_len(2, 3, usize::MAX), None);
        assert_eq!(required_len(2, 3, (isize::MAX as usize) / 2 + 1), None);
        assert_eq!(required_len(u32::MAX, u32::MAX, usize::MAX / 2), None);
    }

    #[test]
    fn pixel_count_cap() {
        assert!(check_pixel_count(16384, 16384).is_ok());
        assert!(check_pixel_count(0, u32::MAX).is_ok());
        assert!(check_pixel_count(16384, 16385).is_err());
        assert!(check_pixel_count(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn malformed_frames_are_refused() {
        let frame = |stride: usize, len: usize| Frame {
            width: 3,
            height: 2,
            stride,
            format: PixelFormat::Bgra8,
            bounds: Rect::new(0.0, 0.0, 3.0, 2.0),
            data: vec![0u8; len].into(),
            captured_at: std::time::SystemTime::now(),
            sequence: 0,
        };
        assert!(Screenshot::new(frame(12, 24)).is_ok());
        assert!(Screenshot::new(frame(16, 28)).is_ok());
        assert!(Screenshot::new(frame(16, 27)).is_err()); // one byte short
        assert!(Screenshot::new(frame(8, 24)).is_err()); // stride below a row
        assert!(Screenshot::new(frame(1 << 63, 24)).is_err());
    }
}
