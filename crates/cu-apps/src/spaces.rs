//! Spaces (virtual desktops) awareness.
//!
//! **Public API covers almost none of this.** What is public: `kCGWindowIsOnscreen` /
//! `kCGWindowListOptionOnScreenOnly` (a window is on screen only if it is on the active Space of
//! its display and not minimized or hidden) and `NSWorkspaceActiveSpaceDidChangeNotification`
//! (main run loop only). Everything else here uses **private SkyLight / CoreGraphics Services
//! calls** (`CGSMainConnectionID`, `CGSGetActiveSpace`, `CGSCopyManagedDisplaySpaces`,
//! `CGSCopySpacesForWindows`), the same ones window managers such as yabai and Amethyst use.
//! They are resolved at run time with `dlsym`, so if Apple removes or renames them every
//! function returns [`Error::Unsupported`] instead of crashing or failing to link. Their
//! semantics are reverse-engineered and unverified against any Apple documentation. Call
//! [`set_private_api_enabled`]`(false)` to make this crate never call them.
//!
//! **Windows** virtual desktops map onto the same API. Public (`IVirtualDesktopManager`):
//! [`spaces_for_window`] (the desktop a window is on) and [`WindowDetails::on_active_space`]
//! (filled for minimized and cloaked app windows). Undocumented, and subject to
//! [`set_private_api_enabled`]: [`display_spaces`] reads Explorer's registry state
//! (`VirtualDesktopIDs`, `CurrentVirtualDesktop`) and returns one entry, display `"Main"`,
//! since Windows desktops span every monitor. [`active_space`] uses that state, or (public)
//! the desktop of the foreground window. Space ids are the first eight bytes of the desktop
//! GUID; `uuid` is the full GUID.

use std::sync::atomic::{AtomicBool, Ordering};

use cu_core::{Error, Result, WindowId};
use serde::{Deserialize, Serialize};

use crate::window::WindowDetails;

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Allow (default) or forbid this crate's use of the private Spaces calls, process-wide. When
/// forbidden, [`WindowDetails::on_active_space`] stays `None` for off-screen windows.
pub fn set_private_api_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Release);
}

/// Whether the private Spaces calls may be used.
pub fn private_api_enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

/// The kind of a Space, from the private `type` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceKind {
    /// An ordinary desktop (`type` 0).
    Desktop,
    /// A native full-screen app or split view (`type` 4).
    Fullscreen,
    /// A system Space (`type` 2).
    System,
    /// Any other value.
    Other(i64),
}

impl SpaceKind {
    /// Map the private raw `type` value (reverse-engineered; unverified).
    pub fn from_raw(v: i64) -> Self {
        match v {
            0 => SpaceKind::Desktop,
            4 => SpaceKind::Fullscreen,
            2 => SpaceKind::System,
            n => SpaceKind::Other(n),
        }
    }
}

/// One Space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Space {
    /// The Space id (`ManagedSpaceID` / `id64`); stable while the Space exists.
    pub id: u64,
    pub kind: SpaceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
}

/// The Spaces of one display, in Mission Control order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplaySpaces {
    /// The display's UUID string, or `"Main"` when "Displays have separate Spaces" is off.
    pub display: String,
    /// The Space currently shown on this display.
    pub current: Option<u64>,
    pub spaces: Vec<Space>,
}

