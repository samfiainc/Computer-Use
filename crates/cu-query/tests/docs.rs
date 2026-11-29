//! Keeps `SELECTORS.md` honest: the diagnostics it quotes and the behaviours it promises.

mod common;

use common::{el, fixture, query, Build};
use cu_query::{find_best, parse, select_one, Selector};

const REFERENCE: &str = include_str!("../SELECTORS.md");

/// Every fenced `text` block of the reference that contains `needle`.
fn quoted(needle: &str) -> bool {
    REFERENCE.split("```").skip(1).step_by(2).any(|block| block.contains(needle))
}

#[test]
fn quoted_parse_errors_are_verbatim() {
    for source in ["button:enabeld", "button[name=\"Save\"]", "button:not(:first)"] {
        let rendered = parse(source).unwrap_err().to_string();
        assert!(quoted(&rendered), "SELECTORS.md does not quote this diagnostic exactly:\n{rendered}");
    }
}

#[test]
fn quoted_query_errors_are_verbatim() {
    let tree = fixture();
    for source in ["buton", "window button[title=\"Nope\"]", "#toolbar > text", "button"] {
        let rendered = select_one(&tree, source).unwrap_err().to_string();
        assert!(quoted(&rendered), "SELECTORS.md does not quote this error exactly:\n{rendered}");
    }
}

#[test]
fn every_selector_in_the_reference_tables_parses() {
    // First-column code spans of table rows, plus the example lines of `text` blocks that look
    // like "selector<two or more spaces>explanation".
    let mut checked = 0;
    for line in REFERENCE.lines() {
        let Some(row) = line.strip_prefix("| `") else { continue };
        let cell = row.split(" | ").next().unwrap_or_default();
        for selector in cell.split('`').step_by(2).filter(|s| !s.trim().is_empty()) {
            // Tables of attribute names, operators and aliases are not selectors.
            let bare_word = selector.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
            let operator = selector.chars().all(|c| "=!*^$~<>".contains(c));
            if operator || (bare_word && !REFERENCE.contains(&format!("| `{selector}`, `AXButton`"))) {
                continue;
            }
            // Fill in the placeholders the tables use for arguments.
            let concrete = selector
                .replace("(n)", "(0)")
                .replace(", px)", ", 10)")
                .replace("(x, y, w, h)", "(0, 0, 1, 1)");
            parse(&concrete).unwrap_or_else(|e| panic!("table selector `{selector}` does not parse:\n{e}"));
            checked += 1;
        }
    }
    assert!(checked >= 40, "only {checked} table selectors were checked");

    let mut examples = 0;
    for block in REFERENCE.split("```text").skip(1).filter_map(|b| b.split("```").next()) {
        for line in block.lines() {
            let Some((selector, _explanation)) = line.split_once("   ") else { continue };
            if selector.starts_with(' ') || selector.contains(" = ") || selector.is_empty() {
                continue; // diagnostics and grammar productions
            }
            parse(selector).unwrap_or_else(|e| panic!("example `{selector}` does not parse:\n{e}"));
            examples += 1;
        }
    }
    assert!(examples >= 20, "only {examples} examples were checked");
}

#[test]
fn promised_behaviours() {
    let tree = fixture();
    // Unanchored regular expressions.
    let root = el("AXWindow").kids(vec![el("AXButton").title("Unsaved"), el("AXButton").title("Save")]);
    assert_eq!(Selector::parse("[title=~\"Save\"]").unwrap().count(&root), 1);
    assert_eq!(Selector::parse("[title=~\"(?i)save\"]").unwrap().count(&root), 2);
    assert_eq!(Selector::parse("[title=~\"^Save$\"]").unwrap().count(&root), 1);
    // `!=` is true for a missing attribute; the others are false.
    assert_eq!(query(&tree, "image[title!=\"x\"]"), ["Avatar"]);
    assert!(query(&tree, "image[title*=\"\"]").is_empty());
    // Position is taken after the compound's other tests, wherever it is written.
    assert_eq!(query(&tree, "button:nth(1):enabled"), query(&tree, "button:enabled:nth(1)"));
    // An element is never its own anchor.
    assert_eq!(query(&tree, "checkbox:below(checkbox)"), ["Send analytics"]);
    // A container is near everything inside it.
    assert!(query(&tree, "*:near(#save, 0)").contains(&"content".to_string()));
    // Shorthand vs. descendant.
    assert_eq!(query(&tree, "button\"Save\"").len(), 2);
    assert!(query(&tree, "button \"Save\"").is_empty());
    // Canonical form.
    assert_eq!(parse("a>b").unwrap().to_string(), "a > b");
    assert_eq!(parse("[title=Save]").unwrap().to_string(), "[title=\"Save\"]");
    // Wrapped selectors.
    assert_eq!(query(&tree, "window\n  > group\n  > button#save"), ["save"]);
    // Generated selectors named in the reference.
    for (path, want) in [
        ("/1/2/10", "#save"),
        ("/1/2/8", "image[description=\"Avatar\"]"),
        ("/1/2/0", "statictext[value=\"Name\"]"),
        ("/0", "menubar"),
        ("/2/1", "window[title=\"Untitled\"] button[title=\"Save\"]"),
        ("/1/2/3", "#content textfield:nth(1)"),
        ("/1/1/0/0", "outline row:first"),
    ] {
        assert_eq!(cu_query::selector_for(&tree, &path.parse().unwrap()).unwrap().to_string(), want);
        assert!(REFERENCE.contains(want), "{want} is not mentioned in SELECTORS.md");
    }
    // Fuzzy claims.
    let saves = el("AXWindow").kids(vec![
        el("AXButton").title("Save As…").frame(0.0, 0.0, 10.0, 10.0),
        el("AXButton").title("Save").frame(0.0, 20.0, 10.0, 10.0),
    ]);
    assert_eq!(find_best(&saves, "save")[0].element.title.as_deref(), Some("Save"));
    assert_eq!(find_best(&saves, "the button named save")[0].score, 1.0);
    assert!(find_best(&saves, "zave").is_empty(), "typos must keep the first letter");
    assert_eq!(find_best(&tree, "buttons").len(), 5);
    assert!(find_best(&tree, "button").iter().all(|c| c.score <= 0.6 && c.role_matched));
}
