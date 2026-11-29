//! Reading BGRA pixels out of CoreVideo pixel buffers.

use std::time::SystemTime;

use cu_core::{Error, Frame, PixelFormat, Rect, Result};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetDataSize,
    CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferIsPlanar,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};

use crate::pixels;
use crate::slot::{FrameMeta, FrameSlot};

/// `kCVPixelFormatType_32BGRA` (`'BGRA'`).
pub(crate) const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");

/// A pixel buffer locked for reading; unlocked on drop.
pub(crate) struct LockedPixels<'a> {
    buffer: &'a CVPixelBuffer,
    /// Exactly the bytes of the image: `stride * (height - 1) + width * 4`.
    pub data: &'a [u8],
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
        let mut locked = Self { buffer, data: &[], stride: 0, width: 0, height: 0 };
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
        if CVPixelBufferGetDataSize(buffer) < len {
            return Err(Error::other("capture buffer is smaller than its dimensions imply"));
        }
        // SAFETY: while locked, `base` points to at least `GetDataSize` readable bytes, which was
        // just checked to cover `len`; the slice's lifetime is tied to the lock by `'a` + Drop.
        locked.data = unsafe { std::slice::from_raw_parts(base, len) };
        locked.stride = stride;
        locked.width = width;
        locked.height = height;
        Ok(locked)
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
        pixels::copy_rows(self.data, self.stride, out, out_stride, self.width, self.height, swap);
    }
}

impl Drop for LockedPixels<'_> {
    fn drop(&mut self) {
        // SAFETY: balances the successful lock taken in `lock` with the same flags.
        unsafe { CVPixelBufferUnlockBaseAddress(self.buffer, CVPixelBufferLockFlags::ReadOnly) };
    }
}

/// Copy `buffer` into `slot` as the newest frame. Returns the sequence number.
pub(crate) fn publish(
    slot: &FrameSlot,
    buffer: &CVPixelBuffer,
    bounds: Rect,
    format: PixelFormat,
    displayed_at: std::time::Instant,
) -> Result<u64> {
    let locked = LockedPixels::lock(buffer)?;
    let stride = locked.output_stride(format);
    let meta = FrameMeta { width: locked.width, height: locked.height, stride, format, bounds, displayed_at };
    Ok(slot.publish(meta, |out| locked.copy_into(out, stride, format)))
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

    use objc2_core_foundation::CFRetained;
    use objc2_core_video::CVPixelBufferCreate;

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
    fn publishes_into_a_slot_and_recycles() {
        let slot = FrameSlot::new();
        let buffer = make_buffer(32, 8, PIXEL_FORMAT_BGRA);
        let bounds = Rect::new(0.0, 0.0, 16.0, 4.0);
        for expected in 1..=3 {
            let seq = publish(&slot, &buffer, bounds, PixelFormat::Bgra8, Instant::now()).unwrap();
            assert_eq!(seq, expected);
        }
        let frame = slot.latest().unwrap();
        assert_eq!((frame.width, frame.height, frame.sequence), (32, 8, 3));
        assert_eq!(frame.scale_x(), 2.0);
        assert_eq!(frame.rgba(31, 7), [31 ^ 7, 7, 31, 255]);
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
