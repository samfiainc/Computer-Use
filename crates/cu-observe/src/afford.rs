//! "What can I do here": a few lines that orient an agent before it reads the element list.
//!
//! ```text
//! modal: sheet — the window behind it does not respond until it is dismissed
//! default: [14] button "Save" (Return) · cancel: [13] button "Cancel" (Escape)
//! type in: [11] textfield "Save As:" (focused), [12] textfield "Tags:"
//! selected: [19] row "Appearance"
//! menus: File, Edit, View, Window, Help
//! scroll: outline "sidebar": rows 1–19 of 28 · scroll down for 9 more
//! ```
//!
//! Everything here is derived from the pruned tree and the marks; nothing is asked of the
//! backend. The default button is a guess — `cu_core::Element` has no `AXDefaultButton` — made
//! from an affirmative label (`OK`, `Save`, ...) first, then from the macOS convention: inside a
//! sheet or dialog, the right-most button of the bottom row unless it reads like a refusal;
//! elsewhere only a button whose label is an unmistakable submit verb next to a text input.
//! On Windows, where `Cancel` sits right of `OK`, the label rule decides and the convention
//! declines rather than pick the refusal.

use std::ops::Range;

use cu_core::Element;
use serde::{Deserialize, Serialize};

use crate::marks::{Mark, Source};
use crate::prune::is_hint;
use crate::role::{short_role, Interaction, Kind};

/// The frontmost modal surface: a sheet, a dialog, or an open menu.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Modal {
    /// Pre-order node positions (as in [`Mark::node`]) inside the surface.
    pub nodes: Range<usize>,
    pub kind: Kind,
    pub label: Option<String>,
}

/// Find the modal surface that currently takes input, if any: the last sheet, dialog or open
/// menu in pre-order (a menu opened from a sheet wins over the sheet).
pub(crate) fn modal_range(root: &Element) -> Option<Modal> {
    fn walk(e: &Element, node: &mut usize, best: &mut Option<Modal>) {
        let here = *node;
        *node += 1;
        let kind = Kind::of(e);
        for c in &e.children {
            walk(c, node, best);
        }
        let modal =
            matches!(kind, Kind::Sheet | Kind::Dialog) || (kind == Kind::Menu && !e.children.is_empty());
        // Children are visited first, so an inner surface is already recorded; only a later
        // (or first) surface replaces it.
        if modal && best.as_ref().is_none_or(|b| b.nodes.start < here && b.nodes.end <= here) {
            *best = Some(Modal { nodes: here..*node, kind, label: e.label().map(str::to_owned) });
        }
    }
    let mut best = None;
    let mut node = 0;
    walk(root, &mut node, &mut best);
    best
}

const AFFIRMATIVE: [&str; 28] = [
    "ok", "save", "open", "done", "continue", "allow", "yes", "replace", "print", "send", "submit",
    "sign in", "log in", "next", "install", "unlock", "apply", "create", "add", "confirm", "choose",
    "export", "import", "connect", "join", "update", "restart", "search",
];

const NEGATIVE: [&str; 12] = [
    "cancel",
    "don't save",
    "don’t save",
    "close",
    "no",
    "not now",
    "later",
    "dismiss",
    "deny",
    "don't allow",
    "don’t allow",
    "back",
];

/// Labels that mean "submit" even outside a dialog.
const SUBMIT: [&str; 9] = ["ok", "save", "submit", "sign in", "log in", "continue", "next", "done", "send"];

fn label_in(m: &Mark, set: &[&str]) -> bool {
    m.label.as_deref().is_some_and(|l| {
        let l = l.trim().trim_end_matches(['…', '.']).to_lowercase();
        set.contains(&l.as_str())
    })
}

fn buttons<'a>(marks: &'a [Mark], scope: &'a Option<Range<usize>>) -> impl Iterator<Item = &'a Mark> {
    marks.iter().filter(move |m| {
        m.kind == Kind::Button
            && m.source == Source::Ax
            && m.label.is_some()
            && match (scope, m.node) {
                (Some(r), Some(n)) => r.contains(&n),
                (Some(_), None) => false,
                (None, _) => true,
            }
    })
}

