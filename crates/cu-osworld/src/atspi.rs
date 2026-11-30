//! The guest's AT-SPI tree (XML) as a [`cu_core::Tree`].
//!
//! Both the control server's `/accessibility` endpoint and this crate's in-guest helper emit
//! the same dialect: one element per accessible, tagged with its AT-SPI role name (spaces as
//! dashes), with the accessible name in `name`, states as `st:<state>="true"`, screen extents
//! as `cp:screencoord="(x, y)"` / `cp:size="(w, h)"`, values as `val:*`, action names as
//! `act:<name>_desc`, toolkit attributes as `attr:*` and the text content as the element's
//! text. The helper adds `pid` on the application, `path` (child indices from the application)
//! on every node, and `description`.
//!
//! Roles are mapped onto the macOS-style names the rest of the toolkit classifies
//! (`AXButton`, `AXTextField`, ...); see [`map_role`].

use cu_core::{Element, ElementId, Error, Pid, Rect, Result, Tree};
use roxmltree::Node;

const NS_STATE: &str = "https://accessibility.ubuntu.example.org/ns/state";
const NS_ATTR: &str = "https://accessibility.ubuntu.example.org/ns/attributes";
const NS_COMPONENT: &str = "https://accessibility.ubuntu.example.org/ns/component";
const NS_VALUE: &str = "https://accessibility.ubuntu.example.org/ns/value";
const NS_ACTION: &str = "https://accessibility.ubuntu.example.org/ns/action";

/// AT-SPI action names that mean "activate this", in the order they are preferred.
pub const PRESS_ACTIONS: [&str; 7] = ["click", "press", "activate", "jump", "toggle", "open", "select"];

/// Which application of a dump to return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick<'a> {
    /// The only application (the helper's output), or the one owning the active window.
    Active,
    /// The application with this accessible name (the official endpoint carries no pids).
    Named(&'a str),
}

