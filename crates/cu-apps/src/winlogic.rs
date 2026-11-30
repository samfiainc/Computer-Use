//! Platform-free rules the Windows backend applies: DPI-aware coordinate conversion, which
//! top-level windows count as what, how window styles map onto the macOS-style layer numbers
//! the rest of the crate reasons with, app-reference parsing, command-line quoting and error
//! mapping. Compiled and unit-tested on every OS; only the Windows backend calls it.
#![cfg_attr(not(windows), allow(dead_code))]

use cu_core::{Error, Permission, Point, Rect};

use crate::window::{DOCK_LAYER, NORMAL_LAYER};

// ---- coordinates ---------------------------------------------------------------------------

/// A rectangle in physical virtual-screen pixels (`left, top, right, bottom` like a Win32
/// `RECT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PhysRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl PhysRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }

    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        x >= f64::from(self.left)
            && x < f64::from(self.right)
            && y >= f64::from(self.top)
            && y < f64::from(self.bottom)
    }

    fn overlap(&self, o: &PhysRect) -> i64 {
        let w = (self.right.min(o.right) - self.left.max(o.left)).max(0);
        let h = (self.bottom.min(o.bottom) - self.top.max(o.top)).max(0);
        i64::from(w) * i64::from(h)
    }
}

/// One monitor as the backend sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorGeom {
    /// `n` of the monitor's GDI device name `\\.\DISPLAYn` (stable while it stays attached).
    pub number: u32,
    /// Physical rectangle in virtual-screen pixels.
    pub phys: PhysRect,
    /// `effective DPI / 96`.
    pub scale: f64,
    pub primary: bool,
    /// GDI device name, e.g. `\\.\DISPLAY1`.
    pub device: String,
}

impl MonitorGeom {
    /// The monitor's rectangle in global logical points: every physical coordinate divided by
    /// the monitor's scale.
    pub fn logical(&self) -> Rect {
        let s = self.scale;
        Rect::new(
            f64::from(self.phys.left) / s,
            f64::from(self.phys.top) / s,
            f64::from(self.phys.width()) / s,
            f64::from(self.phys.height()) / s,
        )
    }
}

/// `n` of a GDI device name `\\.\DISPLAYn`.
pub fn display_number(device: &str) -> Option<u32> {
    let tail = device.trim_end_matches('\0');
    let digits = tail.rsplit(|c: char| !c.is_ascii_digit()).next()?;
    tail.to_ascii_uppercase().contains("DISPLAY").then(|| digits.parse().ok()).flatten()
}

fn dist2_to_rect(x: f64, y: f64, r: &Rect) -> f64 {
    let dx = if x < r.x {
        r.x - x
    } else if x > r.right() {
        x - r.right()
    } else {
        0.0
    };
    let dy = if y < r.y {
        r.y - y
    } else if y > r.bottom() {
        y - r.bottom()
    } else {
        0.0
    };
    dx * dx + dy * dy
}

/// The monitor whose physical rect contains the physical point, else the nearest one.
pub fn monitor_for_phys_point(monitors: &[MonitorGeom], x: f64, y: f64) -> Option<&MonitorGeom> {
    monitors.iter().find(|m| m.phys.contains(x, y)).or_else(|| {
        monitors.iter().min_by(|a, b| {
            let ra = phys_as_rect(&a.phys);
            let rb = phys_as_rect(&b.phys);
            dist2_to_rect(x, y, &ra).total_cmp(&dist2_to_rect(x, y, &rb))
        })
    })
}

/// The monitor whose logical rect contains the point, else the nearest one.
pub fn monitor_for_logical_point(monitors: &[MonitorGeom], p: Point) -> Option<&MonitorGeom> {
    monitors.iter().find(|m| m.logical().contains(p)).or_else(|| {
        monitors.iter().min_by(|a, b| {
            dist2_to_rect(p.x, p.y, &a.logical()).total_cmp(&dist2_to_rect(p.x, p.y, &b.logical()))
        })
    })
}

fn phys_as_rect(r: &PhysRect) -> Rect {
    Rect::new(f64::from(r.left), f64::from(r.top), f64::from(r.width()), f64::from(r.height()))
}

