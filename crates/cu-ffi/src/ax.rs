//! Accessibility: tree snapshots, selector and fuzzy queries, and element actions.

use std::ffi::{c_char, CString};

use cu_core::{Element, ElementId, Error, Point, Result, Tree, TreeOptions};
use cu_query::{ElementPath, FuzzyOptions, Selector};

use crate::computer::{computer, cu_computer_t};
use crate::error::{cu_status_t, guard, invalid, to_cstring};
use crate::memory::{
    borrow, check_out, destroy, handle_out, impl_handle, init_out, json_out, parse_json, str_arg, string_out,
};
use crate::types::{cu_point_t, cu_rect_t, cu_tree_options_t};

/// A snapshot of an application's accessibility tree. Created by `cu_tree_capture` or
/// `cu_tree_from_json`; released with `cu_tree_destroy`.
///
/// Thread-safety: immutable, so any number of threads may query the same tree at once.
/// `cu_tree_destroy` must not race with other calls on the same handle. A tree owns its data
/// and stays valid after its computer is destroyed; the element ids inside it are only
/// meaningful to the computer that produced it, and only until the UI changes.
pub struct cu_tree_t {
    _opaque: [u8; 0],
}
impl_handle!(cu_tree_t, Tree, 0x4355_5452);

/// Facts about a tree snapshot.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct cu_tree_info_t {
    /// Number of elements in the snapshot.
    pub node_count: usize,
    /// Process id of the application the tree belongs to.
    pub pid: i32,
    /// True when a depth, node or time limit cut the walk short.
    pub truncated: bool,
}

pub(crate) struct MatchData {
    element_id: Option<CString>,
    role: CString,
    label: Option<CString>,
    path: CString,
    frame: Option<cu_core::Rect>,
    score: f32,
    enabled: bool,
    focused: bool,
}

impl MatchData {
    fn new(element: &Element, path: &ElementPath, score: f32) -> Self {
        MatchData {
            element_id: element.id.as_ref().map(|id| to_cstring(id.as_str())),
            role: to_cstring(element.role.as_str()),
            label: element.label().map(to_cstring),
            path: to_cstring(path.to_string()),
            frame: element.frame,
            score,
            enabled: element.enabled,
            focused: element.focused,
        }
    }
}

/// The result list of a query. Created by `cu_tree_query`, `cu_tree_find` or `cu_query`;
/// released with `cu_matches_destroy`.
///
/// Thread-safety: immutable; concurrent reads are fine, `cu_matches_destroy` must not race
/// with them. The list owns copies of everything it exposes, so it may outlive its tree.
pub struct cu_matches_t {
    _opaque: [u8; 0],
}
impl_handle!(cu_matches_t, Vec<MatchData>, 0x4355_4d41);

/// One element found by a query.
///
/// Ownership: every string is borrowed from the `cu_matches_t` it came from — valid until
/// `cu_matches_destroy`, never to be freed or modified.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct cu_match_t {
    /// Element id for `cu_element_*` calls and `press` / `set_value` actions; NULL if the
    /// backend gave the element no handle.
    pub element_id: *const c_char,
    /// Accessibility role, e.g. `"AXButton"`.
    pub role: *const c_char,
    /// Best human-readable label (title, else description, else value); NULL if none.
    pub label: *const c_char,
    /// Index path of the element inside its tree, e.g. `"/0/1"`; see `cu_tree_selector_for`.
    pub path: *const c_char,
    /// Frame in global points; zeros unless `has_frame`.
    pub frame: cu_rect_t,
    /// Centre of `frame` — where to click; zeros unless `has_frame`.
    pub center: cu_point_t,
    /// Match confidence in 0..=1 for `cu_tree_find`; always 1 for selector queries.
    pub score: f32,
    pub has_frame: bool,
    pub enabled: bool,
    pub focused: bool,
}

/// Whether this process may use the accessibility API, written to `*out`. On a real Mac that
/// is the Accessibility permission in System Settings. Never prompts. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_ax_is_trusted(computer: *const cu_computer_t, out: *mut bool) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let c = unsafe { self::computer(computer) }?;
        unsafe { out.write(c.backend.accessibility.is_trusted()) };
        Ok(())
    })
}

