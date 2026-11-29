//! Tree pruning: turn a raw accessibility tree (often thousands of nodes, mostly layout wrappers)
//! into a small tree of things an agent can read or act on.
//!
//! The output is still a [`cu_core::Element`] tree, so anything that consumes trees can consume a
//! pruned one. What changes:
//!
//! * invisible nodes are gone: zero-size elements, elements outside the viewport, and elements
//!   scrolled out of their window / scroll area / web area;
//! * window chrome (scroll bars, splitters, grow boxes, column objects) is gone;
//! * layout-only containers (unlabelled groups, scroll areas, split groups, cells) are spliced
//!   into their parent and single-child chains are collapsed;
//! * static text inside controls and rows is folded into the control's label;
//! * text nodes are canonicalised: their content lives in `title`, never `value`;
//! * siblings are sorted into reading order (rows top to bottom, then left to right), so a
//!   pre-order walk of the result *is* reading order;
//! * `actions` survive only on elements that are still interactive.
//!
//! [`Profile`] picks sensible defaults; every rule can be toggled on [`PruneOptions`].

use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use cu_core::{Element, Rect, Tree};
use serde::{Deserialize, Serialize};

use crate::role::{interaction_of, Kind, Strength};

/// Preset pruning aggressiveness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    /// Controls plus short text. Flattens every non-surface container; truncates text to 60 chars.
    Minimal,
    /// Controls, text and meaningful structure (toolbars, lists, labelled groups). The default.
    #[default]
    Balanced,
    /// Everything visible with information in it; structure kept as-is.
    Full,
}

/// Pruning rules. Build with [`PruneOptions::profile`] and adjust fields as needed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PruneOptions {
    /// Drop elements whose frame lies entirely outside this rectangle (usually the union of the
    /// displays).
    pub viewport: Option<Rect>,
    /// Also clip by windows, scroll areas and web areas, dropping content scrolled out of view.
    pub clip_to_containers: bool,
    /// Drop scroll bars, splitters, grow areas and column objects.
    pub drop_chrome: bool,
    /// Splice unlabelled layout containers (groups, scroll areas, split groups, cells) into their
    /// parent.
    pub flatten_layout: bool,
    /// Splice every non-interactive container except windows, sheets, dialogs and web areas —
    /// even labelled ones.
    pub flatten_semantic: bool,
    /// Replace an uninformative container that has a single child with that child.
    pub collapse_single_child: bool,
    /// Fold static text (and unlabelled images) inside controls and rows into their label, and
    /// merge runs of sibling text inside unlabelled containers.
    pub merge_text: bool,
    /// Drop exact duplicate siblings and text that repeats its parent's label.
    pub dedupe: bool,
    /// Sort siblings into reading order.
    pub sort_reading_order: bool,
    /// Truncate text nodes to this many characters.
    pub text_limit: Option<usize>,
    /// Cap on labels built by merging text.
    pub max_label_len: usize,
    /// Nodes deeper than this are dropped (guards against pathological trees).
    pub max_depth: usize,
}

impl Default for PruneOptions {
    fn default() -> Self {
        Self::profile(Profile::Balanced)
    }
}

impl PruneOptions {
    /// The rule set for a profile.
    pub fn profile(profile: Profile) -> Self {
        let base = Self {
            viewport: None,
            clip_to_containers: true,
            drop_chrome: true,
            flatten_layout: true,
            flatten_semantic: false,
            collapse_single_child: true,
            merge_text: true,
            dedupe: true,
            sort_reading_order: true,
            text_limit: Some(200),
            max_label_len: 160,
            max_depth: 512,
        };
        match profile {
            Profile::Minimal => {
                Self { flatten_semantic: true, text_limit: Some(60), max_label_len: 80, ..base }
            }
            Profile::Balanced => base,
            Profile::Full => Self {
                drop_chrome: false,
                flatten_layout: false,
                collapse_single_child: false,
                merge_text: false,
                dedupe: false,
                text_limit: None,
                max_label_len: 1000,
                ..base
            },
        }
    }

    /// Set the viewport.
    pub fn with_viewport(mut self, viewport: Rect) -> Self {
        self.viewport = Some(viewport);
        self
    }
}

