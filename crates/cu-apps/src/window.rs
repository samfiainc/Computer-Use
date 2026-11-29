//! Platform-free window list logic: parsing CoreGraphics window dictionaries, filtering, and
//! hit-testing. The macOS backend feeds real `CFDictionary`s through [`WindowDict`]; tests feed
//! JSON fixtures with the same keys.

use cu_core::{Pid, Point, Rect, WindowId, WindowInfo};

/// The CoreGraphics window-list layer of ordinary application windows.
pub const NORMAL_LAYER: i32 = 0;
/// `kCGMainMenuWindowLevel`: the menu bar.
pub const MENU_BAR_LAYER: i32 = 24;
/// `kCGStatusWindowLevel`: menu bar extras / status items.
pub const STATUS_LAYER: i32 = 25;

/// Which windows to return from a window-list query. Cheap filters (pid, layer, on-screen, alpha,
/// size) are applied before any string is copied out of the OS dictionaries, so narrow queries
/// are faster than filtering afterwards.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowQuery {
    /// Only windows currently on screen (on the active Space, not minimized or hidden). Also lets
    /// the OS skip off-screen windows entirely, which is much faster.
    pub on_screen_only: bool,
    /// Only windows in the normal application layer (layer 0) — no menu bar, Dock, overlays.
    pub normal_layer_only: bool,
    /// Only windows whose layer lies in this inclusive range (applied after `normal_layer_only`).
    pub layers: Option<(i32, i32)>,
    /// Only windows owned by this process.
    pub pid: Option<Pid>,
    /// Minimum width in points (inclusive).
    pub min_width: f64,
    /// Minimum height in points (inclusive).
    pub min_height: f64,
    /// Include fully transparent (`alpha == 0`) windows, which are invisible overlays.
    pub include_transparent: bool,
    /// Ask the OS to leave out desktop elements (wallpaper, desktop icons).
    pub exclude_desktop: bool,
}

impl Default for WindowQuery {
    /// Every on-screen window of every layer, front to back, including transparent overlays.
    fn default() -> Self {
        Self {
            on_screen_only: true,
            normal_layer_only: false,
            layers: None,
            pid: None,
            min_width: 0.0,
            min_height: 0.0,
            include_transparent: true,
            exclude_desktop: false,
        }
    }
}

impl WindowQuery {
    /// Every window the OS knows about, including off-screen ones (other Spaces, minimized,
    /// hidden apps, invisible helper windows). Usually hundreds; prefer [`WindowQuery::default`].
    pub fn all() -> Self {
        Self { on_screen_only: false, ..Self::default() }
    }

    /// What a person would call "the app windows on screen": on-screen, normal layer, visible
    /// (non-transparent), at least 2×2 points, no desktop elements.
    pub fn app_windows() -> Self {
        Self {
            on_screen_only: true,
            normal_layer_only: true,
            include_transparent: false,
            min_width: 2.0,
            min_height: 2.0,
            exclude_desktop: true,
            ..Self::default()
        }
    }

    /// Restrict to one process.
    pub fn with_pid(mut self, pid: Pid) -> Self {
        self.pid = Some(pid);
        self
    }

    /// Restrict to a minimum size in points.
    pub fn with_min_size(mut self, width: f64, height: f64) -> Self {
        self.min_width = width;
        self.min_height = height;
        self
    }

    /// Whether a window with these cheap attributes passes the filter. `on_screen` and `alpha`
    /// may be unknown (`None`), in which case they pass.
    pub fn accepts(&self, pid: Pid, layer: i32, on_screen: bool, alpha: Option<f64>, bounds: &Rect) -> bool {
        if self.pid.is_some_and(|p| p != pid) {
            return false;
        }
        if self.normal_layer_only && layer != NORMAL_LAYER {
            return false;
        }
        if let Some((lo, hi)) = self.layers {
            if layer < lo || layer > hi {
                return false;
            }
        }
        if self.on_screen_only && !on_screen {
            return false;
        }
        if !self.include_transparent && alpha.is_some_and(|a| a <= 0.0) {
            return false;
        }
        bounds.width >= self.min_width && bounds.height >= self.min_height
    }
}

/// Keys of a CoreGraphics window description dictionary (`kCGWindow*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKey {
    /// `kCGWindowNumber`
    Number,
    /// `kCGWindowOwnerPID`
    OwnerPid,
    /// `kCGWindowOwnerName`
    OwnerName,
    /// `kCGWindowName` (only present with Screen Recording permission for other apps' windows)
    Name,
    /// `kCGWindowLayer`
    Layer,
    /// `kCGWindowIsOnscreen` (absent means off screen)
    IsOnscreen,
    /// `kCGWindowAlpha`
    Alpha,
}

