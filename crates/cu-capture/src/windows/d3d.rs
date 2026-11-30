//! Direct3D 11 plumbing shared by Desktop Duplication and Windows.Graphics.Capture: devices, and
//! a CPU-readable staging copy of the newest captured image that readers turn into frames.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use cu_core::{Error, PixelFormat, Rect, Result};
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;

use super::error::from_win;
use crate::config::CopyMode;
use crate::engine::StreamShared;
use crate::layout::PixelRect;
use crate::pixels::{self, Resampler};
use crate::slot::{FrameMeta, PixelSource};
use crate::stats::{bump, set_duration};
use crate::transform::{draw_cursor, scale_rect, CursorShape, Rotation};

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A hardware device on `adapter` (the default adapter when `None`) that can share BGRA
/// surfaces, with multithread protection on so capture callbacks and readers may use it from
/// different threads.
pub(crate) fn create_device(adapter: Option<&IDXGIAdapter1>) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let driver = if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE };
    let adapter = adapter
        .map(|a| a.cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>())
        .transpose()
        .map_err(|e| from_win(&e, "adapter"))?;
    let (mut device, mut context) = (None, None);
    // SAFETY: out-pointers to locals; the adapter (if any) is a live interface.
    unsafe {
        D3D11CreateDevice(
            adapter.as_ref(),
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| from_win(&e, "creating a Direct3D 11 device"))?;
    let (device, context) = device.zip(context).ok_or_else(|| Error::other("Direct3D returned no device"))?;
    if let Ok(multithread) = context.cast::<ID3D11Multithread>() {
        // SAFETY: plain setter on a live interface.
        unsafe {
            let _ = multithread.SetMultithreadProtected(true);
        }
    }
    Ok((device, context))
}

/// A CPU-readable BGRA texture of `size` pixels.
pub(crate) fn staging_texture(device: &ID3D11Device, (width, height): (u32, u32)) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: a fully initialised descriptor and an out-pointer to a local.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
        .map_err(|e| from_win(&e, "creating a staging texture"))?;
    texture.ok_or_else(|| Error::other("Direct3D returned no texture"))
}

/// Width and height of a texture.
pub(crate) fn texture_size(texture: &ID3D11Texture2D) -> (u32, u32) {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: out-pointer to a local.
    unsafe { texture.GetDesc(&mut desc) };
    (desc.Width, desc.Height)
}

/// A staging texture mapped for reading; unmapped when dropped.
struct Mapped<'a> {
    context: &'a ID3D11DeviceContext,
    texture: &'a ID3D11Texture2D,
    data: &'a [u8],
    pitch: usize,
}

impl<'a> Mapped<'a> {
    fn new(
        context: &'a ID3D11DeviceContext,
        texture: &'a ID3D11Texture2D,
        (width, height): (u32, u32),
    ) -> Result<Self> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: a staging texture created with CPU read access; waits for pending copies.
        unsafe { context.Map(texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .map_err(|e| from_win(&e, "mapping the staging texture"))?;
        let pitch = mapped.RowPitch as usize;
        let len = pixels::required_len(pitch, width, height);
        if mapped.pData.is_null() || pitch < width as usize * 4 {
            // SAFETY: it was mapped just above.
            unsafe { context.Unmap(texture, 0) };
            return Err(Error::other("the mapped staging texture has an unexpected layout"));
        }
        // SAFETY: a mapped subresource of `height` rows of `RowPitch` bytes stays valid until
        // `Unmap`, which only `drop` calls; the slice does not outlive `self`.
        let data = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, len) };
        Ok(Self { context, texture, data, pitch })
    }
}

impl Drop for Mapped<'_> {
    fn drop(&mut self) {
        // SAFETY: mapped in `new`, and the data slice dies with `self`.
        unsafe { self.context.Unmap(self.texture, 0) };
    }
}

/// The newest captured image, on the CPU side of the GPU: a staging texture in the capture
/// surface's own orientation, kept up to date by the producer and read into frames on demand.
pub(crate) struct Surface {
    pub context: ID3D11DeviceContext,
    pub staging: ID3D11Texture2D,
    /// Size of the staging texture (the capture surface).
    pub size: (u32, u32),
    /// How the desktop is rotated relative to the surface.
    pub rotation: Rotation,
    /// Part of the surface that holds the image (window captures can be smaller than their
    /// texture); the whole surface for displays.
    pub content: PixelRect,
    /// Counts copies into the staging texture; 0 = it holds nothing yet.
    pub frame_no: u64,
    /// Unique per surface, so a scaled copy is never mistaken for one of another surface.
    id: u64,
    /// Upright copy of a rotated surface, reused between reads.
    rotated: Vec<u8>,
}

impl Surface {
    pub fn new(context: ID3D11DeviceContext, staging: ID3D11Texture2D, rotation: Rotation) -> Self {
        let size = texture_size(&staging);
        Self {
            context,
            staging,
            size,
            rotation,
            content: PixelRect { x: 0, y: 0, width: size.0, height: size.1 },
            frame_no: 0,
            id: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            rotated: Vec::new(),
        }
    }

