//! The unsafe boundary: thin, safe wrappers over `AXUIElement`, CoreFoundation values and the
//! handful of CoreGraphics calls needed to resolve windows and displays.
//!
//! Errors are returned as raw `AXError` codes (`i32`); callers attach context and convert with
//! [`crate::error::ax_error`].

use std::ffi::CStr;
use std::hash::{Hash, Hasher};
use std::ptr::NonNull;
use std::sync::OnceLock;

use cu_core::{Pid, Rect};
use objc2_application_services::{
    AXCopyMultipleAttributeOptions, AXError, AXUIElement, AXValue, AXValueType,
};
use objc2_core_foundation::{
    CFArray, CFAttributedString, CFBoolean, CFDictionary, CFGetTypeID, CFNumber, CFRange, CFRetained,
    CFString, CFStringBuiltInEncodings, CFType, CFTypeID, CGPoint, CGRect, CGSize, ConcreteType, CFURL,
};
use objc2_core_graphics::{
    kCGWindowBounds, kCGWindowLayer, kCGWindowName, kCGWindowOwnerName, kCGWindowOwnerPID, CGDisplayBounds,
    CGDisplayMirrorsDisplay, CGGetActiveDisplayList, CGGetOnlineDisplayList, CGMainDisplayID,
    CGRectMakeWithDictionaryRepresentation, CGWindowListCopyWindowInfo, CGWindowListOption,
};

use crate::value::AxValue;

/// Raw `AXError` code of a failed call.
pub type AxCode = i32;

fn check(error: AXError) -> Result<(), AxCode> {
    if error == AXError::Success {
        Ok(())
    } else {
        Err(error.0)
    }
}

/// Whether this process has the Accessibility permission. Never prompts.
pub fn is_trusted() -> bool {
    // SAFETY: no arguments; reads the TCC state for the current process.
    unsafe { objc2_application_services::AXIsProcessTrusted() }
}

/// A retained `AXUIElementRef`.
///
/// Equality and hashing are `CFEqual` / `CFHash`, i.e. two handles are equal when they refer to
/// the same UI element, not merely the same reference.
#[derive(Clone, PartialEq, Eq)]
pub struct AxElement(CFRetained<AXUIElement>);

// SAFETY: an AXUIElementRef is an immutable CF object (a pid plus an opaque token); CF
// retain/release are atomic and the AX functions may be called from any thread — each call is
// an independent Mach message to the target application.
unsafe impl Send for AxElement {}
// SAFETY: as above; the only local mutable state is the messaging timeout, a plain float.
unsafe impl Sync for AxElement {}

impl Hash for AxElement {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl std::fmt::Debug for AxElement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AxElement({:p})", CFRetained::as_ptr(&self.0))
    }
}

/// `AXError _AXUIElementGetWindow(AXUIElementRef, CGWindowID *)`.
type GetWindowFn = unsafe extern "C" fn(*const AXUIElement, *mut u32) -> AXError;

/// The private but long-stable HIServices call mapping a window element to its `CGWindowID`,
/// looked up at run time: linking it directly would make the whole binary fail to load on a
/// macOS that dropped it. `None` there, and callers fall back to matching geometry.
fn get_window_fn() -> Option<GetWindowFn> {
    static FUNCTION: OnceLock<Option<GetWindowFn>> = OnceLock::new();
    *FUNCTION.get_or_init(|| {
        // SAFETY: a NUL-terminated symbol name searched in every loaded image (HIServices is
        // loaded: this crate links ApplicationServices). dlsym takes the C name without the
        // leading underscore the compiler adds.
        let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"_AXUIElementGetWindow".as_ptr()) };
        // SAFETY: the symbol, where it exists, is a function with exactly this C signature
        // (unchanged since Mac OS X 10.5).
        (!symbol.is_null()).then(|| unsafe { std::mem::transmute::<*mut libc::c_void, GetWindowFn>(symbol) })
    })
}

impl AxElement {
    /// The top-level element of an application. Always succeeds; a bad pid surfaces on first use.
    pub fn application(pid: Pid) -> Self {
        // SAFETY: plain constructor; returns a +1 reference for any pid value.
        Self(unsafe { AXUIElement::new_application(pid) })
    }

    pub fn system_wide() -> Self {
        // SAFETY: plain constructor returning a +1 reference.
        Self(unsafe { AXUIElement::new_system_wide() })
    }

