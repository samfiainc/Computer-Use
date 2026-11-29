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

use std::fmt::Write as _;

use cu_core::{Element, Point, Rect};
use serde::{Deserialize, Serialize};

use crate::marks::{Mark, Source};
use crate::prune::{thousands, truncate_in_place};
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
    /// Truncate values to this many characters (four times as many for the focused element,
    /// whose contents the agent is usually editing).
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
    /// In the flat formats (compact, Markdown, JSON), start each run of elements with a heading
    /// naming the window and region they are in (`@ window "Documents" › toolbar`), so two
    /// "Close" buttons can be told apart. On by default for compact and Markdown.
    #[serde(default)]
    pub group_headings: bool,
    /// Have [`crate::Observation::render`] add the "what can I do here" lines (see
    /// [`crate::Affordances`]) after the header.
    #[serde(default)]
    pub affordances: bool,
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
            group_headings: matches!(format, Format::Compact | Format::Markdown),
            affordances: false,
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

    /// Turn region headings in flat formats on or off.
    pub fn with_group_headings(mut self, on: bool) -> Self {
        self.group_headings = on;
        self
    }

    /// Include the affordance summary in [`crate::Observation::render`].
    pub fn with_affordances(mut self, on: bool) -> Self {
        self.affordances = on;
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
    /// A labelled leaf that is neither text nor actionable: an image with a description, a
    /// progress indicator with a value.
    Leaf(&'a Element),
    /// A scroll summary left by pruning, and the container it describes.
    Hint(&'a Element, &'a Element),
    Container(&'a Element, Kind),
    /// Synthetic parent for OCR marks in tree formats.
    OcrGroup,
}

impl ItemKind<'_> {
    fn is_structure(&self) -> bool {
        matches!(self, ItemKind::Container(..) | ItemKind::OcrGroup)
    }
}

#[derive(Debug, Clone)]
struct Item<'a> {
    kind: ItemKind<'a>,
    depth: usize,
    parent: Option<usize>,
    /// Index into the region-path table (flat formats with headings), or `NO_REGION`.
    region: u32,
    /// Inside the frontmost modal surface (sheet, dialog, open menu).
    modal: bool,
    /// Position within a run of same-kind siblings (0 for the first row of a list).
    run: u32,
}

const NO_REGION: u32 = u32::MAX;

/// Everything the renderers need to know about the tree beyond the items themselves.
struct Layout<'a> {
    items: Vec<Item<'a>>,
    /// Heading text per region.
    regions: Vec<String>,
    /// Some item is inside a modal surface.
    has_modal: bool,
    /// The likely default button (see [`crate::afford`]).
    primary: Option<u32>,
}