/// What pruning removed, for reports and tuning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PruneStats {
    pub input_nodes: usize,
    pub output_nodes: usize,
    /// Subtrees dropped for lying outside the viewport or a clipping container.
    pub offscreen: usize,
    pub zero_size: usize,
    pub chrome: usize,
    /// Leaves with no label, value or interactivity.
    pub empty: usize,
    /// Containers spliced into their parent.
    pub flattened: usize,
    /// Text nodes folded into a parent label or merged with siblings.
    pub merged: usize,
    pub deduped: usize,
    pub too_deep: usize,
}

/// Prune a tree. The root is always kept (possibly with no children).
pub fn prune(root: &Element, options: &PruneOptions) -> (Element, PruneStats) {
    let mut p = Pruner { o: options, stats: PruneStats { input_nodes: root.count(), ..Default::default() } };
    let mut out = Vec::with_capacity(1);
    p.walk(root, options.viewport, 0, false, &mut out);
    let root = if out.len() == 1 && out[0].role == root.role {
        out.pop().unwrap_or_default()
    } else {
        let mut wrapper = shallow(root);
        wrapper.children = out;
        wrapper
    };
    p.stats.output_nodes = root.count();
    (root, p.stats)
}

/// Prune a [`Tree`], keeping its metadata.
pub fn prune_tree(tree: &Tree, options: &PruneOptions) -> (Tree, PruneStats) {
    let (root, stats) = prune(&tree.root, options);
    (Tree { pid: tree.pid, app_name: tree.app_name.clone(), root, truncated: tree.truncated }, stats)
}

struct Pruner<'a> {
    o: &'a PruneOptions,
    stats: PruneStats,
}