    /// Take ownership of a +1 reference produced by a `Copy` function.
    ///
    /// # Safety
    /// `ptr` must be a valid `AXUIElementRef` whose +1 retain the caller owns.
    unsafe fn from_owned(ptr: *const AXUIElement) -> Option<Self> {
        // SAFETY: guaranteed by the caller.
        NonNull::new(ptr.cast_mut()).map(|p| Self(unsafe { CFRetained::from_raw(p) }))
    }

    /// Retain an `AXUIElementRef` handed in from outside this crate. `None` if the pointer is
    /// null or the object is not an `AXUIElement`.
    ///
    /// # Safety
    /// `ptr` must be null or point to a live CoreFoundation object.
    pub unsafe fn from_borrowed_raw(ptr: *const std::ffi::c_void) -> Option<Self> {
        // SAFETY: the caller guarantees a live CF object, which is all `from_cf` needs.
        let value = unsafe { ptr.cast::<CFType>().as_ref() }?;
        Self::from_cf(value)
    }

    /// Retain a borrowed element found inside a CF container.
    pub fn from_cf(value: &CFType) -> Option<Self> {
        value.downcast_ref::<AXUIElement>().map(|e| Self(CFRetained::from(e)))
    }

    pub fn as_cf(&self) -> &CFType {
        self.0.as_ref()
    }

    pub fn pid(&self) -> Result<Pid, AxCode> {
        let mut pid: Pid = 0;
        // SAFETY: `pid` is a valid out pointer for the duration of the call.
        check(unsafe { self.0.pid(NonNull::from(&mut pid)) })?;
        Ok(pid)
    }

    /// Set how long requests through *this reference* wait for the application (0 = default).
    /// On the system-wide element this sets the process-wide default instead.
    pub fn set_messaging_timeout(&self, seconds: f32) {
        // SAFETY: valid element; stores a float locally, no IPC.
        let _ = unsafe { self.0.set_messaging_timeout(seconds) };
    }

    pub fn copy_attribute(&self, name: &CFString) -> Result<CFRetained<CFType>, AxCode> {
        let mut out: *const CFType = std::ptr::null();
        // SAFETY: `out` is a valid out pointer; on success it holds a +1 reference.
        check(unsafe { self.0.copy_attribute_value(name, NonNull::from(&mut out)) })?;
        // SAFETY: success with a non-null value transfers ownership of one retain to us.
        NonNull::new(out.cast_mut())
            .map(|p| unsafe { CFRetained::from_raw(p) })
            .ok_or(crate::error::code::NO_VALUE)
    }

    /// Fetch several attributes in one round trip. The result has one entry per name; missing
    /// attributes come back as `AXValue`s of type `kAXValueAXErrorType`.
    pub fn copy_multiple(&self, names: &CFArray) -> Result<CFRetained<CFArray>, AxCode> {
        let mut out: *const CFArray = std::ptr::null();
        // SAFETY: `names` is an array of CFStrings (built in `Names`), `out` a valid out pointer.
        check(unsafe {
            self.0.copy_multiple_attribute_values(
                names,
                AXCopyMultipleAttributeOptions(0),
                NonNull::from(&mut out),
            )
        })?;
        // SAFETY: success transfers ownership of one retain.
        NonNull::new(out.cast_mut())
            .map(|p| unsafe { CFRetained::from_raw(p) })
            .ok_or(crate::error::code::FAILURE)
    }

    /// How many values an array attribute holds, without transferring them.
    pub fn value_count(&self, attribute: &CFString) -> Result<usize, AxCode> {
        let mut count: isize = 0;
        // SAFETY: `count` is a valid out pointer for the duration of the call.
        check(unsafe { self.0.attribute_value_count(attribute, NonNull::from(&mut count)) })?;
        Ok(count.max(0) as usize)
    }

