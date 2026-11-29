//! Refreshing part of a cached snapshot instead of walking the whole tree again.
//!
//! An accessibility notification names the element it is about. [`refresh_for`] turns that
//! into how much of the tree can have changed, and [`apply`] re-reads exactly that much —
//! one element, or one subtree with the clip rectangle, depth and id path it inherits from
//! the ancestors that are *not* re-read — and splices the result into the cached tree.
//!
//! The contract, which the tests check against random edits: if every change to the UI was
//! reported, the patched tree equals what a fresh walk returns. Anything `apply` cannot
//! guarantee that for is an error, and the caller walks the whole tree instead.

use cu_core::{Element, Error, Result};

use crate::change::ChangeKind;
use crate::cull;
use crate::walk::{self, Source, WalkParams, WalkStats};

/// How much of the tree a notification invalidates, relative to the element it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    /// Only the element's own attributes.
    Node,
    /// The element and everything below it.
    Subtree,
    /// The element's parent and everything below that (the change shows in siblings too).
    Parent,
    /// Nothing can be said: walk the whole tree.
    Full,
}

/// What to re-read when `notification` is posted about an element with this `role`.
///
/// Deliberately conservative: a notification is only mapped to less than [`Refresh::Full`]
/// when the documented meaning of it bounds what changed.
pub fn refresh_for(notification: &str, role: &str) -> Refresh {
    match notification {
        // A scroll bar's value is the scroll position: everything in the scroll area moved.
        "AXValueChanged" if matches!(role, "AXScrollBar" | "AXValueIndicator") => Refresh::Parent,
        "AXValueChanged" | "AXSelectedTextChanged" | "AXElementBusyChanged" | "AXEnabledChanged" => {
            Refresh::Subtree
        }
        "AXTitleChanged" => Refresh::Node,
        // Focus flags are single attributes; the caller also re-reads whatever was focused.
        "AXFocusedUIElementChanged" | "AXFocusedWindowChanged" | "AXMainWindowChanged" => Refresh::Node,
        // Geometry and content of one element: its frame decides the visibility of all below.
        "AXWindowMoved"
        | "AXWindowResized"
        | "AXMoved"
        | "AXResized"
        | "AXLayoutChanged"
        | "AXWindowMiniaturized"
        | "AXWindowDeminiaturized"
        | "AXRowCountChanged"
        | "AXSelectedChildrenChanged"
        | "AXSelectedRowsChanged"
        | "AXSelectedColumnsChanged"
        | "AXSelectedCellsChanged"
        | "AXLoadComplete"
        | "AXLiveRegionChanged"
        | "AXLiveRegionCreated"
        | "AXExpandedChanged" => Refresh::Subtree,
        // New or vanished elements, and changes that show in siblings: re-read the parent.
        "AXCreated"
        | "AXWindowCreated"
        | "AXSheetCreated"
        | "AXDrawerCreated"
        | "AXUIElementDestroyed"
        | "AXRowExpanded"
        | "AXRowCollapsed"
        | "AXMenuOpened"
        | "AXMenuClosed"
        | "AXMenuItemSelected" => Refresh::Parent,
        _ => match ChangeKind::from_notification(notification) {
            ChangeKind::AppChanged | ChangeKind::Other => Refresh::Full,
            _ => Refresh::Subtree,
        },
    }
}

/// How much of one element to re-read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    Node,
    Subtree,
}

/// One element of the cached tree that needs refreshing.
pub struct Dirty<H> {
    /// Indices into `children`, from the cached root down to the element (empty = the root).
    pub position: Vec<u32>,
    pub handle: H,
    pub scope: Scope,
}

/// What a patch did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Patched {
    /// Subtrees walked again.
    pub subtrees: u32,
    /// Single elements re-read.
    pub nodes: u32,
    /// Elements dropped from the tree because they are no longer visible.
    pub removed: u32,
    /// A sub-walk hit the depth limit.
    pub truncated: bool,
    pub stats: WalkStats,
}

/// The culling context a position inherits from its ancestors in the cached tree.
struct Context {
    clip: Option<cu_core::Rect>,
    scrolled: bool,
}