impl Pruner<'_> {
    /// Push the pruned form of `e` (zero, one or several elements) onto `out`. Returns whether
    /// anything pushed is, or contains, an interactive element.
    fn walk(
        &mut self,
        e: &Element,
        clip: Option<Rect>,
        depth: usize,
        in_control: bool,
        out: &mut Vec<Element>,
    ) -> bool {
        if depth > self.o.max_depth {
            self.stats.too_deep += 1;
            return false;
        }
        let kind = Kind::of(e);
        if self.o.drop_chrome && kind.is_chrome() {
            self.stats.chrome += 1;
            return false;
        }
        let zero = e.frame.is_some_and(|f| f.is_empty());
        if let (Some(f), Some(c), false) = (e.frame, clip, zero) {
            if !f.intersects(&c) {
                self.stats.offscreen += 1;
                return false;
            }
        }
        let mut child_clip = clip;
        if let (true, true, Some(f)) = (self.o.clip_to_containers && kind.clips(), !zero, e.frame) {
            child_clip = Some(clip.and_then(|c| c.intersection(&f)).unwrap_or(f));
        }

        let mut inter = interaction_of(kind, e);
        if in_control && matches!(inter, Some((_, Strength::Weak))) {
            inter = None;
        }
        let strong = matches!(inter, Some((_, Strength::Strong)));

        let mut kids = Vec::with_capacity(e.children.len());
        let mut kids_interactive = false;
        for c in &e.children {
            kids_interactive |= self.walk(c, child_clip, depth + 1, in_control || strong, &mut kids);
        }
        // Weak (action-only) interactivity goes to the innermost candidate.
        if matches!(inter, Some((_, Strength::Weak))) && (kids_interactive || zero) {
            inter = None;
        }

        if zero && !kind.is_surface() {
            self.stats.zero_size += 1;
            out.append(&mut kids);
            return kids_interactive;
        }

        let mut node = self.shallow_clean(e, kind, inter.is_some());
        if self.o.sort_reading_order {
            sort_reading_order(&mut kids);
        }
        if self.o.merge_text {
            self.absorb_text(&mut node, kind, inter.is_some(), &mut kids);
        }
        if self.o.dedupe {
            self.dedupe(&mut kids);
        }
        let interactive = inter.is_some() || (kids_interactive && !kids.is_empty());
        let informative = inter.is_some() || kind.is_text() || node.label().is_some();

        if kind.is_surface() || depth == 0 {
            node.children = kids;
            out.push(node);
            return interactive;
        }
        if kids.is_empty() && !informative {
            self.stats.empty += 1;
            return false;
        }
        // A run of plain text inside an unlabelled layout container becomes one text node.
        if self.o.merge_text
            && kind.is_layout()
            && !informative
            && kids.len() >= 2
            && kids.iter().all(is_leaf_text)
        {
            self.stats.merged += kids.len() - 1;
            out.push(self.merge_texts(kids));
            return false;
        }
        let container = !kids.is_empty() && inter.is_none() && !kind.is_text();
        let flatten = container
            && ((self.o.flatten_semantic) || (!informative && self.o.flatten_layout && kind.is_layout()));
        if flatten {
            self.stats.flattened += 1;
            out.append(&mut kids);
            return interactive;
        }
        if container && self.o.collapse_single_child && kids.len() == 1 {
            let only = &mut kids[0];
            if !informative {
                self.stats.flattened += 1;
                out.append(&mut kids);
                return interactive;
            }
            // A labelled wrapper around one unlabelled control: hand the label down.
            if only.label().is_none() && interaction_of(Kind::of(only), only).is_some() {
                only.title = node.title.take().or_else(|| node.description.take());
                self.stats.flattened += 1;
                out.append(&mut kids);
                return interactive;
            }
        }
        node.children = kids;
        out.push(node);
        interactive
    }

    /// Copy `e` without children, normalising labels.
    fn shallow_clean(&self, e: &Element, kind: Kind, interactive: bool) -> Element {
        let mut title = clean(e.title.as_deref());
        let mut description = clean(e.description.as_deref());
        let mut value = e.value.clone().filter(|v| !v.is_empty());
        if description.is_some() && description == title {
            description = None;
        }
        if kind.is_text() {
            // Text content lives in `title`.
            title = title.or(description.take()).or_else(|| clean(value.as_deref()));
            value = None;
            if let (Some(limit), Some(t)) = (self.o.text_limit, title.as_mut()) {
                truncate_in_place(t, limit);
            }
        }
        Element {
            id: e.id.clone(),
            role: e.role.clone(),
            subrole: e.subrole.clone(),
            title,
            value,
            description,
            identifier: e.identifier.clone(),
            frame: e.frame,
            enabled: e.enabled,
            focused: e.focused,
            selected: e.selected,
            actions: if interactive { e.actions.clone() } else { Vec::new() },
            children: Vec::new(),
        }
    }

    /// Fold text children into controls and rows.
    fn absorb_text(&mut self, node: &mut Element, kind: Kind, interactive: bool, kids: &mut Vec<Element>) {
        if kids.is_empty() {
            return;
        }
        let absorbs = interactive || matches!(kind, Kind::Row | Kind::Heading);
        if let Some(label) = node.label().map(str::to_owned) {
            // Children that only repeat the label carry nothing.
            let before = kids.len();
            kids.retain(|k| !(is_leaf_text(k) && k.label().is_some_and(|t| label_repeats(&label, t))));
            if absorbs {
                kids.retain(|k| {
                    !(k.children.is_empty() && Kind::of(k) == Kind::Image && k.label().is_none())
                });
            }
            self.stats.merged += before - kids.len();
            return;
        }
        if !absorbs {
            return;
        }
        let is_row = kind == Kind::Row;
        let mut parts: Vec<String> = Vec::new();
        let before = kids.len();
        kids.retain_mut(|k| {
            let kk = Kind::of(k);
            let absorbable = k.children.is_empty()
                && (kk.is_text() || kk == Kind::Image || (is_row && kk.is_editable() && !k.focused));
            if !absorbable {
                return true;
            }
            let text = if kk.is_editable() {
                k.value.take().or_else(|| k.title.take())
            } else {
                k.title.take().or_else(|| k.description.take())
            };
            if let Some(t) = text.filter(|t| !t.is_empty()) {
                if !parts.iter().any(|p| p == &t) {
                    parts.push(t);
                }
            }
            false
        });
        self.stats.merged += before - kids.len();
        if !parts.is_empty() {
            let mut label = parts.join(if is_row { " · " } else { " " });
            truncate_in_place(&mut label, self.o.max_label_len);
            node.title = Some(label);
        }
    }

    fn dedupe(&mut self, kids: &mut Vec<Element>) {
        if kids.len() < 2 {
            return;
        }
        let mut seen: HashSet<u64> = HashSet::with_capacity(kids.len());
        let before = kids.len();
        let mut prev_text: Option<(String, Option<Rect>)> = None;
        kids.retain(|k| {
            if !seen.insert(identity_hash(k)) {
                return false;
            }
            if is_leaf_text(k) {
                let t = k.title.clone().unwrap_or_default();
                if let Some((pt, pf)) = &prev_text {
                    let overlapping = match (pf, k.frame) {
                        (Some(a), Some(b)) => a.intersects(&b),
                        _ => true,
                    };
                    if *pt == t && overlapping {
                        return false;
                    }
                }
                prev_text = Some((t, k.frame));
            }
            true
        });
        self.stats.deduped += before - kids.len();
    }

    fn merge_texts(&self, kids: Vec<Element>) -> Element {
        let mut frame: Option<Rect> = None;
        let mut text = String::new();
        for k in &kids {
            if let Some(f) = k.frame {
                frame = Some(frame.map_or(f, |u| u.union(&f)));
            }
            if let Some(t) = &k.title {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(t);
            }
        }
        if let Some(limit) = self.o.text_limit {
            truncate_in_place(&mut text, limit);
        }
        let mut merged = Element::new("AXStaticText");
        merged.title = Some(text);
        merged.frame = frame;
        merged
    }
}

