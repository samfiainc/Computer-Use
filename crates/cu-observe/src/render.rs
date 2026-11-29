//! Text renderers for marks and pruned trees, with token budgets.
//!
//! Five formats, all built from the same item list so they show the same elements:
//!
//! | format | shape | best for |
//! |---|---|---|
//! | [`Format::Outline`] | indented tree, `[12] button "Save" (focused)` | default; structure + targets |
//! | [`Format::Compact`] | one tab-separated line per element | fewest tokens |
//! | [`Format::Markdown`] | a Markdown table | chat UIs, humans |
//! | [`Format::Json`] | one short-keyed object per line | programs, strict tool outputs |
//! | [`Format::Html`] | HTML-like tags, `<button id=12>Save</button>` | models trained on web pages |
//!
//! When everything doesn't fit in [`RenderOptions::token_budget`] / `max_elements`, items are
//! ranked (focused element first, then near the focus, interactive, labelled, larger) and the
//! best are kept, rendered in their original reading order, with a one-line note saying how much
//! was left out.

use std::collections::HashMap;
use std::fmt::Write as _;

use cu_core::{Element, Point, Rect};
use serde::{Deserialize, Serialize};

use crate::marks::{Mark, Source};
use crate::prune::truncate_in_place;
use crate::role::{short_role, Interaction, Kind};
use crate::tokens::Estimator;

/// Output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    #[default]
    Outline,
    Compact,
    Markdown,
    Json,
    Html,
}

impl Format {
    pub const ALL: [Format; 5] =
        [Format::Outline, Format::Compact, Format::Markdown, Format::Json, Format::Html];

    pub fn name(self) -> &'static str {
        match self {
            Format::Outline => "outline",
            Format::Compact => "compact",
            Format::Markdown => "markdown",
            Format::Json => "json",
            Format::Html => "html",
        }
    }
}

/// Which coordinates to print.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coords {
    /// None — indices resolve to click points on the agent side. Cheapest.
    #[default]
    None,
    /// The click point, `@640,400`.
    Point,
    /// Origin and size, `@600,388 80x24`.
    Frame,
}

/// Rendering options. [`RenderOptions::new`] gives per-format defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderOptions {
    pub format: Format,
    /// Include non-interactive text and headings.
    pub include_text: bool,
    /// Include structural containers (window, toolbar, list ...) — tree formats only.
    pub include_containers: bool,
    pub coords: Coords,
    /// Truncate labels to this many characters.
    pub max_label: usize,
    /// Truncate values to this many characters.
    pub max_value: usize,
    /// Keep at most this many marks.
    pub max_elements: Option<usize>,
    /// Keep the output under roughly this many tokens.
    pub token_budget: Option<usize>,
    pub estimator: Estimator,
    /// Bounds of the focused window; items inside it rank higher under a budget.
    /// [`crate::Observation::render`] fills this in from the frontmost window.
    #[serde(default)]
    pub focus_window: Option<Rect>,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self::new(Format::Outline)
    }
}

impl RenderOptions {
    /// Defaults for a format: tree formats include text and containers, flat formats only marks.
    pub fn new(format: Format) -> Self {
        let tree = matches!(format, Format::Outline | Format::Html);
        Self {
            format,
            include_text: tree,
            include_containers: tree,
            coords: Coords::None,
            max_label: 80,
            max_value: 60,
            max_elements: None,
            token_budget: None,
            estimator: Estimator::Heuristic,
            focus_window: None,
        }
    }

    pub fn with_budget(mut self, tokens: usize) -> Self {
        self.token_budget = Some(tokens);
        self
    }

    pub fn with_coords(mut self, coords: Coords) -> Self {
        self.coords = coords;
        self
    }
}

/// A rendered observation body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rendered {
    pub text: String,
    /// Estimated tokens of `text`.
    pub tokens: usize,
    pub marks_shown: usize,
    pub marks_total: usize,
    /// Items (marks and text) left out by the budget.
    pub omitted: usize,
}

