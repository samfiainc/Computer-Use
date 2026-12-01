//! Plain-data types shared by the whole C API, and their conversions to `cu-core` types.
//!
//! Enumerations are integer typedefs with `#define`d values rather than C enums: an
//! out-of-range value from the caller is then an ordinary `CU_ERR_INVALID_ARGUMENT`, and the
//! size of every field is fixed regardless of compiler.

use cu_core::{
    CaptureOptions, CaptureTarget, DisplayId, Modifiers, MouseButton, PixelFormat, Point, Rect, Result,
    TreeOptions, TreeTarget, WindowId,
};

use crate::error::invalid;

/// A location in global logical points (not pixels); origin top-left of the main display, y down.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct cu_point_t {
    pub x: f64,
    pub y: f64,
}

/// An axis-aligned rectangle in global logical points.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct cu_rect_t {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl From<cu_point_t> for Point {
    fn from(p: cu_point_t) -> Self {
        Point::new(p.x, p.y)
    }
}

impl From<Point> for cu_point_t {
    fn from(p: Point) -> Self {
        cu_point_t { x: p.x, y: p.y }
    }
}

impl From<cu_rect_t> for Rect {
    fn from(r: cu_rect_t) -> Self {
        Rect::new(r.x, r.y, r.width, r.height)
    }
}

impl From<Rect> for cu_rect_t {
    fn from(r: Rect) -> Self {
        cu_rect_t { x: r.x, y: r.y, width: r.width, height: r.height }
    }
}

/// A mouse button: one of the `CU_BUTTON_*` values, or 3 and up for extra buttons by index
/// (3 = back, 4 = forward on most mice; at most 255).
pub type cu_button_t = u32;
pub const CU_BUTTON_LEFT: cu_button_t = 0;
pub const CU_BUTTON_RIGHT: cu_button_t = 1;
pub const CU_BUTTON_MIDDLE: cu_button_t = 2;

pub(crate) fn button(b: cu_button_t) -> Result<MouseButton> {
    Ok(match b {
        CU_BUTTON_LEFT => MouseButton::Left,
        CU_BUTTON_RIGHT => MouseButton::Right,
        CU_BUTTON_MIDDLE => MouseButton::Middle,
        3..=255 => MouseButton::Other(b as u8),
        _ => return Err(invalid(format!("mouse button {b} is out of range (0..=255)"))),
    })
}

/// Held modifier keys: a bitwise OR of `CU_MOD_*` values (0 for none).
pub type cu_modifiers_t = u32;
pub const CU_MOD_NONE: cu_modifiers_t = 0;
pub const CU_MOD_CMD: cu_modifiers_t = 1;
pub const CU_MOD_SHIFT: cu_modifiers_t = 2;
pub const CU_MOD_ALT: cu_modifiers_t = 4;
pub const CU_MOD_CTRL: cu_modifiers_t = 8;
pub const CU_MOD_FN: cu_modifiers_t = 16;
const MOD_ALL: cu_modifiers_t = 31;

pub(crate) fn modifiers(m: cu_modifiers_t) -> Result<Modifiers> {
    if m & !MOD_ALL != 0 {
        return Err(invalid(format!("unknown modifier bits {:#x}", m & !MOD_ALL)));
    }
    Ok(Modifiers {
        cmd: m & CU_MOD_CMD != 0,
        shift: m & CU_MOD_SHIFT != 0,
        alt: m & CU_MOD_ALT != 0,
        ctrl: m & CU_MOD_CTRL != 0,
        function: m & CU_MOD_FN != 0,
    })
}

/// A point whose coordinates are finite. NaN or an infinity handed to an input driver is at
/// best a wild click, so it is refused before anything is sent.
pub(crate) fn finite_point(x: f64, y: f64) -> Result<Point> {
    if x.is_finite() && y.is_finite() {
        Ok(Point::new(x, y))
    } else {
        Err(invalid(format!("coordinates must be finite, got ({x}, {y})")))
    }
}

/// A rectangle with finite coordinates and a non-negative size.
pub(crate) fn finite_rect(r: cu_rect_t, name: &str) -> Result<Rect> {
    if [r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) && r.width >= 0.0 && r.height >= 0.0 {
        Ok(r.into())
    } else {
        Err(invalid(format!("`{name}` must have finite coordinates and a non-negative size")))
    }
}

pub(crate) fn click_count(count: u32) -> Result<u8> {
    u8::try_from(count)
        .ok()
        .filter(|c| (1..=3).contains(c))
        .ok_or_else(|| invalid(format!("click count {count} is out of range (1..=3)")))
}

