//! COM plumbing: apartments, the `IUIAutomation` object and its cache requests, and decoding
//! cached property values. Every `unsafe` call into COM lives here or in the other files of
//! this module, each with its justification.

use std::cell::Cell;
use std::sync::Once;
use std::time::Duration;

use ::windows::core::{Interface, BSTR};
use ::windows::Win32::Foundation::RECT;
use ::windows::Win32::System::Com::{
    CoCreateInstance, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, SAFEARRAY,
};
use ::windows::Win32::System::Variant::{VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I4, VT_R8};
use ::windows::Win32::UI::Accessibility::*;
use cu_core::{Error, Rect};

use crate::uia::{self, property, Patterns, UiaProps};

/// A COM interface pointer that may cross threads.
///
/// UI Automation client objects (`IUIAutomation`, elements, cache requests, patterns) are
/// free-threaded: they live in the multithreaded apartment and aggregate the free-threaded
/// marshaler. This crate only ever calls them from MTA threads (see [`ensure_mta`] and
/// [`run_mta`]), which is what makes sharing them sound.
#[derive(Clone, PartialEq, Eq)]
pub struct Agile<T>(pub T);

// SAFETY: see the type docs — free-threaded UIA objects, only used from MTA threads.
unsafe impl<T> Send for Agile<T> {}
// SAFETY: as above; the objects are internally synchronised.
unsafe impl<T> Sync for Agile<T> {}

impl<T> std::ops::Deref for Agile<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

struct Apartment {
    /// This thread is in the MTA (we joined it, or it already was).
    mta: bool,
    /// We called `CoInitializeEx` successfully and owe a `CoUninitialize`.
    owned: bool,
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances the successful `CoInitializeEx` made on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}

thread_local! {
    static APARTMENT: Apartment = join_mta();
    static CHECKED: Cell<Option<bool>> = const { Cell::new(None) };
}

fn join_mta() -> Apartment {
    static KEEP_MTA: Once = Once::new();
    KEEP_MTA.call_once(|| {
        // Keep the MTA alive for the life of the process, so walker threads that come and go
        // never tear it down (and with it every UIA object). The cookie is deliberately leaked.
        // SAFETY: plain COM call without preconditions.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
    // SAFETY: initialising COM on the current thread; balanced in `Apartment::drop`.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // S_OK / S_FALSE: in the MTA. RPC_E_CHANGED_MODE: the thread is single-threaded.
    Apartment { mta: hr.is_ok(), owned: hr.is_ok() }
}

/// Make sure the calling thread is in the multithreaded apartment, joining it if the thread
/// has not initialised COM yet. Returns `false` for a thread that is already single-threaded
/// (an STA, e.g. a UI thread): UIA calls must then be made from another thread.
pub fn ensure_mta() -> bool {
    CHECKED.with(|checked| match checked.get() {
        Some(mta) => mta,
        None => {
            let mta = APARTMENT.with(|a| a.mta);
            checked.set(Some(mta));
            mta
        }
    })
}

/// Run `f` on an MTA thread: the calling thread when it is (or can join) the MTA, else a
/// short-lived helper thread. UI Automation clients belong in the MTA; calling it from an STA
/// that owns windows can deadlock.
pub fn run_mta<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    if ensure_mta() {
        return f();
    }
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            ensure_mta();
            f()
        });
        worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// Convert a COM error to a [`cu_core::Error`].
pub fn error(e: &::windows::core::Error, what: &str, timeout: Duration) -> Error {
    uia::hresult_error(e.code().0, what, timeout)
}

/// Tree scopes, as the raw values `TreeScope` takes.
pub const SCOPE_ELEMENT: TreeScope = TreeScope_Element;
pub const SCOPE_CHILDREN: TreeScope = TreeScope_Children;
pub const SCOPE_SUBTREE: TreeScope = TreeScope_Subtree;

/// The shared UI Automation client: one `IUIAutomation` plus the cache requests every read
/// uses, built once.
pub struct Uia {
    pub automation: IUIAutomation,
    pub root: IUIAutomationElement,
    pub control_view: IUIAutomationCondition,
    pub walker: IUIAutomationTreeWalker,
    /// Every element property, element scope: one element per round trip.
    pub element: IUIAutomationCacheRequest,
    /// Every element property for the children of an element (not the element itself).
    pub children: IUIAutomationCacheRequest,
    /// Every element property for an element and its whole control-view subtree.
    pub subtree: IUIAutomationCacheRequest,
    /// Every element property plus the control patterns actions use.
    pub action: IUIAutomationCacheRequest,
    /// The few properties that identify an element (events, path finding).
    pub identity: IUIAutomationCacheRequest,
    /// [`element`](Self::element) plus `IsControlElement`, for windows read one by one by
    /// the classic-window path (which must know whether the control view shows them).
    pub classic_element: IUIAutomationCacheRequest,
    /// [`subtree`](Self::subtree) plus `IsControlElement`, likewise.
    pub classic_subtree: IUIAutomationCacheRequest,
}

