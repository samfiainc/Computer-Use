//! The matcher. Selectors are matched right to left: the subject compound is tested against a
//! candidate element first, and only then are ancestors and siblings consulted.
//!
//! Matching is generic over a [`Nav`] — "how do I get from an element to its parent and
//! siblings" — with two implementations: [`Walk`], which keeps the ancestor stack of a
//! depth-first traversal, and [`Index`](crate::Index), which has parent links precomputed.

use cu_core::{Element, Rect};

use crate::ast::Combinator;
use crate::path::{ElementPath, Match};
use crate::program::{Chain, Compound, Direction, Program, SlotDef, Test};
use crate::roles;

/// Navigation around a cursor.
pub(crate) trait Nav<'t>: Sized {
    type Cur: Copy;
    fn el(&self, c: Self::Cur) -> &'t Element;
    fn parent(&self, c: Self::Cur) -> Option<Self::Cur>;
    fn prev(&self, c: Self::Cur) -> Option<Self::Cur>;
    fn next(&self, c: Self::Cur) -> Option<Self::Cur>;
    /// Call `f` for each strict descendant of `c` in document order until it returns true.
    /// The navigator handed to `f` is the one the cursor is valid for.
    fn any_descendant(&self, c: Self::Cur, f: &mut dyn FnMut(&Self, Self::Cur) -> bool) -> bool;
    /// The same, for direct children only.
    fn any_child(&self, c: Self::Cur, f: &mut dyn FnMut(&Self, Self::Cur) -> bool) -> bool;
    fn path(&self, c: Self::Cur) -> ElementPath;
}

/// A visitor over the elements of a [`Source`]; returning true stops the scan.
pub(crate) type Visit<'a, 't, N> = dyn FnMut(&N, <N as Nav<'t>>::Cur) -> bool + 'a;

/// Something a compiled selector can be run against.
pub(crate) trait Source<'t> {
    type N: Nav<'t>;
    /// Call `f`, in document order, with every element matching any of `chains`, until it
    /// returns true.
    fn scan(&self, chains: &[Chain], bound: &[Slot<'t>], f: &mut Visit<'_, 't, Self::N>);
    /// Run `f` on the element at `path`, if there is one.
    fn at(&self, path: &[usize], f: &mut Visit<'_, 't, Self::N>) -> Option<bool>;
}

/// The value a [`SlotDef`] resolved to for one evaluation.
pub(crate) enum Slot<'t> {
    Element(Option<&'t Element>),
    Anchors(Vec<(&'t Element, Rect)>),
}

#[derive(Clone, Copy)]
pub(crate) struct Ctx<'a, 't> {
    bound: &'a [Slot<'t>],
    scope: Option<&'t Element>,
}

impl<'a, 't> Ctx<'a, 't> {
    pub(crate) fn new(bound: &'a [Slot<'t>]) -> Self {
        Self { bound, scope: None }
    }
}

#[inline]
pub(crate) fn chain_matches<'t, N: Nav<'t>>(nav: &N, chain: &Chain, cur: N::Cur, ctx: Ctx<'_, 't>) -> bool {
    compound_matches(nav, &chain.subject, cur, ctx)
        && left_matches(nav, &chain.left, cur, ctx) == Outcome::Matched
}

/// The result of matching the part of a chain to the left of some element. The failures say
/// how much of the remaining search is futile, which keeps chains of descendant combinators
/// from backtracking exponentially (the scheme browsers use for CSS).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Matched,
    /// This candidate failed; an earlier sibling or a higher ancestor may still work.
    Retry,
    /// Failed in a way no sibling of the candidate can fix; a higher ancestor may still work.
    RetryAbove,
    /// Failed in a way no candidate further left or further up can fix.
    GiveUp,
}

fn left_matches<'t, N: Nav<'t>>(
    nav: &N,
    left: &[(Combinator, Compound)],
    cur: N::Cur,
    ctx: Ctx<'_, 't>,
) -> Outcome {
    let Some(((combinator, compound), rest)) = left.split_first() else { return Outcome::Matched };
    let sideways = matches!(combinator, Combinator::NextSibling | Combinator::SubsequentSibling);
    let step = |c: N::Cur| if sideways { nav.prev(c) } else { nav.parent(c) };
    let mut at = step(cur);
    loop {
        let Some(candidate) = at else {
            // Ran out of siblings: only elements with other siblings can help. Ran out of
            // ancestors: every remaining candidate has a subset of them, so nothing can.
            return if sideways { Outcome::RetryAbove } else { Outcome::GiveUp };
        };
        let outcome = if compound_matches(nav, compound, candidate, ctx) {
            left_matches(nav, rest, candidate, ctx)
        } else {
            Outcome::Retry
        };
        match (outcome, combinator) {
            (Outcome::Matched | Outcome::GiveUp, _) | (_, Combinator::NextSibling) => return outcome,
            // There is exactly one parent; siblings of `cur` share it.
            (_, Combinator::Child) => return Outcome::RetryAbove,
            // Earlier siblings have the same ancestors as this one.
            (Outcome::RetryAbove, Combinator::SubsequentSibling) => return outcome,
            (_, Combinator::SubsequentSibling | Combinator::Descendant) => {}
        }
        at = step(candidate);
    }
}

#[inline]
fn compound_matches<'t, N: Nav<'t>>(nav: &N, compound: &Compound, cur: N::Cur, ctx: Ctx<'_, 't>) -> bool {
    let el = nav.el(cur);
    if let Some(role) = &compound.role {
        if !roles::matches(&el.role, role) {
            return false;
        }
    }
    compound.tests.iter().all(|t| test_matches(nav, t, cur, el, ctx))
}

/// Whether the element has a frame with positive area.
#[inline]
pub(crate) fn visible_frame(el: &Element) -> Option<Rect> {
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
        Test::Scope => ctx.scope.is_some_and(|s| std::ptr::eq(s, el)),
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
        Test::Near(slot, max) => {
            let (Some(frame), Some(Slot::Anchors(anchors))) = (visible_frame(el), ctx.bound.get(*slot))
            else {
                return false;
            };
            anchors.iter().any(|(a, r)| !std::ptr::eq(*a, el) && gap(&frame, r) <= *max)
        }
        Test::Direction(slot, dir) => {
            let (Some(frame), Some(Slot::Anchors(anchors))) = (visible_frame(el), ctx.bound.get(*slot))
            else {
                return false;
            };
            anchors.iter().any(|(a, r)| !std::ptr::eq(*a, el) && is_direction(&frame, r, *dir))
        }
        Test::Not(chains) => !chains.iter().any(|c| chain_matches(nav, c, cur, ctx)),
        Test::Has(rels) => {
            let inner = Ctx { scope: Some(el), ..ctx };
            rels.iter().any(|(leading, chain)| match leading {
                // `:has(> x)`: only the children can be the subject.
                Combinator::Child if chain.left.len() == 1 => {
                    nav.any_child(cur, &mut |n, d| chain_matches(n, chain, d, inner))
                }
                Combinator::Descendant | Combinator::Child => {
                    nav.any_descendant(cur, &mut |n, d| chain_matches(n, chain, d, inner))
                }
                Combinator::NextSibling | Combinator::SubsequentSibling => {
                    // The subject may be a following sibling or anything inside one.
                    let mut at = nav.next(cur);
                    while let Some(sibling) = at {
                        if chain_matches(nav, chain, sibling, inner)
                            || nav.any_descendant(sibling, &mut |n, d| chain_matches(n, chain, d, inner))
                        {
                            return true;
                        }
                        at = nav.next(sibling);
                    }
                    false
                }
            })
        }
    }
}

