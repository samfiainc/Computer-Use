//! The matcher. Selectors are matched right to left: the subject compound is tested against a
//! candidate element first, and only then are ancestors and siblings consulted.
//!
//! Matching is generic over a [`Nav`] — "how do I get from an element to its parent and
//! siblings" — with two implementations: [`WalkNav`], which keeps the ancestor stack of a
//! depth-first traversal, and [`Index`](crate::Index), which has parent links precomputed and
//! dense node ids.
//!
//! # Hostile inputs
//!
//! Nothing here recurses over the depth of the tree: traversal keeps an explicit stack, and the
//! search along a chain of combinators keeps one frame per *compound*, not per element. Recursion
//! depth is bounded by the selector's nesting, which the parser limits.
//!
//! Every test is a pure function of the element it is applied to (compilation rewrites `:has`
//! so that no test depends on where the search came from), so a run can memoize per element:
//!
//! * a `:has` step remembers, per element, whether the compound matched and whether the step
//!   holds, filling whole subtrees per scan — every element is examined O(1) times per step;
//! * the search along a descendant or subsequent-sibling link remembers its outcome per start
//!   element once a run has done more than a few walks' worth of steps, which keeps
//!   `slider button` on a million-deep chain linear instead of quadratic.
//!
//! Memo tables need dense node ids, which only the index has. A plain walk counts its steps
//! instead and, when they exceed a budget proportional to the elements visited, builds an index
//! and finishes the scan through it.

use std::cell::{Cell, OnceCell};

use cu_core::Element;

use crate::ast::Combinator;
use crate::index::Index;
use crate::path::ElementPath;
use crate::program::{Chain, Compound, HasStep, Link, NthOf, NthTest, Program, SlotDef, Test};
use crate::roles;
use crate::spatial::Anchors;
use crate::text::TextMatcher;

/// Navigation around a cursor.
pub(crate) trait Nav<'t>: Sized {
    type Cur: Copy;
    fn el(&self, c: Self::Cur) -> &'t Element;
    fn parent(&self, c: Self::Cur) -> Option<Self::Cur>;
    fn prev(&self, c: Self::Cur) -> Option<Self::Cur>;
    fn next(&self, c: Self::Cur) -> Option<Self::Cur>;
    /// A dense id for memo tables, if this navigator has them.
    fn id(&self, c: Self::Cur) -> Option<u32>;
    /// Whether `c` satisfies a `:has` step.
    fn has(&self, step: &HasStep, c: Self::Cur, ctx: Ctx<'_, 't>) -> bool;
    /// `c`'s index among its siblings and the number of siblings (including `c`). The root is
    /// the only child of nothing: `(0, 1)`.
    fn position(&self, c: Self::Cur) -> (u32, u32);
    fn path(&self, c: Self::Cur) -> ElementPath;
}

/// One element found by a scan. Building the path is deferred until a caller wants it.
pub(crate) trait Hit<'t> {
    fn element(&self) -> &'t Element;
    fn path(&self) -> ElementPath;
    /// The node id, when the source is an index.
    fn node(&self) -> Option<u32> {
        None
    }
}

/// A visitor over scan results; returning true stops the scan.
pub(crate) type Visit<'a, 't> = dyn FnMut(&dyn Hit<'t>) -> bool + 'a;

/// Something a compiled selector can be run against.
pub(crate) trait Source<'t> {
    /// Fresh memo state for one run of a program with `memos` tables.
    fn memo(&self, memos: u32) -> Memo;
    /// Call `f`, in document order, with every element matching any of `chains`, until it
    /// returns true.
    fn scan(&self, chains: &[Chain], ctx: Ctx<'_, 't>, f: &mut Visit<'_, 't>);
    /// Whether the element at `path` matches any of `chains`; `None` if there is no such element.
    fn test_at(&self, path: &[usize], chains: &[Chain], ctx: Ctx<'_, 't>) -> Option<bool>;
    /// For every element matching `source`, its nearest ancestor-or-self matching `target`, as
    /// sorted, deduplicated element addresses. `memo` is a memo table the search may use.
    fn closest(&self, source: &Chain, target: &[Chain], memo: u32, ctx: Ctx<'_, 't>) -> Vec<usize>;
}

