//! Minimal raw Accessibility (AX) API bindings for window focus / geometry. Deliberately
//! self-contained: this crate does not depend on the full `cu-ax` backend.

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use cu_core::{Error, Permission, Pid, Point, Rect, Result, Size, WindowInfo};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFRetained, CFString, CFType, CGPoint, CGSize, Type,
};

type AXError = i32;
type AXUIElementRef = *const c_void;
type CFTypeRef = *const c_void;

const AX_SUCCESS: AXError = 0;
const AX_ERR_INVALID_ELEMENT: AXError = -25202;
const AX_ERR_CANNOT_COMPLETE: AXError = -25204;
const AX_ERR_ATTR_UNSUPPORTED: AXError = -25205;
const AX_ERR_ACTION_UNSUPPORTED: AXError = -25206;
const AX_ERR_API_DISABLED: AXError = -25211;
const AX_ERR_NO_VALUE: AXError = -25212;

const AX_VALUE_CGPOINT: u32 = 1;
const AX_VALUE_CGSIZE: u32 = 2;

/// Per-call messaging timeout for AX requests to other apps, so a hung app cannot block us for
/// the system default of ~6 s.
const AX_TIMEOUT_SECS: f32 = 1.0;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
    static kAXTrustedCheckOptionPrompt: CFTypeRef;
    fn AXUIElementCreateApplication(pid: Pid) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFTypeRef,
        value: CFTypeRef,
    ) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFTypeRef) -> AXError;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout: f32) -> AXError;
    fn AXValueCreate(value_type: u32, value: *const c_void) -> CFTypeRef;
    fn AXValueGetValue(value: CFTypeRef, value_type: u32, out: *mut c_void) -> u8;
}

