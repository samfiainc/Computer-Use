//! Shared server state and the per-request context handed to tool handlers.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "wait")]
use std::sync::RwLock;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use cu_core::{Backend, CaptureOptions, CaptureTarget, ElementId, Frame, Point, Rect};
use serde_json::{json, Value};

use crate::config::{Config, CoordinateSpace};
use crate::coords::{Mapping, MappingStore};
use crate::image::{fit_within, EncodeOptions, EncodedImage, ImageEncoder, ImageFormat};
use crate::log::{LogLevel, Logger};
use crate::observe::{ElementTable, Previous, Slot};
use crate::tools::{ToolDef, ToolError};

/// A cancellation flag shared between a transport and the handler serving one request.
///
/// With the `wait` feature it also carries a [`cu_wait::AbortSignal`], so cancelling wakes a
/// settle or condition wait at once instead of at its next poll.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
    #[cfg(feature = "wait")]
    abort: cu_wait::AbortSignal,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Release);
        #[cfg(feature = "wait")]
        self.abort.abort_with("request cancelled");
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    /// The abort signal cu-wait operations serving this request observe; it fires when the
    /// request is cancelled.
    #[cfg(feature = "wait")]
    pub fn abort_signal(&self) -> &cu_wait::AbortSignal {
        &self.abort
    }

    /// Sleep for `d`, waking early on cancellation. Returns `false` if cancelled.
    pub fn sleep(&self, d: Duration) -> bool {
        let deadline = Instant::now() + d;
        loop {
            if self.is_cancelled() {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(5)));
        }
    }
}

/// Sends request-scoped notifications (progress, log messages) back to the client.
pub type Notifier<'a> = &'a (dyn Fn(Value) + Sync);

/// Everything a handler needs to know about the request it is serving.
pub struct Ctx<'a> {
    /// Minimum level for `notifications/message`; `None` means the client did not ask for logs.
    pub log_level: Option<LogLevel>,
    pub progress_token: Option<Value>,
    pub cancel: &'a CancelToken,
    pub notify: Notifier<'a>,
    /// Set while a `batch` step runs: steps observe only when they ask to, because the batch
    /// returns one observation at the end.
    pub(crate) in_batch: Cell<bool>,
    last_progress: Cell<f64>,
}

impl<'a> Ctx<'a> {
    pub fn new(
        log_level: Option<LogLevel>,
        progress_token: Option<Value>,
        cancel: &'a CancelToken,
        notify: Notifier<'a>,
    ) -> Self {
        Self {
            log_level,
            progress_token,
            cancel,
            notify,
            in_batch: Cell::new(false),
            last_progress: Cell::new(f64::NEG_INFINITY),
        }
    }

    /// Emit `notifications/progress` if the client supplied a progress token. Progress must
    /// increase, so non-increasing values are dropped.
    pub fn progress(&self, progress: f64, total: Option<f64>, message: &str) {
        let Some(token) = &self.progress_token else { return };
        if progress <= self.last_progress.get() || self.cancel.is_cancelled() {
            return;
        }
        self.last_progress.set(progress);
        let mut params = json!({ "progressToken": token, "progress": progress, "message": message });
        if let Some(t) = total {
            params["total"] = t.into();
        }
        (self.notify)(crate::jsonrpc::notification("notifications/progress", params));
    }

    /// Emit `notifications/message` if the client asked for logs at this level.
    pub fn log(&self, level: LogLevel, data: Value) {
        if self.log_level.is_some_and(|min| level >= min) && !self.cancel.is_cancelled() {
            let params = json!({ "level": level.as_str(), "logger": "cu-mcp", "data": data });
            (self.notify)(crate::jsonrpc::notification("notifications/message", params));
        }
    }

