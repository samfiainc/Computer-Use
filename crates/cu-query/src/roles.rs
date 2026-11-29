//! Role names: `AX` prefix handling and the alias table.

/// `(alias, canonical role without the AX prefix, lowercased)`. Aliases are matched after
/// lowercasing and removing `-` / `_`. Names that already equal a role (e.g. `button`) need no
/// entry: any unknown name is used as the role itself.
const ALIASES: &[(&str, &str)] = &[
    ("app", "application"),
    ("btn", "button"),
    ("checkbox", "checkbox"),
    ("check", "checkbox"),
    ("combo", "combobox"),
    ("disclosure", "disclosuretriangle"),
    ("dropdown", "popupbutton"),
    ("field", "textfield"),
    ("img", "image"),
    ("input", "textfield"),
    ("label", "statictext"),
    ("popup", "popupbutton"),
    ("progress", "progressindicator"),
    ("progressbar", "progressindicator"),
    ("radio", "radiobutton"),
    ("scroll", "scrollarea"),
    ("select", "popupbutton"),
    ("spinner", "busyindicator"),
    ("stepper", "incrementor"),
    ("tabs", "tabgroup"),
    ("text", "statictext"),
    ("textbox", "textfield"),
    ("tree", "outline"),
    ("web", "webarea"),
];

/// Roles the toolkit knows about (lowercased, no prefix); used for typo hints and by the fuzzy
/// finder. Selectors are not limited to these.
pub(crate) const KNOWN_ROLES: &[&str] = &[
    "application",
    "browser",
    "busyindicator",
    "button",
    "cell",
    "checkbox",
    "colorwell",
    "column",
    "combobox",
    "disclosuretriangle",
    "dockitem",
    "drawer",
    "grid",
    "group",
    "heading",
    "image",
    "incrementor",
    "layoutarea",
    "link",
    "list",
    "menu",
    "menubar",
    "menubaritem",
    "menubutton",
    "menuitem",
    "outline",
    "popover",
    "popupbutton",
    "progressindicator",
    "radiobutton",
    "radiogroup",
    "row",
    "scrollarea",
    "scrollbar",
    "sheet",
    "slider",
    "splitgroup",
    "splitter",
    "statictext",
    "tabgroup",
    "table",
    "textarea",
    "textfield",
    "toolbar",
    "valueindicator",
    "webarea",
    "window",
];

/// Every alias, for suggestions.
pub(crate) fn alias_names() -> impl Iterator<Item = &'static str> {
    ALIASES.iter().map(|&(a, _)| a)
}

/// Strip a leading `AX` (any case) if something follows it.
pub(crate) fn strip_ax(name: &str) -> &str {
    match name.as_bytes() {
        [a, x, _, ..] if a.eq_ignore_ascii_case(&b'A') && x.eq_ignore_ascii_case(&b'X') => &name[2..],
        _ => name,
    }
}

/// The lowercase, prefix-free role a role selector (or action name) refers to.
///
/// `button`, `Button`, `AXButton` → `button`; `text-field`, `input` → `textfield`;
/// unknown names pass through lowercased (`AXWebArea` → `webarea`).
pub(crate) fn canonical(name: &str) -> String {
    let lower = strip_ax(name).to_ascii_lowercase();
    let squashed: String = lower.chars().filter(|c| !matches!(c, '-' | '_')).collect();
    if let Some(&(_, role)) = ALIASES.iter().find(|&&(a, _)| a == squashed) {
        return role.to_string();
    }
    if KNOWN_ROLES.contains(&squashed.as_str()) {
        return squashed;
    }
    lower
}

/// The lowercase, prefix-free form of an action name: `AXPress`, `press`, `Press` → `press`.
pub(crate) fn canonical_action(name: &str) -> String {
    strip_ax(name).to_ascii_lowercase()
}

/// Whether an element's role (or action name) is the one a canonical name refers to.
#[inline]
pub(crate) fn matches(actual: &str, canonical: &str) -> bool {
    let actual = strip_ax(actual);
    actual.len() == canonical.len() && actual.eq_ignore_ascii_case(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_names() {
        for (input, want) in [
            ("button", "button"),
            ("Button", "button"),
            ("AXButton", "button"),
            ("axbutton", "button"),
            ("textfield", "textfield"),
            ("text-field", "textfield"),
            ("Text_Field", "textfield"),
            ("input", "textfield"),
            ("text", "statictext"),
            ("AXStaticText", "statictext"),
            ("AXWebArea", "webarea"),
            ("my_custom", "my_custom"),
            ("AX", "ax"),
        ] {
            assert_eq!(canonical(input), want, "{input}");
        }
    }

    #[test]
    fn role_matching() {
        assert!(matches("AXButton", "button"));
        assert!(matches("Button", "button"));
        assert!(matches("button", "button"));
        assert!(!matches("AXButtons", "button"));
        assert!(!matches("AXMenuButton", "button"));
        assert!(!matches("", "button"));
        assert!(matches("AX", "ax"));
    }

    #[test]
    fn aliases_are_normalised_and_point_at_known_roles() {
        for &(alias, role) in ALIASES {
            assert!(alias.chars().all(|c| c.is_ascii_lowercase()), "{alias}");
            assert!(KNOWN_ROLES.contains(&role), "{alias} -> {role}");
        }
        let mut sorted = KNOWN_ROLES.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, KNOWN_ROLES);
    }
}
