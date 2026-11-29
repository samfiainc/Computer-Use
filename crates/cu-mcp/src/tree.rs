//! Compact, token-cheap text rendering of accessibility trees, with numeric element indices.
//!
//! ```text
//! MockApp (pid 4242): 4 elements; coordinates are screenshot #1 pixels
//! [1] application "MockApp"
//!   [2] window "Mock Window" @160,160 480x320
//!     [3] textfield "Name" value="" @240,272 160x19
//!     [4] button "OK" @240,320 64x24
//! ```
//!
//! `[n]` indices can be passed wherever a tool takes an `element`. Unlabelled layout groups are
//! elided (their children are promoted) to save tokens. Indices are assigned in pre-order over the
//! non-elided elements that have a backend handle, so `get_ui_tree` and `find_elements` agree as
//! long as the UI has not changed in between.

use std::fmt::Write as _;

use cu_core::{Element, ElementId, Rect, Tree};

use crate::coords::Mapping;

/// An element addressable by index.
#[derive(Debug, Clone, PartialEq)]
pub struct Indexed {
    pub id: ElementId,
    /// Frame in global points when the tree was read.
    pub frame: Option<Rect>,
}

/// Lower-case role without the `AX` prefix (`AXTextField` → `textfield`).
pub fn short_role(role: &str) -> String {
    role.strip_prefix("AX").unwrap_or(role).to_ascii_lowercase()
}

fn elided(e: &Element) -> bool {
    matches!(e.role.as_str(), "AXGroup" | "AXUnknown" | "AXLayoutItem")
        && e.label().is_none()
        && e.identifier.is_none()
        && !e.focused
        && e.actions.iter().all(|a| a == "AXScrollToVisible" || a == "AXShowMenu")
}

/// Visit the tree in pre-order with elision applied: `f(element, depth, index)`. `assign`
/// chooses the index of each element that has a backend handle.
fn walk_with<'a>(
    e: &'a Element,
    depth: usize,
    assign: &mut dyn FnMut(&ElementId) -> usize,
    f: &mut dyn FnMut(&'a Element, usize, Option<usize>),
) {
    if elided(e) {
        for c in &e.children {
            walk_with(c, depth, assign, f);
        }
        return;
    }
    let idx = e.id.as_ref().map(&mut *assign);
    f(e, depth, idx);
    for c in &e.children {
        walk_with(c, depth + 1, assign, f);
    }
}

/// [`walk_with`] numbering elements 1, 2, 3… in visiting order.
fn walk<'a>(
    e: &'a Element,
    depth: usize,
    next: &mut usize,
    f: &mut dyn FnMut(&'a Element, usize, Option<usize>),
) {
    walk_with(
        e,
        depth,
        &mut |_| {
            *next += 1;
            *next
        },
        f,
    );
}

/// One rendered element of a tree listing.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub depth: usize,
    /// The element's index, when it has a backend handle.
    pub index: Option<usize>,
    /// The line without indentation or index (`button "OK" @240,320 64x24`).
    pub text: String,
    pub id: Option<ElementId>,
    /// Frame in global points.
    pub frame: Option<Rect>,
}

/// Render every non-elided element as a [`Line`], asking `assign` for each element's index.
/// Passing an assigner that remembers ids keeps indices stable across calls while the UI changes.
pub fn lines(tree: &Tree, mapping: &Mapping, assign: &mut dyn FnMut(&ElementId) -> usize) -> Vec<Line> {
    let mut out = Vec::new();
    walk_with(&tree.root, 0, assign, &mut |e, depth, index| {
        let mut text = String::new();
        element_line(e, None, mapping, &mut text);
        out.push(Line { depth, index, text, id: e.id.clone(), frame: e.frame });
    });
    out
}

fn clip(s: &str, max: usize, out: &mut String) {
    for (n, ch) in s.chars().enumerate() {
        if n == max {
            out.push('…');
            return;
        }
        match ch {
            '"' => out.push_str("\\\""),
            '\n' | '\r' | '\t' => out.push(' '),
            c => out.push(c),
        }
    }
}

/// One element as a single line (no indentation or trailing newline).
pub fn element_line(e: &Element, idx: Option<usize>, mapping: &Mapping, out: &mut String) {
    if let Some(i) = idx {
        let _ = write!(out, "[{i}] ");
    }
    out.push_str(&short_role(&e.role));
    if let Some(sub) = &e.subrole {
        out.push(':');
        out.push_str(&short_role(sub));
    }
    let label = [&e.title, &e.description].into_iter().filter_map(|s| s.as_deref()).find(|s| !s.is_empty());
    if let Some(l) = label {
        out.push_str(" \"");
        clip(l, 80, out);
        out.push('"');
    }
    if let Some(v) = &e.value {
        if label != Some(v.as_str()) && (e.role.contains("Text") || e.role.contains("Field") || !v.is_empty())
        {
            out.push_str(" value=\"");
            clip(v, 80, out);
            out.push('"');
        }
    }
    if let Some(id) = &e.identifier {
        out.push_str(" #");
        clip(id, 40, out);
    }
    if let Some(f) = &e.frame {
        let r = mapping.rect_to_pixels(f);
        let _ = write!(out, " @{},{} {}x{}", r.x.round(), r.y.round(), r.width.round(), r.height.round());
    }
    if e.focused {
        out.push_str(" focused");
    }
    if e.selected {
        out.push_str(" selected");
    }
    if !e.enabled {
        out.push_str(" disabled");
    }
}

