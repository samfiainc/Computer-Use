//! Cheap system facts useful to agents: OS version, displays, appearance, locale, session.
//!
//! On Windows: the version comes from `RtlGetVersion` (Windows 11 reports 10.0 with build
//! ≥ 22000 as `patch`), displays are the monitors in logical points (id = `n` of
//! `\\.\DISPLAYn`), dark mode is `AppsUseLightTheme = 0`, the locale is `en_US`-style, and the
//! session is locked while the input desktop is not the user's (lock screen, UAC prompt).

use cu_core::{DisplayInfo, Rect, Result, WindowInfo};
use serde::{Deserialize, Serialize};

use crate::window::covers_display;

/// The running OS version (macOS, or Windows `major.minor.build`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OsVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl OsVersion {
    /// Whether this version is at least `major.minor`.
    pub fn at_least(&self, major: u32, minor: u32) -> bool {
        (self.major, self.minor) >= (major, minor)
    }
}

impl std::fmt::Display for OsVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// A one-shot summary of the machine state an agent usually wants up front.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemInfo {
    pub os_version: OsVersion,
    /// Displays, main first (see [`displays`]).
    pub displays: Vec<DisplayInfo>,
    /// Dark appearance is selected system-wide.
    pub dark_mode: bool,
    /// Current locale identifier, e.g. `en_US`.
    pub locale: String,
}

/// The running OS version (`NSProcessInfo.operatingSystemVersion` on macOS, `RtlGetVersion`
/// on Windows).
pub fn os_version() -> Result<OsVersion> {
    imp::os_version()
}

/// Displays, main first, with bounds in global points and backing scale. Display names are not
/// filled in (that needs `NSScreen`, which is main-thread-only). Needs no permission and is never
/// an empty `Ok`: while every display is asleep (display sleep, usually with the lock screen)
/// CoreGraphics reports no *active* display, so the online ones are listed instead; `NotFound`
/// when the session has no display at all.
pub fn displays() -> Result<Vec<DisplayInfo>> {
    imp::displays()
}

/// Whether the system appearance is Dark (reads the global `AppleInterfaceStyle` preference;
/// in "Auto" mode this reflects the current resolved appearance).
pub fn dark_mode() -> Result<bool> {
    imp::dark_mode()
}

/// The user's current locale identifier, e.g. `en_US` or `fr_CA`.
pub fn locale() -> Result<String> {
    imp::locale()
}

/// The login session as the window server sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionState {
    /// This session owns the console (it is not a background fast-user-switch session).
    pub on_console: bool,
    /// The screen is locked (the lock screen covers everything and input goes to it). Read
    /// from the undocumented `CGSSessionScreenIsLocked` key; `Some(false)` when the key is
    /// absent from a session dictionary that otherwise looks normal.
    pub screen_locked: Option<bool>,
}

/// The current session state (`CGSessionCopyCurrentDictionary`, a window-server round trip of
/// ~0.3 ms). Agents should check this
/// before acting: while the screen is locked or the session is switched out, nothing they do
/// reaches the apps.
pub fn session() -> Result<SessionState> {
    imp::session()
}

/// Build a [`SessionState`] from a session-dictionary lookup.
///
/// Note the key spellings: the header constant `kCGSessionOnConsoleKey` is the string
/// `"kCGSSessionOnConsoleKey"` (with a second `S`); looking up the constant's *name* never matches.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn session_from(flag: impl Fn(&str) -> Option<bool>) -> SessionState {
    SessionState {
        on_console: flag("kCGSSessionOnConsoleKey").unwrap_or(false),
        screen_locked: Some(flag("CGSSessionScreenIsLocked").unwrap_or(false)),
    }
}

/// Everything above in one call.
pub fn system_info() -> Result<SystemInfo> {
    Ok(SystemInfo {
        os_version: os_version()?,
        displays: displays()?,
        dark_mode: dark_mode()?,
        locale: locale()?,
    })
}

/// The display containing most of `rect`, if any.
pub fn display_for<'d>(rect: &Rect, displays: &'d [DisplayInfo]) -> Option<&'d DisplayInfo> {
    displays
        .iter()
        .filter_map(|d| d.bounds.intersection(rect).map(|i| (i.area(), d)))
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, d)| d)
}

/// Heuristic: the window covers a whole display, as native full-screen and most "presentation"
/// windows do. Cheap (no Accessibility needed); use the AX-backed
/// [`Apps::is_fullscreen`](crate::Apps::is_fullscreen) for a definitive answer.
pub fn looks_fullscreen(window: &WindowInfo, displays: &[DisplayInfo]) -> bool {
    window.layer == 0 && displays.iter().any(|d| covers_display(&window.bounds, &d.bounds))
}

#[cfg(target_os = "macos")]
mod imp {
    use super::OsVersion;
    use cu_core::{DisplayInfo, Result};
    use objc2_core_foundation::{
        kCFPreferencesAnyApplication, CFLocale, CFPreferencesCopyAppValue, CFString,
    };
    use objc2_foundation::NSProcessInfo;

    pub fn os_version() -> Result<OsVersion> {
        let v = NSProcessInfo::processInfo().operatingSystemVersion();
        Ok(OsVersion {
            major: v.majorVersion as u32,
            minor: v.minorVersion as u32,
            patch: v.patchVersion as u32,
        })
    }