#[derive(Debug, Clone, Copy)]
enum ItemKind<'a> {
    Mark(&'a Mark),
    Text(&'a Element, Kind),
    Container(&'a Element, Kind),
    /// Synthetic parent for OCR marks in tree formats.
    OcrGroup,
}

#[derive(Debug, Clone)]
struct Item<'a> {
    kind: ItemKind<'a>,
    depth: usize,
    parent: Option<usize>,
}

/// Render `marks` (and, for tree formats, the pruned `tree` they were extracted from).
pub fn render(tree: Option<&Element>, marks: &[Mark], options: &RenderOptions) -> Rendered {
    let items = build_items(tree, marks, options);
    let selected = select(&items, marks, options);
    let mut text = String::with_capacity(64 * items.len());
    let omitted_items = items
        .iter()
        .zip(&selected)
        .filter(|(it, s)| !**s && !matches!(it.kind, ItemKind::Container(..) | ItemKind::OcrGroup))
        .count();
    emit(&mut text, &items, &selected, options);
    if omitted_items > 0 {
        let note = format!("… {omitted_items} more elements not shown");
        match options.format {
            Format::Json => {}
            Format::Html => {
                let _ = writeln!(text, "<!-- {note} -->");
            }
            _ => {
                let _ = writeln!(text, "{note}");
            }
        }
    }
    let marks_shown =
        items.iter().zip(&selected).filter(|(it, s)| **s && matches!(it.kind, ItemKind::Mark(_))).count();
    Rendered {
        tokens: options.estimator.estimate(&text),
        text,
        marks_shown,
        marks_total: marks.len(),
        omitted: omitted_items,
    }
}

fn build_items<'a>(tree: Option<&'a Element>, marks: &'a [Mark], o: &RenderOptions) -> Vec<Item<'a>> {
    let tree_format = matches!(o.format, Format::Outline | Format::Html);
    let mut items = Vec::with_capacity(marks.len() * 2);
    let by_node: HashMap<usize, &Mark> = marks.iter().filter_map(|m| Some((m.node?, m))).collect();
    if let Some(root) = tree {
        let mut node = 0usize;
        // The application node only repeats the header.
        let skip_root = Kind::of(root) == Kind::Application;
        walk_items(
            root,
            &by_node,
            o,
            tree_format,
            &mut node,
            if skip_root { None } else { Some(0) },
            None,
            &mut items,
        );
    } else {
        items.extend(marks.iter().filter(|m| m.node.is_some()).map(|m| Item {
            kind: ItemKind::Mark(m),
            depth: 0,
            parent: None,
        }));
    }
    // Marks the tree walk didn't place (OCR marks, or marks from another tree).
    let placed: std::collections::HashSet<*const Mark> = items
        .iter()
        .filter_map(|it| match it.kind {
            ItemKind::Mark(m) => Some(m as *const Mark),
            _ => None,
        })
        .collect();
    let rest: Vec<&Mark> = marks.iter().filter(|m| !placed.contains(&(*m as *const Mark))).collect();
    if !rest.is_empty() {
        let parent = if tree_format && o.include_containers {
            items.push(Item { kind: ItemKind::OcrGroup, depth: 0, parent: None });
            Some(items.len() - 1)
        } else {
            None
        };
        let depth = usize::from(parent.is_some());
        items.extend(rest.into_iter().map(|m| Item { kind: ItemKind::Mark(m), depth, parent }));
    }
    items
}

#[allow(clippy::too_many_arguments)]
fn walk_items<'a>(
    e: &'a Element,
    by_node: &HashMap<usize, &'a Mark>,
    o: &RenderOptions,
    tree_format: bool,
    node: &mut usize,
    depth: Option<usize>,
    parent: Option<usize>,
    items: &mut Vec<Item<'a>>,
) {
    let here = *node;
    *node += 1;
    let mut child_parent = parent;
    let mut child_depth = depth.map_or(0, |d| d + 1);
    if let Some(d) = depth {
        let kind = Kind::of(e);
        let item = if let Some(m) = by_node.get(&here) {
            Some(ItemKind::Mark(m))
        } else if kind.is_text() && e.label().is_some() {
            o.include_text.then_some(ItemKind::Text(e, kind))
        } else if tree_format && o.include_containers && !e.children.is_empty() {
            Some(ItemKind::Container(e, kind))
        } else {
            None
        };
        match item {
            Some(kind) => {
                let d = if tree_format { d } else { 0 };
                items.push(Item { kind, depth: d, parent });
                if matches!(kind, ItemKind::Mark(_) | ItemKind::Container(..)) {
                    child_parent = Some(items.len() - 1);
                } else {
                    child_depth = d;
                }
            }
            None => child_depth = d,
        }
    }
    for c in &e.children {
        walk_items(c, by_node, o, tree_format, node, Some(child_depth), child_parent, items);
    }
}

