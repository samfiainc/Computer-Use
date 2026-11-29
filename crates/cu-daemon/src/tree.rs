//! Making accessibility trees safe to put on the wire.
//!
//! Trees come from other applications, so their shape is not ours to trust: an app can expose
//! an arbitrarily deep hierarchy, and `cu_core::Element`'s derived `Clone`, `Drop`, `Debug`
//! and serde impls all recurse once per level. Before a tree or element leaves the daemon it
//! is cut to [`MAX_ELEMENT_DEPTH`](crate::codec::MAX_ELEMENT_DEPTH) levels below its root —
//! the depth both encodings carry — and the cut is reported through `Tree::truncated`. The cut
//! subtrees are dismantled iteratively, so not even dropping them recurses.
//!
//! Non-finite frames are cleared as well: JSON cannot carry NaN or infinity (serde writes
//! `null`, which then fails to decode as a number), and a frame that is not a number is not a
//! location. Both encodings get the same tree.

use cu_core::{Element, Tree};

use crate::codec::MAX_ELEMENT_DEPTH;

/// Drop a forest without recursion: each element is dropped only after its children have been
/// moved out.
pub(crate) fn dismantle(mut stack: Vec<Element>) {
    while let Some(mut element) = stack.pop() {
        stack.append(&mut element.children);
    }
}

/// Cut `root` so no element is more than `max_depth` levels below it, and clear non-finite
/// frames. Returns whether anything was cut.
pub(crate) fn bound_element(root: &mut Element, max_depth: u32) -> bool {
    clear_bad_frame(root);
    if max_depth == 0 {
        let cut = !root.children.is_empty();
        dismantle(std::mem::take(&mut root.children));
        return cut;
    }
    let mut cut = false;
    // One child iterator per open level; `stack.len()` is the depth of the children it yields.
    let mut stack = vec![root.children.iter_mut()];
    while let Some(level) = stack.last_mut() {
        let Some(child) = level.next() else {
            stack.pop();
            continue;
        };
        clear_bad_frame(child);
        if child.children.is_empty() {
            continue;
        }
        if stack.len() as u32 >= max_depth {
            cut = true;
            dismantle(std::mem::take(&mut child.children));
        } else {
            stack.push(child.children.iter_mut());
        }
    }
    cut
}

fn clear_bad_frame(e: &mut Element) {
    if e.frame.is_some_and(|f| ![f.x, f.y, f.width, f.height].iter().all(|v| v.is_finite())) {
        e.frame = None;
    }
}

/// [`bound_element`] at the wire limit, recording a cut in `truncated`.
pub(crate) fn bound_tree(tree: &mut Tree) {
    if bound_element(&mut tree.root, MAX_ELEMENT_DEPTH) {
        tree.truncated = true;
    }
}

/// [`bound_element`] at the wire limit, for a lone element (which has no `truncated` flag;
/// backends return those without children anyway).
pub(crate) fn bound_lone(element: &mut Element) {
    bound_element(element, MAX_ELEMENT_DEPTH);
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::Rect;

    fn chain(depth: usize) -> Element {
        let mut e = Element::new("leaf");
        for _ in 0..depth {
            let mut parent = Element::new("group");
            parent.children.push(e);
            e = parent;
        }
        e
    }

    fn depth(e: &Element) -> usize {
        e.iter().map(|(_, d)| d).max().unwrap_or(0)
    }

    #[test]
    fn cuts_at_the_limit_and_reports_it() {
        let mut shallow = chain(10);
        assert!(!bound_element(&mut shallow, 10));
        assert_eq!(depth(&shallow), 10);
        let mut deep = chain(11);
        assert!(bound_element(&mut deep, 10));
        assert_eq!(depth(&deep), 10);
        let mut flat = chain(3);
        assert!(bound_element(&mut flat, 0));
        assert_eq!(depth(&flat), 0);
    }

    #[test]
    fn a_tree_far_deeper_than_the_stack_allows_is_cut_without_recursing() {
        // Building, cutting and dropping a million levels on a small stack: nothing recurses.
        std::thread::Builder::new()
            .stack_size(256 << 10)
            .spawn(|| {
                let mut t = Tree { pid: 1, app_name: "x".into(), root: chain(1_000_000), truncated: false };
                bound_tree(&mut t);
                assert!(t.truncated);
                assert_eq!(depth(&t.root), MAX_ELEMENT_DEPTH as usize);
                dismantle(vec![std::mem::take(&mut t.root)]);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn non_finite_frames_are_cleared_everywhere() {
        let mut root = chain(3);
        root.frame = Some(Rect::new(f64::NAN, 0.0, 1.0, 1.0));
        root.children[0].children[0].frame = Some(Rect::new(0.0, 0.0, f64::INFINITY, 1.0));
        root.children[0].frame = Some(Rect::new(1.0, 2.0, 3.0, 4.0));
        bound_element(&mut root, 100);
        assert_eq!(root.frame, None);
        assert_eq!(root.children[0].frame, Some(Rect::new(1.0, 2.0, 3.0, 4.0)));
        assert_eq!(root.children[0].children[0].frame, None);
    }
}
