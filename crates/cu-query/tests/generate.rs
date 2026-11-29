//! Selector generation: readable output on the fixture, and the round-trip property — the
//! generated selector selects exactly the element it was generated for — on random trees.

mod common;

use common::{el, fixture, random_tree, Build, Rng};
use cu_core::Element;
use cu_query::{selector_for, ElementPath, Index, Selector};

/// Generate a selector for every element and check it selects exactly that element, both
/// directly and after a trip through text.
fn assert_round_trips(root: &Element) {
    let index = Index::new(root);
    for (element, path) in index.iter() {
        let sel = index.selector_for(&path).unwrap_or_else(|| panic!("no selector for {path}"));
        let found = sel.select_all(root);
        assert_eq!(found.len(), 1, "`{sel}` for {path} matched {} elements", found.len());
        assert!(std::ptr::eq(found[0].element, element), "`{sel}` for {path} found {}", found[0].path);
        assert_eq!(found[0].path, path);
        assert_eq!(index.select_all(&sel), found, "`{sel}` through the index");

        let text = sel.to_string();
        let reparsed =
            Selector::parse(&text).unwrap_or_else(|e| panic!("generated `{text}` does not parse:\n{e}"));
        assert_eq!(reparsed, sel, "`{text}` changed meaning when reparsed");
        assert_eq!(reparsed.select_one(root).unwrap().path, path, "`{text}` after reparsing");
    }
}

#[test]
fn fixture_selectors_are_short_and_stable() {
    let tree = fixture();
    let index = Index::new(&tree);
    let generated = |path: &[usize]| index.selector_for(&ElementPath(path.to_vec())).unwrap().to_string();
    for (path, want) in [
        // Identifier first.
        (&[1, 2, 10][..], "#save"),
        (&[1, 0, 2], "#search"),
        (&[1][..], "#settings-window"),
        // Then role + label.
        (&[1, 0, 0], "button[title=\"Back\"]"),
        (&[2], "window[title=\"Untitled\"]"),
        (&[1, 2, 8], "image[description=\"Avatar\"]"),
        (&[1, 2, 0], "statictext[value=\"Name\"]"),
        (&[1, 2, 7], "link[title=\"Learn more…\"]"),
        (&[0, 0, 0, 0], "menuitem[title=\"New\"]"),
        // A unique role is enough.
        (&[], "application[title=\"Notes\"]"),
        (&[0], "menubar"),
        (&[1, 1, 0], "outline"),
        (&[0, 0, 0], "menu"),
        // "Save" is ambiguous by label, but not inside its window.
        (&[2, 1], "window[title=\"Untitled\"] button[title=\"Save\"]"),
        // Values are content, not names: the e-mail field is found by position under its group.
        (&[1, 2, 3], "#content textfield:nth(1)"),
        // Rows have nothing of their own; they are numbered under the nearest ancestor that can
        // be named uniquely (here the only outline).
        (&[1, 1, 0, 0], "outline row:first"),
        (&[1, 1, 0, 2], "outline row:nth(2)"),
    ] {
        assert_eq!(generated(path), want, "path {path:?}");
    }
    assert!(index.selector_for(&ElementPath(vec![9, 9])).is_none());
    assert_eq!(selector_for(&tree, &ElementPath(vec![1, 2, 10])).unwrap().to_string(), "#save");
    assert!(selector_for(&tree, &ElementPath(vec![9])).is_none());
    assert_round_trips(&tree.root);
}