/// Slack, in points, allowed when deciding that one frame lies wholly on one side of another.
const EDGE_TOLERANCE: f64 = 1.0;

/// The distance between the closest edges of two rectangles (0 when they touch or overlap).
pub(crate) fn gap(a: &Rect, b: &Rect) -> f64 {
    let dx = (b.x - a.right()).max(a.x - b.right()).max(0.0);
    let dy = (b.y - a.bottom()).max(a.y - b.bottom()).max(0.0);
    dx.hypot(dy)
}

/// Whether `frame` lies in direction `dir` from `anchor` *and* lines up with it: something
/// "below" the anchor must share some horizontal extent with it, something "right of" it some
/// vertical extent.
pub(crate) fn is_direction(frame: &Rect, anchor: &Rect, dir: Direction) -> bool {
    let overlap_x = frame.x < anchor.right() && anchor.x < frame.right();
    let overlap_y = frame.y < anchor.bottom() && anchor.y < frame.bottom();
    match dir {
        Direction::Below => overlap_x && frame.y >= anchor.bottom() - EDGE_TOLERANCE,
        Direction::Above => overlap_x && frame.bottom() <= anchor.y + EDGE_TOLERANCE,
        Direction::RightOf => overlap_y && frame.x >= anchor.right() - EDGE_TOLERANCE,
        Direction::LeftOf => overlap_y && frame.right() <= anchor.x + EDGE_TOLERANCE,
    }
}

/// Resolve every slot of `program` against `src`.
pub(crate) fn bind<'t, S: Source<'t>>(src: &S, program: &Program) -> Vec<Slot<'t>> {
    let mut bound: Vec<Slot<'t>> = Vec::with_capacity(program.slots.len());
    for def in &program.slots {
        let slot = match def {
            SlotDef::Positional { chain, nth } => {
                let chains = std::slice::from_ref(chain);
                let mut found = None;
                if let Ok(target) = usize::try_from(nth.0) {
                    let mut seen = 0;
                    src.scan(chains, &bound, &mut |n, c| {
                        if seen == target {
                            found = Some(n.el(c));
                        }
                        seen += 1;
                        found.is_some()
                    });
                } else {
                    let mut all = Vec::new();
                    src.scan(chains, &bound, &mut |n, c| {
                        all.push(n.el(c));
                        false
                    });
                    let from_end = usize::try_from(nth.0.unsigned_abs()).unwrap_or(usize::MAX);
                    found = all.len().checked_sub(from_end).map(|i| all[i]);
                }
                Slot::Element(found)
            }
            SlotDef::Anchors(chains) => {
                let mut anchors = Vec::new();
                src.scan(chains, &bound, &mut |n, c| {
                    let el = n.el(c);
                    if let Some(frame) = visible_frame(el) {
                        anchors.push((el, frame));
                    }
                    false
                });
                Slot::Anchors(anchors)
            }
        };
        bound.push(slot);
    }
    bound
}