/// The value a [`SlotDef`] resolved to for one evaluation.
pub(crate) enum Slot<'t> {
    Element(Option<&'t Element>),
    Anchors(Anchors<'t>),
    /// Element addresses, sorted.
    Set(Vec<usize>),
}

/// An element's address, for set membership.
#[inline]
pub(crate) fn addr(el: &Element) -> usize {
    el as *const Element as usize
}

/// One memo table: a byte per element, 0 meaning "not computed yet".
type Table = OnceCell<Box<[Cell<u8>]>>;
/// One counting table: a count per element, stored plus one (0 meaning "not computed yet").
type CountTable = OnceCell<Box<[Cell<u32>]>>;

/// Per-run memo tables and work accounting.
pub(crate) struct Memo {
    tables: Box<[Table]>,
    /// Counting tables (`:nth-child(... of S)`), same numbering as `tables`.
    counts: Box<[CountTable]>,
    /// Elements in the source; 0 when it has no dense ids (no tables then).
    size: usize,
    /// Steps taken walking up or sideways along chains.
    steps: Cell<u64>,
    /// Chain-search memo tables are used once `steps` exceeds this.
    limit: u64,
}

thread_local! {
    static THRESHOLD_OVERRIDE: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Testing hook: on the calling thread, switch chain memoization on (and make plain walks fall
/// back to an index) after `steps` search steps instead of the size-proportional defaults.
/// `None` restores the defaults. Results never depend on this; only the work done does, so
/// differential tests use it to exercise every evaluation path on small trees.
#[doc(hidden)]
pub fn set_memo_threshold_for_tests(steps: Option<u64>) {
    THRESHOLD_OVERRIDE.with(|t| t.set(steps));
}

fn threshold_override() -> Option<u64> {
    THRESHOLD_OVERRIDE.try_with(Cell::get).ok().flatten()
}

impl Memo {
    pub(crate) fn new(memos: u32, size: usize) -> Self {
        Self {
            tables: (0..memos).map(|_| OnceCell::new()).collect(),
            counts: (0..memos).map(|_| OnceCell::new()).collect(),
            size,
            steps: Cell::new(0),
            limit: threshold_override().unwrap_or(4 * size as u64 + 4096),
        }
    }

    /// The memo table `slot`, allocated on first use. Only valid when `size > 0`.
    #[inline]
    pub(crate) fn table(&self, slot: u32) -> &[Cell<u8>] {
        self.tables[slot as usize].get_or_init(|| vec![Cell::new(0u8); self.size].into_boxed_slice())
    }

    /// The counting table `slot`, allocated on first use. Only valid when `size > 0`.
    #[inline]
    pub(crate) fn counts(&self, slot: u32) -> &[Cell<u32>] {
        self.counts[slot as usize].get_or_init(|| vec![Cell::new(0u32); self.size].into_boxed_slice())
    }

    #[inline]
    pub(crate) fn steps(&self) -> u64 {
        self.steps.get()
    }

    #[inline]
    pub(crate) fn step(&self) {
        self.steps.set(self.steps.get() + 1);
    }

    #[inline]
    fn chain_tables(&self) -> bool {
        self.size > 0 && self.steps.get() > self.limit
    }

    pub(crate) fn memos(&self) -> u32 {
        self.tables.len() as u32
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Ctx<'a, 't> {
    pub(crate) bound: &'a [Slot<'t>],
    pub(crate) memo: &'a Memo,
}

#[inline]
pub(crate) fn chain_matches<'t, N: Nav<'t>>(nav: &N, chain: &Chain, cur: N::Cur, ctx: Ctx<'_, 't>) -> bool {
    if !compound_matches(nav, &chain.subject, cur, ctx) {
        return false;
    }
    // Child and next-sibling links have exactly one candidate each: follow them directly. Only
    // the first link that searches (descendant, subsequent sibling) needs the general machinery.
    let mut at = cur;
    for (k, link) in chain.left.iter().enumerate() {
        match link.comb {
            Combinator::Child | Combinator::NextSibling => {
                let Some(next) = link_step(nav, link.comb, at) else { return false };
                if !compound_matches(nav, &link.compound, next, ctx) {
                    return false;
                }
                at = next;
            }
            Combinator::Descendant | Combinator::SubsequentSibling => {
                return left_matches(nav, &chain.left[k..], at, ctx) == Outcome::Matched;
            }
        }
    }
    true
}

/// The result of matching the part of a chain to the left of some element. The failures say
/// how much of the remaining search is futile, which keeps chains of descendant combinators
/// from backtracking exponentially (the scheme browsers use for CSS).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Outcome {
    Matched = 1,
    /// This candidate failed; an earlier sibling or a higher ancestor may still work.
    Retry = 2,
    /// Failed in a way no sibling of the candidate can fix; a higher ancestor may still work.
    RetryAbove = 3,
    /// Failed in a way no candidate further left or further up can fix.
    GiveUp = 4,
}

impl Outcome {
    fn from_memo(v: u8) -> Option<Outcome> {
        Some(match v {
            1 => Outcome::Matched,
            2 => Outcome::Retry,
            3 => Outcome::RetryAbove,
            4 => Outcome::GiveUp,
            _ => return None,
        })
    }
}

/// What to do after examining one candidate along a link.
enum Decision {
    Return(Outcome),
    Continue,
}

#[inline]
fn decide(outcome: Outcome, comb: Combinator) -> Decision {
    match (outcome, comb) {
        (Outcome::Matched | Outcome::GiveUp, _) | (_, Combinator::NextSibling) => Decision::Return(outcome),
        // There is exactly one parent; siblings of the start share it.
        (_, Combinator::Child) => Decision::Return(Outcome::RetryAbove),
        // Earlier siblings have the same ancestors as this one.
        (Outcome::RetryAbove, Combinator::SubsequentSibling) => Decision::Return(outcome),
        (_, Combinator::SubsequentSibling | Combinator::Descendant) => Decision::Continue,
    }
}

/// The search along one link: `S(level, start)` is being computed, `at` is the candidate under
/// examination and `steps` counts how far past the first candidate the search has moved.
#[derive(Clone, Copy)]
struct Frame<C> {
    start: C,
    at: Option<C>,
    steps: u32,
}

/// A stack that keeps its first few entries inline.
struct Frames<C: Copy> {
    inline: [Option<Frame<C>>; 8],
    len: usize,
    spill: Vec<Frame<C>>,
}

impl<C: Copy> Frames<C> {
    fn new() -> Self {
        Self { inline: [None; 8], len: 0, spill: Vec::new() }
    }

    fn push(&mut self, f: Frame<C>) {
        if self.len < 8 {
            self.inline[self.len] = Some(f);
        } else {
            self.spill.push(f);
        }
        self.len += 1;
    }

    fn pop(&mut self) -> Option<Frame<C>> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        if self.len < 8 {
            self.inline[self.len].take()
        } else {
            self.spill.pop()
        }
    }

    fn top(&mut self) -> &mut Frame<C> {
        let i = self.len - 1;
        if i < 8 {
            self.inline[i].as_mut().expect("frames below len are set")
        } else {
            &mut self.spill[i - 8]
        }
    }
}

#[inline]
fn link_step<'t, N: Nav<'t>>(nav: &N, comb: Combinator, c: N::Cur) -> Option<N::Cur> {
    match comb {
        Combinator::NextSibling | Combinator::SubsequentSibling => nav.prev(c),
        Combinator::Descendant | Combinator::Child => nav.parent(c),
    }
}

/// The memo cell for searching link `link` from `c`, when chain memoization is active.
#[inline]
fn link_cell<'a, 't, N: Nav<'t>>(nav: &N, link: &Link, c: N::Cur, memo: &'a Memo) -> Option<&'a Cell<u8>> {
    let slot = link.memo?;
    if !memo.chain_tables() {
        return None;
    }
    let id = nav.id(c)?;
    memo.table(slot).get(id as usize)
}

