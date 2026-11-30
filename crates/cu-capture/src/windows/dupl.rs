//! DXGI Desktop Duplication: one background thread per display, shared by every stream of that
//! display (sizes, with and without the pointer).
//!
//! The thread blocks in `AcquireNextFrame`. When the desktop changes it copies only the moved and
//! dirty rectangles the system reports from the desktop image into a CPU-readable staging
//! texture (the whole image the first time, or when there are many), and each stream turns that
//! texture into a frame of its size: right away ([`CopyMode::Eager`]) or when a capture asks
//! ([`CopyMode::OnDemand`]). The same rectangles become the [`FrameChange`](crate::FrameChange)
//! dirty rectangles. A wait that times out confirms the held frames as current; nothing is
//! copied while the screen is still.
//!
//! `DXGI_ERROR_ACCESS_LOST` (desktop switch to UAC or the lock screen, mode change, full-screen
//! exclusive app) recreates the duplication; a display that changed size or rotation ends its
//! streams so the engine restarts them with the new layout.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cu_core::{Error, Result};
use windows::core::Interface;
use windows::Win32::Foundation::{E_ACCESSDENIED, RECT};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
    DXGI_MODE_ROTATION_ROTATE90,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT,
    DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
};

use super::d3d::{create_device, lock, publish, staging_texture, texture_size, Pointer, Scaler, Surface};
use super::display::{self, Monitor};
use super::error::from_win;
use crate::config::CaptureConfig;
use crate::engine::StreamShared;
use crate::layout::PixelRect;
use crate::transform::{
    cursor_rect, instant_from_ticks, scale_rect, CursorKind, CursorShape, Edges, Rotation,
};
use crate::FrameSource;

/// More changed rectangles than this are copied as one whole-image copy.
const MAX_RECT_COPIES: usize = 64;
/// Pause between attempts to re-create a lost duplication.
const REOPEN_PAUSE: Duration = Duration::from_millis(100);
/// Re-creation attempts (for reasons other than a secure desktop) before the streams fail.
const REOPEN_ATTEMPTS: u32 = 30;
/// Retries of a duplication the system says is not available right now.
const DUPLICATE_RETRIES: u32 = 5;
const DUPLICATE_RETRY_PAUSE: Duration = Duration::from_millis(30);

/// The duplication threads of the process, by display id. Shared by every capturer: one
/// duplication per display serves them all (and the system may refuse a second one).
#[derive(Default)]
pub(crate) struct Hubs {
    map: Mutex<HashMap<u32, Arc<Hub>>>,
}

impl Hubs {
    /// The process-wide registry.
    pub fn global() -> Arc<Self> {
        static GLOBAL: std::sync::OnceLock<Arc<Hubs>> = std::sync::OnceLock::new();
        GLOBAL.get_or_init(Arc::default).clone()
    }
}

/// One stream's view of a display's duplication.
struct Sub {
    shared: Arc<StreamShared>,
    out: (u32, u32),
    show_cursor: bool,
    scaler: Arc<Mutex<Scaler>>,
    /// The newest hub version delivered; also serialises deliveries into this stream.
    delivered: Mutex<u64>,
}

/// The pointer as the duplication last reported it, in upright desktop pixels of its display.
#[derive(Default)]
struct PointerState {
    visible: bool,
    at: (i32, i32),
    shape: Option<Arc<CursorShape>>,
    buffer: Vec<u8>,
}

impl PointerState {
    fn current(&self) -> Option<Pointer> {
        let shape = self.shape.as_ref().filter(|_| self.visible)?;
        Some(Pointer { shape: shape.clone(), at: self.at })
    }

    /// Where the pointer is drawn, in image pixels.
    fn rect(&self, image: (u32, u32)) -> Option<PixelRect> {
        let shape = self.shape.as_ref().filter(|_| self.visible)?;
        cursor_rect(image, image, (shape.width, shape.height), self.at)
    }
}