/// The Spaces currently shown, one per display.
pub fn active_space_ids(displays: &[DisplaySpaces]) -> Vec<u64> {
    let mut ids: Vec<u64> = displays.iter().filter_map(|d| d.current).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Whether a window on `window_spaces` is visible on one of the `active` Spaces. `None` when
/// the window's Spaces are unknown (empty list).
pub fn on_active(window_spaces: &[u64], active: &[u64]) -> Option<bool> {
    (!window_spaces.is_empty()).then(|| window_spaces.iter().any(|s| active.contains(s)))
}

fn unsupported<T>() -> Result<T> {
    Err(Error::Unsupported(if private_api_enabled() {
        "the private Spaces API is not available on this system".into()
    } else {
        "private Spaces API disabled by set_private_api_enabled(false)".into()
    }))
}

/// PRIVATE API: the id of the active Space (of the display with the key window).
pub fn active_space() -> Result<u64> {
    imp::active_space().map_or_else(unsupported, Ok)
}

/// PRIVATE API: every display's Spaces and which one is current.
pub fn display_spaces() -> Result<Vec<DisplaySpaces>> {
    imp::display_spaces().map_or_else(unsupported, Ok)
}

/// PRIVATE API: the Spaces a window belongs to (several for "all desktops" windows).
pub fn spaces_for_window(id: WindowId) -> Result<Vec<u64>> {
    imp::spaces_for_window(id).map_or_else(unsupported, Ok)
}

/// How long a window's Space membership is reused before asking again (each private call
/// costs ~75 µs; membership only changes when a window is moved to another Space).
pub const WINDOW_SPACES_TTL: std::time::Duration = std::time::Duration::from_secs(2);

/// Off-screen windows smaller than this (points) are not asked about (menu-bar strips,
/// helper windows) to bound the cost.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MIN_SIDE: f64 = 40.0;

/// Fill [`WindowDetails::on_active_space`] for off-screen, visible-alpha, normal-layer windows
/// of at least 40×40 points (one private call per such window, cached for
/// [`WINDOW_SPACES_TTL`]). No-op when the private API is unavailable or disabled.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn fill_active_space(list: &mut [WindowDetails]) {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Instant;
    type Cache = Option<HashMap<u32, (Vec<u64>, Instant)>>;
    static CACHE: Mutex<Cache> = Mutex::new(None);

    if !private_api_enabled() {
        return;
    }
    let Some(displays) = imp::display_spaces() else { return };
    let active = active_space_ids(&displays);
    if active.is_empty() {
        return;
    }
    let Ok(mut guard) = CACHE.lock() else { return };
    let cache = guard.get_or_insert_with(HashMap::new);
    if cache.len() > 4096 {
        cache.clear();
    }
    for w in list.iter_mut() {
        let i = &w.info;
        if i.on_screen
            || i.layer != 0
            || w.alpha <= 0.0
            || i.bounds.width < MIN_SIDE
            || i.bounds.height < MIN_SIDE
        {
            continue;
        }
        let spaces = match cache.get(&i.id.0) {
            Some((s, at)) if at.elapsed() < WINDOW_SPACES_TTL => s.clone(),
            _ => {
                let Some(s) = imp::spaces_for_window(i.id) else { continue };
                cache.insert(i.id.0, (s.clone(), Instant::now()));
                s
            }
        };
        w.on_active_space = on_active(&spaces, &active);
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_void, CStr};
    use std::ptr::NonNull;
    use std::sync::OnceLock;

    use cu_core::WindowId;
    use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType};

    use super::{private_api_enabled, DisplaySpaces, Space, SpaceKind};

    type Cid = i32;
    type MainConnection = unsafe extern "C" fn() -> Cid;
    type GetActiveSpace = unsafe extern "C" fn(Cid) -> u64;
    type CopyManagedDisplaySpaces = unsafe extern "C" fn(Cid) -> *const CFArray;
    type CopySpacesForWindows = unsafe extern "C" fn(Cid, i32, *const CFArray) -> *const CFArray;

    /// `kCGSAllSpacesMask` (reverse-engineered).
    const ALL_SPACES_MASK: i32 = 7;

    struct Api {
        main_connection: MainConnection,
        active_space: GetActiveSpace,
        managed_display_spaces: CopyManagedDisplaySpaces,
        spaces_for_windows: CopySpacesForWindows,
    }

    fn sym<F: Copy>(name: &CStr) -> Option<F> {
        assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
        // SAFETY: dlsym is thread-safe; RTLD_DEFAULT searches every loaded image.
        let p = unsafe { libc::dlsym(-2isize as *mut c_void, name.as_ptr()) };
        // SAFETY: `F` is the fn-pointer type of the symbol (see the type aliases above).
        (!p.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, F>(&p) })
    }

    fn api() -> Option<&'static Api> {
        if !private_api_enabled() {
            return None;
        }
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            Some(Api {
                main_connection: sym(c"CGSMainConnectionID")?,
                active_space: sym(c"CGSGetActiveSpace")?,
                managed_display_spaces: sym(c"CGSCopyManagedDisplaySpaces")?,
                spaces_for_windows: sym(c"CGSCopySpacesForWindows")?,
            })
        })
        .as_ref()
    }

    fn connection(api: &Api) -> Cid {
        static CID: OnceLock<Cid> = OnceLock::new();
        // SAFETY: no arguments; returns this process's window-server connection.
        *CID.get_or_init(|| unsafe { (api.main_connection)() })
    }

    pub fn active_space() -> Option<u64> {
        let api = api()?;
        // SAFETY: valid connection id.
        let id = unsafe { (api.active_space)(connection(api)) };
        (id != 0).then_some(id)
    }

    fn number(d: &CFDictionary<CFString, CFType>, key: &str) -> Option<i64> {
        d.get(&CFString::from_str(key))?.downcast_ref::<CFNumber>()?.as_i64()
    }

    fn string(d: &CFDictionary<CFString, CFType>, key: &str) -> Option<String> {
        Some(d.get(&CFString::from_str(key))?.downcast_ref::<CFString>()?.to_string())
    }

    fn space(d: &CFDictionary<CFString, CFType>) -> Option<Space> {
        let id = number(d, "id64").or_else(|| number(d, "ManagedSpaceID"))?;
        Some(Space {
            id: id as u64,
            kind: SpaceKind::from_raw(number(d, "type").unwrap_or(0)),
            uuid: string(d, "uuid").filter(|u| !u.is_empty()),
        })
    }

    fn as_dict(v: &CFType) -> Option<&CFDictionary<CFString, CFType>> {
        let d = v.downcast_ref::<CFDictionary>()?;
        // SAFETY: plist-style dictionaries from SkyLight have CFString keys; values are
        // type-checked on every access.
        Some(unsafe { d.cast_unchecked::<CFString, CFType>() })
    }

    pub fn display_spaces() -> Option<Vec<DisplaySpaces>> {
        let api = api()?;
        // SAFETY: valid connection; the result follows the Copy rule (+1), or is NULL.
        let raw = unsafe { (api.managed_display_spaces)(connection(api)) };
        // SAFETY: non-null +1 CFArray we now own.
        let array: CFRetained<CFArray> = unsafe { CFRetained::from_raw(NonNull::new(raw.cast_mut())?) };
        // SAFETY: an array of CF objects; each element is type-checked below.
        let array = unsafe { array.cast_unchecked::<CFType>() };
        let mut out = Vec::new();
        for item in array.iter() {
            let Some(d) = as_dict(&item) else { continue };
            let spaces_key = CFString::from_str("Spaces");
            let spaces = d
                .get(&spaces_key)
                .and_then(|v| v.downcast::<CFArray>().ok())
                .map(|a| {
                    // SAFETY: elements are type-checked by `as_dict`.
                    let a = unsafe { a.cast_unchecked::<CFType>() };
                    a.iter().filter_map(|s| as_dict(&s).and_then(space)).collect()
                })
                .unwrap_or_default();
            let current_key = CFString::from_str("Current Space");
            let current = d.get(&current_key).and_then(|v| as_dict(&v).and_then(space)).map(|s| s.id);
            out.push(DisplaySpaces {
                display: string(d, "Display Identifier").unwrap_or_default(),
                current,
                spaces,
            });
        }
        Some(out)
    }

    pub fn spaces_for_window(id: WindowId) -> Option<Vec<u64>> {
        let api = api()?;
        let n = CFNumber::new_i64(i64::from(id.0));
        let ids = CFArray::from_retained_objects(&[n]);
        let ids_ptr: *const CFArray = (&*ids as *const CFArray<CFNumber>).cast();
        // SAFETY: valid connection and CFArray of CFNumbers; Copy rule (+1) or NULL.
        let raw = unsafe { (api.spaces_for_windows)(connection(api), ALL_SPACES_MASK, ids_ptr) };
        // SAFETY: non-null +1 CFArray we now own.
        let array: CFRetained<CFArray> = unsafe { CFRetained::from_raw(NonNull::new(raw.cast_mut())?) };
        // SAFETY: elements are type-checked below.
        let array = unsafe { array.cast_unchecked::<CFType>() };
        Some(
            array
                .iter()
                .filter_map(|v| v.downcast_ref::<CFNumber>().and_then(|n| n.as_i64()))
                .map(|v| v as u64)
                .collect(),
        )
    }
}

