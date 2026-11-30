//! Windows.Graphics.Capture for single windows: one-shots and persistent per-window streams.
//!
//! A capture item for a window renders that window alone (covered parts included, no shadow).
//! Frames arrive on a free-threaded pool's own thread, are copied into a staging texture, and
//! published like duplication frames.

use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use cu_core::{Error, Frame, Rect, Result};
use windows::core::{Interface, Ref};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureDirtyRegionMode, GraphicsCaptureItem,
    GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use super::d3d::{create_device, lock, publish, staging_texture, texture_size, Scaler, Surface};
use super::error::from_win;
use super::window;
use crate::config::CaptureConfig;
use crate::engine::StreamShared;
use crate::layout::PixelRect;
use crate::pixels::{self, Resampler};
use crate::transform::{instant_from_ticks, scale_rect, window_content_rect, Rotation};
use crate::FrameSource;

/// A WinRT object documented as agile (callable from any thread) whose binding is not marked
/// `Send`/`Sync`.
struct Agile<T>(T);
// SAFETY: only wraps `IDirect3DDevice` objects made by `CreateDirect3D11DeviceFromDXGIDevice`,
// which are free-threaded wrappers around a (multithread-protected) D3D11 device.
unsafe impl<T> Send for Agile<T> {}
unsafe impl<T> Sync for Agile<T> {}

/// The device window captures render into, shared by every capture of the process.
#[derive(Clone)]
struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: Arc<Agile<IDirect3DDevice>>,
}

fn gpu() -> Result<Gpu> {
    static GPU: Mutex<Option<Gpu>> = Mutex::new(None);
    let mut cached = lock(&GPU);
    if let Some(gpu) = cached.as_ref() {
        // SAFETY: plain query; a removed device (driver reset) reports an error here.
        if unsafe { gpu.device.GetDeviceRemovedReason() }.is_ok() {
            return Ok(gpu.clone());
        }
    }
    let (device, context) = create_device(None)?;
    let dxgi: IDXGIDevice = device.cast().map_err(|e| from_win(&e, "DXGI device"))?;
    // SAFETY: a live DXGI device.
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .map_err(|e| from_win(&e, "WinRT Direct3D device"))?;
    let winrt: IDirect3DDevice = inspectable.cast().map_err(|e| from_win(&e, "WinRT Direct3D device"))?;
    let gpu = Gpu { device, context, winrt: Arc::new(Agile(winrt)) };
    *cached = Some(gpu.clone());
    Ok(gpu)
}

/// Whether Windows.Graphics.Capture is available (Windows 10 1903+, not on Server Core).
pub(crate) fn supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| GraphicsCaptureSession::IsSupported().unwrap_or(false))
}

fn item_for(hwnd: HWND) -> Result<GraphicsCaptureItem> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| from_win(&e, "Windows.Graphics.Capture"))?;
    // SAFETY: any window handle is accepted; an invalid one is reported as an error.
    unsafe { interop.CreateForWindow(hwnd) }
        .map_err(|e| from_win(&e, "creating a capture item for the window"))
}

fn frame_texture(frame: &Direct3D11CaptureFrame) -> windows::core::Result<ID3D11Texture2D> {
    let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
    // SAFETY: plain interface query on a live surface.
    unsafe { access.GetInterface::<ID3D11Texture2D>() }
}

/// An open capture session for one window.
struct Session {
    gpu: Gpu,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
}