/// Read an accessibility tree into a snapshot.
///
/// `options` may be NULL for the defaults (frontmost app, visible elements, no limits).
/// Needs the Accessibility permission on a real machine.
///
/// Ownership: `options` is borrowed for the call. `*out` receives a new tree for
/// `cu_tree_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_tree_capture(
    computer: *const cu_computer_t,
    options: *const cu_tree_options_t,
    out: *mut *mut cu_tree_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle, and NULL or
        // a readable options struct.
        unsafe { init_out(out, "out") }?;
        let c = unsafe { self::computer(computer) }?;
        let options = match unsafe { crate::types::read_tree_options(options) } {
            Some(o) => o.to_core()?,
            None => TreeOptions::default(),
        };
        let tree = c.backend.accessibility.tree(&options)?;
        unsafe { handle_out(out, tree) }
    })
}

/// Build a tree snapshot from JSON in the format `cu_tree_json` produces, e.g. one saved
/// earlier or received from another process, to query it offline.
///
/// Ownership: `json` is borrowed for the call. `*out` receives a new tree for
/// `cu_tree_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_tree_from_json(json: *const c_char, out: *mut *mut cu_tree_t) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let tree: Tree = parse_json(unsafe { str_arg(json, "json") }?, "json")?;
        unsafe { handle_out(out, tree) }
    })
}

/// Destroy a tree handle. NULL is ignored.
///
/// Ownership: consumes the handle. Must not race with other calls on the same handle.
#[no_mangle]
pub unsafe extern "C" fn cu_tree_destroy(tree: *mut cu_tree_t) {
    // SAFETY: the caller passes NULL or a live handle nobody else is using.
    unsafe { destroy(tree) }
}

/// Node count, owning pid and truncation flag of a tree, written to `*out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_tree_info(tree: *const cu_tree_t, out: *mut cu_tree_info_t) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and storage for one struct.
        let t = unsafe { borrow(tree) }?;
        let info = cu_tree_info_t { node_count: t.root.count(), pid: t.pid, truncated: t.truncated };
        unsafe { out.write(info) };
        Ok(())
    })
}

/// The whole tree as JSON:
/// `{"pid":4242,"app_name":"MockApp","root":{"id":"...","role":"AXApplication","title":"...",
/// "frame":{"x":0,"y":0,"width":10,"height":10},"enabled":true,"actions":["AXPress"],
/// "children":[...]},"truncated":false}`.
///
/// This is the raw tree and can be large; prefer `cu_observation_text` for something to show
/// a language model.
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_tree_json(tree: *const cu_tree_t, out: *mut *mut c_char) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        unsafe { json_out(out, borrow(tree)?) }
    })
}

fn query(tree: &Tree, selector: &str) -> Result<Vec<MatchData>> {
    let selector = Selector::parse(selector).map_err(Error::from)?;
    Ok(selector.select_all(tree).iter().map(|m| MatchData::new(m.element, &m.path, 1.0)).collect())
}

/// Find every element matching a selector, in document order.
///
/// Selectors read like CSS for accessibility trees: `button[title="OK"]:enabled`,
/// `window[title~="mock"] textfield`, `#identifier`, `"Label"`, `button:nth(2)`. No match is
/// not an error: the list is simply empty. A malformed selector is `CU_ERR_INVALID_ARGUMENT`
/// with the position of the problem in the message.
///
/// Ownership: `selector` is borrowed for the call. `*out` receives a new list for
/// `cu_matches_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_tree_query(
    tree: *const cu_tree_t,
    selector: *const c_char,
    out: *mut *mut cu_matches_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle and a
        // NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let matches = query(unsafe { borrow(tree) }?, unsafe { str_arg(selector, "selector") }?)?;
        unsafe { handle_out(out, matches) }
    })
}

