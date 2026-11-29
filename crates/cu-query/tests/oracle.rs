//! An independent reference implementation of the selector semantics — set-based, left to
//! right, straight from the definitions in SELECTORS.md, with none of the engine's machinery
//! (no right-to-left matching, no early exits, no index) — compared against the engine on
//! random trees and random selectors.

mod common;

use common::{random_selector, random_tree, Rng};
use cu_core::{Element, Rect};
use cu_query::ast::*;
use cu_query::{Index, Selector};

struct Flat<'t> {
    els: Vec<&'t Element>,
    parent: Vec<Option<usize>>,
    /// Position among the parent's children.
    nth_child: Vec<usize>,
}

impl<'t> Flat<'t> {
    fn new(root: &'t Element) -> Self {
        fn add<'t>(flat: &mut Flat<'t>, el: &'t Element, parent: Option<usize>, nth: usize) {
            let me = flat.els.len();
            flat.els.push(el);
            flat.parent.push(parent);
            flat.nth_child.push(nth);
            for (i, child) in el.children.iter().enumerate() {
                add(flat, child, Some(me), i);
            }
        }
        let mut flat = Flat { els: Vec::new(), parent: Vec::new(), nth_child: Vec::new() };
        add(&mut flat, root, None, 0);
        flat
    }

    fn len(&self) -> usize {
        self.els.len()
    }

    fn is_ancestor(&self, ancestor: usize, of: usize) -> bool {
        let mut at = self.parent[of];
        while let Some(p) = at {
            if p == ancestor {
                return true;
            }
            at = self.parent[p];
        }
        false
    }

    /// Whether `b` stands in relation `comb` to `a` (as in `a comb b`).
    fn related(&self, a: usize, comb: Combinator, b: usize) -> bool {
        let siblings = a != b && self.parent[a].is_some() && self.parent[a] == self.parent[b];
        match comb {
            Combinator::Descendant => self.is_ancestor(a, b),
            Combinator::Child => self.parent[b] == Some(a),
            Combinator::NextSibling => siblings && self.nth_child[b] == self.nth_child[a] + 1,
            Combinator::SubsequentSibling => siblings && self.nth_child[b] > self.nth_child[a],
        }
    }

    fn list(&self, list: &SelectorList) -> Vec<bool> {
        let mut out = vec![false; self.len()];
        for selector in &list.selectors {
            for (slot, hit) in out.iter_mut().zip(self.complex(selector, None)) {
                *slot |= hit;
            }
        }
        out
    }

    /// The elements matched by `selector`. With `scope`, the first compound must additionally
    /// stand in the given relation to the scope element (the `:has` case).
    fn complex(&self, selector: &ComplexSelector, scope: Option<(usize, Combinator)>) -> Vec<bool> {
        let mut current: Vec<bool> = (0..self.len())
            .map(|e| {
                scope.map_or(true, |(s, comb)| self.related(s, comb, e)) && self.compound(&selector.first, e)
            })
            .collect();
        self.positional(&selector.first, &mut current);
        for (comb, compound) in &selector.rest {
            let mut next: Vec<bool> = (0..self.len())
                .map(|e| {
                    self.compound(compound, e)
                        && (0..self.len()).any(|a| current[a] && self.related(a, *comb, e))
                })
                .collect();
            self.positional(compound, &mut next);
            current = next;
        }
        current
    }

    /// Apply `:nth` / `:first` / `:last`: keep only the n-th member of the set.
    fn positional(&self, compound: &CompoundSelector, set: &mut [bool]) {
        let n = compound.parts.iter().find_map(|p| match &p.kind {
            PartKind::Pseudo(Pseudo::Nth(n)) => Some(*n),
            PartKind::Pseudo(Pseudo::First) => Some(0),
            PartKind::Pseudo(Pseudo::Last) => Some(-1),
            _ => None,
        });
        let Some(n) = n else { return };
        let members: Vec<usize> = (0..set.len()).filter(|&e| set[e]).collect();
        let pick = if n >= 0 { n } else { members.len() as i64 + n };
        let keep = usize::try_from(pick).ok().and_then(|i| members.get(i).copied());
        for (e, slot) in set.iter_mut().enumerate() {
            *slot = Some(e) == keep;
        }
    }

    /// Everything about a compound except its positional pseudo-class.
    fn compound(&self, compound: &CompoundSelector, e: usize) -> bool {
        let el = self.els[e];
        let role_ok = match compound.role.as_ref().and_then(RoleSelector::canonical) {
            None => true,
            Some(canonical) => same_name(&el.role, &canonical),
        };
        role_ok && compound.parts.iter().all(|p| self.part(&p.kind, e))
    }

    fn part(&self, part: &PartKind, e: usize) -> bool {
        let el = self.els[e];
        let frame = el.frame.filter(|f| f.width > 0.0 && f.height > 0.0);
        let anchors = |hits: Vec<bool>| -> Vec<Rect> {
            (0..self.len())
                .filter(|&a| hits[a] && a != e)
                .filter_map(|a| self.els[a].frame.filter(|f| f.width > 0.0 && f.height > 0.0))
                .collect()
        };
        let beside = |list: &SelectorList, test: &dyn Fn(Rect, Rect) -> bool| {
            frame.is_some_and(|f| anchors(self.list(list)).into_iter().any(|a| test(f, a)))
        };
        let overlap_x = |f: Rect, a: Rect| f.x < a.x + a.width && a.x < f.x + f.width;
        let overlap_y = |f: Rect, a: Rect| f.y < a.y + a.height && a.y < f.y + f.height;
        match part {
            PartKind::Id(id) => el.identifier.as_deref() == Some(id.as_str()),
            PartKind::Label(label) => label_of(el) == Some(label.as_str()),
            PartKind::Attr(test) => {
                let actual = match test.attr {
                    Attr::Title => el.title.as_deref(),
                    Attr::Value => el.value.as_deref(),
                    Attr::Description => el.description.as_deref(),
                    Attr::Identifier => el.identifier.as_deref(),
                    Attr::Role => Some(el.role.as_str()),
                    Attr::Subrole => el.subrole.as_deref(),
                    Attr::Label => label_of(el),
                };
                match (&test.matcher, actual) {
                    (None, actual) => actual.is_some_and(|s| !s.is_empty()),
                    (Some(m), None) => m.op == AttrOp::Ne,
                    (Some(m), Some(actual)) => attr_matches(m, actual),
                }
            }
            PartKind::Pseudo(pseudo) => match pseudo {
                Pseudo::Enabled => el.enabled,
                Pseudo::Disabled => !el.enabled,
                Pseudo::Focused => el.focused,
                Pseudo::Selected => el.selected,
                Pseudo::Visible => frame.is_some(),
                Pseudo::Actionable => el.enabled && !el.actions.is_empty(),
                Pseudo::HasAction(name) => {
                    let wanted = strip_ax(name).to_ascii_lowercase();
                    el.actions.iter().any(|a| same_name(a, &wanted))
                }
                // Positional pseudo-classes act on the set, not the element.
                Pseudo::Nth(_) | Pseudo::First | Pseudo::Last => true,
                Pseudo::Has(rels) => rels.iter().any(|rel| {
                    let comb = rel.combinator.unwrap_or(Combinator::Descendant);
                    self.complex(&rel.selector, Some((e, comb))).contains(&true)
                }),
                Pseudo::Not(list) => !self.list(list)[e],
                Pseudo::Text(text) => [&el.title, &el.value, &el.description]
                    .into_iter()
                    .flatten()
                    .any(|s| fold(s, text).contains(&fold(text, text))),
                Pseudo::Near { anchor, distance } => frame.is_some_and(|f| {
                    anchors(self.complex(anchor, None)).into_iter().any(|a| {
                        let dx = (a.x - (f.x + f.width)).max(f.x - (a.x + a.width)).max(0.0);
                        let dy = (a.y - (f.y + f.height)).max(f.y - (a.y + a.height)).max(0.0);
                        (dx * dx + dy * dy).sqrt() <= distance.unwrap_or(50.0)
                    })
                }),
                Pseudo::Below(l) => beside(l, &|f, a| overlap_x(f, a) && f.y >= a.y + a.height - 1.0),
                Pseudo::Above(l) => beside(l, &|f, a| overlap_x(f, a) && f.y + f.height <= a.y + 1.0),
                Pseudo::RightOf(l) => beside(l, &|f, a| overlap_y(f, a) && f.x >= a.x + a.width - 1.0),
                Pseudo::LeftOf(l) => beside(l, &|f, a| overlap_y(f, a) && f.x + f.width <= a.x + 1.0),
                Pseudo::Within { x, y, width, height } => frame.is_some_and(|f| {
                    f.x >= *x && f.y >= *y && f.x + f.width <= x + width && f.y + f.height <= y + height
                }),
            },
        }
    }
}