#[test]
fn awkward_identifiers_and_roles() {
    let root = el("AXWindow").kids(vec![
        el("AXButton").ident("_NS:42"),
        el("AXButton").ident("has space"),
        el("AXButton").ident("a.b-c_d"),
        el("AXButton").ident("quote\"d"),
        el("Custom Role").title("x"),
        el("").title("y"),
        el("AXText").title("z"),
        el("AXLabel"),
        el("9lives"),
        el("AXButton").title("line\nbreak"),
        el("AXButton").title("  "),
        el("AXButton").title(&"long ".repeat(40)),
    ]);
    let index = Index::new(&root);
    let generated = |i: usize| index.selector_for(&ElementPath(vec![i])).unwrap().to_string();
    assert_eq!(generated(0), "[identifier=\"_NS:42\"]");
    assert_eq!(generated(1), "[identifier=\"has space\"]");
    assert_eq!(generated(2), "#a.b-c_d");
    assert_eq!(generated(3), "[identifier=\"quote\\\"d\"]");
    assert_eq!(generated(4), "[role=\"Custom Role\"][title=\"x\"]");
    assert_eq!(generated(5), "[role=\"\"][title=\"y\"]");
    // `text` and `label` are aliases for static text, so these roles are spelled out.
    assert_eq!(generated(6), "[role=\"AXText\"][title=\"z\"]");
    assert_eq!(generated(7), "[role=\"AXLabel\"]");
    assert_eq!(generated(8), "[role=\"9lives\"]");
    assert_eq!(generated(9), "button[title=\"line\\nbreak\"]");
    // Blank and very long labels are not used.
    assert_eq!(generated(10), "button:nth(5)");
    assert_eq!(generated(11), "button:nth(6)");
    assert_round_trips(&root);
}

#[test]
fn duplicates_fall_back_to_scoped_then_global_position() {
    let pane = |id: Option<&str>| {
        let mut g = el("AXGroup").kids(vec![
            el("AXButton").title("Add"),
            el("AXButton").title("Add"),
            el("AXButton"),
        ]);
        g.identifier = id.map(str::to_string);
        g
    };
    let root =
        el("AXWindow").kids(vec![pane(Some("left")), pane(Some("right")), pane(None), pane(Some("left"))]);
    let index = Index::new(&root);
    let generated = |path: &[usize]| index.selector_for(&ElementPath(path.to_vec())).unwrap().to_string();
    assert_eq!(generated(&[1]), "#right");
    assert_eq!(generated(&[1, 0]), "#right button[title=\"Add\"]:first");
    assert_eq!(generated(&[1, 1]), "#right button[title=\"Add\"]:nth(1)");
    assert_eq!(generated(&[1, 2]), "#right button:nth(2)");
    // Duplicate identifiers cannot anchor anything.
    assert_eq!(generated(&[0]), "#left:first");
    assert_eq!(generated(&[3]), "#left:nth(1)");
    assert_eq!(generated(&[0, 1]), "button[title=\"Add\"]:nth(1)");
    assert_eq!(generated(&[3, 1]), "button[title=\"Add\"]:nth(7)");
    assert_eq!(generated(&[2]), "group:nth(2)");
    assert_eq!(generated(&[2, 2]), "button:nth(8)");
    assert_round_trips(&root);
}

#[test]
fn generated_selectors_round_trip_on_random_trees() {
    for seed in 0..60 {
        let mut rng = Rng::new(seed);
        let size = 1 + rng.below(if seed % 10 == 0 { 400 } else { 60 });
        let root = random_tree(&mut rng, size);
        assert_eq!(root.count(), size);
        assert_round_trips(&root);
    }
}

#[test]
fn identical_siblings_everywhere() {
    // The worst case for a generator: nothing distinguishes any element but its position.
    fn uniform(depth: usize) -> Element {
        let mut e = el("AXGroup");
        if depth > 0 {
            e.children = (0..3).map(|_| uniform(depth - 1)).collect();
        }
        e
    }
    let root = uniform(4);
    assert_round_trips(&root);
    let index = Index::new(&root);
    assert_eq!(index.selector_for(&ElementPath::root()).unwrap().to_string(), "group:first");
    assert_eq!(index.selector_for(&ElementPath(vec![2, 2, 2, 2])).unwrap().to_string(), "group:nth(120)");
}