    /// Up to `max` values of an array attribute starting at `index`
    /// (`AXUIElementCopyAttributeValues`), so an enormous child list can be read in part.
    pub fn copy_values(
        &self,
        attribute: &CFString,
        index: usize,
        max: usize,
    ) -> Result<CFRetained<CFArray>, AxCode> {
        let mut out: *const CFArray = std::ptr::null();
        // A plain `as` would wrap counts above `isize::MAX` (say `max_children + 1` with a huge
        // cap) to negative CFIndex values, which AX rejects.
        let (index, max) = (clamp_index(index), clamp_index(max));
        // SAFETY: `out` is a valid out pointer; on success it holds a +1 array.
        check(unsafe { self.0.copy_attribute_values(attribute, index, max, NonNull::from(&mut out)) })?;
        // SAFETY: success transfers ownership of one retain.
        NonNull::new(out.cast_mut())
            .map(|p| unsafe { CFRetained::from_raw(p) })
            .ok_or(crate::error::code::NO_VALUE)
    }

    /// The names of the attributes this element supports.
    pub fn attribute_names(&self) -> Result<Vec<String>, AxCode> {
        let mut out: *const CFArray = std::ptr::null();
        // SAFETY: `out` is a valid out pointer; on success it holds a +1 array of CFStrings.
        check(unsafe { self.0.copy_attribute_names(NonNull::from(&mut out)) })?;
        // SAFETY: success transfers ownership of one retain.
        let Some(array) = NonNull::new(out.cast_mut()).map(|p| unsafe { CFRetained::<CFArray>::from_raw(p) })
        else {
            return Ok(Vec::new());
        };
        Ok(items(&array).filter_map(|v| v.downcast_ref::<CFString>().map(string)).collect())
    }

    pub fn action_names(&self) -> Result<Vec<String>, AxCode> {
        let mut out: *const CFArray = std::ptr::null();
        // SAFETY: `out` is a valid out pointer; on success it holds a +1 array of CFStrings.
        check(unsafe { self.0.copy_action_names(NonNull::from(&mut out)) })?;
        // SAFETY: success transfers ownership of one retain.
        let Some(array) = NonNull::new(out.cast_mut()).map(|p| unsafe { CFRetained::<CFArray>::from_raw(p) })
        else {
            return Ok(Vec::new());
        };
        Ok(items(&array).filter_map(|v| v.downcast_ref::<CFString>().map(string)).collect())
    }

    pub fn perform(&self, action: &CFString) -> Result<(), AxCode> {
        // SAFETY: valid element and string.
        check(unsafe { self.0.perform_action(action) })
    }

    pub fn is_settable(&self, attribute: &CFString) -> Result<bool, AxCode> {
        let mut settable: u8 = 0;
        // SAFETY: `settable` is a valid out pointer to a `Boolean`.
        check(unsafe { self.0.is_attribute_settable(attribute, NonNull::from(&mut settable)) })?;
        Ok(settable != 0)
    }

    pub fn set_attribute(&self, attribute: &CFString, value: &CFType) -> Result<(), AxCode> {
        // SAFETY: valid element, attribute name and value object.
        check(unsafe { self.0.set_attribute_value(attribute, value) })
    }

    /// Hit-test at a global point. Meaningful on the system-wide or an application element.
    pub fn element_at(&self, x: f32, y: f32) -> Result<AxElement, AxCode> {
        let mut out: *const AXUIElement = std::ptr::null();
        // SAFETY: `out` is a valid out pointer; on success it holds a +1 element.
        check(unsafe { self.0.copy_element_at_position(x, y, NonNull::from(&mut out)) })?;
        // SAFETY: success transfers ownership of one retain.
        unsafe { Self::from_owned(out) }.ok_or(crate::error::code::NO_VALUE)
    }

    /// The `CGWindowID` behind a window element, if the private lookup knows it.
    pub fn window_id(&self) -> Option<u32> {
        let get_window = get_window_fn()?;
        let mut id: u32 = 0;
        // SAFETY: a live element and a valid out pointer; the function only reads the element.
        let error = unsafe { get_window(CFRetained::as_ptr(&self.0).as_ptr(), &mut id) };
        (error == AXError::Success && id != 0).then_some(id)
    }
}

/// A count or index as a `CFIndex`, saturating instead of wrapping negative.
fn clamp_index(n: usize) -> isize {
    isize::try_from(n).unwrap_or(isize::MAX)
}

/// Iterate the entries of an untyped CF array as borrowed objects.
pub fn items(array: &CFArray) -> impl Iterator<Item = &CFType> + '_ {
    (0..array.count()).filter_map(move |i| item(array, i))
}