impl Session {
    fn open(hwnd: HWND, show_cursor: bool, buffers: i32) -> Result<Self> {
        let gpu = gpu()?;
        let item = item_for(hwnd)?;
        let size = item.Size().map_err(|e| from_win(&e, "window capture size"))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &gpu.winrt.0,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            buffers,
            size,
        )
        .map_err(|e| from_win(&e, "creating a capture frame pool"))?;
        let session =
            pool.CreateCaptureSession(&item).map_err(|e| from_win(&e, "creating a capture session"))?;
        // Newer systems only; older ones keep their defaults (pointer shown, yellow border).
        let _ = session.SetIsCursorCaptureEnabled(show_cursor);
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetDirtyRegionMode(GraphicsCaptureDirtyRegionMode::ReportOnly);
        Ok(Self { gpu, pool, session })
    }

    fn close(&self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// The part of a captured texture that shows the window's visible frame.
fn content_rect(frame: &Direct3D11CaptureFrame, texture: (u32, u32), hwnd: HWND) -> PixelRect {
    let content = frame.ContentSize().map_or(texture, |s| (s.Width.max(1) as u32, s.Height.max(1) as u32));
    let content = (content.0.min(texture.0), content.1.min(texture.1));
    match (window::window_rect(hwnd), window::frame(hwnd)) {
        (Some(whole), Some(visible)) => window_content_rect(content, whole, visible),
        _ => PixelRect { x: 0, y: 0, width: content.0, height: content.1 },
    }
}

/// Copy a captured frame into `surface` (creating or resizing it as needed).
fn store(
    gpu: &Gpu,
    surface: &mut Option<Arc<Mutex<Surface>>>,
    frame: &Direct3D11CaptureFrame,
    hwnd: HWND,
) -> Result<Arc<Mutex<Surface>>> {
    let texture = frame_texture(frame).map_err(|e| from_win(&e, "reading the captured frame"))?;
    let size = texture_size(&texture);
    let current = match surface {
        Some(s) if lock(s).size == size => s.clone(),
        _ => {
            let staging = staging_texture(&gpu.device, size)?;
            let s = Arc::new(Mutex::new(Surface::new(gpu.context.clone(), staging, Rotation::Identity)));
            *surface = Some(s.clone());
            s
        }
    };
    {
        let mut s = lock(&current);
        s.content = content_rect(frame, size, hwnd);
        s.copy_all(&texture);
    }
    Ok(current)
}

/// One-shot capture of a window at `size` pixels; the frame covers `bounds`.
pub(crate) fn window_shot(
    hwnd: HWND,
    bounds: Rect,
    size: (u32, u32),
    show_cursor: bool,
    config: &CaptureConfig,
    sequence: u64,
) -> Result<Frame> {
    let session = Session::open(hwnd, show_cursor, 1)?;
    let (tx, rx) = sync_channel(1);
    let handler = TypedEventHandler::new(move |pool: Ref<Direct3D11CaptureFramePool>, _| {
        if let Some(frame) = pool.as_ref().and_then(|p| p.TryGetNextFrame().ok()) {
            let _ = tx.try_send(frame);
        }
        Ok(())
    });
    let result = (|| {
        session.pool.FrameArrived(&handler).map_err(|e| from_win(&e, "subscribing to captured frames"))?;
        session.session.StartCapture().map_err(|e| from_win(&e, "starting window capture"))?;
        let frame = rx
            .recv_timeout(config.timeout)
            .map_err(|_| Error::Timeout(config.timeout, "waiting for the window's first frame".into()))?;
        let mut holder = None;
        let surface = store(&session.gpu, &mut holder, &frame, hwnd)?;
        let _ = frame.Close();
        let (width, height) = (size.0.max(1), size.1.max(1));
        let stride = width as usize * 4;
        let mut data = pixels::zeroed(stride * height as usize);
        let out = Arc::get_mut(&mut data).expect("fresh buffer is unique");
        lock(&surface).read(out, stride, (width, height), config.pixel_format, &mut Resampler::default())?;
        Ok(Frame {
            width,
            height,
            stride,
            format: config.pixel_format,
            bounds,
            data,
            captured_at: std::time::SystemTime::now(),
            sequence,
        })
    })();
    session.close();
    result
}

/// A persistent capture of one window feeding a stream. Stops when dropped.
pub(crate) struct Stream {
    shared: Arc<StreamShared>,
    session: Session,
    token: i64,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.shared.stop();
        let _ = self.session.pool.RemoveFrameArrived(self.token);
        self.session.close();
    }
}