/// Bottom-most, then right-most.
fn bottom_right<'a>(candidates: impl Iterator<Item = &'a Mark>) -> Option<&'a Mark> {
    candidates.filter(|m| m.frame.is_some()).max_by(|a, b| {
        let (fa, fb) = (a.frame.unwrap_or_default(), b.frame.unwrap_or_default());
        // Buttons within 12 points vertically are on the same row.
        let row = |y: f64| (y / 12.0).round();
        row(fa.y).total_cmp(&row(fb.y)).then(fa.x.total_cmp(&fb.x))
    })
}

/// The index of the likely default button; see the [module docs](self) for the rules.
pub(crate) fn primary_button(marks: &[Mark], modal: Option<Range<usize>>) -> Option<u32> {
    let enabled = |m: &&Mark| !m.states.disabled;
    if modal.is_some() {
        if let Some(m) =
            bottom_right(buttons(marks, &modal).filter(enabled).filter(|m| label_in(m, &AFFIRMATIVE)))
        {
            return Some(m.index);
        }
        // Convention: the default button is the right-most of the bottom row.
        return bottom_right(buttons(marks, &modal))
            .filter(|m| !label_in(m, &NEGATIVE) && !m.states.disabled)
            .map(|m| m.index);
    }
    if !marks.iter().any(|m| m.interaction == Interaction::Edit) {
        return None;
    }
    bottom_right(buttons(marks, &modal).filter(enabled).filter(|m| label_in(m, &SUBMIT))).map(|m| m.index)
}

/// What an agent can do in the current state, in a form that renders to a few lines.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Affordances {
    /// A sheet, dialog or open menu is taking input (`sheet`, `dialog "Sign in"`, `menu`);
    /// everything else in the window is inert until it is dismissed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal: Option<String>,
    /// Mark index of the likely default button (what Return would press). A guess; see the
    /// [module docs](self).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<u32>,
    /// Mark index of the button that dismisses the modal (what Escape would press).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel: Option<u32>,
    /// Marks that accept typed text, focused first, then in reading order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_inputs: Vec<u32>,
    /// Selected rows, tabs, radio buttons and cells: where the app currently "is".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<u32>,
    /// Titles of the menu bar's menus (the Apple menu excluded).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub menus: Vec<String>,
    /// One line per scrolling region with content out of view, e.g.
    /// `table "Files": rows 40–60 of 10,000 · scroll up for 39 more, down for 9,940 more`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scroll: Vec<String>,
}

/// Cap on the marks listed per line.
const MAX_LISTED: usize = 6;

impl Affordances {
    /// Derive the summary from a pruned tree and the marks extracted from it.
    pub fn of(tree: Option<&Element>, marks: &[Mark]) -> Affordances {
        let modal = tree.and_then(modal_range);
        let scope = modal.as_ref().map(|m| m.nodes.clone());
        let in_scope = |m: &&Mark| match (&scope, m.node) {
            (Some(r), Some(n)) => r.contains(&n),
            (Some(_), None) => false,
            (None, _) => true,
        };
        let mut a = Affordances {
            modal: modal.as_ref().map(|m| {
                let name = Kind::name(m.kind).unwrap_or("dialog");
                match &m.label {
                    Some(l) => format!("{name} {l:?}"),
                    None => name.to_owned(),
                }
            }),
            ..Default::default()
        };
        let is_menu = modal.as_ref().is_some_and(|m| m.kind == Kind::Menu);
        if !is_menu {
            a.primary = primary_button(marks, scope.clone());
            if scope.is_some() {
                a.cancel = buttons(marks, &scope)
                    .find(|m| label_in(m, &NEGATIVE) && Some(m.index) != a.primary)
                    .map(|m| m.index);
            }
        }
        let editable =
            |m: &&Mark| m.interaction == Interaction::Edit && !m.states.disabled && m.source != Source::Ocr;
        a.text_inputs = marks.iter().filter(in_scope).filter(editable).map(|m| m.index).collect();
        if let Some(f) = marks.iter().filter(in_scope).filter(editable).find(|m| m.states.focused) {
            a.text_inputs.retain(|&i| i != f.index);
            a.text_inputs.insert(0, f.index);
        }
        a.selected = marks
            .iter()
            .filter(in_scope)
            .filter(|m| {
                m.states.selected && matches!(m.kind, Kind::Row | Kind::Tab | Kind::Radio | Kind::Cell)
            })
            .map(|m| m.index)
            .collect();
        a.menus = marks
            .iter()
            .filter(|m| m.kind == Kind::MenuBarItem)
            .filter_map(|m| m.label.clone())
            .filter(|l| l != "Apple")
            .collect();
        if let Some(root) = tree {
            collect_scroll(root, &mut a.scroll);
        }
        a
    }