// SAFETY: every field is a free-threaded UIA object (see `Agile`), and `Uia` is only used from
// MTA threads.
unsafe impl Send for Uia {}
// SAFETY: as above.
unsafe impl Sync for Uia {}

/// Properties of [`Uia::identity`].
const IDENTITY_PROPERTIES: &[i32] =
    &[property::RUNTIME_ID, property::PROCESS_ID, property::CONTROL_TYPE, property::NATIVE_WINDOW_HANDLE];

/// Patterns cached by [`Uia::action`].
const ACTION_PATTERNS: &[i32] = &[
    uia::pattern::INVOKE,
    uia::pattern::VALUE,
    uia::pattern::RANGE_VALUE,
    uia::pattern::EXPAND_COLLAPSE,
    uia::pattern::WINDOW,
    uia::pattern::SELECTION_ITEM,
    uia::pattern::TOGGLE,
    uia::pattern::SCROLL_ITEM,
    uia::pattern::LEGACY_IACCESSIBLE,
];

impl Uia {
    /// Create the client (`CUIAutomation8`, falling back to `CUIAutomation` before Windows 8)
    /// with the given provider timeouts. Must be called on an MTA thread.
    pub fn new(connection_timeout: Duration, transaction_timeout: Duration) -> ::windows::core::Result<Self> {
        // SAFETY: COM is initialised on this (MTA) thread by the caller; the CLSIDs are the
        // documented UI Automation client classes and the results are owned interfaces.
        unsafe {
            let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .or_else(|_| CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER))?;
            if let Ok(two) = automation.cast::<IUIAutomation2>() {
                let ms = |d: Duration| d.as_millis().clamp(1, u128::from(u32::MAX)) as u32;
                let _ = two.SetConnectionTimeout(ms(connection_timeout));
                let _ = two.SetTransactionTimeout(ms(transaction_timeout));
            }
            let control_view = automation.ControlViewCondition()?;
            let walker = automation.ControlViewWalker()?;
            let build = |scope: TreeScope, properties: &[i32], patterns: &[i32]| {
                let request = automation.CreateCacheRequest()?;
                for &p in properties {
                    request.AddProperty(UIA_PROPERTY_ID(p))?;
                }
                for &p in patterns {
                    request.AddPattern(UIA_PATTERN_ID(p))?;
                }
                request.SetTreeScope(scope)?;
                request.SetTreeFilter(&control_view)?;
                ::windows::core::Result::Ok(request)
            };
            let identity = build(SCOPE_ELEMENT, IDENTITY_PROPERTIES, &[])?;
            // Read with the identity request, so its runtime id is cached.
            let root = automation.GetRootElementBuildCache(&identity)?;
            let mut classic = uia::ELEMENT_PROPERTIES.to_vec();
            classic.push(property::IS_CONTROL_ELEMENT);
            Ok(Self {
                classic_element: build(SCOPE_ELEMENT, &classic, &[])?,
                classic_subtree: build(SCOPE_SUBTREE, &classic, &[])?,
                element: build(SCOPE_ELEMENT, uia::ELEMENT_PROPERTIES, &[])?,
                children: build(SCOPE_CHILDREN, uia::ELEMENT_PROPERTIES, &[])?,
                subtree: build(SCOPE_SUBTREE, uia::ELEMENT_PROPERTIES, &[])?,
                action: build(SCOPE_ELEMENT, uia::ELEMENT_PROPERTIES, ACTION_PATTERNS)?,
                identity,
                automation,
                root,
                control_view,
                walker,
            })
        }
    }

    /// A condition matching elements of one process.
    pub fn process_condition(&self, pid: i32) -> ::windows::core::Result<IUIAutomationCondition> {
        // SAFETY: plain COM calls on live interfaces.
        unsafe {
            let by_pid =
                self.automation.CreatePropertyCondition(UIA_ProcessIdPropertyId, &VARIANT::from(pid))?;
            self.automation.CreateAndCondition(&by_pid, &self.control_view)
        }
    }

    /// The top-level windows of a process (children of the desktop), front to back, read
    /// with `request` — one round trip.
    pub fn windows_of(
        &self,
        pid: i32,
        request: &IUIAutomationCacheRequest,
    ) -> ::windows::core::Result<Vec<IUIAutomationElement>> {
        let condition = self.process_condition(pid)?;
        // SAFETY: plain COM call on live interfaces.
        let found = unsafe { self.root.FindAllBuildCache(SCOPE_CHILDREN, &condition, request) };
        Ok(array(found.ok().as_ref()))
    }

    /// The control-view children of an element, read with `request` — one round trip.
    pub fn children_of(
        &self,
        element: &IUIAutomationElement,
        request: &IUIAutomationCacheRequest,
    ) -> ::windows::core::Result<Vec<IUIAutomationElement>> {
        // SAFETY: plain COM call on live interfaces.
        let found = unsafe { element.FindAllBuildCache(SCOPE_CHILDREN, &self.control_view, request) }?;
        Ok(array(Some(&found)))
    }
}

