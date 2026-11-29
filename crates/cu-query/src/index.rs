//! A prebuilt index over one tree, for running many queries against the same snapshot.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use cu_core::Element;

use crate::ast::{Attr, AttrOp};
use crate::eval::{chain_matches, Ctx, Nav, Slot, Source, Visit};
use crate::path::{AsRoot, ElementPath};
use crate::program::{Chain, Compound, Test};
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
        for chunk in bytes.chunks(8) {
            let mut buf = [0u8; 8];
            buf[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(buf));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// A flattened, cross-referenced view of a tree.
///
/// Building one costs a single pass over the tree (roughly 150–250 ns per element); afterwards
/// selectors whose subject names a role, an identifier or an exact label only look at the
/// elements that can possibly match, instead of walking everything. Build it once per
/// accessibility snapshot and run every query for that snapshot through it.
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
    /// Node ids per distinct role string, each ascending.
    roles: Vec<(&'t str, Vec<u32>)>,
    /// The same for subroles (most elements have none).
    subroles: Vec<(&'t str, Vec<u32>)>,
    ids: FxMap<&'t str, Vec<u32>>,
    /// Node ids per lowercased word of title / description / value / identifier.
    pub(crate) tokens: FxMap<Box<str>, Vec<u32>>,
}

impl std::fmt::Debug for Index<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Index")
            .field("elements", &self.nodes.len())
            .field("roles", &self.roles.len())
            .field("subroles", &self.subroles.len())
            .field("identifiers", &self.ids.len())
            .field("tokens", &self.tokens.len())
            .finish()
    }
}

/// The elements a compound could possibly match.
pub(crate) enum Candidates<'a> {
    All,
    Some(&'a [u32]),
    Merged(Vec<u32>),
}

