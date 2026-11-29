//! LLM-ready observations: a few hundred tokens of indexed, actionable elements ("marks")
//! instead of a raw accessibility tree, and index → action resolution.

use std::ffi::c_char;

use cu_core::{Error, Result};
use cu_observe::{Coords, Format, Observation, ObserveOptions, Parts, RenderOptions};

use crate::ax::cu_tree_t;
use crate::computer::{computer, cu_computer_t};
use crate::error::{cu_status_t, guard, invalid};
use crate::memory::{
    borrow, check_out, destroy, handle_out, impl_handle, init_out, json_out, merge_options, opt_str_arg,
    string_out, Tagged,
};
use crate::types::{cu_point_t, cu_rect_t};

/// One observation of the screen: the frontmost app, its windows, and numbered marks for
/// everything an agent can act on. Created by `cu_observe` or `cu_tree_observe`; released
/// with `cu_observation_destroy`.
///
/// Thread-safety: immutable; concurrent reads are fine, `cu_observation_destroy` must not
/// race with them. It owns its data and may outlive the computer and tree it came from.
pub struct cu_observation_t(Tagged<Observation>);
impl_handle!(cu_observation_t, Observation, 0x4355_4f42);

/// Text layout of a rendered observation: one of the `CU_OBSERVE_*` values.
pub type cu_observe_format_t = u32;
/// Indented tree, `[12] button "Save" (focused)`. The default; structure plus targets.
pub const CU_OBSERVE_OUTLINE: cu_observe_format_t = 0;
/// One tab-separated line per element. Fewest tokens.
pub const CU_OBSERVE_COMPACT: cu_observe_format_t = 1;
/// A Markdown table.
pub const CU_OBSERVE_MARKDOWN: cu_observe_format_t = 2;
/// One short-keyed JSON object per line.
pub const CU_OBSERVE_JSON: cu_observe_format_t = 3;
/// HTML-like tags, `<button id=12>Save</button>`.
pub const CU_OBSERVE_HTML: cu_observe_format_t = 4;

fn format(format: cu_observe_format_t) -> Result<Format> {
    Ok(match format {
        CU_OBSERVE_OUTLINE => Format::Outline,
        CU_OBSERVE_COMPACT => Format::Compact,
        CU_OBSERVE_MARKDOWN => Format::Markdown,
        CU_OBSERVE_JSON => Format::Json,
        CU_OBSERVE_HTML => Format::Html,
        other => return Err(invalid(format!("unknown observation format {other}"))),
    })
}

/// A numbered, actionable element of an observation.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct cu_mark_t {
    /// The number shown in the rendered text, e.g. 12 for `[12] button "Save"`.
    pub index: u32,
    /// Frame in global points; zeros unless `has_frame`.
    pub frame: cu_rect_t,
    /// Where to click, in global points; zeros unless `has_point`.
    pub point: cu_point_t,
    pub has_frame: bool,
    pub has_point: bool,
    /// True if the mark has an element id (see `cu_observation_mark_element_id`).
    pub has_element: bool,
    /// True if it can be pressed through accessibility, without moving the mouse.
    pub pressable: bool,
    pub disabled: bool,
    pub focused: bool,
}

/// Observe the machine: read the frontmost app's accessibility tree, prune it, number the
/// interactive elements, and fall back to OCR when the tree is poor.
///
/// Missing permissions do not fail the call; the observation then carries less and says why
/// in its notes. `options_json` may be NULL for the balanced defaults, or a JSON object
/// overriding only the fields you care about, e.g. `{"ocr":"off"}`, `{"screenshot":true}`,
/// `{"max_windows":3,"tree":{"max_depth":40}}`.
///
/// Ownership: `options_json` is borrowed for the call. `*out` receives a new observation for
/// `cu_observation_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observe(
    computer: *const cu_computer_t,
    options_json: *const c_char,
    out: *mut *mut cu_observation_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle, and NULL or
        // a NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let c = unsafe { self::computer(computer) }?;
        let json = unsafe { opt_str_arg(options_json, "options_json") }?;
        let options = merge_options(ObserveOptions::default(), json, "options_json")?;
        let observation = cu_observe::observe(&c.backend, &options);
        unsafe { handle_out(out, observation) }
    })
}