/// Rank a tree's elements against a loose description such as `"ok button"` or `"search"`,
/// best first, each with a `score` in 0..=1. `limit` caps the number of results (0 = 10).
///
/// Ownership: `description` is borrowed for the call. `*out` receives a new list for
/// `cu_matches_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_tree_find(
    tree: *const cu_tree_t,
    description: *const c_char,
    limit: usize,
    out: *mut *mut cu_matches_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle and a
        // NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let tree = unsafe { borrow(tree) }?;
        let description = unsafe { str_arg(description, "description") }?;
        let mut options = FuzzyOptions::default();
        if limit != 0 {
            // More results than elements is meaningless; the cap keeps any pre-sizing sane.
            options.limit = limit.min(100_000);
        }
        let matches: Vec<MatchData> = cu_query::find_best_with(tree, description, &options)
            .iter()
            .map(|c| MatchData::new(c.element, &c.path, c.score))
            .collect();
        unsafe { handle_out(out, matches) }
    })
}

/// Generate a selector that matches exactly the element at `path` (a `cu_match_t.path`) in
/// this tree — a stable way to find the same element again in a later snapshot.
///
/// Ownership: `path` is borrowed for the call; `*out` receives a string to release with
/// `cu_string_free`. Returns `CU_ERR_NOT_FOUND` if the path does not exist. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_tree_selector_for(
    tree: *const cu_tree_t,
    path: *const c_char,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle and a
        // NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let tree = unsafe { borrow(tree) }?;
        let text = unsafe { str_arg(path, "path") }?;
        let path: ElementPath =
            text.parse().map_err(|_| invalid(format!("`path` {text:?} is not an element path like /0/1")))?;
        let selector = cu_query::selector_for(tree, &path)
            .ok_or_else(|| Error::NotFound(format!("no element at path {text}")))?;
        unsafe { string_out(out, selector.to_string()) }
    })
}

/// Read the frontmost application's tree and run a selector against it in one call. See
/// `cu_tree_query`; use `cu_tree_capture` + `cu_tree_query` to run several queries against
/// one snapshot.
///
/// Ownership: `selector` is borrowed for the call. `*out` receives a new list for
/// `cu_matches_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_query(
    computer: *const cu_computer_t,
    selector: *const c_char,
    out: *mut *mut cu_matches_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle and a
        // NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let c = unsafe { self::computer(computer) }?;
        let selector = unsafe { str_arg(selector, "selector") }?;
        // Parse first so a typo costs no tree walk.
        Selector::parse(selector).map_err(Error::from)?;
        let tree = c.backend.accessibility.tree(&TreeOptions::default())?;
        unsafe { handle_out(out, query(&tree, selector)?) }
    })
}

/// Number of entries in a match list, written to `*out`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_matches_count(matches: *const cu_matches_t, out: *mut usize) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let m = unsafe { borrow(matches) }?;
        unsafe { out.write(m.len()) };
        Ok(())
    })
}

/// Copy entry `index` (0-based) of a match list into `*out`.
///
/// Ownership: the strings in `*out` are borrowed from `matches` and valid until
/// `cu_matches_destroy`. Returns `CU_ERR_INVALID_ARGUMENT` if `index` is out of range.
/// Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_matches_get(
    matches: *const cu_matches_t,
    index: usize,
    out: *mut cu_match_t,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and storage for one struct.
        let list = unsafe { borrow(matches) }?;
        let m = list
            .get(index)
            .ok_or_else(|| invalid(format!("match index {index} is out of range (count {})", list.len())))?;
        let optional = |s: &Option<CString>| s.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        let value = cu_match_t {
            element_id: optional(&m.element_id),
            role: m.role.as_ptr(),
            label: optional(&m.label),
            path: m.path.as_ptr(),
            frame: m.frame.map(Into::into).unwrap_or_default(),
            center: m.frame.map(|f| f.center().into()).unwrap_or_default(),
            score: m.score,
            has_frame: m.frame.is_some(),
            enabled: m.enabled,
            focused: m.focused,
        };
        unsafe { out.write(value) };
        Ok(())
    })
}

/// Destroy a match list. NULL is ignored.
///
/// Ownership: consumes the handle and invalidates every string obtained through
/// `cu_matches_get` on it. Must not race with other calls on the same handle.
#[no_mangle]
pub unsafe extern "C" fn cu_matches_destroy(matches: *mut cu_matches_t) {
    // SAFETY: the caller passes NULL or a live handle nobody else is using.
    unsafe { destroy(matches) }
}

