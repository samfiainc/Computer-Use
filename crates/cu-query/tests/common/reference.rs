//! An independent reference implementation of the selector semantics — set-based, left to
//! right, straight from the definitions in SELECTORS.md, with none of the engine's machinery
//! (no right-to-left matching, no early exits, no index, no memoization).

use cu_core::{Element, Rect};
use cu_query::ast::*;

pub struct Flat<'t> {
    pub els: Vec<&'t Element>,
    parent: Vec<Option<usize>>,
    /// Position among the parent's children.
    nth_child: Vec<usize>,
}

impl<'t> Flat<'t> {
    pub fn new(root: &'t Element) -> Self {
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

    pub fn len(&self) -> usize {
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

    pub fn list(&self, list: &SelectorList) -> Vec<bool> {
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
        self.closest(&selector.first, &mut current);
        for (comb, compound) in &selector.rest {
            let mut next: Vec<bool> = (0..self.len())
                .map(|e| {
                    self.compound(compound, e)
                        && (0..self.len()).any(|a| current[a] && self.related(a, *comb, e))
                })
                .collect();
            self.positional(compound, &mut next);
            self.closest(compound, &mut next);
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

    /// Apply `:closest(target)`: replace each member by its nearest ancestor-or-self in target.
    fn closest(&self, compound: &CompoundSelector, set: &mut Vec<bool>) {
        let target = compound.parts.iter().find_map(|p| match &p.kind {
            PartKind::Pseudo(Pseudo::Closest(list)) => Some(list),
            _ => None,
        });
        let Some(target) = target else { return };
        let hits = self.list(target);
        let mut out = vec![false; self.len()];
        for e in (0..self.len()).filter(|&e| set[e]) {
            let mut at = Some(e);
            while let Some(a) = at {
                if hits[a] {
                    out[a] = true;
                    break;
                }
                at = self.parent[a];
            }
        }
        *set = out;
    }

    /// The siblings of `e` (including `e`), in order; the root is its own only sibling.
    fn siblings(&self, e: usize) -> Vec<usize> {
        match self.parent[e] {
            None => vec![e],
            Some(p) => (0..self.len()).filter(|&x| self.parent[x] == Some(p)).collect(),
        }
    }

    fn nth_child(&self, nth: &NthChild, last: bool, e: usize) -> bool {
        let mut sibs = self.siblings(e);
        if let Some(of) = &nth.of {
            let hits = self.list(of);
            if !hits[e] {
                return false;
            }
            sibs.retain(|&x| hits[x]);
        }
        if last {
            sibs.reverse();
        }
        let position = sibs.iter().position(|&x| x == e).unwrap() as i64 + 1;
        (0..=position + nth.b.abs() + 1).any(|n| nth.a * n + nth.b == position)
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
            PartKind::Compare(c) => {
                let f = el.frame;
                let bool_value = |b: bool| Some(if b { 1.0 } else { 0.0 });
                let v = match c.prop {
                    Prop::X => f.map(|f| f.x),
                    Prop::Y => f.map(|f| f.y),
                    Prop::Width => f.map(|f| f.width),
                    Prop::Height => f.map(|f| f.height),
                    Prop::Right => f.map(|f| f.x + f.width),
                    Prop::Bottom => f.map(|f| f.y + f.height),
                    Prop::CenterX => f.map(|f| f.x + f.width / 2.0),
                    Prop::CenterY => f.map(|f| f.y + f.height / 2.0),
                    Prop::Children => Some(el.children.len() as f64),
                    Prop::Enabled => bool_value(el.enabled),
                    Prop::Focused => bool_value(el.focused),
                    Prop::Selected => bool_value(el.selected),
                };
                match (c.test, v) {
                    (None, v) if matches!(c.prop, Prop::Enabled | Prop::Focused | Prop::Selected) => {
                        v == Some(1.0)
                    }
                    (None, v) => v.is_some(),
                    (Some((op, _)), None) => op == CmpOp::Ne,
                    (Some((op, want)), Some(v)) => match op {
                        CmpOp::Eq => v == want,
                        CmpOp::Ne => v != want,
                        CmpOp::Lt => v < want,
                        CmpOp::Le => v <= want,
                        CmpOp::Gt => v > want,
                        CmpOp::Ge => v >= want,
                    },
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
                Pseudo::VisibleIn { x, y, width, height } => frame.is_some_and(|f| {
                    let (x0, x1) = (f.x.max(*x), (f.x + f.width).min(x + width));
                    let (y0, y1) = (f.y.max(*y), (f.y + f.height).min(y + height));
                    x1 > x0 && y1 > y0
                }),
                Pseudo::TextNormalized(text) => {
                    let needle = normalize(text, true);
                    [&el.title, &el.value, &el.description]
                        .into_iter()
                        .flatten()
                        .any(|s| normalize(s, true).contains(&needle))
                }
                Pseudo::InWindow(title) => {
                    let mut at = Some(e);
                    let mut found = false;
                    while let Some(a) = at {
                        let w = self.els[a];
                        if same_name(&w.role, "window")
                            && w.title
                                .as_deref()
                                .is_some_and(|t| fold(t, title).contains(&fold(title, title)))
                        {
                            found = true;
                            break;
                        }
                        at = self.parent[a];
                    }
                    found
                }
                Pseudo::FirstChild => self.siblings(e).first() == Some(&e),
                Pseudo::LastChild => self.siblings(e).last() == Some(&e),
                Pseudo::OnlyChild => self.siblings(e) == [e],
                Pseudo::NthChild(n) => self.nth_child(n, false, e),
                Pseudo::NthLastChild(n) => self.nth_child(n, true, e),
                // Applied to the whole set in `complex`.
                Pseudo::Closest(_) => true,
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

/// Case folding as documented: Unicode lowercase, one character at a time, with final sigma
/// folded to `σ` (for ASCII text this is plain ASCII folding).
fn fold(s: &str, _needle: &str) -> String {
    s.chars().flat_map(char::to_lowercase).map(|c| if c == 'ς' { 'σ' } else { c }).collect()
}

/// Normalisation as SELECTORS.md describes it, written independently of the engine for the
/// characters the random generators use: whitespace collapsed and trimmed, zero-width
/// characters and combining marks dropped, accents removed, curly quotes, dashes and the
/// ellipsis replaced; optionally lowercased.
pub fn normalize(s: &str, lower: bool) -> String {
    let mut mapped = String::new();
    for c in s.chars() {
        let rep: String = match c {
            c if c.is_whitespace() || c.is_control() => " ".into(),
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{AD}' => String::new(),
            '\u{300}'..='\u{36F}' => String::new(),
            '‘' | '’' | '‚' | '‛' => "'".into(),
            '“' | '”' | '„' | '‟' | '«' | '»' => "\"".into(),
            '‐' | '‑' | '‒' | '–' | '—' | '―' | '−' => "-".into(),
            '…' => "...".into(),
            'é' | 'è' | 'ê' | 'ë' => "e".into(),
            'É' | 'È' | 'Ê' | 'Ë' => "E".into(),
            'ï' | 'î' | 'í' => "i".into(),
            'İ' => "I".into(),
            'à' | 'á' | 'â' | 'ä' => "a".into(),
            'ç' => "c".into(),
            'ö' | 'ô' => "o".into(),
            'ü' | 'û' => "u".into(),
            'ñ' => "n".into(),
            'ß' => "ss".into(),
            c => c.to_string(),
        };
        mapped.push_str(&rep);
    }
    let joined = mapped.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    if lower {
        joined.chars().flat_map(char::to_lowercase).collect()
    } else {
        joined
    }
}

fn attr_matches(m: &AttrMatcher, actual: &str) -> bool {
    if m.op == AttrOp::Regex {
        let pattern = if m.case_insensitive { format!("(?i){}", m.value) } else { m.value.clone() };
        let hay = if m.normalize { normalize(actual, false) } else { actual.to_string() };
        return regex_lite::Regex::new(&pattern).unwrap().is_match(&hay);
    }
    let ci = m.case_insensitive || m.op == AttrOp::IContains;
    let (actual, value) = if m.normalize {
        (normalize(actual, ci), normalize(&m.value, ci))
    } else if ci {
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
