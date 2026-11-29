//! Locators: durable handles to elements for scripts and replays.
//!
//! An [`ElementId`](cu_core::ElementId) is only valid until the UI changes and a path only
//! until something is inserted before the element. A [`Locator`] records several independent
//! descriptions of an element when it is captured — a generated selector, the identifier, role
//! and label, the structural path and the frame — and re-finds the element in a later snapshot
//! by scoring every plausible candidate against all of them. The result carries a confidence,
//! so a replay can act when it is high and stop and ask when it is not.

use cu_core::{Element, Rect};
use serde::{Deserialize, Serialize};

use crate::ast::*;
use crate::error::edit_distance;
use crate::eval::visible_frame;
use crate::index::Index;
use crate::path::{AsRoot, ElementPath};
use crate::roles;
use crate::selector::Selector;
use crate::text::normalize_into;

/// Feature weights; a candidate's confidence is its weighted score over the weights of the
/// features the locator recorded.
const W_SELECTOR: f32 = 0.30;
const W_IDENTIFIER: f32 = 0.25;
const W_ROLE: f32 = 0.10;
const W_LABEL: f32 = 0.15;
const W_PATH: f32 = 0.08;
const W_FRAME: f32 = 0.07;
const W_ANCESTRY: f32 = 0.05;
/// How much a different role or identifier counts against a candidate.
const ROLE_MISMATCH: f32 = 0.25;
const IDENTIFIER_MISMATCH: f32 = 0.15;
/// Candidates considered per strategy, to bound work on huge trees.
const MAX_PER_STRATEGY: usize = 64;

/// A durable description of one element; see the [module docs](self).
///
/// Serializes to JSON (the selector as text), so it can be stored in scripts and recordings.
///
/// ```
/// use cu_core::mock::MockComputer;
/// use cu_core::{Accessibility, TreeOptions};
/// use cu_query::{select_one, Locator};
///
/// let tree = MockComputer::new().tree(&TreeOptions::default()).unwrap();
/// let ok = select_one(&tree, r#"button[title="OK"]"#).unwrap();
/// let locator = Locator::capture(&tree, &ok.path).unwrap();
///
/// // Later, against a fresh snapshot:
/// let found = locator.resolve(&tree).unwrap();
/// assert!(std::ptr::eq(found.element, ok.element));
/// assert!(found.confidence > 0.95);
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Locator {
    /// The primary description: a selector that matched exactly this element when captured.
    pub selector: Selector,
    /// The raw role string (`AXButton`), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// The developer identifier (`AXIdentifier`), when the element had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    /// The element's label (title, else description, else value), when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Where the element sat in the tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<ElementPath>,
    /// Its frame, in global points, when it had a visible one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Rect>,
    /// The raw roles of its ancestors, root first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ancestry: Vec<String>,
}

/// How a [`Locator`] found an element: the strongest description the element still satisfies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    /// The recorded selector matches it, and nothing else.
    Selector,
    /// Same identifier.
    Identifier,
    /// Same role and label.
    RoleAndLabel,
    /// Same position in the tree, same role.
    Path,
    /// Same role, overlapping the recorded frame.
    Frame,
    /// None of the above held exactly; the best partial match.
    Similarity,
}

/// A [`Locator`] resolved against a snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolution<'t> {
    /// The element found.
    pub element: &'t Element,
    /// Where it is.
    pub path: ElementPath,
    /// How sure the locator is, in `0.0..=1.0`. As a rule of thumb: at least 0.9, act; 0.6 to
    /// 0.9, probably right (act if the action is harmless); below 0.6, confirm first.
    pub confidence: f32,
    /// The strongest description that still holds.
    pub strategy: Strategy,
    /// The confidence of the next-best candidate, when there was one. A small gap means the
    /// snapshot offers two plausible elements.
    pub runner_up: Option<f32>,
}

impl Locator {
    /// Capture the element at `path` in `tree`. `None` if the path does not exist.
    pub fn capture(tree: &(impl AsRoot + ?Sized), path: &ElementPath) -> Option<Locator> {
        Index::new(tree).locator(path)
    }

    /// A locator that knows only a selector (for example one written by hand). It resolves to
    /// the selector's matches, with confidence reduced when there are several.
    pub fn from_selector(selector: Selector) -> Locator {
        Locator {
            selector,
            role: None,
            identifier: None,
            label: None,
            path: None,
            frame: None,
            ancestry: Vec::new(),
        }
    }

    /// Re-find the element in `tree`: the best candidate, or `None` when nothing in the tree
    /// resembles it at all.
    pub fn resolve<'t>(&self, tree: &'t (impl AsRoot + ?Sized)) -> Option<Resolution<'t>> {
        Index::new(tree).resolve(self)
    }
}

