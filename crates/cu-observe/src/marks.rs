//! Interactive element extraction: a flat, reading-ordered list of actionable elements with small
//! integer indices ("marks") that an agent can refer to — "click 12" — plus the data needed to
//! resolve an index back to an [`ElementId`] or a click point, and to overlay the indices on a
//! screenshot (set-of-marks prompting).

use std::borrow::Cow;

use cu_core::{Action, Element, ElementId, Frame, Point, Rect};
use serde::{Deserialize, Serialize};

use crate::fuzzy;
use crate::role::{interaction_in, is_secure, short_role, Interaction, Kind, Strength, SECURE_PLACEHOLDER};

/// Where a mark came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The accessibility tree.
    #[default]
    Ax,
    /// OCR text with no matching accessibility element. Act on it by clicking `point`.
    Ocr,
    /// An accessibility element whose missing label was filled in from OCR.
    AxOcr,
}

/// State flags. Serialized compactly: false / `None` fields are omitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct States {
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub focused: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub selected: bool,
    /// For checkboxes, switches and radio buttons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    /// For disclosure triangles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl States {
    /// Short words for renderers, e.g. `["focused", "checked"]`. Enabled / unchecked-by-default
    /// states are only mentioned when they carry information.
    pub fn words(&self) -> impl Iterator<Item = &'static str> {
        [
            self.focused.then_some("focused"),
            self.disabled.then_some("disabled"),
            self.selected.then_some("selected"),
            self.checked.map(|c| if c { "checked" } else { "unchecked" }),
            self.expanded.map(|e| if e { "expanded" } else { "collapsed" }),
        ]
        .into_iter()
        .flatten()
    }

    pub fn is_empty(&self) -> bool {
        *self == States::default()
    }
}

/// One actionable element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mark {
    /// The number an agent uses to refer to this element.
    pub index: u32,
    pub kind: Kind,
    /// Short role name (`button`, `textfield`, ...).
    pub role: Cow<'static, str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "States::is_empty")]
    pub states: States,
    pub interaction: Interaction,
    /// Frame in global points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Rect>,
    /// Where to click: the centre of the visible part of the frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point: Option<Point>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<ElementId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    /// The element advertises `AXPress`, so it can be pressed without moving the mouse.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pressable: bool,
    #[serde(default)]
    pub source: Source,
    /// OCR confidence for [`Source::Ocr`] / [`Source::AxOcr`] marks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    /// Pre-order position of the element in the tree it was extracted from (used by renderers
    /// to place the mark in an outline). `None` for OCR marks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<usize>,
    /// Interactivity was inferred only from advertised actions on a generic element (see
    /// [`Strength::Weak`]); such marks are shown with role `clickable`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub weak: bool,
}

impl Mark {
    /// A resolvable reference to this mark.
    pub fn target(&self) -> Target {
        Target { index: self.index, id: self.id.clone(), point: self.point }
    }

    /// The best action for "click this": an accessibility press when the element supports it
    /// (no mouse movement, works when occluded), otherwise a click at [`Mark::point`], otherwise
    /// a focus for text inputs. `None` if the mark can't be acted on.
    pub fn click_action(&self) -> Option<Action> {
        match (&self.id, self.point) {
            (Some(id), _) if self.pressable => Some(Action::Press { element: id.clone(), action: None }),
            (_, Some(p)) => Some(Action::click(p)),
            (Some(id), None) if self.interaction == Interaction::Edit => {
                Some(Action::Focus { element: id.clone() })
            }
            _ => None,
        }
    }

    /// Short, stable human description: `button "Save"`.
    pub fn describe(&self) -> String {
        match &self.label {
            Some(l) => format!("{} {:?}", self.role, l),
            None => self.role.to_string(),
        }
    }
}

/// What an index resolves to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub index: u32,
    pub id: Option<ElementId>,
    pub point: Option<Point>,
}

/// Extraction options.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MarkOptions {
    /// Click points are clamped to the visible part of the frame within this rectangle.
    pub viewport: Option<Rect>,
    /// Number given to the first mark.
    pub first_index: u32,
    /// Keep disabled controls (flagged `disabled`). Agents usually want to know a button exists
    /// even when it is greyed out.
    pub include_disabled: bool,
    /// Keep weakly interactive generic elements that have no label. They are usually icon-only
    /// hit areas an agent can't identify; [`crate::observe()`] keeps them through OCR fusion (which
    /// may label them) and then drops the ones still unlabelled.
    pub include_unlabelled_weak: bool,
}

