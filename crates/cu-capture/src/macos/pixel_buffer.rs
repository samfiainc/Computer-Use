//! Reading BGRA pixels out of CoreVideo pixel buffers.

use std::time::SystemTime;

use cu_core::{Error, Frame, PixelFormat, Rect, Result};
use objc2_core_foundation::CFRetained;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
    CVPixelBufferGetIOSurface, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferIsPlanar,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_io_surface::IOSurfaceRef;

use crate::config::CopyMode;
use crate::engine::StreamShared;
use crate::layout::PixelRect;
use crate::pixels;
use crate::slot::{FrameMeta, PixelSource};

/// `kCVPixelFormatType_32BGRA` (`'BGRA'`).
pub(crate) const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");

/// A pixel buffer locked for reading; unlocked on drop.
///
/// The pixels are only reachable through [`data`](Self::data), whose borrow ends with this
/// guard: a slice that outlived the lock would point at memory the system may unmap or refill.
pub(crate) struct LockedPixels<'a> {
    buffer: &'a CVPixelBuffer,
    /// Base address and length of exactly the bytes of the image (`stride * (height - 1) +
    /// width * 4`); valid while the lock is held. Null / 0 until validated.
    base: *const u8,
    len: usize,
    pub stride: usize,
    pub width: u32,
    pub height: u32,
}

impl<'a> LockedPixels<'a> {
    /// Lock `buffer` and validate that it is a non-planar 32-bit BGRA image.
    pub fn lock(buffer: &'a CVPixelBuffer) -> Result<Self> {
        let format = CVPixelBufferGetPixelFormatType(buffer);
        if format != PIXEL_FORMAT_BGRA || CVPixelBufferIsPlanar(buffer) {
            return Err(Error::Unsupported(format!(
                "capture buffer has pixel format {:?}, expected BGRA",
                String::from_utf8_lossy(&format.to_be_bytes())
            )));
        }
        // SAFETY: `buffer` is a live pixel buffer; a read-only lock has no other preconditions.
        let status = unsafe { CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) };
        if status != 0 {
            return Err(Error::platform(status, "CVPixelBufferLockBaseAddress failed"));
        }
        // From here on the buffer must be unlocked on every path, which `Self::drop` does.
        let mut locked = Self { buffer, base: std::ptr::null(), len: 0, stride: 0, width: 0, height: 0 };
        let base = CVPixelBufferGetBaseAddress(buffer).cast::<u8>();
        let stride = CVPixelBufferGetBytesPerRow(buffer);
        let (width, height) = (CVPixelBufferGetWidth(buffer), CVPixelBufferGetHeight(buffer));
        let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
            return Err(Error::other("capture buffer dimensions out of range"));
        };
        let len = pixels::required_len(stride, width, height);
        if base.is_null() || width == 0 || height == 0 || stride < width as usize * 4 {
            return Err(Error::other("capture buffer has no usable pixel data"));
        }
        // `data` relies on this: while locked, the base address of a non-planar buffer points
        // to `height` rows of `bytesPerRow` bytes, and `len` never exceeds `stride * height`.
        // (The buffer's reported data size is deliberately not consulted: it is not defined
        // consistently for IOSurface-backed buffers.)
        locked.base = base;
        locked.len = len;
        locked.stride = stride;
        locked.width = width;
        locked.height = height;
        Ok(locked)
    }

    /// The image bytes, borrowed for no longer than the lock is held.
    pub fn data(&self) -> &[u8] {
        if self.base.is_null() {
            return &[];
        }
        // SAFETY: `base`/`len` were validated in `lock` and stay valid until `Drop` unlocks the
        // buffer, which cannot happen while `&self` is borrowed.
        unsafe { std::slice::from_raw_parts(self.base, self.len) }
    }

    /// Stride of the copy handed to callers: the source stride for BGRA (one `memcpy`), tightly
    /// packed when channels have to be swapped anyway.
    fn output_stride(&self, format: PixelFormat) -> usize {
        match format {
            PixelFormat::Bgra8 => self.stride,
            PixelFormat::Rgba8 => self.width as usize * 4,
        }
    }

    fn copy_into(&self, out: &mut [u8], out_stride: usize, format: PixelFormat) {
        let swap = format == PixelFormat::Rgba8;
        pixels::copy_rows(self.data(), self.stride, out, out_stride, self.width, self.height, swap);
    }
}

impl Drop for LockedPixels<'_> {
    fn drop(&mut self) {
        // SAFETY: balances the successful lock taken in `lock` with the same flags.
        unsafe { CVPixelBufferUnlockBaseAddress(self.buffer, CVPixelBufferLockFlags::ReadOnly) };
    }
}