/// Match the links of a chain to the left of `cur`. Iterative: one frame per link, never one
/// per element.
fn left_matches<'t, N: Nav<'t>>(nav: &N, left: &[Link], cur: N::Cur, ctx: Ctx<'_, 't>) -> Outcome {
    enum State {
        Examine,
        Decide(Outcome),
        Finish(Outcome),
    }
    let memo = ctx.memo;
    if let Some(o) = link_cell(nav, &left[0], cur, memo).and_then(|c| Outcome::from_memo(c.get())) {
        return o;
    }
    let mut frames: Frames<N::Cur> = Frames::new();
    frames.push(Frame { start: cur, at: link_step(nav, left[0].comb, cur), steps: 0 });
    let mut state = State::Examine;
    loop {
        let level = frames.len - 1;
        let link = &left[level];
        state = match state {
            State::Examine => {
                let frame = *frames.top();
                match frame.at {
                    None => State::Finish(match link.comb {
                        Combinator::NextSibling | Combinator::SubsequentSibling => Outcome::RetryAbove,
                        Combinator::Descendant | Combinator::Child => Outcome::GiveUp,
                    }),
                    Some(at) if compound_matches(nav, &link.compound, at, ctx) => match left.get(level + 1) {
                        None => State::Decide(Outcome::Matched),
                        Some(up) => match link_cell(nav, up, at, memo)
                            .and_then(|c| Outcome::from_memo(c.get()))
                        {
                            Some(o) => State::Decide(o),
                            None => {
                                frames.push(Frame { start: at, at: link_step(nav, up.comb, at), steps: 0 });
                                State::Examine
                            }
                        },
                    },
                    Some(_) => State::Decide(Outcome::Retry),
                }
            }
            State::Decide(outcome) => match decide(outcome, link.comb) {
                Decision::Return(o) => State::Finish(o),
                Decision::Continue => {
                    let frame = frames.top();
                    let at = frame.at.expect("a decision follows an examined candidate");
                    // Searching on from `at` is exactly the search that starts at `at`.
                    match link_cell(nav, link, at, memo).and_then(|c| Outcome::from_memo(c.get())) {
                        Some(o) => State::Finish(o),
                        None => {
                            memo.step();
                            frame.steps += 1;
                            frame.at = link_step(nav, link.comb, at);
                            State::Examine
                        }
                    }
                }
            },
            State::Finish(outcome) => {
                let frame = frames.pop().expect("a frame is being finished");
                if link_cell(nav, link, frame.start, memo).is_some() {
                    // Every element the search passed through on the way has the same outcome.
                    let mut x = Some(frame.start);
                    for _ in 0..=frame.steps {
                        let Some(c) = x else { break };
                        if let Some(cell) = link_cell(nav, link, c, memo) {
                            cell.set(outcome as u8);
                        }
                        x = link_step(nav, link.comb, c);
                    }
                }
                if frames.len == 0 {
                    return outcome;
                }
                State::Decide(outcome)
            }
        };
    }
}