/// Whether this process has the Accessibility permission.
pub fn is_trusted() -> bool {
    // SAFETY: no arguments; always safe to call.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Ask for the Accessibility permission, showing the system prompt if not yet decided. Returns
/// the current trust state (the user's answer arrives asynchronously).
pub fn request_trust() -> bool {
    // SAFETY: kAXTrustedCheckOptionPrompt is a valid static CFString exported by HIServices.
    let key: &CFString = unsafe { &*kAXTrustedCheckOptionPrompt.cast::<CFString>() };
    let opts = CFDictionary::<CFString, CFBoolean>::from_slices(&[key], &[CFBoolean::new(true)]);
    // SAFETY: `opts` is a valid CFDictionary for the call's duration.
    unsafe { AXIsProcessTrustedWithOptions(as_ref_ptr(&*opts)) != 0 }
}

fn require_trust() -> Result<()> {
    crate::permissions::require(Permission::Accessibility)
}

#[inline]
fn as_ref_ptr<T: ?Sized>(r: &T) -> CFTypeRef {
    (r as *const T).cast()
}

fn ax_err(code: AXError, what: &str) -> Error {
    match code {
        AX_ERR_API_DISABLED => {
            crate::permissions::invalidate_cache();
            Error::PermissionDenied(Permission::Accessibility)
        }
        AX_ERR_INVALID_ELEMENT => Error::NotFound(format!("{what}: element no longer exists")),
        AX_ERR_ATTR_UNSUPPORTED | AX_ERR_ACTION_UNSUPPORTED => {
            Error::Unsupported(format!("{what}: not supported by this app"))
        }
        AX_ERR_NO_VALUE => Error::NotFound(format!("{what}: no value")),
        AX_ERR_CANNOT_COMPLETE => Error::platform(code, format!("{what}: app did not respond")),
        _ => Error::platform(code, format!("{what}: AX error")),
    }
}

/// An owned AX element.
struct Element(CFRetained<CFType>);

impl Element {
    fn application(pid: Pid) -> Result<Self> {
        // SAFETY: create-rule function; returns +1 or NULL.
        let raw = unsafe { AXUIElementCreateApplication(pid) };
        let ptr =
            NonNull::new(raw as *mut CFType).ok_or_else(|| Error::NotFound(format!("process {pid}")))?;
        // SAFETY: `ptr` is a +1 retained CFType we now own.
        Ok(Element::new(unsafe { CFRetained::from_raw(ptr) }))
    }

    /// Wrap an AX element and give it our messaging timeout. The timeout is per element object
    /// (Apple: setting it on one element "sets it only for that object"), so every element we
    /// message — not just the application — needs it, or a hung app blocks for the ~6 s default.
    fn new(element: CFRetained<CFType>) -> Self {
        let el = Element(element);
        // SAFETY: valid AX element; a local setting, no IPC.
        unsafe { AXUIElementSetMessagingTimeout(el.raw(), AX_TIMEOUT_SECS) };
        el
    }

    #[inline]
    fn raw(&self) -> AXUIElementRef {
        as_ref_ptr(&*self.0)
    }

    fn copy(&self, attr: &str) -> Result<CFRetained<CFType>> {
        let name = CFString::from_str(attr);
        let mut out: CFTypeRef = ptr::null();
        // SAFETY: valid element and attribute; `out` receives a +1 reference on success.
        let err = unsafe { AXUIElementCopyAttributeValue(self.raw(), as_ref_ptr(&*name), &mut out) };
        if err != AX_SUCCESS {
            return Err(ax_err(err, attr));
        }
        let ptr = NonNull::new(out as *mut CFType).ok_or_else(|| ax_err(AX_ERR_NO_VALUE, attr))?;
        // SAFETY: copy-rule out parameter: we own the +1 reference.
        Ok(unsafe { CFRetained::from_raw(ptr) })
    }

    fn set(&self, attr: &str, value: &CFType) -> Result<()> {
        let name = CFString::from_str(attr);
        // SAFETY: valid element, attribute and value.
        let err = unsafe { AXUIElementSetAttributeValue(self.raw(), as_ref_ptr(&*name), as_ref_ptr(value)) };
        if err == AX_SUCCESS {
            Ok(())
        } else {
            Err(ax_err(err, attr))
        }
    }

    fn set_bool(&self, attr: &str, value: bool) -> Result<()> {
        self.set(attr, CFBoolean::new(value))
    }

    fn get_bool(&self, attr: &str) -> Option<bool> {
        self.copy(attr).ok()?.downcast_ref::<CFBoolean>().map(|b| b.as_bool())
    }

    fn perform(&self, action: &str) -> Result<()> {
        let name = CFString::from_str(action);
        // SAFETY: valid element and action name.
        let err = unsafe { AXUIElementPerformAction(self.raw(), as_ref_ptr(&*name)) };
        if err == AX_SUCCESS {
            Ok(())
        } else {
            Err(ax_err(err, action))
        }
    }

    /// The CG window id, via the private `_AXUIElementGetWindow` (resolved at run time, so its
    /// absence only disables id matching and [`find_window`] falls back to the frame).
    fn window_id(&self) -> Option<u32> {
        let get_window = super::sys::ax_element_window_fn()?;
        let mut id = 0u32;
        // SAFETY: valid element; `id` is a valid out-pointer; signature per `ax_element_window_fn`.
        let err = unsafe { get_window(self.raw(), &mut id) };
        (err == AX_SUCCESS && id != 0).then_some(id)
    }

    fn get_point(&self, attr: &str) -> Option<CGPoint> {
        let v = self.copy(attr).ok()?;
        let mut p = CGPoint::default();
        // SAFETY: `v` is an AXValue (or GetValue returns false for other types); `p` is a valid
        // CGPoint out-pointer.
        let ok =
            unsafe { AXValueGetValue(as_ref_ptr(&*v), AX_VALUE_CGPOINT, (&mut p as *mut CGPoint).cast()) };
        (ok != 0).then_some(p)
    }

    fn get_size(&self, attr: &str) -> Option<CGSize> {
        let v = self.copy(attr).ok()?;
        let mut s = CGSize::default();
        // SAFETY: as in `get_point`.
        let ok = unsafe { AXValueGetValue(as_ref_ptr(&*v), AX_VALUE_CGSIZE, (&mut s as *mut CGSize).cast()) };
        (ok != 0).then_some(s)
    }

    fn set_point(&self, attr: &str, p: CGPoint) -> Result<()> {
        let v = ax_value(AX_VALUE_CGPOINT, (&p as *const CGPoint).cast())?;
        self.set(attr, &v)
    }

    fn set_size(&self, attr: &str, s: CGSize) -> Result<()> {
        let v = ax_value(AX_VALUE_CGSIZE, (&s as *const CGSize).cast())?;
        self.set(attr, &v)
    }

    fn string(&self, attr: &str) -> Option<String> {
        Some(self.copy(attr).ok()?.downcast_ref::<CFString>()?.to_string())
    }
}

fn ax_value(kind: u32, data: *const c_void) -> Result<CFRetained<CFType>> {
    // SAFETY: `data` points to a value of the type named by `kind`; create rule.
    let raw = unsafe { AXValueCreate(kind, data) };
    let ptr = NonNull::new(raw as *mut CFType).ok_or_else(|| Error::other("AXValueCreate failed"))?;
    // SAFETY: we own the +1 reference.
    Ok(unsafe { CFRetained::from_raw(ptr) })
}

/// Find the AX window element for a CG window: by window id, falling back to frame (+ title).
fn find_window(app: &Element, target: &WindowInfo) -> Result<Element> {
    let windows = app.copy("AXWindows")?;
    let array =
        windows.downcast_ref::<CFArray>().ok_or_else(|| Error::platform(-1, "AXWindows is not an array"))?;
    // SAFETY: AXWindows is an array of AXUIElements (CFTypes).
    let array = unsafe { array.cast_unchecked::<CFType>() };
    let elements: Vec<Element> = (0..array.len())
        // SAFETY: index in bounds; we retain each element we keep.
        .map(|i| Element::new(unsafe { array.get_unchecked(i as isize) }.retain()))
        .collect();

    let mut fallback = None;
    for el in elements {
        if let Some(id) = el.window_id() {
            if id == target.id.0 {
                return Ok(el);
            }
            continue;
        }
        if fallback.is_none() && frame_matches(&el, target) {
            fallback = Some(el);
        }
    }
    fallback.ok_or_else(|| {
        Error::NotFound(format!(
            "window {} has no accessibility element (it may be on another Space)",
            target.id.0
        ))
    })
}

fn frame_matches(el: &Element, target: &WindowInfo) -> bool {
    const EPS: f64 = 1.0;
    let (Some(p), Some(s)) = (el.get_point("AXPosition"), el.get_size("AXSize")) else {
        return false;
    };
    let b = &target.bounds;
    let geometry = (p.x - b.x).abs() <= EPS
        && (p.y - b.y).abs() <= EPS
        && (s.width - b.width).abs() <= EPS
        && (s.height - b.height).abs() <= EPS;
    geometry && (target.title.is_empty() || el.string("AXTitle").map_or(true, |t| t == target.title))
}

fn with_window<T>(win: &WindowInfo, f: impl FnOnce(&Element, &Element) -> Result<T>) -> Result<T> {
    require_trust()?;
    let app = Element::application(win.pid)?;
    let el = find_window(&app, win)?;
    f(&app, &el)
}

/// Raise `win`, make it main/key, and bring its app to the front.
pub fn focus(win: &WindowInfo) -> Result<()> {
    with_window(win, |app, el| {
        if el.get_bool("AXMinimized") == Some(true) {
            el.set_bool("AXMinimized", false)?;
        }
        app.set_bool("AXFrontmost", true)?;
        // Some windows refuse AXMain/AXFocused (panels, sheets); raising is what matters most.
        let _ = el.set_bool("AXMain", true);
        el.perform("AXRaise")?;
        let _ = el.set_bool("AXFocused", true);
        Ok(())
    })
}

/// Bring the app to the front via AX (works where `NSRunningApplication.activate` is refused).
pub fn set_frontmost(pid: Pid) -> Result<()> {
    require_trust()?;
    Element::application(pid)?.set_bool("AXFrontmost", true)
}

/// Move the window's top-left corner to `to` (global points).
pub fn move_to(win: &WindowInfo, to: Point) -> Result<()> {
    with_window(win, |_, el| el.set_point("AXPosition", CGPoint { x: to.x, y: to.y }))
}

/// Resize the window, keeping its top-left corner.
pub fn resize(win: &WindowInfo, size: Size) -> Result<()> {
    with_window(win, |_, el| el.set_size("AXSize", CGSize { width: size.width, height: size.height }))
}

/// Set position and size. Size is applied before and after moving so the result is right even
/// when the old size would not fit at the new position.
pub fn set_frame(win: &WindowInfo, frame: Rect) -> Result<()> {
    with_window(win, |_, el| {
        let size = CGSize { width: frame.width, height: frame.height };
        let _ = el.set_size("AXSize", size);
        el.set_point("AXPosition", CGPoint { x: frame.x, y: frame.y })?;
        el.set_size("AXSize", size)
    })
}

/// Minimize (`true`) or restore (`false`) the window.
pub fn set_minimized(win: &WindowInfo, minimized: bool) -> Result<()> {
    with_window(win, |_, el| el.set_bool("AXMinimized", minimized))
}

/// Enter (`true`) or leave (`false`) native full screen.
pub fn set_fullscreen(win: &WindowInfo, fullscreen: bool) -> Result<()> {
    with_window(win, |_, el| el.set_bool("AXFullScreen", fullscreen))
}

/// Whether the window is in native full screen, if the app exposes it.
pub fn is_fullscreen(win: &WindowInfo) -> Result<Option<bool>> {
    with_window(win, |_, el| Ok(el.get_bool("AXFullScreen")))
}

/// The AX-reported title, for when CoreGraphics withholds titles (no Screen Recording).
pub fn title(win: &WindowInfo) -> Result<Option<String>> {
    with_window(win, |_, el| Ok(el.string("AXTitle")))
}

#[cfg(test)]
mod tests {
    #[test]
    fn private_window_id_symbol_is_resolved_at_run_time() {
        // Linked by name it would keep the whole binary from loading if Apple dropped it; looked
        // up with dlsym it degrades to frame matching. On current macOS it is present
        // (ApplicationServices is linked by this module's public AX calls).
        assert!(super::super::sys::ax_element_window_fn().is_some());
    }
}
