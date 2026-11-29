//! Selector generation: the shortest stable selector that matches exactly one given element.

use crate::ast::*;
use crate::eval::{self, Nav};
use crate::index::Index;
use crate::path::{AsRoot, ElementPath};
use crate::roles;
use crate::selector::Selector;

/// Labels longer than this are not used in generated selectors.
const MAX_LABEL: usize = 80;
/// How many ancestors are tried as anchors before falling back to a global position.
const MAX_ANCHORS: usize = 12;

/// Generate a selector that matches only the element at `path` in `tree`.
///
/// Builds a temporary [`Index`]; when generating several selectors for the same tree, build the
/// index once and call [`Index::selector_for`]. Returns `None` if the path does not exist.
pub fn selector_for(tree: &(impl AsRoot + ?Sized), path: &ElementPath) -> Option<Selector> {
    Index::new(tree).selector_for(path)
}

impl Index<'_> {
    /// Generate a selector that matches only the element at `path`.
    ///
    /// Candidates are tried from most to least stable and the first unique one wins:
    ///
    /// 1. the identifier: `#save`, then `button#save`;
    /// 2. role and label: `button[title="Save"]`, `button[description="Close"]`
    ///    (and `[value=...]` for static text);
    /// 3. the role alone, when the tree has only one such element;
    /// 4. any of the above scoped to the nearest ancestor that itself has a unique selector:
    ///    `#sidebar button[title="Add"]`;
    /// 5. position among the matches under such an ancestor: `#sidebar row:nth(3)`,
    ///    `#toolbar button[title="Add"]:first`;
    /// 6. position in the whole tree: `button:nth(17)`.
    ///
    /// Every result is verified against this tree before it is returned, so it always selects
    /// exactly the requested element. Returns `None` if the path does not exist.
    pub fn selector_for(&self, path: &ElementPath) -> Option<Selector> {
        let node = self.node_at(path.indices())?;
        let locals = self.local_candidates(node);

        for compound in &locals {
            let sel = build(None, compound.clone());
            if self.is_unique(&sel, node) {
                return Some(sel);
            }
        }

        // Scope to an ancestor that can be named uniquely by itself.
        let mut anchors: Vec<CompoundSelector> = Vec::new();
        let mut at = self.parent(node);
        let mut tried = 0;
        while let Some(ancestor) = at {
            // The root is everything's ancestor, so it never narrows anything down.
            if tried == MAX_ANCHORS || self.parent(ancestor).is_none() {
                break;
            }
            tried += 1;
            let unique = self
                .local_candidates(ancestor)
                .into_iter()
                .find(|c| self.is_unique(&build(None, c.clone()), ancestor));
            if let Some(anchor) = unique {
                for compound in &locals {
                    let sel = build(Some(&anchor), compound.clone());
                    if self.is_unique(&sel, node) {
                        return Some(sel);
                    }
                }
                anchors.push(anchor);
            }
            at = self.parent(ancestor);
        }

        // Positional: number the matches of the most specific description, so unrelated
        // elements appearing later do not shift the index.
        let plain = locals.first().cloned().unwrap_or_default();
        for anchor in anchors.iter().map(Some).chain([None]) {
            if let Some(sel) = self.positional(anchor, &plain, node) {
                return Some(sel);
            }
        }
        // Nothing can fail above for a well-formed tree, but `*:nth(n)` is unique by construction.
        let any = CompoundSelector { role: Some(RoleSelector::Any), ..Default::default() };
        self.positional(None, &any, node)
    }

    /// Compound selectors describing `node` by its own properties, most stable first. The last
    /// entry is always the bare role.
    fn local_candidates(&self, node: u32) -> Vec<CompoundSelector> {
        let el = self.el(node);
        let mut out = Vec::with_capacity(6);
        let role = role_compound(&el.role);
        let with = |part: PartKind| {
            let mut c = role.clone();
            c.parts.push(part.into());
            c
        };
        let eq = |attr: Attr, value: &str| {
            PartKind::Attr(AttrTest {
                attr,
                matcher: Some(AttrMatcher {
                    op: AttrOp::Eq,
                    value: value.to_string(),
                    case_insensitive: false,
                    normalize: false,
                }),
            })
        };
        if let Some(id) = el.identifier.as_deref().filter(|s| usable(s)) {
            // `#id` when it can be written that way, `[identifier="..."]` otherwise.
            let part = if is_hash_name(id) { PartKind::Id(id.to_string()) } else { eq(Attr::Identifier, id) };
            out.push(CompoundSelector { role: None, parts: vec![part.clone().into()], ..Default::default() });
            out.push(with(part));
        }
        if let Some(title) = el.title.as_deref().filter(|s| usable(s)) {
            out.push(with(eq(Attr::Title, title)));
        }
        if let Some(description) = el.description.as_deref().filter(|s| usable(s)) {
            out.push(with(eq(Attr::Description, description)));
        }
        // A value is content, not a name — except for static text, where it is the text itself.
        if roles::matches(&el.role, "statictext") {
            if let Some(value) = el.value.as_deref().filter(|s| usable(s)) {
                out.push(with(eq(Attr::Value, value)));
            }
        }
        out.push(role);
        out
    }

    fn is_unique(&self, selector: &Selector, node: u32) -> bool {
        let target = self.el(node);
        let (mut hits, mut found) = (0, false);
        eval::run(self, selector.program(), &mut |h| {
            let el = h.element();
            hits += 1;
            found |= std::ptr::eq(el, target);
            hits > 1
        });
        hits == 1 && found
    }

    /// `anchor compound:nth(k)`, where `k` is `node`'s position among the matches.
    fn positional(
        &self,
        anchor: Option<&CompoundSelector>,
        compound: &CompoundSelector,
        node: u32,
    ) -> Option<Selector> {
        let target = self.el(node);
        let (mut position, mut found) = (0i64, false);
        eval::run(self, build(anchor, compound.clone()).program(), &mut |h| {
            let el = h.element();
            found = std::ptr::eq(el, target);
            if !found {
                position += 1;
            }
            found
        });
        if !found {
            return None;
        }
        let mut numbered = compound.clone();
        let pseudo = if position == 0 { Pseudo::First } else { Pseudo::Nth(position) };
        numbered.parts.push(PartKind::Pseudo(pseudo).into());
        let sel = build(anchor, numbered);
        self.is_unique(&sel, node).then_some(sel)
    }
}