#[inline]
pub(crate) fn compound_matches<'t, N: Nav<'t>>(
    nav: &N,
    compound: &Compound,
    cur: N::Cur,
    ctx: Ctx<'_, 't>,
) -> bool {
    let el = nav.el(cur);
    if let Some(role) = &compound.role {
        if !role.matches(&el.role) {
            return false;
        }
    }
    compound.tests.iter().all(|t| test_matches(nav, t, cur, el, ctx))
}

/// Whether the element has a frame with positive area.
#[inline]
pub(crate) fn visible_frame(el: &Element) -> Option<cu_core::Rect> {
    el.frame.filter(|f| f.width > 0.0 && f.height > 0.0)
}

fn test_matches<'t, N: Nav<'t>>(
    nav: &N,
    test: &Test,
    cur: N::Cur,
    el: &'t Element,
    ctx: Ctx<'_, 't>,
) -> bool {
    match test {
        Test::Is(slot) => {
            matches!(ctx.bound.get(*slot), Some(Slot::Element(Some(e))) if std::ptr::eq(*e, el))
        }
        Test::Enabled(want) => el.enabled == *want,
        Test::Focused => el.focused,
        Test::Selected => el.selected,
        Test::Visible => visible_frame(el).is_some(),
        Test::Actionable => el.enabled && !el.actions.is_empty(),
        Test::HasAction(action) => el.actions.iter().any(|a| roles::matches(a, action)),
        Test::Id(id) => el.identifier.as_deref() == Some(&**id),
        Test::Label(label) => el.label() == Some(&**label),
        Test::Attr(attr, None) => attr.get(el).is_some_and(|s| !s.is_empty()),
        Test::Attr(attr, Some(m)) => m.matches(attr.get(el)),
        Test::Text(needle) => {
            [&el.title, &el.value, &el.description].into_iter().flatten().any(|s| needle.contained_in(s))
        }
        Test::Within(rect) => visible_frame(el).is_some_and(|f| rect.contains_rect(&f)),
        Test::Spatial(slot) => match (visible_frame(el), ctx.bound.get(*slot)) {
            (Some(frame), Some(Slot::Anchors(anchors))) => anchors.test(el, &frame),
            _ => false,
        },
        Test::Not(chains) => !chains.iter().any(|c| chain_matches(nav, c, cur, ctx)),
        Test::Has(steps) => steps.iter().any(|s| nav.has(s, cur, ctx)),
        Test::InSet(slot) => match ctx.bound.get(*slot) {
            Some(Slot::Set(set)) => set.binary_search(&addr(el)).is_ok(),
            _ => false,
        },
        Test::Compare(cmp) => cmp.matches(el),
        Test::VisibleIn(rect) => visible_frame(el).is_some_and(|f| f.intersection(rect).is_some()),
        Test::NthChild(t) => nth_child(nav, t, cur, ctx),
        Test::InWindow { title, memo } => in_window(nav, title, *memo, cur, ctx),
    }
}