/// Scale of the monitor a physical rect mostly lies on (largest overlap, else the monitor
/// nearest its centre); 1.0 with no monitors.
pub fn scale_for_phys_rect(monitors: &[MonitorGeom], r: &PhysRect) -> f64 {
    let best =
        monitors.iter().map(|m| (m.phys.overlap(r), m)).filter(|(a, _)| *a > 0).max_by_key(|(a, _)| *a);
    match best {
        Some((_, m)) => m.scale,
        None => {
            let cx = (f64::from(r.left) + f64::from(r.right)) / 2.0;
            let cy = (f64::from(r.top) + f64::from(r.bottom)) / 2.0;
            monitor_for_phys_point(monitors, cx, cy).map_or(1.0, |m| m.scale)
        }
    }
}

/// Physical pixels → global logical points, using the scale of the monitor the rect mostly
/// lies on for the whole rect (so a window keeps its proportions).
pub fn phys_rect_to_logical(monitors: &[MonitorGeom], r: &PhysRect) -> Rect {
    let s = scale_for_phys_rect(monitors, r);
    Rect::new(
        f64::from(r.left) / s,
        f64::from(r.top) / s,
        f64::from(r.width()) / s,
        f64::from(r.height()) / s,
    )
}

/// A physical point → global logical points.
pub fn phys_point_to_logical(monitors: &[MonitorGeom], x: f64, y: f64) -> Point {
    let s = monitor_for_phys_point(monitors, x, y).map_or(1.0, |m| m.scale);
    Point::new(x / s, y / s)
}

/// A logical point → physical pixels (rounded to the nearest pixel).
pub fn logical_point_to_phys(monitors: &[MonitorGeom], p: Point) -> (i32, i32) {
    let s = monitor_for_logical_point(monitors, p).map_or(1.0, |m| m.scale);
    ((p.x * s).round() as i32, (p.y * s).round() as i32)
}

/// A logical rect → physical pixels, using the scale of the monitor under the rect's centre
/// (the rect is where the caller wants a window to end up).
pub fn logical_rect_to_phys(monitors: &[MonitorGeom], r: &Rect) -> PhysRect {
    let s = monitor_for_logical_point(monitors, r.center()).map_or(1.0, |m| m.scale);
    let left = (r.x * s).round() as i32;
    let top = (r.y * s).round() as i32;
    PhysRect::new(left, top, left + (r.width * s).round() as i32, top + (r.height * s).round() as i32)
}

// ---- window classification -----------------------------------------------------------------

pub const WS_CHILD: u32 = 0x4000_0000;
pub const WS_EX_TOPMOST: u32 = 0x0000_0008;
pub const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
pub const WS_EX_APPWINDOW: u32 = 0x0004_0000;
pub const WS_EX_LAYERED: u32 = 0x0008_0000;
pub const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

/// `DWM_CLOAKED_APP`: the app cloaked its own window (suspended or prelaunched UWP apps).
pub const DWM_CLOAKED_APP: u32 = 1;
/// `DWM_CLOAKED_SHELL`: the shell cloaked it (another virtual desktop).
pub const DWM_CLOAKED_SHELL: u32 = 2;

/// Layer of desktop windows (`Progman`, `WorkerW`): the macOS desktop-window level, below every
/// app window.
pub const DESKTOP_LAYER: i32 = -2_147_483_623;
/// Layer of non-topmost tool windows (floating palettes): macOS `kCGFloatingWindowLevel`.
pub const UTILITY_LAYER: i32 = 3;
/// Layer of topmost (`WS_EX_TOPMOST`) windows: above every normal window, below the taskbar.
pub const TOPMOST_LAYER: i32 = 8;
/// Layer of menus and tooltips: macOS `kCGPopUpMenuWindowLevel`.
pub const POPUP_LAYER: i32 = 101;
/// Layer of click-through (`WS_EX_LAYERED | WS_EX_TRANSPARENT`) topmost overlays: macOS
/// `kCGOverlayWindowLevel`, so a full-display one is treated as click-through by
/// [`crate::occlusion::hit_class`].
pub const OVERLAY_LAYER: i32 = 102;

/// What the backend knows about a top-level window before deciding what it is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawWindow {
    pub class: String,
    pub style: u32,
    pub ex_style: u32,
    pub visible: bool,
    pub minimized: bool,
    /// `DWMWA_CLOAKED` (0 = not cloaked).
    pub cloaked: u32,
    /// Has an owner window (dialogs, palettes).
    pub owned: bool,
}

/// Shell windows that form the desktop.
pub fn is_desktop_class(class: &str) -> bool {
    matches!(class, "Progman" | "WorkerW")
}

