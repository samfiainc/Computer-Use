//! Display enumeration through CoreGraphics (no permission needed).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once, PoisonError};

use cu_core::{DisplayId, DisplayInfo, Error, Rect, Result};
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayChangeSummaryFlags, CGDisplayCopyDisplayMode,
    CGDisplayIsBuiltin, CGDisplayMode, CGDisplayRegisterReconfigurationCallback, CGError,
    CGGetActiveDisplayList, CGMainDisplayID,
};
use objc2_foundation::{ns_string, NSNumber};

const MAX_DISPLAYS: usize = 32;

/// Bumped whenever CoreGraphics reports a finished display reconfiguration. Only advances in
/// processes that run a main run loop; callers must also re-query on a timer.
static GENERATION: AtomicU64 = AtomicU64::new(0);

unsafe extern "C-unwind" fn reconfigured(
    _display: CGDirectDisplayID,
    flags: CGDisplayChangeSummaryFlags,
    _user_info: *mut std::ffi::c_void,
) {
    if !flags.contains(CGDisplayChangeSummaryFlags::BeginConfigurationFlag) {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

/// The current display-configuration generation; registers the change callback on first use.
pub(crate) fn generation() -> u64 {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        // SAFETY: the callback is a static function that only touches an atomic, and it is
        // never unregistered.
        unsafe { CGDisplayRegisterReconfigurationCallback(Some(reconfigured), std::ptr::null_mut()) };
    });
    GENERATION.load(Ordering::Relaxed)
}

/// Active displays with bounds in global points (origin top-left of the main display).
pub(crate) fn query() -> Result<Vec<DisplayInfo>> {
    let mut ids = [0 as CGDirectDisplayID; MAX_DISPLAYS];
    let mut count = 0u32;
    // SAFETY: `ids` has room for MAX_DISPLAYS entries and `count` is a valid out-pointer.
    let status = unsafe { CGGetActiveDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &mut count) };
    if status != CGError::Success {
        return Err(Error::platform(status.0, "CGGetActiveDisplayList failed"));
    }
    let ids = &ids[..(count as usize).min(MAX_DISPLAYS)];
    let main = CGMainDisplayID();
    let names = names(ids);
    Ok(ids
        .iter()
        .map(|&id| {
            let bounds = CGDisplayBounds(id);
            let bounds = Rect::new(bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height);
            DisplayInfo {
                id: DisplayId(id),
                bounds,
                scale: scale(id),
                is_main: id == main,
                name: Some(names.get(&id).cloned().unwrap_or_else(|| fallback_name(id))),
            }
        })
        .collect())
}

/// Pixels per point of the display's current mode.
fn scale(id: CGDirectDisplayID) -> f64 {
    let Some(mode) = CGDisplayCopyDisplayMode(id) else {
        return 1.0;
    };
    let points = CGDisplayMode::width(Some(&mode));
    let pixels = CGDisplayMode::pixel_width(Some(&mode));
    if points == 0 || pixels == 0 {
        1.0
    } else {
        pixels as f64 / points as f64
    }
}

fn fallback_name(id: CGDirectDisplayID) -> String {
    if CGDisplayIsBuiltin(id) {
        "Built-in Display".to_owned()
    } else {
        format!("Display {id}")
    }
}

/// Human-readable display names from AppKit, cached until the set of displays changes.
fn names(ids: &[CGDirectDisplayID]) -> HashMap<CGDirectDisplayID, String> {
    type Names = HashMap<CGDirectDisplayID, String>;
    static CACHE: Mutex<Option<(Vec<CGDirectDisplayID>, Names)>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    match &*cache {
        Some((known, names)) if known == ids => names.clone(),
        _ => {
            let names = screen_names();
            *cache = Some((ids.to_vec(), names.clone()));
            names
        }
    }
}

fn screen_names() -> HashMap<CGDirectDisplayID, String> {
    // SAFETY: `NSScreen.screens`, `deviceDescription` and `localizedName` only read immutable
    // snapshots of window-server state and do not require the main thread in practice; the
    // marker exists because the binding types NSScreen as main-thread-only. Nothing obtained
    // here outlives this function except owned Rust strings.
    let mtm = unsafe { MainThreadMarker::new_unchecked() };
    let mut names = HashMap::new();
    for screen in NSScreen::screens(mtm).iter() {
        let description = screen.deviceDescription();
        let Some(number) = description.objectForKey(ns_string!("NSScreenNumber")) else {
            continue;
        };
        let Some(number) = number.downcast_ref::<NSNumber>() else {
            continue;
        };
        names.insert(number.unsignedIntValue(), screen.localizedName().to_string());
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_at_least_a_main_display_when_a_session_exists() {
        let displays = query().expect("display query");
        if displays.is_empty() {
            eprintln!("skipped: no active displays (headless session)");
            return;
        }
        assert_eq!(displays.iter().filter(|d| d.is_main).count(), 1);
        let main = displays.iter().find(|d| d.is_main).unwrap();
        assert_eq!((main.bounds.x, main.bounds.y), (0.0, 0.0), "main display defines the origin");
        for d in &displays {
            assert!(d.bounds.width > 0.0 && d.bounds.height > 0.0, "{d:?}");
            assert!((0.5..=4.0).contains(&d.scale), "{d:?}");
            assert!(d.name.as_deref().is_some_and(|n| !n.is_empty()), "{d:?}");
        }
        let mut ids: Vec<_> = displays.iter().map(|d| d.id).collect();
        ids.dedup();
        assert_eq!(ids.len(), displays.len());
        // Stable across calls.
        assert_eq!(query().unwrap(), displays);
        eprintln!("displays: {displays:?}");
    }

    #[test]
    fn generation_is_readable() {
        assert_eq!(generation(), generation());
    }
}
