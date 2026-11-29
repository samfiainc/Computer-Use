//! CoreGraphics: window list and display list.

use cu_core::{DisplayId, DisplayInfo, Error, Rect, Result, WindowId, WindowInfo};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, CGRect};
use objc2_core_graphics::{
    kCGWindowAlpha, kCGWindowBounds, kCGWindowIsOnscreen, kCGWindowLayer, kCGWindowMemoryUsage,
    kCGWindowName, kCGWindowNumber, kCGWindowOwnerName, kCGWindowOwnerPID, kCGWindowSharingState,
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMirrorsDisplay, CGDisplayMode,
    CGError, CGGetActiveDisplayList, CGGetOnlineDisplayList, CGMainDisplayID,
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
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
    display_ids()
        .unwrap_or_default()
        .iter()
        .map(|&id| {
            let b = CGDisplayBounds(id);
            Rect::new(b.origin.x, b.origin.y, b.size.width, b.size.height)
        })
        .collect()
}

const MAX_DISPLAYS: usize = 32;

/// The displays to report. `CGGetActiveDisplayList` lists only *drawable* displays and reports
/// success with **zero** of them while every display is asleep (display sleep, usually with the
/// lock screen), although the desktop geometry still exists. So an empty (or failed) active list
/// falls back to the online list without hardware-mirror secondaries, then to the main display,
/// and only errors when CoreGraphics knows of no display at all.
fn display_ids() -> Result<Vec<CGDirectDisplayID>> {
    let main = CGMainDisplayID();
    let b = CGDisplayBounds(main);
    let main = (main != 0 && b.size.width > 0.0 && b.size.height > 0.0).then_some(main);
    choose_display_ids(
        list_display_ids(CGGetActiveDisplayList, "CGGetActiveDisplayList"),
        || list_display_ids(CGGetOnlineDisplayList, "CGGetOnlineDisplayList"),
        |id| CGDisplayMirrorsDisplay(id),
        main,
    )
}

type DisplayListFn = unsafe extern "C-unwind" fn(u32, *mut CGDirectDisplayID, *mut u32) -> CGError;

fn list_display_ids(list: DisplayListFn, name: &str) -> Result<Vec<CGDirectDisplayID>> {
    let mut ids = [0 as CGDirectDisplayID; MAX_DISPLAYS];
    let mut count = 0u32;
    // SAFETY: `ids` has room for MAX_DISPLAYS entries and `count` is a valid out-pointer; both
    // display-list functions write at most `max_displays` ids.
    let err = unsafe { list(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &mut count) };
    if err.0 != 0 {
        return Err(Error::platform(err.0, format!("{name} failed")));
    }
    Ok(ids[..(count as usize).min(MAX_DISPLAYS)].to_vec())
}

/// The fallback order of [`display_ids`], separated from CoreGraphics so it can be tested.
/// `mirrors(id)` is the display `id` mirrors in hardware, or 0.
fn choose_display_ids(
    active: Result<Vec<CGDirectDisplayID>>,
    online: impl FnOnce() -> Result<Vec<CGDirectDisplayID>>,
    mirrors: impl Fn(CGDirectDisplayID) -> CGDirectDisplayID,
    main: Option<CGDirectDisplayID>,
) -> Result<Vec<CGDirectDisplayID>> {
    let active_error = match active {
        Ok(ids) if !ids.is_empty() => return Ok(ids),
        Ok(_) => None,
        Err(e) => Some(e),
    };
    if let Ok(ids) = online() {
        let ids: Vec<_> = ids.into_iter().filter(|&id| mirrors(id) == 0).collect();
        if !ids.is_empty() {
            return Ok(ids);
        }
    }
    if let Some(main) = main {
        return Ok(vec![main]);
    }
    Err(active_error.unwrap_or_else(|| {
        Error::NotFound(
            "no displays: CoreGraphics reports no active or online display (headless session?)".into(),
        )
    }))
}

/// Displays (see [`display_ids`]; never an empty `Ok`), main display first, with bounds in global points and backing scale.
pub fn displays() -> Result<Vec<DisplayInfo>> {
    let ids = display_ids()?;
    let main = CGMainDisplayID();
    let mut out: Vec<DisplayInfo> = ids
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_displays_are_preferred() {
        let online = || -> Result<Vec<u32>> { panic!("online list consulted although displays are active") };
        assert_eq!(choose_display_ids(Ok(vec![1, 3]), online, |_| 0, Some(1)).unwrap(), vec![1, 3]);
    }

    #[test]
    fn asleep_displays_fall_back_to_online_then_main_then_error() {
        // Display sleep / locked screen: the active list succeeds with zero displays.
        let ids = choose_display_ids(Ok(vec![]), || Ok(vec![1, 3, 4]), |id| u32::from(id == 4), Some(1));
        assert_eq!(ids.unwrap(), vec![1, 3], "hardware-mirror secondaries are left out");
        let none = || -> Result<Vec<u32>> { Ok(vec![]) };
        assert_eq!(choose_display_ids(Ok(vec![]), none, |_| 0, Some(7)).unwrap(), vec![7]);
        assert!(matches!(choose_display_ids(Ok(vec![]), none, |_| 0, None), Err(Error::NotFound(_))));
        let failed = Err(Error::platform(1001, "CGGetActiveDisplayList failed"));
        assert!(matches!(
            choose_display_ids(failed, none, |_| 0, None),
            Err(Error::Platform { code: 1001, .. })
        ));
    }

    #[test]
    fn displays_are_never_an_empty_ok() {
        match displays() {
            Ok(d) => {
                assert!(!d.is_empty());
                assert!(d[0].is_main, "main display first: {d:?}");
                assert_eq!(d.len(), display_bounds_uncached().len());
            }
            Err(Error::NotFound(why)) => eprintln!("skipped: {why}"),
            Err(e) => panic!("{e}"),
        }
    }
}
