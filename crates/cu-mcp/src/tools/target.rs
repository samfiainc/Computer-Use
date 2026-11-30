//! Late-bound targets: an element named by its text and/or role (`{"text":"Save","role":"button"}`)
//! instead of by coordinates or an index, looked up when the step runs. A model can therefore
//! script past a dialog it has not seen yet: the step waits briefly for the target to appear,
//! then acts on it.
//!
//! The lookup reads the frontmost app's accessibility tree; when the tree has nothing with that
//! text and the backend has a text recogniser, it reads the screen instead. It never guesses:
//!
//! * an element whose label *equals* the text beats elements that merely contain it ("Save"
//!   next to "Save As…" is not ambiguous);
//! * a label nested in the control it names (the text inside a button) counts as that control;
//! * disabled elements are passed over while an enabled match exists, and a lone disabled
//!   match is waited for until it is enabled;
//! * anything still ambiguous fails with the candidates listed, each with an index the model
//!   can pass as `element`.

use std::time::Duration;

use cu_core::{Backend, CaptureOptions, Element, ElementId, Point, Rect, Tree};
use serde::Deserialize;

use super::wait::{self, Polled};
use super::ToolError;
use crate::engine::{Ctx, Engine};
use crate::observe;
use crate::tree::short_role;

/// Candidates listed in an ambiguity error.
const MAX_LISTED: usize = 8;

/// The `target` argument: a label, or text and/or role with an optional deadline.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub(super) enum TargetArg {
    Text(String),
    Spec(TargetSpec),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TargetSpec {
    #[serde(alias = "name", alias = "label")]
    text: Option<String>,
    role: Option<String>,
    timeout_ms: Option<u32>,
}

/// What a tool needs from its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Need {
    /// A place to point at: any element with a frame, or text found on screen.
    Point,
    /// An accessibility handle (`press_element`, `set_value`, `focus_element`).
    Handle,
}

/// A target that was found.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Resolved {
    /// Where to point, in global points (always set for [`Need::Point`]).
    pub point: Option<Point>,
    /// The element's handle (always set for [`Need::Handle`]).
    pub id: Option<ElementId>,
    /// The target in the model's own words, for the result text: `button "Save"`.
    pub what: String,
}

/// A checked target request.
#[derive(Debug, Clone)]
struct Wanted {
    /// Normalised (see [`normal`]) text to look for.
    text: Option<String>,
    /// Short lower-case role (`button`).
    role: Option<String>,
    what: String,
    timeout: Duration,
}

/// Lower-case, trimmed, without the decorations labels carry: a trailing ellipsis or colon.
fn normal(s: &str) -> String {
    let t = s.trim().to_lowercase();
    let t = t.trim_end_matches(['…', ':']).trim_end_matches("...").trim_end();
    t.to_string()
}

impl TargetArg {
    fn wanted(self, engine: &Engine) -> Result<Wanted, ToolError> {
        let spec = match self {
            TargetArg::Text(text) => TargetSpec { text: Some(text), role: None, timeout_ms: None },
            TargetArg::Spec(spec) => spec,
        };
        let text = spec.text.as_deref().map(normal).filter(|t| !t.is_empty());
        let role = spec.role.as_deref().map(|r| short_role(r.trim())).filter(|r| !r.is_empty());
        if text.is_none() && role.is_none() {
            return Err(ToolError::Invalid("target needs text and/or role".into()));
        }
        let len = spec.text.as_deref().map_or(0, str::len);
        if len > super::exec::MAX_QUERY_CHARS || role.as_deref().is_some_and(|r| r.len() > 64) {
            return Err(ToolError::Invalid("target text or role is too long".into()));
        }
        let what = match (spec.text.as_deref().map(str::trim), &role) {
            (Some(t), Some(r)) if text.is_some() => format!("{r} {t:?}"),
            (Some(t), None) => format!("{t:?}"),
            (_, Some(r)) => format!("a {r}"),
            (None, None) => unreachable!("checked above"),
        };
        let ms = spec.timeout_ms.unwrap_or(engine.config.target_timeout_ms).min(engine.config.max_wait_ms);
        Ok(Wanted { text, role, what, timeout: Duration::from_millis(u64::from(ms)) })
    }
}