impl<'t> Index<'t> {
    /// Capture a [`Locator`] for the element at `path`. `None` if the path does not exist.
    pub fn locator(&self, path: &ElementPath) -> Option<Locator> {
        let node = self.node_at(path.indices())?;
        let el = self.nodes[node as usize];
        let mut ancestry = Vec::new();
        let mut at = self.parent_node(node);
        while let Some(a) = at {
            ancestry.push(self.nodes[a as usize].role.clone());
            at = self.parent_node(a);
        }
        ancestry.reverse();
        Some(Locator {
            selector: self.selector_for(path)?,
            role: Some(el.role.clone()),
            identifier: el.identifier.clone().filter(|s| !s.is_empty()),
            label: el.label().map(str::to_string),
            path: Some(path.clone()),
            frame: visible_frame(el),
            ancestry,
        })
    }

    /// Re-find a [`Locator`]'s element in this snapshot; see [`Locator::resolve`].
    pub fn resolve(&self, locator: &Locator) -> Option<Resolution<'t>> {
        let mut all = self.resolve_all(locator, 2);
        let best = (!all.is_empty()).then(|| all.remove(0))?;
        Some(Resolution { runner_up: all.first().map(|r| r.confidence), ..best })
    }

    /// Every plausible candidate for a [`Locator`], best first, at most `limit`.
    pub fn resolve_all(&self, locator: &Locator, limit: usize) -> Vec<Resolution<'t>> {
        let mut selector_hits: Vec<u32> = Vec::new();
        crate::eval::run(self, locator.selector.program(), &mut |h| {
            selector_hits.extend(h.node());
            selector_hits.len() > MAX_PER_STRATEGY
        });
        let mut candidates: Vec<u32> = selector_hits.clone();
        if let Some(id) = &locator.identifier {
            candidates.extend(self.with_identifier(id).iter().take(MAX_PER_STRATEGY));
        }
        if let (Some(role), Some(label)) = (&locator.role, &locator.label) {
            let sel = role_and_label(role, label);
            let mut taken = 0;
            crate::eval::run(self, sel.program(), &mut |h| {
                candidates.extend(h.node());
                taken += 1;
                taken >= MAX_PER_STRATEGY
            });
        }
        if let Some(path) = &locator.path {
            if let Some(n) = self.node_at(path.indices()) {
                candidates.push(n);
            }
            // Siblings under the same parent: insertions shift indices.
            if let Some(parent) = path.parent().and_then(|p| self.node_at(p.indices())) {
                let mut child = parent + 1;
                let end = self.subtree_end(parent);
                let mut taken = 0;
                while child < end && taken < MAX_PER_STRATEGY {
                    candidates.push(child);
                    taken += 1;
                    child = self.subtree_end(child);
                }
            }
        }
        if let (Some(role), Some(frame)) = (&locator.role, locator.frame) {
            let canonical = roles::canonical(role);
            let same_role = self.with_role(&canonical);
            let list = same_role.as_slice().unwrap_or_default();
            candidates.extend(
                list.iter()
                    .copied()
                    .filter(|&n| {
                        visible_frame(self.nodes[n as usize]).is_some_and(|f| overlap(&f, &frame) > 0.0)
                    })
                    .take(MAX_PER_STRATEGY),
            );
        }
        candidates.sort_unstable();
        candidates.dedup();

        let unique_selector = selector_hits.len() == 1;
        let max = locator.max_score();
        let mut out: Vec<Resolution<'t>> = candidates
            .into_iter()
            .filter_map(|n| {
                let (score, strategy) = self.score(locator, n, &selector_hits, unique_selector);
                let confidence = (score / max).clamp(0.0, 1.0);
                (confidence > 0.0).then(|| Resolution {
                    element: self.nodes[n as usize],
                    path: self.path_of(n),
                    confidence,
                    strategy,
                    runner_up: None,
                })
            })
            .collect();
        out.sort_by(|a, b| b.confidence.total_cmp(&a.confidence).then_with(|| a.path.cmp(&b.path)));
        out.truncate(limit.max(1));
        out
    }

    fn score(&self, l: &Locator, n: u32, selector_hits: &[u32], unique: bool) -> (f32, Strategy) {
        let el = self.nodes[n as usize];
        let mut score = 0.0;
        let mut strategy = Strategy::Similarity;
        let set = |s: Strategy, strategy: &mut Strategy| {
            if rank(s) < rank(*strategy) {
                *strategy = s;
            }
        };
        if selector_hits.binary_search(&n).is_ok() {
            score += if unique { W_SELECTOR } else { W_SELECTOR / selector_hits.len() as f32 };
            if unique {
                set(Strategy::Selector, &mut strategy);
            }
        }
        if let Some(id) = &l.identifier {
            match el.identifier.as_deref() {
                Some(have) if have == id => {
                    score += W_IDENTIFIER;
                    set(Strategy::Identifier, &mut strategy);
                }
                Some(have) if !have.is_empty() => score -= IDENTIFIER_MISMATCH,
                _ => {}
            }
        }
        let same_role =
            l.role.as_deref().map(|r| r == el.role || roles::canonical(r) == roles::canonical(&el.role));
        match same_role {
            Some(true) => score += W_ROLE,
            Some(false) => score -= ROLE_MISMATCH,
            None => {}
        }
        if let Some(label) = &l.label {
            let s = label_similarity(label, el.label());
            score += W_LABEL * s;
            if s == 1.0 && same_role == Some(true) {
                set(Strategy::RoleAndLabel, &mut strategy);
            }
        }
        if let Some(path) = &l.path {
            let here = self.path_of(n);
            if &here == path {
                score += W_PATH;
                if same_role == Some(true) {
                    set(Strategy::Path, &mut strategy);
                }
            } else if here.parent() == path.parent() {
                score += W_PATH / 2.0;
            }
        }
        if let (Some(frame), Some(have)) = (l.frame, visible_frame(el)) {
            let o = overlap(&frame, &have);
            score += W_FRAME * o;
            if o > 0.5 && same_role == Some(true) {
                set(Strategy::Frame, &mut strategy);
            }
        }
        if !l.ancestry.is_empty() {
            score += W_ANCESTRY * self.ancestry_similarity(&l.ancestry, n);
        }
        (score, strategy)
    }

    /// Share of recorded ancestor roles that still line up, compared from the parent upward.
    fn ancestry_similarity(&self, recorded: &[String], n: u32) -> f32 {
        let mut same = 0;
        let mut at = self.parent_node(n);
        for role in recorded.iter().rev() {
            let Some(a) = at else { break };
            if self.nodes[a as usize].role == *role {
                same += 1;
            }
            at = self.parent_node(a);
        }
        let deeper = at.is_some();
        same as f32 / (recorded.len() + usize::from(deeper)) as f32
    }
}