/// Render `marks` (and, for tree formats, the pruned `tree` they were extracted from).
pub fn render(tree: Option<&Element>, marks: &[Mark], options: &RenderOptions) -> Rendered {
    let layout = build_items(tree, marks, options);
    let items = &layout.items;
    let (selected, notes) = select(&layout, marks, options);
    let mut text = String::with_capacity(48 * items.len() + 64);
    let omitted_items = items.iter().zip(&selected).filter(|(it, s)| !**s && !it.kind.is_structure()).count();
    let noted: usize = notes.iter().map(|&(_, n)| n).sum();
    emit(&mut text, &layout, &selected, &notes, options);
    let rest = omitted_items - noted.min(omitted_items);
    if rest > 0 {
        let more = if noted > 0 { " elsewhere" } else { "" };
        match options.format {
            Format::Json => {
                // Replace the closing bracket with a trailing note object.
                let cut = text.trim_end_matches(['\n', ']']).len();
                text.truncate(cut);
                let sep = if text.ends_with('[') { "\n" } else { ",\n" };
                let _ = write!(text, "{sep}{{\"omitted\":{omitted_items}}}\n]\n");
            }
            Format::Html => {
                let _ = writeln!(text, "<!-- … {rest} more elements{more} not shown -->");
            }
            _ => {
                let _ = writeln!(text, "… {rest} more elements{more} not shown");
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

/// Containers that start a new heading in the flat formats.
fn is_region(e: &Element, kind: Kind) -> bool {
    kind.is_surface()
        || matches!(kind, Kind::Toolbar | Kind::MenuBar | Kind::Menu | Kind::TabGroup)
        || (matches!(kind, Kind::Table | Kind::Outline) && e.label().is_some())
        || e.subrole.as_deref().and_then(crate::role::landmark).is_some()
}

fn build_items<'a>(tree: Option<&'a Element>, marks: &'a [Mark], o: &RenderOptions) -> Layout<'a> {
    let tree_format = matches!(o.format, Format::Outline | Format::Html);
    let mut layout = Layout {
        items: Vec::with_capacity(marks.len() * 2),
        regions: Vec::new(),
        has_modal: false,
        primary: None,
    };
    let mut placed = vec![false; marks.len()];
    let item = |kind, depth, parent, region| Item { kind, depth, parent, region, modal: false, run: 0 };
    if let Some(root) = tree {
        let modal = crate::afford::modal_range(root).map(|m| m.nodes);
        layout.primary = crate::afford::primary_button(marks, modal.clone());
        let mut w = Walker {
            marks,
            cursor: 0,
            placed: &mut placed,
            o,
            tree_format,
            headings: !tree_format && o.group_headings,
            node: 0,
            modal,
            layout: &mut layout,
        };
        // The application node only repeats the header.
        let skip_root = Kind::of(root) == Kind::Application;
        w.walk(root, root, if skip_root { None } else { Some(0) }, None, NO_REGION);
    } else {
        for (m, p) in marks.iter().zip(&mut placed).filter(|(m, _)| m.node.is_some()) {
            layout.items.push(item(ItemKind::Mark(m), 0, None, NO_REGION));
            *p = true;
        }
    }
    // Marks the tree walk didn't place: OCR marks, or marks from another tree.
    let mut parent = None;
    let mut region = NO_REGION;
    let mut first = true;
    for (_, m) in marks.iter().enumerate().filter(|(i, _)| !placed[*i]) {
        if std::mem::take(&mut first) {
            if tree_format && o.include_containers {
                layout.items.push(item(ItemKind::OcrGroup, 0, None, NO_REGION));
                parent = Some(layout.items.len() - 1);
            } else if !tree_format && o.group_headings && !layout.regions.is_empty() {
                layout.regions.push(OCR_GROUP.to_owned());
                region = layout.regions.len() as u32 - 1;
            }
        }
        layout.items.push(item(ItemKind::Mark(m), usize::from(parent.is_some()), parent, region));
    }
    let focus = marks.iter().find(|m| m.states.focused).and_then(|m| m.point);
    number_runs(&mut layout.items, focus);
    layout.has_modal = layout.items.iter().any(|it| it.modal);
    layout
}

const OCR_GROUP: &str = "ocr (text seen on screen, not in the accessibility tree)";

/// Number each item among its siblings of the same kind (the rows of a list, the links of a
/// navigation bar, the paragraphs of a page), so long lists can be thinned under a budget.
/// Lists are thinned from the tail — or from the head, when the focused element sits past the
/// end of the list (a chat's composer below its messages: the newest messages matter most).
fn number_runs(items: &mut [Item<'_>], focus: Option<Point>) {
    use std::collections::HashMap;
    type Key = (usize, u8, Kind);
    let key = |it: &Item<'_>| -> Option<Key> {
        let parent = it.parent.map_or(0, |p| p + 1);
        match it.kind {
            ItemKind::Mark(m) => Some((parent, 0, m.kind)),
            ItemKind::Text(_, k) => Some((parent, 1, k)),
            _ => None,
        }
    };
    let center = |it: &Item<'_>| match it.kind {
        ItemKind::Mark(m) => m.frame.map(|f| f.center()),
        ItemKind::Text(e, _) => e.frame.map(|f| f.center()),
        _ => None,
    };
    // Per group: members seen, and the centres of the first and last.
    let mut groups: HashMap<Key, (u32, Option<Point>, Option<Point>)> = HashMap::new();
    for it in items.iter_mut() {
        let Some(k) = key(it) else { continue };
        let c = center(it);
        let g = groups.entry(k).or_insert((0, c, c));
        it.run = g.0;
        g.0 += 1;
        g.2 = c;
    }
    let Some(focus) = focus else { return };
    for it in items.iter_mut() {
        let Some(g) = key(it).and_then(|k| groups.get(&k)) else { continue };
        if let (count, Some(first), Some(last)) = *g {
            if count > 2 && last.distance(focus) < first.distance(focus) {
                it.run = count - 1 - it.run;
            }
        }
    }
}

struct Walker<'a, 'l> {
    marks: &'a [Mark],
    /// Marks are in pre-order, so a cursor over them finds each node's mark without a map.
    cursor: usize,
    placed: &'l mut [bool],
    o: &'l RenderOptions,
    tree_format: bool,
    headings: bool,
    node: usize,
    modal: Option<std::ops::Range<usize>>,
    layout: &'l mut Layout<'a>,
}

impl<'a> Walker<'a, '_> {
    /// The mark extracted from pre-order node `here`, if any.
    fn mark_at(&mut self, here: usize) -> Option<&'a Mark> {
        while let Some(m) = self.marks.get(self.cursor) {
            match m.node {
                Some(n) if n < here => self.cursor += 1,
                Some(n) if n == here => {
                    self.placed[self.cursor] = true;
                    self.cursor += 1;
                    return Some(m);
                }
                // Past this node, or an OCR mark: every tree mark has been seen.
                _ => return None,
            }
        }
        None
    }

    fn walk(
        &mut self,
        e: &'a Element,
        owner: &'a Element,
        depth: Option<usize>,
        parent: Option<usize>,
        region: u32,
    ) {
        let here = self.node;
        self.node += 1;
        let kind = Kind::of(e);
        let mut child_parent = parent;
        let mut child_depth = depth.map_or(0, |d| d + 1);
        let mut child_region = region;
        if let Some(d) = depth {
            let o = self.o;
            let mark = self.mark_at(here);
            if self.headings && mark.is_none() && !e.children.is_empty() && is_region(e, kind) {
                let mut path = match self.layout.regions.get(region as usize) {
                    Some(p) => format!("{p} › "),
                    None => String::new(),
                };
                path.push_str(&container_name(e, kind));
                if let Some(l) = element_label(e, o) {
                    path.push(' ');
                    quote(&mut path, &l);
                }
                self.layout.regions.push(path);
                child_region = self.layout.regions.len() as u32 - 1;
            }
            let item = if let Some(m) = mark {
                Some(ItemKind::Mark(m))
            } else if crate::prune::is_hint(e) {
                Some(ItemKind::Hint(e, owner))
            } else if kind.is_text() && e.label().is_some() {
                o.include_text.then_some(ItemKind::Text(e, kind))
            } else if self.tree_format && o.include_containers && !e.children.is_empty() {
                Some(ItemKind::Container(e, kind))
            } else if e.children.is_empty() && e.label().is_some() {
                o.include_text.then_some(ItemKind::Leaf(e))
            } else {
                None
            };
            match item {
                Some(kind) => {
                    let d = if self.tree_format { d } else { 0 };
                    let modal = self.modal.as_ref().is_some_and(|r| r.contains(&here));
                    // A container's own heading region is its children's; the item itself
                    // belongs with them when it is one of them.
                    let region = if matches!(kind, ItemKind::Hint(..)) { child_region } else { region };
                    self.layout.items.push(Item { kind, depth: d, parent, region, modal, run: 0 });
                    if matches!(kind, ItemKind::Mark(_) | ItemKind::Container(..)) {
                        child_parent = Some(self.layout.items.len() - 1);
                    } else {
                        child_depth = d;
                    }
                }
                None => child_depth = d,
            }
        }
        for c in &e.children {
            self.walk(c, e, Some(child_depth), child_parent, child_region);
        }
    }
}

/// Importance for budget ranking. Higher is kept first.
///
/// The order this produces: the focused element; everything in a modal sheet, dialog or open
/// menu; then, in the focused window and near the focus, text inputs, the default button,
/// selected items and tabs; then other labelled controls. Long runs of similar siblings (file
/// rows, menu bar items, paragraphs) lose a little with every position, so the head of every
/// list survives before the tail of any; window chrome, disabled, unlabelled and OCR-only items
/// go last.
fn score(item: &Item<'_>, cx: &ScoreCx) -> f64 {
    let in_window = |frame: Option<Rect>| match (cx.window, frame) {
        (Some(w), Some(r)) if w.contains(r.center()) => 10.0,
        _ => 0.0,
    };
    let near = |frame: Option<Rect>| {
        in_window(frame)
            + match (cx.focus, frame) {
                (Some(f), Some(r)) => 8.0 / (1.0 + r.center().distance(f) / 150.0),
                _ => 0.0,
            }
    };
    let modal = if item.modal {
        200.0
    } else if cx.has_modal {
        -15.0
    } else {
        0.0
    };
    let decay = |per: f64, cap: f64| (per * f64::from(item.run + 1).log2()).min(cap);
    match item.kind {
        ItemKind::Mark(m) => {
            let mut s = 20.0 + near(m.frame) + modal;
            if m.states.focused {
                s += 1000.0;
            }
            s += if m.label.is_some() { 6.0 } else { -8.0 };
            if m.states.disabled {
                s -= 6.0;
            }
            s += match m.interaction {
                Interaction::Edit => 9.0,
                Interaction::Open => 3.0,
                _ => 0.0,
            };
            if Some(m.index) == cx.primary {
                s += 12.0;
            }
            if m.kind == Kind::Tab {
                s += 4.0;
            }
            match m.source {
                Source::Ocr => s -= 3.0,
                Source::AxOcr => s -= 1.0,
                Source::Ax => {}
            }
            if m.kind == Kind::MenuBarItem && !item.modal {
                s -= 10.0;
            }
            if is_window_chrome(m) {
                s -= 10.0;
            }
            if m.states.selected || m.states.checked == Some(true) {
                s += 10.0;
            } else {
                s -= decay(6.0, 30.0);
            }
            s
        }
        // Text is what the screen says; it competes with controls, and its tail goes first.
        ItemKind::Text(e, kind) => {
            18.0 + near(e.frame) + modal + if kind == Kind::Heading { 8.0 } else { -decay(5.0, 24.0) }
        }
        ItemKind::Leaf(e) => 10.0 + near(e.frame) + modal,
        // One short line that says how much of a list is not on screen.
        ItemKind::Hint(..) => 34.0 + modal,
        ItemKind::Container(..) | ItemKind::OcrGroup => 0.0,
    }
}

struct ScoreCx {
    focus: Option<Point>,
    window: Option<Rect>,
    has_modal: bool,
    primary: Option<u32>,
}

/// The close / minimise / zoom buttons every window has.
fn is_window_chrome(m: &Mark) -> bool {
    m.kind == Kind::Button
        && matches!(
            m.label.as_deref(),
            Some("close button" | "minimize button" | "full screen button" | "zoom button")
        )
}

/// Decide which items to show under the budget. Containers are shown when any descendant is.
/// Also returns, for tree formats, `(container item, omitted children)` notes to print inside
/// containers that were only partly shown.
fn select(layout: &Layout<'_>, marks: &[Mark], o: &RenderOptions) -> (Vec<bool>, Vec<(usize, usize)>) {
    let items = &layout.items;
    let n = items.len();
    let content = |it: &Item<'_>| !it.kind.is_structure();
    let mark_count = items.iter().filter(|it| matches!(it.kind, ItemKind::Mark(_))).count();
    let unlimited = o.token_budget.is_none() && o.max_elements.is_none_or_ge(mark_count);
    let mut selected = vec![false; n];
    if unlimited {
        for (i, it) in items.iter().enumerate() {
            if content(it) {
                select_with_ancestors(items, &mut selected, i);
            }
        }
        return (selected, Vec::new());
    }
    let cx = ScoreCx {
        focus: marks.iter().find(|m| m.states.focused).and_then(|m| m.point),
        window: o.focus_window,
        has_modal: layout.has_modal,
        primary: layout.primary,
    };
    let mut order: Vec<usize> = (0..n).filter(|&i| content(&items[i])).collect();
    let scores: Vec<f64> = items.iter().map(|it| score(it, &cx)).collect();
    order.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
    let tree_format = matches!(o.format, Format::Outline | Format::Html);
    // Budgets are tracked in hundredths of a token so per-line rounding doesn't accumulate.
    let budget = o.token_budget.map_or(u64::MAX, |b| b as u64 * 100);
    // Room for the format's fixed parts, the closing "N more" note, and (tree formats) the
    // per-container notes.
    let note_reserve = if tree_format { (budget / 12).clamp(1200, 6000) } else { 0 };
    let mut used = fixed_cost(o) * 100 + 1200 + if budget == u64::MAX { 0 } else { note_reserve };
    let mut marks_left = o.max_elements.unwrap_or(usize::MAX);
    let mut region_open = vec![false; layout.regions.len()];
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
            line.push('\n');
            cost += o.estimator.estimate_centi(&line) + closing_cost(&items[k], o);
            j = items[k].parent;
        }
        let region = items[i].region as usize;
        let opens_region = region_open.get(region).is_some_and(|open| !open);
        if opens_region {
            line.clear();
            write_heading(&mut line, &layout.regions[region], o);
            cost += o.estimator.estimate_centi(&line);
        }
        if used.saturating_add(cost) > budget {
            continue;
        }
        used += cost;
        if opens_region {
            region_open[region] = true;
        }
        select_with_ancestors(items, &mut selected, i);
        if is_mark {
            marks_left -= 1;
        }
    }
    // Per-container notes for partly shown containers, largest omissions first.
    let mut notes = Vec::new();
    if tree_format {
        let mut omitted: Vec<usize> = vec![0; n];
        for (i, it) in items.iter().enumerate() {
            if selected[i] || !content(it) {
                continue;
            }
            // Charge the omission to the nearest ancestor that is shown.
            let mut p = it.parent;
            while let Some(k) = p {
                if selected[k] {
                    if items[k].kind.is_structure() {
                        omitted[k] += 1;
                    }
                    break;
                }
                p = items[k].parent;
            }
        }
        let mut candidates: Vec<(usize, usize)> =
            omitted.iter().enumerate().filter(|(_, &c)| c > 0).map(|(i, &c)| (i, c)).collect();
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut reserve = note_reserve;
        for (i, c) in candidates {
            let cost = 700 + if o.format == Format::Html { 300 } else { 0 };
            if reserve < cost {
                break;
            }
            reserve -= cost;
            notes.push((i, c));
        }
        notes.sort_unstable();
    }
    (selected, notes)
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