/// How `field` matches the normalised `needle`: `Some(true)` equal, `Some(false)` contains.
/// ASCII text (nearly every label) is compared in place, without allocating.
fn field_tier(field: &str, needle: &str) -> Option<bool> {
    if !(field.is_ascii() && needle.is_ascii()) {
        let have = normal(field);
        return (have == needle).then_some(true).or_else(|| have.contains(needle).then_some(false));
    }
    let have = field.trim().trim_end_matches(':').trim_end_matches("...").trim_end();
    if have.len() < needle.len() {
        return None;
    }
    if have.eq_ignore_ascii_case(needle) {
        return Some(true);
    }
    let needle = needle.as_bytes();
    (needle.is_empty() || have.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle)))
        .then_some(false)
}

/// How well an element's text matches: `Some(true)` equal, `Some(false)` contains.
fn text_tier(e: &Element, needle: &str) -> Option<bool> {
    let mut contains = false;
    for field in [&e.title, &e.description, &e.value, &e.identifier].into_iter().flatten() {
        match field_tier(field, needle) {
            Some(true) => return Some(true),
            Some(false) => contains = true,
            None => {}
        }
    }
    contains.then_some(false)
}

fn role_is(e: &Element, role: &str) -> bool {
    short_role(&e.role) == role || e.subrole.as_deref().map(short_role).as_deref() == Some(role)
}

fn usable(e: &Element, need: Need) -> bool {
    match need {
        Need::Point => e.frame.is_some_and(|f| f.width > 0.0 && f.height > 0.0),
        Need::Handle => e.id.is_some(),
    }
}

/// A matching element: whether its text is equal (rather than contained) and the nearest
/// matching ancestor, as an index into the list of matches.
struct Hit<'a> {
    element: &'a Element,
    exact: bool,
    ancestor: Option<usize>,
}

/// What one look at the accessibility tree found.
enum TreeLook<'a> {
    One(&'a Element),
    Many(Vec<&'a Element>),
    /// The one match is disabled.
    Disabled,
    /// Nothing usable. `near` are elements with the text but another role, or without a frame
    /// or handle.
    None {
        near: Vec<&'a Element>,
    },
}

fn collect<'a>(
    e: &'a Element,
    want: &Wanted,
    ancestor: Option<usize>,
    hits: &mut Vec<Hit<'a>>,
    near: &mut Vec<&'a Element>,
) {
    let tier = match &want.text {
        Some(needle) => text_tier(e, needle),
        None => Some(true),
    };
    let mut ancestor = ancestor;
    if let Some(exact) = tier {
        if want.role.as_deref().is_none_or(|r| role_is(e, r)) {
            hits.push(Hit { element: e, exact, ancestor });
            ancestor = Some(hits.len() - 1);
        } else if want.text.is_some() && near.len() < MAX_LISTED {
            near.push(e);
        }
    }
    for child in &e.children {
        collect(child, want, ancestor, hits, near);
    }
}

/// Whether `inner` is the label of `outer` rather than a separate thing inside a container:
/// it has no frame of its own, or `outer` is not much bigger than it.
fn names(outer: &Element, inner: &Element) -> bool {
    match (outer.frame, inner.frame) {
        (Some(o), Some(i)) => o.area() <= 4.0 * i.area().max(1.0),
        (Some(_), None) => true,
        _ => false,
    }
}

/// Find the one element of `tree` that `want` names, by the rules in the module docs.
fn look<'a>(tree: &'a Tree, want: &Wanted, need: Need) -> TreeLook<'a> {
    let mut hits = Vec::new();
    let mut near = Vec::new();
    collect(&tree.root, want, None, &mut hits, &mut near);
    // Equal text beats contained text.
    let exact = hits.iter().any(|h| h.exact);
    let in_tier = |h: &Hit<'_>| h.exact || !exact;
    let mut found: Vec<&Element> = Vec::new();
    for h in hits.iter().filter(|h| in_tier(h)) {
        // A label inside the control it names is that control, not a second match.
        let nested = h.ancestor.is_some_and(|a| in_tier(&hits[a]) && names(hits[a].element, h.element));
        if nested {
            continue;
        }
        if usable(h.element, need) {
            found.push(h.element);
        } else if near.len() < MAX_LISTED {
            near.push(h.element);
        }
    }
    if found.iter().any(|e| e.enabled) {
        found.retain(|e| e.enabled);
    }
    match found.len() {
        0 => TreeLook::None { near },
        1 if !found[0].enabled => TreeLook::Disabled,
        1 => TreeLook::One(found[0]),
        _ => TreeLook::Many(found),
    }
}