/// One entry of an untyped CF array, borrowed.
pub fn item(array: &CFArray, index: isize) -> Option<&CFType> {
    if index < 0 || index >= array.count() {
        return None;
    }
    // SAFETY: the index is in bounds; arrays handed out by AX and CG hold CF objects, which
    // stay alive as long as the array does.
    unsafe { array.value_at_index(index).cast::<CFType>().as_ref() }
}

/// The elements in an array attribute value (non-element entries are skipped).
pub fn elements(value: &CFType) -> Option<Vec<AxElement>> {
    let array = value.downcast_ref::<CFArray>()?;
    Some(items(array).filter_map(AxElement::from_cf).collect())
}

/// Copy a CFString into a Rust `String`.
pub fn string(s: &CFString) -> String {
    let utf8 = CFStringBuiltInEncodings::EncodingUTF8.0;
    let len = s.length();
    if len <= 0 {
        return String::new();
    }
    // Fast path: the backing store is already a NUL-terminated UTF-8 compatible buffer.
    let ptr = s.c_string_ptr(utf8);
    if !ptr.is_null() {
        // SAFETY: non-null means a valid C string that lives as long as `s`; we copy it at once.
        let bytes = unsafe { CStr::from_ptr(ptr) }.to_bytes();
        // CF only hands out an ASCII store for UTF-8, so one byte is one UTF-16 unit. A shorter
        // C string means an embedded NUL cut it off: take the slow path, which copies `len`.
        if bytes.len() == len as usize {
            if let Ok(text) = std::str::from_utf8(bytes) {
                return text.to_owned();
            }
        }
    }
    let capacity = CFString::maximum_size_for_encoding(len, utf8).max(0) as usize;
    let mut buffer = vec![0u8; capacity];
    let mut used: isize = 0;
    // SAFETY: the buffer is `capacity` bytes long and `used` is a valid out pointer.
    unsafe {
        s.bytes(
            CFRange { location: 0, length: len },
            utf8,
            b'?',
            false,
            buffer.as_mut_ptr(),
            capacity as isize,
            &mut used,
        );
    }
    buffer.truncate(used.max(0) as usize);
    String::from_utf8(buffer).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// CF type ids used when decoding values, looked up once.
struct TypeIds {
    string: CFTypeID,
    number: CFTypeID,
    boolean: CFTypeID,
    ax_value: CFTypeID,
    url: CFTypeID,
    attributed: CFTypeID,
    array: CFTypeID,
}

fn type_ids() -> &'static TypeIds {
    static IDS: OnceLock<TypeIds> = OnceLock::new();
    IDS.get_or_init(|| TypeIds {
        string: CFString::type_id(),
        number: CFNumber::type_id(),
        boolean: CFBoolean::type_id(),
        ax_value: AXValue::type_id(),
        url: CFURL::type_id(),
        attributed: CFAttributedString::type_id(),
        array: CFArray::type_id(),
    })
}

/// Reinterpret a CF object whose type id has already been checked.
///
/// # Safety
/// `value` must be an instance of `T`.
unsafe fn cast<T: ConcreteType>(value: &CFType) -> &T {
    // SAFETY: guaranteed by the caller; CF types are opaque and layout-compatible by pointer.
    unsafe { &*(value as *const CFType).cast::<T>() }
}

fn decode_ax_value(value: &AXValue) -> Option<AxValue> {
    // SAFETY (all blocks below): the out pointer matches the requested AXValueType, and
    // AXValueGetValue only writes when the stored type matches.
    let kind = unsafe { value.r#type() };
    if kind == AXValueType::CGPoint {
        let mut p = CGPoint { x: 0.0, y: 0.0 };
        unsafe { value.value(kind, NonNull::from(&mut p).cast()) }
            .then_some(AxValue::Point { x: p.x, y: p.y })
    } else if kind == AXValueType::CGSize {
        let mut s = CGSize { width: 0.0, height: 0.0 };
        unsafe { value.value(kind, NonNull::from(&mut s).cast()) }
            .then_some(AxValue::Size { width: s.width, height: s.height })
    } else if kind == AXValueType::CGRect {
        let mut r = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 0.0, height: 0.0 } };
        unsafe { value.value(kind, NonNull::from(&mut r).cast()) }.then(|| AxValue::Rect(rect(r)))
    } else if kind == AXValueType::CFRange {
        let mut r = CFRange { location: 0, length: 0 };
        unsafe { value.value(kind, NonNull::from(&mut r).cast()) }
            .then_some(AxValue::Range { location: r.location as i64, length: r.length as i64 })
    } else {
        None // kAXValueAXErrorType marks a missing attribute
    }
}