/// Run `program` over `src`, calling `f` with each match in document order until it returns true.
pub(crate) fn run<'t, S: Source<'t>>(src: &S, program: &Program, f: &mut dyn FnMut(Match<'t>) -> bool) {
    let bound = bind(src, program);
    src.scan(&program.chains, &bound, &mut |n, c| f(Match { element: n.el(c), path: n.path(c) }));
}

/// Like [`run`], without building paths.
pub(crate) fn run_elements<'t, S: Source<'t>>(
    src: &S,
    program: &Program,
    f: &mut dyn FnMut(&'t Element) -> bool,
) {
    let bound = bind(src, program);
    src.scan(&program.chains, &bound, &mut |n, c| f(n.el(c)));
}

/// Whether the element at `path` matches `program`. `None` if the path does not exist.
pub(crate) fn test_path<'t, S: Source<'t>>(src: &S, program: &Program, path: &[usize]) -> Option<bool> {
    let bound = bind(src, program);
    let ctx = Ctx::new(&bound);
    src.at(path, &mut |n, c| program.chains.iter().any(|chain| chain_matches(n, chain, c, ctx)))
}

// ---------------------------------------------------------------------------------------------
// Unindexed evaluation: a depth-first walk that carries its ancestor stack.
// ---------------------------------------------------------------------------------------------

/// A plain tree, queried by walking it.
pub(crate) struct Walk<'t>(pub &'t Element);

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

    /// Visit the strict descendants of `cur`, keeping the stack in step.
    fn descend(&mut self, cur: WalkCur<'t>, f: &mut dyn FnMut(&Self, WalkCur<'t>) -> bool) -> bool {
        if cur.el.children.is_empty() {
            return false;
        }
        self.stack.push((cur.el, cur.idx));
        for (i, el) in cur.el.children.iter().enumerate() {
            let child = WalkCur { el, depth: cur.depth + 1, idx: i as u32 };
            if f(self, child) || self.descend(child, f) {
                self.stack.pop();
                return true;
            }
        }
        self.stack.pop();
        false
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

    fn any_descendant(&self, c: WalkCur<'t>, f: &mut dyn FnMut(&Self, WalkCur<'t>) -> bool) -> bool {
        if c.el.children.is_empty() {
            return false;
        }
        // Descending needs a stack of its own; the ancestors above `c` are shared.
        let mut below = WalkNav { stack: self.stack[..c.depth as usize].to_vec() };
        below.descend(c, f)
    }

    fn any_child(&self, c: WalkCur<'t>, f: &mut dyn FnMut(&Self, WalkCur<'t>) -> bool) -> bool {
        if c.el.children.is_empty() {
            return false;
        }
        let mut below = WalkNav { stack: self.stack[..c.depth as usize].to_vec() };
        below.stack.push((c.el, c.idx));
        let children = c.el.children.iter().enumerate();
        children.into_iter().any(|(i, el)| f(&below, WalkCur { el, depth: c.depth + 1, idx: i as u32 }))
    }

    fn path(&self, c: WalkCur<'t>) -> ElementPath {
        if c.depth == 0 {
            return ElementPath::root();
        }
        let mut path: Vec<usize> = self.stack[1..c.depth as usize].iter().map(|&(_, i)| i as usize).collect();
        path.push(c.idx as usize);
        ElementPath(path)
    }
}

impl<'t> Source<'t> for Walk<'t> {
    type N = WalkNav<'t>;

    fn scan(&self, chains: &[Chain], bound: &[Slot<'t>], f: &mut Visit<'_, 't, WalkNav<'t>>) {
        let ctx = Ctx::new(bound);
        let mut nav = WalkNav { stack: Vec::with_capacity(32) };
        let root = WalkCur { el: self.0, depth: 0, idx: 0 };
        let mut visit = |n: &WalkNav<'t>, c: WalkCur<'t>| {
            chains.iter().any(|chain| chain_matches(n, chain, c, ctx)) && f(n, c)
        };
        if !visit(&nav, root) {
            nav.descend(root, &mut visit);
        }
    }

    fn at(&self, path: &[usize], f: &mut Visit<'_, 't, WalkNav<'t>>) -> Option<bool> {
        let mut nav = WalkNav { stack: Vec::with_capacity(path.len()) };
        let mut cur = WalkCur { el: self.0, depth: 0, idx: 0 };
        for &i in path {
            let el = cur.el.children.get(i)?;
            nav.stack.push((cur.el, cur.idx));
            cur = WalkCur { el, depth: cur.depth + 1, idx: u32::try_from(i).ok()? };
        }
        Some(f(&nav, cur))
    }
}