/// Byte order of a frame's pixels: one of the `CU_PIXEL_FORMAT_*` values. Both are 4 bytes per pixel.
pub type cu_pixel_format_t = u32;
/// B, G, R, A — what macOS captures natively.
pub const CU_PIXEL_FORMAT_BGRA8: cu_pixel_format_t = 0;
/// R, G, B, A.
pub const CU_PIXEL_FORMAT_RGBA8: cu_pixel_format_t = 1;

pub(crate) fn pixel_format(f: cu_pixel_format_t) -> Result<PixelFormat> {
    match f {
        CU_PIXEL_FORMAT_BGRA8 => Ok(PixelFormat::Bgra8),
        CU_PIXEL_FORMAT_RGBA8 => Ok(PixelFormat::Rgba8),
        _ => Err(invalid(format!("unknown pixel format {f}"))),
    }
}

pub(crate) fn pixel_format_code(f: PixelFormat) -> cu_pixel_format_t {
    match f {
        PixelFormat::Bgra8 => CU_PIXEL_FORMAT_BGRA8,
        PixelFormat::Rgba8 => CU_PIXEL_FORMAT_RGBA8,
    }
}

/// One attached display.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct cu_display_t {
    /// Display id, usable as `cu_capture_options_t.id` with `CU_CAPTURE_DISPLAY`.
    pub id: u32,
    /// Bounds in global points.
    pub bounds: cu_rect_t,
    /// Pixels per point (2.0 on Retina).
    pub scale: f64,
    /// True for the display that holds the menu bar and the coordinate origin.
    pub is_main: bool,
}

/// What to capture: one of the `CU_CAPTURE_*` values.
pub type cu_capture_target_t = u32;
/// The main display. `id` and `region` are ignored.
pub const CU_CAPTURE_MAIN_DISPLAY: cu_capture_target_t = 0;
/// The display whose id is in `id`.
pub const CU_CAPTURE_DISPLAY: cu_capture_target_t = 1;
/// The window whose id is in `id`.
pub const CU_CAPTURE_WINDOW: cu_capture_target_t = 2;
/// The rectangle in `region` (global points).
pub const CU_CAPTURE_REGION: cu_capture_target_t = 3;

/// Options for `cu_capture`. Initialise with `cu_capture_options_init`, then change fields.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct cu_capture_options_t {
    pub target: cu_capture_target_t,
    /// Display or window id, for `CU_CAPTURE_DISPLAY` / `CU_CAPTURE_WINDOW`.
    pub id: u32,
    /// Region in global points, for `CU_CAPTURE_REGION`.
    pub region: cu_rect_t,
    /// Downscale so neither dimension exceeds this many pixels; 0 keeps native resolution.
    pub max_dimension: u32,
    /// Accept a cached frame no older than this many milliseconds; 0 forces a fresh capture.
    pub max_age_ms: u32,
    /// Draw the mouse cursor into the frame.
    pub show_cursor: bool,
}

impl cu_capture_options_t {
    pub(crate) const DEFAULT: cu_capture_options_t = cu_capture_options_t {
        target: CU_CAPTURE_MAIN_DISPLAY,
        id: 0,
        region: cu_rect_t { x: 0.0, y: 0.0, width: 0.0, height: 0.0 },
        max_dimension: 0,
        max_age_ms: 0,
        show_cursor: false,
    };

    pub(crate) fn to_core(self) -> Result<CaptureOptions> {
        let target = match self.target {
            CU_CAPTURE_MAIN_DISPLAY => CaptureTarget::MainDisplay,
            CU_CAPTURE_DISPLAY => CaptureTarget::Display(DisplayId(self.id)),
            CU_CAPTURE_WINDOW => CaptureTarget::Window(WindowId(self.id)),
            CU_CAPTURE_REGION => CaptureTarget::Region(finite_rect(self.region, "region")?),
            other => return Err(invalid(format!("unknown capture target {other}"))),
        };
        Ok(CaptureOptions {
            target,
            max_dimension: (self.max_dimension != 0).then_some(self.max_dimension),
            show_cursor: self.show_cursor,
            max_age_ms: self.max_age_ms,
        })
    }
}

/// Which accessibility tree to read: one of the `CU_TREE_*` values.
pub type cu_tree_target_t = u32;
/// The frontmost application.
pub const CU_TREE_FOCUSED_APP: cu_tree_target_t = 0;
/// The application whose process id is in `pid`.
pub const CU_TREE_APP: cu_tree_target_t = 1;
/// The window whose id is in `window_id`.
pub const CU_TREE_WINDOW: cu_tree_target_t = 2;