fn shallow(e: &Element) -> Element {
    Element { children: Vec::new(), ..e.clone() }
}

fn is_leaf_text(e: &Element) -> bool {
    e.children.is_empty() && Kind::of(e).is_text()
}

/// Whether child text `t` adds nothing to a parent labelled `label`.
fn label_repeats(label: &str, t: &str) -> bool {
    t.eq_ignore_ascii_case(label) || (t.len() >= 3 && label.to_lowercase().contains(&t.to_lowercase()))
}

fn identity_hash(e: &Element) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    e.role.hash(&mut h);
    e.title.hash(&mut h);
    e.value.hash(&mut h);
    e.description.hash(&mut h);
    if let Some(f) = e.frame {
        [f.x, f.y, f.width, f.height].map(|v| v.round() as i64).hash(&mut h);
    }
    // Elements with distinct handles are never duplicates, unless both are frameless clones.
    e.id.hash(&mut h);
    h.finish()
}

/// Trim and collapse internal whitespace; `None` when nothing is left.
pub(crate) fn clean(s: Option<&str>) -> Option<String> {
    let s = s?.trim();
    if s.is_empty() {
        return None;
    }
    let needs_work =
        s.as_bytes().windows(2).any(|w| w[0].is_ascii_whitespace() && w[1].is_ascii_whitespace())
            || s.bytes().any(|b| b == b'\n' || b == b'\t' || b == b'\r');
    if !needs_work {
        return Some(s.to_owned());
    }
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    Some(out)
}

/// Truncate to at most `max` characters, ending with `…` when cut.
pub(crate) fn truncate_in_place(s: &mut String, max: usize) {
    if max == 0 {
        s.clear();
        return;
    }
    if s.len() <= max {
        return;
    }
    if let Some((i, _)) = s.char_indices().nth(max - 1) {
        s.truncate(i);
        let trimmed = s.trim_end().len();
        s.truncate(trimmed);
        s.push('…');
    }
}

/// Sort siblings into reading order: group into rows by vertical overlap, rows top to bottom,
/// each row left to right. Leaves the order alone if any sibling lacks a frame.
pub fn sort_reading_order(items: &mut [Element]) {
    if items.len() < 2 || items.iter().any(|e| e.frame.is_none()) {
        return;
    }
    let mut keyed: Vec<(usize, Rect)> =
        items.iter().map(|e| e.frame.unwrap_or_default()).enumerate().collect();
    let order = reading_order(&mut keyed);
    if order.iter().enumerate().all(|(i, &j)| i == j) {
        return;
    }
    apply_permutation(items, &order);
}

