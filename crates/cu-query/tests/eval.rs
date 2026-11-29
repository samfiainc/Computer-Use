//! Evaluation over the fixture tree. Every query runs through both the tree walk and the index
//! (see `common::query`), which must agree.

mod common;

use common::{fixture, query, tag};
use cu_query::{select_all, select_first, select_one, ElementPath, Index, QueryError, Selector};

const BUTTONS: &[&str] = &["Back", "Forward", "cancel", "save", "Save"];

/// `(selector, tags of the expected matches in document order)`.
const CASES: &[(&str, &[&str])] = &[
    // Roles and aliases.
    ("button", BUTTONS),
    ("AXButton", BUTTONS),
    ("BUTTON", BUTTONS),
    ("axbutton", BUTTONS),
    ("menuitem", &["New", "menu-save"]),
    ("menu-item", &["New", "menu-save"]),
    ("text", &["General", "Accounts", "Advanced", "Name", "Email"]),
    ("label", &["General", "Accounts", "Advanced", "Name", "Email"]),
    ("AXStaticText", &["General", "Accounts", "Advanced", "Name", "Email"]),
    ("input", &["search", "name-field", "sam@example.com"]),
    ("textfield", &["search", "name-field", "sam@example.com"]),
    ("textarea", &["editor"]),
    ("app", &["Notes"]),
    ("application", &["Notes"]),
    ("dropdown", &["Theme"]),
    ("link", &["Learn more…"]),
    ("slider", &[]),
    // Identifier and label shorthands.
    ("#save", &["save"]),
    ("button#save", &["save"]),
    ("textfield#save", &[]),
    ("#Save", &[]),
    ("\"Save\"", &["menu-save", "save", "Save"]),
    ("button\"Save\"", &["save", "Save"]),
    ("\"save\"", &[]),
    ("\"Search\"", &["search"]),
    ("\"Name\"", &["Name"]),
    ("menubaritem\"File\"", &["File"]),
    ("menubaritem \"File\"", &[]),
    // Attribute tests.
    ("[title=\"Save\"]", &["menu-save", "save", "Save"]),
    ("[title=\"save\"]", &[]),
    ("[title=\"save\" i]", &["menu-save", "save", "Save"]),
    ("button[title!=\"Save\"]", &["Back", "Forward", "cancel"]),
    ("textfield[title!=\"x\"]", &["search", "name-field", "sam@example.com"]),
    ("[title^=\"Sa\"]", &["menu-save", "save", "Save"]),
    ("[title^=\"sE\" i]", &["settings-window", "Send analytics"]),
    ("[title$=\"…\"]", &["Learn more…"]),
    ("[title$=\"NOTES\" i]", &["Notes", "settings-window"]),
    ("[title*=\"analyt\"]", &["Send analytics"]),
    ("[title*=\"ANALYT\"]", &[]),
    ("[title~=\"ENABLE\"]", &["Enable sync"]),
    ("[title~=\"— notes\"]", &["settings-window"]),
    ("[value=~\"^[^@]+@[^@]+$\"]", &["sam@example.com"]),
    ("[title=~\"^(Back|Forward)$\"]", &["Back", "Forward"]),
    ("[title=~\"^save$\" i]", &["menu-save", "save", "Save"]),
    ("[value=~\"world\\nSecond\"]", &["editor"]),
    (
        "[identifier]",
        &[
            "menu-save",
            "settings-window",
            "toolbar",
            "search",
            "sidebar",
            "content",
            "name-field",
            "cancel",
            "save",
            "editor",
        ],
    ),
    ("textfield[value]", &["name-field", "sam@example.com"]),
    ("[identifier=\"save\"]", &["save"]),
    ("[id^=\"s\"]", &["settings-window", "search", "sidebar", "save"]),
    ("[subrole=\"AXSearchField\"]", &["search"]),
    ("[role=\"AXLink\"]", &["Learn more…"]),
    ("[role=\"link\"]", &[]),
    ("[label=\"Search\"]", &["search"]),
    ("[description=\"Search\"]", &["search"]),
    ("[label=\"Sam\"]", &["name-field"]),
    ("checkbox[value=\"1\"]", &["Enable sync"]),
    ("checkbox[value=1]", &["Enable sync"]),
    ("[value=\"Hello world\\nSecond line\"]", &["editor"]),
    // State pseudo-classes.
    ("button:enabled", &["Back", "cancel", "save", "Save"]),
    ("button:disabled", &["Forward"]),
    (":disabled", &["menu-save", "Forward"]),
    (":focused", &["search"]),
    (":selected", &["AXRow"]),
    ("row:selected text", &["General"]),
    ("image:visible", &[]),
    ("image:not(:visible)", &["Avatar"]),
    ("button:visible", BUTTONS),
    (
        ":actionable",
        &["New", "Back", "Enable sync", "Send analytics", "Theme", "Learn more…", "cancel", "save", "Save"],
    ),
    (":has-action(AXShowMenu)", &["Theme"]),
    (":has-action(showmenu)", &["Theme"]),
    (":has-action(\"AXShowMenu\")", &["Theme"]),
    ("menuitem:has-action(press)", &["New", "menu-save"]),
    (":has-action(AXRaise)", &[]),
    (":text(\"sam\")", &["name-field", "sam@example.com"]),
    (":text(\"SAVE\")", &["menu-save", "save", "Save"]),
    (":text(\"second line\")", &["editor"]),
    ("checkbox:text(\"1\")", &["Enable sync"]),
    // Combinators.
    ("window button", BUTTONS),
    ("window > button", &["Save"]),
    ("#toolbar > button", &["Back", "Forward"]),
    ("#toolbar > *", &["Back", "Forward", "search"]),
    ("app > window", &["settings-window", "Untitled"]),
    ("app > button", &[]),
    ("app window group > button", &["cancel", "save"]),
    ("window group text", &["General", "Accounts", "Advanced", "Name", "Email"]),
    ("#sidebar text", &["General", "Accounts", "Advanced"]),
    ("outline > row > text", &["General", "Accounts", "Advanced"]),
    ("outline > text", &[]),
    ("window[title~=\"settings\"] button[title=\"Save\"]:enabled", &["save"]),
    ("text + textfield", &["name-field", "sam@example.com"]),
    ("textfield + text", &["Email"]),
    ("#cancel + button", &["save"]),
    ("button + #cancel", &[]),
    ("text ~ checkbox", &["Enable sync", "Send analytics"]),
    ("checkbox ~ button", &["cancel", "save"]),
    ("button ~ button", &["Forward", "save"]),
    ("#toolbar ~ group > button", &["cancel", "save"]),
    ("#toolbar + group text", &["General", "Accounts", "Advanced"]),
    ("row + row > text", &["Accounts", "Advanced"]),
    ("row:selected ~ row text", &["Accounts", "Advanced"]),
    ("* > * > * > * > * > * > text", &[]),
    ("* > * > * > * > * > text", &["General", "Accounts", "Advanced"]),
    ("* > * > * > * > text", &["General", "Accounts", "Advanced"]),
    // Positional pseudo-classes select from the matches of the selector so far.
    ("button:first", &["Back"]),
    ("button:nth(0)", &["Back"]),
    ("button:nth(1)", &["Forward"]),
    ("button:last", &["Save"]),
    ("button:nth(-1)", &["Save"]),
    ("button:nth(-2)", &["save"]),
    ("button:nth(4)", &["Save"]),
    ("button:nth(5)", &[]),
    ("button:nth(-6)", &[]),
    ("button:enabled:nth(1)", &["cancel"]),
    ("button:nth(1):enabled", &["cancel"]),
    ("window:last button", &["Save"]),
    ("window:first button:last", &["save"]),
    ("window:first > button", &[]),
    ("row:nth(1) text", &["Accounts"]),
    ("window button:first", &["Back"]),
    ("window:nth(1) button:first", &["Save"]),
    ("\"Save\":last", &["Save"]),
    ("*:first", &["Notes"]),
    ("*:last", &["Save"]),
    ("button:first, button:last", &["Back", "Save"]),
    // :has and :not.
    ("group:has(checkbox)", &["content"]),
    ("window:has(textarea)", &["Untitled"]),
    ("window:has(> textarea)", &["Untitled"]),
    ("window:has(> checkbox)", &[]),
    ("group:has(> checkbox:has-action(AXPress))", &["content"]),
    ("*:has(> text + textfield)", &["content"]),
    ("*:has(> *:has(> row))", &["sidebar"]),
    ("row:has(> text)", &["AXRow", "AXRow", "AXRow"]),
    ("window:has(checkbox)", &["settings-window"]),
    ("row:has(text[value=\"Accounts\"])", &["AXRow"]),
    ("*:has(> row)", &["AXOutline"]),
    ("text:has(+ textfield)", &["Name", "Email"]),
    ("textfield:has(+ text)", &["name-field"]),
    (
        "group > *:has(~ #save)",
        &[
            "Name",
            "name-field",
            "Email",
            "sam@example.com",
            "Enable sync",
            "Send analytics",
            "Theme",
            "Learn more…",
            "Avatar",
            "cancel",
        ],
    ),
    ("*:has(~ group checkbox)", &["toolbar", "sidebar"]),
    ("*:has(+ group checkbox)", &["sidebar"]),
    ("window:has(button, textarea)", &["settings-window", "Untitled"]),
    ("window:has(#toolbar > button:disabled)", &["settings-window"]),
    ("*:has(> #toolbar button)", &["settings-window"]),
    ("group:has(group)", &[]),
    ("app:has(app)", &[]),
    ("window:has(row:has(text[value=\"General\"]))", &["settings-window"]),
    ("button:not(:enabled)", &["Forward"]),
    ("button:not(#save, #cancel)", &["Back", "Forward", "Save"]),
    ("button:not(window > button)", &["Back", "Forward", "cancel", "save"]),
    ("button:not(#toolbar *)", &["cancel", "save", "Save"]),
    ("window:not(:has(textarea))", &["settings-window"]),
    ("button:not(:not(#save))", &["save"]),
    ("button:not(*)", &[]),
    // Spatial relations.
    ("textfield:right-of(\"Name\")", &["name-field"]),
    ("textfield:right-of(text)", &["name-field", "sam@example.com"]),
    ("text:left-of(textfield)", &["Name", "Email"]),
    ("textfield:below(#name-field)", &["sam@example.com"]),
    ("checkbox:below(\"Email\")", &["Enable sync", "Send analytics"]),
    ("text:above(text[value=\"Email\"])", &["Name"]),
    ("textfield:above(textfield)", &["search", "name-field"]),
    ("button:left-of(#save)", &["cancel"]),
    ("button:right-of(#cancel)", &["save"]),
    ("button:near(#save, 20)", &["cancel"]),
    ("button:near(#save)", &["cancel"]),
    ("button:near(#cancel, 5)", &[]),
    ("button:near(#cancel, 10)", &["save"]),
    ("button:near(button:first, 5px)", &["Forward"]),
    ("checkbox:near(checkbox, 10)", &["Enable sync", "Send analytics"]),
    ("*:near(image)", &[]),
    ("image:near(button)", &[]),
    ("textfield:below(\"Name\", \"Email\")", &[]),
    ("checkbox:below(text:last)", &["Enable sync", "Send analytics"]),
    ("checkbox:below(checkbox)", &["Send analytics"]),
    (":within(100, 100, 800, 40)", &["toolbar", "Back", "Forward", "search"]),
    ("button:within(0, 0, 2000, 2000)", BUTTONS),
    ("button:within(0, 0, 500, 500)", &["Back", "Forward", "Save"]),
    ("image:within(0, 0, 2000, 2000)", &[]),
    // Lists are unions in document order, without duplicates.
    ("#save, #cancel", &["cancel", "save"]),
    ("button, #save, \"Save\"", &["menu-save", "Back", "Forward", "cancel", "save", "Save"]),
    ("link, slider, image", &["Learn more…", "Avatar"]),
];