/// Memo cell of table `slot` for `c`, when the navigator has ids.
#[inline]
fn cell<'a, 't, N: Nav<'t>>(nav: &N, slot: u32, c: N::Cur, memo: &'a Memo) -> Option<&'a Cell<u8>> {
    let id = nav.id(c)?;
    memo.table(slot).get(id as usize)
}

/// Whether `c` matches the `of S` list of an `:nth-child`. Memoized per element.
fn of_matches<'t, N: Nav<'t>>(nav: &N, of: &NthOf, c: N::Cur, ctx: Ctx<'_, 't>) -> bool {
    let cell = cell(nav, of.memo_match, c, ctx.memo);
    if let Some(v) = cell.map(Cell::get).filter(|&v| v != 0) {
        return v == 2;
    }
    let m = of.chains.iter().any(|chain| chain_matches(nav, chain, c, ctx));
    if let Some(cell) = cell {
        cell.set(1 + u8::from(m));
    }
    m
}

fn nth_child<'t, N: Nav<'t>>(nav: &N, t: &NthTest, c: N::Cur, ctx: Ctx<'_, 't>) -> bool {
    let (idx, count) = nav.position(c);
    let Some(of) = &t.of else {
        let position = if t.last { count - idx } else { idx + 1 };
        return t.matches_position(i64::from(position));
    };
    if !of_matches(nav, of, c, ctx) {
        return false;
    }
    // Siblings matching S before `c` (after it, for :nth-last-child).
    let back = |x: N::Cur| if t.last { nav.next(x) } else { nav.prev(x) };
    let forward = |x: N::Cur| if t.last { nav.prev(x) } else { nav.next(x) };
    let before = match nav.id(c) {
        None => {
            let mut n = 0i64;
            let mut at = back(c);
            while let Some(x) = at {
                ctx.memo.step();
                n += i64::from(of_matches(nav, of, x, ctx));
                at = back(x);
            }
            n
        }
        Some(_) => {
            // count(x) = count(back(x)) + matches(back(x)); stored as count + 1.
            let table = ctx.memo.counts(of.memo_count);
            let get = |x: N::Cur| nav.id(x).and_then(|i| table[i as usize].get().checked_sub(1));
            let set = |x: N::Cur, v: u32| {
                if let Some(i) = nav.id(x) {
                    table[i as usize].set(v + 1);
                }
            };
            let (mut y, mut walked) = (c, 0u32);
            let mut count = loop {
                if let Some(v) = get(y) {
                    break v;
                }
                match back(y) {
                    None => break 0,
                    Some(p) => {
                        y = p;
                        walked += 1;
                    }
                }
            };
            set(y, count);
            for _ in 0..walked {
                count += u32::from(of_matches(nav, of, y, ctx));
                y = forward(y).expect("walked back from here");
                set(y, count);
            }
            i64::from(count)
        }
    };
    t.matches_position(before + 1)
}