fn context(root: &Element, position: &[u32], params: &WalkParams) -> Option<Context> {
    let mut clip = params.root_clip;
    let mut scrolled = params.root_scrolled;
    let mut node = root;
    for &index in position {
        if params.visible_only {
            let own = cull::effective_clip(&node.role, clip);
            clip = cull::child_clip(&node.role, node.frame.as_ref(), own);
        }
        scrolled |= cull::scrolls_content(&node.role);
        node = node.children.get(index as usize)?;
    }
    Some(Context { clip, scrolled })
}

fn node_mut<'a>(root: &'a mut Element, position: &[u32]) -> Option<&'a mut Element> {
    position.iter().try_fold(root, |node, &index| node.children.get_mut(index as usize))
}

/// Re-read the `dirty` elements of the cached tree `root` and splice the results in.
///
/// `params` are those of the walk that produced `root` (they must not carry a node limit: a
/// partial re-read cannot honour a budget over the whole tree). `path_of` extracts the id path
/// suffix from a cached element, so re-read elements get the ids a full walk would give them.
///
/// On any error the tree may be partly patched and must be discarded.
pub fn apply<S: Source>(
    source: &S,
    root: &mut Element,
    mut dirty: Vec<Dirty<S::Handle>>,
    params: &WalkParams,
    path_of: impl Fn(&Element) -> Option<String>,
) -> Result<Patched> {
    if params.max_nodes.is_some() {
        return Err(Error::InvalidArgument("a snapshot with a node limit cannot be patched".into()));
    }
    // Strongest scope first among equal positions, then drop everything already covered by a
    // subtree refresh at or above it.
    dirty.sort_by(|a, b| a.position.cmp(&b.position).then(b.scope.cmp(&a.scope)));
    let mut kept: Vec<Dirty<S::Handle>> = Vec::with_capacity(dirty.len());
    for entry in dirty {
        let covered = kept.iter().any(|k| {
            entry.position.starts_with(&k.position)
                && (k.scope == Scope::Subtree || k.position.len() == entry.position.len())
        });
        if !covered {
            kept.push(entry);
        }
    }

    let stale = || Error::StaleElement("the cached snapshot no longer has this position".into());
    let mut out = Patched::default();
    // Last position first: removing an element then never moves one that is still to come.
    for entry in kept.into_iter().rev() {
        let Context { clip, scrolled } = context(root, &entry.position, params).ok_or_else(stale)?;
        let old = node_mut(root, &entry.position).ok_or_else(stale)?;
        let path = path_of(old);
        let is_root = entry.position.is_empty();

        let mut scope = entry.scope;
        let mut replacement = None;
        let mut hidden = false;
        if scope == Scope::Node {
            let (mut element, now_hidden) = walk::read_one(source, &entry.handle, path.as_deref())?;
            out.nodes += 1;
            if element.role != old.role || element.frame != old.frame {
                // Its geometry or nature changed: what is below it has to be judged again.
                scope = Scope::Subtree;
            } else {
                element.children = std::mem::take(&mut old.children);
                hidden = now_hidden;
                replacement = Some(element);
            }
        }
        if scope == Scope::Subtree {
            let sub = WalkParams {
                root_path: path,
                root_clip: clip,
                root_depth: params.root_depth + entry.position.len() as u32,
                root_scrolled: scrolled,
                ..params.clone()
            };
            let walked = walk::walk(source, entry.handle, &sub)?;
            if walked.timed_out {
                return Err(Error::Timeout(
                    std::time::Duration::ZERO,
                    "refreshing part of a snapshot ran out of time".into(),
                ));
            }
            out.subtrees += 1;
            out.truncated |= walked.truncated;
            out.stats.absorb(&walked.stats);
            hidden = walked.root_hidden;
            replacement = Some(walked.root);
        }
        let Some(element) = replacement else { continue };

        let gone = params.visible_only && !is_root && {
            let own = cull::effective_clip(&element.role, clip);
            hidden || !cull::is_visible(element.frame.as_ref(), own.as_ref(), &params.screens)
        };
        if gone {
            let (last, parent) = entry.position.split_last().ok_or_else(stale)?;
            let parent = node_mut(root, parent).ok_or_else(stale)?;
            if (*last as usize) < parent.children.len() {
                parent.children.remove(*last as usize);
                out.removed += 1;
            }
        } else {
            *node_mut(root, &entry.position).ok_or_else(stale)? = element;
        }
    }
    Ok(out)
}