fn fixed_cost(o: &RenderOptions) -> u64 {
    let mut s = String::new();
    match o.format {
        Format::Compact => compact_header(&mut s, o),
        Format::Markdown => markdown_header(&mut s, o),
        Format::Json => s.push_str("[\n]\n"),
        _ => {}
    }
    o.estimator.estimate(&s) as u64
}

fn closing_cost(item: &Item<'_>, o: &RenderOptions) -> u64 {
    match (o.format, item.kind) {
        (Format::Html, ItemKind::Container(..) | ItemKind::OcrGroup) => 400,
        _ => 0,
    }
}

/// A region heading line for the flat formats (with its line break).
fn write_heading(out: &mut String, path: &str, o: &RenderOptions) {
    match o.format {
        Format::Markdown => {
            let _ = writeln!(
                out,
                "| | **{}** | | | |{}",
                path.replace('|', "\\|"),
                if o.coords == Coords::None { "" } else { " |" }
            );
        }
        Format::Json => {
            out.push_str("{\"region\":");
            out.push_str(&serde_json::to_string(path).unwrap_or_default());
            out.push('}');
        }
        _ => {
            let _ = writeln!(out, "@ {path}");
        }
    }
}

fn emit(
    out: &mut String,
    layout: &Layout<'_>,
    selected: &[bool],
    notes: &[(usize, usize)],
    o: &RenderOptions,
) {
    let items = &layout.items;
    match o.format {
        Format::Compact => compact_header(out, o),
        Format::Markdown => markdown_header(out, o),
        Format::Json => out.push_str("[\n"),
        _ => {}
    }
    let tree_format = matches!(o.format, Format::Outline | Format::Html);
    // Containers awaiting their closing tag (HTML) or their "N more" note.
    let mut open: Vec<usize> = Vec::new();
    let mut first_json = true;
    let mut region = NO_REGION;
    let close = |out: &mut String, top: usize| {
        if let Ok(k) = notes.binary_search_by_key(&top, |&(i, _)| i) {
            indent(out, items[top].depth + 1);
            let count = notes[k].1;
            if o.format == Format::Html {
                let _ = writeln!(out, "<!-- … {count} more -->");
            } else {
                let _ = writeln!(out, "… {count} more");
            }
        }
        if o.format == Format::Html {
            close_html(out, &items[top]);
        }
    };
    for (i, it) in items.iter().enumerate() {
        if !selected[i] {
            continue;
        }
        if tree_format {
            while let Some(&top) = open.last() {
                if items[top].depth >= it.depth {
                    close(out, top);
                    open.pop();
                } else {
                    break;
                }
            }
        }
        let heading = it.region != region && (it.region as usize) < layout.regions.len();
        if o.format == Format::Json {
            if !first_json {
                out.push_str(",\n");
            }
            first_json = false;
            if heading {
                write_heading(out, &layout.regions[it.region as usize], o);
                out.push_str(",\n");
            }
        } else if heading {
            write_heading(out, &layout.regions[it.region as usize], o);
        }
        region = it.region;
        write_item(out, it, o);
        if o.format != Format::Json {
            out.push('\n');
        }
        if tree_format && it.kind.is_structure() {
            open.push(i);
        }
    }
    while let Some(top) = open.pop() {
        close(out, top);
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

/// Append `s` — line breaks and tabs as spaces, cut to `max` characters with a trailing `…`
/// exactly as [`clip`] cuts — passing each character through `put`. No allocation.
fn push_clipped(out: &mut String, s: &str, max: usize, mut put: impl FnMut(&mut String, char)) {
    let cut = if s.len() <= max { None } else { s.char_indices().nth(max.saturating_sub(1)).map(|(i, _)| i) };
    let body = match cut {
        _ if max == 0 => "",
        Some(i) => s[..i].trim_end(),
        None => s,
    };
    for c in body.chars() {
        put(out, if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c });
    }
    if cut.is_some() && max > 0 {
        out.push('…');
    }
}

/// `"s"`, clipped to `max` characters, with `"` and `\` escaped.
fn quote_clipped(out: &mut String, s: &str, max: usize) {
    out.push('"');
    push_clipped(out, s, max, |out, c| {
        if matches!(c, '"' | '\\') {
            out.push('\\');
        }
        out.push(c);
    });
    out.push('"');
}

fn clip(s: &str, max: usize) -> String {
    let mut s = s.replace(['\n', '\r', '\t'], " ");
    truncate_in_place(&mut s, max);
    s
}

fn element_label(e: &Element, o: &RenderOptions) -> Option<String> {
    e.label().map(|l| clip(l, o.max_label))
}

fn container_name(e: &Element, _kind: Kind) -> std::borrow::Cow<'static, str> {
    short_role(&e.role, e.subrole.as_deref())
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

/// States worth showing on something that is not a mark (a selected group, a focused table).
fn element_states(e: &Element) -> Vec<&'static str> {
    [e.focused.then_some("focused"), e.selected.then_some("selected")].into_iter().flatten().collect()
}

