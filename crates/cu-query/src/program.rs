//! The compiled form of a selector: flat, right-to-left match chains plus the "slots" that
//! positional and spatial pseudo-classes resolve to once per evaluation.
//!
//! Compilation also rewrites every `:has(...)` argument into nested single-compound steps
//! (`:has(a > b)` becomes `:has(a:has(> b))`), which makes every test a pure function of the
//! element it is applied to. That is what lets a run memoize intermediate results per element
//! and keeps hostile selectors linear (see `eval.rs`).

use cu_core::Rect;

use crate::ast::*;
use crate::literal::required_literals;
use crate::roles;
use crate::text::{with_normalized, TextMatcher};

/// A compiled selector list.
#[derive(Debug, Clone)]
pub(crate) struct Program {
    /// One chain per comma-separated alternative.
    pub chains: Vec<Chain>,
    /// Sub-queries to evaluate before matching, in dependency order: a slot only ever refers
    /// to slots with a smaller index.
    pub slots: Vec<SlotDef>,
    /// How many memo tables a run of this program may use.
    pub memos: u32,
    /// Matching needs to look *below* elements (`:has`), which a plain depth-first walk cannot
    /// do cheaply; such programs always run over an [`Index`](crate::Index).
    pub looks_down: bool,
}

/// A complex selector stored subject-first.
#[derive(Debug, Clone)]
pub(crate) struct Chain {
    /// The compound the selected element must match.
    pub subject: Compound,
    /// Moving left from the subject: the combinator to cross and the compound found there.
    pub left: Vec<Link>,
}

/// One step to the left in a [`Chain`].
#[derive(Debug, Clone)]
pub(crate) struct Link {
    /// The combinator between this compound and the one to its right.
    pub comb: Combinator,
    pub compound: Compound,
    /// Memo table for the outcome of searching from an element along this link. Only links that
    /// iterate (descendant and subsequent-sibling) have one.
    pub memo: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Compound {
    /// Canonical (lowercase, no `AX`) role, if the compound names one.
    pub role: Option<RoleAtom>,
    /// Remaining tests, in evaluation order (cheapest and most selective first).
    pub tests: Vec<Test>,
}

/// A role test compiled for fast comparison against raw role strings.
#[derive(Debug, Clone)]
pub(crate) struct RoleAtom {
    /// Canonical form: lowercase, no `AX` prefix.
    pub canonical: Box<str>,
    /// `AX` + canonical with the first letter upper-cased (`AXButton`): the usual spelling,
    /// compared byte-for-byte before falling back to case-insensitive comparison.
    pub usual: Box<str>,
}

impl RoleAtom {
    pub(crate) fn new(canonical: String) -> Self {
        let mut usual = String::with_capacity(canonical.len() + 2);
        usual.push_str("AX");
        let mut chars = canonical.chars();
        if let Some(c) = chars.next() {
            usual.push(c.to_ascii_uppercase());
            usual.push_str(chars.as_str());
        }
        Self { canonical: canonical.into(), usual: usual.into() }
    }

