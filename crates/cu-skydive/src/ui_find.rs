//! Name-based UI targeting through accessibility, and app lookup by spoken name.
//!
//! "Press the Sign in button" is far more reliable through the accessibility tree than through
//! pixel coordinates guessed from a screenshot: the element is found by its label and pressed
//! with `AXPress` without moving the mouse, or clicked at its exact frame center.

use cu_core::{Action, Backend, Element, Error, Point, Result, TreeOptions};

/// Tree walk budget: large web pages are cut off rather than stalling a voice turn.
const TREE_TIMEOUT_MS: u32 = 450;
const TREE_MAX_NODES: u32 = 6_000;

/// Roles a user means when they say "press X", most specific first.
const ROLE_RANK: &[&str] = &[
    "AXButton",
    "AXLink",
    "AXMenuItem",
    "AXMenuBarItem",
    "AXTab",
    "AXRadioButton",
    "AXCheckBox",
    "AXPopUpButton",
    "AXMenuButton",
    "AXDisclosureTriangle",
    "AXTextField",
    "AXSearchField",
    "AXTextArea",
    "AXComboBox",
    "AXCell",
    "AXRow",
    "AXImage",
    "AXStaticText",
];

const TEXT_INPUT_ROLES: &[&str] = &["AXTextField", "AXSearchField", "AXTextArea", "AXComboBox"];

/// Find the element a spoken `name` most likely refers to.
pub fn best_match<'a>(root: &'a Element, name: &str) -> Option<&'a Element> {
    let wanted = simplify(name);
    if wanted.is_empty() {
        return None;
    }
    root.iter()
        .map(|(element, _)| element)
        .filter(|element| element.enabled)
        .filter_map(|element| score(element, &wanted).map(|score| (score, element)))
        .max_by_key(|(score, _)| *score)
        .map(|(_, element)| element)
}

fn score(element: &Element, wanted: &str) -> Option<u32> {
    let labels = [&element.title, &element.description, &element.value, &element.identifier];
    let text_match = labels
        .into_iter()
        .filter_map(|label| label.as_deref())
        .map(simplify)
        .filter(|label| !label.is_empty() && label.len() <= 200)
        .filter_map(|label| {
            if label == wanted {
                Some(300)
            } else if label.starts_with(wanted) || wanted.starts_with(&label) && label.len() >= 3 {
                Some(200)
            } else if format!(" {label} ").contains(&format!(" {wanted} ")) {
                Some(120)
            } else if label.contains(wanted) {
                Some(60)
            } else {
                None
            }
        })
        .max()?;
    let role = ROLE_RANK
        .iter()
        .position(|role| *role == element.role)
        .map_or(0, |index| (ROLE_RANK.len() - index) as u32 * 4);
    let actionable = if element.actions.iter().any(|action| action == "AXPress") { 20 } else { 0 };
    let visible = if element.frame.is_some_and(|f| f.width > 0.0 && f.height > 0.0) { 10 } else { 0 };
    Some(text_match + role + actionable + visible)
}

/// Lowercase, keep letters/digits, collapse whitespace; drop trailing role words like "button".
fn simplify(text: &str) -> String {
    let mapped: String =
        text.chars().map(|c| if c.is_alphanumeric() { c.to_ascii_lowercase() } else { ' ' }).collect();
    let mut words: Vec<&str> = mapped.split_whitespace().collect();
    while words.len() > 1
        && matches!(*words.last().unwrap_or(&""), "button" | "link" | "tab" | "menu" | "field" | "icon")
    {
        words.pop();
    }
    if words.first() == Some(&"the") && words.len() > 1 {
        words.remove(0);
    }
    words.join(" ")
}

/// Press, focus, or click the element in the frontmost app whose label matches `name`.
/// Returns a short description of what was done.
pub fn press(backend: &Backend, name: &str) -> Result<String> {
    press_located(backend, name).map(|(detail, _)| detail)
}

