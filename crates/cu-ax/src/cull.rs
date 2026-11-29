//! Visibility culling: deciding from frames alone whether an element can be on screen.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use cu_core::Rect;

/// Roles whose frame clips their descendants: nothing inside can be visible outside it.
///
/// Windows and sheets clip to their bounds; scroll areas clip their document. Other containers
/// (groups, toolbars, …) are deliberately absent: their children may legitimately overflow.
pub fn clips_children(role: &str) -> bool {
    matches!(role, "AXWindow" | "AXScrollArea" | "AXSheet")
}

/// Roles that may report which of their children are on screen (`AXVisibleChildren`,
/// `AXVisibleRows`). Only these are asked: every unsupported attribute in a request costs the
/// target application time, and almost every element in a tree is something else.
pub fn reports_visible_subset(role: &str) -> bool {
    matches!(
        role,
        "AXTable" | "AXOutline" | "AXList" | "AXBrowser" | "AXGrid" | "AXColumn" | "AXMenu" | "AXContentList"
    )
}

/// Whether an element with `frame` can be visible given the clip rectangle inherited from its
/// ancestors and the display bounds.
///
/// Elements without a frame, and elements with an empty one (many containers report zero
/// size), are kept: there is no evidence they are off screen, and their children may not be.
pub fn is_visible(frame: Option<&Rect>, clip: Option<&Rect>, screens: &[Rect]) -> bool {
    let Some(frame) = frame else { return true };
    if frame.is_empty() {
        return true;
    }
    if clip.is_some_and(|c| !c.intersects(frame)) {
        return false;
    }
    screens.is_empty() || screens.iter().any(|s| s.intersects(frame))
}

/// The clip rectangle that applies to the children of an element.
///
/// Returns the inherited clip unless the element [clips its children](clips_children), in which
/// case the clip narrows to the intersection with its frame. An empty intersection yields an
/// empty rect, which hides every framed descendant.
pub fn child_clip(role: &str, frame: Option<&Rect>, clip: Option<Rect>) -> Option<Rect> {
    let Some(frame) = frame.filter(|f| !f.is_empty() && clips_children(role)) else {
        return clip;
    };
    match clip {
        None => Some(*frame),
        Some(c) => Some(c.intersection(frame).unwrap_or(Rect::new(frame.x, frame.y, 0.0, 0.0))),
    }
}