    /// True when there is nothing to say.
    pub fn is_empty(&self) -> bool {
        *self == Affordances::default()
    }

    /// Render as a few lines (empty when [`Affordances::is_empty`]). `marks` supplies the roles
    /// and labels of the indices.
    pub fn render(&self, marks: &[Mark]) -> String {
        let describe = |i: u32| match crate::marks::get(marks, i) {
            Some(m) => {
                let mut s = format!("[{i}] {}", m.role);
                if let Some(l) = &m.label {
                    let mut l = l.replace(['\n', '\r', '\t'], " ");
                    crate::prune::truncate_in_place(&mut l, 40);
                    s.push_str(&format!(" {l:?}"));
                }
                if m.states.focused {
                    s.push_str(" (focused)");
                }
                s
            }
            None => format!("[{i}]"),
        };
        let list = |indices: &[u32]| {
            let mut s = indices.iter().take(MAX_LISTED).map(|&i| describe(i)).collect::<Vec<_>>().join(", ");
            if indices.len() > MAX_LISTED {
                s.push_str(&format!(", … {} more", indices.len() - MAX_LISTED));
            }
            s
        };
        let mut out = String::new();
        if let Some(m) = &self.modal {
            let what = if m.starts_with("menu") {
                "pick an item or press Escape to close it"
            } else {
                "the window behind it does not respond until it is dismissed"
            };
            out.push_str(&format!("modal: {m} — {what}\n"));
        }
        let keys = self.modal.is_some();
        match (self.primary, self.cancel) {
            (None, None) => {}
            (p, c) => {
                let mut parts = Vec::new();
                if let Some(p) = p {
                    parts.push(format!("default: {}{}", describe(p), if keys { " (Return)" } else { "" }));
                }
                if let Some(c) = c {
                    parts.push(format!("cancel: {} (Escape)", describe(c)));
                }
                out.push_str(&parts.join(" · "));
                out.push('\n');
            }
        }
        if !self.text_inputs.is_empty() {
            out.push_str(&format!("type in: {}\n", list(&self.text_inputs)));
        }
        if !self.selected.is_empty() {
            out.push_str(&format!("selected: {}\n", list(&self.selected)));
        }
        if !self.menus.is_empty() {
            out.push_str(&format!("menus: {}\n", self.menus.join(", ")));
        }
        for s in &self.scroll {
            out.push_str(&format!("scroll: {s}\n"));
        }
        out
    }
}

