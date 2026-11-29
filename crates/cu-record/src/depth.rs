//! Bounding accessibility-tree depth.
//!
//! Trees come from other applications, and `cu_core::Element`'s derived `Clone`, `Drop` and
//! serde impls recurse once per level. Stored trees are therefore cut to [`MAX_TREE_DEPTH`]
//! levels (the cut is recorded in `Tree::truncated`), and loading accepts JSON up to that depth
//! — well beyond serde_json's default recursion limit of 128 levels, which refused any tree
//! deeper than about 60 elements — by decoding deep files on a thread with a large stack.

use cu_core::{Element, Tree};
use serde::de::DeserializeOwned;

/// Deepest element nesting (levels below the root) a stored tree keeps. Matches the daemon's
/// wire limit, so a tree that crossed the daemon is stored whole.
pub const MAX_TREE_DEPTH: usize = 512;

/// Deepest JSON nesting a tree blob may have: two levels per element plus the `Tree` around it.
const MAX_TREE_JSON_NESTING: usize = 2 * MAX_TREE_DEPTH + 16;

/// Stack for decoding JSON deeper than serde_json's default limit: its derived deserializers
/// take several KiB of stack per element level in unoptimised builds.
const DEEP_JSON_STACK: usize = 32 << 20;

/// Drop a forest without recursion.
pub(crate) fn dismantle(mut stack: Vec<Element>) {
    while let Some(mut e) = stack.pop() {
        stack.append(&mut e.children);
    }
}

/// Deepest level below `root` (0 for a leaf), without recursion.
pub(crate) fn depth_of(root: &Element) -> usize {
    root.iter().map(|(_, d)| d).max().unwrap_or(0)
}

/// Cut `tree` to [`MAX_TREE_DEPTH`] in place, without recursion, marking it truncated if
/// anything was cut.
pub(crate) fn bound_tree(tree: &mut Tree) {
    let mut cut = false;
    let mut stack = vec![tree.root.children.iter_mut()];
    while let Some(level) = stack.last_mut() {
        let Some(child) = level.next() else {
            stack.pop();
            continue;
        };
        if child.children.is_empty() {
            continue;
        }
        if stack.len() >= MAX_TREE_DEPTH {
            cut = true;
            dismantle(std::mem::take(&mut child.children));
        } else {
            stack.push(child.children.iter_mut());
        }
    }
    tree.truncated |= cut;
}

/// A copy of `tree` cut to [`MAX_TREE_DEPTH`], built without recursion (for callers that only
/// have a reference to a tree that is too deep).
pub(crate) fn bounded_copy(tree: &Tree) -> Tree {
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
    let mut cut = false;
    let mut stack: Vec<(&Element, usize, Element)> = vec![(&tree.root, 0, shallow(&tree.root))];
    let root = loop {
        let depth = stack.len() - 1;
        let Some((src, next, _)) = stack.last_mut() else { unreachable!("the root is popped last") };
        if *next < src.children.len() && depth < MAX_TREE_DEPTH {
            let child = &src.children[*next];
            *next += 1;
            stack.push((child, 0, shallow(child)));
            continue;
        }
        cut |= depth >= MAX_TREE_DEPTH && !src.children.is_empty();
        let (_, _, built) = stack.pop().unwrap_or_else(|| unreachable!());
        match stack.last_mut() {
            Some((_, _, parent)) => parent.children.push(built),
            None => break built,
        }
    };
    Tree { pid: tree.pid, app_name: tree.app_name.clone(), root, truncated: tree.truncated || cut }
}

/// Maximum `[`/`{` nesting of a JSON text, ignoring brackets in strings.
fn json_nesting(bytes: &[u8]) -> usize {
    let (mut depth, mut max, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for &b in bytes {
        if in_string {
            match (escaped, b) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                max = max.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

/// Parse a tree blob: the fast path, then — only for files nested deeper than serde_json's
/// default limit and within [`MAX_TREE_DEPTH`] — an unlimited parse on a large stack.
pub(crate) fn tree_from_json<T: DeserializeOwned + Send>(bytes: &[u8]) -> Result<T, String> {
    match serde_json::from_slice(bytes) {
        Ok(t) => Ok(t),
        Err(e) if e.to_string().starts_with("recursion limit exceeded") => {
            let nesting = json_nesting(bytes);
            if nesting > MAX_TREE_JSON_NESTING {
                return Err(format!(
                    "nested {nesting} levels deep, more than a tree of {MAX_TREE_DEPTH} levels"
                ));
            }
            std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .name("cu-record-deep-json".into())
                    .stack_size(DEEP_JSON_STACK)
                    .spawn_scoped(scope, || {
                        let mut de = serde_json::Deserializer::from_slice(bytes);
                        de.disable_recursion_limit();
                        let t = T::deserialize(&mut de).map_err(|e| e.to_string())?;
                        de.end().map_err(|e| e.to_string())?;
                        Ok(t)
                    })
                    .map_err(|e| format!("cannot start the deep JSON decoder: {e}"))?
                    .join()
                    .unwrap_or_else(|_| Err("deep JSON decoder failed".into()))
            })
        }
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(n: usize) -> Element {
        let mut e = Element::new("leaf");
        for i in 0..n {
            let mut p = Element::new("group");
            p.title = Some(format!("{i}"));
            p.children = vec![e, Element::new("sibling")];
            e = p;
        }
        e
    }

    fn tree(n: usize) -> Tree {
        Tree { pid: 1, app_name: "a".into(), root: chain(n), truncated: false }
    }

    #[test]
    fn cut_and_copy_agree() {
        for n in [0, 5, MAX_TREE_DEPTH, MAX_TREE_DEPTH + 1, MAX_TREE_DEPTH + 300] {
            let original = tree(n);
            let copy = bounded_copy(&original);
            let mut cut = tree(n);
            bound_tree(&mut cut);
            assert_eq!(depth_of(&cut.root), n.min(MAX_TREE_DEPTH), "{n}");
            assert_eq!(cut.truncated, n > MAX_TREE_DEPTH, "{n}");
            assert!(copy == cut, "{n}");
            if n <= MAX_TREE_DEPTH {
                assert!(copy == original, "{n}");
            }
            dismantle(vec![original.root, copy.root, cut.root]);
        }
    }

    #[test]
    fn deep_json_loads_up_to_the_limit_and_is_refused_beyond() {
        let deep = tree(MAX_TREE_DEPTH);
        let json = serde_json::to_vec(&deep).unwrap();
        assert!(serde_json::from_slice::<Tree>(&json).is_err(), "deeper than serde_json's default");
        let back: Tree = tree_from_json(&json).unwrap();
        assert!(back == deep);
        let deeper = tree(MAX_TREE_DEPTH + 20);
        let too_deep = serde_json::to_vec(&deeper).unwrap();
        dismantle(vec![deeper.root]);
        assert!(tree_from_json::<Tree>(&too_deep).unwrap_err().contains("levels deep"));
        dismantle(vec![deep.root, back.root]);
    }

    #[test]
    fn a_million_levels_are_cut_without_recursing() {
        std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(|| {
                let mut t =
                    Tree { pid: 1, app_name: "a".into(), root: Element::new("leaf"), truncated: false };
                for _ in 0..1_000_000 {
                    let mut p = Element::new("g");
                    p.children.push(std::mem::take(&mut t.root));
                    t.root = p;
                }
                let copy = bounded_copy(&t);
                bound_tree(&mut t);
                assert!(t.truncated && copy.truncated);
                dismantle(vec![std::mem::take(&mut t.root), copy.root]);
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
