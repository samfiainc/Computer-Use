//! CoreGraphics: window list and display list.

use cu_core::{DisplayId, DisplayInfo, Error, Rect, Result, WindowId, WindowInfo};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGRect};
use objc2_core_graphics::{
    kCGWindowAlpha, kCGWindowBounds, kCGWindowIsOnscreen, kCGWindowLayer, kCGWindowMemoryUsage,
    kCGWindowName, kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID, kCGWindowSharingState,
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode, CGGetActiveDisplayList,
    CGMainDisplayID, CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
};

use crate::window::{
    parse_details, parse_window, DetailKey, WindowDetails, WindowDict, WindowKey, WindowQuery,
};

/// A borrowed CG window description dictionary.
struct CgDict<'a>(&'a CFDictionary<CFString, CFType>);

impl CgDict<'_> {
    #[inline]
    fn get(&self, key: WindowKey) -> Option<&CFType> {
        // SAFETY: the kCGWindow* statics are valid CFStrings exported by CoreGraphics.
        let k: &CFString = unsafe {
            match key {
                WindowKey::Number => kCGWindowNumber,
                WindowKey::OwnerPid => kCGWindowOwnerPID,
                WindowKey::OwnerName => kCGWindowOwnerName,
                WindowKey::Name => kCGWindowName,
                WindowKey::Layer => kCGWindowLayer,
                WindowKey::IsOnscreen => kCGWindowIsOnscreen,
                WindowKey::Alpha => kCGWindowAlpha,
            }
        };
        // SAFETY: the dictionary is an immutable copy owned by our caller's CFArray, so it is
        // not mutated while the reference lives.
        unsafe { self.0.get_unchecked(k) }
    }
}

impl WindowDict for CgDict<'_> {
    #[inline]
    fn number(&self, key: WindowKey) -> Option<f64> {
        self.get(key)?.downcast_ref::<CFNumber>()?.as_f64()
    }

    #[inline]
    fn string(&self, key: WindowKey) -> Option<String> {
        Some(self.get(key)?.downcast_ref::<CFString>()?.to_string())
    }

    #[inline]
    fn boolean(&self, key: WindowKey) -> Option<bool> {
        let v = self.get(key)?;
        if let Some(b) = v.downcast_ref::<CFBoolean>() {
            return Some(b.as_bool());
        }
        v.downcast_ref::<CFNumber>()?.as_i64().map(|n| n != 0)
    }

    #[inline]
    fn detail(&self, key: DetailKey) -> Option<f64> {
        // SAFETY: the kCGWindow* statics are valid CFStrings exported by CoreGraphics.
        let k: &CFString = unsafe {
            match key {
                DetailKey::SharingState => kCGWindowSharingState,
                DetailKey::MemoryUsage => kCGWindowMemoryUsage,
            }
        };
        // SAFETY: immutable dictionary (see `get`).
        unsafe { self.0.get_unchecked(k) }?.downcast_ref::<CFNumber>()?.as_f64()
    }

    #[inline]
    fn bounds(&self) -> Option<Rect> {
        // SAFETY: static CFString key; immutable dictionary (see `get`).
        let v = unsafe { self.0.get_unchecked(kCGWindowBounds) }?;
        let dict = v.downcast_ref::<CFDictionary>()?;
        let mut r = CGRect::default();
        // SAFETY: `dict` is a valid CFDictionary and `r` a valid out-pointer.
        let ok = unsafe { CGRectMakeWithDictionaryRepresentation(Some(dict), &mut r) };
        ok.then(|| Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height))
    }
}

fn copy_window_info(
    option: CGWindowListOption,
    relative_to: u32,
) -> Option<CFRetained<objc2_core_foundation::CFArray>> {
    CGWindowListCopyWindowInfo(option, relative_to)
}

/// Windows matching `query`, front to back.
pub fn windows(query: &WindowQuery) -> Result<Vec<WindowInfo>> {
    let mut option = CGWindowListOption::OptionAll;
    if query.on_screen_only {
        option |= CGWindowListOption::OptionOnScreenOnly;
    }
    if query.exclude_desktop {
        option |= CGWindowListOption::ExcludeDesktopElements;
    }
    let array = copy_window_info(option, 0)
        .ok_or_else(|| Error::platform(-1, "CGWindowListCopyWindowInfo returned NULL"))?;
    // SAFETY: CGWindowListCopyWindowInfo returns an array of CFDictionary<CFString, CFType>.
    let array = unsafe { array.cast_unchecked::<CFDictionary<CFString, CFType>>() };
    let n = array.len();
    let mut out = Vec::with_capacity(if query.pid.is_some() { 8 } else { n });
    for i in 0..n {
        // SAFETY: `i < len`, and the array is an immutable copy we own.
        let dict = unsafe { array.get_unchecked(i as isize) };
        if let Some(w) = parse_window(&CgDict(dict), query) {
            out.push(w);
        }
    }
    Ok(out)
}