/// A display's duplication thread and the streams it feeds.
struct Hub {
    display: u32,
    subs: Mutex<Vec<Arc<Sub>>>,
    exiting: AtomicBool,
    surface: Mutex<Option<Arc<Mutex<Surface>>>>,
    pointer: Mutex<PointerState>,
    /// Bumped for every image or pointer change delivered.
    version: AtomicU64,
    /// When the held image was last known to match the screen.
    current_at: Mutex<Instant>,
    frame_interval: Duration,
}

/// A running stream of one display at one size. Stops (and lets the display's thread end once
/// no stream uses it) when dropped.
pub(crate) struct Stream {
    hub: Arc<Hub>,
    sub: Arc<Sub>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.sub.shared.stop();
        lock(&self.hub.subs).retain(|s| !Arc::ptr_eq(s, &self.sub));
    }
}

impl Stream {
    /// Feed `shared` from its display's duplication thread, starting the thread if needed.
    pub fn start(hubs: &Arc<Hubs>, shared: &Arc<StreamShared>, config: &CaptureConfig) -> Result<Self> {
        let FrameSource::Display(id) = shared.key.source else {
            return Err(Error::InvalidArgument("desktop duplication streams displays only".into()));
        };
        let sub = Arc::new(Sub {
            shared: shared.clone(),
            out: (shared.key.width, shared.key.height),
            show_cursor: shared.key.show_cursor,
            scaler: Arc::default(),
            delivered: Mutex::new(0),
        });
        let mut map = lock(&hubs.map);
        if let Some(hub) = map.get(&id.0).filter(|hub| !hub.exiting.load(Ordering::Acquire)).cloned() {
            lock(&hub.subs).push(sub.clone());
            drop(map);
            hub.prime(&sub);
            return Ok(Self { hub, sub });
        }
        let monitor = display::monitor(id.0)?;
        let hub = Arc::new(Hub {
            display: id.0,
            subs: Mutex::new(vec![sub.clone()]),
            exiting: AtomicBool::new(false),
            surface: Mutex::new(None),
            pointer: Mutex::default(),
            version: AtomicU64::new(0),
            current_at: Mutex::new(Instant::now()),
            frame_interval: config.frame_interval(),
        });
        map.insert(id.0, hub.clone());
        drop(map);
        let (ready, started) = sync_channel(1);
        let spawned = {
            let (hub, hubs) = (hub.clone(), hubs.clone());
            std::thread::Builder::new()
                .name(format!("cu-capture-dxgi-{}", id.0))
                .spawn(move || run(hub, hubs, monitor, ready))
        };
        let stream = Self { hub: hub.clone(), sub };
        if let Err(error) = spawned {
            hub.retire(hubs);
            return Err(Error::Io(error));
        }
        match started.recv_timeout(config.timeout) {
            Ok(Ok(())) => Ok(stream),
            Ok(Err(error)) => Err(error),
            Err(RecvTimeoutError::Timeout) => {
                Err(Error::Timeout(config.timeout, "starting desktop duplication".into()))
            }
            Err(RecvTimeoutError::Disconnected) => Err(Error::other("the desktop duplication thread ended")),
        }
    }
}

impl Hub {
    fn snapshot(&self) -> Vec<Arc<Sub>> {
        lock(&self.subs).clone()
    }

    fn current_surface(&self) -> Option<Arc<Mutex<Surface>>> {
        lock(&self.surface).clone()
    }

    /// Stop accepting streams and leave the registry.
    fn retire(self: &Arc<Self>, hubs: &Hubs) {
        let mut map = lock(&hubs.map);
        self.exiting.store(true, Ordering::Release);
        if map.get(&self.display).is_some_and(|hub| Arc::ptr_eq(hub, self)) {
            map.remove(&self.display);
        }
    }