#[test]
fn fixture_queries() {
    let tree = fixture();
    for &(selector, want) in CASES {
        assert_eq!(query(&tree, selector), want, "`{selector}`");
    }
}

#[test]
fn universal_selector_sees_every_element() {
    let tree = fixture();
    let all = query(&tree, "*");
    assert_eq!(all.len(), tree.root.count());
    assert_eq!(all.len(), 35);
    let in_order: Vec<String> = tree.root.iter().map(|(e, _)| tag(e)).collect();
    assert_eq!(all, in_order);
    assert_eq!(query(&tree, "*:visible").len(), 19);
    assert_eq!(query(&tree, ":not(:visible)").len(), 16);
    assert_eq!(query(&tree, ":enabled").len(), 33);
}

#[test]
fn paths_resolve_and_round_trip() {
    let tree = fixture();
    let save = select_one(&tree, "#save").unwrap();
    assert_eq!(save.path, ElementPath(vec![1, 2, 10]));
    assert_eq!(save.path.to_string(), "/1/2/10");
    assert_eq!("/1/2/10".parse::<ElementPath>().unwrap(), save.path);
    assert_eq!("/".parse::<ElementPath>().unwrap(), ElementPath::root());
    assert!("1/2".parse::<ElementPath>().is_err());
    assert!("/1/x".parse::<ElementPath>().is_err());
    assert!(std::ptr::eq(save.path.resolve(&tree.root).unwrap(), save.element));
    assert_eq!(
        save.path.parent().unwrap().resolve(&tree.root).unwrap().identifier.as_deref(),
        Some("content")
    );
    assert_eq!(save.path.depth(), 3);
    assert_eq!(ElementPath::root().parent(), None);
    assert!(ElementPath(vec![9]).resolve(&tree.root).is_none());
    assert_eq!(serde_json::to_string(&save.path).unwrap(), "[1,2,10]");
    assert_eq!(serde_json::from_str::<ElementPath>("[1,2,10]").unwrap(), save.path);
    assert_eq!(select_one(&tree, "app").unwrap().path, ElementPath::root());

    // A path found in one snapshot can be re-resolved in a later (mutated) one.
    let mut later = fixture();
    save.path.resolve_mut(&mut later.root).unwrap().enabled = false;
    assert!(!save.path.resolve(&later.root).unwrap().enabled);
    assert!(query(&later, "button#save:enabled").is_empty());

    let index = Index::new(&tree);
    assert_eq!(index.len(), 35);
    assert!(!index.is_empty());
    assert!(std::ptr::eq(index.root(), &tree.root));
    assert!(std::ptr::eq(index.get(&save.path).unwrap(), save.element));
    assert!(index.get(&ElementPath(vec![1, 2, 11])).is_none());
    assert!(index.get(&ElementPath(vec![3])).is_none());
    assert_eq!(index.parent_of(&save.path), Some(ElementPath(vec![1, 2])));
    assert_eq!(index.parent_of(&ElementPath::root()), None);
    for (element, path) in index.iter() {
        assert!(std::ptr::eq(path.resolve(&tree.root).unwrap(), element));
    }
}