/// A mark's value, clipped; `Some(total)` when it was cut, so the agent knows how much is
/// missing. The focused element gets four times the room.
fn mark_value(m: &Mark, o: &RenderOptions) -> Option<(String, Option<usize>)> {
    let v = m.value.as_deref()?;
    let max = if m.states.focused { o.max_value.saturating_mul(4) } else { o.max_value };
    let clipped = clip(v, max);
    let total = (clipped.len() < v.len()).then(|| v.chars().count()).filter(|&t| t > max);
    Some((clipped, total))
}

/// [`mark_value`] as one string, for formats without a separate place for the length.
fn mark_value_inline(m: &Mark, o: &RenderOptions) -> Option<String> {
    mark_value(m, o).map(|(v, total)| match total {
        Some(t) => format!("{v} ({} chars)", thousands(t)),
        None => v,
    })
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

/// A scroll summary for the flat formats, which have no container line to hang it under:
/// `outline "sidebar": rows 1–19 of 28 · scroll down for 9 more`.
fn flat_hint(hint: &Element, owner: &Element, o: &RenderOptions) -> String {
    let mut s = short_role(&owner.role, owner.subrole.as_deref()).into_owned();
    if let Some(l) = element_label(owner, o) {
        s.push(' ');
        quote(&mut s, &l);
    }
    s.push_str(": ");
    s.push_str(hint.title.as_deref().unwrap_or_default());
    s
}

fn leaf_role(e: &Element) -> std::borrow::Cow<'static, str> {
    short_role(&e.role, e.subrole.as_deref())
}