    /// Whether every stream has gone (dropped, idle-stopped or failed); if so, retire.
    fn should_exit(self: &Arc<Self>, hubs: &Hubs) -> bool {
        let mut map = lock(&hubs.map);
        let mut subs = lock(&self.subs);
        subs.retain(|sub| sub.shared.is_running());
        if !subs.is_empty() {
            return false;
        }
        self.exiting.store(true, Ordering::Release);
        if map.get(&self.display).is_some_and(|hub| Arc::ptr_eq(hub, self)) {
            map.remove(&self.display);
        }
        true
    }

    fn fail_all(&self, reason: &str) {
        for sub in self.snapshot() {
            sub.shared.fail(reason.to_string());
        }
    }

    /// Hand a newly added stream the image the thread already holds, so it does not have to
    /// wait for the screen to change.
    fn prime(&self, sub: &Sub) {
        let Some(surface) = self.current_surface() else {
            return;
        };
        if lock(&surface).frame_no == 0 {
            return;
        }
        let version = self.version.load(Ordering::Acquire);
        let pointer = lock(&self.pointer).current();
        let current_at = *lock(&self.current_at);
        sub.shared.note_sample(Instant::now(), current_at, true);
        let delivery = Delivery { version, displayed_at: current_at, changed: None, dirty: None, pointer };
        deliver(sub, &surface, delivery);
    }

    /// The screen did not change between `since` and now.
    fn idle(&self, since: Instant) {
        let now = Instant::now();
        *lock(&self.current_at) = since;
        for sub in self.snapshot() {
            sub.shared.note_sample(now, now, true);
            sub.shared.confirm_idle(since);
            sub.shared.should_idle_stop(now);
        }
    }

    /// The held image may no longer be what is on screen (duplication lost).
    fn stale(&self) {
        let now = Instant::now();
        for sub in self.snapshot() {
            sub.shared.note_sample(now, now, false);
        }
    }

    /// Deliver a frame event to every stream.
    fn frame(&self, event: &Frame, surface: &Arc<Mutex<Surface>>) {
        let now = Instant::now();
        *lock(&self.current_at) = event.displayed_at;
        let (image, surface_size, rotation) = {
            let s = lock(surface);
            (s.image_size(), s.size, s.rotation)
        };
        let version = self.version.fetch_add(1, Ordering::AcqRel) + 1;
        let (pointer, pointer_rect) = {
            let p = lock(&self.pointer);
            (p.current(), p.rect(image))
        };
        // What changed, in upright image pixels: `None` = unknown (everything).
        let changed: Option<Vec<PixelRect>> = if event.image_changed {
            event
                .rects
                .as_ref()
                .map(|rects| rects.iter().map(|r| rotation.rect_to_desktop(*r, surface_size)).collect())
        } else {
            Some(Vec::new())
        };
        for sub in self.snapshot() {
            let pointer_matters = sub.show_cursor && event.pointer_changed;
            sub.shared.note_sample(event.arrival, event.displayed_at, true);
            if !event.image_changed && !pointer_matters {
                sub.shared.confirm_idle(event.displayed_at);
            } else {
                let dirty = sub.shared.wants_dirty().then(|| {
                    changed.as_ref().map(|changed| {
                        let pointer_rects = event.previous_pointer.iter().chain(pointer_rect.iter());
                        let pointer_rects = pointer_rects.filter(|_| pointer_matters);
                        changed
                            .iter()
                            .chain(pointer_rects)
                            .filter_map(|r| scale_rect(*r, image, sub.out))
                            .collect::<Vec<_>>()
                    })
                });
                let pointer = if sub.show_cursor { pointer.clone() } else { None };
                let delivery = Delivery {
                    version,
                    displayed_at: event.displayed_at,
                    changed: changed.as_deref(),
                    dirty: dirty.as_ref().and_then(|d| d.as_deref()),
                    pointer,
                };
                deliver(&sub, surface, delivery);
            }
            sub.shared.should_idle_stop(now);
        }
    }
}

