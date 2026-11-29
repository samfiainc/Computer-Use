//! The compiled form of a selector: flat, right-to-left match chains plus the "slots" that
//! positional and spatial pseudo-classes resolve to once per evaluation.

use cu_core::Rect;
use regex_lite::Regex;

use crate::ast::*;
use crate::roles;
use crate::text::Needle;

/// A compiled selector list.
#[derive(Debug, Clone)]
pub(crate) struct Program {
    /// One chain per comma-separated alternative.
    pub chains: Vec<Chain>,
    /// Sub-queries to evaluate before matching, in dependency order: a slot only ever refers
    /// to slots with a smaller index.
    pub slots: Vec<SlotDef>,
}

/// A complex selector stored subject-first.
#[derive(Debug, Clone)]
pub(crate) struct Chain {
    /// The compound the selected element must match.
    pub subject: Compound,
    /// Moving left from the subject: the combinator to cross and the compound found there.
    pub left: Vec<(Combinator, Compound)>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Compound {
    /// Canonical (lowercase, no `AX`) role, if the compound names one.
    pub role: Option<Box<str>>,
    /// Remaining tests, cheapest first.
    pub tests: Vec<Test>,
}

#[derive(Debug, Clone)]
pub(crate) enum Test {
    /// The element is the one `:has` is being evaluated for.
    Scope,
    /// The element is the one a positional slot resolved to.
    Is(usize),
    Enabled(bool),
    Focused,
    Selected,
    Visible,
    Actionable,
    HasAction(Box<str>),
    Id(Box<str>),
    Label(Box<str>),
    Attr(Attr, Option<Matcher>),
    Text(Needle),
    Within(Rect),
    Near(usize, f64),
    Direction(usize, Direction),
    Not(Vec<Chain>),
    Has(Vec<(Combinator, Chain)>),
}

impl Test {
    /// Rough evaluation cost, used to order the tests of a compound.
    fn cost(&self) -> u8 {
        match self {
            Test::Scope | Test::Is(_) => 0,
            Test::Enabled(_) | Test::Focused | Test::Selected | Test::Visible | Test::Actionable => 1,
            Test::Within(_) => 2,
            Test::Id(_) | Test::Label(_) | Test::HasAction(_) => 3,
            Test::Attr(_, Some(m)) if m.regex.is_some() => 6,
            Test::Attr(..) => 4,
            Test::Text(_) => 5,
            Test::Near(..) | Test::Direction(..) => 7,
            Test::Not(_) => 8,
            Test::Has(_) => 9,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Below,
    Above,
    LeftOf,
    RightOf,
}

#[derive(Debug, Clone)]
pub(crate) struct Matcher {
    pub op: AttrOp,
    pub value: Box<str>,
    /// Set when the comparison ignores case.
    pub needle: Option<Needle>,
    pub regex: Option<Regex>,
}

impl Matcher {
    fn new(m: &AttrMatcher) -> Self {
        let ci = m.case_insensitive || m.op == AttrOp::IContains;
        let regex = (m.op == AttrOp::Regex).then(|| {
            let pattern = if m.case_insensitive { format!("(?i){}", m.value) } else { m.value.clone() };
            // Patterns from the parser were validated there. For hand-built ASTs an invalid
            // pattern becomes one that matches nothing.
            Regex::new(&pattern).unwrap_or_else(|_| Regex::new(r"[^\s\S]").expect("static pattern"))
        });
        Self { op: m.op, value: m.value.as_str().into(), needle: ci.then(|| Needle::new(&m.value)), regex }
    }

    #[inline]
    pub(crate) fn matches(&self, actual: Option<&str>) -> bool {
        let Some(s) = actual else { return self.op == AttrOp::Ne };
        match (self.op, &self.needle) {
            (AttrOp::Regex, _) => self.regex.as_ref().is_some_and(|r| r.is_match(s)),
            (AttrOp::Eq, None) => s == &*self.value,
            (AttrOp::Ne, None) => s != &*self.value,
            (AttrOp::Contains, None) => s.contains(&*self.value),
            (AttrOp::Prefix, None) => s.starts_with(&*self.value),
            (AttrOp::Suffix, None) => s.ends_with(&*self.value),
            (AttrOp::Eq, Some(n)) => n.eq(s),
            (AttrOp::Ne, Some(n)) => !n.eq(s),
            (AttrOp::Contains | AttrOp::IContains, Some(n)) => n.contained_in(s),
            (AttrOp::Prefix, Some(n)) => n.prefix_of(s),
            (AttrOp::Suffix, Some(n)) => n.suffix_of(s),
            (AttrOp::IContains, None) => false,
        }
    }
}

/// How a positional pseudo-class picks from its matches.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Nth(pub i64);

#[derive(Debug, Clone)]
pub(crate) enum SlotDef {
    /// The n-th element matching `chain`.
    Positional { chain: Chain, nth: Nth },
    /// The frames of every element matching any of `chains`.
    Anchors(Vec<Chain>),
}

/// The default `:near` distance, in points.
pub(crate) const DEFAULT_NEAR: f64 = 50.0;

impl Program {
    pub(crate) fn compile(list: &SelectorList) -> Program {
        let mut slots = Vec::new();
        let chains = compile_list(list, &mut slots);
        Program { chains, slots }
    }
}

fn compile_list(list: &SelectorList, slots: &mut Vec<SlotDef>) -> Vec<Chain> {
    list.selectors.iter().map(|s| compile_complex(s, None, slots)).collect()
}

/// Compile one complex selector. `scope` prepends the implicit `:scope` compound of a relative
/// selector inside `:has(...)`.
fn compile_complex(sel: &ComplexSelector, scope: Option<Combinator>, slots: &mut Vec<SlotDef>) -> Chain {
    // Left to right, so that a positional pseudo-class can capture the selector up to itself.
    let mut done: Vec<(Combinator, Compound)> = Vec::new();
    if scope.is_some() {
        // Each entry stores the combinator on the compound's *left*. The scope compound has
        // none (the value is never read); the leading combinator belongs to the first real
        // compound, below.
        done.push((Combinator::Descendant, Compound { role: None, tests: vec![Test::Scope] }));
    }
    let items = std::iter::once((scope.unwrap_or(Combinator::Descendant), &sel.first))
        .chain(sel.rest.iter().map(|(c, s)| (*c, s)));
    for (comb, compound) in items {
        let (mut compiled, positional) = compile_compound(compound, slots);
        if let Some(nth) = positional {
            let mut prefix = done.clone();
            prefix.push((comb, compiled.clone()));
            slots.push(SlotDef::Positional { chain: to_chain(prefix), nth });
            compiled.tests.insert(0, Test::Is(slots.len() - 1));
        }
        done.push((comb, compiled));
    }
    to_chain(done)
}

/// Turn `[(comb_left_of_c0, c0), (comb_left_of_c1, c1), ...]` into a subject-first chain.
fn to_chain(mut compounds: Vec<(Combinator, Compound)>) -> Chain {
    let (mut comb, subject) = compounds.pop().expect("a complex selector has at least one compound");
    let mut left = Vec::with_capacity(compounds.len());
    while let Some((next_comb, compound)) = compounds.pop() {
        left.push((comb, compound));
        comb = next_comb;
    }
    Chain { subject, left }
}

fn compile_compound(c: &CompoundSelector, slots: &mut Vec<SlotDef>) -> (Compound, Option<Nth>) {
    let role = c.role.as_ref().and_then(RoleSelector::canonical).map(String::into_boxed_str);
    let mut tests = Vec::with_capacity(c.parts.len());
    let mut positional = None;
    for part in &c.parts {
        tests.push(match &part.kind {
            PartKind::Id(id) => Test::Id(id.as_str().into()),
            PartKind::Label(l) => Test::Label(l.as_str().into()),
            PartKind::Attr(a) => Test::Attr(a.attr, a.matcher.as_ref().map(Matcher::new)),
            PartKind::Pseudo(p) => match p {
                Pseudo::Enabled => Test::Enabled(true),
                Pseudo::Disabled => Test::Enabled(false),
                Pseudo::Focused => Test::Focused,
                Pseudo::Selected => Test::Selected,
                Pseudo::Visible => Test::Visible,
                Pseudo::Actionable => Test::Actionable,
                Pseudo::HasAction(a) => Test::HasAction(roles::canonical_action(a).into()),
                Pseudo::Nth(n) => {
                    positional = Some(Nth(*n));
                    continue;
                }
                Pseudo::First => {
                    positional = Some(Nth(0));
                    continue;
                }
                Pseudo::Last => {
                    positional = Some(Nth(-1));
                    continue;
                }
                Pseudo::Has(rels) => Test::Has(
                    rels.iter()
                        .map(|r| {
                            let comb = r.combinator.unwrap_or(Combinator::Descendant);
                            (comb, compile_complex(&r.selector, Some(comb), slots))
                        })
                        .collect(),
                ),
                Pseudo::Not(list) => Test::Not(compile_list(list, slots)),
                Pseudo::Text(t) => Test::Text(Needle::new(t)),
                Pseudo::Near { anchor, distance } => {
                    let chain = compile_complex(anchor, None, slots);
                    slots.push(SlotDef::Anchors(vec![chain]));
                    Test::Near(slots.len() - 1, distance.unwrap_or(DEFAULT_NEAR))
                }
                Pseudo::Below(l) | Pseudo::Above(l) | Pseudo::LeftOf(l) | Pseudo::RightOf(l) => {
                    let chains = compile_list(l, slots);
                    slots.push(SlotDef::Anchors(chains));
                    let dir = match p {
                        Pseudo::Below(_) => Direction::Below,
                        Pseudo::Above(_) => Direction::Above,
                        Pseudo::LeftOf(_) => Direction::LeftOf,
                        _ => Direction::RightOf,
                    };
                    Test::Direction(slots.len() - 1, dir)
                }
                Pseudo::Within { x, y, width, height } => Test::Within(Rect::new(*x, *y, *width, *height)),
            },
        });
    }
    tests.sort_by_key(Test::cost);
    (Compound { role, tests }, positional)
}