/// Choose which children to descend into when only visible elements are wanted.
///
/// * If the element reports a non-empty `AXVisibleChildren`, exactly those are used.
/// * Otherwise, if it reports both `AXRows` and `AXVisibleRows` (tables, outlines), the rows that
///   are not visible are dropped from `AXChildren` — everything else (columns, headers) stays.
/// * Otherwise all children are returned and frame culling does the rest.
///
/// Each result carries the handle's index in the full `children` list (`None` if it is not in
/// it), which is what path ids are built from.
pub fn select_children<H: Eq + Hash>(
    children: Vec<H>,
    visible_children: Option<Vec<H>>,
    rows: Option<Vec<H>>,
    visible_rows: Option<Vec<H>>,
) -> Vec<(H, Option<u32>)> {
    if let Some(visible) = visible_children.filter(|v| !v.is_empty()) {
        if visible.len() == children.len() {
            // The common case: everything is visible, in order. Avoid hashing.
            if visible.iter().zip(&children).all(|(a, b)| a == b) {
                return children.into_iter().enumerate().map(|(i, h)| (h, Some(i as u32))).collect();
            }
        }
        let index: HashMap<&H, u32> = children.iter().enumerate().map(|(i, h)| (h, i as u32)).collect();
        let indices: Vec<Option<u32>> = visible.iter().map(|h| index.get(h).copied()).collect();
        return visible.into_iter().zip(indices).collect();
    }
    if let (Some(rows), Some(visible)) = (rows, visible_rows) {
        if visible.len() < rows.len() {
            let visible: HashSet<&H> = visible.iter().collect();
            let hidden: HashSet<&H> = rows.iter().filter(|r| !visible.contains(r)).collect();
            let keep: Vec<bool> = children.iter().map(|c| !hidden.contains(c)).collect();
            return children
                .into_iter()
                .enumerate()
                .zip(keep)
                .filter(|(_, keep)| *keep)
                .map(|((i, h), _)| (h, Some(i as u32)))
                .collect();
        }
    }
    children.into_iter().enumerate().map(|(i, h)| (h, Some(i as u32))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = Rect::new(0.0, 0.0, 1000.0, 800.0);

    #[test]
    fn frameless_and_empty_elements_are_kept() {
        assert!(is_visible(None, Some(&Rect::new(0.0, 0.0, 1.0, 1.0)), &[SCREEN]));
        assert!(is_visible(Some(&Rect::new(5000.0, 5000.0, 0.0, 10.0)), None, &[SCREEN]));
    }

    #[test]
    fn culls_against_screens() {
        let second = Rect::new(1000.0, 0.0, 500.0, 500.0);
        let on = Rect::new(990.0, 10.0, 50.0, 50.0);
        let off = Rect::new(100.0, 900.0, 50.0, 50.0);
        assert!(is_visible(Some(&on), None, &[SCREEN]));
        assert!(!is_visible(Some(&off), None, &[SCREEN]));
        assert!(is_visible(Some(&Rect::new(1200.0, 100.0, 10.0, 10.0)), None, &[SCREEN, second]));
        assert!(!is_visible(Some(&Rect::new(1200.0, 100.0, 10.0, 10.0)), None, &[SCREEN]));
        // No display information: only the clip can cull.
        assert!(is_visible(Some(&off), None, &[]));
        // Touching edges do not count as overlap.
        assert!(!is_visible(Some(&Rect::new(1000.0, 0.0, 10.0, 10.0)), None, &[SCREEN]));
    }

    #[test]
    fn culls_against_clip() {
        let clip = Rect::new(100.0, 100.0, 200.0, 200.0);
        assert!(is_visible(Some(&Rect::new(290.0, 290.0, 50.0, 50.0)), Some(&clip), &[SCREEN]));
        assert!(!is_visible(Some(&Rect::new(300.0, 100.0, 50.0, 50.0)), Some(&clip), &[SCREEN]));
        assert!(!is_visible(Some(&Rect::new(100.0, 2000.0, 50.0, 50.0)), Some(&clip), &[SCREEN]));
    }

    #[test]
    fn clip_narrows_only_through_clipping_roles() {
        let window = Rect::new(100.0, 100.0, 400.0, 400.0);
        let scroll = Rect::new(150.0, 150.0, 1000.0, 100.0);
        assert_eq!(child_clip("AXGroup", Some(&scroll), None), None);
        assert_eq!(child_clip("AXGroup", Some(&scroll), Some(window)), Some(window));
        assert_eq!(child_clip("AXWindow", Some(&window), None), Some(window));
        assert_eq!(
            child_clip("AXScrollArea", Some(&scroll), Some(window)),
            Some(Rect::new(150.0, 150.0, 350.0, 100.0))
        );
        assert_eq!(child_clip("AXScrollArea", None, Some(window)), Some(window));
        // A scroll area entirely outside its window hides everything inside it.
        let outside = Rect::new(900.0, 900.0, 10.0, 10.0);
        let c = child_clip("AXScrollArea", Some(&outside), Some(window)).unwrap();
        assert!(c.is_empty());
        assert!(!is_visible(Some(&Rect::new(900.0, 900.0, 5.0, 5.0)), Some(&c), &[SCREEN]));
    }

    #[test]
    fn only_collection_roles_are_asked_for_visible_subsets() {
        for role in ["AXTable", "AXOutline", "AXList", "AXBrowser"] {
            assert!(reports_visible_subset(role), "{role}");
        }
        for role in ["AXGroup", "AXStaticText", "AXWindow", "AXScrollArea", "AXButton", ""] {
            assert!(!reports_visible_subset(role), "{role}");
        }
    }

    #[test]
    fn child_selection() {
        let all = || vec!["header", "r0", "r1", "r2", "r3", "col"];
        let idx = |v: Vec<(&'static str, Option<u32>)>| v;
        // Nothing special reported: everything, indexed.
        assert_eq!(
            select_children(vec!["a", "b"], None, None, None),
            idx(vec![("a", Some(0)), ("b", Some(1))])
        );
        // An empty AXVisibleChildren is not trusted.
        assert_eq!(select_children(vec!["a"], Some(vec![]), None, None), idx(vec![("a", Some(0))]));
        // Visible children win, keeping their index in the full list; strangers get none.
        assert_eq!(
            select_children(all(), Some(vec!["r2", "r1", "ghost"]), None, None),
            idx(vec![("r2", Some(3)), ("r1", Some(2)), ("ghost", None)])
        );
        assert_eq!(
            select_children(vec!["a", "b"], Some(vec!["a", "b"]), None, None),
            idx(vec![("a", Some(0)), ("b", Some(1))])
        );
        assert_eq!(
            select_children(vec!["a", "b"], Some(vec!["b", "a"]), None, None),
            idx(vec![("b", Some(1)), ("a", Some(0))])
        );
        // Invisible rows are dropped; non-row children survive.
        assert_eq!(
            select_children(all(), None, Some(vec!["r0", "r1", "r2", "r3"]), Some(vec!["r1", "r2"])),
            idx(vec![("header", Some(0)), ("r1", Some(2)), ("r2", Some(3)), ("col", Some(5))])
        );
        // All rows visible: untouched.
        assert_eq!(
            select_children(vec!["r0"], None, Some(vec!["r0"]), Some(vec!["r0"])),
            idx(vec![("r0", Some(0))])
        );
    }
}