/// One frame for one stream.
struct Delivery<'a> {
    version: u64,
    displayed_at: Instant,
    /// Changed image pixels since the previous surface frame.
    changed: Option<&'a [PixelRect]>,
    /// The same in the stream's pixels, for change listeners.
    dirty: Option<&'a [PixelRect]>,
    pointer: Option<Pointer>,
}

/// Publish the surface's image to one stream, unless it already has this version or a newer one.
fn deliver(sub: &Sub, surface: &Arc<Mutex<Surface>>, d: Delivery<'_>) {
    let mut delivered = lock(&sub.delivered);
    if d.version <= *delivered {
        return;
    }
    *delivered = d.version;
    publish(&sub.shared, surface, &sub.scaler, sub.out, d.displayed_at, d.changed, d.dirty, d.pointer);
}

/// What one `AcquireNextFrame` brought.
struct Frame {
    arrival: Instant,
    displayed_at: Instant,
    image_changed: bool,
    pointer_changed: bool,
    /// Changed rectangles in surface pixels; `None` = everything.
    rects: Option<Vec<PixelRect>>,
    /// Where the pointer was drawn before this frame (image pixels).
    previous_pointer: Option<PixelRect>,
}

enum Acquired {
    Timeout,
    Frame(Frame),
}

/// An open duplication of one output.
struct Session {
    device: ID3D11Device,
    context: windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    rotation: Rotation,
    /// The output's desktop rectangle and rotation when opened, to notice mode changes.
    desktop: Edges,
    raw_rotation: DXGI_MODE_ROTATION,
    surface: Option<Arc<Mutex<Surface>>>,
    moves: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    dirty: Vec<RECT>,
    qpc_frequency: i64,
}

fn rotation_of(raw: DXGI_MODE_ROTATION) -> Rotation {
    match raw {
        DXGI_MODE_ROTATION_ROTATE90 => Rotation::Rotate90,
        DXGI_MODE_ROTATION_ROTATE180 => Rotation::Rotate180,
        DXGI_MODE_ROTATION_ROTATE270 => Rotation::Rotate270,
        _ => Rotation::Identity,
    }
}

fn device_name_matches(a: &[u16], b: &[u16]) -> bool {
    let trim = |s: &[u16]| s.iter().position(|&c| c == 0).unwrap_or(s.len());
    a[..trim(a)] == b[..trim(b)]
}

/// The DXGI adapter and output showing `monitor`.
fn find_output(monitor: &Monitor) -> Result<(IDXGIAdapter1, IDXGIOutput1, Edges, DXGI_MODE_ROTATION)> {
    // SAFETY: plain factory creation.
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| from_win(&e, "creating a DXGI factory"))?;
    for a in 0.. {
        // SAFETY: enumeration ends with an error, which ends the loop.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(a) }) else {
            break;
        };
        for o in 0.. {
            // SAFETY: as above.
            let Ok(output) = (unsafe { adapter.EnumOutputs(o) }) else {
                break;
            };
            // SAFETY: plain query on a live output.
            let Ok(desc) = (unsafe { output.GetDesc() }) else {
                continue;
            };
            if device_name_matches(&desc.DeviceName, &monitor.device) {
                let output = output.cast::<IDXGIOutput1>().map_err(|e| from_win(&e, "DXGI 1.2 output"))?;
                let r = desc.DesktopCoordinates;
                let edges = Edges { left: r.left, top: r.top, right: r.right, bottom: r.bottom };
                return Ok((adapter, output, edges, desc.Rotation));
            }
        }
    }
    Err(Error::Unsupported(format!(
        "display {} ({}) has no DXGI output to duplicate",
        monitor.id,
        monitor.device_name()
    )))
}