/// Importance for budget ranking. Higher is kept first.
fn score(item: &Item<'_>, focus: Option<Point>, window: Option<Rect>) -> f64 {
    let in_window = |frame: Option<Rect>| match (window, frame) {
        (Some(w), Some(r)) if w.contains(r.center()) => 10.0,
        _ => 0.0,
    };
    let near = |frame: Option<Rect>| {
        in_window(frame)
            + match (focus, frame) {
                (Some(f), Some(r)) => 8.0 / (1.0 + r.center().distance(f) / 150.0),
                _ => 0.0,
            }
    };
    let size = |frame: Option<Rect>| frame.map_or(0.0, |r| (r.area().max(1.0)).ln() / 2.0).min(6.0);
    match item.kind {
        ItemKind::Mark(m) => {
            let mut s = 20.0 + near(m.frame) + size(m.frame);
            if m.states.focused {
                s += 1000.0;
            }
            if m.label.is_some() {
                s += 6.0;
            } else {
                s -= 6.0;
            }
            if m.states.disabled {
                s -= 5.0;
            }
            if m.interaction == Interaction::Edit {
                s += 3.0;
            }
            match m.source {
                Source::Ocr => s -= 3.0,
                Source::AxOcr => s -= 1.0,
                Source::Ax => {}
            }
            if m.kind == Kind::MenuBarItem {
                s -= 8.0;
            }
            s
        }
        ItemKind::Text(e, kind) => {
            8.0 + near(e.frame) + size(e.frame) + if kind == Kind::Heading { 6.0 } else { 0.0 }
        }
        ItemKind::Container(..) | ItemKind::OcrGroup => 0.0,
    }
}