/// Inside (or is) a window whose title contains `title`. Memoized per element when possible.
fn in_window<'t, N: Nav<'t>>(nav: &N, title: &TextMatcher, slot: u32, c: N::Cur, ctx: Ctx<'_, 't>) -> bool {
    let is_window = |x: N::Cur| {
        let el = nav.el(x);
        roles::matches(&el.role, "window") && el.title.as_deref().is_some_and(|t| title.contained_in(t))
    };
    let known = |x: N::Cur| cell(nav, slot, x, ctx.memo).map(Cell::get).filter(|&v| v != 0).map(|v| v == 2);
    let (mut y, mut walked) = (c, 0u32);
    let found = loop {
        if let Some(v) = known(y) {
            break v;
        }
        if is_window(y) {
            break true;
        }
        match nav.parent(y) {
            None => break false,
            Some(p) => {
                ctx.memo.step();
                y = p;
                walked += 1;
            }
        }
    };
    if nav.id(c).is_some() {
        let mut x = c;
        for _ in 0..=walked {
            if let Some(cell) = cell(nav, slot, x, ctx.memo) {
                cell.set(1 + u8::from(found));
            }
            match nav.parent(x) {
                Some(p) => x = p,
                None => break,
            }
        }
    }
    found
}

/// `:has` without memo tables: look at the related elements directly.
fn has_direct<'t>(nav: &WalkNav<'t>, step: &HasStep, c: WalkCur<'t>, ctx: Ctx<'_, 't>) -> bool {
    let matches = |n: &WalkNav<'t>, x: WalkCur<'t>| compound_matches(n, &step.compound, x, ctx);
    match step.comb {
        Combinator::NextSibling => nav.next(c).is_some_and(|x| matches(nav, x)),
        Combinator::SubsequentSibling => {
            let mut at = nav.next(c);
            while let Some(x) = at {
                if matches(nav, x) {
                    return true;
                }
                at = nav.next(x);
            }
            false
        }
        Combinator::Child | Combinator::Descendant => {
            if c.el.children.is_empty() {
                return false;
            }
            let mut below = WalkNav { stack: nav.stack[..c.depth as usize].to_vec() };
            if step.comb == Combinator::Child {
                below.stack.push((c.el, c.idx));
                return c
                    .el
                    .children
                    .iter()
                    .enumerate()
                    .any(|(i, el)| matches(&below, WalkCur { el, depth: c.depth + 1, idx: i as u32 }));
            }
            below.walk_below(c, &mut |n, x| matches(n, x))
        }
    }
}

/// Resolve every slot of `program` against `src`.
pub(crate) fn bind<'t, S: Source<'t> + ?Sized>(src: &S, program: &Program, memo: &Memo) -> Vec<Slot<'t>> {
    let mut bound: Vec<Slot<'t>> = Vec::with_capacity(program.slots.len());
    for def in &program.slots {
        let ctx = Ctx { bound: &bound, memo };
        let slot = match def {
            SlotDef::Positional { chain, nth } => {
                let chains = std::slice::from_ref(chain);
                let mut found = None;
                if let Ok(target) = usize::try_from(nth.0) {
                    let mut seen = 0;
                    src.scan(chains, ctx, &mut |h| {
                        if seen == target {
                            found = Some(h.element());
                        }
                        seen += 1;
                        found.is_some()
                    });
                } else {
                    let mut all = Vec::new();
                    src.scan(chains, ctx, &mut |h| {
                        all.push(h.element());
                        false
                    });
                    let from_end = usize::try_from(nth.0.unsigned_abs()).unwrap_or(usize::MAX);
                    found = all.len().checked_sub(from_end).map(|i| all[i]);
                }
                Slot::Element(found)
            }
            SlotDef::Anchors { chains, query } => {
                let mut items = Vec::new();
                src.scan(chains, ctx, &mut |h| {
                    let el = h.element();
                    if let Some(frame) = visible_frame(el) {
                        items.push((el, frame));
                    }
                    false
                });
                Slot::Anchors(Anchors::new(items, *query))
            }
            SlotDef::Closest { source, target, memo } => Slot::Set(src.closest(source, target, *memo, ctx)),
        };
        bound.push(slot);
    }
    bound
}

/// Run `program` over `src`, calling `f` with each match in document order until it returns true.
pub(crate) fn run<'t, S: Source<'t> + ?Sized>(src: &S, program: &Program, f: &mut Visit<'_, 't>) {
    let memo = src.memo(program.memos);
    let bound = bind(src, program, &memo);
    src.scan(&program.chains, Ctx { bound: &bound, memo: &memo }, f);
}