    /// Size of the upright image readers get.
    pub fn image_size(&self) -> (u32, u32) {
        self.rotation.desktop_size((self.content.width, self.content.height))
    }

    /// Copy all of `source` (same size and format as the staging texture) into it.
    pub fn copy_all(&mut self, source: &ID3D11Texture2D) {
        // SAFETY: both are live textures of the same size and format on this context's device.
        unsafe { self.context.CopyResource(&self.staging, source) };
        self.frame_no += 1;
    }

    /// Copy only `rects` (surface pixels) of `source` into the staging texture.
    pub fn copy_rects(&mut self, source: &ID3D11Texture2D, rects: &[PixelRect]) {
        for r in rects {
            let right = (r.x + r.width).min(self.size.0);
            let bottom = (r.y + r.height).min(self.size.1);
            if right <= r.x || bottom <= r.y {
                continue;
            }
            let area = D3D11_BOX { left: r.x, top: r.y, front: 0, right, bottom, back: 1 };
            // SAFETY: the box lies inside both textures, which have the same size and format.
            unsafe {
                self.context.CopySubresourceRegion(&self.staging, 0, r.x, r.y, 0, source, 0, Some(&area))
            };
        }
        self.frame_no += 1;
    }

    /// Write the upright image, resampled to `out` pixels, into `dst` (`stride` bytes per row)
    /// in `format`.
    pub fn read(
        &mut self,
        dst: &mut [u8],
        stride: usize,
        out: (u32, u32),
        format: PixelFormat,
        resampler: &mut Resampler,
    ) -> Result<()> {
        let mapped = Mapped::new(&self.context, &self.staging, self.size)?;
        let content = self.content;
        let start = content.y as usize * mapped.pitch + content.x as usize * 4;
        let src = &mapped.data[start..];
        let (src, src_stride, image) = if self.rotation == Rotation::Identity {
            (src, mapped.pitch, (content.width, content.height))
        } else {
            let image = self.rotation.desktop_size((content.width, content.height));
            let row = image.0 as usize * 4;
            self.rotated.resize(row * image.1 as usize, 0);
            self.rotation.rotate_into(
                src,
                mapped.pitch,
                (content.width, content.height),
                &mut self.rotated,
                row,
            );
            (&self.rotated[..], row, image)
        };
        resampler.resample(src, src_stride, image, dst, stride, out);
        if format == PixelFormat::Rgba8 {
            pixels::swap_red_blue_in_place(dst, stride, out.0, out.1);
        }
        Ok(())
    }

    /// Bring `scaler`'s buffer up to date with this surface at `out` pixels. When it shows the
    /// previous frame, only `changed` (image pixels) is resampled; otherwise everything is.
    pub fn render(
        &mut self,
        scaler: &mut Scaler,
        out: (u32, u32),
        changed: Option<&[PixelRect]>,
    ) -> Result<()> {
        let image = self.image_size();
        let key = (self.id, image, out);
        let stride = out.0 as usize * 4;
        let same_layout = scaler.key == key && scaler.buffer.len() == stride * out.1 as usize;
        if same_layout && scaler.frame_no == self.frame_no && scaler.frame_no != 0 {
            return Ok(());
        }
        let incremental = same_layout
            && scaler.frame_no != 0
            && scaler.frame_no + 1 == self.frame_no
            && self.rotation == Rotation::Identity;
        match changed.filter(|_| incremental) {
            Some(changed) => {
                let mapped = Mapped::new(&self.context, &self.staging, self.size)?;
                let content = self.content;
                let src = &mapped.data[content.y as usize * mapped.pitch + content.x as usize * 4..];
                for rect in changed {
                    if let Some(area) = scale_rect(*rect, image, out) {
                        scaler.resampler.resample_area(
                            src,
                            mapped.pitch,
                            image,
                            &mut scaler.buffer,
                            stride,
                            out,
                            area,
                        );
                    }
                }
            }
            None => {
                scaler.buffer.resize(stride * out.1 as usize, 0);
                scaler.frame_no = 0;
                self.read(&mut scaler.buffer, stride, out, PixelFormat::Bgra8, &mut scaler.resampler)?;
            }
        }
        scaler.frame_no = self.frame_no;
        scaler.key = key;
        Ok(())
    }

    /// Lend the mapped pixels to `visit` when they need no conversion to be `out` pixels of an
    /// upright image. Returns false otherwise, or when mapping fails.
    pub fn lend(&self, out: (u32, u32), meta: &FrameMeta, visit: &mut dyn FnMut(&FrameMeta, &[u8])) -> bool {
        let content = self.content;
        if self.rotation != Rotation::Identity || (content.width, content.height) != out {
            return false;
        }
        let Ok(mapped) = Mapped::new(&self.context, &self.staging, self.size) else {
            return false;
        };
        let start = content.y as usize * mapped.pitch + content.x as usize * 4;
        let layout = FrameMeta { stride: mapped.pitch, format: PixelFormat::Bgra8, ..*meta };
        visit(&layout, &mapped.data[start..]);
        true
    }
}