#[test]
fn matches_tests_a_single_element() {
    let tree = fixture();
    let save = ElementPath(vec![1, 2, 10]);
    let index = Index::new(&tree);
    for (selector, want) in [
        ("button", true),
        ("#content > button:enabled", true),
        ("window button:last", false),
        ("#content button:last", true),
        ("textfield", false),
        ("button:right-of(#cancel)", true),
        ("button:has(*)", false),
        ("#save, #cancel", true),
        ("#cancel + *", true),
    ] {
        let sel = Selector::parse(selector).unwrap();
        assert_eq!(sel.matches(&tree, &save), want, "{selector}");
        assert_eq!(index.matches(&sel, &save), want, "{selector} (index)");
        assert_eq!(cu_query::matches(&tree, &save, selector).unwrap(), want);
    }
    let any = Selector::parse("*").unwrap();
    assert!(any.matches(&tree, &ElementPath::root()));
    assert!(!any.matches(&tree, &ElementPath(vec![7, 7])));
    assert!(!index.matches(&any, &ElementPath(vec![7, 7])));
    assert!(cu_query::matches(&tree, &save, "a:").is_err());
}

#[test]
fn free_functions_parse_and_select() {
    let tree = fixture();
    assert_eq!(select_all(&tree, "button").unwrap().len(), 5);
    assert_eq!(select_all(&tree.root, "button").unwrap().len(), 5);
    assert_eq!(tag(select_first(&tree, "button").unwrap().unwrap().element), "Back");
    assert!(select_first(&tree, "slider").unwrap().is_none());
    assert!(matches!(select_all(&tree, "button["), Err(QueryError::Parse(_))));
    // Queries can start from any subtree; paths are then relative to it.
    let content = select_one(&tree, "#content").unwrap().element;
    let save = select_one(content, "button\"Save\"").unwrap();
    assert_eq!(save.path, ElementPath(vec![10]));
}