/// Whether the element at `path` matches `program`. `None` if the path does not exist.
pub(crate) fn test_path<'t, S: Source<'t> + ?Sized>(
    src: &S,
    program: &Program,
    path: &[usize],
) -> Option<bool> {
    let memo = src.memo(program.memos);
    let bound = bind(src, program, &memo);
    src.test_at(path, &program.chains, Ctx { bound: &bound, memo: &memo })
}

// ---------------------------------------------------------------------------------------------
// Unindexed evaluation: a depth-first walk that carries its ancestor stack.
// ---------------------------------------------------------------------------------------------

/// A plain tree, queried by walking it.
pub(crate) struct Walk<'t> {
    root: &'t Element,
    /// Built if the walk turns out to need memo tables.
    fallback: OnceCell<Index<'t>>,
}

impl<'t> Walk<'t> {
    pub(crate) fn new(root: &'t Element) -> Self {
        Self { root, fallback: OnceCell::new() }
    }
}

/// The ancestors of the walk's current position: `stack[k]` is the ancestor at depth `k` and
/// its index among its siblings.
pub(crate) struct WalkNav<'t> {
    stack: Vec<(&'t Element, u32)>,
}

/// An element at `depth`, the `idx`-th child of `stack[depth - 1]`.
#[derive(Clone, Copy)]
pub(crate) struct WalkCur<'t> {
    el: &'t Element,
    depth: u32,
    idx: u32,
}

impl<'t> WalkNav<'t> {
    fn sibling(&self, c: WalkCur<'t>, idx: usize) -> Option<WalkCur<'t>> {
        let (parent, _) = *self.stack.get((c.depth as usize).checked_sub(1)?)?;
        parent.children.get(idx).map(|el| WalkCur { el, depth: c.depth, idx: idx as u32 })
    }

    /// Visit the strict descendants of `top` in document order until `f` returns true, keeping
    /// the stack in step. Iterative; the stack is restored before returning.
    fn walk_below(&mut self, top: WalkCur<'t>, f: &mut dyn FnMut(&Self, WalkCur<'t>) -> bool) -> bool {
        let Some(first) = top.el.children.first() else { return false };
        let base = top.depth as usize;
        self.stack.truncate(base);
        self.stack.push((top.el, top.idx));
        let mut cur = WalkCur { el: first, depth: top.depth + 1, idx: 0 };
        loop {
            if f(self, cur) {
                self.stack.truncate(base);
                return true;
            }
            if let Some(child) = cur.el.children.first() {
                self.stack.push((cur.el, cur.idx));
                cur = WalkCur { el: child, depth: cur.depth + 1, idx: 0 };
                continue;
            }
            loop {
                let (parent, parent_idx) = *self.stack.last().expect("below the top element");
                let next = cur.idx as usize + 1;
                if let Some(el) = parent.children.get(next) {
                    cur = WalkCur { el, depth: cur.depth, idx: next as u32 };
                    break;
                }
                self.stack.pop();
                if self.stack.len() == base {
                    return false;
                }
                cur = WalkCur { el: parent, depth: cur.depth - 1, idx: parent_idx };
            }
        }
    }
}