/// The elements of a UIA element array (an absent array is empty).
pub fn array(found: Option<&IUIAutomationElementArray>) -> Vec<IUIAutomationElement> {
    let Some(found) = found else { return Vec::new() };
    // SAFETY: plain COM calls on a live array; indices are within its length.
    unsafe {
        let n = found.Length().unwrap_or(0).max(0);
        (0..n).filter_map(|i| found.GetElement(i).ok()).collect()
    }
}

/// The cached children of an element whose subtree was cached (`None` when no children were
/// cached for it, which for a subtree-cached element means it has none).
pub fn cached_children(element: &IUIAutomationElement) -> Vec<IUIAutomationElement> {
    // SAFETY: plain COM call; a null array (no cached children) comes back as an error.
    let found = unsafe { element.GetCachedChildren() };
    array(found.ok().as_ref())
}

/// A decoded cached property value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Str(String),
    Bool(bool),
    Int(i32),
    Float(f64),
    Ints(Vec<i32>),
    /// The element does not support the property (or the type is not one this crate reads).
    None,
}

/// Read a SAFEARRAY of 32-bit integers (a runtime id).
///
/// # Safety
/// `array` must be null or point to a valid SAFEARRAY that stays alive during the call.
pub unsafe fn ints_of(array: *const SAFEARRAY) -> Vec<i32> {
    // SAFETY: the caller guarantees validity; only one-dimensional arrays of 4-byte elements
    // are read, `cElements` of them from `pvData`.
    unsafe {
        let Some(a) = array.as_ref() else { return Vec::new() };
        if a.cDims != 1 || a.cbElements != 4 || a.pvData.is_null() {
            return Vec::new();
        }
        let n = a.rgsabound[0].cElements as usize;
        std::slice::from_raw_parts(a.pvData as *const i32, n).to_vec()
    }
}

/// Decode a VARIANT holding a UIA property value.
pub fn decode(v: &VARIANT) -> Value {
    // SAFETY: each union field is read only when `vt` says it holds that type; the VARIANT is
    // owned by the caller for the duration of the call.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        let vt = inner.vt;
        if vt == VT_BSTR {
            Value::Str(inner.Anonymous.bstrVal.to_string())
        } else if vt == VT_BOOL {
            Value::Bool(inner.Anonymous.boolVal.0 != 0)
        } else if vt == VT_I4 {
            Value::Int(inner.Anonymous.lVal)
        } else if vt == VT_R8 {
            Value::Float(inner.Anonymous.dblVal)
        } else if vt.0 == (VT_ARRAY.0 | VT_I4.0) {
            Value::Ints(ints_of(inner.Anonymous.parray))
        } else {
            Value::None
        }
    }
}

/// One cached property of an element.
pub fn cached(element: &IUIAutomationElement, id: i32) -> Value {
    // SAFETY: reads the element's in-process cache; no cross-process call.
    match unsafe { element.GetCachedPropertyValue(UIA_PROPERTY_ID(id)) } {
        Ok(v) => decode(&v),
        Err(_) => Value::None,
    }
}

fn string(element: &IUIAutomationElement, id: i32) -> String {
    match cached(element, id) {
        Value::Str(s) => s,
        _ => String::new(),
    }
}