#[test]
fn select_one_reports_ambiguity_with_candidates() {
    let tree = fixture();
    assert_eq!(tag(select_one(&tree, "button#save").unwrap().element), "save");

    let err = select_one(&tree, "button").unwrap_err();
    let QueryError::Ambiguous { selector, count, candidates } = &err else { panic!("{err:?}") };
    assert_eq!((selector.as_str(), *count, candidates.len()), ("button", 5, 5));
    assert_eq!(candidates[0].path, ElementPath(vec![1, 0, 0]));
    assert_eq!(candidates[0].description, "AXButton \"Back\" @(110,105 30x30)");
    assert_eq!(candidates[1].description, "AXButton \"Forward\" @(145,105 30x30) (disabled)");
    assert_eq!(candidates[3].description, "AXButton \"Save\" #save @(780,650 90x30)");
    // Each candidate comes with a selector that picks exactly it.
    for candidate in candidates {
        let fix = candidate.selector.as_deref().unwrap();
        assert_eq!(select_one(&tree, fix).unwrap().path, candidate.path, "{fix}");
    }
    assert_eq!(candidates[0].selector.as_deref(), Some("button[title=\"Back\"]"));
    assert_eq!(candidates[3].selector.as_deref(), Some("#save"));
    let text = err.to_string();
    assert!(
        text.starts_with("`button` is ambiguous: it matches 5 elements\n  - AXButton \"Back\""),
        "{text}"
    );
    assert!(text.contains("at /1/2/10 — use `#save`"), "{text}");

    // Long candidate lists are truncated.
    let err = select_one(&tree, "*").unwrap_err();
    let QueryError::Ambiguous { count, candidates, .. } = &err else { panic!("{err:?}") };
    assert_eq!((*count, candidates.len()), (35, 5));
    assert!(err.to_string().ends_with("… and 30 more"), "{err}");

    // The index gives the same answers.
    let index = Index::new(&tree);
    let by_index = index.select_one(&Selector::parse("button").unwrap()).unwrap_err();
    assert_eq!(by_index.to_string(), select_one(&tree, "button").unwrap_err().to_string());
    assert_eq!(tag(index.select_one(&Selector::parse("#save").unwrap()).unwrap().element), "save");
}