/// Reading order of `(original_index, rect)` pairs; returns original indices in order.
pub(crate) fn reading_order(keyed: &mut [(usize, Rect)]) -> Vec<usize> {
    keyed.sort_by(|a, b| a.1.y.total_cmp(&b.1.y).then(a.1.x.total_cmp(&b.1.x)).then(a.0.cmp(&b.0)));
    let mut order = Vec::with_capacity(keyed.len());
    let mut row_start = 0;
    while row_start < keyed.len() {
        let band = keyed[row_start].1;
        let mut end = row_start + 1;
        while end < keyed.len() && same_row(&band, &keyed[end].1) {
            end += 1;
        }
        let row = &mut keyed[row_start..end];
        row.sort_by(|a, b| a.1.x.total_cmp(&b.1.x).then(a.1.y.total_cmp(&b.1.y)).then(a.0.cmp(&b.0)));
        order.extend(row.iter().map(|(i, _)| *i));
        row_start = end;
    }
    order
}

/// `b` belongs to the row started by `band` when they overlap vertically by at least half of the
/// shorter one's height.
fn same_row(band: &Rect, b: &Rect) -> bool {
    let overlap = band.bottom().min(b.bottom()) - band.y.max(b.y);
    let shorter = band.height.min(b.height).max(1.0);
    overlap >= shorter * 0.5
}

