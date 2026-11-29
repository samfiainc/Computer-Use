//! Visibility culling: deciding from frames alone whether an element can be on screen.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use cu_core::Rect;

/// Roles whose frame clips their descendants: nothing inside can be visible outside it.
///
/// Windows, sheets, popovers and drawers clip to their bounds; scroll areas and web areas clip
/// their document. Other containers (groups, toolbars, …) are deliberately absent: their
/// children may legitimately overflow.
pub fn clips_children(role: &str) -> bool {
    matches!(role, "AXWindow" | "AXScrollArea" | "AXSheet" | "AXWebArea" | "AXPopover" | "AXDrawer")
}

/// Roles that scroll their content: what they clip away is usually a long run of siblings
/// (rows, paragraphs), which is where reading only the structure first pays off.
pub fn scrolls_content(role: &str) -> bool {
    matches!(role, "AXScrollArea" | "AXWebArea")
}

/// Roles that are drawn in a window of their own although the accessibility tree hangs them
/// below another element: a sheet may be wider than the window it is attached to, a popover or
/// drawer sits beside it, an open menu (pop-up button, context menu, menu bar) drops out of it.
/// The clip inherited from their ancestors does not apply to them, only the screen does.
pub fn escapes_clip(role: &str) -> bool {
    matches!(role, "AXSheet" | "AXPopover" | "AXDrawer" | "AXMenu" | "AXMenuBar" | "AXWindow")
}

/// The clip rectangle an element of this role is tested against, given the one inherited from
/// its ancestors: `None` when the role [escapes it](escapes_clip).
pub fn effective_clip(role: &str, inherited: Option<Rect>) -> Option<Rect> {
    if escapes_clip(role) {
        None
    } else {
        inherited
    }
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

/// Choose which children to descend into for an element whose child list is too long to read
/// in full.
///
/// * When only visible elements are wanted and the element reports a visible subset
///   (`AXVisibleChildren`, else `AXVisibleRows`), that subset is used, followed by the header
///   if there is one. Their positions in the full list are unknown, so they carry no index.
/// * Otherwise the leading children are used, in order, with their indices.
///
/// Either way at most `cap` children are returned, and the flag says whether some were cut —
/// which is a truncation the caller has to report. `leading` are the first children of the
/// full list, and `more` says whether the list goes on beyond them.
pub fn select_from_large<H>(
    leading: Vec<H>,
    more: bool,
    visible_children: Option<Vec<H>>,
    visible_rows: Option<Vec<H>>,
    header: Option<H>,
    cap: usize,
) -> (Vec<(H, Option<u32>)>, bool) {
    let visible = visible_children.filter(|v| !v.is_empty()).or(visible_rows.filter(|v| !v.is_empty()));
    if let Some(mut visible) = visible {
        visible.extend(header);
        let cut = visible.len() > cap;
        visible.truncate(cap);
        return (visible.into_iter().map(|h| (h, None)).collect(), cut);
    }
    let cut = more || leading.len() > cap;
    let mut leading = leading;
    leading.truncate(cap);
    (leading.into_iter().enumerate().map(|(i, h)| (h, Some(i as u32))).collect(), cut)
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
    fn attached_surfaces_escape_the_window_clip() {
        let window = Rect::new(100.0, 100.0, 400.0, 300.0);
        // A sheet wider than its window, a popover beside it, a menu dropping below it.
        let sheet = Rect::new(50.0, 120.0, 500.0, 200.0);
        let popover = Rect::new(520.0, 150.0, 200.0, 100.0);
        let menu = Rect::new(300.0, 380.0, 150.0, 200.0);
        for (role, frame) in [("AXSheet", sheet), ("AXPopover", popover), ("AXMenu", menu)] {
            let clip = effective_clip(role, Some(window));
            assert_eq!(clip, None, "{role}");
            assert!(is_visible(Some(&frame), clip.as_ref(), &[SCREEN]), "{role}");
            // ... but they are still culled when off every screen.
            let off = Rect::new(5000.0, 0.0, 10.0, 10.0);
            assert!(!is_visible(Some(&off), clip.as_ref(), &[SCREEN]), "{role}");
        }
        // Sheets and popovers clip their own content to themselves, not to the window.
        assert_eq!(child_clip("AXSheet", Some(&sheet), effective_clip("AXSheet", Some(window))), Some(sheet));
        assert_eq!(child_clip("AXPopover", Some(&popover), None), Some(popover));
        // Ordinary content keeps the inherited clip.
        assert_eq!(effective_clip("AXButton", Some(window)), Some(window));
        assert!(!is_visible(Some(&popover), effective_clip("AXGroup", Some(window)).as_ref(), &[SCREEN]));
        assert!(
            scrolls_content("AXScrollArea") && scrolls_content("AXWebArea") && !scrolls_content("AXWindow")
        );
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
    fn large_lists_are_read_through_their_visible_part_or_capped() {
        let rows = |n: u32| (0..n).collect::<Vec<u32>>();
        // A table of 100 000 rows of which 40 are on screen: those, plus the header.
        let (kids, cut) =
            select_from_large(rows(513), true, None, Some((5000..5040).collect()), Some(999_999), 5000);
        assert_eq!(kids.len(), 41);
        assert!(!cut, "everything visible was kept");
        assert_eq!(kids[0], (5000, None), "visible rows carry no index");
        assert_eq!(kids[40], (999_999, None));
        // `AXVisibleChildren` wins over `AXVisibleRows`; empty lists are not trusted.
        let (kids, _) = select_from_large(rows(513), true, Some(vec![7, 8]), Some(vec![1]), None, 5000);
        assert_eq!(kids, [(7, None), (8, None)]);
        let (kids, cut) = select_from_large(rows(513), true, Some(vec![]), Some(vec![]), None, 100);
        assert_eq!((kids.len(), cut), (100, true));
        // More visible children than the cap allows is still a truncation.
        let (kids, cut) = select_from_large(rows(513), true, Some(rows(600)), None, None, 500);
        assert_eq!((kids.len(), cut), (500, true));
        // Nothing reported: the leading children, indexed, and flagged when the list goes on.
        let (kids, cut) = select_from_large(rows(5001), false, None, None, Some(1), 5000);
        assert_eq!((kids.len(), cut), (5000, true));
        assert_eq!(kids[4999], (4999, Some(4999)));
        let (kids, cut) = select_from_large(rows(600), false, None, None, None, 5000);
        assert_eq!((kids.len(), cut), (600, false), "a list that fits is not truncated");
        let (kids, cut) = select_from_large(rows(600), true, None, None, None, 5000);
        assert_eq!((kids.len(), cut), (600, true), "unless there is more that was never read");
        let (kids, cut) = select_from_large(Vec::<u32>::new(), false, None, None, None, 0);
        assert!(kids.is_empty() && !cut);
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