/// One stream's scaled copy of a [`Surface`], kept between frames so that a change is
/// resampled only where it happened, plus the resampler's tables.
#[derive(Default)]
pub(crate) struct Scaler {
    pub resampler: Resampler,
    /// The upright image at the stream's size, BGRA, tightly packed.
    buffer: Vec<u8>,
    /// The surface frame `buffer` shows; 0 = nothing yet.
    frame_no: u64,
    /// (surface id, image size, output size) `buffer` was made for.
    key: (u64, (u32, u32), (u32, u32)),
}

/// The pointer to draw into a frame: its shape and top-left corner in image pixels.
#[derive(Clone)]
pub(crate) struct Pointer {
    pub shape: Arc<CursorShape>,
    pub at: (i32, i32),
}

/// A frame parked in a [`Surface`] for [`CopyMode::OnDemand`](crate::CopyMode): read only when a
/// capture asks for it.
///
/// If the producer has copied a newer image into the surface by then, the newer pixels are
/// read: they are what is on screen.
struct Parked {
    surface: Arc<Mutex<Surface>>,
    scaler: Arc<Mutex<Scaler>>,
    out: (u32, u32),
    format: PixelFormat,
    pointer: Option<Pointer>,
    bounds: Rect,
    displayed_at: Instant,
}

impl PixelSource for Parked {
    fn fill(&self, out: &mut [u8]) -> bool {
        let mut surface = lock(&self.surface);
        let stride = self.out.0 as usize * 4;
        if surface.read(out, stride, self.out, self.format, &mut lock(&self.scaler).resampler).is_err() {
            return false;
        }
        if let Some(pointer) = &self.pointer {
            draw_cursor(out, stride, self.out, self.format, surface.image_size(), &pointer.shape, pointer.at);
        }
        true
    }

    fn lend(&self, visit: &mut dyn FnMut(&FrameMeta, &[u8])) -> bool {
        if self.pointer.is_some() {
            return false; // The pointer has to be drawn into a copy.
        }
        let meta = FrameMeta {
            width: self.out.0,
            height: self.out.1,
            stride: self.out.0 as usize * 4,
            format: self.format,
            bounds: self.bounds,
            displayed_at: self.displayed_at,
        };
        lock(&self.surface).lend(self.out, &meta, visit)
    }
}

/// Publish the surface's image to `shared` at `out` pixels: copied now for
/// [`CopyMode::Eager`], parked for [`CopyMode::OnDemand`]. `changed` is what changed since the
/// previous surface frame (image pixels; `None` = unknown), `dirty` the same in `out` pixels for
/// change listeners; `pointer` (image pixels) is drawn into the frame.
#[allow(clippy::too_many_arguments)]
pub(crate) fn publish(
    shared: &StreamShared,
    surface: &Arc<Mutex<Surface>>,
    scaler: &Arc<Mutex<Scaler>>,
    out: (u32, u32),
    displayed_at: Instant,
    changed: Option<&[PixelRect]>,
    dirty: Option<&[PixelRect]>,
    pointer: Option<Pointer>,
) {
    let format = shared.format;
    let stride = out.0 as usize * 4;
    let meta = FrameMeta { width: out.0, height: out.1, stride, format, bounds: shared.bounds, displayed_at };
    let started = Instant::now();
    match shared.copy_mode {
        CopyMode::Eager => {
            let mut failed = false;
            shared.publish(meta, dirty, |buffer| {
                let mut surface = lock(surface);
                let mut scaler = lock(scaler);
                // Same size and upright: one copy straight out of the mapped texture. Otherwise
                // keep a scaled copy and resample only what changed.
                let direct = surface.rotation == Rotation::Identity && surface.image_size() == out;
                let result = if direct {
                    surface.read(buffer, stride, out, format, &mut scaler.resampler)
                } else {
                    surface.render(&mut scaler, out, changed).map(|()| {
                        let swap = format == PixelFormat::Rgba8;
                        pixels::copy_rows(&scaler.buffer, stride, buffer, stride, out.0, out.1, swap);
                    })
                };
                match result {
                    Ok(()) => {
                        if let Some(pointer) = &pointer {
                            let image = surface.image_size();
                            draw_cursor(buffer, stride, out, format, image, &pointer.shape, pointer.at);
                        }
                    }
                    Err(_) => {
                        buffer.fill(0);
                        failed = true;
                    }
                }
            });
            let done = Instant::now();
            if failed {
                // The slot now holds a blank frame: do not let it pass for the screen.
                bump(&shared.counters.frames_rejected);
                shared.note_sample(done, displayed_at, false);
                return;
            }
            set_duration(&shared.counters.last_copy_time, done - started);
            set_duration(&shared.counters.last_frame_latency, done.saturating_duration_since(displayed_at));
        }
        CopyMode::OnDemand => {
            let parked = Parked {
                surface: surface.clone(),
                scaler: scaler.clone(),
                out,
                format,
                pointer,
                bounds: shared.bounds,
                displayed_at,
            };
            shared.publish_lazy(meta, dirty, Box::new(parked));
            set_duration(
                &shared.counters.last_frame_latency,
                Instant::now().saturating_duration_since(displayed_at),
            );
        }
    }
}
