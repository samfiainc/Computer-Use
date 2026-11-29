//! The language additions of the second pass: structural positions, `:closest`, numeric and
//! boolean properties, `:in-window`, `:visible-in` and text normalisation. Every query runs
//! through the walk and the index (`common::query`) and is compared with the reference.

mod common;

use common::reference::Flat;
use common::{fixture, query};
use cu_query::{parse, Selector};

/// `(selector, tags of the expected matches in document order)`; see `common::fixture`.
const CASES: &[(&str, &[&str])] = &[
    // Structural positions (1-based, among siblings).
    ("button:first-child", &["Back"]),
    ("button:last-child", &["save", "Save"]),
    ("text:only-child", &["General", "Accounts", "Advanced"]),
    ("menu:only-child", &["AXMenu"]),
    ("#content > :nth-child(2)", &["name-field"]),
    (
        "#content > :nth-child(2n)",
        &["name-field", "sam@example.com", "Send analytics", "Learn more…", "cancel"],
    ),
    (
        "#content > :nth-child(even)",
        &["name-field", "sam@example.com", "Send analytics", "Learn more…", "cancel"],
    ),
    ("#content > :nth-child(-n+2)", &["Name", "name-field"]),
    ("#content > :nth-child(n+10)", &["cancel", "save"]),
    ("#content > :nth-last-child(1)", &["save"]),
    ("#content > :nth-last-child(-n+2)", &["cancel", "save"]),
    ("#content > :nth-child(2 of checkbox)", &["Send analytics"]),
    ("#content > :nth-child(odd of text, textfield)", &["Name", "Email"]),
    ("#content > :nth-last-child(1 of text)", &["Email"]),
    ("row:nth-child(even) text", &["Accounts"]),
    ("button:nth-child(1 of :disabled)", &["Forward"]),
    ("app:first-child", &["Notes"]),
    // :closest — the nearest ancestor-or-self.
    ("\"General\":closest(outline)", &["AXOutline"]),
    ("#save:closest(group)", &["content"]),
    ("#save:closest(window)", &["settings-window"]),
    ("button:closest(group)", &["content"]),
    ("button:closest(window, toolbar)", &["settings-window", "toolbar", "Untitled"]),
    ("#save:closest(*)", &["save"]),
    ("#save:closest(group) > text", &["Name", "Email"]),
    ("window #save:closest(group)", &["content"]),
    // Other parts of the compound describe the starting elements; conditions on the ancestor
    // go inside the parentheses.
    ("text:closest(row:selected) text", &["General"]),
    ("text:closest(row):selected", &[]),
    ("text:first:closest(group)", &["sidebar"]),
    ("#nope:closest(window)", &[]),
    ("button:closest(slider)", &[]),
    // Numeric and boolean properties.
    ("button[width>80]", &["cancel", "save"]),
    ("button[width>=80]", &["cancel", "save", "Save"]),
    ("textfield[width=200]", &["search", "name-field", "sam@example.com"]),
    ("button[x<200]", &["Back", "Forward", "Save"]),
    ("button[center-x=125]", &["Back"]),
    ("button[right>=870]", &["save"]),
    ("checkbox[y>=250][bottom<=270]", &["Send analytics"]),
    ("[enabled=false]", &["menu-save", "Forward"]),
    ("button[enabled=false]", &["Forward"]),
    ("button[enabled!=true]", &["Forward"]),
    ("[focused]", &["search"]),
    ("[focused=true]", &["search"]),
    ("row[selected] text", &["General"]),
    ("group[children>1]", &["content"]),
    ("outline > row[children=1]", &["AXRow", "AXRow", "AXRow"]),
    ("image[width]", &[]),
    ("image[width!=5]", &["Avatar"]),
    ("image[width<5]", &[]),
    // Window scoping.
    (":in-window(\"untitled\")", &["Untitled", "editor", "Save"]),
    ("button:in-window(\"SETTINGS\")", &["Back", "Forward", "cancel", "save"]),
    ("button:in-window(\"nope\")", &[]),
    ("window:in-window(\"notes\")", &["settings-window"]),
    // Viewport intersection.
    ("button:visible-in(0, 0, 200, 200)", &["Back", "Forward"]),
    ("*:visible-in(0, 0, 60, 60)", &["Untitled"]),
    ("button:visible-in(0, 0, 110, 200)", &[]),
    ("button:visible-in(870, 680, 10, 10)", &[]),
    // Normalised text.
    ("[title=\"Settings - Notes\" n]", &["settings-window"]),
    ("[title=\"settings - notes\" in]", &["settings-window"]),
    ("[title=\"settings - notes\" i n]", &["settings-window"]),
    ("[title=\"Settings - Notes\"]", &[]),
    ("[title=\"Learn more...\" n]", &["Learn more…"]),
    ("[title^=\"learn  more\" in]", &["Learn more…"]),
    ("[title~=\"more...\" n]", &["Learn more…"]),
    ("[title=~\"Notes$\" n]", &["Notes", "settings-window"]),
    (":text(\"settings - notes\" n)", &["settings-window"]),
    (":text(\"settings - notes\")", &[]),
    ("[value=\"hello world second line\" in]", &["editor"]),
];