/// One line per scroll summary in the pruned tree, prefixed with the container it describes.
fn collect_scroll(e: &Element, out: &mut Vec<String>) {
    for c in &e.children {
        if is_hint(c) {
            let mut name = short_role(&e.role, e.subrole.as_deref()).into_owned();
            if let Some(l) = e.label() {
                let mut l = l.to_owned();
                crate::prune::truncate_in_place(&mut l, 40);
                name.push_str(&format!(" {l:?}"));
            }
            out.push(format!("{name}: {}", c.title.as_deref().unwrap_or_default()));
        } else {
            collect_scroll(c, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::marks::{extract, MarkOptions};
    use cu_core::Rect;

    fn el(role: &str, title: &str, frame: (f64, f64, f64, f64)) -> Element {
        let mut e = Element::new(role);
        if !title.is_empty() {
            e.title = Some(title.into());
        }
        e.frame = Some(Rect::new(frame.0, frame.1, frame.2, frame.3));
        e
    }

    fn sheet_window() -> Element {
        let mut sheet = el("AXSheet", "", (100.0, 100.0, 400.0, 200.0));
        sheet.children = vec![
            el("AXTextField", "Save As:", (120.0, 120.0, 300.0, 22.0)),
            el("AXButton", "Delete", (120.0, 260.0, 80.0, 24.0)),
            el("AXButton", "Cancel", (320.0, 260.0, 80.0, 24.0)),
            el("AXButton", "Save", (410.0, 262.0, 80.0, 24.0)),
        ];
        let mut window = el("AXWindow", "Untitled", (0.0, 0.0, 600.0, 400.0));
        window.children = vec![el("AXButton", "Bold", (10.0, 10.0, 30.0, 20.0)), sheet];
        window
    }

    #[test]
    fn sheet_is_modal_with_default_and_cancel() {
        let tree = sheet_window();
        let marks = extract(&tree, &MarkOptions::default());
        let a = Affordances::of(Some(&tree), &marks);
        assert_eq!(a.modal.as_deref(), Some("sheet"));
        let label = |i: Option<u32>| crate::marks::get(&marks, i.unwrap()).unwrap().label.clone().unwrap();
        assert_eq!(label(a.primary), "Save");
        assert_eq!(label(a.cancel), "Cancel");
        // Only the sheet's own field is offered; "Bold" is behind the sheet.
        assert_eq!(a.text_inputs.len(), 1);
        let text = a.render(&marks);
        assert!(text.starts_with("modal: sheet — "), "{text}");
        assert!(
            text.contains("default: [5] button \"Save\" (Return) · cancel: [4] button \"Cancel\" (Escape)"),
            "{text}"
        );
    }

    #[test]
    fn convention_picks_bottom_right_unless_it_refuses() {
        let mut tree = sheet_window();
        // Unknown verbs: the right-most button of the bottom row wins.
        tree.children[1].children[3].title = Some("Frobnicate".into());
        let marks = extract(&tree, &MarkOptions::default());
        let a = Affordances::of(Some(&tree), &marks);
        assert_eq!(
            crate::marks::get(&marks, a.primary.unwrap()).unwrap().label.as_deref(),
            Some("Frobnicate")
        );
        // ...but never a refusal.
        tree.children[1].children[3].title = Some("Cancel".into());
        tree.children[1].children[2].title = Some("Whatever".into());
        tree.children[1].children[1].title = Some("Thing".into());
        let marks = extract(&tree, &MarkOptions::default());
        assert_eq!(Affordances::of(Some(&tree), &marks).primary, None);
    }

    #[test]
    fn no_modal_no_guess_without_a_form() {
        let mut window = el("AXWindow", "W", (0.0, 0.0, 600.0, 400.0));
        window.children = vec![el("AXButton", "Open", (10.0, 10.0, 60.0, 20.0))];
        let marks = extract(&window, &MarkOptions::default());
        let a = Affordances::of(Some(&window), &marks);
        assert_eq!((a.modal.clone(), a.primary), (None, None));
        assert!(a.is_empty());
        assert_eq!(a.render(&marks), "");
        // A text input plus an unmistakable submit verb is a form.
        window.children.push(el("AXTextField", "Email", (10.0, 40.0, 200.0, 22.0)));
        window.children.push(el("AXButton", "Sign In", (10.0, 80.0, 80.0, 24.0)));
        let marks = extract(&window, &MarkOptions::default());
        let a = Affordances::of(Some(&window), &marks);
        assert_eq!(crate::marks::get(&marks, a.primary.unwrap()).unwrap().label.as_deref(), Some("Sign In"));
        assert!(a.render(&marks).contains("default: [3] button \"Sign In\"\n"));
    }

    #[test]
    fn open_menu_is_modal() {
        let mut menu = el("AXMenu", "", (10.0, 24.0, 200.0, 100.0));
        menu.children = vec![el("AXMenuItem", "New", (10.0, 24.0, 200.0, 22.0))];
        let mut item = el("AXMenuBarItem", "File", (10.0, 0.0, 40.0, 24.0));
        item.selected = true;
        item.children = vec![menu];
        let mut bar = el("AXMenuBar", "", (0.0, 0.0, 800.0, 24.0));
        bar.children = vec![item, el("AXMenuBarItem", "Edit", (50.0, 0.0, 40.0, 24.0))];
        let mut app = Element::new("AXApplication");
        app.children = vec![bar, sheet_window()];
        let m = modal_range(&app).unwrap();
        // The sheet comes later in pre-order, so it wins; without it the menu is the modal.
        assert_eq!(m.kind, Kind::Sheet);
        app.children.pop();
        let m = modal_range(&app).unwrap();
        assert_eq!(m.kind, Kind::Menu);
        let marks = extract(&app, &MarkOptions::default());
        let a = Affordances::of(Some(&app), &marks);
        assert_eq!(a.menus, ["File", "Edit"]);
        assert!(a.render(&marks).starts_with("modal: menu — pick an item"));
    }
}