/// The taskbars.
pub fn is_taskbar_class(class: &str) -> bool {
    matches!(class, "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Menus, tooltips and drop shadows.
pub fn is_popup_class(class: &str) -> bool {
    matches!(class, "#32768" | "tooltips_class32" | "SysShadow" | "DropDown" | "Xaml_WindowedPopupClass")
}

/// Map a window onto the macOS-style layer numbers ([`crate::window`] constants): 0 for
/// ordinary app windows, [`UTILITY_LAYER`] for non-topmost tool windows, [`TOPMOST_LAYER`] for
/// always-on-top windows, the Dock layer for the taskbar, [`POPUP_LAYER`] for menus and
/// tooltips, [`OVERLAY_LAYER`] for topmost click-through overlays and [`DESKTOP_LAYER`] for the
/// desktop.
pub fn layer_for(w: &RawWindow) -> i32 {
    if is_desktop_class(&w.class) {
        return DESKTOP_LAYER;
    }
    if is_taskbar_class(&w.class) {
        return DOCK_LAYER;
    }
    if is_popup_class(&w.class) {
        return POPUP_LAYER;
    }
    let topmost = w.ex_style & WS_EX_TOPMOST != 0;
    let click_through = w.ex_style & (WS_EX_LAYERED | WS_EX_TRANSPARENT) == WS_EX_LAYERED | WS_EX_TRANSPARENT;
    if topmost && click_through {
        return OVERLAY_LAYER;
    }
    if topmost {
        return TOPMOST_LAYER;
    }
    if w.ex_style & WS_EX_TOOLWINDOW != 0 {
        return UTILITY_LAYER;
    }
    NORMAL_LAYER
}

/// On screen: visible, not minimized, not cloaked (other virtual desktop, suspended UWP app)
/// and not empty.
pub fn on_screen(w: &RawWindow, bounds: &Rect) -> bool {
    w.visible && !w.minimized && w.cloaked == 0 && !bounds.is_empty()
}

/// The Alt+Tab rule: a window a person would call one of the app's windows. Visible (possibly
/// minimized or on another virtual desktop), not cloaked by the app itself, and either
/// `WS_EX_APPWINDOW` or an unowned, non-tool, activatable window. Desktop and taskbar windows
/// never count.
pub fn is_app_window(w: &RawWindow) -> bool {
    if !w.visible || w.style & WS_CHILD != 0 || w.cloaked & DWM_CLOAKED_APP != 0 {
        return false;
    }
    if is_desktop_class(&w.class) || is_taskbar_class(&w.class) || is_popup_class(&w.class) {
        return false;
    }
    if w.ex_style & WS_EX_APPWINDOW != 0 {
        return true;
    }
    !w.owned && w.ex_style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) == 0
}

// ---- apps ----------------------------------------------------------------------------------

/// The file name without directory or extension: `C:\x\Code.exe` → `Code`.
pub fn exe_stem(path: &str) -> &str {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    }
}

/// Packaged-app AUMIDs look like `PackageFamilyName!AppId`, e.g.
/// `Microsoft.WindowsCalculator_8wekyb3d8bbwe!App`.
pub fn is_packaged_aumid(s: &str) -> bool {
    let Some((family, app)) = s.split_once('!') else { return false };
    !app.is_empty()
        && !s.contains(['\\', '/', ' '])
        && family.rsplit_once('_').is_some_and(|(name, publisher)| !name.is_empty() && !publisher.is_empty())
}