impl<'t> Index<'t> {
    /// Index `tree` (an [`Element`] or a [`cu_core::Tree`]).
    pub fn new(tree: &'t (impl AsRoot + ?Sized)) -> Self {
        let root = tree.as_root();
        let mut index = Index {
            nodes: Vec::new(),
            parent: Vec::new(),
            end: Vec::new(),
            prev: Vec::new(),
            child_idx: Vec::new(),
            roles: Vec::new(),
            subroles: Vec::new(),
            ids: FxMap::default(),
            tokens: FxMap::default(),
        };
        let mut role_slots: FxMap<&'t str, usize> = FxMap::default();
        let mut scratch = String::new();

        struct Open<'t> {
            node: u32,
            children: std::slice::Iter<'t, Element>,
            last_child: u32,
            count: u32,
        }
        let mut stack: Vec<Open<'t>> = Vec::with_capacity(32);
        index.add(root, NONE, NONE, 0, &mut role_slots, &mut scratch);
        stack.push(Open { node: 0, children: root.children.iter(), last_child: NONE, count: 0 });
        while let Some(open) = stack.last_mut() {
            let Some(child) = open.children.next() else {
                index.end[open.node as usize] = index.nodes.len() as u32;
                stack.pop();
                continue;
            };
            let id = index.nodes.len() as u32;
            let (parent, prev, idx) = (open.node, open.last_child, open.count);
            open.last_child = id;
            open.count += 1;
            index.add(child, parent, prev, idx, &mut role_slots, &mut scratch);
            if child.children.is_empty() {
                index.end[id as usize] = id + 1;
            } else {
                stack.push(Open { node: id, children: child.children.iter(), last_child: NONE, count: 0 });
            }
        }
        index
    }

    fn add(
        &mut self,
        el: &'t Element,
        parent: u32,
        prev: u32,
        child_idx: u32,
        role_slots: &mut FxMap<&'t str, usize>,
        scratch: &mut String,
    ) {
        let id = self.nodes.len() as u32;
        self.nodes.push(el);
        self.parent.push(parent);
        self.prev.push(prev);
        self.child_idx.push(child_idx);
        self.end.push(id + 1);

        let roles = &mut self.roles;
        let slot = *role_slots.entry(el.role.as_str()).or_insert_with(|| {
            roles.push((el.role.as_str(), Vec::new()));
            roles.len() - 1
        });
        roles[slot].1.push(id);

        if let Some(subrole) = el.subrole.as_deref() {
            // Few distinct subroles exist, so a linear search beats hashing.
            match self.subroles.iter_mut().find(|(s, _)| *s == subrole) {
                Some((_, list)) => list.push(id),
                None => self.subroles.push((subrole, vec![id])),
            }
        }
        if let Some(identifier) = el.identifier.as_deref() {
            self.ids.entry(identifier).or_default().push(id);
        }
        let tokens = &mut self.tokens;
        for text in [&el.title, &el.description, &el.value, &el.identifier].into_iter().flatten() {
            if text.len() > MAX_INDEXED_LEN {
                continue;
            }
            for_each_token(text, scratch, |token| match tokens.get_mut(token) {
                // Ids arrive in ascending order, so a repeat for this element is always last.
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
            let end = self.end[node as usize];
            let mut child = node + 1;
            for _ in 0..i {
                if child >= end {
                    return None;
                }
                child = self.end[child as usize];
            }
            if child >= end {
                return None;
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

    /// Node ids of the elements whose role matches a canonical role name.
    pub(crate) fn with_role(&self, canonical: &str) -> Candidates<'_> {
        let mut lists = self.roles.iter().filter(|(role, _)| roles::matches(role, canonical)).map(|(_, l)| l);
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
        self.subroles
            .iter()
            .filter(move |(s, _)| roles::matches(s, canonical))
            .flat_map(|(_, l)| l.iter().copied())
    }

    /// The smallest token list that every element equal to `value` must be on.
    fn with_text(&self, value: &str, scratch: &mut String) -> Option<&[u32]> {
        if value.len() > MAX_INDEXED_LEN {
            return None;
        }
        let mut best: Option<&[u32]> = None;
        let mut missing = false;
        for_each_token(value, scratch, |token| match self.tokens.get(token) {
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
        let mut scratch = String::new();
        let mut best: Option<&[u32]> = None;
        fn consider<'a>(list: &'a [u32], best: &mut Option<&'a [u32]>) {
            if best.map_or(true, |b| list.len() < b.len()) {
                *best = Some(list);
            }
        }
        for test in &compound.tests {
            match test {
                Test::Id(id) => consider(self.ids.get(&**id).map_or(&[][..], Vec::as_slice), &mut best),
                Test::Label(label) => {
                    if let Some(list) = self.with_text(label, &mut scratch) {
                        consider(list, &mut best);
                    }
                }
                Test::Attr(attr, Some(m)) if m.op == AttrOp::Eq => {
                    let exact = m.needle.is_none();
                    let foldable = m.needle.as_ref().is_some_and(|n| n.is_ascii());
                    match attr {
                        Attr::Subrole if exact => {
                            let list = self
                                .subroles
                                .iter()
                                .find(|(s, _)| *s == &*m.value)
                                .map(|(_, l)| l.as_slice());
                            consider(list.unwrap_or(&[]), &mut best)
                        }
                        Attr::Identifier if exact => {
                            consider(self.ids.get(&*m.value).map_or(&[][..], Vec::as_slice), &mut best)
                        }
                        Attr::Title | Attr::Value | Attr::Description | Attr::Label | Attr::Identifier
                            if exact || foldable =>
                        {
                            if let Some(list) = self.with_text(&m.value, &mut scratch) {
                                consider(list, &mut best);
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        match (&compound.role, best) {
            (Some(role), Some(list)) => match self.with_role(role) {
                Candidates::Some(by_role) if by_role.len() < list.len() => Candidates::Some(by_role),
                _ => Candidates::Some(list),
            },
            (Some(role), None) => self.with_role(role),
            (None, Some(list)) => Candidates::Some(list),
            (None, None) => Candidates::All,
        }
    }

    fn scan_chain(&self, chain: &Chain, ctx: Ctx<'_, 't>, f: &mut dyn FnMut(u32) -> bool) -> bool {
        let check = |n: u32| chain_matches(self, chain, n, ctx) && f(n);
        match self.candidates(&chain.subject) {
            Candidates::All => (0..self.nodes.len() as u32).any(check),
            Candidates::Some(list) => list.iter().copied().any(check),
            Candidates::Merged(list) => list.into_iter().any(check),
        }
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

    fn any_descendant(&self, c: u32, f: &mut dyn FnMut(&Self, u32) -> bool) -> bool {
        (c + 1..self.end[c as usize]).any(|d| f(self, d))
    }

    fn any_child(&self, c: u32, f: &mut dyn FnMut(&Self, u32) -> bool) -> bool {
        let end = self.end[c as usize];
        let mut child = c + 1;
        while child < end {
            if f(self, child) {
                return true;
            }
            child = self.end[child as usize];
        }
        false
    }

    fn path(&self, c: u32) -> ElementPath {
        self.path_of(c)
    }
}

impl<'t> Source<'t> for Index<'t> {
    type N = Index<'t>;

    fn scan(&self, chains: &[Chain], bound: &[Slot<'t>], f: &mut Visit<'_, 't, Index<'t>>) {
        let ctx = Ctx::new(bound);
        if let [chain] = chains {
            self.scan_chain(chain, ctx, &mut |n| f(self, n));
            return;
        }
        // Several alternatives: gather, then restore document order and drop duplicates.
        let mut hits = Vec::new();
        for chain in chains {
            self.scan_chain(chain, ctx, &mut |n| {
                hits.push(n);
                false
            });
        }
        hits.sort_unstable();
        hits.dedup();
        for n in hits {
            if f(self, n) {
                return;
            }
        }
    }

    fn at(&self, path: &[usize], f: &mut Visit<'_, 't, Index<'t>>) -> Option<bool> {
        self.node_at(path).map(|n| f(self, n))
    }
}