/// Render the whole tree. Returns the text and the index table (`table[i - 1]` is index `i`).
pub fn render(tree: &Tree, mapping: &Mapping, coords_label: &str) -> (String, Vec<Indexed>) {
    let mut body = String::with_capacity(64 * 32);
    let mut table = Vec::new();
    let mut count = 0usize;
    walk(&tree.root, 0, &mut 0, &mut |e, depth, idx| {
        count += 1;
        for _ in 0..depth {
            body.push_str("  ");
        }
        element_line(e, idx, mapping, &mut body);
        body.push('\n');
        if let (Some(_), Some(id)) = (idx, &e.id) {
            table.push(Indexed { id: id.clone(), frame: e.frame });
        }
    });
    let mut text =
        format!("{} (pid {}): {count} elements; coordinates are {coords_label}", tree.app_name, tree.pid);
    if tree.truncated {
        text.push_str("; TRUNCATED (raise max_nodes/max_depth or target a window)");
    }
    text.push('\n');
    text.push_str(&body);
    (text, table)
}

/// What [`find_with`] returns: the matching lines, the number of matches, and every indexed
/// element as `(index, id, frame)`.
pub(crate) type Found = (String, usize, Vec<(usize, ElementId, Option<Rect>)>);

/// Like [`find`], with a caller-supplied predicate and index assigner. Also returns every
/// indexed element (matching or not) so the caller can keep its index table current.
pub(crate) fn find_with(
    tree: &Tree,
    limit: usize,
    mapping: &Mapping,
    assign: &mut dyn FnMut(&ElementId) -> usize,
    keep: &dyn Fn(&Element) -> bool,
) -> Found {
    let mut lines = String::new();
    let mut seen = Vec::new();
    let mut matches = 0usize;
    walk_with(&tree.root, 0, assign, &mut |e, _, idx| {
        if let (Some(i), Some(id)) = (idx, &e.id) {
            seen.push((i, id.clone(), e.frame));
        }
        if keep(e) {
            matches += 1;
            if matches <= limit {
                element_line(e, idx, mapping, &mut lines);
                lines.push('\n');
            }
        }
    });
    (lines, matches, seen)
}

/// What to look for in [`find`].
#[derive(Debug, Clone, Default)]
pub struct Query<'a> {
    /// Case-insensitive substring of title, description, value, or identifier.
    pub text: Option<&'a str>,
    /// Role or subrole, with or without `AX`, case-insensitive (`button`, `AXTextField`).
    pub role: Option<&'a str>,
}

impl Query<'_> {
    pub fn matches(&self, e: &Element) -> bool {
        if let Some(role) = self.role {
            let want = short_role(role);
            if short_role(&e.role) != want && e.subrole.as_deref().map(short_role) != Some(want) {
                return false;
            }
        }
        if let Some(text) = self.text {
            let needle = text.to_lowercase();
            let hit = [&e.title, &e.description, &e.value, &e.identifier]
                .into_iter()
                .filter_map(|s| s.as_deref())
                .any(|s| s.to_lowercase().contains(&needle));
            if !hit {
                return false;
            }
        }
        true
    }
}

/// Find matching elements. Returns matching lines (with the same indices [`render`] would give),
/// the number of matches, and the full index table.
pub fn find(
    tree: &Tree,
    query: &Query<'_>,
    limit: usize,
    mapping: &Mapping,
) -> (String, usize, Vec<Indexed>) {
    let mut lines = String::new();
    let mut table = Vec::new();
    let mut matches = 0usize;
    walk(&tree.root, 0, &mut 0, &mut |e, _, idx| {
        if let (Some(_), Some(id)) = (idx, &e.id) {
            table.push(Indexed { id: id.clone(), frame: e.frame });
        }
        if query.matches(e) {
            matches += 1;
            if matches <= limit {
                element_line(e, idx, mapping, &mut lines);
                lines.push('\n');
            }
        }
    });
    (lines, matches, table)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cu_core::mock::MockComputer;
    use cu_core::{Accessibility, TreeOptions};

    fn mock_tree() -> Tree {
        MockComputer::new().tree(&TreeOptions::default()).unwrap()
    }

    #[test]
    fn renders_compact_tree() {
        let m = Mapping { id: 1, bounds: Rect::new(0.0, 0.0, 1280.0, 800.0), width: 1024, height: 640 };
        let (text, table) = render(&mock_tree(), &m, "screenshot #1 pixels");
        let expected = "MockApp (pid 4242): 4 elements; coordinates are screenshot #1 pixels\n\
                        [1] application \"MockApp\"\n  [2] window \"Mock Window\" @160,160 480x320\n    \
                        [3] textfield \"Name\" value=\"\" @240,272 160x19\n    [4] button \"OK\" @240,320 64x24\n";
        assert_eq!(text, expected);
        assert_eq!(table.len(), 4);
        assert_eq!(table[3].id.as_str(), "mock:ok");
    }

    #[test]
    fn elides_unlabelled_groups_and_finds() {
        let mut tree = mock_tree();
        let window = tree.root.children.pop().unwrap();
        let mut group = Element::new("AXGroup");
        group.id = Some(ElementId::new("g"));
        group.children = vec![window];
        tree.root.children.push(group);
        let (text, table) = render(&tree, &Mapping::IDENTITY, "points");
        assert!(!text.contains("group"));
        assert_eq!(table.len(), 4);

        let q = Query { text: Some("ok"), role: Some("AXButton") };
        let (lines, n, table2) = find(&tree, &q, 10, &Mapping::IDENTITY);
        assert_eq!(n, 1);
        assert_eq!(lines, "[4] button \"OK\" @300,400 80x30\n");
        assert_eq!(table, table2);
        assert_eq!(find(&tree, &Query { text: Some("name"), role: None }, 10, &Mapping::IDENTITY).1, 1);
        assert_eq!(find(&tree, &Query { text: None, role: Some("textfield") }, 10, &Mapping::IDENTITY).1, 1);
    }
}