/// How a user-supplied app reference should be interpreted on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WinAppSpec<'a> {
    /// A file path (contains a separator or a drive letter), possibly with `~` or `%VAR%`.
    Path(&'a str),
    /// A packaged-app AUMID (`Family_publisher!App`) or an explicit `shell:AppsFolder\…` id.
    Aumid(&'a str),
    /// A display name or executable name (`Notepad`, `notepad.exe`, `Visual Studio Code`).
    Name(&'a str),
}

/// Classify an app reference for the Windows resolver.
pub fn classify_win_app(spec: &str) -> WinAppSpec<'_> {
    let s = spec.trim();
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("shell:appsfolder\\") {
        return WinAppSpec::Aumid(&s["shell:appsfolder\\".len()..]);
    }
    if is_packaged_aumid(s) {
        return WinAppSpec::Aumid(s);
    }
    let drive = s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':';
    if drive || s.contains(['\\', '/']) || s.starts_with('~') || s.starts_with('%') {
        return WinAppSpec::Path(s);
    }
    WinAppSpec::Name(s)
}

/// Strip a trailing `.exe` (any case).
pub fn strip_exe(name: &str) -> &str {
    let n = name.len();
    if n > 4 && name.is_char_boundary(n - 4) && name[n - 4..].eq_ignore_ascii_case(".exe") {
        &name[..n - 4]
    } else {
        name
    }
}

/// Expand `%VAR%` references with `lookup`; unknown variables are left as written.
pub fn expand_env(s: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match lookup(name) {
                    Some(v) => out.push_str(&v),
                    None => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A display name for an executable: its version-resource description when that is a real
/// name, else the file stem. Descriptions that are empty or just repeat the file name are
/// skipped.
pub fn app_display_name(description: Option<&str>, path: &str) -> String {
    let stem = exe_stem(path);
    match description.map(str::trim) {
        Some(d) if !d.is_empty() && !d.eq_ignore_ascii_case(&format!("{stem}.exe")) => d.to_owned(),
        _ => stem.to_owned(),
    }
}

/// Quote arguments into one command line the way the Microsoft C runtime parses it back
/// (`CommandLineToArgvW` rules): wrap in quotes when needed, double backslashes that precede a
/// quote, escape quotes.
pub fn quote_args(args: &[String]) -> String {
    let mut out = String::new();
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if !a.is_empty() && !a.contains([' ', '\t', '\n', '\x0b', '"']) {
            out.push_str(a);
            continue;
        }
        out.push('"');
        let mut backslashes = 0usize;
        for c in a.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                    out.push('"');
                    backslashes = 0;
                }
                _ => {
                    out.extend(std::iter::repeat_n('\\', backslashes));
                    out.push(c);
                    backslashes = 0;
                }
            }
        }
        out.extend(std::iter::repeat_n('\\', backslashes * 2));
        out.push('"');
    }
    out
}

// ---- errors --------------------------------------------------------------------------------

pub const ERROR_ACCESS_DENIED: u32 = 5;
pub const ERROR_INVALID_PARAMETER: u32 = 87;
pub const ERROR_INVALID_WINDOW_HANDLE: u32 = 1400;
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
pub const ERROR_PATH_NOT_FOUND: u32 = 3;
pub const ERROR_NO_ASSOCIATION: u32 = 1155;
pub const ERROR_CANCELLED: u32 = 1223;

/// Map a Win32 error code to the toolkit's error. Access denied means User Interface Privilege
/// Isolation (the target runs at a higher integrity level, e.g. elevated) and is reported as
/// [`Error::PermissionDenied`] for Accessibility, the permission that governs driving other apps.
pub fn win32_error(code: u32, what: &str) -> Error {
    match code {
        ERROR_ACCESS_DENIED => Error::PermissionDenied(Permission::Accessibility),
        ERROR_INVALID_WINDOW_HANDLE => Error::NotFound(format!("{what}: the window no longer exists")),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Error::NotFound(format!("{what}: file not found")),
        ERROR_NO_ASSOCIATION => Error::NotFound(format!("{what}: no app is associated with it")),
        ERROR_CANCELLED => Error::Cancelled(format!("{what}: cancelled")),
        _ => Error::platform(i64::from(code), format!("{what} failed (Win32 error {code})")),
    }
}

/// Process integrity levels (mandatory label RIDs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityLevel {
    Untrusted,
    Low,
    Medium,
    /// Elevated ("Run as administrator").
    High,
    System,
}

impl IntegrityLevel {
    /// Map a `SECURITY_MANDATORY_*_RID`.
    pub fn from_rid(rid: u32) -> Self {
        match rid {
            r if r < 0x1000 => IntegrityLevel::Untrusted,
            r if r < 0x2000 => IntegrityLevel::Low,
            r if r < 0x3000 => IntegrityLevel::Medium,
            r if r < 0x4000 => IntegrityLevel::High,
            _ => IntegrityLevel::System,
        }
    }
}