    pub fn check_cancelled(&self) -> Result<(), ToolError> {
        if self.cancel.is_cancelled() {
            Err(ToolError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct State {
    pub mappings: MappingStore,
    /// Mapping a default full-display screenshot would have; computed on first use.
    pub default_mapping: Option<Mapping>,
    /// What element indices the model has been given refer to.
    pub table: ElementTable,
    /// The previous tree listing, for `observe: "diff"`.
    pub prev: Previous,
}

/// The server's shared core: backend, configuration, encoder, and mutable state.
pub(crate) struct Engine {
    pub backend: Backend,
    pub config: Config,
    pub encoder: Arc<dyn ImageEncoder>,
    pub logger: Logger,
    pub tools: Vec<ToolDef>,
    state: Mutex<State>,
    /// Serializes input-producing tools so concurrent calls never interleave their events.
    action_lock: Mutex<()>,
    /// Settles and condition waits run through this (a host can supply one with event
    /// sources attached; see [`crate::Server::with_waiter`]).
    #[cfg(feature = "wait")]
    waiter: RwLock<cu_wait::Waiter>,
}

/// One captured-and-encoded screenshot plus the mapping it registered.
pub(crate) struct Shot {
    pub image: EncodedImage,
    pub mapping: Mapping,
    pub frame_bounds: Rect,
}

impl Engine {
    pub fn new(backend: Backend, config: Config, encoder: Arc<dyn ImageEncoder>) -> Self {
        let tools = crate::tools::definitions(&config);
        #[cfg(feature = "wait")]
        let backend_for_waiter = backend.clone();
        Self {
            backend,
            logger: Logger::new(config.log_level),
            config,
            encoder,
            tools,
            state: Mutex::new(State::default()),
            action_lock: Mutex::new(()),
            #[cfg(feature = "wait")]
            waiter: RwLock::new(cu_wait::Waiter::new(backend_for_waiter)),
        }
    }

    /// Replace the waiter settles and condition waits run through.
    #[cfg(feature = "wait")]
    pub fn set_waiter(&self, waiter: cu_wait::Waiter) {
        *self.waiter.write().unwrap_or_else(|e| e.into_inner()) = waiter;
    }

    /// The waiter for one request: the configured one, aborted when `cancel` fires.
    #[cfg(feature = "wait")]
    pub fn waiter(&self, cancel: &CancelToken) -> cu_wait::Waiter {
        let waiter = self.waiter.read().unwrap_or_else(|e| e.into_inner()).clone();
        waiter.with_abort(cancel.abort_signal().clone())
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn lock_actions(&self) -> MutexGuard<'_, ()> {
        self.action_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn tool(&self, name: &str) -> Option<&ToolDef> {
        self.tools.iter().find(|t| t.name == name)
    }

    /// The mapping a default full-display screenshot produces (computed once).
    pub fn default_mapping(&self) -> Mapping {
        if self.config.coordinates == CoordinateSpace::Points {
            return Mapping::IDENTITY;
        }
        if let Some(m) = self.state().default_mapping {
            return m;
        }
        let m = match self.backend.screen.displays() {
            Ok(displays) => {
                let main = displays.iter().find(|d| d.is_main).or(displays.first());
                main.map(|d| {
                    let (pw, ph) = (
                        (d.bounds.width * d.scale).round() as u32,
                        (d.bounds.height * d.scale).round() as u32,
                    );
                    let (w, h) = fit_within(
                        pw.max(1),
                        ph.max(1),
                        self.config.max_dimension,
                        self.config.max_dimension,
                    );
                    Mapping { id: 0, bounds: d.bounds, width: w, height: h }
                })
            }
            Err(_) => None,
        };
        let m = m.unwrap_or(Mapping::IDENTITY);
        self.state().default_mapping = Some(m);
        m
    }

    /// The mapping coordinates in a request refer to.
    pub fn mapping(&self, screenshot_id: Option<u64>) -> Result<Mapping, ToolError> {
        if self.config.coordinates == CoordinateSpace::Points {
            return Ok(Mapping::IDENTITY);
        }
        match screenshot_id {
            Some(0) => Ok(self.default_mapping()),
            Some(id) => self.state().mappings.get(id).ok_or_else(|| {
                ToolError::Invalid(format!("screenshot #{id} is unknown or too old; take a new screenshot"))
            }),
            None => {
                let latest = self.state().mappings.latest();
                Ok(latest.unwrap_or_else(|| self.default_mapping()))
            }
        }
    }

    /// Human-readable name of the active coordinate space for a mapping.
    pub fn coords_label(&self, m: &Mapping) -> String {
        if self.config.coordinates == CoordinateSpace::Points {
            "global screen points".into()
        } else if m.id == 0 {
            format!("pixels of a default {}x{} screenshot", m.width, m.height)
        } else {
            format!("screenshot #{} pixels", m.id)
        }
    }

    /// Map model coordinates to a global point, rejecting coordinates outside the screenshot.
    pub fn to_point(&self, m: &Mapping, x: f64, y: f64) -> Result<Point, ToolError> {
        if !x.is_finite() || !y.is_finite() {
            return Err(ToolError::Invalid("coordinates must be finite numbers".into()));
        }
        if self.config.coordinates == CoordinateSpace::Screenshot
            && (x < 0.0 || y < 0.0 || x > f64::from(m.width) || y > f64::from(m.height))
        {
            return Err(ToolError::Invalid(format!(
                "({x}, {y}) is outside the {}x{} image ({}); use coordinates from that image",
                m.width,
                m.height,
                self.coords_label(m)
            )));
        }
        Ok(m.to_point(x, y))
    }

    /// Resolve an element reference: an index from a tree listing, a backend id, or (with the
    /// `query` feature) a selector that matches exactly one element of the frontmost app.
    pub fn resolve_element(&self, r: &crate::tools::ElementRef) -> Result<Slot, ToolError> {
        use crate::tools::ElementRef;
        let index = match r {
            ElementRef::Index(i) => Some(*i),
            ElementRef::Id(s) => {
                let t = s.trim().trim_start_matches('[').trim_end_matches(']');
                t.parse::<u64>().ok()
            }
        };
        if let Some(i) = index {
            let st = self.state();
            return st.table.get(i).cloned().ok_or_else(|| {
                ToolError::Invalid(format!(
                    "unknown element index {i}; call get_ui_tree or find_elements first (indices go up to {})",
                    st.table.max()
                ))
            });
        }
        let ElementRef::Id(s) = r else { unreachable!("index handled above") };
        if s.len() > crate::tools::MAX_SELECTOR_CHARS {
            return Err(ToolError::Invalid("element reference is too long".into()));
        }
        let id = ElementId::new(s.clone());
        let known = {
            let st = self.state();
            st.table.knows(&id).then(|| st.table.frame_of(&id))
        };
        if let Some(frame) = known {
            return Ok(Slot { id: Some(id), frame, point: None });
        }
        #[cfg(feature = "query")]
        if let Ok(selector) = cu_query::Selector::parse(s) {
            let tree = self.backend.accessibility.tree(&cu_core::TreeOptions {
                max_nodes: Some(self.config.tree_max_nodes.saturating_mul(5).clamp(1, 20_000)),
                timeout_ms: 3000,
                ..cu_core::TreeOptions::default()
            })?;
            let found =
                selector.select_one(&tree).map_err(|e| ToolError::Invalid(format!("selector {s:?}: {e}")))?;
            let id = found.element.id.clone().ok_or_else(|| {
                ToolError::Invalid(format!("selector {s:?} matched an element without a handle"))
            })?;
            return Ok(Slot { id: Some(id), frame: found.element.frame, point: None });
        }
        Ok(Slot { id: Some(id), frame: None, point: None })
    }

    /// Like [`Engine::resolve_element`], for tools that need a backend handle.
    pub fn resolve_id(&self, r: &crate::tools::ElementRef) -> Result<ElementId, ToolError> {
        self.resolve_element(r)?.id.ok_or_else(|| {
            ToolError::Invalid(
                "that mark is text found on screen, not an accessibility element; click it instead".into(),
            )
        })
    }

    /// Where to click an element, in global points, preferring a fresh read from the backend.
    /// The description names the element for the result text.
    pub fn element_center(&self, r: &crate::tools::ElementRef) -> Result<(String, Point), ToolError> {
        let slot = self.resolve_element(r)?;
        let Some(id) = slot.id else {
            let p = slot
                .point
                .or(slot.frame.map(|f| f.center()))
                .ok_or_else(|| ToolError::Invalid("that mark has no position on screen".into()))?;
            return Ok(("mark".into(), p));
        };
        let cached = slot.frame;
        let frame = match self.backend.accessibility.element(&id) {
            Ok(e) => e.frame.or(cached),
            Err(cu_core::Error::StaleElement(_)) | Err(cu_core::Error::NotFound(_)) if cached.is_some() => {
                cached
            }
            Err(e) => return Err(e.into()),
        };
        // A mark's click point was computed against the visible part of its frame; keep using
        // it while the frame has not moved.
        let point = match (slot.point, frame, cached) {
            (Some(p), Some(f), Some(c)) if f == c => p,
            (_, Some(f), _) => f.center(),
            (Some(p), None, _) => p,
            (None, None, _) => {
                return Err(ToolError::Invalid(format!("element {id} has no on-screen frame")))
            }
        };
        Ok((id.to_string(), point))
    }

    /// Capture and encode. Registers a new coordinate mapping when `register` is true.
    pub fn screenshot(
        &self,
        target: CaptureTarget,
        max_dimension: Option<u32>,
        format: Option<ImageFormat>,
        quality: Option<u8>,
        register: bool,
    ) -> Result<Shot, ToolError> {
        let max = max_dimension.unwrap_or(self.config.max_dimension).clamp(16, 8192);
        let options = CaptureOptions { target, max_dimension: Some(max), show_cursor: false, max_age_ms: 0 };
        let frame: Frame = self.backend.screen.capture(&options)?;
        self.encode(&frame, max, format, quality, register)
    }

    /// Encode an already captured frame; see [`Engine::screenshot`].
    pub fn encode(
        &self,
        frame: &Frame,
        max: u32,
        format: Option<ImageFormat>,
        quality: Option<u8>,
        register: bool,
    ) -> Result<Shot, ToolError> {
        let enc = EncodeOptions {
            format: format.unwrap_or(self.config.image_format),
            quality: quality.unwrap_or(self.config.jpeg_quality).clamp(1, 100),
            max_width: max,
            max_height: max,
        };
        let image = self.encoder.encode(frame, &enc)?;
        let mapping = if register {
            self.state().mappings.push(frame.bounds, image.width, image.height)
        } else {
            Mapping { id: 0, bounds: frame.bounds, width: image.width, height: image.height }
        };
        Ok(Shot { image, mapping, frame_bounds: frame.bounds })
    }
}
