//! The snapshot cache and its subtree-level refresh from logged notifications.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use cu_core::{Element, Error, Pid, Result, Tree, TreeOptions};

use super::attrs::names;
use super::observer::Logged;
use super::sys::{self, AxElement};
use super::{lock, AxBackend};
use crate::id;
use crate::patch::{self, Dirty, Patched, Refresh, Scope};
use crate::value::AxValue;
use crate::walk::WalkParams;

/// What a cached snapshot is a snapshot of.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CacheKey {
    pid: Pid,
    window: Option<u32>,
    max_depth: Option<u32>,
    max_nodes: Option<u32>,
    visible_only: bool,
}

impl CacheKey {
    pub fn new(pid: Pid, window: Option<u32>, options: &TreeOptions) -> Self {
        Self {
            pid,
            window,
            max_depth: options.max_depth,
            max_nodes: options.max_nodes,
            visible_only: options.visible_only,
        }
    }
}

pub struct CacheEntry {
    pub key: CacheKey,
    /// The application's notification count this snapshot is up to date with.
    pub changes: u64,
    /// When the tree was last walked in full: the age bound counts from here, because a patch
    /// only repairs what the application reported.
    pub taken: Instant,
    pub tree: Arc<Tree>,
}

pub const CACHE_ENTRIES: usize = 8;

/// More dirty elements than this and a full walk is the cheaper answer.
const MAX_DIRTY: usize = 48;
/// How far up `AXParent` a notification about an element outside the snapshot is followed to
/// find an ancestor inside it.
const MAX_ANCESTORS: usize = 8;

fn node_at<'a>(root: &'a Element, position: &[u32]) -> Option<&'a Element> {
    position.iter().try_fold(root, |node, &i| node.children.get(i as usize))
}

impl AxBackend {
    /// Insert or replace a cache entry, evicting the oldest when full.
    pub(super) fn store(&self, entry: CacheEntry) {
        let mut cache = lock(&self.cache);
        cache.retain(|e| e.key != entry.key);
        if cache.len() >= CACHE_ENTRIES {
            if let Some(oldest) = (0..cache.len()).min_by_key(|&i| cache[i].taken) {
                cache.swap_remove(oldest);
            }
        }
        cache.push(entry);
    }

    /// The registered element a cached node's id refers to.
    fn element_of(&self, node: &Element) -> Option<AxElement> {
        let (slot, generation) = id::handle_of(node.id.as_ref()?.as_str())?;
        lock(&self.registry).get(slot, generation)
    }