fn rect(r: CGRect) -> Rect {
    Rect::new(r.origin.x, r.origin.y, r.size.width, r.size.height)
}

/// Decode an attribute value. `None` for missing-attribute markers, element references and
/// types with no sensible string form.
pub fn decode(value: &CFType) -> Option<AxValue> {
    let ids = type_ids();
    let id = CFGetTypeID(Some(value));
    // SAFETY (all casts below): the type id was compared against the target type's id.
    if id == ids.string {
        Some(AxValue::String(string(unsafe { cast::<CFString>(value) })))
    } else if id == ids.ax_value {
        decode_ax_value(unsafe { cast::<AXValue>(value) })
    } else if id == ids.boolean {
        Some(AxValue::Bool(unsafe { cast::<CFBoolean>(value) }.value()))
    } else if id == ids.number {
        let n = unsafe { cast::<CFNumber>(value) };
        if n.is_float_type() {
            n.as_f64().map(AxValue::Float)
        } else {
            n.as_i64().map(AxValue::Int)
        }
    } else if id == ids.url {
        Some(AxValue::Url(string(&unsafe { cast::<CFURL>(value) }.string())))
    } else if id == ids.attributed {
        unsafe { cast::<CFAttributedString>(value) }.string().map(|s| AxValue::String(string(&s)))
    } else if id == ids.array {
        let array = unsafe { cast::<CFArray>(value) };
        let decoded: Vec<AxValue> = items(array).filter_map(decode).collect();
        // An array of elements (e.g. a selection) has no useful text form.
        (!decoded.is_empty() || array.count() == 0).then_some(AxValue::List(decoded))
    } else {
        None
    }
}

/// What kind of value this is for the purpose of writing a replacement.
pub fn value_kind(value: &CFType) -> crate::value::ValueKind {
    use crate::value::ValueKind;
    let ids = type_ids();
    let id = CFGetTypeID(Some(value));
    if id == ids.boolean {
        ValueKind::Bool
    } else if id == ids.number {
        // SAFETY: type id checked.
        if unsafe { cast::<CFNumber>(value) }.is_float_type() {
            ValueKind::Float
        } else {
            ValueKind::Int
        }
    } else {
        ValueKind::String
    }
}

/// Bounds of every display, in global points.
///
/// `CGGetActiveDisplayList` lists only drawable displays and reports **zero** while every display
/// is asleep (display sleep, usually with the lock screen), so an empty active list falls back to
/// the online displays without hardware-mirror secondaries, then to the main display. Empty only
/// when CoreGraphics knows of no display, which callers treat as "do not cull".
pub fn screens() -> Vec<Rect> {
    let active = display_list(CGGetActiveDisplayList);
    let ids = if active.is_empty() {
        let online: Vec<u32> = display_list(CGGetOnlineDisplayList)
            .into_iter()
            .filter(|&id| CGDisplayMirrorsDisplay(id) == 0)
            .collect();
        if online.is_empty() {
            vec![CGMainDisplayID()]
        } else {
            online
        }
    } else {
        active
    };
    ids.iter().map(|&id| rect(CGDisplayBounds(id))).filter(|r| r.width > 0.0 && r.height > 0.0).collect()
}

type DisplayListFn = unsafe extern "C-unwind" fn(u32, *mut u32, *mut u32) -> objc2_core_graphics::CGError;

fn display_list(list: DisplayListFn) -> Vec<u32> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: the buffer holds 16 ids and `count` is a valid out pointer; both display-list
    // functions write at most `max_displays` ids.
    let error = unsafe { list(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if error.0 != 0 {
        return Vec::new();
    }
    ids[..(count as usize).min(ids.len())].to_vec()
}

/// What the window server knows about a window.
#[derive(Debug, Clone, PartialEq)]
pub struct CgWindow {
    pub pid: Pid,
    pub bounds: Rect,
    pub layer: i64,
    /// Empty without Screen Recording permission.
    pub title: String,
    pub owner_name: String,
}

fn dict_get<'a>(dict: &'a CFDictionary, key: &CFString) -> Option<&'a CFType> {
    // SAFETY: the key is a valid CFString; window-info dictionaries hold CF objects that live
    // as long as the dictionary.
    unsafe { dict.value((key as *const CFString).cast()).cast::<CFType>().as_ref() }
}

