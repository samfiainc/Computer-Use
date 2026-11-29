//! Display enumeration through CoreGraphics (no permission needed).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, Once, PoisonError, Weak};
use std::time::{Duration, Instant};

use cu_core::{DisplayId, DisplayInfo, Error, Rect, Result};
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayChangeSummaryFlags, CGDisplayCopyDisplayMode,
    CGDisplayIsBuiltin, CGDisplayMirrorsDisplay, CGDisplayMode, CGDisplayRegisterReconfigurationCallback,
    CGError, CGGetActiveDisplayList, CGGetOnlineDisplayList, CGMainDisplayID,
};
use objc2_foundation::{ns_string, NSNumber};

use super::main_thread;

const MAX_DISPLAYS: usize = 32;

/// Bumped whenever CoreGraphics reports a finished display reconfiguration. Only advances in
/// processes that run a main run loop; callers must also re-query on a timer.
static GENERATION: AtomicU64 = AtomicU64::new(0);

type Listener = Weak<dyn Fn() + Send + Sync>;

/// Called (on the main thread) after every finished reconfiguration.
static LISTENERS: Mutex<Vec<Listener>> = Mutex::new(Vec::new());

/// Have `listener` called after every display reconfiguration CoreGraphics reports, for as long
/// as it is alive. Like [`generation`], this only ever fires in processes whose main thread
/// runs a run loop.
pub(crate) fn add_listener(listener: Listener) {
    generation(); // registers the CoreGraphics callback
    let mut listeners = LISTENERS.lock().unwrap_or_else(PoisonError::into_inner);
    listeners.retain(|l| l.strong_count() > 0);
    listeners.push(listener);
}

fn notify_listeners() {
    // Call outside the lock: a listener may drop the last reference to another one.
    let alive: Vec<_> = {
        let mut listeners = LISTENERS.lock().unwrap_or_else(PoisonError::into_inner);
        listeners.retain(|l| l.strong_count() > 0);
        listeners.iter().filter_map(Weak::upgrade).collect()
    };
    for listener in alive {
        listener();
    }
}

unsafe extern "C-unwind" fn reconfigured(
    _display: CGDirectDisplayID,
    flags: CGDisplayChangeSummaryFlags,
    _user_info: *mut std::ffi::c_void,
) {
    if !flags.contains(CGDisplayChangeSummaryFlags::BeginConfigurationFlag) {
        GENERATION.fetch_add(1, Ordering::Relaxed);
        // A panic must not unwind into CoreGraphics.
        let _ = std::panic::catch_unwind(notify_listeners);
    }
}

/// The current display-configuration generation; registers the change callback on first use.
pub(crate) fn generation() -> u64 {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| {
        // SAFETY: the callback is a static `extern "C-unwind"` function with the declared
        // signature that ignores `user_info` (null here, so nothing can dangle); it bumps an atomic
        // and runs the listeners inside `catch_unwind`, so no panic reaches CoreGraphics. It is
        // never unregistered, which is fine for a static function.
        unsafe { CGDisplayRegisterReconfigurationCallback(Some(reconfigured), std::ptr::null_mut()) };
    });
    GENERATION.load(Ordering::Relaxed)
}