/// Find the position (indices into `children` from `root`) of the first element, depth-first,
/// for which `matches` returns true.
pub fn position_of(root: &Element, mut matches: impl FnMut(&Element) -> bool) -> Option<Vec<u32>> {
    fn search(node: &Element, at: &mut Vec<u32>, matches: &mut dyn FnMut(&Element) -> bool) -> bool {
        if matches(node) {
            return true;
        }
        for (i, child) in node.children.iter().enumerate() {
            at.push(i as u32);
            if search(child, at, matches) {
                return true;
            }
            at.pop();
        }
        false
    }
    let mut at = Vec::new();
    search(root, &mut at, &mut matches).then_some(at)
}

/// Every position (indices into `children` from `root`) of every element, grouped by `key`.
///
/// One element can sit at **several** positions: applications list some elements under two
/// parents (Finder's sidebar lists each section's "Show All" button and header text both inside
/// the section's row and directly under the outline). A refresh for such an element must
/// re-read every copy, or the snapshot keeps a stale one. Positions are in depth-first order.
pub fn positions_by<K: std::hash::Hash + Eq>(
    root: &Element,
    mut key: impl FnMut(&Element) -> Option<K>,
) -> std::collections::HashMap<K, Vec<Vec<u32>>> {
    let mut index: std::collections::HashMap<K, Vec<Vec<u32>>> = std::collections::HashMap::new();
    let mut stack: Vec<(&Element, Vec<u32>)> = vec![(root, Vec::new())];
    while let Some((node, position)) = stack.pop() {
        for (i, child) in node.children.iter().enumerate().rev() {
            let mut at = position.clone();
            at.push(i as u32);
            stack.push((child, at));
        }
        if let Some(k) = key(node) {
            index.entry(k).or_default().push(position);
        }
    }
    index
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::walk::{Child, Fetched, Phases};
    use cu_core::{ElementId, Rect};
    use std::sync::Mutex;
    use std::time::Duration;

    #[test]
    fn notifications_map_to_the_smallest_safe_scope() {
        assert_eq!(refresh_for("AXValueChanged", "AXTextField"), Refresh::Subtree);
        assert_eq!(refresh_for("AXValueChanged", "AXScrollBar"), Refresh::Parent);
        assert_eq!(refresh_for("AXTitleChanged", "AXWindow"), Refresh::Node);
        assert_eq!(refresh_for("AXFocusedUIElementChanged", "AXTextField"), Refresh::Node);
        assert_eq!(refresh_for("AXWindowMoved", "AXWindow"), Refresh::Subtree);
        assert_eq!(refresh_for("AXWindowCreated", "AXWindow"), Refresh::Parent);
        assert_eq!(refresh_for("AXUIElementDestroyed", "AXButton"), Refresh::Parent);
        assert_eq!(refresh_for("AXMenuOpened", "AXMenu"), Refresh::Parent);
        assert_eq!(refresh_for("AXApplicationHidden", "AXApplication"), Refresh::Full);
        assert_eq!(refresh_for("AXSomethingNew", "AXButton"), Refresh::Full);
        // Every notification the observer registers for has a deliberate answer.
        for (name, _) in crate::change::NOTIFICATIONS {
            let _ = refresh_for(name, "AXGroup");
        }
    }

    /// A UI that can be edited between snapshots.
    #[derive(Clone)]
    struct Node {
        role: &'static str,
        value: String,
        frame: Option<Rect>,
        focused: bool,
        parent: Option<usize>,
        kids: Vec<usize>,
    }

    struct World {
        nodes: Mutex<Vec<Node>>,
    }

    impl World {
        fn add(&self, parent: Option<usize>, role: &'static str, frame: Option<Rect>) -> usize {
            let mut nodes = self.nodes.lock().unwrap();
            let handle = nodes.len();
            nodes.push(Node {
                role,
                value: format!("v{handle}"),
                frame,
                focused: false,
                parent,
                kids: Vec::new(),
            });
            if let Some(p) = parent {
                nodes[p].kids.push(handle);
            }
            handle
        }

        fn edit(&self, handle: usize, edit: impl FnOnce(&mut Node)) {
            edit(&mut self.nodes.lock().unwrap()[handle]);
        }

        fn parent(&self, handle: usize) -> Option<usize> {
            self.nodes.lock().unwrap()[handle].parent
        }
    }

    impl Source for World {
        type Handle = usize;

        fn fetch(&self, handle: &usize, _: Option<Duration>) -> Result<Fetched<usize>> {
            let nodes = self.nodes.lock().unwrap();
            let node = &nodes[*handle];
            let mut element = Element::new(node.role);
            element.value = Some(node.value.clone());
            element.frame = node.frame;
            element.focused = node.focused;
            let children =
                node.kids.iter().enumerate().map(|(i, &k)| Child::new(k, Some(i as u32))).collect();
            Ok(Fetched::new(element, children))
        }

        fn finish(&self, handle: &usize, element: &mut Element, path: Option<&str>) {
            element.id = Some(ElementId::new(format!("n{handle}@{}", path.unwrap_or("?"))));
        }
    }

    fn handle_of(element: &Element) -> usize {
        let id = element.id.as_ref().unwrap().as_str();
        id[1..id.find('@').unwrap()].parse().unwrap()
    }

    fn path_of(element: &Element) -> Option<String> {
        let id = element.id.as_ref()?.as_str();
        Some(id[id.find('@')? + 1..].to_owned()).filter(|p| p != "?")
    }

    const SCREEN: Rect = Rect::new(0.0, 0.0, 2000.0, 2000.0);

    fn params(visible_only: bool) -> WalkParams {
        WalkParams {
            visible_only,
            screens: vec![SCREEN],
            threads: 1,
            root_path: Some(String::new()),
            phases: Phases::Auto,
            ..WalkParams::default()
        }
    }

    /// The dirty entry for a change to `handle`, the way the backend derives it: the element
    /// itself when the snapshot has it, otherwise its nearest ancestor that the snapshot has
    /// (the element was culled, or is new).
    fn dirty_for(world: &World, tree: &Element, mut handle: usize, mut scope: Scope) -> Dirty<usize> {
        loop {
            if let Some(position) = position_of(tree, |e| handle_of(e) == handle) {
                return Dirty { position, handle, scope };
            }
            handle = world.parent(handle).expect("the root is always in the snapshot");
            scope = Scope::Subtree;
        }
    }

    fn build() -> (World, usize, Vec<usize>) {
        let world = World { nodes: Mutex::new(Vec::new()) };
        let app = world.add(None, "AXApplication", None);
        let window = world.add(Some(app), "AXWindow", Some(Rect::new(0.0, 0.0, 600.0, 400.0)));
        let scroll = world.add(Some(window), "AXScrollArea", Some(Rect::new(0.0, 0.0, 300.0, 200.0)));
        let mut all = vec![window, scroll];
        for row in 0..30 {
            let r = world.add(Some(scroll), "AXRow", Some(Rect::new(0.0, row as f64 * 20.0, 300.0, 20.0)));
            let c = world.add(Some(r), "AXCell", Some(Rect::new(0.0, row as f64 * 20.0, 100.0, 20.0)));
            all.extend([r, c]);
        }
        let group = world.add(Some(window), "AXGroup", Some(Rect::new(300.0, 0.0, 300.0, 400.0)));
        all.push(group);
        for i in 0..10 {
            all.push(world.add(Some(group), "AXButton", Some(Rect::new(310.0, i as f64 * 30.0, 80.0, 20.0))));
        }
        (world, app, all)
    }

    #[test]
    fn single_refreshes() {
        let (world, app, all) = build();
        for visible_only in [false, true] {
            let p = params(visible_only);
            let mut tree = walk::walk(&world, app, &p).unwrap().root;
            let button = *all.last().unwrap();

            // A value change re-reads one element.
            world.edit(button, |n| n.value = "pressed".into());
            let d = dirty_for(&world, &tree, button, Scope::Subtree);
            let done = apply(&world, &mut tree, vec![d], &p, path_of).unwrap();
            assert_eq!((done.subtrees, done.stats.fetches), (1, 1));
            assert_eq!(tree, walk::walk(&world, app, &p).unwrap().root);

            // A node refresh keeps the children without reading them.
            let group = world.parent(button).unwrap();
            world.edit(group, |n| n.value = "renamed".into());
            let d = dirty_for(&world, &tree, group, Scope::Node);
            let done = apply(&world, &mut tree, vec![d], &p, path_of).unwrap();
            assert_eq!((done.nodes, done.subtrees), (1, 0));
            assert_eq!(tree, walk::walk(&world, app, &p).unwrap().root);

            // ... unless its frame changed, which sends the walker below it again.
            let width = if visible_only { 250.0 } else { 280.0 };
            world.edit(group, |n| n.frame = Some(Rect::new(300.0, 0.0, width, 400.0)));
            let d = dirty_for(&world, &tree, group, Scope::Node);
            let done = apply(&world, &mut tree, vec![d], &p, path_of).unwrap();
            assert_eq!((done.nodes, done.subtrees), (1, 1));
            assert_eq!(tree, walk::walk(&world, app, &p).unwrap().root);

            // An element that moved out of sight disappears from a visible-only snapshot.
            world.edit(button, |n| n.frame = Some(Rect::new(5000.0, 0.0, 80.0, 20.0)));
            let d = dirty_for(&world, &tree, button, Scope::Subtree);
            let done = apply(&world, &mut tree, vec![d], &p, path_of).unwrap();
            assert_eq!(done.removed, u32::from(visible_only));
            assert_eq!(tree, walk::walk(&world, app, &p).unwrap().root);
            world.edit(button, |n| n.frame = Some(Rect::new(310.0, 270.0, 80.0, 20.0)));
        }
    }

    #[test]
    fn overlapping_requests_are_merged() {
        let (world, app, all) = build();
        let p = params(false);
        let mut tree = walk::walk(&world, app, &p).unwrap().root;
        let (window, scroll, row) = (all[0], all[1], all[2]);
        world.edit(row, |n| n.value = "x".into());
        let dirty = vec![
            dirty_for(&world, &tree, row, Scope::Subtree),
            dirty_for(&world, &tree, scroll, Scope::Node),
            dirty_for(&world, &tree, window, Scope::Subtree),
            dirty_for(&world, &tree, window, Scope::Node),
            dirty_for(&world, &tree, row, Scope::Node),
        ];
        let done = apply(&world, &mut tree, dirty, &p, path_of).unwrap();
        assert_eq!((done.subtrees, done.nodes), (1, 0), "the window subtree covers the rest");
        assert_eq!(tree, walk::walk(&world, app, &p).unwrap().root);
    }

    #[test]
    fn an_element_listed_under_two_parents_is_refreshed_in_both_places() {
        // Finder's sidebar does this: the same button is a child of a row and of the outline.
        let (world, app, all) = build();
        let (scroll, group) = (all[1], all[all.len() - 11]);
        let shared = *all.last().unwrap();
        world.edit(scroll, |n| n.kids.push(shared));
        let p = params(false);
        let mut tree = walk::walk(&world, app, &p).unwrap().root;
        let copies = positions_by(&tree, |e| Some(handle_of(e))).remove(&shared).unwrap();
        assert_eq!(copies.len(), 2, "the walk keeps both copies");
        assert_ne!(node_at(&tree, &copies[0]).id, node_at(&tree, &copies[1]).id, "ids differ by path");
        assert_eq!(world.parent(shared), Some(group));

        world.edit(shared, |n| n.value = "pressed".into());
        let fresh = walk::walk(&world, app, &p).unwrap().root;
        // Refreshing only the first copy (what a handle -> one position index did) is wrong...
        let mut once = tree.clone();
        let first = Dirty { position: copies[0].clone(), handle: shared, scope: Scope::Subtree };
        apply(&world, &mut once, vec![first], &p, path_of).unwrap();
        assert_ne!(once, fresh);
        // ... refreshing every copy is what a fresh walk returns.
        let dirty = copies
            .iter()
            .map(|c| Dirty { position: c.clone(), handle: shared, scope: Scope::Subtree })
            .collect();
        let done = apply(&world, &mut tree, dirty, &p, path_of).unwrap();
        assert_eq!(done.subtrees, 2);
        assert_eq!(tree, fresh);
    }

    fn node_at<'a>(root: &'a Element, position: &[u32]) -> &'a Element {
        position.iter().fold(root, |node, &i| &node.children[i as usize])
    }

    #[test]
    fn refusals() {
        let (world, app, all) = build();
        let p = params(false);
        let mut tree = walk::walk(&world, app, &p).unwrap().root;
        let limited = WalkParams { max_nodes: Some(10), ..p.clone() };
        let d = dirty_for(&world, &tree, all[0], Scope::Node);
        assert!(matches!(
            apply(&world, &mut tree, vec![d], &limited, path_of),
            Err(Error::InvalidArgument(_))
        ));
        let off = Dirty { position: vec![0, 99, 3], handle: all[0], scope: Scope::Subtree };
        assert!(matches!(apply(&world, &mut tree, vec![off], &p, path_of), Err(Error::StaleElement(_))));
        assert_eq!(position_of(&tree, |e| e.role == "AXNothing"), None);
        assert_eq!(position_of(&tree, |e| e.role == "AXApplication"), Some(vec![]));
    }

    #[test]
    fn random_edits_patch_to_what_a_fresh_walk_returns() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % bound.max(1) as u64) as usize
        };
        for visible_only in [false, true] {
            let (world, app, mut all) = build();
            let p = WalkParams { max_depth: Some(4), ..params(visible_only) };
            let mut tree = walk::walk(&world, app, &p).unwrap().root;
            let mut focused: Option<usize> = None;
            let mut total = Patched::default();
            let mut full_walks = 0;
            for round in 0..400 {
                let target = all[next(all.len())];
                let mut dirty = Vec::new();
                match next(6) {
                    0 => {
                        world.edit(target, |n| n.value = format!("edit {round}"));
                        dirty.push(dirty_for(&world, &tree, target, Scope::Subtree));
                    }
                    // Move: rows scroll in and out of the scroll area, buttons leave the screen.
                    1 => {
                        let y = (next(40) as f64 - 5.0) * 20.0;
                        world.edit(target, |n| {
                            if let Some(f) = &mut n.frame {
                                f.y = y;
                            }
                        });
                        dirty.push(dirty_for(&world, &tree, target, Scope::Subtree));
                    }
                    // A new child appears: the notification names the child, which no snapshot
                    // has yet, so its parent is re-read.
                    2 => {
                        let frame = world.nodes.lock().unwrap()[target].frame;
                        let child = world.add(Some(target), "AXButton", frame);
                        all.push(child);
                        dirty.push(dirty_for(&world, &tree, child, Scope::Subtree));
                    }
                    // An element is destroyed: re-read its parent.
                    3 => {
                        let Some(parent) = world.parent(target) else { continue };
                        let role = world.nodes.lock().unwrap()[target].role;
                        if matches!(role, "AXWindow" | "AXScrollArea" | "AXGroup") {
                            continue; // keep the containers so the tree stays interesting
                        }
                        world.edit(parent, |n| n.kids.retain(|&k| k != target));
                        all.retain(|&h| h != target);
                        dirty.push(dirty_for(&world, &tree, parent, Scope::Subtree));
                    }
                    // Focus moves: the old and the new holder each change one flag.
                    4 => {
                        if let Some(old) = focused.replace(target) {
                            if all.contains(&old) {
                                world.edit(old, |n| n.focused = false);
                                dirty.push(dirty_for(&world, &tree, old, Scope::Node));
                            }
                        }
                        world.edit(target, |n| n.focused = true);
                        dirty.push(dirty_for(&world, &tree, target, Scope::Node));
                    }
                    // Several things at once.
                    _ => {
                        for _ in 0..3 {
                            let other = all[next(all.len())];
                            world.edit(other, |n| n.value = format!("burst {round}"));
                            dirty.push(dirty_for(&world, &tree, other, Scope::Subtree));
                        }
                    }
                }
                let done = apply(&world, &mut tree, dirty, &p, path_of).unwrap();
                total.subtrees += done.subtrees;
                total.stats.fetches += done.stats.fetches + done.nodes;
                let fresh = walk::walk(&world, app, &p).unwrap();
                assert_eq!(tree, fresh.root, "round {round}, visible_only={visible_only}");
                full_walks += fresh.stats.fetches;
            }
            // The point of it all: fewer reads than the full walks would have made. (Far fewer
            // when everything is in the snapshot; with culling, an edit to an element the
            // snapshot does not hold re-reads its nearest ancestor that it does hold.)
            let margin = if visible_only { 1 } else { 4 };
            assert!(
                total.stats.fetches * margin < full_walks,
                "{} reads to patch, {full_walks} to walk afresh each time",
                total.stats.fetches
            );
            println!(
                "visible_only={visible_only}: {} reads patching vs {full_walks} walking, {} subtrees",
                total.stats.fetches, total.subtrees
            );
        }
    }
}