/// Whether a process at `ours` may send input and window messages to one at `target` under
/// User Interface Privilege Isolation. `ui_access` processes (signed, `uiAccess="true"` in the
/// manifest, installed in a secure location) are exempt.
pub fn uipi_allows(ours: IntegrityLevel, target: IntegrityLevel, ui_access: bool) -> bool {
    ui_access || target <= ours
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(number: u32, l: i32, t: i32, w: i32, h: i32, scale: f64) -> MonitorGeom {
        MonitorGeom {
            number,
            phys: PhysRect::new(l, t, l + w, t + h),
            scale,
            primary: l == 0 && t == 0,
            device: format!(r"\\.\DISPLAY{number}"),
        }
    }

    /// A 4K primary at 150 % and a 1080p monitor at 100 % to its right.
    fn setup() -> Vec<MonitorGeom> {
        vec![mon(1, 0, 0, 3840, 2160, 1.5), mon(2, 3840, 0, 1920, 1080, 1.0)]
    }

    #[test]
    fn monitors_divide_by_their_own_scale() {
        let ms = setup();
        assert_eq!(ms[0].logical(), Rect::new(0.0, 0.0, 2560.0, 1440.0));
        assert_eq!(ms[1].logical(), Rect::new(3840.0, 0.0, 1920.0, 1080.0));
        assert_eq!(phys_point_to_logical(&ms, 300.0, 150.0), Point::new(200.0, 100.0));
        assert_eq!(phys_point_to_logical(&ms, 4000.0, 10.0), Point::new(4000.0, 10.0));
        // Off every monitor: the nearest one decides.
        assert_eq!(phys_point_to_logical(&ms, -30.0, 15.0), Point::new(-20.0, 10.0));
        assert_eq!(logical_point_to_phys(&ms, Point::new(200.0, 100.0)), (300, 150));
        assert_eq!(logical_point_to_phys(&ms, Point::new(4000.0, 10.0)), (4000, 10));
    }

    #[test]
    fn rects_use_the_dominant_monitor() {
        let ms = setup();
        let w = PhysRect::new(150, 75, 1650, 1275);
        assert_eq!(phys_rect_to_logical(&ms, &w), Rect::new(100.0, 50.0, 1000.0, 800.0));
        // Mostly on the second monitor.
        let w2 = PhysRect::new(3800, 0, 4800, 500);
        assert_eq!(scale_for_phys_rect(&ms, &w2), 1.0);
        // Round trip.
        let r = Rect::new(100.0, 50.0, 1000.0, 800.0);
        assert_eq!(logical_rect_to_phys(&ms, &r), w);
        assert_eq!(scale_for_phys_rect(&[], &w), 1.0);
    }

    #[test]
    fn device_numbers() {
        assert_eq!(display_number(r"\\.\DISPLAY1"), Some(1));
        assert_eq!(display_number("\\\\.\\DISPLAY12\0\0"), Some(12));
        assert_eq!(display_number("something"), None);
    }

    fn raw(class: &str, ex: u32) -> RawWindow {
        RawWindow { class: class.into(), ex_style: ex, visible: true, ..Default::default() }
    }

    #[test]
    fn layers() {
        assert_eq!(layer_for(&raw("Notepad", 0)), NORMAL_LAYER);
        assert_eq!(layer_for(&raw("Notepad", WS_EX_TOPMOST)), TOPMOST_LAYER);
        assert_eq!(layer_for(&raw("Palette", WS_EX_TOOLWINDOW)), UTILITY_LAYER);
        assert_eq!(layer_for(&raw("Shell_TrayWnd", WS_EX_TOPMOST | WS_EX_TOOLWINDOW)), DOCK_LAYER);
        assert_eq!(layer_for(&raw("Progman", 0)), DESKTOP_LAYER);
        assert_eq!(layer_for(&raw("#32768", WS_EX_TOPMOST)), POPUP_LAYER);
        let overlay = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT;
        assert_eq!(layer_for(&raw("Overlay", overlay)), OVERLAY_LAYER);
        // Topmost and utility windows stay inside the band `window::window_at` hit-tests.
        const {
            assert!(
                NORMAL_LAYER < UTILITY_LAYER && UTILITY_LAYER < TOPMOST_LAYER && TOPMOST_LAYER < DOCK_LAYER
            )
        };
        const { assert!(TOPMOST_LAYER <= crate::window::STATUS_LAYER) };
    }

    #[test]
    fn app_window_rule() {
        let b = Rect::new(0.0, 0.0, 10.0, 10.0);
        let mut w = raw("Notepad", 0);
        assert!(is_app_window(&w) && on_screen(&w, &b));
        w.minimized = true;
        assert!(is_app_window(&w) && !on_screen(&w, &b));
        w.minimized = false;
        w.cloaked = DWM_CLOAKED_SHELL;
        assert!(is_app_window(&w) && !on_screen(&w, &b), "other desktops still count as app windows");
        w.cloaked = DWM_CLOAKED_APP;
        assert!(!is_app_window(&w), "suspended UWP frames do not");
        assert!(!is_app_window(&raw("Palette", WS_EX_TOOLWINDOW)));
        assert!(is_app_window(&raw("Palette", WS_EX_TOOLWINDOW | WS_EX_APPWINDOW)));
        let mut dialog = raw("#32770", 0);
        dialog.owned = true;
        assert!(!is_app_window(&dialog));
        assert!(!is_app_window(&raw("Shell_TrayWnd", 0)));
        let mut hidden = raw("Notepad", 0);
        hidden.visible = false;
        assert!(!is_app_window(&hidden) && !on_screen(&hidden, &b));
        assert!(!on_screen(&raw("Notepad", 0), &Rect::default()));
    }

    #[test]
    fn app_references() {
        assert_eq!(exe_stem(r"C:\Program Files\Microsoft VS Code\Code.exe"), "Code");
        assert_eq!(exe_stem("notepad"), "notepad");
        assert_eq!(exe_stem(".hidden"), ".hidden");
        assert!(is_packaged_aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(!is_packaged_aumid("Chrome"));
        assert!(!is_packaged_aumid("Hello!"));
        assert_eq!(
            classify_win_app("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            WinAppSpec::Aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App")
        );
        assert_eq!(classify_win_app(r"shell:AppsFolder\Chrome"), WinAppSpec::Aumid("Chrome"));
        assert_eq!(classify_win_app(r"C:\Windows\notepad.exe"), WinAppSpec::Path(r"C:\Windows\notepad.exe"));
        assert_eq!(classify_win_app("%WINDIR%\\notepad.exe"), WinAppSpec::Path("%WINDIR%\\notepad.exe"));
        assert_eq!(classify_win_app(" notepad.exe "), WinAppSpec::Name("notepad.exe"));
        assert_eq!(classify_win_app("Visual Studio Code"), WinAppSpec::Name("Visual Studio Code"));
        assert_eq!(strip_exe("notepad.EXE"), "notepad");
        assert_eq!(strip_exe(".exe"), ".exe");
        assert_eq!(app_display_name(Some("Notepad"), r"C:\Windows\notepad.exe"), "Notepad");
        assert_eq!(app_display_name(Some("  "), r"C:\x\tool.exe"), "tool");
        assert_eq!(app_display_name(Some("tool.exe"), r"C:\x\tool.exe"), "tool");
        assert_eq!(app_display_name(None, r"C:\x\tool.exe"), "tool");
    }

    #[test]
    fn env_expansion() {
        let env = |k: &str| (k.eq_ignore_ascii_case("windir")).then(|| r"C:\Windows".to_string());
        assert_eq!(expand_env(r"%WINDIR%\notepad.exe", env), r"C:\Windows\notepad.exe");
        assert_eq!(expand_env("%NOPE%\\x", env), "%NOPE%\\x");
        assert_eq!(expand_env("100%", env), "100%");
        assert_eq!(expand_env("a%%b", env), "a%%b");
    }

    #[test]
    fn command_line_quoting() {
        let q = |a: &[&str]| quote_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(q(&["a", "b c"]), r#"a "b c""#);
        assert_eq!(q(&[""]), r#""""#);
        assert_eq!(q(&[r#"say "hi""#]), r#""say \"hi\"""#);
        assert_eq!(q(&[r"C:\dir with space\"]), r#""C:\dir with space\\""#);
        assert_eq!(q(&[r"C:\plain\"]), r"C:\plain\");
        assert_eq!(q(&[r#"a\"b"#]), r#""a\\\"b""#);
    }

    #[test]
    fn errors_and_integrity() {
        assert!(matches!(win32_error(5, "x"), Error::PermissionDenied(Permission::Accessibility)));
        assert!(matches!(win32_error(1400, "x"), Error::NotFound(_)));
        assert!(matches!(win32_error(1223, "x"), Error::Cancelled(_)));
        assert!(matches!(win32_error(31, "x"), Error::Platform { code: 31, .. }));
        assert_eq!(IntegrityLevel::from_rid(0x2000), IntegrityLevel::Medium);
        assert_eq!(IntegrityLevel::from_rid(0x3000), IntegrityLevel::High);
        assert_eq!(IntegrityLevel::from_rid(0x2100), IntegrityLevel::Medium);
        assert_eq!(IntegrityLevel::from_rid(0x4000), IntegrityLevel::System);
        assert_eq!(IntegrityLevel::from_rid(0x1000), IntegrityLevel::Low);
        assert!(uipi_allows(IntegrityLevel::Medium, IntegrityLevel::Medium, false));
        assert!(!uipi_allows(IntegrityLevel::Medium, IntegrityLevel::High, false));
        assert!(uipi_allows(IntegrityLevel::Medium, IntegrityLevel::High, true));
    }
}