/// Switch this thread to the desktop that currently receives input, so duplication follows the
/// user back from a secure desktop. Best effort.
fn attach_input_desktop() {
    // SAFETY: the handle is only used for SetThreadDesktop and then closed; a thread without
    // windows may change desktops.
    unsafe {
        if let Ok(desktop) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) {
            let _ = SetThreadDesktop(desktop);
            let _ = CloseDesktop(desktop);
        }
    }
}

impl Session {
    fn open(monitor: &Monitor) -> Result<Self> {
        display::ensure_dpi_awareness();
        let (adapter, output, desktop, raw_rotation) = find_output(monitor)?;
        let (device, context) = create_device(Some(&adapter))?;
        let mut attempt = 0;
        let duplication = loop {
            // SAFETY: a live output and a device on its adapter.
            match unsafe { output.DuplicateOutput(&device) } {
                Ok(duplication) => break duplication,
                // The previous duplication of this output (a stream that just ended) may not
                // have been released yet.
                Err(e) if e.code() == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE && attempt < DUPLICATE_RETRIES => {
                    attempt += 1;
                    std::thread::sleep(DUPLICATE_RETRY_PAUSE);
                }
                Err(e) => return Err(from_win(&e, "duplicating the display")),
            }
        };
        let mut qpc_frequency = 0;
        // SAFETY: out-parameter; cannot fail on XP and later.
        let _ = unsafe { QueryPerformanceFrequency(&mut qpc_frequency) };
        Ok(Self {
            device,
            context,
            duplication,
            rotation: rotation_of(raw_rotation),
            desktop,
            raw_rotation,
            surface: None,
            moves: Vec::new(),
            dirty: Vec::new(),
            qpc_frequency,
        })
    }