#[test]
fn new_selectors_on_the_fixture() {
    let tree = fixture();
    let flat = Flat::new(&tree.root);
    for (selector, expected) in CASES {
        assert_eq!(query(&tree, selector), *expected, "`{selector}`");
        // And the reference agrees.
        let sel = Selector::parse(selector).unwrap();
        let hits = flat.list(sel.ast());
        let reference: Vec<String> =
            (0..flat.len()).filter(|&i| hits[i]).map(|i| common::tag(flat.els[i])).collect();
        assert_eq!(reference, *expected, "reference for `{selector}`");
    }
}

#[test]
fn new_syntax_round_trips() {
    for (text, canonical) in [
        ("a:first-child", "a:first-child"),
        ("a:nth-child( 2N + 1 )", "a:nth-child(2n+1)"),
        ("a:nth-child(odd)", "a:nth-child(2n+1)"),
        ("a:nth-child(even)", "a:nth-child(2n)"),
        ("a:nth-child(-n+3)", "a:nth-child(-n+3)"),
        ("a:nth-child(+5)", "a:nth-child(5)"),
        ("a:nth-child(n)", "a:nth-child(n)"),
        ("a:nth-child(3n-2)", "a:nth-child(3n-2)"),
        ("a:nth-last-child(2 of b,c)", "a:nth-last-child(2 of b, c)"),
        ("a:nth-child(2 of :not(b))", "a:nth-child(2 of :not(b))"),
        ("a:closest( b , c )", "a:closest(b, c)"),
        ("a:closest(b) > c", "a:closest(b) > c"),
        ("[width>100]", "[width>100]"),
        ("[w >= 1.5]", "[width>=1.5]"),
        ("[cx<-3]", "[center-x<-3]"),
        ("[enabled]", "[enabled]"),
        ("[enabled=FALSE]", "[enabled=false]"),
        ("[enabled=1]", "[enabled=true]"),
        ("[focused!=true]", "[focused!=true]"),
        ("[children=0]", "[children=0]"),
        ("[width=\"20\"]", "[width=20]"),
        (":in-window(Settings)", ":in-window(\"Settings\")"),
        (":visible-in(0,0,10,10)", ":visible-in(0, 0, 10, 10)"),
        ("[title=\"x\" n]", "[title=\"x\" n]"),
        ("[title=\"x\" ni]", "[title=\"x\" in]"),
        ("[title=\"x\" i n]", "[title=\"x\" in]"),
        ("[title=\"x\" s]", "[title=\"x\"]"),
        (":text(\"x\" n)", ":text(\"x\" n)"),
        (":text(\"x\" i)", ":text(\"x\")"),
    ] {
        let ast = parse(text).unwrap_or_else(|e| panic!("{text}\n{e}"));
        assert_eq!(ast.to_string(), canonical, "{text}");
        assert_eq!(parse(canonical).unwrap(), ast, "{canonical}");
    }
}

#[test]
fn of_lists_and_closest_compose_with_the_rest_of_the_language() {
    let tree = fixture();
    // A position inside a spatial anchor, and :closest feeding a spatial test.
    assert_eq!(query(&tree, "textfield:right-of(#content > :nth-child(1))"), ["name-field"]);
    assert_eq!(query(&tree, "button:below(#search:closest(toolbar))"), ["cancel", "save", "Save"]);
    // A positional pseudo-class after :closest still applies to the starting elements.
    assert_eq!(query(&tree, "button:closest(window):last"), ["Untitled"]);
    // Selector lists with :closest in one alternative.
    assert_eq!(query(&tree, "#save:closest(group), #search"), ["search", "content"]);
}
