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

use std::hash::{Hash, Hasher};

use cu_core::{Element, Rect, Tree};
use serde::{Deserialize, Serialize};

use crate::hash::{hash_str, Fx, FxSet};
use crate::role::{interaction_in, interaction_of, is_secure, landmark, Kind, Strength, SECURE_PLACEHOLDER};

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
    /// Use a text element immediately to the left of an unlabelled control (same row) as the
    /// control's label, as settings panes and forms lay them out.
    pub associate_labels: bool,
    /// Sort siblings into reading order.
    pub sort_reading_order: bool,
    /// Truncate text nodes to this many characters.
    pub text_limit: Option<usize>,
    /// Cap on labels built by merging text.
    pub max_label_len: usize,
    /// Nodes deeper than this are dropped (guards against pathological trees). Clamped to
    /// [`MAX_DEPTH`]: pruning and the walkers after it recurse once per level.
    pub max_depth: usize,
    /// Where content is scrolled out of view, leave a one-line summary (see [`HINT_ROLE`]):
    /// `rows 40–60 of 10,000 · scroll up for 39 more, down for 9,940 more`.
    #[serde(default = "yes")]
    pub scroll_hints: bool,
}

fn yes() -> bool {
    true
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
            associate_labels: true,
            sort_reading_order: true,
            text_limit: Some(200),
            max_label_len: 160,
            max_depth: MAX_DEPTH,
            scroll_hints: true,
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
                associate_labels: false,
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

/// The deepest level (below the root) pruning ever keeps, whatever
/// [`PruneOptions::max_depth`] says. Accessibility trees come from other applications and can
/// be arbitrarily deep; the pruner and the mark and affordance walkers recurse once per level,
/// and at this depth they stay well inside a 2 MiB thread stack even in debug builds. Real
/// interfaces rarely nest more than ~150 levels before pruning flattens their wrappers.
pub const MAX_DEPTH: usize = 256;

/// Role of the synthetic leaf pruning leaves where content is scrolled out of view. Its `title`
/// is a one-line summary such as `rows 40–60 of 10,000 · scroll up for 39 more, down for 9,940
/// more`; its `value` holds the same facts as `before,visible,after` for programs. Renderers
/// print the title on a line of its own; nothing else treats the element specially.
pub const HINT_ROLE: &str = "CUScrollHint";

/// Whether `e` is a scroll summary left by [`prune()`] (see [`HINT_ROLE`]).
pub fn is_hint(e: &Element) -> bool {
    e.role == HINT_ROLE
}

/// The result of [`prune_report`].
#[derive(Debug, Clone, PartialEq)]
pub struct Pruned {
    pub root: Element,
    pub stats: PruneStats,
    /// Visible frames (clipped to what is on screen) of large elements that expose nothing: no
    /// label, no value, no children, no actions — a canvas, a drawn minimap, an image without
    /// a description, an empty web area. The tree cannot say what is there; a screenshot can
    /// (see [`crate::crops`]).
    pub opaque: Vec<Rect>,
}

/// Elements smaller than this on either side are not worth reporting as opaque.
const OPAQUE_MIN_SIDE: f64 = 64.0;

/// Prune a tree. The root is always kept (possibly with no children).
pub fn prune(root: &Element, options: &PruneOptions) -> (Element, PruneStats) {
    let p = prune_report(root, options);
    (p.root, p.stats)
}

/// [`prune()`], also reporting the regions the tree says nothing about.
pub fn prune_report(root: &Element, options: &PruneOptions) -> Pruned {
    run::<Borrowed>(root, options)
}

/// [`prune_report`] for a tree the caller is done with: labels, ids and roles are moved into
/// the result instead of copied, which makes pruning allocation-free for everything it keeps.
/// This is what [`crate::observe()`] uses on the tree the backend hands it.
pub fn prune_owned(mut root: Element, options: &PruneOptions) -> Pruned {
    // What pruning does not move out is dropped with `root`; cut what lies below the depth
    // limit first, without recursion, so neither pruning nor that drop recurses past it.
    cut_below(&mut root, MAX_DEPTH);
    run::<Owned>(&mut root, options)
}

/// Remove everything more than `max` levels below `root`, without recursion (dropping a deep
/// subtree through `Element`'s derived `Drop` recurses once per level).
pub(crate) fn cut_below(root: &mut Element, max: usize) {
    let mut stack = vec![root.children.iter_mut()];
    while let Some(level) = stack.last_mut() {
        let Some(child) = level.next() else {
            stack.pop();
            continue;
        };
        if child.children.is_empty() {
            continue;
        }
        if stack.len() >= max {
            let mut doomed = std::mem::take(&mut child.children);
            while let Some(mut e) = doomed.pop() {
                doomed.append(&mut e.children);
            }
        } else {
            stack.push(child.children.iter_mut());
        }
    }
}

fn run<S: Source>(root: S::El<'_>, options: &PruneOptions) -> Pruned {
    let mut p = Pruner {
        opaque: Vec::new(),
        o: options,
        stats: PruneStats { input_nodes: count(&root), ..Default::default() },
        dropped: None,
        bar: None,
        hints: 0,
    };
    let mut out = Vec::with_capacity(1);
    let cx = Ctx {
        clip: options.viewport,
        depth: 0,
        in_control: false,
        in_row: false,
        scrolls: false,
        closed_menu: false,
    };
    // Kept in case the root itself is dropped (chrome, off-screen, zero-size) and its surviving
    // children need something to hang from.
    let fallback = shallow(&root);
    p.walk::<S>(root, cx, &mut out);
    let root = if out.len() == 1 && out[0].role == fallback.role {
        out.pop().unwrap_or_default()
    } else {
        let mut wrapper = fallback;
        wrapper.children = out;
        wrapper
    };
    p.stats.output_nodes = count(&root);
    Pruned { root, stats: p.stats, opaque: p.opaque }
}

/// Subtree size, without recursion (input trees can be arbitrarily deep).
pub(crate) fn count(e: &Element) -> usize {
    let mut n = 0;
    let mut stack = vec![e];
    while let Some(e) = stack.pop() {
        n += 1;
        stack.extend(e.children.iter());
    }
    n
}

/// Prune a [`Tree`], keeping its metadata.
pub fn prune_tree(tree: &Tree, options: &PruneOptions) -> (Tree, PruneStats) {
    let (root, stats) = prune(&tree.root, options);
    (Tree { pid: tree.pid, app_name: tree.app_name.clone(), root, truncated: tree.truncated }, stats)
}

/// How the walk reads its input: borrowed (fields are cloned into the output) or owned (fields
/// are moved, so pruning a tree the caller no longer needs allocates almost nothing).
trait Source {
    type El<'a>: std::ops::Deref<Target = Element>;

    /// Call `f` with each child.
    fn each_child<'a>(e: &'a mut Self::El<'_>, f: impl FnMut(Self::El<'a>));

    /// Clone or take one field.
    fn field<T: Clone + Default>(
        e: &mut Self::El<'_>,
        get: impl FnOnce(&Element) -> &T,
        get_mut: impl FnOnce(&mut Element) -> &mut T,
    ) -> T;
}