/// Every window the OS lists for these two OS-side options, with details, front to back and
/// unfiltered (no pid / layer / alpha / size filter). `bundle_id` is left for the caller.
pub fn details(on_screen_only: bool, exclude_desktop: bool) -> Result<Vec<WindowDetails>> {
    let query = WindowQuery { on_screen_only, exclude_desktop, ..WindowQuery::all() };
    let mut option = CGWindowListOption::OptionAll;
    if on_screen_only {
        option |= CGWindowListOption::OptionOnScreenOnly;
    }
    if exclude_desktop {
        option |= CGWindowListOption::ExcludeDesktopElements;
    }
    let array = copy_window_info(option, 0)
        .ok_or_else(|| Error::platform(-1, "CGWindowListCopyWindowInfo returned NULL"))?;
    // SAFETY: CGWindowListCopyWindowInfo returns an array of CFDictionary<CFString, CFType>.
    let array = unsafe { array.cast_unchecked::<CFDictionary<CFString, CFType>>() };
    let n = array.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        // SAFETY: `i < len`, and the array is an immutable copy we own.
        let dict = unsafe { array.get_unchecked(i as isize) };
        if let Some(w) = parse_details(&CgDict(dict), &query) {
            out.push(w);
        }
    }
    Ok(out)
}

/// One window by id, whether or not it is on screen.
pub fn window(id: WindowId) -> Result<WindowInfo> {
    let not_found = || Error::NotFound(format!("window {}", id.0));
    let array = copy_window_info(CGWindowListOption::OptionIncludingWindow, id.0).ok_or_else(not_found)?;
    // SAFETY: as in `windows`.
    let array = unsafe { array.cast_unchecked::<CFDictionary<CFString, CFType>>() };
    let query = WindowQuery::all();
    (0..array.len())
        // SAFETY: index in bounds; immutable array.
        .filter_map(|i| parse_window(&CgDict(unsafe { array.get_unchecked(i as isize) }), &query))
        .find(|w| w.id == id)
        .ok_or_else(not_found)
}

/// Whether `pid` owns at least one on-screen window (any layer). Cheap enough to poll.
pub fn pid_has_window(pid: cu_core::Pid) -> bool {
    let q = WindowQuery { pid: Some(pid), include_transparent: false, ..WindowQuery::default() };
    windows(&q).map(|w| !w.is_empty()).unwrap_or(false)
}

/// The owner of the frontmost normal-layer, visible window — a heuristic stand-in for "the
/// frontmost app" (wrong when that app has no windows or a floating window from another app
/// sits on top).
pub fn front_window_owner() -> Option<cu_core::Pid> {
    let ws = windows(&WindowQuery::app_windows()).ok()?;
    ws.iter().find(|w| w.app_name != crate::window::WINDOW_SERVER_OWNER).map(|w| w.pid)
}

/// How long [`display_bounds`] reuses its answer (the display list query costs ~0.1–0.3 ms).
const DISPLAY_TTL: std::time::Duration = std::time::Duration::from_millis(500);

/// Bounds of the active displays in global points, cached for 500 ms.
pub fn display_bounds() -> Vec<Rect> {
    use std::sync::Mutex;
    use std::time::Instant;
    static CACHE: Mutex<Option<(Instant, Vec<Rect>)>> = Mutex::new(None);
    if let Ok(c) = CACHE.lock() {
        if let Some((_, b)) = c.as_ref().filter(|(at, _)| at.elapsed() < DISPLAY_TTL) {
            return b.clone();
        }
    }
    let b = display_bounds_uncached();
    if let Ok(mut c) = CACHE.lock() {
        *c = Some((Instant::now(), b.clone()));
    }
    b
}

fn display_bounds_uncached() -> Vec<Rect> {
    const MAX: usize = 32;
    let mut ids = [0 as CGDirectDisplayID; MAX];
    let mut count = 0u32;
    // SAFETY: `ids` has room for MAX entries and `count` is a valid out-pointer.
    let err = unsafe { CGGetActiveDisplayList(MAX as u32, ids.as_mut_ptr(), &mut count) };
    if err.0 != 0 {
        return Vec::new();
    }
    ids[..count as usize]
        .iter()
        .map(|&id| {
            let b = CGDisplayBounds(id);
            Rect::new(b.origin.x, b.origin.y, b.size.width, b.size.height)
        })
        .collect()
}

/// Active displays, main display first, with bounds in global points and backing scale.
pub fn displays() -> Result<Vec<DisplayInfo>> {
    const MAX: usize = 32;
    let mut ids = [0 as CGDirectDisplayID; MAX];
    let mut count = 0u32;
    // SAFETY: `ids` has room for MAX entries and `count` is a valid out-pointer.
    let err = unsafe { CGGetActiveDisplayList(MAX as u32, ids.as_mut_ptr(), &mut count) };
    if err.0 != 0 {
        return Err(Error::platform(err.0, "CGGetActiveDisplayList failed"));
    }
    let main = CGMainDisplayID();
    let mut out: Vec<DisplayInfo> = ids[..count as usize]
        .iter()
        .map(|&id| {
            let b = CGDisplayBounds(id);
            let mode = CGDisplayCopyDisplayMode(id);
            let points = CGDisplayMode::width(mode.as_deref());
            let pixels = CGDisplayMode::pixel_width(mode.as_deref());
            let scale = if points > 0 && pixels > 0 { pixels as f64 / points as f64 } else { 1.0 };
            DisplayInfo {
                id: DisplayId(id),
                bounds: Rect::new(b.origin.x, b.origin.y, b.size.width, b.size.height),
                scale,
                is_main: id == main,
                name: None,
            }
        })
        .collect();
    out.sort_by_key(|d| !d.is_main);
    Ok(out)
}