/// Borrow an element-id argument.
///
/// # Safety
/// `id` must be NULL or a NUL-terminated string.
unsafe fn element_id(id: *const c_char) -> Result<ElementId> {
    // SAFETY: forwarded contract.
    let id = unsafe { str_arg(id, "element_id") }?;
    if id.is_empty() {
        return Err(invalid("`element_id` is empty"));
    }
    Ok(ElementId::new(id))
}

/// Re-read one element by id as JSON (same shape as a node of `cu_tree_json`, without
/// children). Returns `CU_ERR_STALE_ELEMENT` if the element is gone.
///
/// Ownership: `element_id` is borrowed; `*out` receives a string for `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_element_json(
    computer: *const cu_computer_t,
    element_id: *const c_char,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle and a
        // NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let c = unsafe { self::computer(computer) }?;
        let element = c.backend.accessibility.element(&unsafe { self::element_id(element_id) }?)?;
        unsafe { json_out(out, &element) }
    })
}

/// The current frame of an element in global points, written to `*out`. Returns
/// `CU_ERR_NOT_FOUND` if the element has no frame, `CU_ERR_STALE_ELEMENT` if it is gone.
///
/// Ownership: `element_id` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_element_frame(
    computer: *const cu_computer_t,
    element_id: *const c_char,
    out: *mut cu_rect_t,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle, a NUL-terminated string and writable storage.
        let c = unsafe { self::computer(computer) }?;
        let id = unsafe { self::element_id(element_id) }?;
        let frame = c
            .backend
            .accessibility
            .element(&id)?
            .frame
            .ok_or_else(|| Error::NotFound(format!("element {id} has no frame")))?;
        unsafe { out.write(frame.into()) };
        Ok(())
    })
}

/// The deepest element at a global point, as JSON (no children).
///
/// Ownership: `*out` receives a string for `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_element_at_json(
    computer: *const cu_computer_t,
    x: f64,
    y: f64,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        let c = unsafe { self::computer(computer) }?;
        let element = c.backend.accessibility.element_at(Point::new(x, y))?;
        unsafe { json_out(out, &element) }
    })
}

/// The element with keyboard focus, as JSON (no children). `CU_ERR_NOT_FOUND` if nothing is focused.
///
/// Ownership: `*out` receives a string for `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_focused_element_json(
    computer: *const cu_computer_t,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        let c = unsafe { self::computer(computer) }?;
        let element = c.backend.accessibility.focused_element()?;
        unsafe { json_out(out, &element) }
    })
}

/// Press an element (the `AXPress` accessibility action) without moving the mouse.
///
/// Ownership: `element_id` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_element_press(
    computer: *const cu_computer_t,
    element_id: *const c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let c = unsafe { self::computer(computer) }?;
        c.backend.accessibility.perform_action(&unsafe { self::element_id(element_id) }?, "AXPress")
    })
}

/// Perform a named accessibility action on an element, e.g. `"AXShowMenu"`, `"AXIncrement"`.
/// The actions an element supports are listed in its JSON. `CU_ERR_UNSUPPORTED` if it has no
/// such action.
///
/// Ownership: both strings are borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_element_perform(
    computer: *const cu_computer_t,
    element_id: *const c_char,
    action: *const c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle and NUL-terminated strings.
        let c = unsafe { self::computer(computer) }?;
        let id = unsafe { self::element_id(element_id) }?;
        c.backend.accessibility.perform_action(&id, unsafe { str_arg(action, "action") }?)
    })
}

/// Set an element's value through accessibility (e.g. replace a text field's contents).
///
/// Ownership: both strings are borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_element_set_value(
    computer: *const cu_computer_t,
    element_id: *const c_char,
    value: *const c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle and NUL-terminated strings.
        let c = unsafe { self::computer(computer) }?;
        let id = unsafe { self::element_id(element_id) }?;
        c.backend.accessibility.set_value(&id, unsafe { str_arg(value, "value") }?)
    })
}

/// Give an element keyboard focus through accessibility.
///
/// Ownership: `element_id` is borrowed for the call. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_element_focus(
    computer: *const cu_computer_t,
    element_id: *const c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes a live handle and a NUL-terminated string.
        let c = unsafe { self::computer(computer) }?;
        c.backend.accessibility.focus(&unsafe { self::element_id(element_id) }?)
    })
}