impl Default for MarkOptions {
    fn default() -> Self {
        Self { viewport: None, first_index: 1, include_disabled: true, include_unlabelled_weak: false }
    }
}

/// Extract marks from a (preferably [pruned](crate::prune())) tree, in pre-order. On a pruned
/// tree pre-order is reading order. Weak (action-only) interactivity inside a real control is
/// ignored.
pub fn extract(root: &Element, options: &MarkOptions) -> Vec<Mark> {
    let mut out = Vec::new();
    extract_into(root, options, &mut out);
    out
}

/// [`extract`] into an existing buffer (cleared first), so callers observing repeatedly can
/// reuse its allocation.
pub fn extract_into(root: &Element, options: &MarkOptions, out: &mut Vec<Mark>) {
    out.clear();
    let mut node = 0usize;
    let cx = Ctx { clip: options.viewport, in_control: false, in_row: false, parent: Kind::Other, depth: 0 };
    walk(root, options, cx, &mut node, out);
    for (i, m) in out.iter_mut().enumerate() {
        m.index = options.first_index.saturating_add(i as u32);
    }
}

#[derive(Clone, Copy)]
struct Ctx {
    clip: Option<Rect>,
    in_control: bool,
    in_row: bool,
    parent: Kind,
    depth: usize,
}

fn walk(e: &Element, o: &MarkOptions, cx: Ctx, node: &mut usize, out: &mut Vec<Mark>) {
    let here = *node;
    *node += 1;
    let kind = Kind::of(e);
    // An open menu is its own window; whatever contains it does not clip it.
    let clip = if kind == Kind::Menu { o.viewport } else { cx.clip };
    let mut inter = interaction_in(kind, e, cx.in_row);
    if cx.in_control && matches!(inter, Some((_, Strength::Weak))) {
        inter = None;
    }
    if let Some((interaction, strength)) = inter {
        let keep = (o.include_disabled || e.enabled)
            && (strength == Strength::Strong || o.include_unlabelled_weak || e.label().is_some());
        if keep {
            let mut m = mark_from(e, kind, interaction, clip, here);
            if strength == Strength::Weak {
                m.weak = true;
                if matches!(kind, Kind::Group | Kind::Other | Kind::Text | Kind::Heading) {
                    m.role = Cow::Borrowed("clickable");
                }
            }
            // AppKit tab views expose their tabs as radio buttons.
            if kind == Kind::Radio && cx.parent == Kind::TabGroup {
                m.role = Cow::Borrowed("tab");
            }
            out.push(m);
        }
    }
    let child_clip = match (kind.clips(), e.frame) {
        (true, Some(f)) if !f.is_empty() => Some(clip.and_then(|c| c.intersection(&f)).unwrap_or(f)),
        _ => clip,
    };
    let strong = matches!(inter, Some((_, Strength::Strong)));
    let child_cx = Ctx {
        clip: child_clip,
        in_control: cx.in_control || strong,
        in_row: cx.in_row || kind == Kind::Row,
        parent: kind,
        depth: cx.depth + 1,
    };
    for c in &e.children {
        if child_cx.depth > crate::prune::MAX_DEPTH {
            // Too deep to walk recursively (see `prune::MAX_DEPTH`): skip it, but keep node
            // numbers equal to pre-order positions in the tree.
            *node += crate::prune::count(c);
            continue;
        }
        walk(c, o, child_cx, node, out);
    }
}

