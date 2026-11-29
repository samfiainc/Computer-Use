//! The fuzzy finder on the fixture tree.

mod common;

use common::{el, fixture, tag, Build};
use cu_query::{find_best, find_best_with, FuzzyOptions, Index};

fn best(query: &str) -> Vec<(String, f32)> {
    let tree = fixture();
    find_best(&tree, query).iter().map(|c| (tag(c.element), c.score)).collect()
}

fn top(query: &str) -> String {
    best(query).first().map(|(t, _)| t.clone()).unwrap_or_else(|| "(nothing)".into())
}

#[test]
fn role_words_and_labels() {
    for (query, want) in [
        ("cancel button", "cancel"),
        ("the Cancel button", "cancel"),
        ("button labeled cancel", "cancel"),
        ("back", "Back"),
        ("back button", "Back"),
        ("search field", "search"),
        ("search box", "search"),
        ("search text field", "search"),
        ("name", "Name"),
        ("name field", "name-field"),
        ("email", "Email"),
        ("sync checkbox", "Enable sync"),
        ("enable sync", "Enable sync"),
        ("analytics toggle", "Send analytics"),
        ("theme dropdown", "Theme"),
        ("theme popup button", "Theme"),
        ("learn more link", "Learn more…"),
        ("learn more", "Learn more…"),
        ("avatar image", "Avatar"),
        ("avatar icon", "Avatar"),
        ("file menu", "File"),
        ("new menu item", "New"),
        ("settings window", "settings-window"),
        ("untitled window", "Untitled"),
        ("accounts", "Accounts"),
        ("advanced row", "Advanced"),
        ("editor", "editor"),
        ("toolbar", "toolbar"),
        ("link", "Learn more…"),
        ("text area", "editor"),
    ] {
        assert_eq!(top(query), want, "{query:?} → {:?}", best(query));
    }
}

#[test]
fn typos_prefixes_and_case() {
    for (query, want) in [
        ("cancle button", "cancel"),
        ("CANCEL", "cancel"),
        ("canc", "cancel"),
        ("forwrd", "Forward"),
        ("analytic", "Send analytics"),
        ("serach field", "search"),
        ("setings window", "settings-window"),
    ] {
        assert_eq!(top(query), want, "{query:?} → {:?}", best(query));
    }
}

#[test]
fn ranking_is_sensible() {
    // Three things are called Save; the enabled, visible buttons beat the disabled menu item.
    let saves = best("save button");
    assert_eq!(saves.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(), ["save", "Save", "menu-save"]);
    assert_eq!(saves[0].1, 1.0);
    assert_eq!(saves[1].1, 1.0);
    assert!(saves[2].1 < 0.7, "{saves:?}");

    // Asking for the menu item flips the order.
    assert_eq!(top("save menu item"), "menu-save");

    // Role-only queries list that role in document order.
    let buttons = best("button");
    assert_eq!(
        buttons.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
        ["Back", "cancel", "save", "Save", "Forward"]
    );
    assert!(buttons.iter().all(|(_, s)| (0.5..=0.6).contains(s)), "{buttons:?}");

    // Scores are sorted and within range.
    for query in ["save", "s", "name", "window", "sync", "settings notes"] {
        let scores: Vec<f32> = best(query).iter().map(|(_, s)| *s).collect();
        assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{query}: {scores:?}");
        assert!(scores.iter().all(|s| (0.3..=1.0).contains(s)), "{query}: {scores:?}");
    }
}

#[test]
fn nothing_plausible_means_nothing_returned() {
    for query in ["", "   ", "…", "xylophone", "delete account button", "qqq zzz"] {
        assert!(best(query).is_empty(), "{query:?} → {:?}", best(query));
    }
}

#[test]
fn options_limit_and_threshold() {
    let tree = fixture();
    let all = find_best_with(&tree, "save", &FuzzyOptions { limit: 100, min_score: 0.0 });
    assert_eq!(all.len(), 3);
    assert_eq!(find_best_with(&tree, "save", &FuzzyOptions { limit: 1, min_score: 0.0 }).len(), 1);
    assert!(find_best_with(&tree, "save", &FuzzyOptions { limit: 0, min_score: 0.0 }).is_empty());
    assert_eq!(find_best_with(&tree, "save", &FuzzyOptions { limit: 100, min_score: 0.95 }).len(), 2);
    assert_eq!(FuzzyOptions::default(), FuzzyOptions { limit: 10, min_score: 0.3 });

    let index = Index::new(&tree);
    assert_eq!(index.find_best("save button"), find_best(&tree, "save button"));
    for candidate in index.find_best("save button") {
        assert!(std::ptr::eq(candidate.path.resolve(&tree.root).unwrap(), candidate.element));
        assert!(candidate.role_matched || tag(candidate.element) == "menu-save");
    }
}

#[test]
fn a_label_that_contains_a_role_word() {
    // "Close Window" is a button; the query must not be read as "a window called close".
    let root = el("AXWindow").title("Editor").frame(0.0, 0.0, 500.0, 500.0).kids(vec![
        el("AXButton").title("Close Window").frame(0.0, 0.0, 50.0, 20.0),
        el("AXButton").title("Close Tab").frame(60.0, 0.0, 50.0, 20.0),
        el("AXButton").subrole("AXCloseButton").desc("close button").frame(120.0, 0.0, 20.0, 20.0),
    ]);
    let found = find_best(&root, "close window");
    assert_eq!(found[0].element.title.as_deref(), Some("Close Window"));
    assert!(found[0].score > 0.85);
    assert!(!found[0].role_matched);
    let found = find_best(&root, "close tab button");
    assert_eq!(found[0].element.title.as_deref(), Some("Close Tab"));
    // Identifiers and subroles count too.
    let root = el("AXGroup").kids(vec![
        el("AXButton").ident("toolbar-refresh-button").frame(0.0, 0.0, 20.0, 20.0),
        el("AXTextField").subrole("AXSecureTextField").frame(0.0, 30.0, 100.0, 20.0),
        el("AXRadioButton").subrole("AXTabButton").title("General").frame(0.0, 60.0, 100.0, 20.0),
    ]);
    assert_eq!(find_best(&root, "refresh")[0].element.role, "AXButton");
    assert_eq!(find_best(&root, "password field")[0].element.subrole.as_deref(), Some("AXSecureTextField"));
    assert_eq!(find_best(&root, "general tab")[0].element.role, "AXRadioButton");
}