/// What one poll concluded.
enum Look {
    Found(Resolved),
    /// Several candidates: the listing for the error.
    Ambiguous(String),
}

/// Why the last poll found nothing, for the timeout error.
#[derive(Default)]
struct Missing {
    disabled: bool,
    /// Listing of elements that have the text but not the role (or no frame / handle).
    near: Option<String>,
}

fn element_words(e: &Element) -> String {
    let mut s = short_role(&e.role);
    if let Some(label) = e.label() {
        s.push_str(&format!(" {:?}", label.chars().take(60).collect::<String>()));
    }
    s
}

/// List `elements` of `tree` with the indices tree listings use, so the model can pick one.
fn listing(engine: &Engine, tree: &Tree, elements: &[&Element]) -> String {
    match observe::find(engine, tree, MAX_LISTED, &|e| elements.iter().any(|c| std::ptr::eq(*c, e))) {
        Ok((lines, _, _)) if !lines.is_empty() => lines,
        _ => elements.iter().take(MAX_LISTED).map(|e| element_words(e) + "\n").collect(),
    }
}

/// Recognised text on screen that matches `needle`: the centre of the one run that equals it,
/// else of the one run that contains it.
fn look_ocr(engine: &Engine, backend: &Backend, needle: &str) -> cu_core::Result<Option<Look>> {
    let frame = backend.screen.capture(&CaptureOptions::default())?;
    let regions = backend.recognize_text(&frame)?;
    let tiers: Vec<(bool, Rect, &str)> = regions
        .iter()
        .filter_map(|r| field_tier(&r.text, needle).map(|exact| (exact, r.bounds, r.text.as_str())))
        .collect();
    let exact = tiers.iter().any(|t| t.0);
    let found: Vec<&(bool, Rect, &str)> = tiers.iter().filter(|t| t.0 || !exact).collect();
    Ok(match found.as_slice() {
        [] => None,
        [(_, bounds, _)] => {
            Some(Look::Found(Resolved { point: Some(bounds.center()), id: None, what: String::new() }))
        }
        many => {
            let m = engine.mapping(None).unwrap_or(crate::coords::Mapping::IDENTITY);
            let lines: String = many
                .iter()
                .take(MAX_LISTED)
                .map(|(_, bounds, text)| {
                    let c = m.rect_to_pixels(bounds).center();
                    format!(
                        "text {:?} at x={} y={}\n",
                        text.chars().take(60).collect::<String>(),
                        c.x.round(),
                        c.y.round()
                    )
                })
                .collect();
            Some(Look::Ambiguous(lines))
        }
    })
}