struct Borrowed;

impl Source for Borrowed {
    type El<'a> = &'a Element;

    fn each_child<'a>(e: &'a mut &Element, mut f: impl FnMut(&'a Element)) {
        for c in &e.children {
            f(c);
        }
    }

    fn field<T: Clone + Default>(
        e: &mut &Element,
        get: impl FnOnce(&Element) -> &T,
        _: impl FnOnce(&mut Element) -> &mut T,
    ) -> T {
        get(e).clone()
    }
}

struct Owned;

impl Source for Owned {
    type El<'a> = &'a mut Element;

    fn each_child<'a>(e: &'a mut &mut Element, mut f: impl FnMut(&'a mut Element)) {
        for c in &mut e.children {
            f(c);
        }
    }

    fn field<T: Clone + Default>(
        e: &mut &mut Element,
        _: impl FnOnce(&Element) -> &T,
        get_mut: impl FnOnce(&mut Element) -> &mut T,
    ) -> T {
        std::mem::take(get_mut(e))
    }
}

/// `S::field` for the named field of `e`.
macro_rules! take {
    ($S:ty, $e:expr, $field:ident) => {
        <$S>::field($e, |x| &x.$field, |x| &mut x.$field)
    };
}

/// What the walk knows about where it is.
#[derive(Clone, Copy)]
struct Ctx {
    clip: Option<Rect>,
    depth: usize,
    /// Inside a real control (weak interactivity and text clipping are suppressed).
    in_control: bool,
    in_row: bool,
    /// `clip` comes from a scroll area or web area, so clipped content can be scrolled to.
    scrolls: bool,
    /// The parent is a menu bar item or menu item whose menu is not showing.
    closed_menu: bool,
}

/// A child dropped for lying outside its clip.
#[derive(Clone, Copy)]
struct Dropped {
    /// Above or to the left of the visible part (as opposed to below / right).
    before: bool,
    horizontal: bool,
    row: bool,
    selected: bool,
}

/// Clipped children of one container.
#[derive(Default)]
struct Tally {
    before: usize,
    after: usize,
    rows: usize,
    horizontal: usize,
    selected: usize,
}

struct Pruner<'a> {
    o: &'a PruneOptions,
    stats: PruneStats,
    /// Set when the element just walked was dropped as off-screen; read by its parent.
    dropped: Option<Dropped>,
    /// Position (0..=1) of the vertical scroll bar just dropped as chrome; read by its parent.
    bar: Option<f64>,
    /// Scroll hints emitted so far.
    hints: usize,
    opaque: Vec<Rect>,
}

