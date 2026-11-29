//! A prebuilt index over one tree, for running many queries against the same snapshot.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::OnceLock;

use cu_core::Element;

use crate::ast::{Attr, Combinator};
use crate::eval::{addr, chain_matches, compound_matches, Ctx, Hit, Memo, Nav, Source, Visit};
use crate::path::{AsRoot, ElementPath};
use crate::program::{exact_text, foldable_text, Chain, Compound, HasStep, Test};
use crate::roles;
use crate::text::{for_each_token, MAX_INDEXED_LEN};

const NONE: u32 = u32::MAX;

/// The Fx hash function (as used by rustc): much cheaper than SipHash for the short strings
/// hashed here. Not collision-resistant, which is acceptable for a per-snapshot lookup table.
#[derive(Default, Clone, Copy)]
pub(crate) struct FxHasher(u64);

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add(u64::from_le_bytes(chunk.try_into().expect("8-byte chunk")));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut buf = [0u8; 8];
            buf[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(buf));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add(i as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// A flattened, cross-referenced view of a tree.
///
/// Building one is a single pass that records each element's parent, siblings and subtree
/// extent (a few nanoseconds per element). Lookup tables — by role, subrole, identifier and by
/// each word of the text attributes — are built lazily, the first time a query can use them,
/// so an index used only for structural queries never pays for tokenizing text.
///
/// Afterwards selectors whose subject (or an ancestor compound) names a role, an identifier or
/// an exact label only look at the elements that can possibly match, instead of walking
/// everything. Build it once per accessibility snapshot and run every query for that snapshot
/// through it; [`Index::update`] reuses one index's allocations for the next snapshot.
///
/// The index borrows the tree, so results are ordinary `&Element` references into it.
pub struct Index<'t> {
    /// Elements in document (depth-first, pre-order) order; the position is the node id.
    pub(crate) nodes: Vec<&'t Element>,
    parent: Vec<u32>,
    /// One past the last descendant: the subtree of `n` is `n..end[n]`.
    end: Vec<u32>,
    prev: Vec<u32>,
    child_idx: Vec<u32>,
    /// Whether queries may build and use lookup tables. Off for the throwaway index a single
    /// query builds over a plain tree, where one pass of matching is cheaper than hashing.
    lookups: bool,
    /// Node ids per distinct role string, each ascending.
    roles: OnceLock<Vec<(&'t str, Vec<u32>)>>,
    tables: OnceLock<Tables<'t>>,
    /// Node ids per lowercased word of title / description / value / identifier.
    tokens: OnceLock<FxMap<Box<str>, Vec<u32>>>,
}

/// Lookup tables by exact attribute value, built on first use.
#[derive(Default)]
struct Tables<'t> {
    /// Node ids per subrole (most elements have none).
    subroles: Vec<(&'t str, Vec<u32>)>,
    ids: FxMap<&'t str, Vec<u32>>,
}

impl std::fmt::Debug for Index<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Index")
            .field("elements", &self.nodes.len())
            .field("roles_built", &self.roles.get().is_some())
            .field("tables_built", &self.tables.get().is_some())
            .field("tokens_built", &self.tokens.get().is_some())
            .finish()
    }
}

/// The elements a compound could possibly match.
pub(crate) enum Candidates<'a> {
    All,
    Some(&'a [u32]),
    Merged(Vec<u32>),
}

impl Candidates<'_> {
    fn len(&self, all: usize) -> usize {
        match self {
            Candidates::All => all,
            Candidates::Some(l) => l.len(),
            Candidates::Merged(l) => l.len(),
        }
    }

    pub(crate) fn as_slice(&self) -> Option<&[u32]> {
        match self {
            Candidates::All => None,
            Candidates::Some(l) => Some(l),
            Candidates::Merged(l) => Some(l),
        }
    }
}