fn cg_window(dict: &CFDictionary) -> Option<CgWindow> {
    // SAFETY: the kCGWindow* keys are immutable framework constants.
    let (k_pid, k_bounds, k_layer, k_name, k_owner) =
        unsafe { (kCGWindowOwnerPID, kCGWindowBounds, kCGWindowLayer, kCGWindowName, kCGWindowOwnerName) };
    let number =
        |key| dict_get(dict, key).and_then(|v| v.downcast_ref::<CFNumber>()).and_then(CFNumber::as_i64);
    let text =
        |key| dict_get(dict, key).and_then(|v| v.downcast_ref::<CFString>()).map(string).unwrap_or_default();
    let pid = number(k_pid)? as Pid;
    let mut bounds = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 0.0, height: 0.0 } };
    let bounds_dict = dict_get(dict, k_bounds).and_then(|v| v.downcast_ref::<CFDictionary>())?;
    // SAFETY: `bounds` is a valid out pointer and the dictionary is a CGRect representation.
    if !unsafe { CGRectMakeWithDictionaryRepresentation(Some(bounds_dict), &mut bounds) } {
        return None;
    }
    Some(CgWindow {
        pid,
        bounds: rect(bounds),
        layer: number(k_layer).unwrap_or(0),
        title: text(k_name),
        owner_name: text(k_owner),
    })
}

fn window_list(option: CGWindowListOption, relative_to: u32) -> Vec<CgWindow> {
    let Some(list) = CGWindowListCopyWindowInfo(option, relative_to) else { return Vec::new() };
    items(&list).filter_map(|v| v.downcast_ref::<CFDictionary>()).filter_map(cg_window).collect()
}

/// Look a window up by id in the window server. Needs no permission.
pub fn window_info(id: u32) -> Option<CgWindow> {
    window_list(CGWindowListOption::OptionIncludingWindow, id).into_iter().next()
}

/// The pid owning the front-most normal-layer window: a permission-free guess at the frontmost
/// application, used when the accessibility API will not say.
pub fn frontmost_window_owner() -> Option<Pid> {
    window_list(CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements, 0)
        .into_iter()
        .find(|w| w.layer == 0)
        .map(|w| w.pid)
}

/// Open this process's connection to the window server, once per process. Returns whether this
/// call opened it (so a caller knows a retry can now succeed).
///
/// Until a process has that connection, the system-wide element answers `AXFocusedApplication`
/// and `AXFocusedUIElement` with `kAXErrorCannotComplete` at once, without asking anyone
/// (measured on macOS 26.6: every request failed in under a microsecond until the process made
/// its first CoreGraphics window-list call, and none failed afterwards). Hit-testing opens the
/// connection by itself. Any window-list call opens it; asking for the windows "including"
/// window 0 returns nothing, needs no permission and costs ~25 ms the first time.
pub fn connect_window_server() -> bool {
    static CONNECTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if CONNECTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return false;
    }
    drop(objc2_core_graphics::CGWindowListCreate(CGWindowListOption::OptionIncludingWindow, 0));
    true
}

/// Run `op`; if it fails with `kAXErrorCannotComplete` and `connect` reports that it just
/// opened the window-server connection, run it once more. See [`connect_window_server`].
pub fn retry_once_connected<T>(
    op: impl Fn() -> Result<T, AxCode>,
    connect: impl FnOnce() -> bool,
) -> Result<T, AxCode> {
    match op() {
        Err(crate::error::code::CANNOT_COMPLETE) if connect() => op(),
        other => other,
    }
}