fn boolean(element: &IUIAutomationElement, id: i32) -> Option<bool> {
    match cached(element, id) {
        Value::Bool(b) => Some(b),
        _ => None,
    }
}

fn int(element: &IUIAutomationElement, id: i32) -> Option<i32> {
    match cached(element, id) {
        Value::Int(i) => Some(i),
        _ => None,
    }
}

/// The cached runtime id (empty if it was not cached).
pub fn runtime_id(element: &IUIAutomationElement) -> Vec<i32> {
    match cached(element, property::RUNTIME_ID) {
        Value::Ints(ids) => ids,
        _ => Vec::new(),
    }
}

/// The cached process id (0 if it was not cached).
pub fn process_id(element: &IUIAutomationElement) -> i32 {
    int(element, property::PROCESS_ID).unwrap_or(0)
}

/// The cached control type (0 if it was not cached).
pub fn control_type(element: &IUIAutomationElement) -> i32 {
    int(element, property::CONTROL_TYPE).unwrap_or(0)
}

/// The cached `IsControlElement` (`true` when it was not cached).
pub fn is_control_element(element: &IUIAutomationElement) -> bool {
    boolean(element, property::IS_CONTROL_ELEMENT).unwrap_or(true)
}

/// The cached native window handle (0 for elements that are not windows).
pub fn native_window(element: &IUIAutomationElement) -> isize {
    // SAFETY: reads the in-process cache.
    unsafe { element.CachedNativeWindowHandle() }.map_or(0, |h| h.0 as isize)
}

/// Every property [`UiaProps`] holds, from an element read with one of the full requests.
/// Pattern-specific values are only looked at when the pattern is available.
pub fn props(element: &IUIAutomationElement) -> UiaProps {
    let mut patterns = Patterns::default();
    for (pattern, id) in Patterns::AVAILABILITY {
        if boolean(element, id) == Some(true) {
            patterns.insert(pattern);
        }
    }
    // SAFETY: reads the in-process cache.
    let bounds = unsafe { element.CachedBoundingRectangle() }.ok().map(|r: RECT| {
        Rect::new(
            f64::from(r.left),
            f64::from(r.top),
            f64::from(r.right - r.left),
            f64::from(r.bottom - r.top),
        )
    });
    let has = |p| patterns.contains(p);
    UiaProps {
        control_type: control_type(element),
        name: string(element, property::NAME),
        automation_id: string(element, property::AUTOMATION_ID),
        class_name: string(element, property::CLASS_NAME),
        help_text: string(element, property::HELP_TEXT),
        full_description: string(element, property::FULL_DESCRIPTION),
        bounds,
        enabled: boolean(element, property::IS_ENABLED).unwrap_or(true),
        focused: boolean(element, property::HAS_KEYBOARD_FOCUS).unwrap_or(false),
        offscreen: boolean(element, property::IS_OFFSCREEN).unwrap_or(false),
        password: boolean(element, property::IS_PASSWORD).unwrap_or(false),
        value: has(Patterns::VALUE)
            .then(|| match cached(element, property::VALUE_VALUE) {
                Value::Str(s) => Some(s),
                _ => None,
            })
            .flatten(),
        value_read_only: has(Patterns::VALUE)
            && boolean(element, property::VALUE_IS_READ_ONLY).unwrap_or(false),
        range_value: has(Patterns::RANGE_VALUE)
            .then(|| match cached(element, property::RANGE_VALUE_VALUE) {
                Value::Float(f) => Some(f),
                Value::Int(i) => Some(f64::from(i)),
                _ => None,
            })
            .flatten(),
        range_read_only: has(Patterns::RANGE_VALUE)
            && boolean(element, property::RANGE_VALUE_IS_READ_ONLY).unwrap_or(false),
        toggle_state: has(Patterns::TOGGLE).then(|| int(element, property::TOGGLE_STATE)).flatten(),
        expand_state: has(Patterns::EXPAND_COLLAPSE)
            .then(|| int(element, property::EXPAND_COLLAPSE_STATE))
            .flatten(),
        selected: has(Patterns::SELECTION_ITEM)
            .then(|| boolean(element, property::SELECTION_ITEM_IS_SELECTED))
            .flatten(),
        default_action: if has(Patterns::LEGACY) {
            string(element, property::LEGACY_IACCESSIBLE_DEFAULT_ACTION)
        } else {
            String::new()
        },
        patterns,
    }
}

/// A BSTR from a Rust string.
pub fn bstr(s: &str) -> BSTR {
    BSTR::from(s)
}