/// Options for `cu_tree_capture`. Initialise with `cu_tree_options_init`, then change fields.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct cu_tree_options_t {
    pub target: cu_tree_target_t,
    /// Process id, for `CU_TREE_APP`.
    pub pid: i32,
    /// Window id, for `CU_TREE_WINDOW`.
    pub window_id: u32,
    /// Stop descending below this depth; 0 means no limit.
    pub max_depth: u32,
    /// Stop after this many elements; 0 means no limit.
    pub max_nodes: u32,
    /// Give up and return a partial tree after this long; 0 means no limit.
    pub timeout_ms: u32,
    /// Skip elements entirely outside their window or the screen (default true).
    pub visible_only: bool,
}

impl cu_tree_options_t {
    pub(crate) const DEFAULT: cu_tree_options_t = cu_tree_options_t {
        target: CU_TREE_FOCUSED_APP,
        pid: 0,
        window_id: 0,
        max_depth: 0,
        max_nodes: 0,
        timeout_ms: 0,
        visible_only: true,
    };

    pub(crate) fn to_core(self) -> Result<TreeOptions> {
        let target = match self.target {
            CU_TREE_FOCUSED_APP => TreeTarget::FocusedApp,
            CU_TREE_APP => TreeTarget::App(self.pid),
            CU_TREE_WINDOW => TreeTarget::Window(WindowId(self.window_id)),
            other => return Err(invalid(format!("unknown tree target {other}"))),
        };
        Ok(TreeOptions {
            target,
            max_depth: (self.max_depth != 0).then_some(self.max_depth),
            max_nodes: (self.max_nodes != 0).then_some(self.max_nodes),
            visible_only: self.visible_only,
            timeout_ms: self.timeout_ms,
        })
    }
}

// Caller-filled option structs are read through byte-for-byte mirrors whose `bool` fields are
// `u8`. A Rust `bool` holding anything but 0 or 1 is undefined behaviour, and a C caller can
// easily hand one over: a struct declared without `cu_*_options_init` and only partly filled,
// or a binding that writes an int into the flag byte. Read as `u8`, any non-zero byte is true.