impl WindowKey {
    /// The CoreGraphics key string.
    pub const fn cg_name(self) -> &'static str {
        match self {
            WindowKey::Number => "kCGWindowNumber",
            WindowKey::OwnerPid => "kCGWindowOwnerPID",
            WindowKey::OwnerName => "kCGWindowOwnerName",
            WindowKey::Name => "kCGWindowName",
            WindowKey::Layer => "kCGWindowLayer",
            WindowKey::IsOnscreen => "kCGWindowIsOnscreen",
            WindowKey::Alpha => "kCGWindowAlpha",
        }
    }
}

/// Read access to one window description dictionary.
pub trait WindowDict {
    fn number(&self, key: WindowKey) -> Option<f64>;
    fn string(&self, key: WindowKey) -> Option<String>;
    fn boolean(&self, key: WindowKey) -> Option<bool>;
    /// `kCGWindowBounds`, already in global top-left-origin points.
    fn bounds(&self) -> Option<Rect>;
}

/// Convert one window dictionary into a [`WindowInfo`] if it passes `query`. Returns `None` for
/// malformed entries (no number / pid / bounds) and filtered ones. A missing title (no Screen
/// Recording permission) becomes an empty string.
pub fn parse_window<D: WindowDict + ?Sized>(dict: &D, query: &WindowQuery) -> Option<WindowInfo> {
    let pid = dict.number(WindowKey::OwnerPid)? as Pid;
    let id = dict.number(WindowKey::Number)?;
    if !(0.0..=u32::MAX as f64).contains(&id) {
        return None;
    }
    let layer = dict.number(WindowKey::Layer).unwrap_or(0.0) as i32;
    let on_screen = dict.boolean(WindowKey::IsOnscreen).unwrap_or(false);
    let alpha = dict.number(WindowKey::Alpha);
    let bounds = dict.bounds()?;
    if !query.accepts(pid, layer, on_screen, alpha, &bounds) {
        return None;
    }
    Some(WindowInfo {
        id: WindowId(id as u32),
        pid,
        app_name: dict.string(WindowKey::OwnerName).unwrap_or_default(),
        title: dict.string(WindowKey::Name).unwrap_or_default(),
        bounds,
        layer,
        on_screen,
    })
}

/// Windows owned by `pid`, keeping front-to-back order.
pub fn windows_for_pid(windows: &[WindowInfo], pid: Pid) -> impl Iterator<Item = &WindowInfo> {
    windows.iter().filter(move |w| w.pid == pid)
}

/// The topmost window containing `point`. `windows` must be front to back. Windows in layers
/// below the normal layer (desktop) or above the status layer (cursor, screen savers, system
/// overlays) are skipped, as are empty ones.
pub fn window_at(windows: &[WindowInfo], point: Point) -> Option<&WindowInfo> {
    windows.iter().find(|w| {
        (NORMAL_LAYER..=STATUS_LAYER).contains(&w.layer)
            && w.on_screen
            && !w.bounds.is_empty()
            && w.bounds.contains(point)
    })
}

/// The front normal-layer window, preferring one owned by `front_pid` (the frontmost app).
/// `windows` must be front to back.
pub fn frontmost_window(windows: &[WindowInfo], front_pid: Option<Pid>) -> Option<&WindowInfo> {
    let normal = |w: &&WindowInfo| w.layer == NORMAL_LAYER && w.on_screen && !w.bounds.is_empty();
    front_pid
        .and_then(|pid| windows.iter().filter(normal).find(|w| w.pid == pid))
        .or_else(|| windows.iter().find(normal))
}