/// 100-nanosecond units on the performance-counter clock, which is what
/// `SystemRelativeTime` uses.
fn now_in_hundred_ns() -> i64 {
    let (mut ticks, mut frequency) = (0i64, 0i64);
    // SAFETY: out-parameters.
    unsafe {
        let _ = QueryPerformanceCounter(&mut ticks);
        let _ = QueryPerformanceFrequency(&mut frequency);
    }
    if frequency <= 0 {
        return 0;
    }
    (i128::from(ticks) * 10_000_000 / i128::from(frequency)) as i64
}

/// Changed rectangles of `frame` in `out` pixels, when the system reports them (Windows 11
/// 24H2 and later).
fn dirty_regions(
    frame: &Direct3D11CaptureFrame,
    content: PixelRect,
    out: (u32, u32),
) -> Option<Vec<PixelRect>> {
    let regions = frame.DirtyRegions().ok()?;
    let count = regions.Size().ok()?;
    let mut rects = Vec::with_capacity(count as usize);
    for i in 0..count {
        let r = regions.GetAt(i).ok()?;
        let left = (r.X - content.x as i32).max(0) as u32;
        let top = (r.Y - content.y as i32).max(0) as u32;
        let right = (r.X + r.Width - content.x as i32).max(0) as u32;
        let bottom = (r.Y + r.Height - content.y as i32).max(0) as u32;
        if right <= left || bottom <= top {
            continue;
        }
        let rect = PixelRect { x: left, y: top, width: right - left, height: bottom - top };
        rects.extend(scale_rect(rect, (content.width, content.height), out));
    }
    Some(rects)
}

impl Stream {
    pub fn start(shared: &Arc<StreamShared>, config: &CaptureConfig) -> Result<Self> {
        let FrameSource::Window(id) = shared.key.source else {
            return Err(Error::InvalidArgument("window capture streams windows only".into()));
        };
        let hwnd = window::hwnd(id.0);
        if window::frame(hwnd).is_none() {
            return Err(Error::NotFound(format!("window {}", id.0)));
        }
        let session = Session::open(hwnd, shared.key.show_cursor, 2)?;
        let _ = session.session.SetMinUpdateInterval(windows::Foundation::TimeSpan {
            Duration: (config.frame_interval().as_nanos() / 100) as i64,
        });
        let out = (shared.key.width, shared.key.height);
        let handler = {
            let shared = shared.clone();
            let gpu = session.gpu.clone();
            let scaler: Arc<Mutex<Scaler>> = Arc::default();
            let surface: Mutex<Option<Arc<Mutex<Surface>>>> = Mutex::new(None);
            let hwnd_value = id.0;
            TypedEventHandler::new(move |pool: Ref<Direct3D11CaptureFramePool>, _| {
                let Some(frame) = pool.as_ref().and_then(|p| p.TryGetNextFrame().ok()) else {
                    return Ok(());
                };
                if !shared.is_running() {
                    let _ = frame.Close();
                    return Ok(());
                }
                let arrival = Instant::now();
                let displayed_at = frame.SystemRelativeTime().map_or(arrival, |t| {
                    instant_from_ticks(arrival, now_in_hundred_ns(), t.Duration, 10_000_000)
                });
                let hwnd = window::hwnd(hwnd_value);
                let stored = store(&gpu, &mut lock(&surface), &frame, hwnd);
                match stored {
                    Ok(current) => {
                        shared.note_sample(arrival, displayed_at, true);
                        let content = lock(&current).content;
                        let dirty =
                            if shared.wants_dirty() { dirty_regions(&frame, content, out) } else { None };
                        publish(&shared, &current, &scaler, out, displayed_at, None, dirty.as_deref(), None);
                    }
                    Err(error) => shared.fail(error.to_string()),
                }
                let _ = frame.Close();
                shared.should_idle_stop(arrival);
                Ok(())
            })
        };
        let token = session
            .pool
            .FrameArrived(&handler)
            .map_err(|e| from_win(&e, "subscribing to captured frames"))?;
        let stream = Self { shared: shared.clone(), session, token };
        stream.session.session.StartCapture().map_err(|e| from_win(&e, "starting window capture"))?;
        Ok(stream)
    }
}