fn parse_bool(v: Option<&str>) -> Option<bool> {
    match v?.trim() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// Build a mark for `e` (index left at 0).
fn mark_from(e: &Element, kind: Kind, interaction: Interaction, clip: Option<Rect>, node: usize) -> Mark {
    let mut states =
        States { disabled: !e.enabled, focused: e.focused, selected: e.selected, ..States::default() };
    let mut value = e.value.as_deref().filter(|v| !v.is_empty());
    if is_secure(e) {
        value = value.map(|_| SECURE_PLACEHOLDER);
    }
    match kind {
        Kind::CheckBox | Kind::Switch => {
            // Mixed state ("2") stays as a value.
            if let Some(b) = parse_bool(value) {
                states.checked = Some(b);
                value = None;
            }
        }
        Kind::Radio | Kind::Tab => {
            if let Some(b) = parse_bool(value) {
                states.selected |= b;
                value = None;
            }
        }
        Kind::Disclosure => {
            states.expanded = parse_bool(value);
            value = value.filter(|_| states.expanded.is_none());
        }
        _ => {}
    }
    let label = [&e.title, &e.description].into_iter().filter_map(|s| s.as_deref()).find(|s| !s.is_empty());
    // A value is only worth repeating when it isn't the label.
    if value.is_some() && value == label {
        value = None;
    }
    let label = match label {
        Some(l) => Some(l),
        None if !kind.is_editable() => value.take(),
        None => None,
    };
    Mark {
        index: 0,
        kind,
        role: short_role(&e.role, e.subrole.as_deref()),
        label: label.map(str::to_owned),
        value: value.map(str::to_owned),
        states,
        interaction,
        frame: e.frame,
        point: e.frame.and_then(|f| click_point(f, clip)),
        id: e.id.clone(),
        identifier: e.identifier.clone(),
        pressable: e.actions.iter().any(|a| a == "AXPress"),
        source: Source::Ax,
        confidence: None,
        node: Some(node),
        weak: false,
    }
}

/// Centre of the visible part of `frame`, or `None` if nothing of it is visible.
pub fn click_point(frame: Rect, clip: Option<Rect>) -> Option<Point> {
    if frame.is_empty() {
        return None;
    }
    match clip {
        Some(c) => frame.intersection(&c).map(|r| r.center()),
        None => Some(frame.center()),
    }
}

/// Drop weak marks that still have no label and renumber densely from `first_index`, keeping
/// order. Returns how many were dropped.
pub fn drop_unlabelled_weak(marks: &mut Vec<Mark>, first_index: u32) -> usize {
    let before = marks.len();
    marks.retain(|m| !(m.weak && m.label.is_none()));
    renumber(marks, first_index);
    before - marks.len()
}

/// Renumber densely from `first_index`, keeping order.
pub fn renumber(marks: &mut [Mark], first_index: u32) {
    for (i, m) in marks.iter_mut().enumerate() {
        m.index = first_index.saturating_add(i as u32);
    }
}

/// The mark with `index`.
pub fn get(marks: &[Mark], index: u32) -> Option<&Mark> {
    // Marks are usually dense and ordered; try the direct slot first.
    let guess = marks.first().and_then(|m| index.checked_sub(m.index)).map(|d| d as usize);
    if let Some(m) = guess.and_then(|i| marks.get(i)).filter(|m| m.index == index) {
        return Some(m);
    }
    marks.iter().find(|m| m.index == index)
}

/// Resolve an index to an element handle and click point.
pub fn resolve(marks: &[Mark], index: u32) -> Option<Target> {
    get(marks, index).map(Mark::target)
}

/// The best-matching mark for a text query ("Save", "search field"): exact label match, then
/// case-insensitive, then substring, then fuzzy similarity above 0.6. Ties go to the earliest
/// (reading order) mark.
pub fn find_by_text<'a>(marks: &'a [Mark], query: &str) -> Option<&'a Mark> {
    fn label(m: &Mark) -> &str {
        m.label.as_deref().unwrap_or("")
    }
    if let Some(m) = marks.iter().find(|m| label(m) == query) {
        return Some(m);
    }
    if let Some(m) = marks.iter().find(|m| label(m).eq_ignore_ascii_case(query)) {
        return Some(m);
    }
    let q = fuzzy::normalize(query);
    if q.is_empty() {
        return None;
    }
    if let Some(m) = marks.iter().find(|m| fuzzy::normalize(label(m)).contains(&q)) {
        return Some(m);
    }
    let mut best: Option<(&Mark, f64)> = None;
    for m in marks {
        let full = format!("{} {}", label(m), m.role);
        let s = fuzzy::similarity(label(m), query).max(fuzzy::similarity(&full, query));
        if s > 0.6 && best.is_none_or(|(_, b)| s > b) {
            best = Some((m, s));
        }
    }
    best.map(|(m, _)| m)
}