impl Pruner<'_> {
    /// Push the pruned form of `e` (zero, one or several elements) onto `out`. Returns whether
    /// anything pushed is, or contains, an interactive element.
    fn walk<S: Source>(&mut self, mut e: S::El<'_>, cx: Ctx, out: &mut Vec<Element>) -> bool {
        if cx.depth > self.o.max_depth.min(MAX_DEPTH) {
            self.stats.too_deep += 1;
            return false;
        }
        let kind = Kind::of(&e);
        // List bullets and rulers (line numbers, tab stops) are decoration.
        let decoration = matches!(e.role.as_str(), "AXListMarker" | "AXRuler" | "AXRulerMarker");
        if self.o.drop_chrome && (kind.is_chrome() || decoration) {
            self.stats.chrome += 1;
            if kind == Kind::ScrollBar && e.enabled {
                let vertical = e.frame.is_none_or(|f| f.height >= f.width);
                let value = e.value.as_deref().and_then(|v| v.trim().parse::<f64>().ok());
                if let (true, Some(v)) = (vertical, value.filter(|v| (0.0..=1.0).contains(v))) {
                    self.bar = Some(v);
                }
            }
            return false;
        }
        let zero = e.frame.is_some_and(|f| f.is_empty());
        let mut clip = cx.clip;
        let mut scrolls = cx.scrolls;
        if kind == Kind::Menu {
            // The menus of every menu bar item are in the tree whether or not they are showing.
            if cx.closed_menu && (zero || e.frame.is_none()) {
                self.stats.offscreen += 1;
                return false;
            }
            // An open menu is a window of its own: it may extend past whatever contains it.
            clip = self.o.viewport;
            scrolls = false;
        }
        // Text inside a visible control still names it, even when its own frame is clipped.
        let names_control = cx.in_control && kind.is_text();
        if let (Some(f), Some(c), false, false) = (e.frame, clip, zero, names_control) {
            if !f.intersects(&c) {
                self.stats.offscreen += 1;
                let horizontal = f.bottom() > c.y && f.y < c.bottom();
                let before = if horizontal { f.right() <= c.x } else { f.bottom() <= c.y };
                self.dropped =
                    Some(Dropped { before, horizontal, row: kind == Kind::Row, selected: e.selected });
                return false;
            }
        }
        let mut child_clip = clip;
        if let (true, true, Some(f)) = (self.o.clip_to_containers && kind.clips(), !zero, e.frame) {
            child_clip = Some(clip.and_then(|c| c.intersection(&f)).unwrap_or(f));
            scrolls = matches!(kind, Kind::ScrollArea | Kind::WebArea);
        }

        let mut inter = interaction_in(kind, &e, cx.in_row);
        if cx.in_control && matches!(inter, Some((_, Strength::Weak))) {
            inter = None;
        }
        let strong = matches!(inter, Some((_, Strength::Strong)));

        let child_cx = Ctx {
            clip: child_clip,
            depth: cx.depth + 1,
            in_control: cx.in_control || strong,
            in_row: cx.in_row || kind == Kind::Row,
            scrolls,
            closed_menu: matches!(kind, Kind::MenuBarItem | Kind::MenuItem) && !e.selected,
        };
        let hints_before = self.hints;
        let mut kids = Vec::with_capacity(e.children.len().min(64));
        let mut kids_interactive = false;
        let mut tally = Tally::default();
        let mut bar = None;
        // Read before the children are walked: an owned walk moves their fields out.
        let has_submenu = kind == Kind::MenuItem && e.children.iter().any(|c| Kind::of(c) == Kind::Menu);
        S::each_child(&mut e, |c| {
            kids_interactive |= self.walk::<S>(c, child_cx, &mut kids);
            if let Some(d) = self.dropped.take() {
                if d.before {
                    tally.before += 1;
                } else {
                    tally.after += 1;
                }
                tally.rows += usize::from(d.row);
                tally.horizontal += usize::from(d.horizontal);
                tally.selected += usize::from(d.selected);
            }
            bar = self.bar.take().or(bar);
        });
        // Weak (action-only) interactivity goes to the innermost candidate.
        if matches!(inter, Some((_, Strength::Weak))) && (kids_interactive || zero) {
            inter = None;
        }

        if zero && !kind.is_surface() {
            self.stats.zero_size += 1;
            out.append(&mut kids);
            return kids_interactive;
        }
        // A separator: a menu item with nothing to say.
        if kind == Kind::MenuItem && kids.is_empty() && e.label().is_none() {
            self.stats.empty += 1;
            return false;
        }

        let region = e.subrole.as_deref().and_then(landmark).is_some();
        let mut node = self.shallow_clean::<S>(&mut e, kind, inter.is_some());
        if self.o.sort_reading_order {
            sort_reading_order(&mut kids);
            // Rows scroll underneath a table's header, so geometry alone interleaves them.
            if matches!(kind, Kind::Table | Kind::Outline) {
                kids.sort_by_key(|k| Kind::of(k) == Kind::Row);
            }
        }
        // A menu item whose (closed) submenu was dropped still leads somewhere.
        if has_submenu && kids.is_empty() {
            if let Some(t) = node.title.as_mut().or(node.description.as_mut()) {
                t.push_str(" ▸");
            }
        }
        if self.o.merge_text {
            self.absorb_text(&mut node, kind, inter.is_some(), &mut kids);
        }
        if self.o.dedupe {
            self.dedupe(&mut kids);
        }
        if self.o.associate_labels {
            self.associate_labels(&mut kids);
        }
        // The children of a list are separate items however closely they are stacked.
        let itemised = matches!(
            kind,
            Kind::List | Kind::Table | Kind::Outline | Kind::Menu | Kind::MenuBar | Kind::TabGroup
        );
        if self.o.merge_text && kids.len() >= 2 && !itemised {
            self.merge_text_runs(&mut kids);
        }
        // A container with a scroll summary is never spliced away: the summary describes it.
        let mut hinted = false;
        if self.o.scroll_hints && scrolls {
            // A small group straddling the edge of the viewport also has clipped children; only
            // content larger than its viewport (or the scrolling container itself) is a list
            // worth summarising.
            let clipped = tally.before + tally.after;
            let overflows = match (e.frame, child_clip) {
                (Some(f), Some(c)) if tally.horizontal * 2 > clipped => f.width > c.width,
                (Some(f), Some(c)) => f.height > c.height,
                _ => true,
            };
            let hint = if clipped > 0 && (kind.clips() || overflows || clipped >= 5) {
                Some(clipped_hint(&tally, &kids))
            } else if let (Some(v), true, true) = (bar, kind == Kind::ScrollArea, self.hints == hints_before)
            {
                // Nothing in the tree was clipped (the backend only walked what is visible), but
                // the scroll bar says where we are.
                Some(bar_hint(v))
            } else {
                None
            };
            if let Some((title, value)) = hint {
                kids.insert(
                    0,
                    Element {
                        role: HINT_ROLE.to_owned(),
                        title: Some(title),
                        value: Some(value),
                        enabled: true,
                        ..Default::default()
                    },
                );
                self.hints += 1;
                hinted = true;
            }
        }
        let interactive = inter.is_some() || (kids_interactive && !kids.is_empty());
        // Selection, focus and landmark roles are information even on an unlabelled wrapper.
        let informative = inter.is_some()
            || kind.is_text()
            || node.label().is_some()
            || e.selected
            || e.focused
            || region
            || hinted;

        // Something sizeable is drawn here and the tree has nothing to say about it.
        if kids.is_empty() && inter.is_none() && node.label().is_none() && kind != Kind::Application {
            let visible = match (e.frame, clip) {
                (Some(f), Some(c)) => f.intersection(&c),
                (f, _) => f,
            };
            if let Some(v) = visible.filter(|v| v.width.min(v.height) >= OPAQUE_MIN_SIDE) {
                self.opaque.push(v);
            }
        }
        if kind.is_surface() || cx.depth == 0 {
            node.children = kids;
            out.push(node);
            return interactive;
        }
        if kids.is_empty() && inter.is_none() && node.label().is_none() {
            self.stats.empty += 1;
            return false;
        }
        let container = !kids.is_empty() && inter.is_none() && !kind.is_text();
        let flatten = container
            && !hinted
            && ((self.o.flatten_semantic) || (!informative && self.o.flatten_layout && kind.is_layout()));
        if flatten {
            self.stats.flattened += 1;
            out.append(&mut kids);
            return interactive;
        }
        if container && self.o.collapse_single_child && kids.len() == 1 && !region && !hinted {
            let only = &mut kids[0];
            if !informative {
                self.stats.flattened += 1;
                out.append(&mut kids);
                return interactive;
            }
            // A labelled wrapper around one unlabelled control: hand the label down.
            if name(only).is_none() && interaction_of(Kind::of(only), only).is_some() {
                only.title = node.title.take().or_else(|| node.description.take());
                only.selected |= node.selected;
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
    fn shallow_clean<S: Source>(&self, e: &mut S::El<'_>, kind: Kind, interactive: bool) -> Element {
        let secure = is_secure(e);
        let mut title = clean_owned(take!(S, e, title));
        let mut description = clean_owned(take!(S, e, description));
        let mut value = take!(S, e, value).filter(|v| !v.is_empty());
        if description.is_some() && description == title {
            description = None;
        }
        if secure {
            // Never carry a password, or its length, out of the tree.
            value = value.map(|_| SECURE_PLACEHOLDER.to_owned());
        }
        if kind == Kind::Heading && value.as_deref().is_some_and(|v| v.parse::<u8>().is_ok()) {
            // Browsers put the heading level in the value; the text is in the children.
            value = None;
        }
        if kind.is_text() {
            // Text content lives in `title`.
            title = title.or(description.take()).or_else(|| clean_owned(value.take()));
            value = None;
            if let (Some(limit), Some(t)) = (self.o.text_limit, title.as_mut()) {
                truncate_in_place(t, limit);
            }
        }
        Element {
            id: take!(S, e, id),
            role: take!(S, e, role),
            subrole: take!(S, e, subrole),
            title,
            value,
            description,
            identifier: take!(S, e, identifier),
            frame: e.frame,
            enabled: e.enabled,
            focused: e.focused,
            selected: e.selected,
            actions: if interactive { take!(S, e, actions) } else { Vec::new() },
            children: Vec::new(),
        }
    }

    /// Fold text children into controls and rows.
    fn absorb_text(&mut self, node: &mut Element, kind: Kind, interactive: bool, kids: &mut Vec<Element>) {
        if kids.is_empty() {
            return;
        }
        let absorbs = interactive || matches!(kind, Kind::Row | Kind::Heading);
        // A window's title bar isn't its content: a heading repeating the title stays.
        if let Some(label) = name(node).filter(|_| !kind.is_surface()).map(str::to_owned) {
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
        let has_text = kids.iter().any(|k| k.children.is_empty() && Kind::of(k).is_text());
        let mut parts: Vec<String> = Vec::new();
        let before = kids.len();
        kids.retain_mut(|k| {
            let kk = Kind::of(k);
            let absorbable = k.children.is_empty()
                && (kk.is_text() || kk == Kind::Image || (is_row && kk.is_editable() && !k.focused));
            if !absorbable {
                return true;
            }
            if kk == Kind::Image && has_text {
                return false;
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
        // Most sibling lists are short: remember their hashes on the stack and compare.
        const SMALL: usize = 16;
        let mut few = [0u64; SMALL];
        let mut n_few = 0;
        let mut many: Option<FxSet<u64>> =
            (kids.len() > SMALL).then(|| FxSet::with_capacity_and_hasher(kids.len(), Default::default()));
        let mut first_time = |h: u64| match &mut many {
            Some(set) => set.insert(h),
            None => {
                let new = !few[..n_few].contains(&h);
                if new {
                    few[n_few] = h;
                    n_few += 1;
                }
                new
            }
        };
        let before = kids.len();
        // Hash of the previous text sibling's content, and its frame.
        let mut prev_text: Option<(u64, Option<Rect>)> = None;
        kids.retain(|k| {
            if !first_time(identity_hash(k)) {
                return false;
            }
            if is_leaf_text(k) {
                let t = hash_str(k.title.as_deref().unwrap_or_default());
                if let Some((pt, pf)) = prev_text {
                    let overlapping = match (pf, k.frame) {
                        (Some(a), Some(b)) => a.intersects(&b),
                        _ => true,
                    };
                    if pt == t && overlapping {
                        return false;
                    }
                }
                prev_text = Some((t, k.frame));
            }
            true
        });
        self.stats.deduped += before - kids.len();
    }

    /// `[text "Volume", slider]` → `[slider "Volume"]` when the text sits just left of the
    /// control on the same row.
    fn associate_labels(&mut self, kids: &mut Vec<Element>) {
        let mut i = 1;
        while i < kids.len() {
            let (a, b) = (&kids[i - 1], &kids[i]);
            let target = Kind::of(b);
            let labellable = (target.is_control()
                || matches!(target, Kind::List | Kind::Table | Kind::Outline))
                && name(b).is_none();
            let pair = match (a.frame, b.frame) {
                (Some(fa), Some(fb)) if labellable && is_leaf_text(a) => {
                    let overlap = fa.bottom().min(fb.bottom()) - fa.y.max(fb.y);
                    let gap = fb.x - fa.right();
                    overlap >= fa.height.min(fb.height) * 0.5 && (-4.0..=MAX_LABEL_GAP).contains(&gap)
                }
                _ => false,
            };
            if pair {
                let text = kids.remove(i - 1);
                kids[i - 1].description = text.title;
                self.stats.merged += 1;
            } else {
                i += 1;
            }
        }
    }

    /// Merge consecutive siblings that read as one passage — text runs on the same line or on
    /// lines directly below one another, and the links set inline among them, as browsers
    /// expose a paragraph. Pure text becomes one text element. A passage with links becomes one
    /// text element holding the whole sentence, with the links as its children so they stay
    /// actionable.
    fn merge_text_runs(&mut self, kids: &mut Vec<Element>) {
        let plain = |e: &Element| e.children.is_empty() && Kind::of(e) == Kind::Text && e.frame.is_some();
        let inline = |e: &Element| {
            e.children.is_empty() && Kind::of(e) == Kind::Link && name(e).is_some() && e.frame.is_some()
        };
        // Nothing to do unless two neighbours could belong to one passage.
        let candidate = |e: &Element| plain(e) || inline(e);
        if !kids.windows(2).any(|w| candidate(&w[0]) && candidate(&w[1])) {
            return;
        }
        let mut out: Vec<Element> = Vec::with_capacity(kids.len());
        let mut run: Vec<Element> = Vec::new();
        for k in kids.drain(..) {
            let joins = (plain(&k) || inline(&k))
                && match (run.last().and_then(|p| p.frame), k.frame) {
                    (Some(a), Some(b)) => continues(a, b),
                    _ => true,
                };
            if !joins {
                self.flush_run(&mut run, &mut out);
            }
            if plain(&k) || inline(&k) {
                run.push(k);
            } else {
                out.push(k);
            }
        }
        self.flush_run(&mut run, &mut out);
        *kids = out;
    }

    fn flush_run(&mut self, run: &mut Vec<Element>, out: &mut Vec<Element>) {
        let texts = run.iter().filter(|e| Kind::of(e) == Kind::Text).count();
        // A lone element, or links with no prose between them (a navigation bar), stay as is.
        if run.len() < 2 || texts == 0 {
            out.append(run);
            return;
        }
        let mut title = String::new();
        let mut frame: Option<Rect> = None;
        let mut links = Vec::new();
        for e in run.drain(..) {
            if let Some(t) = name(&e) {
                if !title.is_empty() {
                    title.push(' ');
                }
                title.push_str(t);
            }
            frame = match (frame, e.frame) {
                (Some(a), Some(b)) => Some(a.union(&b)),
                (a, b) => a.or(b),
            };
            if Kind::of(&e) == Kind::Link {
                links.push(e);
            }
        }
        self.stats.merged += texts - 1;
        if let Some(limit) = self.o.text_limit {
            truncate_in_place(&mut title, limit);
        }
        // A merged run no longer corresponds to one element, so it has no id.
        out.push(Element {
            role: "AXStaticText".to_owned(),
            title: Some(title),
            frame,
            enabled: true,
            children: links,
            ..Default::default()
        });
    }
}

/// `1234567` → `1,234,567`.
pub(crate) fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Summary (title, machine-readable value) of children clipped out of a scrolling container.
fn clipped_hint(t: &Tally, kids: &[Element]) -> (String, String) {
    let total_clipped = t.before + t.after;
    let rows = t.rows * 2 > total_clipped;
    let visible = if rows { kids.iter().filter(|k| Kind::of(k) == Kind::Row).count() } else { kids.len() };
    let total = visible + total_clipped;
    let (back, forward) = if t.horizontal * 2 > total_clipped { ("left", "right") } else { ("up", "down") };
    let mut s = String::with_capacity(72);
    if rows {
        if visible > 0 {
            s.push_str(&format!(
                "rows {}–{} of {}",
                thousands(t.before + 1),
                thousands(t.before + visible),
                thousands(total)
            ));
        } else {
            s.push_str(&format!("0 of {} rows in view", thousands(total)));
        }
        s.push_str(" · scroll ");
        match (t.before, t.after) {
            (b, 0) => s.push_str(&format!("{back} for {} more", thousands(b))),
            (0, a) => s.push_str(&format!("{forward} for {} more", thousands(a))),
            (b, a) => {
                s.push_str(&format!("{back} for {} more, {forward} for {} more", thousands(b), thousands(a)))
            }
        }
    } else {
        // Mixed content: what is in view has been merged and flattened, so only the clipped
        // side can be counted honestly.
        let items =
            |n: usize| if n == 1 { "1 more item".to_owned() } else { format!("{} more items", thousands(n)) };
        s.push_str("scroll ");
        match (t.before, t.after) {
            (b, 0) => s.push_str(&format!("{back} for {}", items(b))),
            (0, a) => s.push_str(&format!("{forward} for {}", items(a))),
            (b, a) => s.push_str(&format!("{back} for {}, {forward} for {}", items(b), items(a))),
        }
    }
    if t.selected > 0 {
        s.push_str(&format!(" · {} selected out of view", thousands(t.selected)));
    }
    (s, format!("{},{},{}", t.before, visible, t.after))
}

/// Summary from a scroll bar position when the clipped content itself is not in the tree.
fn bar_hint(v: f64) -> (String, String) {
    let title = if v <= 0.02 {
        "scrolled to the top · more below".to_owned()
    } else if v >= 0.98 {
        "scrolled to the bottom · more above".to_owned()
    } else {
        format!("scrolled {:.0}% · more above and below", v * 100.0)
    };
    (title, format!("{v:.2}"))
}

/// Whether text at `b` continues the text at `a`: same line with a small gap, or the next line.
fn continues(a: Rect, b: Rect) -> bool {
    let line = a.height.min(b.height).clamp(1.0, 20.0);
    let v_overlap = a.bottom().min(b.bottom()) - a.y.max(b.y);
    let same_line = v_overlap >= a.height.min(b.height) * 0.5
        && b.x >= a.right() - CUT_TOLERANCE
        && b.x - a.right() <= line * 2.0;
    // The next line starts at or left of where this one ended (a wrap, or stacked lines).
    let next_line = b.y >= a.bottom() - 1.0 && b.y - a.bottom() <= line * 0.5 && b.x < a.right();
    same_line || next_line
}

/// A copy of `e` without its children (and without cloning them first).
fn shallow(e: &Element) -> Element {
    Element {
        id: e.id.clone(),
        role: e.role.clone(),
        subrole: e.subrole.clone(),
        title: e.title.clone(),
        value: e.value.clone(),
        description: e.description.clone(),
        identifier: e.identifier.clone(),
        frame: e.frame,
        enabled: e.enabled,
        focused: e.focused,
        selected: e.selected,
        actions: e.actions.clone(),
        children: Vec::new(),
    }
}

/// How far (in points) a text label may sit to the left of the control it names.
const MAX_LABEL_GAP: f64 = 120.0;

/// The element's own name (title or description), ignoring its value.
fn name(e: &Element) -> Option<&str> {
    e.title.as_deref().or(e.description.as_deref()).filter(|s| !s.is_empty())
}

fn is_leaf_text(e: &Element) -> bool {
    e.children.is_empty() && Kind::of(e).is_text()
}

/// Whether child text `t` adds nothing to a parent labelled `label`.
fn label_repeats(label: &str, t: &str) -> bool {
    t.eq_ignore_ascii_case(label) || crate::fuzzy::normalized_eq(t, label)
}

/// What makes two siblings "the same element listed twice": the same handle, or — for elements
/// without one — the same role, text and place.
fn identity_hash(e: &Element) -> u64 {
    let mut h = Fx::default();
    if let Some(id) = &e.id {
        id.as_str().hash(&mut h);
        return h.finish();
    }
    e.role.hash(&mut h);
    e.title.hash(&mut h);
    e.value.hash(&mut h);
    e.description.hash(&mut h);
    if let Some(f) = e.frame {
        [f.x, f.y, f.width, f.height].map(|v| v.round() as i64).hash(&mut h);
    }
    h.finish()
}

/// [`clean`] for an owned string: returned as is (no allocation) when already clean.
fn clean_owned(s: Option<String>) -> Option<String> {
    let s = s?;
    let b = s.as_bytes();
    let tidy = !b.is_empty()
        && !b[0].is_ascii_whitespace()
        && !b[b.len() - 1].is_ascii_whitespace()
        && s.is_ascii()
        && !b.windows(2).any(|w| w[0].is_ascii_whitespace() && w[1].is_ascii_whitespace())
        && !b.iter().any(|&c| matches!(c, b'\n' | b'\t' | b'\r'));
    if tidy {
        Some(s)
    } else {
        clean(Some(&s))
    }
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
    // Applications usually list children in visual order already. When every element starts a
    // new line below the previous one, or continues its line to the right, that order stands.
    let reads_on = |w: &[Element]| {
        let (a, b) = (w[0].frame.unwrap_or_default(), w[1].frame.unwrap_or_default());
        b.y >= a.bottom() - CUT_TOLERANCE || (same_row(&a, &b) && b.x >= a.right() - CUT_TOLERANCE)
    };
    if items.windows(2).all(reads_on) {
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
///
/// Uses recursive XY-cut: find the clean gaps that separate the items horizontally (rows) and
/// vertically (columns), split along rows unless the column gutter is clearly wider, and recurse
/// into each part
/// (rows top to bottom, columns left to right); overlapping leftovers fall back to row banding.
/// This keeps columns (sidebar, content) together instead of interleaving them line by line.
pub(crate) fn reading_order(keyed: &mut [(usize, Rect)]) -> Vec<usize> {
    let mut out = Vec::with_capacity(keyed.len());
    xy_cut(keyed, &mut out, 0);
    out
}

/// Overlap (points) tolerated across a cut line.
const CUT_TOLERANCE: f64 = 2.0;

fn xy_cut(items: &mut [(usize, Rect)], out: &mut Vec<usize>, depth: u32) {
    if items.len() <= 1 {
        out.extend(items.iter().map(|(i, _)| *i));
        return;
    }
    if depth < 64 {
        let (rows, row_gap) = cut_points(items, false);
        let (cols, col_gap) = cut_points(items, true);
        let vertical = match (rows.is_empty(), cols.is_empty()) {
            (true, true) => None,
            (false, true) => Some(false),
            (true, false) => Some(true),
            // Rows are the natural reading unit; only a clearly wider column gutter wins.
            (false, false) => Some(col_gap > 2.0 * row_gap.max(4.0)),
        };
        if let Some(vertical) = vertical {
            // `cut_points` leaves the slice sorted along the last axis it examined.
            let cuts = if vertical { cols } else { cut_points(items, false).0 };
            // Cut only at the widest gaps. A toolbar spanning two columns is then split off
            // first, and the columns below it are found on the next level instead of being
            // sliced into bands that interleave them.
            let widest = if vertical { col_gap } else { row_gap };
            let cuts = wide_cuts(items, cuts, vertical, widest);
            let mut rest = items;
            let mut taken = 0;
            for c in cuts.into_iter().chain(std::iter::once(usize::MAX)) {
                let len = c.min(taken + rest.len()) - taken;
                let (part, tail) = rest.split_at_mut(len);
                xy_cut(part, out, depth + 1);
                taken += len;
                rest = tail;
            }
            return;
        }
    }
    out.extend(row_band(items));
}

/// Keep the cut points whose gap is at least three quarters of the widest one. `items` must be
/// sorted along the axis, as [`cut_points`] leaves it.
fn wide_cuts(items: &[(usize, Rect)], cuts: Vec<usize>, vertical: bool, widest: f64) -> Vec<usize> {
    if cuts.len() < 2 || widest <= CUT_TOLERANCE {
        return cuts;
    }
    let span = |r: &Rect| if vertical { (r.x, r.right()) } else { (r.y, r.bottom()) };
    let mut out = Vec::with_capacity(cuts.len());
    let mut max_end = f64::NEG_INFINITY;
    let mut next = cuts.iter().copied().peekable();
    for (i, (_, r)) in items.iter().enumerate() {
        let (start, end) = span(r);
        if next.peek() == Some(&i) {
            next.next();
            if start - max_end >= widest * 0.75 {
                out.push(i);
            }
        }
        max_end = max_end.max(end);
    }
    out
}

/// Sort along one axis; return the indices where a clean gap starts a new part, and the widest
/// gap.
fn cut_points(items: &mut [(usize, Rect)], vertical: bool) -> (Vec<usize>, f64) {
    let span = |r: &Rect| if vertical { (r.x, r.right()) } else { (r.y, r.bottom()) };
    items.sort_by(|a, b| {
        let (sa, sb) = (span(&a.1).0, span(&b.1).0);
        sa.total_cmp(&sb).then(a.0.cmp(&b.0))
    });
    let mut cuts = Vec::new();
    let mut widest = f64::NEG_INFINITY;
    let mut max_end = span(&items[0].1).1;
    for (i, (_, r)) in items.iter().enumerate().skip(1) {
        let (start, end) = span(r);
        if start >= max_end - CUT_TOLERANCE {
            cuts.push(i);
            widest = widest.max(start - max_end);
        }
        max_end = max_end.max(end);
    }
    (cuts, widest)
}

fn row_band(keyed: &mut [(usize, Rect)]) -> Vec<usize> {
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
        assert_eq!(labels, ["Win", "scroll down for 1 more item", "Visible"]);
        assert_eq!(stats.offscreen, 2);
        // The summary lives in the scroll area, which is kept to hold it.
        let scroll = &out.children[0];
        assert_eq!((scroll.role.as_str(), is_hint(&scroll.children[0])), ("AXScrollArea", true));
        assert_eq!(scroll.children[0].value.as_deref(), Some("0,1,1"));
        let quiet = PruneOptions { scroll_hints: false, ..opts };
        let labels: Vec<_> =
            prune(&tree, &quiet).0.iter().filter_map(|(e, _)| e.label().map(str::to_owned)).collect();
        assert_eq!(labels, ["Win", "Visible"]);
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
    fn associates_text_labels_with_unlabelled_controls() {
        let mut popup = el("AXPopUpButton", (300.0, 6.0, 170.0, 26.0));
        popup.value = Some("Medium".into());
        let mut row = el("AXGroup", (0.0, 0.0, 500.0, 40.0));
        row.children = vec![text("Sidebar icon size", (10.0, 12.0, 200.0, 16.0)), popup];
        let mut far = el("AXGroup", (0.0, 100.0, 500.0, 40.0));
        far.children =
            vec![text("Below", (10.0, 100.0, 200.0, 16.0)), el("AXButton", (10.0, 130.0, 50.0, 20.0))];
        let (out, _) = prune(&window(vec![row, far]), &PruneOptions::default());
        let p = &out.children[0];
        assert_eq!(
            (p.role.as_str(), p.description.as_deref(), p.value.as_deref()),
            ("AXPopUpButton", Some("Sidebar icon size"), Some("Medium"))
        );
        // Text above (not left of) the button stays separate.
        assert_eq!(out.children.len(), 3);
        assert_eq!(out.children[2].description, None);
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

    fn labels(e: &Element) -> Vec<String> {
        e.iter().filter_map(|(e, _)| e.label().map(str::to_owned)).collect()
    }

    #[test]
    fn closed_menus_are_dropped_and_open_ones_escape_their_window() {
        let menu = |frame: Option<(f64, f64, f64, f64)>, items: &[&str]| {
            let mut m = Element::new("AXMenu");
            m.frame = frame.map(|f| Rect::new(f.0, f.1, f.2, f.3));
            m.children = items
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let mut it = Element::new("AXMenuItem");
                    if !t.is_empty() {
                        it.title = Some((*t).into());
                    }
                    it.frame = frame.map(|f| Rect::new(f.0, f.1 + 20.0 * i as f64, f.2, 20.0));
                    it
                })
                .collect();
            m
        };
        // Closed menus: one with no frames at all, one with zero-size frames.
        let mut file = titled("AXMenuBarItem", "File", (0.0, 0.0, 40.0, 22.0));
        file.children = vec![menu(None, &["New", "Open"])];
        let mut edit = titled("AXMenuBarItem", "Edit", (40.0, 0.0, 40.0, 22.0));
        edit.children = vec![menu(Some((0.0, 0.0, 0.0, 0.0)), &["Undo"])];
        // An open menu with a separator and an item that has a closed submenu.
        let mut view = titled("AXMenuBarItem", "View", (80.0, 0.0, 40.0, 22.0));
        view.selected = true;
        let mut open = menu(Some((80.0, 22.0, 200.0, 60.0)), &["Zoom In", "", "Sort By"]);
        open.children[2].children = vec![menu(None, &["Name", "Date"])];
        view.children = vec![open];
        let mut bar = el("AXMenuBar", (0.0, 0.0, 800.0, 22.0));
        bar.children = vec![file, edit, view];
        // A pop-up inside a small window whose menu hangs below the window's bottom edge.
        let mut popup = titled("AXPopUpButton", "Size", (10.0, 80.0, 80.0, 20.0));
        popup.children = vec![menu(Some((10.0, 100.0, 120.0, 60.0)), &["Small", "Large", "Huge"])];
        let mut win = titled("AXWindow", "Win", (0.0, 30.0, 300.0, 80.0));
        win.children = vec![popup];
        let mut app = Element::new("AXApplication");
        app.children = vec![bar, win];
        let opts = PruneOptions::default().with_viewport(Rect::new(0.0, 0.0, 800.0, 600.0));
        let (out, _) = prune(&app, &opts);
        assert_eq!(
            labels(&out),
            ["File", "Edit", "View", "Zoom In", "Sort By ▸", "Win", "Size", "Small", "Large", "Huge"]
        );
    }

    #[test]
    fn scroll_summaries_count_rows_and_selection() {
        let mut table = titled("AXTable", "Files", (0.0, -1000.0, 300.0, 2400.0));
        table.children = (0..120)
            .map(|i| {
                let mut r =
                    titled("AXRow", &format!("row {i}"), (0.0, -1000.0 + 20.0 * i as f64, 300.0, 20.0));
                r.selected = i == 3 || i == 60;
                r
            })
            .collect();
        // A header the rows scroll underneath.
        let mut header = el("AXGroup", (0.0, 100.0, 300.0, 20.0));
        header.children = vec![titled("AXButton", "Name", (0.0, 100.0, 300.0, 20.0))];
        table.children.push(header);
        let mut scroll = el("AXScrollArea", (0.0, 100.0, 300.0, 200.0));
        scroll.children = vec![table];
        let opts = PruneOptions::default().with_viewport(Rect::new(0.0, 0.0, 1280.0, 800.0));
        let (out, _) = prune(&window(vec![scroll]), &opts);
        let table = &out.children[0];
        assert_eq!(table.role, "AXTable");
        let hint = &table.children[0];
        assert!(is_hint(hint));
        assert_eq!(
            hint.title.as_deref(),
            Some("rows 56–65 of 120 · scroll up for 55 more, down for 55 more · 1 selected out of view")
        );
        assert_eq!(hint.value.as_deref(), Some("55,10,55"));
        // Header first, then the rows in order.
        assert_eq!(table.children[1].label(), Some("Name"));
        assert_eq!(table.children[2].label(), Some("row 55"));
        assert!(table.children.iter().any(|r| r.selected && r.label() == Some("row 60")));
    }

    #[test]
    fn scroll_bar_position_stands_in_when_clipped_content_is_absent() {
        let mut bar = el("AXScrollBar", (285.0, 100.0, 15.0, 200.0));
        bar.value = Some("0.35".into());
        let mut scroll = el("AXScrollArea", (0.0, 100.0, 300.0, 200.0));
        scroll.children = vec![
            titled("AXButton", "One", (0.0, 110.0, 100.0, 20.0)),
            titled("AXButton", "Two", (0.0, 140.0, 100.0, 20.0)),
            bar,
        ];
        let (out, _) = prune(&window(vec![scroll]), &PruneOptions::default());
        assert_eq!(labels(&out), ["Win", "scrolled 35% · more above and below", "One", "Two"]);
        assert_eq!(out.children[0].role, "AXScrollArea");
    }

    #[test]
    fn secure_values_headings_and_decoration() {
        let mut secret = el("AXSecureTextField", (0.0, 0.0, 200.0, 20.0));
        secret.value = Some("hunter2".into());
        secret.description = Some("Password".into());
        let mut heading = el("AXHeading", (0.0, 30.0, 200.0, 20.0));
        heading.value = Some("2".into());
        heading.children = vec![text("Billing", (0.0, 30.0, 100.0, 20.0))];
        let mut bullet = el("AXListMarker", (0.0, 60.0, 10.0, 20.0));
        bullet.value = Some("• ".into());
        let mut ruler = el("AXRuler", (0.0, 90.0, 40.0, 200.0));
        let mut marker = el("AXRulerMarker", (0.0, 90.0, 40.0, 17.0));
        marker.value = Some("1".into());
        ruler.children = vec![marker];
        let (out, _) = prune(&window(vec![secret, heading, bullet, ruler]), &PruneOptions::default());
        assert_eq!(out.children.len(), 2);
        assert_eq!(out.children[0].value.as_deref(), Some("•••"));
        assert_eq!((out.children[1].role.as_str(), out.children[1].label()), ("AXHeading", Some("Billing")));
        assert!(serde_json::to_string(&out).is_ok_and(|json| !json.contains("hunter2")));
    }

    #[test]
    fn selection_and_landmarks_survive_on_wrappers() {
        // A calendar grid: cells are the targets, and one is selected.
        let mut grid = el("AXGrid", (0.0, 0.0, 140.0, 20.0));
        grid.children = (0..7)
            .map(|i| {
                let mut c = el("AXCell", (20.0 * i as f64, 0.0, 20.0, 20.0));
                c.children = vec![text(&format!("{}", i + 1), (20.0 * i as f64, 0.0, 20.0, 20.0))];
                c.selected = i == 3;
                c
            })
            .collect();
        // A selected wrapper with no actions, and a landmark with one child.
        let mut tab = el("AXGroup", (0.0, 40.0, 200.0, 20.0));
        tab.selected = true;
        tab.children = vec![
            text("Inbox", (0.0, 40.0, 60.0, 20.0)),
            titled("AXButton", "Close", (180.0, 40.0, 20.0, 20.0)),
        ];
        let mut nav = el("AXGroup", (0.0, 80.0, 200.0, 20.0));
        nav.subrole = Some("AXLandmarkNavigation".into());
        nav.children = vec![titled("AXLink", "Home", (0.0, 80.0, 40.0, 20.0))];
        let (out, _) = prune(&window(vec![grid, tab, nav]), &PruneOptions::default());
        let grid = &out.children[0];
        assert_eq!(grid.children.len(), 7);
        assert_eq!((grid.children[3].role.as_str(), grid.children[3].label()), ("AXCell", Some("4")));
        assert!(grid.children[3].selected);
        let marks = crate::marks::extract(&out, &crate::marks::MarkOptions::default());
        assert!(marks
            .iter()
            .any(|m| m.role == "cell" && m.label.as_deref() == Some("4") && m.states.selected));
        assert!(out.children[1].selected && out.children[1].role == "AXGroup");
        assert_eq!(out.children[2].subrole.as_deref(), Some("AXLandmarkNavigation"));
    }

    #[test]
    fn inline_links_merge_into_their_paragraph() {
        let mut link = titled("AXLink", "the book", (112.0, 0.0, 60.0, 18.0));
        link.id = Some(ElementId::new("link"));
        let mut para = el("AXGroup", (0.0, 0.0, 400.0, 40.0));
        para.children = vec![
            text("before you start.", (0.0, 20.0, 120.0, 18.0)),
            link,
            text("As described in", (0.0, 0.0, 108.0, 18.0)),
        ];
        // A row of links with no prose is navigation, not a paragraph.
        let mut nav = el("AXGroup", (0.0, 100.0, 400.0, 18.0));
        nav.children = vec![
            titled("AXLink", "Docs", (0.0, 100.0, 40.0, 18.0)),
            titled("AXLink", "Blog", (44.0, 100.0, 40.0, 18.0)),
        ];
        let (out, _) = prune(&window(vec![para, nav]), &PruneOptions::default());
        let p = &out.children[0];
        assert_eq!(
            (p.role.as_str(), p.title.as_deref()),
            ("AXStaticText", Some("As described in the book before you start."))
        );
        assert_eq!(p.children.len(), 1);
        assert_eq!(p.children[0].id, Some(ElementId::new("link")));
        assert_eq!(out.children.len(), 3);
        let marks = crate::marks::extract(&out, &crate::marks::MarkOptions::default());
        assert_eq!(marks.iter().filter(|m| m.kind == Kind::Link).count(), 3);
    }

    #[test]
    fn owned_and_borrowed_pruning_agree() {
        let scenarios = crate::fixtures::all().into_iter().chain(crate::fixtures::shapes::all());
        for s in scenarios.filter(|s| s.name != "table") {
            for profile in [Profile::Minimal, Profile::Balanced, Profile::Full] {
                let o = PruneOptions::profile(profile).with_viewport(s.display);
                let borrowed = prune_report(&s.tree.root, &o);
                let owned = prune_owned(s.tree.root.clone(), &o);
                assert_eq!(borrowed, owned, "{} {profile:?}", s.name);
            }
        }
        // A root that is itself dropped still yields a wrapper with its role.
        let mut bar = el("AXScrollBar", (0.0, 0.0, 10.0, 100.0));
        bar.title = Some("bar".into());
        let o = PruneOptions::default();
        assert_eq!(prune_owned(bar.clone(), &o), prune_report(&bar, &o));
        assert_eq!(prune_owned(bar, &o).root.role, "AXScrollBar");
    }

    #[test]
    fn opaque_regions_are_reported() {
        let canvas = el("AXLayoutArea", (0.0, 100.0, 900.0, 600.0));
        let icon = el("AXImage", (10.0, 10.0, 16.0, 16.0));
        let report = prune_report(
            &window(vec![canvas, icon, titled("AXButton", "Go", (10.0, 40.0, 50.0, 20.0))]),
            &PruneOptions::default(),
        );
        // Clipped to the 800×600 window; the small icon is not worth reporting.
        assert_eq!(report.opaque, [Rect::new(0.0, 100.0, 800.0, 500.0)]);
        assert_eq!(report.stats.empty, 2);
    }

    #[test]
    fn helpers() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_234_567), "1,234,567");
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