/// Look up `arg` now, polling until it appears or its deadline passes. Fails when nothing
/// matches in time or when several things do.
pub(super) fn resolve(
    engine: &Engine,
    ctx: &Ctx<'_>,
    arg: TargetArg,
    need: Need,
) -> Result<Resolved, ToolError> {
    let want = arg.wanted(engine)?;
    let max_nodes = wait::search_nodes(engine);
    let mut missing = Missing::default();
    // The last screen put through OCR and whether it had the text (OCR is the expensive step).
    let mut read: Option<u64> = None;
    let mut polls = 0u32;
    let check = |backend: &Backend| -> cu_core::Result<Option<Look>> {
        polls += 1;
        let ocr = need == Need::Point && backend.ocr.is_some() && want.text.is_some();
        let mut in_tree = false;
        match wait::visible_tree(backend, max_nodes) {
            Ok(tree) => match look(&tree, &want, need) {
                TreeLook::One(e) => {
                    let what = want.what.clone();
                    return Ok(Some(Look::Found(Resolved {
                        point: e.frame.map(|f| f.center()),
                        id: e.id.clone(),
                        what,
                    })));
                }
                TreeLook::Many(candidates) => {
                    return Ok(Some(Look::Ambiguous(listing(engine, &tree, &candidates))))
                }
                TreeLook::Disabled => {
                    missing = Missing { disabled: true, near: None };
                    in_tree = true;
                }
                TreeLook::None { near } => {
                    in_tree = !near.is_empty();
                    missing =
                        Missing { disabled: false, near: in_tree.then(|| listing(engine, &tree, &near)) };
                }
            },
            Err(e) if ocr || wait::absent(&e) => {}
            Err(e) => return Err(e),
        }
        if !ocr || in_tree {
            return Ok(None);
        }
        // The tree does not know the text: read the screen, once per distinct screen.
        let signature = wait::frame_signature(&backend.screen.capture(&CaptureOptions::default())?);
        if read == Some(signature) {
            return Ok(None);
        }
        read = Some(signature);
        let found = look_ocr(engine, backend, want.text.as_deref().unwrap_or_default())?;
        Ok(found.map(|l| match l {
            Look::Found(r) => {
                Look::Found(Resolved { what: format!("text {} (read from the screen)", want.what), ..r })
            }
            other => other,
        }))
    };
    let description = format!("{} to appear", want.what);
    let polled = wait::poll(engine, ctx, description, wait::tree_and_screen(), want.timeout, check)?;
    if polls > 1 {
        // The screen moved on while the target was awaited: a frame carried over from the
        // previous batch step no longer shows the screen as it is before this action.
        ctx.carry.take();
    }
    match polled {
        Polled::Found(Look::Found(resolved), _) => Ok(resolved),
        Polled::Found(Look::Ambiguous(candidates), _) => Err(ToolError::Invalid(format!(
            "target {} is ambiguous; nothing was done. Name it more exactly (text, role) or pass one of these \
             as `element`:\n{}",
            want.what,
            observe::fence(&candidates)
        ))),
        Polled::TimedOut(_) => {
            let ms = want.timeout.as_millis();
            Err(ToolError::Invalid(if missing.disabled {
                format!("target {} is still disabled after {ms} ms; nothing was done", want.what)
            } else if let Some(near) = missing.near {
                format!(
                    "no usable target {} after {ms} ms; nothing was done. Elements with that text:\n{}",
                    want.what,
                    observe::fence(&near)
                )
            } else {
                format!("no target {} on screen after {ms} ms; nothing was done", want.what)
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_core::{Accessibility, TreeOptions};

    fn want(text: Option<&str>, role: Option<&str>) -> Wanted {
        Wanted {
            text: text.map(normal),
            role: role.map(str::to_string),
            what: String::new(),
            timeout: Duration::ZERO,
        }
    }

    fn element(role: &str, title: &str, frame: Rect) -> Element {
        let mut e = Element::new(role);
        e.id = Some(ElementId::new(format!("{role}:{title}")));
        e.title = Some(title.to_string());
        e.frame = Some(frame);
        e
    }

    fn tree_with(children: Vec<Element>) -> Tree {
        let mut tree = MockComputer::new().tree(&TreeOptions::default()).unwrap();
        tree.root.children[0].children.extend(children);
        tree
    }

    fn one<'a>(l: TreeLook<'a>) -> &'a Element {
        match l {
            TreeLook::One(e) => e,
            TreeLook::Many(m) => panic!("ambiguous: {}", m.len()),
            TreeLook::Disabled => panic!("disabled"),
            TreeLook::None { .. } => panic!("none"),
        }
    }

    #[test]
    fn labels_compare_without_case_or_decoration() {
        assert_eq!(field_tier("Save", "save"), Some(true));
        assert_eq!(field_tier(" Save As... ", "save as"), Some(true));
        assert_eq!(field_tier("Save As…", "save as"), Some(true));
        assert_eq!(field_tier("Name:", "name"), Some(true));
        assert_eq!(field_tier("Save As…", "save"), Some(false));
        assert_eq!(field_tier("Unsaved", "save"), Some(false));
        assert_eq!(field_tier("Sav", "save"), None);
        assert_eq!(field_tier("ÜBER uns", &normal("Über")), Some(false));
        assert_eq!(field_tier("Größe", &normal("GRÖSSE")), None);
        assert_eq!(normal("  Datei öffnen…"), "datei öffnen");
    }

    #[test]
    fn equal_text_beats_contained_text_and_roles_narrow() {
        let r = Rect::new(0.0, 0.0, 80.0, 24.0);
        let tree = tree_with(vec![
            element("AXButton", "Save", r),
            element("AXButton", "Save As…", r),
            element("AXMenuItem", "Save", r),
        ]);
        assert!(
            matches!(look(&tree, &want(Some("save"), None), Need::Point), TreeLook::Many(m) if m.len() == 2)
        );
        let e = one(look(&tree, &want(Some("Save"), Some("button")), Need::Point));
        assert_eq!(e.id.as_ref().unwrap().as_str(), "AXButton:Save");
        // The ellipsis is decoration; a contained match is fine when it is the only one.
        assert_eq!(
            one(look(&tree, &want(Some("save as"), None), Need::Point)).title.as_deref(),
            Some("Save As…")
        );
        assert_eq!(
            one(look(&tree, &want(Some("ave a"), None), Need::Point)).title.as_deref(),
            Some("Save As…")
        );
        assert!(
            matches!(look(&tree, &want(Some("save"), Some("checkbox")), Need::Point), TreeLook::None { near } if near.len() == 3)
        );
        assert!(
            matches!(look(&tree, &want(None, Some("button")), Need::Point), TreeLook::Many(m) if m.len() == 3)
        );
        assert_eq!(one(look(&tree, &want(None, Some("textfield")), Need::Handle)).role, "AXTextField");
    }

    #[test]
    fn a_label_inside_its_control_is_the_control_but_a_window_title_is_not() {
        let mut button = element("AXButton", "Print", Rect::new(10.0, 10.0, 80.0, 24.0));
        button.children.push(element("AXStaticText", "Print", Rect::new(20.0, 12.0, 60.0, 20.0)));
        let tree = tree_with(vec![button]);
        assert_eq!(one(look(&tree, &want(Some("print"), None), Need::Point)).role, "AXButton");
        // A dialog titled like its button stays two candidates.
        let mut dialog = element("AXWindow", "Print", Rect::new(0.0, 0.0, 600.0, 400.0));
        dialog.children.push(element("AXButton", "Print", Rect::new(500.0, 360.0, 80.0, 24.0)));
        let mut tree = tree_with(Vec::new());
        tree.root.children.push(dialog);
        assert!(
            matches!(look(&tree, &want(Some("print"), None), Need::Point), TreeLook::Many(m) if m.len() == 2)
        );
        assert_eq!(one(look(&tree, &want(Some("print"), Some("button")), Need::Point)).role, "AXButton");
    }

    #[test]
    fn disabled_and_unusable_matches() {
        let r = Rect::new(0.0, 0.0, 80.0, 24.0);
        let mut off = element("AXButton", "Apply", r);
        off.enabled = false;
        let mut hidden = element("AXButton", "Ghost", r);
        hidden.frame = None;
        let mut second = element("AXButton", "Apply", r);
        second.id = Some(ElementId::new("second"));
        let tree = tree_with(vec![off.clone(), hidden]);
        assert!(matches!(look(&tree, &want(Some("apply"), None), Need::Point), TreeLook::Disabled));
        assert!(
            matches!(look(&tree, &want(Some("ghost"), None), Need::Point), TreeLook::None { near } if near.len() == 1)
        );
        assert_eq!(
            one(look(&tree, &want(Some("ghost"), None), Need::Handle)).title.as_deref(),
            Some("Ghost")
        );
        // An enabled twin is the one meant.
        let tree = tree_with(vec![off, second]);
        assert_eq!(
            one(look(&tree, &want(Some("apply"), None), Need::Point)).id.as_ref().unwrap().as_str(),
            "second"
        );
    }
}