#[repr(C)]
#[derive(Clone, Copy)]
struct RawCaptureOptions {
    target: cu_capture_target_t,
    id: u32,
    region: cu_rect_t,
    max_dimension: u32,
    max_age_ms: u32,
    show_cursor: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawTreeOptions {
    target: cu_tree_target_t,
    pid: i32,
    window_id: u32,
    max_depth: u32,
    max_nodes: u32,
    timeout_ms: u32,
    visible_only: u8,
}

macro_rules! same_layout {
    ($public:ty, $raw:ty, $($field:ident),+) => {
        const _: () = {
            assert!(size_of::<$public>() == size_of::<$raw>());
            assert!(align_of::<$public>() == align_of::<$raw>());
            $(assert!(std::mem::offset_of!($public, $field) == std::mem::offset_of!($raw, $field));)+
        };
    };
}
same_layout!(
    cu_capture_options_t,
    RawCaptureOptions,
    target,
    id,
    region,
    max_dimension,
    max_age_ms,
    show_cursor
);
same_layout!(
    cu_tree_options_t,
    RawTreeOptions,
    target,
    pid,
    window_id,
    max_depth,
    max_nodes,
    timeout_ms,
    visible_only
);

/// Read caller-provided capture options; NULL is `None`.
///
/// # Safety
/// `ptr` must be NULL or valid for reading one `cu_capture_options_t` (any flag byte value).
pub(crate) unsafe fn read_capture_options(ptr: *const cu_capture_options_t) -> Option<cu_capture_options_t> {
    // SAFETY: per the contract the pointer is NULL or readable for one struct; the mirror has
    // the same layout (checked above) and every bit pattern of each of its fields is valid.
    let raw = unsafe { ptr.cast::<RawCaptureOptions>().as_ref() }?;
    Some(cu_capture_options_t {
        target: raw.target,
        id: raw.id,
        region: raw.region,
        max_dimension: raw.max_dimension,
        max_age_ms: raw.max_age_ms,
        show_cursor: raw.show_cursor != 0,
    })
}

/// Read caller-provided tree options; NULL is `None`.
///
/// # Safety
/// `ptr` must be NULL or valid for reading one `cu_tree_options_t` (any flag byte value).
pub(crate) unsafe fn read_tree_options(ptr: *const cu_tree_options_t) -> Option<cu_tree_options_t> {
    // SAFETY: as for `read_capture_options`.
    let raw = unsafe { ptr.cast::<RawTreeOptions>().as_ref() }?;
    Some(cu_tree_options_t {
        target: raw.target,
        pid: raw.pid,
        window_id: raw.window_id,
        max_depth: raw.max_depth,
        max_nodes: raw.max_nodes,
        timeout_ms: raw.timeout_ms,
        visible_only: raw.visible_only != 0,
    })
}

/// Set `options` to the defaults: main display, native resolution, fresh capture, no cursor.
///
/// Thread-safe. NULL is ignored.
#[no_mangle]
pub unsafe extern "C" fn cu_capture_options_init(options: *mut cu_capture_options_t) {
    if !options.is_null() {
        // SAFETY: non-null; the caller provides storage for one struct.
        unsafe { options.write(cu_capture_options_t::DEFAULT) };
    }
}

/// Set `options` to the defaults: frontmost app, no depth/node/time limits, visible elements only.
///
/// Thread-safe. NULL is ignored.
#[no_mangle]
pub unsafe extern "C" fn cu_tree_options_init(options: *mut cu_tree_options_t) {
    if !options.is_null() {
        // SAFETY: non-null; the caller provides storage for one struct.
        unsafe { options.write(cu_tree_options_t::DEFAULT) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_core() {
        assert_eq!(cu_capture_options_t::DEFAULT.to_core().unwrap(), CaptureOptions::default());
        assert_eq!(cu_tree_options_t::DEFAULT.to_core().unwrap(), TreeOptions::default());
    }

    #[test]
    fn enums_reject_unknown_values() {
        assert_eq!(button(4).unwrap(), MouseButton::Other(4));
        assert!(button(256).is_err());
        assert!(modifiers(32).is_err());
        assert_eq!(
            modifiers(CU_MOD_CMD | CU_MOD_FN).unwrap(),
            Modifiers { cmd: true, function: true, ..Modifiers::NONE }
        );
        assert!(click_count(0).is_err() && click_count(4).is_err());
        assert!(pixel_format(2).is_err());
        assert!(cu_capture_options_t { target: 9, ..cu_capture_options_t::DEFAULT }.to_core().is_err());
        assert!(cu_tree_options_t { target: 9, ..cu_tree_options_t::DEFAULT }.to_core().is_err());
    }

    #[test]
    fn option_flags_accept_any_non_zero_byte() {
        let capture = RawCaptureOptions {
            target: CU_CAPTURE_DISPLAY,
            id: 7,
            region: cu_rect_t { x: 1.0, y: 2.0, width: 3.0, height: 4.0 },
            max_dimension: 640,
            max_age_ms: 50,
            show_cursor: 2,
        };
        let tree = RawTreeOptions {
            target: CU_TREE_APP,
            pid: 42,
            window_id: 3,
            max_depth: 4,
            max_nodes: 5,
            timeout_ms: 6,
            visible_only: 0xff,
        };
        // SAFETY: each mirror has the public struct's layout and lives for the call.
        let (capture, tree) = unsafe {
            (
                read_capture_options((&raw const capture).cast()).unwrap(),
                read_tree_options((&raw const tree).cast()).unwrap(),
            )
        };
        assert_eq!(
            capture,
            cu_capture_options_t {
                target: CU_CAPTURE_DISPLAY,
                id: 7,
                region: cu_rect_t { x: 1.0, y: 2.0, width: 3.0, height: 4.0 },
                max_dimension: 640,
                max_age_ms: 50,
                show_cursor: true,
            }
        );
        assert_eq!(
            tree,
            cu_tree_options_t {
                target: CU_TREE_APP,
                pid: 42,
                window_id: 3,
                max_depth: 4,
                max_nodes: 5,
                timeout_ms: 6,
                visible_only: true,
            }
        );
        // SAFETY: NULL is allowed.
        unsafe {
            assert!(read_capture_options(std::ptr::null()).is_none());
            assert!(read_tree_options(std::ptr::null()).is_none());
        }
    }

    #[test]
    fn non_finite_geometry_is_rejected() {
        assert!(finite_point(1.0, 2.0).is_ok());
        assert!(finite_point(f64::NAN, 2.0).is_err() && finite_point(1.0, f64::INFINITY).is_err());
        let bad = cu_rect_t { x: 0.0, y: 0.0, width: f64::NAN, height: 1.0 };
        assert!(finite_rect(bad, "r").is_err());
        assert!(finite_rect(cu_rect_t { x: 0.0, y: 0.0, width: -1.0, height: 1.0 }, "r").is_err());
        let region =
            cu_capture_options_t { target: CU_CAPTURE_REGION, region: bad, ..cu_capture_options_t::DEFAULT };
        assert!(region.to_core().is_err());
        // The region is only read for region captures.
        assert!(cu_capture_options_t { region: bad, ..cu_capture_options_t::DEFAULT }.to_core().is_ok());
    }
}