    fn acquire(&mut self, timeout_ms: u32, pointer: &Mutex<PointerState>) -> windows::core::Result<Acquired> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // SAFETY: out-pointers to locals; the frame is released below on every path.
        match unsafe { self.duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) } {
            Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Acquired::Timeout),
            Err(error) => return Err(error),
            Ok(()) => {}
        }
        let arrival = Instant::now();
        let result = self.process(&info, resource, pointer, arrival);
        // SAFETY: a frame was acquired above.
        let released = unsafe { self.duplication.ReleaseFrame() };
        let frame = result?;
        released?;
        Ok(Acquired::Frame(frame))
    }

    fn process(
        &mut self,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<windows::Win32::Graphics::Dxgi::IDXGIResource>,
        pointer: &Mutex<PointerState>,
        arrival: Instant,
    ) -> windows::core::Result<Frame> {
        let first = self.surface.as_ref().is_none_or(|s| lock(s).frame_no == 0);
        let image_changed = resource.is_some() && (info.LastPresentTime != 0 || first);
        let mut previous_pointer = None;
        let mut pointer_changed = false;
        if info.LastMouseUpdateTime != 0 {
            let mut state = lock(pointer);
            let image = self.surface.as_ref().map(|s| lock(s).image_size()).unwrap_or((0, 0));
            previous_pointer = state.rect(image);
            pointer_changed = self.update_pointer(info, &mut state)?;
        }
        let mut rects = None;
        if image_changed {
            let texture: ID3D11Texture2D = resource.expect("checked above").cast()?;
            let size = texture_size(&texture);
            let surface = match &self.surface {
                Some(surface) if lock(surface).size == size => surface.clone(),
                _ => {
                    let staging = staging_texture(&self.device, size).map_err(|e| {
                        windows::core::Error::new(windows::Win32::Foundation::E_FAIL, e.to_string())
                    })?;
                    let surface =
                        Arc::new(Mutex::new(Surface::new(self.context.clone(), staging, self.rotation)));
                    self.surface = Some(surface.clone());
                    surface
                }
            };
            let mut s = lock(&surface);
            rects = if s.frame_no == 0 { None } else { self.changed_rects(info)? };
            match &rects {
                Some(list) if list.len() <= MAX_RECT_COPIES => s.copy_rects(&texture, list),
                _ => s.copy_all(&texture),
            }
        }
        let displayed_at = if info.LastPresentTime != 0 {
            let mut now_ticks = 0;
            // SAFETY: out-parameter.
            let _ = unsafe { QueryPerformanceCounter(&mut now_ticks) };
            instant_from_ticks(Instant::now(), now_ticks, info.LastPresentTime, self.qpc_frequency)
        } else {
            arrival
        };
        Ok(Frame { arrival, displayed_at, image_changed, pointer_changed, rects, previous_pointer })
    }

    /// Moved and dirty rectangles of the acquired frame in surface pixels; `None` when the
    /// system gave none (treat everything as changed).
    fn changed_rects(
        &mut self,
        info: &DXGI_OUTDUPL_FRAME_INFO,
    ) -> windows::core::Result<Option<Vec<PixelRect>>> {
        let total = info.TotalMetadataBufferSize as usize;
        if total == 0 {
            return Ok(None);
        }
        let move_size = std::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>();
        self.moves.resize(total / move_size + 1, DXGI_OUTDUPL_MOVE_RECT::default());
        let mut used = 0u32;
        // SAFETY: the buffer holds `moves.len()` elements and its byte size is passed.
        unsafe {
            self.duplication.GetFrameMoveRects(
                (self.moves.len() * move_size) as u32,
                self.moves.as_mut_ptr(),
                &mut used,
            )
        }?;
        self.moves.truncate(used as usize / move_size);
        let rect_size = std::mem::size_of::<RECT>();
        self.dirty.resize(total / rect_size + 1, RECT::default());
        let mut used = 0u32;
        // SAFETY: as above.
        unsafe {
            self.duplication.GetFrameDirtyRects(
                (self.dirty.len() * rect_size) as u32,
                self.dirty.as_mut_ptr(),
                &mut used,
            )
        }?;
        self.dirty.truncate(used as usize / rect_size);
        let to_pixels = |r: &RECT| {
            let (left, top) = (r.left.max(0) as u32, r.top.max(0) as u32);
            let (right, bottom) = (r.right.max(0) as u32, r.bottom.max(0) as u32);
            (right > left && bottom > top).then_some(PixelRect {
                x: left,
                y: top,
                width: right - left,
                height: bottom - top,
            })
        };
        let rects: Vec<PixelRect> = self
            .moves
            .iter()
            .map(|m| &m.DestinationRect)
            .chain(self.dirty.iter())
            .filter_map(to_pixels)
            .collect();
        Ok(Some(rects))
    }

    /// Record the pointer position and, when the system sends one, its new shape. Returns
    /// whether anything a frame would show changed.
    fn update_pointer(
        &self,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        state: &mut PointerState,
    ) -> windows::core::Result<bool> {
        let visible = info.PointerPosition.Visible.as_bool();
        let at = (info.PointerPosition.Position.x, info.PointerPosition.Position.y);
        let mut changed = visible != state.visible || (visible && at != state.at);
        state.visible = visible;
        state.at = at;
        let size = info.PointerShapeBufferSize as usize;
        if size > 0 {
            state.buffer.resize(size, 0);
            let mut required = 0u32;
            let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            // SAFETY: the buffer holds `size` bytes, as passed.
            unsafe {
                self.duplication.GetFramePointerShape(
                    size as u32,
                    state.buffer.as_mut_ptr().cast(),
                    &mut required,
                    &mut shape,
                )
            }?;
            let kind = match shape.Type as i32 {
                t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 => Some(CursorKind::Color),
                t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 => Some(CursorKind::MaskedColor),
                t if t == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 => Some(CursorKind::Monochrome),
                _ => None,
            };
            state.shape = kind.map(|kind| {
                let height = if kind == CursorKind::Monochrome { shape.Height / 2 } else { shape.Height };
                Arc::new(CursorShape {
                    kind,
                    width: shape.Width,
                    height,
                    pitch: shape.Pitch as usize,
                    data: state.buffer[..(required as usize).min(size)].to_vec(),
                })
            });
            changed = true;
        }
        Ok(changed)
    }
}