    #[inline]
    pub(crate) fn matches(&self, actual: &str) -> bool {
        // Most trees spell roles `AXButton`; that length check rejects nearly everything else.
        if actual.len() == self.usual.len() {
            if actual.as_bytes()[2..] == self.usual.as_bytes()[2..] && actual.starts_with("AX") {
                return true;
            }
            return roles::matches(actual, &self.canonical);
        }
        actual.len() == self.canonical.len() && actual.eq_ignore_ascii_case(&self.canonical)
    }
}

/// A relative step of a `:has(...)` argument: some element standing in relation `comb` to the
/// tested one matches `compound` (which may itself contain further steps).
#[derive(Debug, Clone)]
pub(crate) struct HasStep {
    pub comb: Combinator,
    pub compound: Compound,
    /// Memo table: does `compound` match this element?
    pub memo_match: u32,
    /// Memo table: does this element satisfy the step (descendant: does its subtree contain a
    /// match; subsequent sibling: does a later sibling match)?
    pub memo_rel: u32,
}

#[derive(Debug, Clone)]
pub(crate) enum Test {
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
    Text(TextMatcher),
    Within(Rect),
    /// A spatial relation to the anchors a slot resolved to (`:near`, `:below`, …).
    Spatial(usize),
    Not(Vec<Chain>),
    Has(Vec<HasStep>),
    /// The element is in the set a slot resolved to (`:closest`).
    InSet(usize),
    Compare(Comparison),
    /// `:nth-child` and friends.
    NthChild(Box<NthTest>),
    /// Inside (or is) a window whose title contains the text. `memo` caches the answer per element.
    InWindow {
        title: TextMatcher,
        memo: u32,
    },
    VisibleIn(Rect),
}

/// A compiled `:nth-child(An+B [of S])` / `:nth-last-child(...)`.
#[derive(Debug, Clone)]
pub(crate) struct NthTest {
    pub a: i64,
    pub b: i64,
    /// Count from the last sibling.
    pub last: bool,
    pub of: Option<NthOf>,
}

#[derive(Debug, Clone)]
pub(crate) struct NthOf {
    pub chains: Vec<Chain>,
    /// Memo table: does the element match `chains`?
    pub memo_match: u32,
    /// Count table: matching siblings before (or after, for `last`) the element, plus one.
    pub memo_count: u32,
}

impl NthTest {
    pub(crate) fn matches_position(&self, position: i64) -> bool {
        let d = position - self.b;
        if self.a == 0 {
            d == 0
        } else {
            d % self.a == 0 && d / self.a >= 0
        }
    }
}

impl Test {
    /// Evaluation cost divided by the chance of rejecting an element: tests that are cheap and
    /// usually fail run first.
    fn rank(&self) -> u32 {
        match self {
            Test::Is(_) => 0,
            Test::Id(_) => 2,
            Test::Focused => 3,
            Test::Enabled(false) => 4,
            Test::Selected => 5,
            Test::Label(_) => 6,
            Test::Attr(_, Some(m)) if m.is_exact() => 7,
            Test::HasAction(_) => 10,
            Test::Within(_) => 11,
            Test::Attr(_, Some(m)) if m.regex.is_some() => 30,
            Test::Attr(..) => 14,
            Test::Text(_) => 16,
            Test::Actionable => 18,
            Test::Visible => 19,
            Test::Enabled(true) => 20,
            Test::Spatial(_) => 40,
            Test::Not(_) => 60,
            Test::Has(_) => 80,
            Test::InSet(_) => 8,
            Test::Compare(_) => 9,
            Test::VisibleIn(_) => 12,
            Test::NthChild(n) if n.of.is_none() => 9,
            Test::NthChild(_) => 50,
            Test::InWindow { .. } => 35,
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
    /// `n` flag: regular expressions run on the normalised text.
    pub normalize: bool,
    pub text: TextMatcher,
    pub regex: Option<regex_lite::Regex>,
    /// Substrings every match of `regex` contains, checked first (see `literal.rs`).
    pub prefilter: Vec<TextMatcher>,
}

impl Matcher {
    fn new(m: &AttrMatcher) -> Self {
        let ci = m.case_insensitive || m.op == AttrOp::IContains;
        let regex = (m.op == AttrOp::Regex).then(|| {
            let pattern = if m.case_insensitive { format!("(?i){}", m.value) } else { m.value.clone() };
            // Patterns from the parser were validated there. For hand-built ASTs an invalid
            // pattern becomes one that matches nothing.
            regex_lite::Regex::new(&pattern)
                .unwrap_or_else(|_| regex_lite::Regex::new(r"[^\s\S]").expect("static pattern"))
        });
        let prefilter = match &regex {
            Some(_) => required_literals(&m.value, m.case_insensitive)
                .map(|(lits, ci)| lits.iter().map(|l| TextMatcher::new(l, ci, false)).collect())
                .unwrap_or_default(),
            None => Vec::new(),
        };
        Self {
            op: m.op,
            normalize: m.normalize,
            text: TextMatcher::new(&m.value, ci, m.normalize),
            regex,
            prefilter,
        }
    }

    /// `=` without case folding: selective, and indexable.
    pub(crate) fn is_exact(&self) -> bool {
        self.op == AttrOp::Eq && !self.text.folds()
    }

    #[inline]
    pub(crate) fn matches(&self, actual: Option<&str>) -> bool {
        let Some(s) = actual else { return self.op == AttrOp::Ne };
        match self.op {
            AttrOp::Regex if self.normalize => {
                with_normalized(s, |h| self.regex.as_ref().is_some_and(|r| r.is_match(h)))
            }
            AttrOp::Regex => {
                self.prefilter.iter().all(|l| l.contained_in(s))
                    && self.regex.as_ref().is_some_and(|r| r.is_match(s))
            }
            AttrOp::Eq => self.text.eq(s),
            AttrOp::Ne => !self.text.eq(s),
            AttrOp::Contains | AttrOp::IContains => self.text.contained_in(s),
            AttrOp::Prefix => self.text.prefix_of(s),
            AttrOp::Suffix => self.text.suffix_of(s),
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
    /// The frames of every element matching any of `chains`, organised for `query`.
    Anchors { chains: Vec<Chain>, query: AnchorQuery },
    /// For every element matching `source`, its nearest ancestor-or-self matching `target`.
    /// `memo` marks elements whose upward search is done.
    Closest { source: Chain, target: Vec<Chain>, memo: u32 },
}

/// What a set of anchors will be asked, which decides how it is organised.
#[derive(Debug, Clone, Copy)]
pub(crate) enum AnchorQuery {
    Near(f64),
    Direction(Direction),
}

/// The default `:near` distance, in points.
pub(crate) const DEFAULT_NEAR: f64 = 50.0;

impl Program {
    pub(crate) fn compile(list: &SelectorList) -> Program {
        let mut c = Compiler::default();
        let chains = c.list(list);
        Program { chains, slots: c.slots, memos: c.memos, looks_down: c.looks_down }
    }
}

#[derive(Default)]
struct Compiler {
    slots: Vec<SlotDef>,
    memos: u32,
    looks_down: bool,
}

impl Compiler {
    fn memo(&mut self) -> u32 {
        self.memos += 1;
        self.memos - 1
    }

    fn list(&mut self, list: &SelectorList) -> Vec<Chain> {
        list.selectors.iter().map(|s| self.complex(s)).collect()
    }

    fn complex(&mut self, sel: &ComplexSelector) -> Chain {
        // Left to right, so that a positional pseudo-class can capture the selector up to itself.
        let mut done: Vec<(Combinator, Compound)> = Vec::new();
        let items = std::iter::once((Combinator::Descendant, &sel.first))
            .chain(sel.rest.iter().map(|(c, s)| (*c, s)));
        for (comb, compound) in items {
            let (mut compiled, positional, closest) = self.compound(compound);
            if let Some(nth) = positional {
                let mut prefix = done.clone();
                prefix.push((comb, compiled.clone()));
                let chain = self.chain_from(prefix);
                self.slots.push(SlotDef::Positional { chain, nth });
                compiled.tests.insert(0, Test::Is(self.slots.len() - 1));
            }
            if let Some(target) = closest {
                // Everything so far describes the elements `:closest` starts from; the compound
                // that continues the chain is "one of their nearest `target` ancestors".
                let mut prefix = std::mem::take(&mut done);
                prefix.push((comb, compiled));
                let source = self.chain_from(prefix);
                let memo = self.memo();
                self.slots.push(SlotDef::Closest { source, target, memo });
                self.looks_down = true;
                compiled = Compound { role: None, tests: vec![Test::InSet(self.slots.len() - 1)] };
            }
            done.push((comb, compiled));
        }
        self.chain_from(done)
    }

    /// Turn `[(comb_left_of_c0, c0), (comb_left_of_c1, c1), ...]` into a subject-first chain.
    fn chain_from(&mut self, mut compounds: Vec<(Combinator, Compound)>) -> Chain {
        let (mut comb, subject) = compounds.pop().expect("a complex selector has at least one compound");
        let mut left = Vec::with_capacity(compounds.len());
        while let Some((next_comb, compound)) = compounds.pop() {
            let memo =
                matches!(comb, Combinator::Descendant | Combinator::SubsequentSibling).then(|| self.memo());
            left.push(Link { comb, compound, memo });
            comb = next_comb;
        }
        Chain { subject, left }
    }

    /// Compile a `:has` argument: `[comb0] c1 comb1 c2 … ck` becomes
    /// `comb0 c1:has(comb1 c2:has(… ck))`.
    fn relative(&mut self, rel: &RelativeSelector) -> HasStep {
        let sel = &rel.selector;
        let mut items: Vec<(Combinator, &CompoundSelector)> =
            vec![(rel.combinator.unwrap_or(Combinator::Descendant), &sel.first)];
        items.extend(sel.rest.iter().map(|(c, s)| (*c, s)));
        let mut inner: Option<HasStep> = None;
        while let Some((comb, compound)) = items.pop() {
            let (mut compiled, _, _) = self.compound(compound);
            if let Some(step) = inner.take() {
                compiled.tests.push(Test::Has(vec![step]));
            }
            inner =
                Some(HasStep { comb, compound: compiled, memo_match: self.memo(), memo_rel: self.memo() });
        }
        inner.expect("a relative selector has at least one compound")
    }

    /// Compile one compound: its tests, its positional pseudo-class and its `:closest` target.
    fn compound(&mut self, c: &CompoundSelector) -> (Compound, Option<Nth>, Option<Vec<Chain>>) {
        let role = c.role.as_ref().and_then(RoleSelector::canonical).map(RoleAtom::new);
        let mut tests = Vec::with_capacity(c.parts.len());
        let mut positional = None;
        let mut closest = None;
        for part in &c.parts {
            let test = match &part.kind {
                PartKind::Compare(cmp) => Test::Compare(cmp.clone()),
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
                    Pseudo::Has(rels) => {
                        self.looks_down = true;
                        Test::Has(rels.iter().map(|r| self.relative(r)).collect())
                    }
                    Pseudo::Not(list) => Test::Not(self.list(list)),
                    Pseudo::Text(t) => Test::Text(TextMatcher::new(t, true, false)),
                    Pseudo::Near { anchor, distance } => {
                        let chain = self.complex(anchor);
                        let distance = distance.unwrap_or(DEFAULT_NEAR);
                        let query = AnchorQuery::Near(distance);
                        self.slots.push(SlotDef::Anchors { chains: vec![chain], query });
                        Test::Spatial(self.slots.len() - 1)
                    }
                    Pseudo::Below(l) | Pseudo::Above(l) | Pseudo::LeftOf(l) | Pseudo::RightOf(l) => {
                        let chains = self.list(l);
                        let dir = match p {
                            Pseudo::Below(_) => Direction::Below,
                            Pseudo::Above(_) => Direction::Above,
                            Pseudo::LeftOf(_) => Direction::LeftOf,
                            _ => Direction::RightOf,
                        };
                        self.slots.push(SlotDef::Anchors { chains, query: AnchorQuery::Direction(dir) });
                        Test::Spatial(self.slots.len() - 1)
                    }
                    Pseudo::Within { x, y, width, height } => {
                        Test::Within(Rect::new(*x, *y, *width, *height))
                    }
                    Pseudo::VisibleIn { x, y, width, height } => {
                        Test::VisibleIn(Rect::new(*x, *y, *width, *height))
                    }
                    Pseudo::TextNormalized(t) => Test::Text(TextMatcher::new(t, true, true)),
                    Pseudo::InWindow(t) => {
                        Test::InWindow { title: TextMatcher::new(t, true, false), memo: self.memo() }
                    }
                    Pseudo::FirstChild => nth_test(0, 1, false, None),
                    Pseudo::LastChild => nth_test(0, 1, true, None),
                    Pseudo::OnlyChild => {
                        tests.push(nth_test(0, 1, false, None));
                        nth_test(0, 1, true, None)
                    }
                    Pseudo::NthChild(n) | Pseudo::NthLastChild(n) => {
                        let last = matches!(p, Pseudo::NthLastChild(_));
                        let of = n.of.as_ref().map(|list| NthOf {
                            chains: self.list(list),
                            memo_match: self.memo(),
                            memo_count: self.memo(),
                        });
                        nth_test(n.a, n.b, last, of)
                    }
                    Pseudo::Closest(list) => {
                        closest = Some(self.list(list));
                        continue;
                    }
                },
            };
            tests.push(test);
        }
        tests.sort_by_key(Test::rank);
        (Compound { role, tests }, positional, closest)
    }
}

fn nth_test(a: i64, b: i64, last: bool, of: Option<NthOf>) -> Test {
    Test::NthChild(Box::new(NthTest { a, b, last, of }))
}

/// Re-exported for the index, which narrows candidates by exact text.
pub(crate) fn exact_text(m: &Matcher) -> Option<&str> {
    (m.op == AttrOp::Eq).then(|| m.text.raw())
}

/// Whether a case-insensitive `=` can use the (ASCII-lowercased) token index.
pub(crate) fn foldable_text(m: &Matcher) -> Option<&str> {
    (m.op == AttrOp::Eq && m.text.folds() && m.text.is_ascii() && !m.text.normalizes()).then(|| m.text.raw())
}