/// The distinct indexed words of an element's text attributes.
fn words_of(el: &Element, scratch: &mut String) -> Vec<Box<str>> {
    let mut out: Vec<Box<str>> = Vec::new();
    for text in [&el.title, &el.description, &el.value, &el.identifier].into_iter().flatten() {
        if text.len() <= MAX_INDEXED_LEN {
            for_each_token(text, scratch, |t| out.push(t.into()));
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Move the elements in `changed` from the word lists of their old text to those of their new
/// text, keeping every list sorted.
fn patch_tokens(words: &mut FxMap<Box<str>, Vec<u32>>, changed: &[u32], old: &[&Element], new: &[&Element]) {
    let mut scratch = String::new();
    for &i in changed {
        let before = words_of(old[i as usize], &mut scratch);
        let after = words_of(new[i as usize], &mut scratch);
        for w in before.iter().filter(|w| after.binary_search(w).is_err()) {
            if let Some(list) = words.get_mut(w) {
                if let Ok(at) = list.binary_search(&i) {
                    list.remove(at);
                }
                if list.is_empty() {
                    words.remove(w);
                }
            }
        }
        for w in after.into_iter().filter(|w| before.binary_search(w).is_err()) {
            let list = words.entry(w).or_default();
            if let Err(at) = list.binary_search(&i) {
                list.insert(at, i);
            }
        }
    }
}

impl<'t> Index<'t> {
    /// Index `tree` (an [`Element`] or a [`cu_core::Tree`]).
    pub fn new(tree: &'t (impl AsRoot + ?Sized)) -> Self {
        let mut index = Index {
            nodes: Vec::new(),
            parent: Vec::new(),
            end: Vec::new(),
            prev: Vec::new(),
            child_idx: Vec::new(),
            lookups: true,
            roles: OnceLock::new(),
            tables: OnceLock::new(),
            tokens: OnceLock::new(),
        };
        index.build(tree.as_root());
        index
    }

    /// Structure only, for one query: candidates are never looked up in tables.
    pub(crate) fn structural(root: &'t Element) -> Self {
        let mut index = Index::new(root);
        index.lookups = false;
        index
    }

    /// Index a new snapshot of the same UI, reusing whatever still applies.
    ///
    /// Equivalent to [`Index::new`], but cheaper when snapshots arrive in a stream (polling an
    /// application's tree). The structure is rebuilt (a few nanoseconds per element) and
    /// compared with the previous one. When the shape is unchanged — the common case between
    /// two polls — the lookup tables already built are carried over: role and identifier
    /// tables are re-pointed at the new strings, and the word index is patched for just the
    /// elements whose text changed. When the shape changed, tables are rebuilt lazily as usual.
    pub fn update<'n>(self, tree: &'n (impl AsRoot + ?Sized)) -> Index<'n> {
        let Index {
            nodes: old_nodes,
            parent: old_parent,
            mut end,
            mut prev,
            mut child_idx,
            lookups,
            roles,
            tables,
            tokens,
        } = self;
        end.clear();
        prev.clear();
        child_idx.clear();
        let mut index = Index {
            nodes: Vec::with_capacity(old_nodes.len()),
            parent: Vec::with_capacity(old_nodes.len()),
            end,
            prev,
            child_idx,
            lookups,
            roles: OnceLock::new(),
            tables: OnceLock::new(),
            tokens: OnceLock::new(),
        };
        index.build(tree.as_root());
        if index.parent != old_parent {
            return index; // a different shape: node ids moved, so nothing carries over
        }
        // Same shape: node `i` is the same position in both trees. Find what changed.
        let mut role_changed = false;
        let mut attrs_changed = false;
        let mut text_changed: Vec<u32> = Vec::new();
        for (i, (old, new)) in old_nodes.iter().zip(&index.nodes).enumerate() {
            role_changed |= old.role != new.role;
            attrs_changed |= old.subrole != new.subrole || old.identifier != new.identifier;
            if old.title != new.title
                || old.description != new.description
                || old.value != new.value
                || old.identifier != new.identifier
            {
                text_changed.push(i as u32);
            }
        }
        let nodes = &index.nodes;
        if let (false, Some(roles)) = (role_changed, roles.into_inner()) {
            let rekeyed =
                roles.into_iter().map(|(_, list)| (nodes[list[0] as usize].role.as_str(), list)).collect();
            let _ = index.roles.set(rekeyed);
        }
        if let (false, Some(t)) = (attrs_changed, tables.into_inner()) {
            let subroles = t
                .subroles
                .into_iter()
                .filter_map(|(_, list)| Some((nodes[list[0] as usize].subrole.as_deref()?, list)))
                .collect();
            let ids = t
                .ids
                .into_values()
                .filter_map(|list| Some((nodes[list[0] as usize].identifier.as_deref()?, list)))
                .collect();
            let _ = index.tables.set(Tables { subroles, ids });
        }
        if let Some(mut words) = tokens.into_inner() {
            if text_changed.len() <= nodes.len() / 8 {
                patch_tokens(&mut words, &text_changed, &old_nodes, nodes);
                let _ = index.tokens.set(words);
            }
        }
        index
    }

    fn build(&mut self, root: &'t Element) {
        struct Open<'t> {
            node: u32,
            children: std::slice::Iter<'t, Element>,
            last_child: u32,
            count: u32,
        }
        let mut stack: Vec<Open<'t>> = Vec::with_capacity(32);
        self.add(root, NONE, NONE, 0);
        stack.push(Open { node: 0, children: root.children.iter(), last_child: NONE, count: 0 });
        while let Some(open) = stack.last_mut() {
            let Some(child) = open.children.next() else {
                self.end[open.node as usize] = self.nodes.len() as u32;
                stack.pop();
                continue;
            };
            let id = self.nodes.len() as u32;
            let (parent, prev, idx) = (open.node, open.last_child, open.count);
            open.last_child = id;
            open.count += 1;
            self.add(child, parent, prev, idx);
            if !child.children.is_empty() {
                stack.push(Open { node: id, children: child.children.iter(), last_child: NONE, count: 0 });
            }
        }
    }

    #[inline]
    fn add(&mut self, el: &'t Element, parent: u32, prev: u32, child_idx: u32) {
        let id = self.nodes.len() as u32;
        self.nodes.push(el);
        self.parent.push(parent);
        self.prev.push(prev);
        self.child_idx.push(child_idx);
        self.end.push(id + 1);
    }

    fn role_lists(&self) -> &[(&'t str, Vec<u32>)] {
        self.roles.get_or_init(|| {
            let mut roles: Vec<(&'t str, Vec<u32>)> = Vec::new();
            let mut slots: FxMap<&'t str, usize> = FxMap::default();
            // Consecutive elements often share a role string; skip the hash for those.
            let mut last: Option<(&'t str, usize)> = None;
            for (id, el) in self.nodes.iter().enumerate() {
                let role = el.role.as_str();
                let slot = match last {
                    Some((r, slot)) if r == role => slot,
                    _ => *slots.entry(role).or_insert_with(|| {
                        roles.push((role, Vec::new()));
                        roles.len() - 1
                    }),
                };
                last = Some((role, slot));
                roles[slot].1.push(id as u32);
            }
            roles
        })
    }

    fn tables(&self) -> &Tables<'t> {
        self.tables.get_or_init(|| {
            let mut t = Tables::default();
            for (id, el) in self.nodes.iter().enumerate() {
                let id = id as u32;
                if let Some(subrole) = el.subrole.as_deref() {
                    // Few distinct subroles exist, so a linear search beats hashing.
                    match t.subroles.iter_mut().find(|(s, _)| *s == subrole) {
                        Some((_, list)) => list.push(id),
                        None => t.subroles.push((subrole, vec![id])),
                    }
                }
                if let Some(identifier) = el.identifier.as_deref() {
                    t.ids.entry(identifier).or_default().push(id);
                }
            }
            t
        })
    }

    /// Node ids per lowercased word of each element's title, description, value and identifier.
    pub(crate) fn tokens(&self) -> &FxMap<Box<str>, Vec<u32>> {
        self.tokens.get_or_init(|| {
            let mut tokens: FxMap<Box<str>, Vec<u32>> = FxMap::default();
            let mut scratch = String::new();
            for (id, el) in self.nodes.iter().enumerate() {
                let id = id as u32;
                for text in [&el.title, &el.description, &el.value, &el.identifier].into_iter().flatten() {
                    if text.len() > MAX_INDEXED_LEN {
                        continue;
                    }
                    for_each_token(text, &mut scratch, |token| match tokens.get_mut(token) {
                        // Ids arrive in ascending order, so a repeat for this element is last.
                        Some(list) => {
                            if list.last() != Some(&id) {
                                list.push(id);
                            }
                        }
                        None => {
                            tokens.insert(token.into(), vec![id]);
                        }
                    });
                }
            }
            tokens
        })
    }

    /// Number of elements in the tree.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Always false: a tree has at least its root.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The root element.
    pub fn root(&self) -> &'t Element {
        self.nodes[0]
    }

    /// The element at `path`, if it exists.
    pub fn get(&self, path: &ElementPath) -> Option<&'t Element> {
        self.node_at(path.indices()).map(|n| self.nodes[n as usize])
    }

    /// The path of the parent of the element at `path`.
    pub fn parent_of(&self, path: &ElementPath) -> Option<ElementPath> {
        let node = self.node_at(path.indices())?;
        self.parent_node(node).map(|p| self.path_of(p))
    }

    /// Iterate over every element with its path, in document order.
    pub fn iter(&self) -> impl Iterator<Item = (&'t Element, ElementPath)> + '_ {
        (0..self.nodes.len() as u32).map(|n| (self.nodes[n as usize], self.path_of(n)))
    }

    pub(crate) fn node_at(&self, path: &[usize]) -> Option<u32> {
        let mut node = 0u32;
        for &i in path {
            // Children are short slices of a real element: index them directly.
            let el = self.nodes[node as usize];
            if i >= el.children.len() {
                return None;
            }
            let mut child = node + 1;
            for _ in 0..i {
                child = self.end[child as usize];
            }
            node = child;
        }
        Some(node)
    }

    pub(crate) fn path_of(&self, mut node: u32) -> ElementPath {
        let mut path = Vec::new();
        while self.parent[node as usize] != NONE {
            path.push(self.child_idx[node as usize] as usize);
            node = self.parent[node as usize];
        }
        path.reverse();
        ElementPath(path)
    }

    pub(crate) fn parent_node(&self, node: u32) -> Option<u32> {
        Some(self.parent[node as usize]).filter(|&p| p != NONE)
    }

    /// One past the last node of `node`'s subtree.
    pub(crate) fn subtree_end(&self, node: u32) -> u32 {
        self.end[node as usize]
    }

    /// Node ids of the elements with this exact identifier.
    pub(crate) fn with_identifier(&self, id: &str) -> &[u32] {
        self.tables().ids.get(id).map_or(&[][..], Vec::as_slice)
    }

    /// Node ids of the elements whose role matches a canonical role name.
    pub(crate) fn with_role(&self, canonical: &str) -> Candidates<'_> {
        let mut lists =
            self.role_lists().iter().filter(|(role, _)| roles::matches(role, canonical)).map(|(_, l)| l);
        match (lists.next(), lists.next()) {
            (None, _) => Candidates::Some(&[]),
            (Some(only), None) => Candidates::Some(only),
            (Some(a), Some(b)) => {
                let mut merged: Vec<u32> = a.iter().chain(b).chain(lists.flatten()).copied().collect();
                merged.sort_unstable();
                Candidates::Merged(merged)
            }
        }
    }

    /// Node ids of the elements whose subrole matches a canonical name (`closebutton`).
    pub(crate) fn with_subrole<'a>(&'a self, canonical: &'a str) -> impl Iterator<Item = u32> + 'a {
        self.tables()
            .subroles
            .iter()
            .filter(move |(s, _)| roles::matches(s, canonical))
            .flat_map(|(_, l)| l.iter().copied())
    }

    /// The smallest token list that every element equal to `value` must be on.
    fn with_text(&self, value: &str, scratch: &mut String) -> Option<&[u32]> {
        if value.len() > MAX_INDEXED_LEN {
            return None;
        }
        let tokens = self.tokens();
        let mut best: Option<&[u32]> = None;
        let mut missing = false;
        for_each_token(value, scratch, |token| match tokens.get(token) {
            Some(list) if best.map_or(true, |b| list.len() < b.len()) => best = Some(list),
            Some(_) => {}
            None => missing = true,
        });
        if missing {
            Some(&[])
        } else {
            best
        }
    }

    /// Pick the narrowest precomputed list that is guaranteed to contain every match of
    /// `compound`.
    pub(crate) fn candidates(&self, compound: &Compound) -> Candidates<'_> {
        if !self.lookups {
            return Candidates::All;
        }
        let mut scratch = String::new();
        let mut best: Option<&[u32]> = None;
        fn consider<'a>(list: &'a [u32], best: &mut Option<&'a [u32]>) {
            if best.map_or(true, |b| list.len() < b.len()) {
                *best = Some(list);
            }
        }
        for test in &compound.tests {
            match test {
                Test::Id(id) => {
                    consider(self.tables().ids.get(&**id).map_or(&[][..], Vec::as_slice), &mut best)
                }
                Test::Label(label) => {
                    if let Some(list) = self.with_text(label, &mut scratch) {
                        consider(list, &mut best);
                    }
                }
                Test::Attr(attr, Some(m)) => {
                    if let Some(value) = exact_text(m).filter(|_| m.is_exact()) {
                        match attr {
                            Attr::Subrole => {
                                let list = self
                                    .tables()
                                    .subroles
                                    .iter()
                                    .find(|(s, _)| *s == value)
                                    .map(|(_, l)| l.as_slice());
                                consider(list.unwrap_or(&[]), &mut best)
                            }
                            Attr::Identifier => consider(
                                self.tables().ids.get(value).map_or(&[][..], Vec::as_slice),
                                &mut best,
                            ),
                            Attr::Title | Attr::Value | Attr::Description | Attr::Label => {
                                if let Some(list) = self.with_text(value, &mut scratch) {
                                    consider(list, &mut best);
                                }
                            }
                            Attr::Role => {}
                        }
                    } else if let Some(value) = foldable_text(m) {
                        if matches!(
                            attr,
                            Attr::Title | Attr::Value | Attr::Description | Attr::Label | Attr::Identifier
                        ) {
                            if let Some(list) = self.with_text(value, &mut scratch) {
                                consider(list, &mut best);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        match (&compound.role, best) {
            (Some(role), Some(list)) => match self.with_role(&role.canonical) {
                Candidates::Some(by_role) if by_role.len() < list.len() => Candidates::Some(by_role),
                _ => Candidates::Some(list),
            },
            (Some(role), None) => self.with_role(&role.canonical),
            (None, Some(list)) => Candidates::Some(list),
            (None, None) => Candidates::All,
        }
    }

    /// Ranges of node ids (half-open, ascending, disjoint) that must contain every match of
    /// `chain`, derived from a compound further left whose candidates are few: the subject of
    /// `#toolbar button` lies inside some `#toolbar`.
    fn narrowing(&self, chain: &Chain, ctx: Ctx<'_, 't>, subject_len: usize) -> Option<Vec<(u32, u32)>> {
        let mut best: Option<(Candidates<'_>, &Compound)> = None;
        for link in &chain.left {
            // Every link that descends puts everything to its right inside its element (sibling
            // links keep elements under the same parent, so they do not break this).
            if !matches!(link.comb, Combinator::Descendant | Combinator::Child) {
                continue;
            }
            let c = self.candidates(&link.compound);
            if matches!(c, Candidates::All) {
                continue;
            }
            if best.as_ref().map_or(true, |(b, _)| c.len(0) < b.len(0)) {
                best = Some((c, &link.compound));
            }
        }
        let (list, compound) = best?;
        let list = list.as_slice()?;
        // Worth it only when far fewer anchors than subject candidates.
        if list.len().saturating_mul(8) > subject_len {
            return None;
        }
        let mut ranges: Vec<(u32, u32)> = Vec::with_capacity(list.len());
        for &a in list {
            if ranges.last().is_some_and(|&(_, end)| a < end) {
                continue; // inside the previous range already
            }
            if compound_matches(self, compound, a, ctx) && self.end[a as usize] > a + 1 {
                ranges.push((a + 1, self.end[a as usize]));
            }
        }
        Some(ranges)
    }

    fn scan_chain(&self, chain: &Chain, ctx: Ctx<'_, 't>, from: u32, f: &mut dyn FnMut(u32) -> bool) -> bool {
        let mut check = |n: u32| n >= from && chain_matches(self, chain, n, ctx) && f(n);
        let subject = self.candidates(&chain.subject);
        let subject_len = subject.len(self.nodes.len());
        if !chain.left.is_empty() && subject_len > 64 {
            if let Some(ranges) = self.narrowing(chain, ctx, subject_len) {
                return match subject.as_slice() {
                    Some(list) => ranges.iter().any(|&(lo, hi)| {
                        let start = list.partition_point(|&n| n < lo.max(from));
                        list[start..].iter().take_while(|&&n| n < hi).any(|&n| check(n))
                    }),
                    None => ranges.iter().any(|&(lo, hi)| (lo.max(from)..hi).any(&mut check)),
                };
            }
        }
        match subject {
            Candidates::All => (from..self.nodes.len() as u32).any(check),
            Candidates::Some(list) => list[list.partition_point(|&n| n < from)..].iter().any(|&n| check(n)),
            Candidates::Merged(list) => list[list.partition_point(|&n| n < from)..].iter().any(|&n| check(n)),
        }
    }

    /// Scan for matches with node ids of at least `from`.
    pub(crate) fn scan_from(&self, chains: &[Chain], ctx: Ctx<'_, 't>, from: u32, f: &mut Visit<'_, 't>) {
        if let [chain] = chains {
            self.scan_chain(chain, ctx, from, &mut |n| f(&IndexHit { index: self, node: n }));
            return;
        }
        // Several alternatives: gather, then restore document order and drop duplicates.
        let mut hits = Vec::new();
        for chain in chains {
            self.scan_chain(chain, ctx, from, &mut |n| {
                hits.push(n);
                false
            });
        }
        hits.sort_unstable();
        hits.dedup();
        for n in hits {
            if f(&IndexHit { index: self, node: n }) {
                return;
            }
        }
    }

    /// Does `step.compound` match node `n`? Memoized per run.
    #[inline]
    fn step_matches(&self, step: &HasStep, n: u32, ctx: Ctx<'_, 't>) -> bool {
        let cell = &ctx.memo.table(step.memo_match)[n as usize];
        match cell.get() {
            1 => false,
            2 => true,
            _ => {
                let m = compound_matches(self, &step.compound, n, ctx);
                cell.set(1 + u8::from(m));
                m
            }
        }
    }

    /// `:has` with memo tables. Every element's answer is computed at most once per step and
    /// run, and the descendant scan labels everything it passes, so a whole query costs
    /// O(elements) per step however the candidates are ordered.
    fn has_memo(&self, step: &HasStep, c: u32, ctx: Ctx<'_, 't>) -> bool {
        let rel = ctx.memo.table(step.memo_rel);
        let known = |n: u32| match rel[n as usize].get() {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        };
        let set = |n: u32, v: bool| rel[n as usize].set(1 + u8::from(v));
        if let Some(v) = known(c) {
            return v;
        }
        let result = match step.comb {
            Combinator::Child => {
                let end = self.end[c as usize];
                let mut child = c + 1;
                let mut found = false;
                while child < end {
                    if self.step_matches(step, child, ctx) {
                        found = true;
                        break;
                    }
                    child = self.end[child as usize];
                }
                found
            }
            Combinator::NextSibling => self.next(c).is_some_and(|n| self.step_matches(step, n, ctx)),
            Combinator::SubsequentSibling => {
                // has_later(x) = matches(next(x)) || has_later(next(x)).
                let mut x = c;
                let mut passed = 0u32;
                let found = loop {
                    let Some(n) = self.next(x) else { break false };
                    if self.step_matches(step, n, ctx) {
                        break true;
                    }
                    if let Some(v) = known(n) {
                        break v;
                    }
                    x = n;
                    passed += 1;
                };
                // Every sibling passed on the way has the same answer.
                let mut x = c;
                for _ in 0..passed {
                    x = self.next(x).expect("walked before");
                    set(x, found);
                }
                found
            }
            Combinator::Descendant => {
                let end = self.end[c as usize];
                let mut p = c + 1;
                let mut witness = None;
                while p < end {
                    match known(p) {
                        // A match somewhere strictly inside `p`.
                        Some(true) => {
                            witness = Some(p);
                            break;
                        }
                        Some(false) => {
                            if self.step_matches(step, p, ctx) {
                                witness = Some(p);
                                break;
                            }
                            p = self.end[p as usize];
                        }
                        None => {
                            if self.step_matches(step, p, ctx) {
                                witness = Some(p);
                                break;
                            }
                            p += 1;
                        }
                    }
                }
                // Label what was scanned: an element scanned before the witness contains a
                // match exactly when it is an ancestor of the witness.
                let stop = witness.unwrap_or(end);
                let mut q = c + 1;
                while q < stop {
                    match known(q) {
                        Some(_) => q = self.end[q as usize].max(q + 1),
                        None => {
                            set(q, witness.is_some_and(|w| self.end[q as usize] > w));
                            q += 1;
                        }
                    }
                }
                witness.is_some()
            }
        };
        set(c, result);
        result
    }
}

impl<'t> Nav<'t> for Index<'t> {
    type Cur = u32;

    #[inline]
    fn el(&self, c: u32) -> &'t Element {
        self.nodes[c as usize]
    }

    #[inline]
    fn parent(&self, c: u32) -> Option<u32> {
        self.parent_node(c)
    }

    #[inline]
    fn prev(&self, c: u32) -> Option<u32> {
        Some(self.prev[c as usize]).filter(|&p| p != NONE)
    }

    #[inline]
    fn next(&self, c: u32) -> Option<u32> {
        let parent = self.parent_node(c)?;
        let after = self.end[c as usize];
        (after < self.end[parent as usize]).then_some(after)
    }

    #[inline]
    fn id(&self, c: u32) -> Option<u32> {
        Some(c)
    }

    fn has(&self, step: &HasStep, c: u32, ctx: Ctx<'_, 't>) -> bool {
        self.has_memo(step, c, ctx)
    }

    #[inline]
    fn position(&self, c: u32) -> (u32, u32) {
        match self.parent_node(c) {
            Some(p) => (self.child_idx[c as usize], self.nodes[p as usize].children.len() as u32),
            None => (0, 1),
        }
    }

    fn path(&self, c: u32) -> ElementPath {
        self.path_of(c)
    }
}

struct IndexHit<'a, 't> {
    index: &'a Index<'t>,
    node: u32,
}

impl<'t> Hit<'t> for IndexHit<'_, 't> {
    fn element(&self) -> &'t Element {
        self.index.nodes[self.node as usize]
    }

    fn node(&self) -> Option<u32> {
        Some(self.node)
    }

    fn path(&self) -> ElementPath {
        self.index.path_of(self.node)
    }
}

impl<'t> Source<'t> for Index<'t> {
    fn memo(&self, memos: u32) -> Memo {
        Memo::new(memos, self.nodes.len())
    }

    fn scan(&self, chains: &[Chain], ctx: Ctx<'_, 't>, f: &mut Visit<'_, 't>) {
        self.scan_from(chains, ctx, 0, f);
    }

    fn test_at(&self, path: &[usize], chains: &[Chain], ctx: Ctx<'_, 't>) -> Option<bool> {
        self.node_at(path).map(|n| chains.iter().any(|chain| chain_matches(self, chain, n, ctx)))
    }

    fn closest(&self, source: &Chain, target: &[Chain], memo: u32, ctx: Ctx<'_, 't>) -> Vec<usize> {
        // Each element's upward search runs once: a search reaching an element some earlier
        // search passed through stops there, since it would find the same ancestor.
        let done = ctx.memo.table(memo);
        let mut out = Vec::new();
        self.scan_chain(source, ctx, 0, &mut |d| {
            let mut at = Some(d);
            while let Some(n) = at {
                let cell = &done[n as usize];
                if cell.get() != 0 {
                    break;
                }
                cell.set(1);
                if target.iter().any(|t| chain_matches(self, t, n, ctx)) {
                    out.push(addr(self.nodes[n as usize]));
                    break;
                }
                at = self.parent_node(n);
            }
            false
        });
        out.sort_unstable();
        out.dedup();
        out
    }
}