/// Map an AT-SPI role (as an XML tag) to an AX-style `(role, subrole)`.
///
/// `parent` is the parent's tag, `editable` and `multi_line` the element's states, and
/// `has_children` whether it has element children; a few roles mean different things by
/// context (a `menu` in a menu bar is a menu-bar item, inside another menu it is an item
/// that opens a submenu).
pub fn map_role(
    tag: &str,
    parent: Option<&str>,
    editable: bool,
    multi_line: bool,
    has_children: bool,
) -> (String, Option<&'static str>) {
    let (role, subrole): (&str, Option<&'static str>) = match tag {
        "application" => ("AXApplication", None),
        "frame" | "window" => ("AXWindow", Some("AXStandardWindow")),
        "dialog" | "file-chooser" | "color-chooser" | "font-chooser" => ("AXWindow", Some("AXDialog")),
        "alert" | "notification" | "info-bar" => ("AXGroup", Some("AXApplicationAlert")),
        "push-button"
        | "push-button-menu"
        | "table-column-header"
        | "table-row-header"
        | "column-header"
        | "row-header" => ("AXButton", None),
        "toggle-button" | "check-box" => ("AXCheckBox", None),
        "radio-button" => ("AXRadioButton", None),
        "menu-bar" => ("AXMenuBar", None),
        "menu" => match parent {
            Some("menu-bar") => ("AXMenuBarItem", None),
            Some("menu" | "popup-menu") => ("AXMenuItem", None),
            _ => ("AXMenu", None),
        },
        "popup-menu" => ("AXMenu", None),
        "menu-item" | "check-menu-item" | "radio-menu-item" | "tearoff-menu-item" => ("AXMenuItem", None),
        "password-text" => ("AXSecureTextField", None),
        "entry" | "spin-button" | "date-editor" => ("AXTextField", None),
        // GNOME Shell puts a read-only `text` inside every label; only editable text is a field.
        "text" if !editable => ("AXStaticText", None),
        "text" => {
            if multi_line {
                ("AXTextArea", None)
            } else {
                ("AXTextField", None)
            }
        }
        "terminal" => ("AXTextArea", None),
        "paragraph" => {
            if editable {
                ("AXTextArea", None)
            } else if has_children {
                ("AXGroup", None)
            } else {
                ("AXStaticText", None)
            }
        }
        "label" | "static" | "caption" | "footnote" | "comment" => ("AXStaticText", None),
        "heading" => ("AXHeading", None),
        "link" => ("AXLink", None),
        "image" | "icon" | "desktop-icon" | "animation" => ("AXImage", None),
        "combo-box" => {
            if editable {
                ("AXComboBox", None)
            } else {
                ("AXPopUpButton", None)
            }
        }
        "list" | "list-box" => ("AXList", None),
        "list-item" | "table-row" => ("AXRow", None),
        "tree-item" => ("AXRow", Some("AXOutlineRow")),
        "table-cell" => ("AXCell", None),
        "table" | "tree-table" => ("AXTable", None),
        "tree" => ("AXOutline", None),
        "page-tab-list" => ("AXTabGroup", None),
        "page-tab" => ("AXRadioButton", Some("AXTabButton")),
        "slider" => ("AXSlider", None),
        "scroll-bar" => ("AXScrollBar", None),
        "scroll-pane" => ("AXScrollArea", None),
        "tool-bar" => ("AXToolbar", None),
        "separator" => ("AXSplitter", None),
        "split-pane" => ("AXSplitGroup", None),
        "progress-bar" => ("AXProgressIndicator", None),
        "level-bar" => ("AXLevelIndicator", None),
        "document-web" => ("AXWebArea", None),
        "document-frame"
        | "document-text"
        | "document-spreadsheet"
        | "document-presentation"
        | "document-email" => ("AXDocument", None),
        "landmark" => ("AXGroup", Some("AXLandmarkRegion")),
        "form" => ("AXGroup", Some("AXLandmarkForm")),
        "article" => ("AXGroup", Some("AXDocumentArticle")),
        "panel" | "filler" | "section" | "root-pane" | "layered-pane" | "glass-pane" | "option-pane"
        | "internal-frame" | "viewport" | "grouping" | "block-quote" | "redundant-object" | "unknown"
        | "status-bar" | "desktop-frame" | "canvas" | "drawing-area" | "embedded" | "content-deletion"
        | "content-insertion" | "description-list" | "description-term" | "description-value" => {
            ("AXGroup", None)
        }
        other => {
            // Keep unmapped roles readable: `color-chooser-thing` -> `AXColorChooserThing`.
            let mut name = String::from("AX");
            for part in other.split('-').filter(|p| !p.is_empty()) {
                let mut chars = part.chars();
                if let Some(first) = chars.next() {
                    name.extend(first.to_uppercase());
                    name.push_str(chars.as_str());
                }
            }
            return (name, None);
        }
    };
    (role.to_string(), subrole)
}