fn apply_permutation(items: &mut [Element], order: &[usize]) {
    let mut taken: Vec<Option<Element>> = items.iter_mut().map(|e| Some(std::mem::take(e))).collect();
    for (slot, &src) in items.iter_mut().zip(order) {
        *slot = taken[src].take().unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::ElementId;

    fn el(role: &str, frame: (f64, f64, f64, f64)) -> Element {
        let mut e = Element::new(role);
        e.frame = Some(Rect::new(frame.0, frame.1, frame.2, frame.3));
        e
    }

    fn titled(role: &str, title: &str, frame: (f64, f64, f64, f64)) -> Element {
        let mut e = el(role, frame);
        e.title = Some(title.into());
        e
    }

    fn text(t: &str, frame: (f64, f64, f64, f64)) -> Element {
        let mut e = el("AXStaticText", frame);
        e.value = Some(t.into());
        e
    }

    fn window(children: Vec<Element>) -> Element {
        let mut w = titled("AXWindow", "Win", (0.0, 0.0, 800.0, 600.0));
        w.children = children;
        w
    }

    fn roles(e: &Element) -> Vec<(String, usize)> {
        e.iter().map(|(e, d)| (e.role.clone(), d)).collect()
    }

    #[test]
    fn collapses_single_child_chains_and_layout_groups() {
        let mut g3 = el("AXGroup", (10.0, 10.0, 100.0, 40.0));
        g3.children = vec![
            titled("AXButton", "Go", (10.0, 10.0, 50.0, 20.0)),
            titled("AXButton", "Stop", (70.0, 10.0, 50.0, 20.0)),
        ];
        let mut g2 = el("AXGroup", (10.0, 10.0, 100.0, 40.0));
        g2.children = vec![g3];
        let mut g1 = el("AXSplitGroup", (0.0, 0.0, 800.0, 600.0));
        g1.children = vec![g2, el("AXSplitter", (400.0, 0.0, 1.0, 600.0))];
        let (out, stats) = prune(&window(vec![g1]), &PruneOptions::default());
        assert_eq!(roles(&out), [("AXWindow".into(), 0), ("AXButton".into(), 1), ("AXButton".into(), 1)]);
        assert_eq!(stats.chrome, 1);
        assert_eq!(stats.flattened, 3);
        assert_eq!(stats.input_nodes, 7);
        assert_eq!(stats.output_nodes, 3);
    }

    #[test]
    fn drops_zero_size_and_offscreen() {
        let mut scroll = el("AXScrollArea", (0.0, 100.0, 800.0, 200.0));
        scroll.children = vec![
            titled("AXButton", "Visible", (10.0, 150.0, 50.0, 20.0)),
            titled("AXButton", "Scrolled away", (10.0, 900.0, 50.0, 20.0)),
        ];
        let tree = window(vec![
            scroll,
            titled("AXButton", "Hidden", (10.0, 10.0, 0.0, 0.0)),
            titled("AXButton", "Off display", (-500.0, 10.0, 50.0, 20.0)),
        ]);
        let opts = PruneOptions::default().with_viewport(Rect::new(0.0, 0.0, 1280.0, 800.0));
        let (out, stats) = prune(&tree, &opts);
        let labels: Vec<_> = out.iter().filter_map(|(e, _)| e.label()).collect();
        assert_eq!(labels, ["Win", "Visible"]);
        assert_eq!(stats.offscreen, 2);
        assert_eq!(stats.zero_size, 1);
    }

    #[test]
    fn zero_size_wrapper_keeps_visible_children() {
        let mut wrapper = el("AXGroup", (0.0, 0.0, 0.0, 0.0));
        wrapper.children = vec![titled("AXButton", "Inside", (10.0, 10.0, 50.0, 20.0))];
        let (out, _) = prune(&window(vec![wrapper]), &PruneOptions::default());
        assert_eq!(out.children.len(), 1);
        assert_eq!(out.children[0].label(), Some("Inside"));
    }

    #[test]
    fn folds_text_into_unlabelled_controls_and_rows() {
        let mut button = el("AXButton", (0.0, 0.0, 80.0, 20.0));
        button.children = vec![text("Send", (5.0, 2.0, 40.0, 16.0))];
        let mut cell1 = el("AXCell", (0.0, 30.0, 200.0, 20.0));
        let mut name = el("AXTextField", (20.0, 30.0, 180.0, 20.0));
        name.value = Some("report.pdf".into());
        cell1.children = vec![el("AXImage", (0.0, 30.0, 16.0, 16.0)), name];
        let mut cell2 = el("AXCell", (200.0, 30.0, 100.0, 20.0));
        cell2.children = vec![text("Today", (200.0, 30.0, 100.0, 20.0))];
        let mut row = el("AXRow", (0.0, 30.0, 300.0, 20.0));
        row.children = vec![cell2, cell1];
        let (out, stats) = prune(&window(vec![button, row]), &PruneOptions::default());
        assert_eq!(out.children.len(), 2);
        assert_eq!(out.children[0].title.as_deref(), Some("Send"));
        assert!(out.children[0].children.is_empty());
        assert_eq!(out.children[1].title.as_deref(), Some("report.pdf · Today"));
        assert!(out.children[1].children.is_empty());
        assert!(stats.merged >= 3);
    }

    #[test]
    fn drops_text_repeating_the_label_and_duplicates() {
        let mut group = titled("AXGroup", "Favorites", (0.0, 0.0, 200.0, 100.0));
        group.children = vec![
            text("Favorites", (0.0, 0.0, 100.0, 20.0)),
            titled("AXButton", "AirDrop", (0.0, 20.0, 100.0, 20.0)),
            titled("AXButton", "AirDrop", (0.0, 20.0, 100.0, 20.0)),
            titled("AXButton", "Recents", (0.0, 40.0, 100.0, 20.0)),
        ];
        let (out, stats) = prune(&window(vec![group]), &PruneOptions::default());
        let g = &out.children[0];
        let labels: Vec<_> = g.children.iter().filter_map(|e| e.label()).collect();
        assert_eq!(labels, ["AirDrop", "Recents"]);
        assert_eq!(stats.deduped, 1);
    }

    #[test]
    fn merges_runs_of_text_and_canonicalises() {
        let mut para = el("AXGroup", (0.0, 0.0, 600.0, 40.0));
        para.children =
            vec![text("Hello", (0.0, 0.0, 50.0, 20.0)), text("  big\n world ", (55.0, 0.0, 80.0, 20.0))];
        let (out, _) = prune(&window(vec![para]), &PruneOptions::default());
        let t = &out.children[0];
        assert_eq!(t.role, "AXStaticText");
        assert_eq!(t.title.as_deref(), Some("Hello big world"));
        assert_eq!(t.value, None);
        assert_eq!(t.frame, Some(Rect::new(0.0, 0.0, 135.0, 20.0)));
    }

    #[test]
    fn weak_interactivity_goes_innermost_and_yields_to_controls() {
        let press = |mut e: Element| {
            e.actions = vec!["AXPress".into()];
            e
        };
        let mut inner = press(el("AXGroup", (0.0, 0.0, 80.0, 20.0)));
        inner.children = vec![text("Send", (0.0, 0.0, 40.0, 20.0))];
        let mut outer = press(el("AXGroup", (0.0, 0.0, 400.0, 400.0)));
        outer.children = vec![inner];
        let mut button = el("AXButton", (0.0, 100.0, 80.0, 20.0));
        let mut weak_in_button = press(el("AXGroup", (0.0, 100.0, 80.0, 20.0)));
        weak_in_button.children = vec![text("Inside", (0.0, 100.0, 40.0, 20.0))];
        button.children = vec![weak_in_button];
        let (out, _) = prune(&window(vec![outer, button]), &PruneOptions::default());
        let summary: Vec<_> =
            out.children.iter().map(|e| (e.role.as_str(), e.label(), e.actions.len())).collect();
        assert_eq!(summary, [("AXGroup", Some("Send"), 1), ("AXButton", Some("Inside"), 0)]);
    }

    #[test]
    fn labelled_wrapper_hands_label_to_lone_control() {
        let mut g = titled("AXGroup", "Search", (0.0, 0.0, 200.0, 30.0));
        g.children = vec![el("AXTextField", (0.0, 0.0, 200.0, 30.0))];
        let (out, _) = prune(&window(vec![g]), &PruneOptions::default());
        assert_eq!(out.children[0].role, "AXTextField");
        assert_eq!(out.children[0].title.as_deref(), Some("Search"));
    }

    #[test]
    fn reading_order_sorts_rows_then_columns() {
        let mut kids = vec![
            titled("AXButton", "content", (200.0, 52.0, 500.0, 500.0)),
            titled("AXButton", "b", (100.0, 0.0, 50.0, 40.0)),
            titled("AXButton", "sidebar", (0.0, 50.0, 180.0, 500.0)),
            titled("AXButton", "a", (0.0, 5.0, 50.0, 30.0)),
        ];
        sort_reading_order(&mut kids);
        let order: Vec<_> = kids.iter().filter_map(|e| e.label()).collect();
        assert_eq!(order, ["a", "b", "sidebar", "content"]);
    }

    #[test]
    fn profiles_differ_in_aggressiveness() {
        let mut list = el("AXList", (0.0, 0.0, 200.0, 200.0));
        list.children = vec![
            titled("AXButton", "One", (0.0, 0.0, 100.0, 20.0)),
            titled("AXButton", "Two", (0.0, 20.0, 100.0, 20.0)),
        ];
        let mut wrap = el("AXGroup", (0.0, 0.0, 200.0, 200.0));
        wrap.children = vec![list, el("AXScrollBar", (190.0, 0.0, 10.0, 200.0))];
        let tree = window(vec![wrap]);
        let count = |p| prune(&tree, &PruneOptions::profile(p)).0.count();
        assert_eq!(count(Profile::Full), 5);
        assert_eq!(count(Profile::Balanced), 4);
        assert_eq!(count(Profile::Minimal), 3);
    }

    #[test]
    fn root_is_always_kept_and_ids_survive() {
        let mut root = el("AXGroup", (0.0, 0.0, 10.0, 10.0));
        root.id = Some(ElementId::new("r"));
        let (out, stats) = prune(&root, &PruneOptions::default());
        assert_eq!(out.id, Some(ElementId::new("r")));
        assert_eq!(stats.output_nodes, 1);
    }

    #[test]
    fn helpers() {
        assert_eq!(clean(Some("  a  b\n c ")), Some("a b c".into()));
        assert_eq!(clean(Some("   ")), None);
        let mut s = "abcdefgh".to_string();
        truncate_in_place(&mut s, 4);
        assert_eq!(s, "abc…");
        let mut s = "héllo wörld".to_string();
        truncate_in_place(&mut s, 7);
        assert_eq!(s, "héllo…");
    }
}