/// Build an observation from a tree snapshot alone (no backend calls, no OCR), e.g. to
/// render a tree you captured earlier. `options_json` as for `cu_observe`.
///
/// Ownership: `options_json` is borrowed for the call. `*out` receives a new observation for
/// `cu_observation_destroy`; NULL on failure. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_tree_observe(
    tree: *const cu_tree_t,
    options_json: *const c_char,
    out: *mut *mut cu_observation_t,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle, and NULL or
        // a NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let tree = unsafe { borrow(tree) }?;
        let json = unsafe { opt_str_arg(options_json, "options_json") }?;
        let options = merge_options(ObserveOptions::default(), json, "options_json")?;
        let parts = Parts { tree: Some(tree.clone()), ..Parts::default() };
        unsafe { handle_out(out, Observation::from_parts(parts, &options)) }
    })
}

/// Destroy an observation. NULL is ignored.
///
/// Ownership: consumes the handle. Must not race with other calls on the same handle.
#[no_mangle]
pub unsafe extern "C" fn cu_observation_destroy(observation: *mut cu_observation_t) {
    // SAFETY: the caller passes NULL or a live handle nobody else is using.
    unsafe { destroy(observation) }
}

/// Render an observation as compact text for a language model:
///
/// ```text
/// app: MockApp
/// windows: "Mock Window"
/// window "Mock Window"
///   [1] textfield "Name"
///   [2] button "OK"
/// ```
///
/// `format` is a `CU_OBSERVE_*` value. `token_budget` keeps the output under roughly that many
/// tokens by dropping the least relevant elements (0 = no limit). `with_coordinates` adds
/// each mark's click point in global points. The bracketed numbers are mark indices for
/// `cu_observation_mark` and `cu_observation_click`.
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observation_text(
    observation: *const cu_observation_t,
    format: cu_observe_format_t,
    token_budget: usize,
    with_coordinates: bool,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        let observation = unsafe { borrow(observation) }?;
        let mut options = RenderOptions::new(self::format(format)?);
        options.token_budget = (token_budget != 0).then_some(token_budget);
        if with_coordinates {
            options.coords = Coords::Point;
        }
        unsafe { string_out(out, observation.render(&options).text) }
    })
}

/// Render with full control. `options_json` overrides fields of the default render options,
/// e.g. `{"format":"compact","coords":"frame","max_label":40,"max_elements":50,
/// "token_budget":800,"include_text":true}`. The result is JSON:
/// `{"text":"...","tokens":123,"marks_shown":10,"marks_total":12,...}`.
///
/// Ownership: `options_json` is borrowed (NULL = defaults); `*out` receives a string to
/// release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observation_render_json(
    observation: *const cu_observation_t,
    options_json: *const c_char,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, a live handle, and NULL or
        // a NUL-terminated string.
        unsafe { init_out(out, "out") }?;
        let observation = unsafe { borrow(observation) }?;
        let json = unsafe { opt_str_arg(options_json, "options_json") }?;
        // The per-format defaults depend on the format, so pick that up before merging.
        let format = match json.filter(|j| !j.trim().is_empty()) {
            Some(j) => serde_json::from_str::<serde_json::Value>(j)
                .ok()
                .and_then(|v| v.get("format").cloned())
                .map(|f| serde_json::from_value::<Format>(f).map_err(|e| invalid(format!("`format`: {e}"))))
                .transpose()?
                .unwrap_or_default(),
            None => Format::default(),
        };
        let options = merge_options(RenderOptions::new(format), json, "options_json")?;
        unsafe { json_out(out, &observation.render(&options)) }
    })
}

/// The whole observation as JSON: app, windows, focused element, every mark with its role,
/// label, frame, click point and element id, plus timings and notes. For programs; use
/// `cu_observation_text` for models.
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observation_json(
    observation: *const cu_observation_t,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        unsafe { json_out(out, borrow(observation)?) }
    })
}