/// Parse `"(12, 34)"` into a pair.
fn pair(text: &str) -> Option<(f64, f64)> {
    let inner = text.trim().strip_prefix('(')?.strip_suffix(')')?;
    let (a, b) = inner.split_once(',')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

fn state(node: Node<'_, '_>, name: &str) -> bool {
    node.attribute((NS_STATE, name)) == Some("true")
}

fn has_states(node: Node<'_, '_>) -> bool {
    node.attributes().any(|a| a.namespace() == Some(NS_STATE))
}

/// Trim a float the way a person writes it: `42.0` -> `42`, `0.5` stays.
fn number(text: &str) -> String {
    match text.parse::<f64>() {
        Ok(v) if v.fract() == 0.0 && v.abs() < 1e15 => format!("{v:.0}"),
        _ => text.to_string(),
    }
}

struct Ctx {
    pid: Pid,
    visible_only: bool,
}

fn convert(node: Node<'_, '_>, parent: Option<&str>, path: &str, depth: usize, ctx: &Ctx) -> Element {
    let tag = node.tag_name().name();
    let editable = state(node, "editable");
    let element_children: Vec<Node<'_, '_>> = node.children().filter(Node::is_element).collect();
    let (role, subrole) =
        map_role(tag, parent, editable, state(node, "multi_line"), !element_children.is_empty());
    let mut e = Element::new(role);
    e.subrole = subrole.map(str::to_string);

    let path = node.attribute("path").map_or_else(|| path.to_string(), str::to_string);
    if ctx.pid != 0 {
        e.id = Some(ElementId::new(format!("{}:{}", ctx.pid, path)));
    }

    let name = node.attribute("name").unwrap_or_default().trim();
    let text = node.text().unwrap_or_default().trim();
    let numeric = node.attribute((NS_VALUE, "value"));
    let is_static = e.role == "AXStaticText" || e.role == "AXHeading";
    let is_toggle =
        matches!(tag, "toggle-button" | "check-box" | "radio-button" | "check-menu-item" | "radio-menu-item");
    if tag == "paragraph" && e.role == "AXGroup" {
        // A web paragraph repeats its children's text as its own name; the children say it.
    } else if is_static {
        // Static text carries its words as the value, the way AX reports it.
        let words = if text.is_empty() { name } else { text };
        e.value = (!words.is_empty()).then(|| words.to_string());
        e.title = (!name.is_empty() && name != words).then(|| name.to_string());
    } else {
        e.title = (!name.is_empty()).then(|| name.to_string());
        e.value = if is_toggle {
            Some(if state(node, "checked") || state(node, "pressed") { "1" } else { "0" }.to_string())
        } else if !text.is_empty() && text != name {
            Some(text.to_string())
        } else if matches!(tag, "slider" | "spin-button" | "progress-bar" | "level-bar" | "scroll-bar") {
            numeric.map(number)
        } else if matches!(e.role.as_str(), "AXTextField" | "AXTextArea" | "AXSecureTextField" | "AXComboBox")
            && text.is_empty()
        {
            // An empty field still has a value: the empty string.
            Some(String::new())
        } else {
            None
        };
    }
    e.description = node
        .attribute("description")
        .map(str::trim)
        .filter(|d| !d.is_empty() && *d != name)
        .map(str::to_string);
    if e.description.is_none() {
        // Web content: the placeholder is what a person reads in an empty field.
        e.description = node
            .attribute((NS_ATTR, "placeholder-text"))
            .or_else(|| node.attribute((NS_ATTR, "placeholder")))
            .filter(|d| !d.is_empty())
            .map(str::to_string);
    }
    e.identifier = node.attribute((NS_ATTR, "id")).filter(|s| !s.is_empty()).map(str::to_string);

    if let (Some((x, y)), Some((w, h))) = (
        node.attribute((NS_COMPONENT, "screencoord")).and_then(pair),
        node.attribute((NS_COMPONENT, "size")).and_then(pair),
    ) {
        if w > 0.0 && h > 0.0 {
            e.frame = Some(Rect::new(x, y, w, h));
        }
    }
    e.enabled = !has_states(node) || state(node, "enabled") || state(node, "sensitive");
    e.focused = state(node, "focused");
    e.selected = state(node, "selected");

    let mut names: Vec<&str> = node
        .attributes()
        .filter(|a| a.namespace() == Some(NS_ACTION))
        .filter_map(|a| a.name().strip_suffix("_desc"))
        .collect();
    names.sort_unstable();
    names.dedup();
    if names.iter().any(|n| PRESS_ACTIONS.contains(n)) {
        e.actions.push("AXPress".to_string());
    }
    e.actions.extend(names.into_iter().map(str::to_string));

    for (i, child) in element_children.into_iter().enumerate() {
        // Windows are always kept; below them, what is not showing is not on screen.
        if ctx.visible_only && depth >= 2 && !(state(child, "showing") && state(child, "visible")) {
            continue;
        }
        e.children.push(convert(child, Some(tag), &format!("{path}/{i}"), depth + 1, ctx));
    }
    e
}

/// LibreOffice exposes each window's menu bar twice: the native one that is on screen, and
/// its own with zero height, whose items claim positions over the toolbar. When a tree has a
/// menu bar with a real frame, menu bars without one (and repeats at the same frame) go.
fn drop_phantom_menu_bars(e: &mut Element, seen: &mut Vec<Rect>) {
    e.children.retain(|c| {
        if c.role != "AXMenuBar" {
            return true;
        }
        match c.frame {
            Some(frame) if !seen.contains(&frame) => {
                seen.push(frame);
                true
            }
            _ => false,
        }
    });
    for child in &mut e.children {
        drop_phantom_menu_bars(child, seen);
    }
}

/// Parse an accessibility dump and return one application's tree.
///
/// `visible_only` drops elements below window level that are not showing (the helper already
/// leaves them out; the official endpoint includes them).
pub fn parse_tree(xml: &str, pick: Pick<'_>, visible_only: bool) -> Result<Tree> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| Error::other(format!("accessibility tree is not valid XML: {e}")))?;
    let root = doc.root_element();
    let apps: Vec<Node<'_, '_>> = root.children().filter(Node::is_element).collect();
    let app = match pick {
        Pick::Named(name) => apps.iter().find(|a| a.attribute("name") == Some(name)),
        Pick::Active => {
            if apps.len() == 1 {
                apps.first()
            } else {
                apps.iter().find(|a| a.children().any(|w| w.is_element() && state(w, "active")))
            }
        }
    }
    .copied()
    .ok_or_else(|| Error::NotFound("no matching application in the accessibility tree".into()))?;

    let pid: Pid = app.attribute("pid").and_then(|p| p.parse().ok()).unwrap_or(0);
    let ctx = Ctx { pid, visible_only };
    let mut element = convert(app, None, "", 1, &ctx);
    if element.iter().any(|(e, _)| e.role == "AXMenuBar" && e.frame.is_some()) {
        drop_phantom_menu_bars(&mut element, &mut Vec::new());
    }
    Ok(Tree {
        pid,
        app_name: app.attribute("name").unwrap_or_default().to_string(),
        root: element,
        truncated: root.attribute("truncated") == Some("true"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CALC: &str = include_str!("../tests/fixtures/calc_tree.xml");
    const CHROMIUM: &str = include_str!("../tests/fixtures/chromium_tree.xml");
    const OFFICIAL: &str = include_str!("../tests/fixtures/official_accessibility_excerpt.xml");

    fn find<'a>(root: &'a Element, role: &str, title: &str) -> &'a Element {
        root.find(|e| e.role == role && e.title.as_deref() == Some(title))
            .unwrap_or_else(|| panic!("no {role} titled {title:?}"))
    }

    #[test]
    fn roles_by_context() {
        let r = |tag, parent| map_role(tag, parent, false, false, false);
        assert_eq!(r("push-button", None), ("AXButton".to_string(), None));
        assert_eq!(r("menu", Some("menu-bar")).0, "AXMenuBarItem");
        assert_eq!(r("menu", Some("menu")).0, "AXMenuItem");
        assert_eq!(r("menu", Some("window")).0, "AXMenu");
        assert_eq!(r("page-tab", None), ("AXRadioButton".to_string(), Some("AXTabButton")));
        assert_eq!(r("dialog", None), ("AXWindow".to_string(), Some("AXDialog")));
        assert_eq!(r("document-web", None).0, "AXWebArea");
        assert_eq!(r("document-spreadsheet", None).0, "AXDocument");
        assert_eq!(map_role("text", None, false, false, false).0, "AXStaticText");
        assert_eq!(map_role("text", None, true, true, false).0, "AXTextArea");
        assert_eq!(map_role("text", None, true, false, false).0, "AXTextField");
        assert_eq!(map_role("paragraph", None, true, false, false).0, "AXTextArea");
        assert_eq!(map_role("paragraph", None, false, false, true).0, "AXGroup");
        assert_eq!(map_role("paragraph", None, false, false, false).0, "AXStaticText");
        assert_eq!(map_role("combo-box", None, true, false, false).0, "AXComboBox");
        assert_eq!(r("combo-box", None).0, "AXPopUpButton");
        // Unmapped roles stay readable rather than collapsing into a group.
        assert_eq!(r("drawing-thing", None).0, "AXDrawingThing");
    }

    #[test]
    fn pairs_and_numbers() {
        assert_eq!(pair("(70, 64)"), Some((70.0, 64.0)));
        assert_eq!(pair("( -3,4 )"), Some((-3.0, 4.0)));
        assert_eq!(pair("70, 64"), None);
        assert_eq!(number("42.0"), "42");
        assert_eq!(number("0.5"), "0.5");
        assert_eq!(number("n/a"), "n/a");
    }

    #[test]
    fn calc_tree_from_the_real_guest() {
        let tree = parse_tree(CALC, Pick::Active, true).unwrap();
        assert_eq!(tree.app_name, "soffice");
        assert!(tree.pid > 0);
        assert!(!tree.truncated);
        assert_eq!(tree.root.role, "AXApplication");

        // The active window, with its frame in screen points.
        let window = tree.root.find(|e| e.role == "AXWindow").unwrap();
        assert!(window.title.as_deref().unwrap().ends_with("LibreOffice Calc"));
        let frame = window.frame.unwrap();
        assert!(frame.width > 1000.0 && frame.height > 500.0);

        // LibreOffice lists its menu bar twice; one survives.
        assert_eq!(CALC.matches("<menu-bar").count(), 2);
        assert_eq!(tree.root.iter().filter(|(e, _)| e.role == "AXMenuBar").count(), 1);
        assert_eq!(tree.root.iter().filter(|(e, _)| e.title.as_deref() == Some("File")).count(), 1);

        // Menus are menu-bar items; toolbar buttons are pressable.
        let file = find(&tree.root, "AXMenuBarItem", "File");
        assert!(file.frame.is_some() && file.enabled);
        let save = find(&tree.root, "AXButton", "Save");
        assert!(save.actions.iter().any(|a| a == "AXPress"), "{:?}", save.actions);

        // The cells typed during recording: Unicode text and a formula's result.
        let c11 = find(&tree.root, "AXCell", "C11");
        assert_eq!(c11.value.as_deref(), Some("Héllo wörld ✓ <b> A&B"));
        assert_eq!(find(&tree.root, "AXCell", "C12").value.as_deref(), Some("3"));
        // Empty cells are not listed.
        assert!(tree.root.find(|e| e.role == "AXCell" && e.title.as_deref() == Some("A1")).is_none());

        // Ids are `pid:path` and unique; every listed element has one.
        let mut ids: Vec<&str> = tree.root.iter().map(|(e, _)| e.id.as_ref().unwrap().as_str()).collect();
        assert!(ids.iter().all(|id| id.starts_with(&format!("{}:", tree.pid))));
        let total = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), total);
        assert_eq!(c11.id.as_ref().unwrap().as_str().rsplit('/').next(), Some("10242"));

        // Toggle buttons report their state as a value.
        let bold = find(&tree.root, "AXCheckBox", "Bold");
        assert_eq!(bold.value.as_deref(), Some("0"));
    }

    #[test]
    fn chromium_tree_from_the_real_guest() {
        let tree = parse_tree(CHROMIUM, Pick::Active, true).unwrap();
        assert_eq!(tree.app_name, "Chromium");
        let web = tree.root.find(|e| e.role == "AXWebArea").expect("web area");
        assert_eq!(web.title.as_deref(), Some("Example Domain"));
        let link = web.find(|e| e.role == "AXLink").expect("link");
        assert!(link.frame.is_some());
        assert!(link.actions.iter().any(|a| a == "AXPress"));
        // The address bar is an editable field holding the URL.
        let bar = tree
            .root
            .find(|e| {
                e.role == "AXTextField" && e.value.as_deref().is_some_and(|v| v.contains("example.com"))
            })
            .expect("address bar");
        assert!(bar.frame.is_some());
        // Tabs are tab buttons.
        assert!(tree.root.find(|e| e.subrole.as_deref() == Some("AXTabButton")).is_some());
        // Static web text carries its words as the value.
        assert!(tree
            .root
            .find(|e| e.role == "AXStaticText"
                && e.value.as_deref().is_some_and(|v| v.contains("documentation")))
            .is_some());
    }

    #[test]
    fn official_endpoint_dialect() {
        // No pids in the official dump: applications are picked by name and elements get no ids.
        let tree = parse_tree(OFFICIAL, Pick::Named("Chromium"), true).unwrap();
        assert_eq!(tree.pid, 0);
        assert!(tree.root.iter().all(|(e, _)| e.id.is_none()));
        assert!(tree.root.find(|e| e.role == "AXWebArea").is_some());
        // Elements that are not showing are dropped with visible_only, kept without it.
        let all = parse_tree(OFFICIAL, Pick::Named("Chromium"), false).unwrap();
        assert!(all.root.count() > tree.root.count());
        // The desktop-icons application.
        let desk = parse_tree(OFFICIAL, Pick::Named("gjs"), true).unwrap();
        assert!(desk.root.find(|e| e.role == "AXStaticText" && e.value.as_deref() == Some("Home")).is_some());
        assert!(parse_tree(OFFICIAL, Pick::Named("nope"), true).is_err());
        assert!(parse_tree("<not xml", Pick::Active, true).is_err());
    }
}