/// One box to draw for set-of-marks prompting. Drawing is left to the image layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayBox {
    pub index: u32,
    /// In global points from [`overlay`], or in frame pixels from [`overlay_pixels`].
    pub rect: Rect,
    /// Text to draw — the index as a string.
    pub label: String,
    pub source: Source,
}

/// Set-of-marks boxes in global points, one per mark with a frame.
pub fn overlay(marks: &[Mark]) -> Vec<OverlayBox> {
    marks
        .iter()
        .filter_map(|m| {
            let rect = m.frame.filter(|f| !f.is_empty())?;
            Some(OverlayBox { index: m.index, rect, label: m.index.to_string(), source: m.source })
        })
        .collect()
}

/// Set-of-marks boxes mapped into `frame`'s pixel space, clipped to the frame; marks outside it
/// are skipped.
pub fn overlay_pixels(marks: &[Mark], frame: &Frame) -> Vec<OverlayBox> {
    let (sx, sy) = (frame.scale_x(), frame.scale_y());
    let image = Rect::new(0.0, 0.0, frame.width as f64, frame.height as f64);
    overlay(marks)
        .into_iter()
        .filter_map(|mut b| {
            let (x, y) = frame.point_to_pixel(b.rect.origin());
            b.rect = Rect::new(x, y, b.rect.width * sx, b.rect.height * sy).intersection(&image)?;
            Some(b)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_core::{Accessibility, PixelFormat, TreeOptions};

    fn el(role: &str, title: Option<&str>, frame: (f64, f64, f64, f64)) -> Element {
        let mut e = Element::new(role);
        e.title = title.map(Into::into);
        e.frame = Some(Rect::new(frame.0, frame.1, frame.2, frame.3));
        e
    }

    #[test]
    fn extracts_mock_computer_marks() {
        let mock = MockComputer::new();
        let tree = mock.tree(&TreeOptions::default()).unwrap();
        let marks = extract(&tree.root, &MarkOptions::default());
        let summary: Vec<_> = marks.iter().map(|m| (m.index, m.describe())).collect();
        assert_eq!(summary, [(1, "textfield \"Name\"".to_string()), (2, "button \"OK\"".to_string())]);
        let ok = get(&marks, 2).unwrap();
        assert_eq!(ok.point, Some(Point::new(340.0, 415.0)));
        assert!(ok.pressable);
        assert_eq!(
            ok.click_action(),
            Some(Action::Press { element: ElementId::new("mock:ok"), action: None })
        );
        assert_eq!(marks[0].click_action(), Some(Action::click(Point::new(400.0, 352.0))));
        assert_eq!(resolve(&marks, 1).unwrap().id, Some(ElementId::new("mock:field")));
        assert!(resolve(&marks, 3).is_none());
        assert_eq!(marks[1].node, Some(3));
    }

    #[test]
    fn toggles_become_states() {
        let mut cb = el("AXCheckBox", Some("Bold"), (0.0, 0.0, 20.0, 20.0));
        cb.value = Some("1".into());
        let mut sw = el("AXCheckBox", Some("Wi-Fi"), (0.0, 30.0, 40.0, 20.0));
        sw.subrole = Some("AXSwitch".into());
        sw.value = Some("0".into());
        let mut tri = el("AXDisclosureTriangle", None, (0.0, 60.0, 10.0, 10.0));
        tri.value = Some("1".into());
        let mut slider = el("AXSlider", Some("Volume"), (0.0, 90.0, 100.0, 10.0));
        slider.value = Some("0.5".into());
        slider.enabled = false;
        let mut root = el("AXWindow", Some("W"), (0.0, 0.0, 500.0, 500.0));
        root.children = vec![cb, sw, tri, slider];
        let marks = extract(&root, &MarkOptions::default());
        assert_eq!(marks[0].states.checked, Some(true));
        assert_eq!(marks[0].value, None);
        assert_eq!((marks[1].role.as_ref(), marks[1].states.checked), ("switch", Some(false)));
        assert_eq!(marks[2].states.expanded, Some(true));
        assert_eq!(marks[3].value.as_deref(), Some("0.5"));
        assert!(marks[3].states.disabled);
        let words: Vec<_> = marks[3].states.words().collect();
        assert_eq!(words, ["disabled"]);
        let none = extract(&root, &MarkOptions { include_disabled: false, ..Default::default() });
        assert_eq!(none.len(), 3);
    }

    #[test]
    fn click_point_uses_visible_part() {
        let mut scroll = el("AXScrollArea", None, (0.0, 0.0, 100.0, 100.0));
        scroll.children = vec![el("AXButton", Some("Half"), (0.0, 80.0, 100.0, 40.0))];
        let marks = extract(&scroll, &MarkOptions::default());
        assert_eq!(marks[0].point, Some(Point::new(50.0, 90.0)));
        assert_eq!(click_point(Rect::new(0.0, 0.0, 0.0, 10.0), None), None);
        assert_eq!(click_point(Rect::new(0.0, 0.0, 10.0, 10.0), Some(Rect::new(50.0, 50.0, 1.0, 1.0))), None);
    }

    #[test]
    fn weak_inside_control_is_not_a_mark() {
        let mut inner = el("AXGroup", Some("x"), (0.0, 0.0, 10.0, 10.0));
        inner.actions = vec!["AXPress".into()];
        let mut button = el("AXButton", Some("B"), (0.0, 0.0, 10.0, 10.0));
        button.children = vec![inner.clone()];
        let mut root = el("AXWindow", None, (0.0, 0.0, 100.0, 100.0));
        root.children = vec![button, inner];
        let marks = extract(&root, &MarkOptions { first_index: 0, ..Default::default() });
        let summary: Vec<_> = marks.iter().map(|m| (m.index, m.role.as_ref())).collect();
        assert_eq!(summary, [(0, "button"), (1, "clickable")]);
        assert!(marks[1].weak && !marks[0].weak);
    }

    #[test]
    fn find_by_text_prefers_exact_then_fuzzy() {
        let mut root = el("AXWindow", None, (0.0, 0.0, 100.0, 100.0));
        root.children = vec![
            el("AXButton", Some("Save As…"), (0.0, 0.0, 10.0, 10.0)),
            el("AXButton", Some("Save"), (0.0, 20.0, 10.0, 10.0)),
            el("AXButton", Some("Downloads"), (0.0, 40.0, 10.0, 10.0)),
        ];
        let marks = extract(&root, &MarkOptions::default());
        assert_eq!(find_by_text(&marks, "Save").unwrap().index, 2);
        assert_eq!(find_by_text(&marks, "save as").unwrap().index, 1);
        assert_eq!(find_by_text(&marks, "Downlods").unwrap().index, 3);
        assert!(find_by_text(&marks, "Quit").is_none());
    }

    #[test]
    fn overlay_in_points_and_pixels() {
        let mock = MockComputer::new();
        let tree = mock.tree(&TreeOptions::default()).unwrap();
        let marks = extract(&tree.root, &MarkOptions::default());
        let boxes = overlay(&marks);
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[1].label, "2");
        let frame = Frame::new(
            2560,
            1600,
            2560 * 4,
            PixelFormat::Bgra8,
            MockComputer::DISPLAY,
            vec![0u8; 2560 * 1600 * 4],
        );
        let px = overlay_pixels(&marks, &frame);
        assert_eq!(px[1].rect, Rect::new(600.0, 800.0, 160.0, 60.0));
        let small =
            Frame::new(10, 10, 40, PixelFormat::Bgra8, Rect::new(0.0, 0.0, 10.0, 10.0), vec![0u8; 400]);
        assert!(overlay_pixels(&marks, &small).is_empty());
    }

    #[test]
    fn serializes_compactly() {
        let root = el("AXButton", Some("Go"), (0.0, 0.0, 10.0, 10.0));
        let marks = extract(&root, &MarkOptions::default());
        let json = serde_json::to_string(&marks[0]).unwrap();
        assert!(!json.contains("disabled") && !json.contains("pressable"), "{json}");
        let back: Mark = serde_json::from_str(&json).unwrap();
        assert_eq!(back, marks[0]);
    }
}