/// Displays with bounds in global points (origin top-left of the main display). Never an empty
/// `Ok`: see [`display_ids`].
pub(crate) fn query() -> Result<Vec<DisplayInfo>> {
    let ids = display_ids()?;
    let ids = &ids[..];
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

/// The displays to report.
///
/// `CGGetActiveDisplayList` only lists *drawable* displays, and a display that is asleep (lid
/// closed, display sleep, and with it usually the lock screen) is not drawable: it then reports
/// success with **zero** displays even though the desktop geometry still exists. So when the
/// active list is empty (or fails) this falls back to the online list without hardware-mirror
/// secondaries, which still carries the real bounds and modes, then to the main display id, and
/// only errors when CoreGraphics knows of no display at all (a headless session).
fn display_ids() -> Result<Vec<CGDirectDisplayID>> {
    choose_ids(
        list_ids(CGGetActiveDisplayList, "CGGetActiveDisplayList"),
        || list_ids(CGGetOnlineDisplayList, "CGGetOnlineDisplayList"),
        |id| CGDisplayMirrorsDisplay(id),
        main_display(),
    )
}

type ListFn = unsafe extern "C-unwind" fn(u32, *mut CGDirectDisplayID, *mut u32) -> CGError;

fn list_ids(list: ListFn, name: &str) -> Result<Vec<CGDirectDisplayID>> {
    let mut ids = [0 as CGDirectDisplayID; MAX_DISPLAYS];
    let mut count = 0u32;
    // SAFETY: `ids` has room for MAX_DISPLAYS entries and `count` is a valid out-pointer; both
    // display-list functions write at most `max_displays` ids.
    let status = unsafe { list(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &mut count) };
    if status != CGError::Success {
        return Err(Error::platform(status.0, format!("{name} failed")));
    }
    Ok(ids[..(count as usize).min(MAX_DISPLAYS)].to_vec())
}

/// The main display, when CoreGraphics reports one with a usable size.
fn main_display() -> Option<CGDirectDisplayID> {
    let id = CGMainDisplayID();
    let bounds = CGDisplayBounds(id);
    (id != 0 && bounds.size.width > 0.0 && bounds.size.height > 0.0).then_some(id)
}

/// The fallback order of [`display_ids`], separated from CoreGraphics so it can be tested.
/// `mirrors(id)` is the display `id` mirrors in hardware, or 0.
fn choose_ids(
    active: Result<Vec<CGDirectDisplayID>>,
    online: impl FnOnce() -> Result<Vec<CGDirectDisplayID>>,
    mirrors: impl Fn(CGDirectDisplayID) -> CGDirectDisplayID,
    main: Option<CGDirectDisplayID>,
) -> Result<Vec<CGDirectDisplayID>> {
    let active_error = match active {
        Ok(ids) if !ids.is_empty() => return Ok(ids),
        Ok(_) => None,
        Err(error) => Some(error),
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

/// Time between refreshes of the display's current mode (8.3 ms for a 120 Hz ProMotion panel,
/// as macOS 26 reports it), or `None` when the mode does not say.
pub(crate) fn refresh_interval(id: CGDirectDisplayID) -> Option<Duration> {
    let mode = CGDisplayCopyDisplayMode(id)?;
    let hz = CGDisplayMode::refresh_rate(Some(&mode));
    (hz.is_finite() && hz >= 1.0).then(|| Duration::from_secs_f64(1.0 / hz))
}

fn fallback_name(id: CGDirectDisplayID) -> String {
    if CGDisplayIsBuiltin(id) {
        "Built-in Display".to_owned()
    } else {
        format!("Display {id}")
    }
}

/// How long to wait for a busy main thread to read the screen names for us.
const NAMES_PATIENCE: Duration = Duration::from_millis(50);
/// After the main thread failed to answer in time, how long before asking it again.
const NAMES_RETRY: Duration = Duration::from_secs(5);

type Names = HashMap<CGDirectDisplayID, String>;

struct NameCache {
    known: Option<(Vec<CGDirectDisplayID>, Names)>,
    gave_up: Option<Instant>,
}

static NAMES: Mutex<NameCache> = Mutex::new(NameCache { known: None, gave_up: None });

/// Human-readable display names from AppKit, cached until the set of displays changes.
///
/// `NSScreen` is main-thread-only, so the read happens on the main thread whenever something is
/// servicing it (see [`main_thread::run`]). If the main thread is too busy to answer in time,
/// this call does without names (callers substitute generic ones) and the answer is cached when
/// it does arrive.
fn names(ids: &[CGDirectDisplayID]) -> Names {
    {
        let cache = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
        match &cache.known {
            Some((known, names)) if known == ids => return names.clone(),
            _ => {}
        }
        if cache.gave_up.is_some_and(|at| at.elapsed() < NAMES_RETRY) {
            return Names::new();
        }
    }
    // The lock is not held while waiting for the main thread, which may itself be in here.
    let wanted = ids.to_vec();
    let read = move |mtm: MainThreadMarker| {
        let names = screen_names(mtm);
        let mut cache = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
        cache.known = Some((wanted, names.clone()));
        cache.gave_up = None;
        names
    };
    main_thread::run(NAMES_PATIENCE, read).unwrap_or_else(|| {
        NAMES.lock().unwrap_or_else(PoisonError::into_inner).gave_up = Some(Instant::now());
        Names::new()
    })
}

fn screen_names(mtm: MainThreadMarker) -> Names {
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
    fn choose_ids_prefers_active_displays() {
        let online = || -> Result<Vec<u32>> { panic!("online list consulted although displays are active") };
        assert_eq!(choose_ids(Ok(vec![1, 3]), online, |_| 0, Some(1)).unwrap(), vec![1, 3]);
    }

    #[test]
    fn choose_ids_falls_back_to_online_displays_when_none_are_active() {
        // Display sleep / locked screen: CGGetActiveDisplayList succeeds with zero displays.
        let ids = choose_ids(Ok(vec![]), || Ok(vec![1, 3, 4]), |id| if id == 4 { 1 } else { 0 }, Some(1));
        assert_eq!(ids.unwrap(), vec![1, 3], "hardware-mirror secondaries are left out");
        let failed = Err(Error::platform(1001, "CGGetActiveDisplayList failed"));
        assert_eq!(choose_ids(failed, || Ok(vec![2]), |_| 0, None).unwrap(), vec![2]);
    }

    #[test]
    fn choose_ids_falls_back_to_the_main_display_then_errors() {
        let none = || -> Result<Vec<u32>> { Ok(vec![]) };
        assert_eq!(choose_ids(Ok(vec![]), none, |_| 0, Some(7)).unwrap(), vec![7]);
        let offline = || Err(Error::platform(1001, "CGGetOnlineDisplayList failed"));
        assert_eq!(choose_ids(Ok(vec![]), offline, |_| 0, Some(7)).unwrap(), vec![7]);
        assert!(matches!(choose_ids(Ok(vec![]), none, |_| 0, None), Err(Error::NotFound(_))));
        let failed = Err(Error::platform(1001, "CGGetActiveDisplayList failed"));
        assert!(matches!(choose_ids(failed, none, |_| 0, None), Err(Error::Platform { code: 1001, .. })));
    }

    #[test]
    fn lists_at_least_a_main_display_when_a_session_exists() {
        let displays = match query() {
            Ok(displays) => displays,
            Err(Error::NotFound(why)) => return eprintln!("skipped: {why}"),
            Err(error) => panic!("display query: {error}"),
        };
        assert!(!displays.is_empty(), "query never returns an empty Ok");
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
    fn refresh_intervals_are_plausible_or_unknown() {
        let Ok(ids) = display_ids() else { return };
        for id in ids {
            if let Some(interval) = refresh_interval(id) {
                assert!(
                    (Duration::from_micros(2_000)..=Duration::from_secs(1)).contains(&interval),
                    "{id}: {interval:?}"
                );
            }
        }
        assert_eq!(refresh_interval(u32::MAX - 3), None);
    }

    #[test]
    fn generation_is_readable() {
        assert_eq!(generation(), generation());
    }

    #[test]
    fn listeners_are_called_while_alive() {
        use std::sync::Arc;
        let calls = Arc::new(AtomicU64::new(0));
        let listener: Arc<dyn Fn() + Send + Sync> = {
            let calls = calls.clone();
            Arc::new(move || {
                calls.fetch_add(1, Ordering::SeqCst);
            })
        };
        add_listener(Arc::downgrade(&listener));
        // What the CoreGraphics callback does once a reconfiguration finishes.
        notify_listeners();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        drop(listener);
        notify_listeners();
        assert_eq!(calls.load(Ordering::SeqCst), 1, "a dropped listener is forgotten");
    }
}