/// Width, height and stride of a BGRA pixel buffer, read without locking it.
fn layout(buffer: &CVPixelBuffer) -> Result<(u32, u32, usize)> {
    let format = CVPixelBufferGetPixelFormatType(buffer);
    if format != PIXEL_FORMAT_BGRA || CVPixelBufferIsPlanar(buffer) {
        return Err(Error::Unsupported(format!(
            "capture buffer has pixel format {:?}, expected BGRA",
            String::from_utf8_lossy(&format.to_be_bytes())
        )));
    }
    let stride = CVPixelBufferGetBytesPerRow(buffer);
    let (width, height) = (CVPixelBufferGetWidth(buffer), CVPixelBufferGetHeight(buffer));
    match (u32::try_from(width), u32::try_from(height)) {
        (Ok(width), Ok(height)) if width > 0 && height > 0 && stride >= width as usize * 4 => {
            Ok((width, height, stride))
        }
        _ => Err(Error::other("capture buffer has no usable pixel data")),
    }
}

/// A capture buffer kept retained so its pixels can be read later, or never.
///
/// The pixels live in an IOSurface from the stream's pool, which the capture system refills
/// once nobody uses it any more. "In use" is the surface's use count: CoreVideo holds one for
/// as long as the pixel buffer exists, and one more is taken here explicitly so that the
/// pixels stay put even if that ever stops being true. The stream's queue depth leaves room
/// for the one buffer parked this way.
struct RetainedPixels {
    buffer: CFRetained<CVPixelBuffer>,
    /// The buffer's surface, with a use count held on it (absent for plain memory buffers).
    surface: Option<CFRetained<IOSurfaceRef>>,
    /// Byte order `fill` must produce.
    format: PixelFormat,
}

impl RetainedPixels {
    fn new(buffer: CFRetained<CVPixelBuffer>, format: PixelFormat) -> Self {
        let surface = CVPixelBufferGetIOSurface(Some(&buffer));
        if let Some(surface) = &surface {
            surface.increment_use_count();
        }
        Self { buffer, surface, format }
    }
}

impl Drop for RetainedPixels {
    fn drop(&mut self) {
        if let Some(surface) = &self.surface {
            // Balances the increment in `new`.
            surface.decrement_use_count();
        }
    }
}

// SAFETY: CoreVideo pixel buffers and IOSurfaces may be retained, locked read-only, read and
// released from any thread, and use counts are atomic; nothing here mutates the pixels.
unsafe impl Send for RetainedPixels {}
unsafe impl Sync for RetainedPixels {}

impl PixelSource for RetainedPixels {
    fn fill(&self, out: &mut [u8]) -> bool {
        let Ok(locked) = LockedPixels::lock(&self.buffer) else {
            return false;
        };
        let stride = locked.output_stride(self.format);
        if out.len() < pixels::required_len(stride, locked.width, locked.height) {
            return false;
        }
        locked.copy_into(out, stride, self.format);
        true
    }

    fn lend(&self, visit: &mut dyn FnMut(&FrameMeta, &[u8])) -> bool {
        let Ok(locked) = LockedPixels::lock(&self.buffer) else {
            return false;
        };
        let native = FrameMeta {
            width: locked.width,
            height: locked.height,
            stride: locked.stride,
            format: PixelFormat::Bgra8,
            bounds: Rect::default(),
            displayed_at: std::time::Instant::now(),
        };
        visit(&native, locked.data());
        true
    }
}

/// Make `buffer` the newest frame of `shared`: copied now, or parked for a copy on demand,
/// according to the stream's [`CopyMode`]. Returns the sequence number.
pub(crate) fn publish(
    shared: &StreamShared,
    buffer: CFRetained<CVPixelBuffer>,
    displayed_at: std::time::Instant,
    dirty: Option<&[PixelRect]>,
) -> Result<u64> {
    let (bounds, format) = (shared.bounds, shared.format);
    match shared.copy_mode {
        CopyMode::Eager => {
            let locked = LockedPixels::lock(&buffer)?;
            let stride = locked.output_stride(format);
            let meta = FrameMeta {
                width: locked.width,
                height: locked.height,
                stride,
                format,
                bounds,
                displayed_at,
            };
            Ok(shared.publish(meta, dirty, |out| locked.copy_into(out, stride, format)))
        }
        CopyMode::OnDemand => {
            let (width, height, native_stride) = layout(&buffer)?;
            let stride = match format {
                PixelFormat::Bgra8 => native_stride,
                PixelFormat::Rgba8 => width as usize * 4,
            };
            let meta = FrameMeta { width, height, stride, format, bounds, displayed_at };
            Ok(shared.publish_lazy(meta, dirty, Box::new(RetainedPixels::new(buffer, format))))
        }
    }
}