    /// Turn logged notifications into the list of cached elements to re-read. `None` means
    /// the notifications do not bound what changed and the whole tree must be walked.
    fn plan(&self, cached: &Element, events: &[Logged]) -> Option<Vec<Dirty<AxElement>>> {
        // Where every element of the snapshot sits, by registry handle, and which are focused.
        let mut index: HashMap<(u32, u32), Vec<u32>> = HashMap::new();
        let mut focused: Vec<Vec<u32>> = Vec::new();
        let mut stack: Vec<(&Element, Vec<u32>)> = vec![(cached, Vec::new())];
        while let Some((node, position)) = stack.pop() {
            for (i, child) in node.children.iter().enumerate() {
                let mut at = position.clone();
                at.push(i as u32);
                stack.push((child, at));
            }
            if node.focused {
                focused.push(position.clone());
            }
            if let Some(handle) = node.id.as_ref().and_then(|i| id::handle_of(i.as_str())) {
                index.insert(handle, position);
            }
        }
        let locate = |element: &AxElement| -> Option<&Vec<u32>> {
            let handle = lock(&self.registry).lookup(element)?;
            index.get(&handle)
        };

        let mut dirty = Vec::new();
        let mut refocus = false;
        let mut seen: HashSet<(&AxElement, &str)> = HashSet::new();
        for (_, element, notification) in events {
            if !seen.insert((element, notification)) {
                continue;
            }
            match locate(element) {
                Some(position) => {
                    let role = &node_at(cached, position)?.role;
                    match patch::refresh_for(notification, role) {
                        Refresh::Full => return None,
                        Refresh::Node => {
                            refocus |= notification.starts_with("AXFocused")
                                || *notification == "AXMainWindowChanged";
                            dirty.push(Dirty {
                                position: position.clone(),
                                handle: element.clone(),
                                scope: Scope::Node,
                            });
                        }
                        Refresh::Subtree => {
                            dirty.push(Dirty {
                                position: position.clone(),
                                handle: element.clone(),
                                scope: Scope::Subtree,
                            });
                        }
                        Refresh::Parent => {
                            let (_, parent) = position.split_last()?;
                            let handle = self.element_of(node_at(cached, parent)?)?;
                            dirty.push(Dirty { position: parent.to_vec(), handle, scope: Scope::Subtree });
                        }
                    }
                }
                None => {
                    // Not in the snapshot: culled, or new. A destroyed element cannot be asked
                    // for its parent, and its going may have renumbered its siblings.
                    if *notification == "AXUIElementDestroyed"
                        || patch::refresh_for(notification, "") == Refresh::Full
                    {
                        return None;
                    }
                    refocus |= notification.starts_with("AXFocused");
                    // A notification about the application as a whole may name an element
                    // that is the application without being equal to the one the walk started
                    // from (AppKit's own element for `NSApp` is such a one).
                    element.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
                    let role = element.copy_attribute(&names().role).ok().and_then(|v| sys::decode(&v));
                    if role.map(AxValue::into_string).as_deref() == Some("AXApplication") {
                        let scope = match patch::refresh_for(notification, "AXApplication") {
                            Refresh::Node => Scope::Node,
                            _ => return None,
                        };
                        // In a window's snapshot nothing depends on the application's attributes.
                        if cached.role == "AXApplication" {
                            dirty.push(Dirty {
                                position: Vec::new(),
                                handle: self.element_of(cached)?,
                                scope,
                            });
                        }
                        continue;
                    }
                    let mut current = element.clone();
                    let mut found = None;
                    for _ in 0..MAX_ANCESTORS {
                        current.set_messaging_timeout(self.config.messaging_timeout.as_secs_f32());
                        let parent = current.copy_attribute(&names().parent).ok()?;
                        current = AxElement::from_cf(&parent)?;
                        if let Some(position) = locate(&current) {
                            found = Some(Dirty {
                                position: position.clone(),
                                handle: current.clone(),
                                scope: Scope::Subtree,
                            });
                            break;
                        }
                    }
                    dirty.push(found?);
                }
            }
            if dirty.len() > MAX_DIRTY {
                return None;
            }
        }
        if refocus {
            // Whatever held the focus before has lost it without a notification of its own.
            for position in focused {
                let handle = self.element_of(node_at(cached, &position)?)?;
                dirty.push(Dirty { position, handle, scope: Scope::Node });
            }
        }
        // Re-reading from the root down is just a walk.
        if dirty.iter().any(|d| d.position.is_empty() && d.scope == Scope::Subtree) {
            return None;
        }
        Some(dirty)
    }

    /// Bring a cached snapshot up to date by re-reading what `events` invalidated. `Ok(None)`
    /// means it cannot be done reliably and the caller should walk the whole tree.
    pub(super) fn patch(
        &self,
        pid: Pid,
        cached: &Tree,
        events: &[Logged],
        params: &WalkParams,
    ) -> Result<Option<(Element, Patched)>> {
        let Some(dirty) = self.plan(&cached.root, events) else { return Ok(None) };
        let source = self.source(pid, params.visible_only);
        let mut root = cached.root.clone();
        let path_of = |e: &Element| e.id.as_ref().and_then(|i| id::path_of(i.as_str())).map(str::to_owned);
        match patch::apply(&source, &mut root, dirty, params, path_of) {
            Ok(patched) => Ok(Some((root, patched))),
            Err(e @ Error::PermissionDenied(_)) => Err(e),
            // An element went away under the patch, or the application is slow: start over.
            Err(_) => Ok(None),
        }
    }
}