#[test]
fn select_one_explains_why_nothing_matched() {
    let tree = fixture();
    let full_hint = |selector: &str| match select_one(&tree, selector).unwrap_err() {
        QueryError::NotFound { hint, .. } => hint.unwrap_or_default(),
        other => panic!("{selector}: {other:?}"),
    };
    // The reason; the nearest miss that follows it is tested in tests/explain.rs.
    let hint =
        |selector: &str| full_hint(selector).split("; nearest: ").next().unwrap_or_default().to_string();
    assert_eq!(
        full_hint("window button[title=\"Nope\"]").split("; nearest: ").nth(1),
        Some("`#save` (title is \"Save\")")
    );
    assert_eq!(
        full_hint("#toolbar > text").split("; nearest: ").nth(1),
        Some("`statictext[value=\"General\"]` (not where `#toolbar >` puts it)")
    );
    assert_eq!(hint("buton"), "no element has role `buton`; did you mean `button`?");
    assert_eq!(hint("window buttn[title=\"Save\"]"), "no element has role `buttn`; did you mean `button`?");
    assert_eq!(hint("window slider"), "no element has role `slider`");
    assert_eq!(hint("window:has(sldier)"), "no element has role `sldier`; did you mean `slider`?");
    assert_eq!(
        hint("window button[title=\"Nope\"]"),
        "`window button` matches 5 element(s), but none of them match `[title=\"Nope\"]`"
    );
    assert_eq!(
        hint("button:enabled[title=\"Forward\"]"),
        "`button:enabled` matches 4 element(s), but none of them match `[title=\"Forward\"]`"
    );
    assert_eq!(
        hint("#toolbar > text"),
        "`#toolbar` matches 1 element(s), but `#toolbar > text` matches none"
    );
    assert_eq!(hint("#nope button"), "nothing matches `#nope`");
    assert_eq!(hint("window #nope"), "nothing matches `#nope` after `window` (2 match(es))");
    assert_eq!(hint("#a, #b"), "");
    let err = select_one(&tree, "buton").unwrap_err();
    assert_eq!(
        err.to_string(),
        "no element matches `buton` (no element has role `buton`; did you mean `button`?)"
    );
    assert_eq!(select_one(&tree, "#a, #b").unwrap_err().to_string(), "no element matches `#a, #b`");
}