fn label_of(el: &Element) -> Option<&str> {
    [&el.title, &el.description, &el.value].into_iter().filter_map(|s| s.as_deref()).find(|s| !s.is_empty())
}

fn strip_ax(name: &str) -> &str {
    if name.len() > 2 && name.is_char_boundary(2) && name[..2].eq_ignore_ascii_case("ax") {
        &name[2..]
    } else {
        name
    }
}

/// Role / action comparison: optional `AX` prefix, ASCII case-insensitive.
fn same_name(actual: &str, canonical: &str) -> bool {
    strip_ax(actual).to_ascii_lowercase() == canonical
}

/// Case folding as documented: ASCII folding when the search text is ASCII, full Unicode
/// lowercasing otherwise.
fn fold(s: &str, needle: &str) -> String {
    if needle.is_ascii() {
        s.to_ascii_lowercase()
    } else {
        s.to_lowercase()
    }
}

fn attr_matches(m: &AttrMatcher, actual: &str) -> bool {
    if m.op == AttrOp::Regex {
        let pattern = if m.case_insensitive { format!("(?i){}", m.value) } else { m.value.clone() };
        return regex_lite::Regex::new(&pattern).unwrap().is_match(actual);
    }
    let ci = m.case_insensitive || m.op == AttrOp::IContains;
    let (actual, value) = if ci {
        (fold(actual, &m.value), fold(&m.value, &m.value))
    } else {
        (actual.to_string(), m.value.clone())
    };
    match m.op {
        AttrOp::Eq => actual == value,
        AttrOp::Ne => actual != value,
        AttrOp::Contains | AttrOp::IContains => actual.contains(&value),
        AttrOp::Prefix => actual.starts_with(&value),
        AttrOp::Suffix => actual.ends_with(&value),
        AttrOp::Regex => unreachable!(),
    }
}