impl<'t> Nav<'t> for WalkNav<'t> {
    type Cur = WalkCur<'t>;

    #[inline]
    fn el(&self, c: WalkCur<'t>) -> &'t Element {
        c.el
    }

    #[inline]
    fn parent(&self, c: WalkCur<'t>) -> Option<WalkCur<'t>> {
        let depth = c.depth.checked_sub(1)?;
        let (el, idx) = *self.stack.get(depth as usize)?;
        Some(WalkCur { el, depth, idx })
    }

    #[inline]
    fn prev(&self, c: WalkCur<'t>) -> Option<WalkCur<'t>> {
        self.sibling(c, (c.idx as usize).checked_sub(1)?)
    }

    #[inline]
    fn next(&self, c: WalkCur<'t>) -> Option<WalkCur<'t>> {
        self.sibling(c, c.idx as usize + 1)
    }

    #[inline]
    fn id(&self, _: WalkCur<'t>) -> Option<u32> {
        None
    }

    fn has(&self, step: &HasStep, c: WalkCur<'t>, ctx: Ctx<'_, 't>) -> bool {
        has_direct(self, step, c, ctx)
    }

    #[inline]
    fn position(&self, c: WalkCur<'t>) -> (u32, u32) {
        match (c.depth as usize).checked_sub(1).and_then(|d| self.stack.get(d)) {
            Some((parent, _)) => (c.idx, parent.children.len() as u32),
            None => (0, 1),
        }
    }

    fn path(&self, c: WalkCur<'t>) -> ElementPath {
        if c.depth == 0 {
            return ElementPath::root();
        }
        let mut path = Vec::with_capacity(c.depth as usize);
        path.extend(self.stack[1..c.depth as usize].iter().map(|&(_, i)| i as usize));
        path.push(c.idx as usize);
        ElementPath(path)
    }
}

struct WalkHit<'a, 't> {
    nav: &'a WalkNav<'t>,
    cur: WalkCur<'t>,
}

impl<'t> Hit<'t> for WalkHit<'_, 't> {
    fn element(&self) -> &'t Element {
        self.cur.el
    }

    fn path(&self) -> ElementPath {
        self.nav.path(self.cur)
    }
}

/// Steps a walk may take beyond a constant per visited element before switching to an index.
/// `(per element visited, constant)`.
fn walk_budget() -> (u64, u64) {
    match threshold_override() {
        Some(steps) => (0, steps),
        None => (8, 65_536),
    }
}

impl<'t> Source<'t> for Walk<'t> {
    fn memo(&self, memos: u32) -> Memo {
        Memo::new(memos, 0)
    }

    fn scan(&self, chains: &[Chain], ctx: Ctx<'_, 't>, f: &mut Visit<'_, 't>) {
        let mut nav = WalkNav { stack: Vec::with_capacity(32) };
        let mut cur = WalkCur { el: self.root, depth: 0, idx: 0 };
        let start = ctx.memo.steps();
        let (per_element, base) = walk_budget();
        let mut budget = base;
        let single = if let [chain] = chains { Some(chain) } else { None };
        let mut visited: u32 = 0;
        loop {
            let hit = match single {
                Some(chain) => chain_matches(&nav, chain, cur, ctx),
                None => chains.iter().any(|chain| chain_matches(&nav, chain, cur, ctx)),
            };
            if hit && f(&WalkHit { nav: &nav, cur }) {
                return;
            }
            visited = visited.saturating_add(1);
            budget += per_element;
            if ctx.memo.steps() - start > budget {
                // Long searches along chains: finish through an index, whose memo tables make
                // them linear. Node ids are pre-order positions, so the walk resumes exactly.
                let index = self.fallback.get_or_init(|| Index::structural(self.root));
                let memo = Memo::new(ctx.memo.memos(), index.len());
                index.scan_from(chains, Ctx { bound: ctx.bound, memo: &memo }, visited, f);
                return;
            }
            if let Some(child) = cur.el.children.first() {
                nav.stack.push((cur.el, cur.idx));
                cur = WalkCur { el: child, depth: cur.depth + 1, idx: 0 };
                continue;
            }
            loop {
                let Some(&(parent, parent_idx)) = nav.stack.last() else { return };
                let next = cur.idx as usize + 1;
                if let Some(el) = parent.children.get(next) {
                    cur = WalkCur { el, depth: cur.depth, idx: next as u32 };
                    break;
                }
                nav.stack.pop();
                cur = WalkCur { el: parent, depth: cur.depth - 1, idx: parent_idx };
            }
        }
    }

    fn closest(&self, source: &Chain, target: &[Chain], memo: u32, ctx: Ctx<'_, 't>) -> Vec<usize> {
        let index = self.fallback.get_or_init(|| Index::structural(self.root));
        let tables = Memo::new(ctx.memo.memos(), index.len());
        index.closest(source, target, memo, Ctx { bound: ctx.bound, memo: &tables })
    }

    fn test_at(&self, path: &[usize], chains: &[Chain], ctx: Ctx<'_, 't>) -> Option<bool> {
        let mut nav = WalkNav { stack: Vec::with_capacity(path.len()) };
        let mut cur = WalkCur { el: self.root, depth: 0, idx: 0 };
        for &i in path {
            let el = cur.el.children.get(i)?;
            nav.stack.push((cur.el, cur.idx));
            cur = WalkCur { el, depth: cur.depth + 1, idx: u32::try_from(i).ok()? };
        }
        Some(chains.iter().any(|chain| chain_matches(&nav, chain, cur, ctx)))
    }
}