/// Label and value of a labelled non-text leaf: `image "Profile photo"`, `progress = "0.4"`.
fn leaf_parts(e: &Element, o: &RenderOptions) -> (Option<String>, Option<String>) {
    let name = [&e.title, &e.description].into_iter().flatten().find(|s| !s.is_empty());
    let value = e.value.as_deref().filter(|v| !v.is_empty() && Some(*v) != name.map(String::as_str));
    (name.map(|l| clip(l, o.max_label)), value.map(|v| clip(v, o.max_value)))
}

fn outline_item(out: &mut String, it: &Item<'_>, o: &RenderOptions) {
    indent(out, it.depth);
    let states = |out: &mut String, states: &[&str]| {
        if !states.is_empty() {
            let _ = write!(out, " ({})", states.join(", "));
        }
    };
    match it.kind {
        ItemKind::Mark(m) => {
            let _ = write!(out, "[{}] {}", m.index, m.role);
            if let Some(l) = &m.label {
                out.push(' ');
                quote_clipped(out, l, o.max_label);
            }
            if let Some((v, total)) = mark_value(m, o) {
                out.push_str(" = ");
                quote(out, &v);
                if let Some(t) = total {
                    let _ = write!(out, " ({} chars)", thousands(t));
                }
            }
            states(out, &states_list(m));
            if let Some(c) = coords(m.point, m.frame, o) {
                let _ = write!(out, " @{c}");
            }
        }
        ItemKind::Text(e, kind) => {
            out.push_str(if kind == Kind::Heading { "heading " } else { "text " });
            quote_clipped(out, e.label().unwrap_or_default(), o.max_label);
            states(out, &element_states(e));
            if let Some(c) = coords(None, e.frame, o) {
                let _ = write!(out, " @{c}");
            }
        }
        ItemKind::Leaf(e) => {
            out.push_str(&leaf_role(e));
            let (label, value) = leaf_parts(e, o);
            if let Some(l) = label {
                out.push(' ');
                quote(out, &l);
            }
            if let Some(v) = value {
                out.push_str(" = ");
                quote(out, &v);
            }
            states(out, &element_states(e));
            if let Some(c) = coords(None, e.frame, o) {
                let _ = write!(out, " @{c}");
            }
        }
        ItemKind::Hint(e, _) => {
            let _ = write!(out, "({})", e.title.as_deref().unwrap_or_default());
        }
        ItemKind::Container(e, kind) => {
            out.push_str(&container_name(e, kind));
            if let Some(l) = element_label(e, o) {
                out.push(' ');
                quote(out, &l);
            }
            states(out, &element_states(e));
        }
        ItemKind::OcrGroup => out.push_str(OCR_GROUP),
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
            mark_value_inline(m, o).unwrap_or_default(),
            states_list(m),
            coords(m.point, m.frame, o),
        ),
        ItemKind::Text(e, kind) => (
            "-".into(),
            container_name(e, kind).into_owned(),
            element_label(e, o).unwrap_or_default(),
            String::new(),
            element_states(e),
            coords(None, e.frame, o),
        ),
        ItemKind::Leaf(e) => {
            let (label, value) = leaf_parts(e, o);
            (
                "-".into(),
                leaf_role(e).into_owned(),
                label.unwrap_or_default(),
                value.unwrap_or_default(),
                element_states(e),
                coords(None, e.frame, o),
            )
        }
        ItemKind::Hint(e, owner) => {
            ("-".into(), "scroll".into(), flat_hint(e, owner, o), String::new(), Vec::new(), None)
        }
        ItemKind::Container(e, kind) => (
            "-".into(),
            container_name(e, kind).into_owned(),
            element_label(e, o).unwrap_or_default(),
            String::new(),
            element_states(e),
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
    let role;
    let plain = |role, label| JsonItem {
        i: None,
        role,
        label,
        value: None,
        state: Vec::new(),
        at: None,
        frame: None,
    };
    let item = match it.kind {
        ItemKind::Mark(m) => {
            let (at, frame) = geometry(m.point, m.frame);
            JsonItem {
                i: Some(m.index),
                role: &m.role,
                label: m.label.as_deref().map(|l| clip(l, o.max_label)),
                value: mark_value_inline(m, o),
                state: states_list(m),
                at,
                frame,
            }
        }
        ItemKind::Text(e, kind) => {
            let (at, frame) = geometry(None, e.frame);
            JsonItem {
                state: element_states(e),
                at,
                frame,
                ..plain(kind.name().unwrap_or("text"), element_label(e, o))
            }
        }
        ItemKind::Leaf(e) => {
            let (at, frame) = geometry(None, e.frame);
            let (label, value) = leaf_parts(e, o);
            role = leaf_role(e);
            JsonItem { value, state: element_states(e), at, frame, ..plain(&role, label) }
        }
        ItemKind::Hint(e, owner) => plain("scroll", Some(flat_hint(e, owner, o))),
        ItemKind::Container(e, kind) => {
            role = container_name(e, kind);
            JsonItem { state: element_states(e), ..plain(&role, element_label(e, o)) }
        }
        ItemKind::OcrGroup => plain("ocr", None),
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
        Kind::TextField if m.role == "securefield" => ("input", Some("password")),
        Kind::TextField => ("input", None),
        Kind::SearchField => ("input", Some("search")),
        Kind::TextArea => ("textarea", None),
        Kind::CheckBox => ("input", Some("checkbox")),
        Kind::Switch => ("input", Some("switch")),
        Kind::Radio if m.role == "tab" => ("tab", None),
        Kind::Radio => ("input", Some("radio")),
        Kind::Slider => ("input", Some("range")),
        Kind::Stepper => ("input", Some("number")),
        Kind::PopUp | Kind::ComboBox => ("select", None),
        Kind::Tab => ("tab", None),
        Kind::Row => ("row", None),
        Kind::Cell => ("cell", None),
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
            if let Some(v) = mark_value_inline(m, o) {
                out.push_str(" value=\"");
                html_escape(out, &v, true);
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
            let _ = write!(out, "<{tag}");
            for s in element_states(e) {
                out.push(' ');
                out.push_str(s);
            }
            out.push('>');
            html_escape(out, &element_label(e, o).unwrap_or_default(), false);
            let _ = write!(out, "</{tag}>");
        }
        ItemKind::Leaf(e) => {
            let role = leaf_role(e);
            let tag = if role == "image" { "img" } else { &*role };
            let (label, value) = leaf_parts(e, o);
            let _ = write!(out, "<{tag}");
            if let Some(l) = label {
                out.push_str(if tag == "img" { " alt=\"" } else { " title=\"" });
                html_escape(out, &l, true);
                out.push('"');
            }
            if let Some(v) = value {
                out.push_str(" value=\"");
                html_escape(out, &v, true);
                out.push('"');
            }
            out.push_str("/>");
        }
        ItemKind::Hint(e, _) => {
            out.push_str("<!-- ");
            out.push_str(e.title.as_deref().unwrap_or_default());
            out.push_str(" -->");
        }
        ItemKind::Container(e, kind) => {
            let _ = write!(out, "<{}", container_name(e, kind));
            if let Some(l) = element_label(e, o) {
                out.push_str(" title=\"");
                html_escape(out, &l, true);
                out.push('"');
            }
            for s in element_states(e) {
                out.push(' ');
                out.push_str(s);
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
            (
                Format::Compact,
                "#\trole\tlabel\tvalue\tstate\n@ window \"Mock Window\"\n1\ttextfield\tName\n2\tbutton\tOK\n",
            ),
            (
                Format::Markdown,
                "| # | role | label | value | state |\n|---|---|---|---|---|\n| | **window \"Mock Window\"** | | | |\n| 1 | textfield | Name |  |  |\n| 2 | button | OK |  |  |\n",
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
