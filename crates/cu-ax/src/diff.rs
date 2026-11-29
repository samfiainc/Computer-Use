//! Differences between two snapshots of the same tree.
//!
//! A full snapshot of a busy application is thousands of elements; what changed between two of
//! them is usually a handful. [`diff`] computes that handful, so a frontend can send (or a
//! model can read) the change instead of the whole tree, and [`TreeDiff::apply`] reproduces the
//! new tree from the old one — which is also how the diff is tested.
//!
//! Elements are matched by *identity*, not position: for ids minted by this crate that is the
//! registry handle part of the id ([`id::identity`]), which stays the same when an element's
//! siblings come and go; for other ids it is the whole id. An element without an id never
//! matches anything and is reported as removed and added again.

use std::collections::{HashMap, HashSet};

use cu_core::{Element, ElementId};
use serde::{Deserialize, Serialize};

use crate::id;

/// A subtree that exists in the new snapshot but not in the old one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Added {
    /// Id of the parent in the new snapshot.
    pub parent: ElementId,
    /// Position among the parent's children in the new snapshot.
    pub index: u32,
    /// The new element with everything below it.
    pub element: Element,
}

/// A parent whose surviving children changed their relative order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reordered {
    pub parent: ElementId,
    /// The parent's complete child list in the new snapshot, by id.
    pub children: Vec<ElementId>,
}

/// What turns one snapshot into the next. See the [module docs](self).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TreeDiff {
    /// The root itself is a different element: the complete new tree. Everything else is
    /// empty in that case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<Element>,
    /// Elements (ids from the old snapshot) that are gone, topmost only: what was below a
    /// removed element is gone with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<ElementId>,
    /// New subtrees, topmost only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<Added>,
    /// Elements present in both snapshots whose own attributes (anything but their children)
    /// differ, as they are now. `children` is left empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<Element>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reordered: Vec<Reordered>,
    /// Elements present in both snapshots with identical attributes.
    #[serde(default)]
    pub unchanged: usize,
}

/// A snapshot and how it differs from the one before it; see
/// [`AxBackend::tree_delta`](crate::AxBackend::tree_delta).
#[derive(Debug, Clone)]
pub struct TreeDelta {
    pub tree: std::sync::Arc<cu_core::Tree>,
    /// What changed since the previous snapshot of the same target; `None` for the first one.
    pub diff: Option<TreeDiff>,
    pub stats: crate::SnapshotStats,
}

impl TreeDiff {
    /// Whether the two snapshots were identical.
    pub fn is_empty(&self) -> bool {
        self.replaced.is_none()
            && self.removed.is_empty()
            && self.added.is_empty()
            && self.changed.is_empty()
            && self.reordered.is_empty()
    }

    /// Number of elements this diff carries (changed elements plus everything in added
    /// subtrees): what it costs to transmit, compared with the size of the tree.
    pub fn elements(&self) -> usize {
        self.replaced.as_ref().map_or(0, Element::count)
            + self.changed.len()
            + self.added.iter().map(|a| a.element.count()).sum::<usize>()
    }

    /// Rebuild the new snapshot from the old one. Returns `None` if the diff does not belong
    /// to `old` (an id it refers to is missing).
    pub fn apply(&self, old: &Element) -> Option<Element> {
        if let Some(root) = &self.replaced {
            return Some(root.clone());
        }
        let removed: HashSet<&str> = self.removed.iter().map(|i| id::identity(i.as_str())).collect();
        let changed: HashMap<&str, &Element> =
            self.changed.iter().filter_map(|e| Some((key(e)?, e))).collect();
        let mut added: HashMap<&str, Vec<&Added>> = HashMap::new();
        for a in &self.added {
            added.entry(id::identity(a.parent.as_str())).or_default().push(a);
        }
        for list in added.values_mut() {
            list.sort_by_key(|a| a.index);
        }
        let reordered: HashMap<&str, &Reordered> =
            self.reordered.iter().map(|r| (id::identity(r.parent.as_str()), r)).collect();
        let mut used = 0;
        let root = rebuild(old, &removed, &changed, &added, &reordered, &mut used)?;
        let expected = self.changed.len() + self.added.len() + self.reordered.len();
        (used == expected).then_some(root)
    }
}