/// Whether `window` looks full screen: it covers an entire display (within half a point).
pub fn covers_display(window: &Rect, display: &Rect) -> bool {
    const EPS: f64 = 0.5;
    (window.x - display.x).abs() <= EPS
        && (window.y - display.y).abs() <= EPS
        && (window.width - display.width).abs() <= EPS
        && (window.height - display.height).abs() <= EPS
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    impl WindowDict for Value {
        fn number(&self, key: WindowKey) -> Option<f64> {
            self.get(key.cg_name())?.as_f64()
        }
        fn string(&self, key: WindowKey) -> Option<String> {
            self.get(key.cg_name())?.as_str().map(str::to_owned)
        }
        fn boolean(&self, key: WindowKey) -> Option<bool> {
            let v = self.get(key.cg_name())?;
            v.as_bool().or_else(|| v.as_i64().map(|n| n != 0))
        }
        fn bounds(&self) -> Option<Rect> {
            let b = self.get("kCGWindowBounds")?;
            Some(Rect::new(
                b.get("X")?.as_f64()?,
                b.get("Y")?.as_f64()?,
                b.get("Width")?.as_f64()?,
                b.get("Height")?.as_f64()?,
            ))
        }
    }

    fn fixture() -> Vec<Value> {
        serde_json::from_str(include_str!("../tests/fixtures/windows.json")).unwrap()
    }

    fn parse_all(q: &WindowQuery) -> Vec<WindowInfo> {
        fixture().iter().filter_map(|d| parse_window(d, q)).collect()
    }

    #[test]
    fn parses_fixture_entries() {
        let all = parse_all(&WindowQuery::all());
        // The malformed entry (no bounds) and the one with no pid are dropped.
        assert_eq!(all.len(), 10);
        let safari = all.iter().find(|w| w.id == WindowId(4242)).unwrap();
        assert_eq!(safari.pid, 501);
        assert_eq!(safari.app_name, "Safari");
        assert_eq!(safari.title, "Apple");
        assert_eq!(safari.bounds, Rect::new(100.0, 50.0, 1200.0, 800.0));
        assert_eq!(safari.layer, 0);
        assert!(safari.on_screen);
    }

    #[test]
    fn missing_title_degrades_to_empty() {
        let all = parse_all(&WindowQuery::all());
        let notes = all.iter().find(|w| w.id == WindowId(77)).unwrap();
        assert_eq!(notes.title, "");
        assert_eq!(notes.app_name, "Notes");
    }

    #[test]
    fn default_query_is_on_screen_only() {
        let ws = parse_all(&WindowQuery::default());
        assert!(ws.iter().all(|w| w.on_screen));
        assert!(ws.iter().any(|w| w.layer == MENU_BAR_LAYER));
        assert!(!ws.iter().any(|w| w.id == WindowId(90)), "minimized window is off screen");
    }

    #[test]
    fn app_windows_filters_layer_alpha_and_size() {
        let ws = parse_all(&WindowQuery::app_windows());
        let ids: Vec<u32> = ws.iter().map(|w| w.id.0).collect();
        assert_eq!(ids, vec![4242, 77, 4243]);
    }

    #[test]
    fn pid_and_size_filters() {
        let ws = parse_all(&WindowQuery::all().with_pid(501));
        assert!(ws.iter().all(|w| w.pid == 501));
        assert_eq!(ws.len(), 3);
        let big = parse_all(&WindowQuery::all().with_pid(501).with_min_size(500.0, 500.0));
        assert_eq!(big.len(), 1);
        let layered = parse_all(&WindowQuery { layers: Some((20, 25)), ..WindowQuery::all() });
        assert!(layered.iter().all(|w| (20..=25).contains(&w.layer)));
        assert_eq!(layered.len(), 2);
    }

    #[test]
    fn hit_testing_skips_overlays_and_respects_order() {
        let ws = parse_all(&WindowQuery::default());
        // Inside the menu bar.
        assert_eq!(window_at(&ws, Point::new(500.0, 10.0)).unwrap().layer, MENU_BAR_LAYER);
        // Inside both the front Safari window and Notes behind it: Safari wins. The full-screen
        // cursor-layer overlay in front of both is skipped.
        assert_eq!(window_at(&ws, Point::new(300.0, 300.0)).unwrap().id, WindowId(4242));
        // Only Notes.
        assert_eq!(window_at(&ws, Point::new(1400.0, 700.0)).unwrap().id, WindowId(77));
        // Desktop only (negative layer) => nothing.
        assert!(window_at(&ws, Point::new(1700.0, 1000.0)).is_none());
    }

    #[test]
    fn frontmost_prefers_front_pid() {
        let ws = parse_all(&WindowQuery::default());
        assert_eq!(frontmost_window(&ws, None).unwrap().id, WindowId(4242));
        assert_eq!(frontmost_window(&ws, Some(600)).unwrap().id, WindowId(77));
        // Unknown pid falls back to the front normal window.
        assert_eq!(frontmost_window(&ws, Some(9999)).unwrap().id, WindowId(4242));
        assert_eq!(windows_for_pid(&ws, 501).count(), 3);
    }

    #[test]
    fn fullscreen_detection() {
        let display = Rect::new(0.0, 0.0, 1728.0, 1117.0);
        assert!(covers_display(&Rect::new(0.0, 0.0, 1728.0, 1117.0), &display));
        assert!(covers_display(&Rect::new(0.2, 0.0, 1728.0, 1117.3), &display));
        assert!(!covers_display(&Rect::new(0.0, 25.0, 1728.0, 1092.0), &display));
    }

    #[test]
    fn rejects_out_of_range_ids() {
        let v: Value = serde_json::json!({
            "kCGWindowNumber": -1, "kCGWindowOwnerPID": 1,
            "kCGWindowBounds": {"X": 0, "Y": 0, "Width": 1, "Height": 1}
        });
        assert!(parse_window(&v, &WindowQuery::all()).is_none());
    }
}