/// Like [`press`], also returning the element's center so a UI can show where it acted.
pub fn press_located(backend: &Backend, name: &str) -> Result<(String, Option<Point>)> {
    let options = TreeOptions {
        max_nodes: Some(TREE_MAX_NODES),
        timeout_ms: TREE_TIMEOUT_MS,
        ..TreeOptions::default()
    };
    let tree = backend.accessibility.tree(&options)?;
    let element = best_match(&tree.root, name).ok_or_else(|| {
        Error::NotFound(format!(
            "no element labeled {name:?} in {}; use click with screenshot coordinates",
            tree.app_name
        ))
    })?;
    let label = element.label().unwrap_or(name).chars().take(60).collect::<String>();
    let center = element
        .frame
        .filter(|f| f.width > 0.0 && f.height > 0.0)
        .map(|f| Point::new(f.x + f.width / 2.0, f.y + f.height / 2.0));
    if TEXT_INPUT_ROLES.contains(&element.role.as_str()) {
        if let Some(at) = center {
            backend.perform(&Action::click(at))?;
        } else if let Some(id) = &element.id {
            backend.accessibility.focus(id)?;
        }
        return Ok((format!("focused {label}"), center));
    }
    if let (Some(id), true) = (&element.id, element.actions.iter().any(|a| a == "AXPress")) {
        if backend.accessibility.perform_action(id, "AXPress").is_ok() {
            return Ok((format!("pressed {label}"), center));
        }
    }
    let at = center.ok_or_else(|| Error::NotFound(format!("{label:?} has no on-screen frame")))?;
    backend.perform(&Action::click(at))?;
    Ok((format!("clicked {label}"), Some(at)))
}

/// Quit the running app whose name best matches `name`.
pub fn quit(backend: &Backend, name: &str) -> Result<String> {
    let wanted = simplify(name);
    let apps = backend.apps.running_apps()?;
    let app = apps
        .iter()
        .find(|app| simplify(&app.name) == wanted)
        .or_else(|| {
            apps.iter().find(|app| format!(" {} ", simplify(&app.name)).contains(&format!(" {wanted} ")))
        })
        .ok_or_else(|| Error::NotFound(format!("{name} is not running")))?;
    backend.apps.quit(app.pid)?;
    Ok(format!("quit {}", app.name))
}

#[cfg(test)]
mod tests {
    use cu_core::Rect;

    use super::*;

    fn element(role: &str, title: &str) -> Element {
        let mut element = Element::new(role);
        element.title = Some(title.into());
        element.frame = Some(Rect::new(0.0, 0.0, 10.0, 10.0));
        element
    }

    fn tree() -> Element {
        let mut root = Element::new("AXApplication");
        let mut sign_in_text = element("AXStaticText", "Sign in to continue");
        sign_in_text.actions.clear();
        let mut sign_in = element("AXButton", "Sign in");
        sign_in.actions.push("AXPress".into());
        let mut disabled = element("AXButton", "Submit");
        disabled.enabled = false;
        let search = element("AXSearchField", "Search");
        root.children = vec![sign_in_text, sign_in, disabled, search, element("AXLink", "Images")];
        root
    }

    #[test]
    fn prefers_exact_actionable_controls() {
        let root = tree();
        assert_eq!(best_match(&root, "sign in button").unwrap().role, "AXButton");
        assert_eq!(best_match(&root, "the Sign In").unwrap().role, "AXButton");
        assert_eq!(best_match(&root, "images").unwrap().role, "AXLink");
        assert_eq!(best_match(&root, "search bar").map(|e| e.role.as_str()), Some("AXSearchField"));
    }

    #[test]
    fn skips_disabled_and_unknown() {
        let root = tree();
        assert!(best_match(&root, "submit").is_none());
        assert!(best_match(&root, "checkout").is_none());
        assert!(best_match(&root, "").is_none());
    }

    #[test]
    fn presses_and_quits_against_the_mock_backend() {
        let mock = cu_core::mock::MockComputer::new();
        let backend = mock.backend();
        // The mock may or may not expose a matching tree; either outcome must be an Ok/Err, not a panic.
        let _ = press(&backend, "OK");
        assert!(quit(&backend, "Definitely Not Running").is_err());
    }
}