/// Whether a process with this pid exists.
pub fn process_exists(pid: Pid) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 performs only the existence / permission check.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::ValueKind;

    fn cf<T: ConcreteType + 'static>(value: CFRetained<T>) -> CFRetained<CFType> {
        value.into()
    }

    fn ax_value<T>(kind: AXValueType, mut raw: T) -> CFRetained<CFType> {
        // SAFETY: `raw` is the struct `kind` describes; AXValueCreate copies it.
        cf(unsafe { AXValue::new(kind, NonNull::from(&mut raw).cast()) }.expect("AXValueCreate"))
    }

    #[test]
    fn strings_round_trip() {
        for text in ["", "plain ascii", "naïve café", "日本語テキスト", "emoji 🎉 mixed", "a\u{0}b"]
        {
            assert_eq!(string(&CFString::from_str(text)), text, "{text:?}");
        }
        let long = "é".repeat(10_000);
        assert_eq!(string(&CFString::from_str(&long)), long);
        // ASCII with an embedded NUL, long enough not to be a tagged-pointer string: CF hands
        // out its 8-bit backing store as a C string, which a `CStr` would cut at the NUL.
        let nul = format!("{}\0{}", "a".repeat(40), "b".repeat(40));
        assert_eq!(string(&CFString::from_str(&nul)), nul);
    }

    #[test]
    fn decodes_every_supported_type() {
        assert_eq!(decode(&cf(CFString::from_str("hello"))), Some(AxValue::String("hello".into())));
        assert_eq!(decode(&cf(CFNumber::new_i64(-42))), Some(AxValue::Int(-42)));
        assert_eq!(decode(&cf(CFNumber::new_i32(7))), Some(AxValue::Int(7)));
        assert_eq!(decode(&cf(CFNumber::new_f64(0.25))), Some(AxValue::Float(0.25)));
        assert_eq!(decode(CFBoolean::new(true).as_ref()), Some(AxValue::Bool(true)));
        assert_eq!(decode(CFBoolean::new(false).as_ref()), Some(AxValue::Bool(false)));

        let point = ax_value(AXValueType::CGPoint, CGPoint { x: 10.5, y: -3.0 });
        assert_eq!(decode(&point), Some(AxValue::Point { x: 10.5, y: -3.0 }));
        let size = ax_value(AXValueType::CGSize, CGSize { width: 640.0, height: 480.0 });
        assert_eq!(decode(&size), Some(AxValue::Size { width: 640.0, height: 480.0 }));
        let frame = CGRect { origin: CGPoint { x: 1.0, y: 2.0 }, size: CGSize { width: 3.0, height: 4.0 } };
        assert_eq!(
            decode(&ax_value(AXValueType::CGRect, frame)),
            Some(AxValue::Rect(Rect::new(1.0, 2.0, 3.0, 4.0)))
        );
        let range = ax_value(AXValueType::CFRange, CFRange { location: 5, length: 9 });
        assert_eq!(decode(&range), Some(AxValue::Range { location: 5, length: 9 }));
        // The marker AX uses for "this attribute is missing" decodes to nothing.
        let missing = ax_value(AXValueType::AXError, crate::error::code::ATTRIBUTE_UNSUPPORTED);
        assert_eq!(decode(&missing), None);

        let url = CFURL::from_file_path("/tmp/some file.txt").expect("file url");
        match decode(&cf(url)) {
            Some(AxValue::Url(u)) => assert!(u.starts_with("file:///tmp/some%20file.txt"), "{u}"),
            other => panic!("{other:?}"),
        }

        let list = CFArray::from_objects(&[&*CFString::from_str("a"), &*CFString::from_str("b")]);
        let untyped: &CFArray = list.as_ref();
        assert_eq!(
            decode(untyped.as_ref()),
            Some(AxValue::List(vec![AxValue::String("a".into()), AxValue::String("b".into())]))
        );
        assert_eq!(items(untyped).count(), 2);
        assert!(item(untyped, 2).is_none() && item(untyped, -1).is_none());
    }

    #[test]
    fn ranged_read_arguments_saturate() {
        assert_eq!(clamp_index(0), 0);
        assert_eq!(clamp_index(513), 513);
        assert_eq!(clamp_index(usize::MAX), isize::MAX);
        assert_eq!(clamp_index(usize::MAX - 1), isize::MAX, "max_children + 1 with a huge cap");
    }

    #[test]
    fn value_kinds() {
        assert_eq!(value_kind(&cf(CFString::from_str("x"))), ValueKind::String);
        assert_eq!(value_kind(&cf(CFNumber::new_i64(1))), ValueKind::Int);
        assert_eq!(value_kind(&cf(CFNumber::new_f64(1.0))), ValueKind::Float);
        assert_eq!(value_kind(CFBoolean::new(true).as_ref()), ValueKind::Bool);
    }

    #[test]
    fn element_handles_compare_by_identity_of_the_ui_element() {
        use std::collections::HashSet;
        let me = std::process::id() as Pid;
        let (a, b, other) =
            (AxElement::application(me), AxElement::application(me), AxElement::application(1));
        assert_eq!(a, b, "two references to the same element are equal");
        assert_ne!(a, other);
        let set: HashSet<AxElement> = [a.clone(), b, other].into_iter().collect();
        assert_eq!(set.len(), 2, "and hash alike");
        assert_eq!(a.pid(), Ok(me));
        assert_eq!(a.window_id(), None, "an application element is not a window");
        // Resolved at run time; present on every macOS this crate supports (a failure here
        // means the name passed to dlsym is wrong, or Apple finally removed the call).
        assert!(get_window_fn().is_some(), "_AXUIElementGetWindow not found by dlsym");
        assert!(AxElement::from_cf(a.as_cf()).is_some());
        assert!(AxElement::from_cf(&cf(CFString::from_str("x"))).is_none());
        assert!(elements(&cf(CFString::from_str("x"))).is_none());
    }

    #[test]
    fn calls_without_permission_fail_with_api_disabled() {
        if is_trusted() {
            return;
        }
        // Another process's element (the window owner in front, else launchd): our own would
        // be answered in-process, without a permission check.
        let app = AxElement::application(frontmost_window_owner().unwrap_or(1));
        let role = CFString::from_static_str("AXRole");
        let names = CFArray::from_objects(&[&*role]);
        let codes = [
            app.copy_attribute(&role).err(),
            app.copy_multiple(names.as_ref()).err(),
            app.action_names().err(),
            AxElement::system_wide().element_at(20.0, 10.0).err(),
        ];
        eprintln!("untrusted AX calls returned {codes:?}");
        // "API disabled" normally; while the screen is locked the same calls are refused with
        // "cannot complete" (and the hit-test with a plain failure) instead.
        use crate::error::code::{API_DISABLED, CANNOT_COMPLETE, FAILURE};
        assert!(
            codes.iter().all(|c| matches!(*c, Some(API_DISABLED | CANNOT_COMPLETE | FAILURE))),
            "{codes:?}"
        );
    }

    #[test]
    fn window_server_queries_need_no_permission() {
        let displays = screens();
        if displays.is_empty() {
            // CoreGraphics knows of no display at all: a headless session.
            eprintln!("no display; display checks skipped");
        } else {
            assert!(displays.iter().all(|d| d.width > 0.0 && d.height > 0.0));
            assert!(displays.iter().any(|d| d.x == 0.0 && d.y == 0.0), "the main display sits at the origin");
        }

        assert!(window_info(u32::MAX - 7).is_none());
        if let Some(pid) = frontmost_window_owner() {
            assert!(process_exists(pid));
        }
        assert!(process_exists(std::process::id() as Pid));
        assert!(!process_exists(0) && !process_exists(-1) && !process_exists(99_999_999));
    }

    #[test]
    fn cannot_complete_is_retried_once_after_connecting() {
        use crate::error::code::{CANNOT_COMPLETE, NO_VALUE};
        use std::cell::Cell;
        // Fails until "connected", the way the system-wide element does.
        let connected = Cell::new(false);
        let calls = Cell::new(0);
        let op = || {
            calls.set(calls.get() + 1);
            if connected.get() {
                Ok(7)
            } else {
                Err(CANNOT_COMPLETE)
            }
        };
        let connect = || {
            connected.set(true);
            true
        };
        assert_eq!(retry_once_connected(op, connect), Ok(7));
        assert_eq!(calls.get(), 2);
        // Already connected: a "cannot complete" is the application's answer, not retried.
        connected.set(false);
        calls.set(0);
        assert_eq!(retry_once_connected(op, || false), Err(CANNOT_COMPLETE));
        assert_eq!(calls.get(), 1);
        // Other failures are never retried, and connecting is not even attempted.
        assert_eq!(retry_once_connected(|| Err::<i32, _>(NO_VALUE), || unreachable!()), Err(NO_VALUE));
        // The real connection is opened once per process.
        let first = connect_window_server();
        assert!(!connect_window_server(), "a second call does nothing");
        let _ = first;
    }
}