/// Copy `buffer` into a standalone frame (one-shot captures).
pub(crate) fn to_frame(
    buffer: &CVPixelBuffer,
    bounds: Rect,
    format: PixelFormat,
    sequence: u64,
) -> Result<Frame> {
    let locked = LockedPixels::lock(buffer)?;
    let stride = locked.output_stride(format);
    let mut data = pixels::zeroed(stride * locked.height as usize);
    let out = std::sync::Arc::get_mut(&mut data).expect("fresh buffer is unique");
    locked.copy_into(out, stride, format);
    Ok(Frame {
        width: locked.width,
        height: locked.height,
        stride,
        format,
        bounds,
        data,
        captured_at: SystemTime::now(),
        sequence,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::ptr::NonNull;
    use std::time::Instant;

    use objc2_core_video::CVPixelBufferCreate;

    use crate::config::CaptureConfig;
    use crate::engine::StreamKey;
    use crate::FrameSource;

    /// The shared state of a stream of display 1 (2x2 pt at 2 px/pt) with `config`.
    pub(crate) fn shared_with(config: CaptureConfig) -> std::sync::Arc<StreamShared> {
        let key = StreamKey {
            source: FrameSource::Display(cu_core::DisplayId(1)),
            width: 4,
            height: 4,
            show_cursor: false,
        };
        let bounds = Rect::new(0.0, 0.0, 2.0, 2.0);
        std::sync::Arc::new(StreamShared::new(
            key,
            bounds,
            2.0,
            &config,
            Default::default(),
            Default::default(),
        ))
    }

    /// A real CVPixelBuffer whose pixel (x, y) is BGRA `[x, y, x ^ y, 255]`.
    pub(crate) fn make_buffer(width: usize, height: usize, format: u32) -> CFRetained<CVPixelBuffer> {
        let mut raw: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: valid out-pointer; no attributes.
        let status =
            unsafe { CVPixelBufferCreate(None, width, height, format, None, NonNull::from(&mut raw)) };
        assert_eq!(status, 0, "CVPixelBufferCreate");
        // SAFETY: on success `raw` is a +1 retained pixel buffer.
        let buffer = unsafe { CFRetained::from_raw(NonNull::new(raw).unwrap()) };
        if format == PIXEL_FORMAT_BGRA {
            unsafe {
                assert_eq!(CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags(0)), 0);
                let base = CVPixelBufferGetBaseAddress(&buffer).cast::<u8>();
                let stride = CVPixelBufferGetBytesPerRow(&buffer);
                for y in 0..height {
                    let row = std::slice::from_raw_parts_mut(base.add(y * stride), stride);
                    row.fill(0xEE);
                    for x in 0..width {
                        row[x * 4..x * 4 + 4].copy_from_slice(&[x as u8, y as u8, (x ^ y) as u8, 255]);
                    }
                }
                CVPixelBufferUnlockBaseAddress(&buffer, CVPixelBufferLockFlags(0));
            }
        }
        buffer
    }

    #[test]
    fn copies_bgra_honouring_the_buffer_stride() {
        // 13 px wide: CoreVideo pads rows, so the stride is not width * 4.
        let buffer = make_buffer(13, 7, PIXEL_FORMAT_BGRA);
        let bounds = Rect::new(10.0, 20.0, 13.0, 7.0);
        let frame = to_frame(&buffer, bounds, PixelFormat::Bgra8, 42).unwrap();
        assert_eq!((frame.width, frame.height, frame.sequence, frame.bounds), (13, 7, 42, bounds));
        assert_eq!(frame.stride, CVPixelBufferGetBytesPerRow(&buffer));
        assert!(frame.stride >= 52);
        for y in 0..7u32 {
            for x in 0..13u32 {
                assert_eq!(frame.rgba(x, y), [(x ^ y) as u8, y as u8, x as u8, 255], "pixel ({x}, {y})");
            }
        }
    }

    #[test]
    fn rgba_output_is_swapped_and_tightly_packed() {
        let buffer = make_buffer(13, 7, PIXEL_FORMAT_BGRA);
        let frame = to_frame(&buffer, Rect::new(0.0, 0.0, 13.0, 7.0), PixelFormat::Rgba8, 1).unwrap();
        assert_eq!((frame.stride, frame.format), (52, PixelFormat::Rgba8));
        assert_eq!(frame.data.len(), 52 * 7);
        assert_eq!(&frame.row(3)[5 * 4..5 * 4 + 4], &[5 ^ 3, 3, 5, 255]);
        assert_eq!(frame.rgba(5, 3), [5 ^ 3, 3, 5, 255]);
    }

    #[test]
    fn eager_streams_copy_every_frame_into_recycled_buffers() {
        let shared = shared_with(CaptureConfig::default());
        let buffer = make_buffer(32, 8, PIXEL_FORMAT_BGRA);
        for expected in 1..=3 {
            assert_eq!(publish(&shared, buffer.clone(), Instant::now(), None).unwrap(), expected);
        }
        let frame = shared.slot.latest().unwrap();
        assert_eq!((frame.width, frame.height, frame.sequence), (32, 8, 3));
        assert_eq!(frame.bounds, shared.bounds);
        assert_eq!(frame.rgba(31, 7), [31 ^ 7, 7, 31, 255]);
        assert_eq!(shared.counters.snapshot(1).frames_received, 3);
        assert_eq!(shared.slot.copies(), 0);
    }

    #[test]
    fn on_demand_streams_retain_the_buffer_and_copy_once_when_asked() {
        use objc2_core_foundation::CFType;
        let config = CaptureConfig { copy_mode: CopyMode::OnDemand, ..CaptureConfig::default() };
        let shared = shared_with(config);
        let buffer = make_buffer(13, 7, PIXEL_FORMAT_BGRA);
        let retains = || AsRef::<CFType>::as_ref(&*buffer).retain_count();
        let before = retains();
        assert_eq!(publish(&shared, buffer.clone(), Instant::now(), None).unwrap(), 1);
        assert_eq!(retains(), before + 1, "the slot holds the capture buffer itself");
        assert_eq!(shared.slot.copies(), 0, "nothing is copied until somebody asks");

        // Borrowed in place: native stride, no copy.
        let stride = CVPixelBufferGetBytesPerRow(&buffer);
        let seen = shared
            .slot
            .with_latest(|view| {
                assert_eq!(view.rgba(12, 6), [12 ^ 6, 6, 12, 255]);
                (view.width, view.height, view.stride, view.format, view.bounds, view.sequence)
            })
            .unwrap();
        assert_eq!(seen, (13, 7, stride, PixelFormat::Bgra8, shared.bounds, 1));
        assert_eq!(shared.slot.copies(), 0);

        let (a, b) = (shared.slot.latest().unwrap(), shared.slot.latest().unwrap());
        assert_eq!((a.width, a.height, a.stride, a.sequence), (13, 7, stride, 1));
        assert_eq!(a.rgba(5, 3), [5 ^ 3, 3, 5, 255]);
        assert!(std::sync::Arc::ptr_eq(&a.data, &b.data));
        assert_eq!(shared.slot.copies(), 1);

        // The next frame releases the previous buffer.
        let next = make_buffer(13, 7, PIXEL_FORMAT_BGRA);
        publish(&shared, next, Instant::now(), None).unwrap();
        assert_eq!(retains(), before);
        // Stopping the stream releases whatever is held.
        shared.stop();
        assert!(shared.slot.latest().is_none());
    }

    /// A BGRA pixel buffer backed by an IOSurface, like the ones ScreenCaptureKit delivers.
    fn make_surface_buffer(width: usize, height: usize) -> CFRetained<CVPixelBuffer> {
        use objc2_core_foundation::{CFDictionary, CFMutableDictionary, CFType};
        use objc2_core_video::kCVPixelBufferIOSurfacePropertiesKey;
        // { kCVPixelBufferIOSurfacePropertiesKey: {} } asks CoreVideo for an IOSurface.
        let empty = CFMutableDictionary::<CFType, CFType>::empty();
        let attributes = CFMutableDictionary::<CFType, CFType>::empty();
        // SAFETY: reading an immutable extern constant.
        attributes.set(unsafe { kCVPixelBufferIOSurfacePropertiesKey }.as_ref(), empty.as_ref());
        let attributes: &CFDictionary<CFType, CFType> = attributes.as_ref();
        let attributes: &CFDictionary = attributes.as_opaque();
        let mut raw: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: valid attributes and out-pointer.
        let status = unsafe {
            CVPixelBufferCreate(
                None,
                width,
                height,
                PIXEL_FORMAT_BGRA,
                Some(attributes),
                NonNull::from(&mut raw),
            )
        };
        assert_eq!(status, 0, "CVPixelBufferCreate with an IOSurface");
        // SAFETY: on success `raw` is a +1 retained pixel buffer.
        unsafe { CFRetained::from_raw(NonNull::new(raw).unwrap()) }
    }

    #[test]
    fn a_parked_buffer_keeps_its_surface_in_use_until_it_is_replaced() {
        let config = CaptureConfig { copy_mode: CopyMode::OnDemand, ..CaptureConfig::default() };
        let shared = shared_with(config);
        let buffer = make_surface_buffer(16, 8);
        let surface = CVPixelBufferGetIOSurface(Some(&buffer)).expect("IOSurface-backed buffer");
        // What on-demand capture relies on: CoreVideo itself marks the surface as in use for
        // as long as a pixel buffer wraps it.
        assert!(surface.is_in_use(), "CoreVideo holds a use count while the pixel buffer exists");
        let own = surface.use_count();

        publish(&shared, buffer.clone(), Instant::now(), None).unwrap();
        assert_eq!(surface.use_count(), own + 1, "and the parked frame holds one more");
        // Dropping our reference changes nothing: the slot keeps buffer and surface alive.
        drop(buffer);
        assert!(surface.is_in_use());
        assert!(shared.slot.with_latest(|view| (view.width, view.height) == (16, 8)).unwrap());
        assert_eq!(shared.slot.latest().unwrap().data.len(), shared.slot.latest().unwrap().stride * 8);

        // The next frame releases the old surface back to its pool.
        publish(&shared, make_surface_buffer(16, 8), Instant::now(), None).unwrap();
        assert!(!surface.is_in_use(), "released surfaces are free for the capture system to refill");
    }

    #[test]
    fn on_demand_rgba_is_swapped_at_copy_time() {
        let config = CaptureConfig {
            copy_mode: CopyMode::OnDemand,
            pixel_format: PixelFormat::Rgba8,
            ..CaptureConfig::default()
        };
        let shared = shared_with(config);
        publish(&shared, make_buffer(13, 7, PIXEL_FORMAT_BGRA), Instant::now(), None).unwrap();
        let frame = shared.slot.latest().unwrap();
        assert_eq!((frame.format, frame.stride), (PixelFormat::Rgba8, 52));
        assert_eq!(&frame.row(3)[5 * 4..5 * 4 + 4], &[5 ^ 3, 3, 5, 255]);
        // A borrowed view shows the buffer as it is: BGRA.
        let view_format = shared.slot.with_latest(|view| (view.format, view.rgba(5, 3))).unwrap();
        assert_eq!(view_format, (PixelFormat::Rgba8, [5 ^ 3, 3, 5, 255]), "the copy exists, so it is viewed");
        publish(&shared, make_buffer(13, 7, PIXEL_FORMAT_BGRA), Instant::now(), None).unwrap();
        let view_format = shared.slot.with_latest(|view| (view.format, view.rgba(5, 3))).unwrap();
        assert_eq!(view_format, (PixelFormat::Bgra8, [5 ^ 3, 3, 5, 255]));
    }

    #[test]
    fn both_modes_reject_unusable_buffers() {
        for copy_mode in [CopyMode::Eager, CopyMode::OnDemand] {
            let shared = shared_with(CaptureConfig { copy_mode, ..CaptureConfig::default() });
            let planar = make_buffer(8, 8, u32::from_be_bytes(*b"420v"));
            let err = publish(&shared, planar, Instant::now(), None).unwrap_err();
            assert!(matches!(err, Error::Unsupported(_)), "{err}");
            assert!(!shared.slot.has_frame());
        }
    }

    #[test]
    fn locked_pixels_span_exactly_the_image() {
        let buffer = make_buffer(13, 7, PIXEL_FORMAT_BGRA);
        let locked = LockedPixels::lock(&buffer).unwrap();
        let stride = CVPixelBufferGetBytesPerRow(&buffer);
        assert_eq!((locked.width, locked.height, locked.stride), (13, 7, stride));
        // The last row ends at its last pixel, not at the row padding.
        assert_eq!(locked.data().len(), stride * 6 + 13 * 4);
        assert_eq!(&locked.data()[stride * 6 + 12 * 4..], &[12, 6, 12 ^ 6, 255]);
        drop(locked);
        // Locks nest and are balanced: locking again after the guard is gone still works.
        assert!(LockedPixels::lock(&buffer).is_ok());
    }

    #[test]
    fn rejects_other_pixel_formats() {
        const PIXEL_FORMAT_32ARGB: u32 = 0x20;
        let buffer = make_buffer(8, 8, PIXEL_FORMAT_32ARGB);
        let err = to_frame(&buffer, Rect::default(), PixelFormat::Bgra8, 1).unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)), "{err}");
        let planar = make_buffer(8, 8, u32::from_be_bytes(*b"420v"));
        assert!(matches!(LockedPixels::lock(&planar), Err(Error::Unsupported(_))));
    }
}