/// Decide which items to show under the budget. Containers are shown when any descendant is.
fn select(items: &[Item<'_>], marks: &[Mark], o: &RenderOptions) -> Vec<bool> {
    let n = items.len();
    let content = |it: &Item<'_>| !matches!(it.kind, ItemKind::Container(..) | ItemKind::OcrGroup);
    let mark_count = items.iter().filter(|it| matches!(it.kind, ItemKind::Mark(_))).count();
    let unlimited = o.token_budget.is_none() && o.max_elements.is_none_or_ge(mark_count);
    let mut selected = vec![false; n];
    if unlimited {
        for (i, it) in items.iter().enumerate() {
            if content(it) {
                select_with_ancestors(items, &mut selected, i);
            }
        }
        return selected;
    }
    let focus = marks.iter().find(|m| m.states.focused).and_then(|m| m.point);
    let mut order: Vec<usize> = (0..n).filter(|&i| content(&items[i])).collect();
    let scores: Vec<f64> = items.iter().map(|it| score(it, focus, o.focus_window)).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
    // Reserve room for the format's fixed parts and the "N more" note.
    let mut used = fixed_cost(o) + 12;
    let budget = o.token_budget.unwrap_or(usize::MAX);
    let mut marks_left = o.max_elements.unwrap_or(usize::MAX);
    let mut line = String::new();
    for i in order {
        let is_mark = matches!(items[i].kind, ItemKind::Mark(_));
        if is_mark && marks_left == 0 {
            continue;
        }
        let mut cost = 0;
        let mut j = Some(i);
        while let Some(k) = j {
            if selected[k] {
                break;
            }
            line.clear();
            write_item(&mut line, &items[k], o);
            // +1 for the line break.
            cost += o.estimator.estimate(&line) + 1 + closing_cost(&items[k], o);
            j = items[k].parent;
        }
        if used + cost > budget {
            continue;
        }
        used += cost;
        select_with_ancestors(items, &mut selected, i);
        if is_mark {
            marks_left -= 1;
        }
    }
    selected
}

trait LimitExt {
    fn is_none_or_ge(&self, n: usize) -> bool;
}

impl LimitExt for Option<usize> {
    fn is_none_or_ge(&self, n: usize) -> bool {
        self.map_or(true, |m| m >= n)
    }
}

fn select_with_ancestors(items: &[Item<'_>], selected: &mut [bool], i: usize) {
    let mut j = Some(i);
    while let Some(k) = j {
        if selected[k] {
            break;
        }
        selected[k] = true;
        j = items[k].parent;
    }
}

fn fixed_cost(o: &RenderOptions) -> usize {
    let mut s = String::new();
    match o.format {
        Format::Compact => compact_header(&mut s, o),
        Format::Markdown => markdown_header(&mut s, o),
        Format::Json => s.push_str("[\n]\n"),
        _ => {}
    }
    o.estimator.estimate(&s)
}

fn closing_cost(item: &Item<'_>, o: &RenderOptions) -> usize {
    match (o.format, item.kind) {
        (Format::Html, ItemKind::Container(..) | ItemKind::OcrGroup) => 4,
        _ => 0,
    }
}

fn emit(out: &mut String, items: &[Item<'_>], selected: &[bool], o: &RenderOptions) {
    match o.format {
        Format::Compact => compact_header(out, o),
        Format::Markdown => markdown_header(out, o),
        Format::Json => out.push_str("[\n"),
        _ => {}
    }
    let mut open: Vec<usize> = Vec::new(); // HTML containers awaiting their closing tag
    let mut first_json = true;
    for (i, it) in items.iter().enumerate() {
        if !selected[i] {
            continue;
        }
        if o.format == Format::Html {
            while let Some(&top) = open.last() {
                if items[top].depth >= it.depth {
                    close_html(out, &items[top]);
                    open.pop();
                } else {
                    break;
                }
            }
        }
        if o.format == Format::Json {
            if !first_json {
                out.push_str(",\n");
            }
            first_json = false;
        }
        write_item(out, it, o);
        if o.format != Format::Json {
            out.push('\n');
        }
        if o.format == Format::Html && matches!(it.kind, ItemKind::Container(..) | ItemKind::OcrGroup) {
            open.push(i);
        }
    }
    while let Some(top) = open.pop() {
        close_html(out, &items[top]);
    }
    if o.format == Format::Json {
        out.push_str(if first_json { "]\n" } else { "\n]\n" });
    }
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn clip(s: &str, max: usize) -> String {
    let mut s = s.replace(['\n', '\r', '\t'], " ");
    truncate_in_place(&mut s, max);
    s
}

fn element_label(e: &Element, o: &RenderOptions) -> Option<String> {
    e.label().map(|l| clip(l, o.max_label))
}

fn container_name(e: &Element, kind: Kind) -> std::borrow::Cow<'static, str> {
    match kind.name() {
        Some(n) => n.into(),
        None => short_role(&e.role, e.subrole.as_deref()),
    }
}

fn coords(m_point: Option<Point>, frame: Option<Rect>, o: &RenderOptions) -> Option<String> {
    match o.coords {
        Coords::None => None,
        Coords::Point => m_point.or(frame.map(|f| f.center())).map(|p| format!("{:.0},{:.0}", p.x, p.y)),
        Coords::Frame => frame.map(|f| format!("{:.0},{:.0} {:.0}x{:.0}", f.x, f.y, f.width, f.height)),
    }
}

fn states_list(m: &Mark) -> Vec<&'static str> {
    let mut v: Vec<&'static str> = m.states.words().collect();
    if m.source == Source::Ocr {
        v.push("ocr");
    }
    v
}

/// Write one item without a trailing newline.
fn write_item(out: &mut String, it: &Item<'_>, o: &RenderOptions) {
    match o.format {
        Format::Outline => outline_item(out, it, o),
        Format::Compact => compact_item(out, it, o),
        Format::Markdown => markdown_item(out, it, o),
        Format::Json => json_item(out, it, o),
        Format::Html => html_item(out, it, o),
    }
}

fn quote(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn outline_item(out: &mut String, it: &Item<'_>, o: &RenderOptions) {
    indent(out, it.depth);
    match it.kind {
        ItemKind::Mark(m) => {
            let _ = write!(out, "[{}] {}", m.index, m.role);
            if let Some(l) = &m.label {
                out.push(' ');
                quote(out, &clip(l, o.max_label));
            }
            if let Some(v) = &m.value {
                out.push_str(" = ");
                quote(out, &clip(v, o.max_value));
            }
            let states = states_list(m);
            if !states.is_empty() {
                let _ = write!(out, " ({})", states.join(", "));
            }
            if let Some(c) = coords(m.point, m.frame, o) {
                let _ = write!(out, " @{c}");
            }
        }
        ItemKind::Text(e, kind) => {
            out.push_str(if kind == Kind::Heading { "heading " } else { "text " });
            quote(out, &element_label(e, o).unwrap_or_default());
            if let Some(c) = coords(None, e.frame, o) {
                let _ = write!(out, " @{c}");
            }
        }
        ItemKind::Container(e, kind) => {
            out.push_str(&container_name(e, kind));
            if let Some(l) = element_label(e, o) {
                out.push(' ');
                quote(out, &l);
            }
        }
        ItemKind::OcrGroup => out.push_str("ocr (text seen on screen, not in the accessibility tree)"),
    }
}

fn compact_header(out: &mut String, o: &RenderOptions) {
    out.push_str("#\trole\tlabel\tvalue\tstate");
    if o.coords != Coords::None {
        out.push_str("\tat");
    }
    out.push('\n');
}

fn cell(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

fn compact_item(out: &mut String, it: &Item<'_>, o: &RenderOptions) {
    let (index, role, label, value, states, at) = flat_fields(it, o);
    let cols = [index, role, label, value, states.join(","), at.unwrap_or_default()];
    let last = cols.iter().rposition(|c| !c.is_empty()).unwrap_or(0);
    for (i, c) in cols[..=last].iter().enumerate() {
        if i > 0 {
            out.push('\t');
        }
        out.push_str(&cell(c));
    }
}

fn markdown_header(out: &mut String, o: &RenderOptions) {
    if o.coords == Coords::None {
        out.push_str("| # | role | label | value | state |\n|---|---|---|---|---|\n");
    } else {
        out.push_str("| # | role | label | value | state | at |\n|---|---|---|---|---|---|\n");
    }
}

fn markdown_item(out: &mut String, it: &Item<'_>, o: &RenderOptions) {
    let (index, role, label, value, states, at) = flat_fields(it, o);
    let esc = |s: &str| cell(s).replace('|', "\\|");
    let _ =
        write!(out, "| {} | {} | {} | {} | {} |", index, role, esc(&label), esc(&value), states.join(", "));
    if o.coords != Coords::None {
        let _ = write!(out, " {} |", at.unwrap_or_default());
    }
}

type Fields = (String, String, String, String, Vec<&'static str>, Option<String>);

fn flat_fields(it: &Item<'_>, o: &RenderOptions) -> Fields {
    match it.kind {
        ItemKind::Mark(m) => (
            m.index.to_string(),
            m.role.to_string(),
            m.label.as_deref().map(|l| clip(l, o.max_label)).unwrap_or_default(),
            m.value.as_deref().map(|v| clip(v, o.max_value)).unwrap_or_default(),
            states_list(m),
            coords(m.point, m.frame, o),
        ),
        ItemKind::Text(e, kind) => (
            "-".into(),
            container_name(e, kind).into_owned(),
            element_label(e, o).unwrap_or_default(),
            String::new(),
            Vec::new(),
            coords(None, e.frame, o),
        ),
        ItemKind::Container(e, kind) => (
            "-".into(),
            container_name(e, kind).into_owned(),
            element_label(e, o).unwrap_or_default(),
            String::new(),
            Vec::new(),
            None,
        ),
        ItemKind::OcrGroup => ("-".into(), "ocr".into(), String::new(), String::new(), Vec::new(), None),
    }
}

#[derive(Serialize)]
struct JsonItem<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    i: Option<u32>,
    role: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    state: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<[i64; 2]>,
    #[serde(rename = "box", skip_serializing_if = "Option::is_none")]
    frame: Option<[i64; 4]>,
}

fn json_item(out: &mut String, it: &Item<'_>, o: &RenderOptions) {
    let geometry = |point: Option<Point>, frame: Option<Rect>| match o.coords {
        Coords::None => (None, None),
        Coords::Point => {
            (point.or(frame.map(|f| f.center())).map(|p| [p.x.round() as i64, p.y.round() as i64]), None)
        }
        Coords::Frame => (
            None,
            frame.map(|f| {
                [f.x.round() as i64, f.y.round() as i64, f.width.round() as i64, f.height.round() as i64]
            }),
        ),
    };
    let item = match it.kind {
        ItemKind::Mark(m) => {
            let (at, frame) = geometry(m.point, m.frame);
            JsonItem {
                i: Some(m.index),
                role: &m.role,
                label: m.label.as_deref().map(|l| clip(l, o.max_label)),
                value: m.value.as_deref().map(|v| clip(v, o.max_value)),
                state: states_list(m),
                at,
                frame,
            }
        }
        ItemKind::Text(e, kind) => {
            let (at, frame) = geometry(None, e.frame);
            JsonItem {
                i: None,
                role: kind.name().unwrap_or("text"),
                label: element_label(e, o),
                value: None,
                state: Vec::new(),
                at,
                frame,
            }
        }
        ItemKind::Container(e, kind) => JsonItem {
            i: None,
            role: kind.name().unwrap_or("group"),
            label: element_label(e, o),
            value: None,
            state: Vec::new(),
            at: None,
            frame: None,
        },
        ItemKind::OcrGroup => JsonItem {
            i: None,
            role: "ocr",
            label: None,
            value: None,
            state: Vec::new(),
            at: None,
            frame: None,
        },
    };
    if let Ok(json) = serde_json::to_string(&item) {
        out.push_str(&json);
    }
}

fn html_escape(out: &mut String, s: &str, attr: bool) {
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' if attr => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}

fn html_tag(m: &Mark) -> (&'static str, Option<&'static str>) {
    match m.kind {
        Kind::Button | Kind::MenuItem | Kind::MenuBarItem | Kind::ColorWell | Kind::Disclosure => {
            ("button", None)
        }
        Kind::Link => ("a", None),
        Kind::TextField => ("input", None),
        Kind::SearchField => ("input", Some("search")),
        Kind::TextArea => ("textarea", None),
        Kind::CheckBox => ("input", Some("checkbox")),
        Kind::Switch => ("input", Some("switch")),
        Kind::Radio => ("input", Some("radio")),
        Kind::Slider => ("input", Some("range")),
        Kind::Stepper => ("input", Some("number")),
        Kind::PopUp | Kind::ComboBox => ("select", None),
        Kind::Tab => ("tab", None),
        Kind::Row => ("row", None),
        _ => ("div", None),
    }
}

fn html_item(out: &mut String, it: &Item<'_>, o: &RenderOptions) {
    indent(out, it.depth);
    match it.kind {
        ItemKind::Mark(m) => {
            let (tag, ty) = html_tag(m);
            let _ = write!(out, "<{tag} id={}", m.index);
            if let Some(t) = ty {
                let _ = write!(out, " type={t}");
            }
            if tag == "div" {
                let _ = write!(out, " role={}", m.role);
            }
            if let Some(v) = &m.value {
                out.push_str(" value=\"");
                html_escape(out, &clip(v, o.max_value), true);
                out.push('"');
            }
            for s in states_list(m) {
                out.push(' ');
                out.push_str(s);
            }
            if let Some(c) = coords(m.point, m.frame, o) {
                let _ = write!(out, " at=\"{c}\"");
            }
            out.push('>');
            if let Some(l) = &m.label {
                html_escape(out, &clip(l, o.max_label), false);
            }
            let _ = write!(out, "</{tag}>");
        }
        ItemKind::Text(e, kind) => {
            let tag = if kind == Kind::Heading { "h2" } else { "p" };
            let _ = write!(out, "<{tag}>");
            html_escape(out, &element_label(e, o).unwrap_or_default(), false);
            let _ = write!(out, "</{tag}>");
        }
        ItemKind::Container(e, kind) => {
            let _ = write!(out, "<{}", container_name(e, kind));
            if let Some(l) = element_label(e, o) {
                out.push_str(" title=\"");
                html_escape(out, &l, true);
                out.push('"');
            }
            out.push('>');
        }
        ItemKind::OcrGroup => out.push_str("<ocr>"),
    }
}

fn close_html(out: &mut String, it: &Item<'_>) {
    indent(out, it.depth);
    match it.kind {
        ItemKind::Container(e, kind) => {
            let _ = writeln!(out, "</{}>", container_name(e, kind));
        }
        ItemKind::OcrGroup => out.push_str("</ocr>\n"),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::marks::{extract, MarkOptions};
    use cu_core::mock::MockComputer;
    use cu_core::{Accessibility, TreeOptions};

    fn mock_view() -> (Element, Vec<Mark>) {
        let mock = MockComputer::new();
        let tree = mock.tree(&TreeOptions::default()).unwrap().root;
        let marks = extract(&tree, &MarkOptions::default());
        (tree, marks)
    }

    #[test]
    fn every_format_renders_the_mock() {
        let (tree, marks) = mock_view();
        let expect = [
            (Format::Outline, "window \"Mock Window\"\n  [1] textfield \"Name\"\n  [2] button \"OK\"\n"),
            (Format::Compact, "#\trole\tlabel\tvalue\tstate\n1\ttextfield\tName\n2\tbutton\tOK\n"),
            (
                Format::Markdown,
                "| # | role | label | value | state |\n|---|---|---|---|---|\n| 1 | textfield | Name |  |  |\n| 2 | button | OK |  |  |\n",
            ),
            (Format::Json, "[\n{\"i\":1,\"role\":\"textfield\",\"label\":\"Name\"},\n{\"i\":2,\"role\":\"button\",\"label\":\"OK\"}\n]\n"),
            (
                Format::Html,
                "<window title=\"Mock Window\">\n  <input id=1>Name</input>\n  <button id=2>OK</button>\n</window>\n",
            ),
        ];
        for (format, want) in expect {
            let r = render(Some(&tree), &marks, &RenderOptions::new(format));
            assert_eq!(r.text, want, "{format:?}");
            assert_eq!((r.marks_shown, r.marks_total, r.omitted), (2, 2, 0));
            assert!(r.tokens > 0);
        }
    }

    #[test]
    fn coordinates_values_and_states() {
        let (tree, mut marks) = mock_view();
        marks[0].value = Some("Sam \"the\" user\nline two".into());
        marks[0].states.focused = true;
        let o = RenderOptions::new(Format::Outline).with_coords(Coords::Point);
        let r = render(Some(&tree), &marks, &o);
        assert!(
            r.text.contains("[1] textfield \"Name\" = \"Sam \\\"the\\\" user line two\" (focused) @400,352"),
            "{}",
            r.text
        );
        let o = RenderOptions::new(Format::Json).with_coords(Coords::Frame);
        let r = render(Some(&tree), &marks, &o);
        assert!(r.text.contains("\"state\":[\"focused\"],\"box\":[300,340,200,24]"), "{}", r.text);
        let r = render(Some(&tree), &marks, &RenderOptions::new(Format::Html));
        assert!(
            r.text.contains("<input id=1 value=\"Sam &quot;the&quot; user line two\" focused>Name</input>"),
            "{}",
            r.text
        );
    }

    #[test]
    fn budget_keeps_focused_and_reports_omissions() {
        let s = crate::fixtures::finder();
        let (tree, _) =
            crate::prune::prune(&s.tree.root, &crate::PruneOptions::default().with_viewport(s.display));
        let mut marks = extract(&tree, &MarkOptions::default());
        let search = marks.iter().position(|m| m.label.as_deref() == Some("Search")).unwrap();
        marks[search].states.focused = true;
        for format in Format::ALL {
            let full = render(Some(&tree), &marks, &RenderOptions::new(format));
            let o = RenderOptions::new(format).with_budget(full.tokens / 4);
            let r = render(Some(&tree), &marks, &o);
            assert!(r.tokens <= full.tokens / 4 + 4, "{format:?}: {} > {}", r.tokens, full.tokens / 4);
            assert!(r.omitted > 0, "{format:?}");
            assert!(r.text.contains("Search"), "{format:?} lost the focused element:\n{}", r.text);
            let o = RenderOptions { max_elements: Some(5), ..RenderOptions::new(format) };
            assert_eq!(render(Some(&tree), &marks, &o).marks_shown, 5, "{format:?}");
        }
    }

    #[test]
    fn ocr_marks_get_their_own_group() {
        let (tree, mut marks) = mock_view();
        let mut ocr = marks[1].clone();
        ocr.index = 3;
        ocr.node = None;
        ocr.source = Source::Ocr;
        ocr.label = Some("Canvas".into());
        ocr.role = "text".into();
        marks.push(ocr);
        let r = render(Some(&tree), &marks, &RenderOptions::new(Format::Outline));
        assert!(
            r.text.ends_with(
                "ocr (text seen on screen, not in the accessibility tree)\n  [3] text \"Canvas\" (ocr)\n"
            ),
            "{}",
            r.text
        );
        let r = render(Some(&tree), &marks, &RenderOptions::new(Format::Compact));
        assert!(r.text.ends_with("3\ttext\tCanvas\t\tocr\n"), "{}", r.text);
    }

    #[test]
    fn marks_without_a_tree() {
        let (_, marks) = mock_view();
        let r = render(None, &marks, &RenderOptions::new(Format::Outline));
        assert_eq!(r.text, "[1] textfield \"Name\"\n[2] button \"OK\"\n");
    }
}