/// The thread behind one display's streams.
fn run(hub: Arc<Hub>, hubs: Arc<Hubs>, monitor: Monitor, ready: SyncSender<Result<()>>) {
    let mut session = match Session::open(&monitor) {
        Ok(session) => session,
        Err(error) => {
            hub.retire(&hubs);
            hub.fail_all(&error.to_string());
            let _ = ready.send(Err(error));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let timeout_ms = (hub.frame_interval * 3)
        .clamp(Duration::from_millis(20), Duration::from_millis(100))
        .as_millis() as u32;
    let mut last_frame: Option<Instant> = None;
    loop {
        if hub.should_exit(&hubs) {
            return;
        }
        let wait_started = Instant::now();
        match session.acquire(timeout_ms, &hub.pointer) {
            Ok(Acquired::Timeout) => hub.idle(wait_started),
            Ok(Acquired::Frame(frame)) => {
                if let Some(surface) = session.surface.clone() {
                    *lock(&hub.surface) = Some(surface.clone());
                    hub.frame(&frame, &surface);
                } else {
                    // A pointer-only update before the first image: nothing to show yet.
                    hub.idle(wait_started);
                }
                // Honour the frame-rate cap: changes made meanwhile accumulate in the next frame.
                if frame.image_changed {
                    let now = Instant::now();
                    if let Some(next) = last_frame.map(|last| last + hub.frame_interval) {
                        if next > now {
                            std::thread::sleep(next - now);
                        }
                    }
                    last_frame = Some(Instant::now());
                }
            }
            Err(error) if lost(&error) => {
                hub.stale();
                display::bump_generation();
                match reopen(&hub, &hubs, &monitor, &session) {
                    Ok(Some(new)) => session = new,
                    Ok(None) => return,
                    Err(reason) => {
                        hub.retire(&hubs);
                        hub.fail_all(&reason);
                        return;
                    }
                }
            }
            Err(error) => {
                hub.retire(&hubs);
                hub.fail_all(&from_win(&error, "desktop duplication").to_string());
                return;
            }
        }
    }
}

/// Errors after which the duplication has to be created again.
fn lost(error: &windows::core::Error) -> bool {
    [DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL, E_ACCESSDENIED].contains(&error.code())
}

/// Create the duplication again after it was lost, waiting out secure desktops. `Ok(None)` when
/// every stream went away meanwhile; `Err` when the display is gone or changed shape (its
/// streams must restart with the new layout) or keeps refusing.
fn reopen(
    hub: &Arc<Hub>,
    hubs: &Hubs,
    monitor: &Monitor,
    old: &Session,
) -> std::result::Result<Option<Session>, String> {
    let mut attempts = 0;
    loop {
        if hub.should_exit(hubs) {
            return Ok(None);
        }
        attach_input_desktop();
        match Session::open(monitor) {
            Ok(mut session) => {
                if session.desktop != old.desktop || session.raw_rotation != old.raw_rotation {
                    return Err("the display changed resolution, position or rotation".into());
                }
                // Keep serving the old image until the new duplication delivers one.
                session.surface = None;
                return Ok(Some(session));
            }
            Err(Error::NotFound(_)) => return Err("the display was disconnected".into()),
            // A secure desktop (UAC, lock screen) is showing, or another full-screen owner holds
            // the output: wait for it to go away.
            Err(Error::PermissionDenied(_)) => {}
            Err(Error::Unsupported(message)) if message.contains("no DXGI output") => {
                return Err("the display was disconnected".into());
            }
            Err(error) => {
                attempts += 1;
                if attempts >= REOPEN_ATTEMPTS {
                    return Err(error.to_string());
                }
            }
        }
        std::thread::sleep(REOPEN_PAUSE);
    }
}
