//! cu-observe renders element kinds with short names (`button`, `searchfield`, `switch`) that
//! an agent may well copy into a cu-query selector. This compares the two vocabularies over
//! every role / subrole pair either crate knows: for each kind name, does the selector of the
//! same name match exactly the elements cu-observe gives that name?
//!
//! They are separate vocabularies by design (cu-observe folds roles for reading, cu-query
//! matches the role attribute), so they do not fully agree; the disagreements are pinned here
//! so a change to either side is a deliberate one. See `crates/cu-wait/CROSS_CRATE.md`.

use std::collections::BTreeMap;

use cu_core::{Element, Tree};
use cu_observe::role::Kind;
use cu_query::Selector;

const ROLES: &[&str] = &[
    "AXButton",
    "AXMenuButton",
    "AXDockItem",
    "AXLink",
    "AXTextField",
    "AXSecureTextField",
    "AXDateField",
    "AXTimeField",
    "AXTextArea",
    "AXSearchField",
    "AXCheckBox",
    "AXSwitch",
    "AXToggle",
    "AXRadioButton",
    "AXTab",
    "AXPopUpButton",
    "AXComboBox",
    "AXSlider",
    "AXIncrementor",
    "AXStepper",
    "AXMenuItem",
    "AXMenuBarItem",
    "AXDisclosureTriangle",
    "AXColorWell",
    "AXRow",
    "AXCell",
    "AXStaticText",
    "AXHeading",
    "AXImage",
    "AXApplication",
    "AXWindow",
    "AXDrawer",
    "AXPopover",
    "AXSheet",
    "AXDialog",
    "AXToolbar",
    "AXTabGroup",
    "AXList",
    "AXRadioGroup",
    "AXTable",
    "AXGrid",
    "AXOutline",
    "AXBrowser",
    "AXMenu",
    "AXMenuBar",
    "AXWebArea",
    "AXGroup",
    "AXLayoutArea",
    "AXBusyIndicator",
    "AXProgressIndicator",
    "AXScrollArea",
    "AXSplitGroup",
    "AXScrollBar",
    "AXSplitter",
    "AXValueIndicator",
    "AXGrowArea",
    "AXColumn",
];

/// Subroles as macOS actually reports them, on the roles that carry them.
const SUBROLED: &[(&str, &str)] = &[
    ("AXCheckBox", "AXSwitch"),
    ("AXTextField", "AXSearchField"),
    ("AXRadioButton", "AXTabButton"),
    ("AXWindow", "AXDialog"),
    ("AXWindow", "AXStandardWindow"),
    ("AXRow", "AXOutlineRow"),
    ("AXButton", "AXCloseButton"),
];

#[test]
fn observe_kind_names_versus_query_role_names() {
    let mut root = Element::new("AXGroup");
    let mut pairs = Vec::new();
    let combos = ROLES.iter().map(|r| (*r, None)).chain(SUBROLED.iter().map(|(r, s)| (*r, Some(*s))));
    for (role, subrole) in combos {
        let mut e = Element::new(role);
        e.subrole = subrole.map(str::to_string);
        e.title = Some(format!("{role}/{}", subrole.unwrap_or("-")));
        pairs.push((e.title.clone().unwrap(), Kind::of(&e)));
        root.children.push(e);
    }
    let tree = Tree { pid: 1, app_name: "t".into(), root, truncated: false };

    // name -> (elements cu-observe calls that, elements cu-query's selector of that name matches)
    let mut table: BTreeMap<&str, (Vec<String>, Vec<String>)> = BTreeMap::new();
    for (title, kind) in &pairs {
        if let Some(name) = kind.name() {
            table.entry(name).or_default().0.push(title.clone());
        }
    }
    let mut disagree = Vec::new();
    for (name, (observe, query)) in &mut table {
        let selector: Selector = format!("{name}[title]").parse().unwrap();
        *query = selector
            .select_all(&tree)
            .iter()
            .filter(|m| m.element.role != "AXGroup" || m.element.title.is_some())
            .map(|m| m.element.title.clone().unwrap_or_default())
            .collect();
        observe.sort();
        query.sort();
        if observe != query {
            disagree.push(*name);
        }
    }
    // Kind names whose cu-query reading differs (wider, narrower or empty). Every other kind
    // name selects exactly what cu-observe labels with it.
    let expected = [
        "button",      // observe adds AXMenuButton / AXDockItem; query `button` is AXButton only
        "checkbox",    // an AXCheckBox with subrole AXSwitch is a `switch` to observe
        "dialog",      // observe: AXDialog role or dialog subroles; query: role AXDialog only
        "group",       // observe folds layout areas and indicators into `group`
        "list",        // observe adds AXRadioGroup
        "outline",     // observe adds AXBrowser
        "radio",       // observe calls AXRadioButton/AXTabButton a `tab`
        "searchfield", // observe: AXSearchField subrole; query: role AXSearchField only
        "stepper",     // observe adds AXStepper; query aliases stepper to AXIncrementor
        "switch",      // observe: AXSwitch subrole and AXToggle; query: role AXSwitch only
        "tab",         // observe: AXTabButton subrole; query: role AXTab only
        "table",       // observe adds AXGrid
        "textfield",   // observe adds secure / date / time fields
        "window",      // observe adds AXDrawer / AXPopover
    ];
    let mut expected: Vec<&str> = expected.to_vec();
    expected.sort();
    disagree.sort();
    assert_eq!(disagree, expected, "the kind-name / selector vocabularies changed: {table:#?}");
}