    pub fn displays() -> Result<Vec<DisplayInfo>> {
        crate::mac::cg::displays()
    }

    pub fn dark_mode() -> Result<bool> {
        let key = CFString::from_static_str("AppleInterfaceStyle");
        // SAFETY: kCFPreferencesAnyApplication is a valid static CFString.
        let app = unsafe { kCFPreferencesAnyApplication };
        let value = CFPreferencesCopyAppValue(&key, app);
        Ok(value
            .and_then(|v| v.downcast_ref::<CFString>().map(|s| s.to_string()))
            .is_some_and(|s| s.eq_ignore_ascii_case("dark")))
    }

    pub fn session() -> Result<super::SessionState> {
        use objc2_core_foundation::{CFBoolean, CFNumber, CFType};
        let dict = objc2_core_graphics::CGSessionCopyCurrentDictionary()
            .ok_or_else(|| cu_core::Error::NotFound("no window-server session".into()))?;
        // SAFETY: the session dictionary has CFString keys; values are type-checked below.
        let dict = unsafe { dict.cast_unchecked::<CFString, CFType>() };
        let flag = |key: &str| -> Option<bool> {
            let v = dict.get(&CFString::from_str(key))?;
            if let Some(b) = v.downcast_ref::<CFBoolean>() {
                return Some(b.as_bool());
            }
            v.downcast_ref::<CFNumber>()?.as_i64().map(|n| n != 0)
        };
        Ok(super::session_from(flag))
    }

    pub fn locale() -> Result<String> {
        Ok(CFLocale::current().and_then(|l| l.identifier()).map(|id| id.to_string()).unwrap_or_default())
    }
}

#[cfg(windows)]
mod imp {
    use super::OsVersion;
    use crate::win::{dpi, sys};
    use cu_core::{DisplayInfo, Result};

    pub fn os_version() -> Result<OsVersion> {
        sys::os_version()
    }
    pub fn displays() -> Result<Vec<DisplayInfo>> {
        dpi::displays()
    }
    pub fn dark_mode() -> Result<bool> {
        sys::dark_mode()
    }
    pub fn locale() -> Result<String> {
        sys::locale()
    }
    pub fn session() -> Result<super::SessionState> {
        sys::session()
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::OsVersion;
    use cu_core::{DisplayInfo, Error, Result};

    fn unsupported<T>() -> Result<T> {
        Err(Error::Unsupported("system info is only implemented on macOS and Windows".into()))
    }
    pub fn os_version() -> Result<OsVersion> {
        unsupported()
    }
    pub fn displays() -> Result<Vec<DisplayInfo>> {
        unsupported()
    }
    pub fn dark_mode() -> Result<bool> {
        unsupported()
    }
    pub fn locale() -> Result<String> {
        unsupported()
    }
    pub fn session() -> Result<super::SessionState> {
        unsupported()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_keys_use_the_window_server_spelling() {
        // What CGSessionCopyCurrentDictionary returns for a locked console session.
        let dict = [("kCGSSessionOnConsoleKey", true), ("CGSSessionScreenIsLocked", true)];
        let lookup = |key: &str| dict.iter().find(|(k, _)| *k == key).map(|&(_, v)| v);
        assert_eq!(session_from(lookup), SessionState { on_console: true, screen_locked: Some(true) });
        let empty = session_from(|_| None);
        assert_eq!(empty, SessionState { on_console: false, screen_locked: Some(false) });
    }
    use cu_core::{DisplayId, WindowId};

    fn display(id: u32, x: f64, w: f64, h: f64) -> DisplayInfo {
        DisplayInfo {
            id: DisplayId(id),
            bounds: Rect::new(x, 0.0, w, h),
            scale: 2.0,
            is_main: id == 1,
            name: None,
        }
    }

    fn window(bounds: Rect) -> WindowInfo {
        WindowInfo {
            id: WindowId(1),
            pid: 1,
            app_name: "A".into(),
            title: String::new(),
            bounds,
            layer: 0,
            on_screen: true,
        }
    }

    #[test]
    fn version_ordering() {
        let v = OsVersion { major: 14, minor: 2, patch: 1 };
        assert!(v.at_least(14, 2) && v.at_least(13, 9) && !v.at_least(14, 3) && !v.at_least(15, 0));
        assert_eq!(v.to_string(), "14.2.1");
    }

    #[test]
    fn picks_display_with_most_overlap() {
        let ds = [display(1, 0.0, 1728.0, 1117.0), display(2, 1728.0, 2560.0, 1440.0)];
        let w = Rect::new(1600.0, 100.0, 800.0, 600.0);
        assert_eq!(display_for(&w, &ds).unwrap().id, DisplayId(2));
        assert!(display_for(&Rect::new(-5000.0, 0.0, 10.0, 10.0), &ds).is_none());
    }

    #[test]
    fn fullscreen_heuristic() {
        let ds = [display(1, 0.0, 1728.0, 1117.0), display(2, 1728.0, 2560.0, 1440.0)];
        assert!(looks_fullscreen(&window(Rect::new(1728.0, 0.0, 2560.0, 1440.0)), &ds));
        assert!(!looks_fullscreen(&window(Rect::new(0.0, 33.0, 1728.0, 1084.0)), &ds));
        let mut overlay = window(Rect::new(0.0, 0.0, 1728.0, 1117.0));
        overlay.layer = 25;
        assert!(!looks_fullscreen(&overlay, &ds));
    }
}