fn compare(root: &Element, selector: &Selector) -> usize {
    let flat = Flat::new(root);
    let expected: Vec<usize> =
        flat.list(selector.ast()).iter().enumerate().filter(|(_, &hit)| hit).map(|(e, _)| e).collect();
    let position = |el: &Element| flat.els.iter().position(|e| std::ptr::eq(*e, el)).unwrap();
    let walked: Vec<usize> = selector.select_all(root).iter().map(|m| position(m.element)).collect();
    let indexed: Vec<usize> =
        Index::new(root).select_all(selector).iter().map(|m| position(m.element)).collect();
    assert_eq!(walked, expected, "walk vs reference for `{selector}`");
    assert_eq!(indexed, expected, "index vs reference for `{selector}`");
    expected.len()
}

#[test]
fn engine_agrees_with_the_reference_on_random_queries() {
    let (mut matched, mut nonempty) = (0usize, 0usize);
    for seed in 0..150 {
        let mut rng = Rng::new(seed + 5_000);
        let size = 1 + rng.below(50);
        let root = random_tree(&mut rng, size);
        for _ in 0..20 {
            let hits = compare(&root, &Selector::from_ast(random_selector(&mut rng)));
            matched += hits;
            nonempty += usize::from(hits > 0);
        }
    }
    assert!(nonempty > 400 && matched > 2_500, "{nonempty} non-empty results, {matched} matches");
}

#[test]
fn engine_agrees_with_the_reference_on_the_fixture() {
    let tree = common::fixture();
    for selector in [
        "button",
        "window group > button:enabled",
        "* * * button",
        "group > * ~ button",
        "text + textfield ~ checkbox + checkbox",
        "window:first button:last",
        "*:has(~ group checkbox)",
        "row:has(> text):not(:selected) text",
        "textfield:right-of(text):below(#search)",
        "*:near(button, 15):not(button)",
        "app > * > * > *:nth(-3)",
    ] {
        assert!(compare(&tree.root, &Selector::parse(selector).unwrap()) > 0, "{selector}");
    }
}

#[test]
fn combinator_heavy_selectors_agree_with_the_reference() {
    // Long chains of mixed combinators over few distinct roles exercise the matcher's
    // backtracking shortcuts, where a wrong "give up" would lose matches.
    let roles = ["a", "b", "c"];
    let (mut matched, mut nonempty) = (0usize, 0usize);
    for seed in 0..200 {
        let mut rng = Rng::new(seed + 77_000);
        let size = 2 + rng.below(40);
        let mut root = random_tree(&mut rng, size);
        fn relabel(e: &mut Element, rng: &mut Rng, roles: &[&str]) {
            e.role = rng.pick(roles).to_string();
            e.children.iter_mut().for_each(|c| relabel(c, rng, roles));
        }
        relabel(&mut root, &mut rng, &roles);
        for _ in 0..12 {
            let mut text = String::new();
            for i in 0..2 + rng.below(5) {
                if i > 0 {
                    text.push_str(rng.pick(&[" ", " ", " > ", " > ", " + ", " ~ "]));
                }
                text.push_str(rng.pick(&["a", "b", "c", "*", "*"]));
            }
            let hits = compare(&root, &Selector::parse(&text).unwrap());
            matched += hits;
            nonempty += usize::from(hits > 0);
        }
    }
    assert!(nonempty > 450 && matched > 1_500, "{nonempty} non-empty results, {matched} matches");
}

#[test]
fn descendant_chains_do_not_backtrack_exponentially() {
    // A 60-deep chain of groups ending in a button, and a selector whose leftmost compound
    // never matches: naive backtracking tries every way of assigning 15 `group` compounds to
    // 60 ancestors (about 5e13). This must return immediately.
    let mut root = Element::new("AXButton");
    for _ in 0..60 {
        let mut parent = Element::new("AXGroup");
        parent.children.push(root);
        root = parent;
    }
    let selector = Selector::parse(&format!("slider {}button", "group ".repeat(15))).unwrap();
    let started = std::time::Instant::now();
    assert_eq!(selector.count(&root), 0);
    assert_eq!(Index::new(&root).count(&selector), 0);
    let positive = Selector::parse(&format!("{}button", "group ".repeat(15))).unwrap();
    assert_eq!(positive.count(&root), 1);
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "took {:?}", started.elapsed());
}