#[cfg(windows)]
mod imp {
    use super::{private_api_enabled, DisplaySpaces};
    use crate::win::{hwnd, sys, wins};
    use cu_core::WindowId;

    pub fn active_space() -> Option<u64> {
        let private = if private_api_enabled() { sys::active_space() } else { None };
        private.or_else(|| wins::foreground().and_then(sys::window_desktop))
    }
    pub fn display_spaces() -> Option<Vec<DisplaySpaces>> {
        if private_api_enabled() {
            sys::display_spaces()
        } else {
            None
        }
    }
    pub fn spaces_for_window(id: WindowId) -> Option<Vec<u64>> {
        sys::window_desktop(hwnd(id)).map(|d| vec![d])
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::DisplaySpaces;
    use cu_core::WindowId;

    pub fn active_space() -> Option<u64> {
        None
    }
    pub fn display_spaces() -> Option<Vec<DisplaySpaces>> {
        None
    }
    pub fn spaces_for_window(_: WindowId) -> Option<Vec<u64>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_ids_and_membership() {
        let ds = vec![
            DisplaySpaces {
                display: "A".into(),
                current: Some(3),
                spaces: vec![
                    Space { id: 1, kind: SpaceKind::Desktop, uuid: None },
                    Space { id: 3, kind: SpaceKind::Fullscreen, uuid: None },
                ],
            },
            DisplaySpaces { display: "B".into(), current: Some(7), spaces: vec![] },
            DisplaySpaces { display: "C".into(), current: None, spaces: vec![] },
        ];
        let active = active_space_ids(&ds);
        assert_eq!(active, vec![3, 7]);
        assert_eq!(on_active(&[1], &active), Some(false));
        assert_eq!(on_active(&[1, 7], &active), Some(true));
        assert_eq!(on_active(&[], &active), None);
        assert_eq!(SpaceKind::from_raw(4), SpaceKind::Fullscreen);
        assert_eq!(SpaceKind::from_raw(9), SpaceKind::Other(9));
    }

    #[test]
    fn disabling_private_api_reports_unsupported() {
        // Only flip the flag in this test; others read it but never depend on its value.
        set_private_api_enabled(false);
        let r = display_spaces();
        set_private_api_enabled(true);
        assert!(matches!(r, Err(Error::Unsupported(_))));
    }
}