fn key(element: &Element) -> Option<&str> {
    element.id.as_ref().map(|i| id::identity(i.as_str()))
}

fn rebuild(
    old: &Element,
    removed: &HashSet<&str>,
    changed: &HashMap<&str, &Element>,
    added: &HashMap<&str, Vec<&Added>>,
    reordered: &HashMap<&str, &Reordered>,
    used: &mut usize,
) -> Option<Element> {
    let k = key(old);
    let mut element = match k.and_then(|k| changed.get(k)) {
        Some(new) => {
            *used += 1;
            (*new).clone()
        }
        None => Element { children: Vec::new(), ..shallow(old) },
    };
    let mut children = Vec::with_capacity(old.children.len());
    for child in &old.children {
        // Elements without an id cannot be named by a diff; they are always removed.
        match key(child) {
            Some(ck) if !removed.contains(ck) => {
                children.push(rebuild(child, removed, changed, added, reordered, used)?)
            }
            _ => {}
        }
    }
    if let Some(list) = k.and_then(|k| added.get(k)) {
        for a in list {
            *used += 1;
            let at = (a.index as usize).min(children.len());
            children.insert(at, a.element.clone());
        }
    }
    if let Some(order) = k.and_then(|k| reordered.get(k)) {
        *used += 1;
        let mut pool: HashMap<String, Element> =
            children.into_iter().filter_map(|child| Some((key(&child)?.to_owned(), child))).collect();
        children = Vec::with_capacity(order.children.len());
        for wanted in &order.children {
            children.push(pool.remove(id::identity(wanted.as_str()))?);
        }
        if !pool.is_empty() {
            return None;
        }
    }
    element.children = children;
    Some(element)
}

/// A copy of an element without its children.
fn shallow(e: &Element) -> Element {
    Element {
        id: e.id.clone(),
        role: e.role.clone(),
        subrole: e.subrole.clone(),
        title: e.title.clone(),
        value: e.value.clone(),
        description: e.description.clone(),
        identifier: e.identifier.clone(),
        frame: e.frame,
        enabled: e.enabled,
        focused: e.focused,
        selected: e.selected,
        actions: e.actions.clone(),
        children: Vec::new(),
    }
}

fn same_attributes(a: &Element, b: &Element) -> bool {
    a.id == b.id
        && a.role == b.role
        && a.subrole == b.subrole
        && a.title == b.title
        && a.value == b.value
        && a.description == b.description
        && a.identifier == b.identifier
        && a.frame == b.frame
        && a.enabled == b.enabled
        && a.focused == b.focused
        && a.selected == b.selected
        && a.actions == b.actions
}

/// Compute what turns `old` into `new`.
pub fn diff(old: &Element, new: &Element) -> TreeDiff {
    let mut out = TreeDiff::default();
    match (key(old), key(new)) {
        (Some(a), Some(b)) if a == b => {}
        _ => {
            out.replaced = Some(new.clone());
            return out;
        }
    }
    compare(old, new, &mut out);
    out
}