/// Whether a string is worth putting in a selector.
fn usable(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= MAX_LABEL
}

/// The compound selecting a role: `button` for `AXButton`, `[role="..."]` for role strings that
/// cannot be written as a role selector.
fn role_compound(role: &str) -> CompoundSelector {
    let short = roles::strip_ax(role).to_ascii_lowercase();
    // The short name must resolve back to this role (aliases could redirect it elsewhere).
    if is_ident(&short) && roles::canonical(&short) == short {
        return CompoundSelector { role: Some(RoleSelector::Role(short)), ..Default::default() };
    }
    let test = AttrTest {
        attr: Attr::Role,
        matcher: Some(AttrMatcher {
            op: AttrOp::Eq,
            value: role.to_string(),
            case_insensitive: false,
            normalize: false,
        }),
    };
    CompoundSelector { role: None, parts: vec![PartKind::Attr(test).into()], ..Default::default() }
}

fn build(anchor: Option<&CompoundSelector>, subject: CompoundSelector) -> Selector {
    let complex = match anchor {
        Some(anchor) => ComplexSelector {
            first: anchor.clone(),
            rest: vec![(Combinator::Descendant, subject)],
            span: Default::default(),
        },
        None => ComplexSelector::single(subject),
    };
    Selector::from_ast(SelectorList { selectors: vec![complex], span: Default::default() })
}