#[test]
fn case_and_prefix_insensitive_roles_in_the_tree() {
    // Backends that report roles without the AX prefix, or in another case, still match.
    use common::{el, Build};
    let root = el("Window").kids(vec![
        el("button").title("a"),
        el("AXBUTTON").title("b"),
        el("AXButton").title("c"),
    ]);
    assert_eq!(
        common::check_consistent(&root, &Selector::parse("window > button").unwrap()),
        ["a", "b", "c"]
    );
    assert_eq!(common::check_consistent(&root, &Selector::parse("[role=\"button\"]").unwrap()), ["a"]);
    assert_eq!(common::check_consistent(&root, &Selector::parse("AXButton:last").unwrap()), ["c"]);
}

#[test]
fn single_element_tree() {
    use common::el;
    let root = el("AXButton");
    for (selector, want) in
        [("button", 1), ("*", 1), ("* *", 0), ("* > *", 0), (":has(*)", 0), ("button:last", 1), ("* + *", 0)]
    {
        assert_eq!(
            common::check_consistent(&root, &Selector::parse(selector).unwrap()).len(),
            want,
            "{selector}"
        );
    }
}

#[test]
fn deep_trees_do_not_overflow() {
    use common::el;
    let mut root = el("AXButton");
    for i in 0..2000 {
        let mut parent = el(if i % 2 == 0 { "AXGroup" } else { "AXRow" });
        parent.children.push(root);
        root = parent;
    }
    let sel = Selector::parse("row group > row button").unwrap();
    assert_eq!(common::check_consistent(&root, &sel).len(), 1);
    let found = sel.select_one(&root).unwrap();
    assert_eq!(found.path.depth(), 2000);
    assert_eq!(common::check_consistent(&root, &Selector::parse("group:has(button)").unwrap()).len(), 1000);
    // Tear down iteratively: dropping a 2000-deep tree recursively is cu-core's concern, not ours.
    let mut next = Some(root);
    while let Some(mut e) = next {
        next = e.children.pop();
    }
}

#[test]
fn selectors_and_indexes_are_thread_safe() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Selector>();
    assert_send_sync::<Index<'static>>();
    assert_send_sync::<QueryError>();
    assert_send_sync::<cu_query::Match<'static>>();

    // One parsed selector and one index can serve many threads at once.
    let tree = fixture();
    let index = Index::new(&tree);
    let selector = Selector::parse("window button:enabled").unwrap();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                assert_eq!(index.select_all(&selector).len(), 4);
                assert_eq!(selector.select_all(&tree).len(), 4);
            });
        }
    });
}