impl Locator {
    fn max_score(&self) -> f32 {
        W_SELECTOR
            + self.identifier.as_ref().map_or(0.0, |_| W_IDENTIFIER)
            + self.role.as_ref().map_or(0.0, |_| W_ROLE)
            + self.label.as_ref().map_or(0.0, |_| W_LABEL)
            + self.path.as_ref().map_or(0.0, |_| W_PATH)
            + self.frame.map_or(0.0, |_| W_FRAME)
            + if self.ancestry.is_empty() { 0.0 } else { W_ANCESTRY }
    }
}

fn rank(s: Strategy) -> u8 {
    match s {
        Strategy::Selector => 0,
        Strategy::Identifier => 1,
        Strategy::RoleAndLabel => 2,
        Strategy::Path => 3,
        Strategy::Frame => 4,
        Strategy::Similarity => 5,
    }
}

/// Intersection over union of two rectangles.
fn overlap(a: &Rect, b: &Rect) -> f32 {
    let Some(i) = a.intersection(b) else { return 0.0 };
    let union = a.area() + b.area() - i.area();
    if union > 0.0 {
        (i.area() / union) as f32
    } else {
        0.0
    }
}

/// 1.0 for the same label, slightly less after normalisation, scaled edit similarity otherwise.
fn label_similarity(want: &str, have: Option<&str>) -> f32 {
    let Some(have) = have else { return 0.0 };
    if want == have {
        return 1.0;
    }
    let (mut a, mut b) = (String::new(), String::new());
    normalize_into(want, true, &mut a);
    normalize_into(have, true, &mut b);
    if a == b {
        return 0.9;
    }
    let longest = a.chars().count().max(b.chars().count());
    if longest == 0 || longest > 200 {
        return 0.0;
    }
    let s = 1.0 - edit_distance(&a, &b) as f32 / longest as f32;
    if s >= 0.6 {
        0.8 * s
    } else {
        0.0
    }
}

/// `[role="AXButton"][label="Save"]`.
fn role_and_label(role: &str, label: &str) -> Selector {
    let eq = |attr: Attr, value: &str| {
        Part::from(PartKind::Attr(AttrTest {
            attr,
            matcher: Some(AttrMatcher {
                op: AttrOp::Eq,
                value: value.to_string(),
                case_insensitive: false,
                normalize: false,
            }),
        }))
    };
    let compound = CompoundSelector {
        role: None,
        parts: vec![eq(Attr::Role, role), eq(Attr::Label, label)],
        ..Default::default()
    };
    Selector::from_ast(SelectorList {
        selectors: vec![ComplexSelector::single(compound)],
        span: Default::default(),
    })
}