/// `old` and `new` are the same element; record how they differ.
fn compare(old: &Element, new: &Element, out: &mut TreeDiff) {
    if same_attributes(old, new) {
        out.unchanged += 1;
    } else {
        out.changed.push(shallow(new));
    }
    if old.children.is_empty() && new.children.is_empty() {
        return;
    }
    let old_by_key: HashMap<&str, &Element> =
        old.children.iter().filter_map(|c| Some((key(c)?, c))).collect();
    let mut matched: HashSet<&str> = HashSet::with_capacity(new.children.len());
    // Keys of surviving children in the order the new snapshot has them.
    let mut survivors = Vec::with_capacity(new.children.len());
    for (index, child) in new.children.iter().enumerate() {
        let pair = key(child).and_then(|k| old_by_key.get(k).map(|o| (k, *o)));
        match pair {
            // A duplicate identity among siblings can only match once.
            Some((k, old_child)) if matched.insert(k) => {
                survivors.push(k);
                compare(old_child, child, out);
            }
            _ => {
                if let Some(parent) = &new.id {
                    out.added.push(Added {
                        parent: parent.clone(),
                        index: index as u32,
                        element: child.clone(),
                    });
                }
            }
        }
    }
    for child in &old.children {
        match (key(child), &child.id) {
            (Some(k), _) if matched.contains(k) => {}
            (_, Some(id)) => out.removed.push(id.clone()),
            // No id: nothing to name. `apply` drops such children unconditionally.
            (_, None) => {}
        }
    }
    let old_order = old.children.iter().filter_map(key).filter(|k| matched.contains(k));
    if !old_order.eq(survivors.iter().copied()) {
        if let Some(parent) = &new.id {
            out.reordered.push(Reordered {
                parent: parent.clone(),
                children: new.children.iter().filter_map(|c| c.id.clone()).collect(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Rect;

    fn el(handle: u32, role: &str, path: &str, kids: Vec<Element>) -> Element {
        let mut e = Element::new(role);
        e.id = Some(id::encode(9, Some((handle, 1)), Some((id::role_hash(role), path))));
        e.title = Some(format!("{role} {handle}"));
        e.children = kids;
        e
    }

    fn sample() -> Element {
        el(
            0,
            "AXApplication",
            "",
            vec![
                el(
                    1,
                    "AXWindow",
                    "/0",
                    vec![
                        el(2, "AXButton", "/0/0", vec![]),
                        el(3, "AXTextField", "/0/1", vec![]),
                        el(4, "AXGroup", "/0/2", vec![el(5, "AXStaticText", "/0/2/0", vec![])]),
                    ],
                ),
                el(6, "AXMenuBar", "/1", vec![]),
            ],
        )
    }

    fn check(old: &Element, new: &Element) -> TreeDiff {
        let d = diff(old, new);
        assert_eq!(d.apply(old).as_ref(), Some(new), "{d:#?}");
        // And it survives the wire.
        let json = serde_json::to_string(&d).unwrap();
        assert_eq!(serde_json::from_str::<TreeDiff>(&json).unwrap(), d);
        d
    }

    #[test]
    fn identical_snapshots_have_an_empty_diff() {
        let d = check(&sample(), &sample());
        assert!(d.is_empty());
        assert_eq!((d.unchanged, d.elements()), (7, 0));
        assert_eq!(serde_json::to_string(&d).unwrap(), r#"{"unchanged":7}"#);
    }

    #[test]
    fn attribute_changes_are_reported_without_children() {
        let old = sample();
        let mut new = sample();
        new.children[0].children[1].value = Some("typed".into());
        new.children[0].frame = Some(Rect::new(1.0, 2.0, 3.0, 4.0));
        let d = check(&old, &new);
        assert_eq!(d.changed.len(), 2);
        assert!(d.changed.iter().all(|e| e.children.is_empty()));
        assert!(d.changed.iter().any(|e| e.value.as_deref() == Some("typed")));
        assert_eq!((d.removed.len(), d.added.len(), d.unchanged), (0, 0, 5));
        assert_eq!(d.elements(), 2);
    }

    #[test]
    fn additions_and_removals_are_topmost_only() {
        let old = sample();
        let mut new = sample();
        // The group (with its text) goes; a sheet with two children arrives in front.
        new.children[0].children.remove(2);
        new.children[0].children.insert(
            0,
            el(
                10,
                "AXSheet",
                "/0/0",
                vec![el(11, "AXButton", "/0/0/0", vec![]), el(12, "AXButton", "/0/0/1", vec![])],
            ),
        );
        let d = check(&old, &new);
        assert_eq!(d.removed, vec![old.children[0].children[2].id.clone().unwrap()]);
        assert_eq!(d.added.len(), 1);
        assert_eq!((d.added[0].index, d.added[0].element.count()), (0, 3));
        assert_eq!(d.added[0].parent, new.children[0].id.clone().unwrap());
        assert!(d.reordered.is_empty(), "survivors kept their order");
    }

    #[test]
    fn a_moved_element_is_the_same_element_with_a_new_id_path() {
        let old = sample();
        let mut new = sample();
        // A new first child shifts the path part of every sibling's id, not its identity.
        new.children[0].children.insert(0, el(20, "AXButton", "/0/0", vec![]));
        for (i, child) in new.children[0].children.iter_mut().enumerate().skip(1) {
            let handle = id::handle_of(child.id.as_ref().unwrap().as_str());
            child.id = Some(id::encode(9, handle, Some((id::role_hash(&child.role), &format!("/0/{i}")))));
        }
        let d = check(&old, &new);
        assert_eq!(d.added.len(), 1);
        assert!(d.removed.is_empty());
        assert_eq!(d.changed.len(), 3, "the shifted siblings changed (their ids did)");
    }

    #[test]
    fn reordering_and_reparenting() {
        let old = sample();
        let mut new = sample();
        new.children.swap(0, 1);
        let d = check(&old, &new);
        assert_eq!(d.reordered.len(), 1);
        assert!(d.added.is_empty() && d.removed.is_empty());

        // Moving an element to another parent is a removal plus an addition.
        let mut new = sample();
        let text = new.children[0].children[2].children.remove(0);
        new.children[1].children.push(text);
        let d = check(&old, &new);
        assert_eq!((d.removed.len(), d.added.len()), (1, 1));
    }

    #[test]
    fn a_different_root_replaces_everything() {
        let old = sample();
        let new = el(99, "AXApplication", "", vec![el(98, "AXWindow", "/0", vec![])]);
        let d = check(&old, &new);
        assert!(d.replaced.is_some() && d.changed.is_empty());
        assert_eq!(d.elements(), 2);
    }

    #[test]
    fn foreign_and_missing_ids() {
        // Ids from another backend are matched as whole strings.
        let mock = |id: &str, title: &str, kids| Element {
            id: Some(ElementId::new(id)),
            title: Some(title.into()),
            children: kids,
            ..Element::new("AXGroup")
        };
        let old = mock("mock-0", "root", vec![mock("mock-1", "a", vec![]), mock("mock-2", "b", vec![])]);
        let new = mock("mock-0", "root", vec![mock("mock-2", "B", vec![]), mock("mock-3", "c", vec![])]);
        let d = check(&old, &new);
        assert_eq!((d.removed.len(), d.added.len(), d.changed.len()), (1, 1, 1));

        // Children without an id are replaced wholesale.
        let anonymous = |title: &str| Element { title: Some(title.into()), ..Element::new("AXGroup") };
        let old = mock("mock-0", "root", vec![anonymous("x"), mock("mock-1", "a", vec![])]);
        let new = mock("mock-0", "root", vec![anonymous("x"), mock("mock-1", "a", vec![])]);
        let d = check(&old, &new);
        assert_eq!((d.added.len(), d.unchanged), (1, 2));

        // A diff does not apply to a tree it was not computed from.
        let d = diff(&sample(), &{
            let mut new = sample();
            new.children[0].children[0].title = Some("renamed".into());
            new
        });
        assert_eq!(d.apply(&mock("mock-0", "root", vec![])), None);
    }

    #[test]
    fn random_edits_round_trip() {
        // A small deterministic generator: no dependency, reproducible failures.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound.max(1) as u64) as usize
        };
        let mut handle = 100u32;
        let mut tree = sample();
        for round in 0..300 {
            let old = tree.clone();
            // Pick a random node by walking down.
            let mut node = &mut tree;
            while !node.children.is_empty() && next(3) != 0 {
                let i = next(node.children.len());
                node = &mut node.children[i];
            }
            match next(6) {
                0 => node.value = Some(format!("v{round}")),
                1 => {
                    handle += 1;
                    let at = next(node.children.len() + 1);
                    node.children.insert(
                        at,
                        el(handle, "AXGroup", "/x", vec![el(handle + 1000, "AXButton", "/x/0", vec![])]),
                    );
                }
                2 if !node.children.is_empty() => {
                    let i = next(node.children.len());
                    node.children.remove(i);
                }
                3 if node.children.len() > 1 => {
                    let (a, b) = (next(node.children.len()), next(node.children.len()));
                    node.children.swap(a, b);
                }
                4 => node.selected = !node.selected,
                _ => node.frame = Some(Rect::new(round as f64, 0.0, 10.0, 10.0)),
            }
            let d = check(&old, &tree);
            assert!(d.elements() <= 3, "one edit is a small diff: {d:#?}");
        }
    }
}