/// Number of marks in an observation, written to `*out`. Mark indices are not necessarily
/// `0..count`; enumerate them with `cu_observation_mark_at`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observation_mark_count(
    observation: *const cu_observation_t,
    out: *mut usize,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and writable storage.
        let observation = unsafe { borrow(observation) }?;
        unsafe { out.write(observation.marks.len()) };
        Ok(())
    })
}

fn mark_out(mark: &cu_observe::Mark) -> cu_mark_t {
    cu_mark_t {
        index: mark.index,
        frame: mark.frame.map(Into::into).unwrap_or_default(),
        point: mark.point.map(Into::into).unwrap_or_default(),
        has_frame: mark.frame.is_some(),
        has_point: mark.point.is_some(),
        has_element: mark.id.is_some(),
        pressable: mark.pressable,
        disabled: mark.states.disabled,
        focused: mark.states.focused,
    }
}

fn mark(observation: &Observation, index: u32) -> Result<&cu_observe::Mark> {
    observation.mark(index).ok_or_else(|| Error::NotFound(format!("no mark [{index}] in this observation")))
}

/// Look up the mark a model referred to by number (the `[12]` in the rendered text).
/// Returns `CU_ERR_NOT_FOUND` if there is no such mark. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observation_mark(
    observation: *const cu_observation_t,
    index: u32,
    out: *mut cu_mark_t,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and storage for one struct.
        let value = mark_out(mark(unsafe { borrow(observation) }?, index)?);
        unsafe { out.write(value) };
        Ok(())
    })
}

/// The `position`-th mark in reading order (0-based, below `cu_observation_mark_count`), for
/// enumerating marks. Returns `CU_ERR_INVALID_ARGUMENT` if out of range. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observation_mark_at(
    observation: *const cu_observation_t,
    position: usize,
    out: *mut cu_mark_t,
) -> cu_status_t {
    guard(|| {
        check_out(out, "out")?;
        // SAFETY: the caller passes a live handle and storage for one struct.
        let observation = unsafe { borrow(observation) }?;
        let mark = observation.marks.get(position).ok_or_else(|| {
            invalid(format!("mark position {position} is out of range (count {})", observation.marks.len()))
        })?;
        unsafe { out.write(mark_out(mark)) };
        Ok(())
    })
}

/// The element id behind mark `index`, for `cu_element_*` calls. `*out` is set to NULL (and
/// the call still succeeds) when the mark has none, e.g. text found only by OCR.
///
/// Ownership: `*out` receives a string to release with `cu_string_free`. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observation_mark_element_id(
    observation: *const cu_observation_t,
    index: u32,
    out: *mut *mut c_char,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes NULL or storage for one pointer, and a live handle.
        unsafe { init_out(out, "out") }?;
        match &mark(unsafe { borrow(observation) }?, index)?.id {
            Some(id) => unsafe { string_out(out, id.as_str()) },
            None => Ok(()),
        }
    })
}

/// Act on "click 12": perform the best action for mark `index` on `computer` — an
/// accessibility press when the element supports it (no mouse movement), otherwise a click at
/// its point. `computer` should be the one the observation was taken from.
///
/// Returns `CU_ERR_NOT_FOUND` for an unknown mark and `CU_ERR_UNSUPPORTED` for one that has
/// neither an element nor a point. Thread-safe.
#[no_mangle]
pub unsafe extern "C" fn cu_observation_click(
    computer: *const cu_computer_t,
    observation: *const cu_observation_t,
    index: u32,
) -> cu_status_t {
    guard(|| {
        // SAFETY: the caller passes live handles.
        let c = unsafe { self::computer(computer) }?;
        let action = mark(unsafe { borrow(observation) }?, index)?
            .click_action()
            .ok_or_else(|| Error::Unsupported(format!("mark [{index}] has nothing to click")))?;
        c.backend.perform(&action)
    })
}
