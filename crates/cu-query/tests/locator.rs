//! Locators: capture an element, change the tree, find it again.

mod common;

use common::{el, fixture, random_tree, tag, Build, Rng};
use cu_core::{Element, Rect};
use cu_query::{select_one, ElementPath, Index, Locator, Selector, Strategy};

fn capture(tree: &cu_core::Tree, selector: &str) -> Locator {
    let found = select_one(tree, selector).unwrap();
    Locator::capture(tree, &found.path).unwrap()
}

#[test]
fn an_unchanged_tree_resolves_exactly() {
    let tree = fixture();
    for selector in
        ["#save", "button[title=\"Back\"]", "outline row:nth(1)", "#content > text:nth-last-child(1 of text)"]
    {
        let locator = capture(&tree, selector);
        let found = locator.resolve(&tree).unwrap();
        assert_eq!(found.path, select_one(&tree, selector).unwrap().path, "{selector}");
        assert!(found.confidence > 0.99, "{selector}: {}", found.confidence);
        assert_eq!(found.strategy, Strategy::Selector, "{selector}");
    }
}

#[test]
fn insertions_and_moves_are_survived() {
    let tree = fixture();
    let save = capture(&tree, "#save");
    let back = capture(&tree, "button[title=\"Back\"]");
    let mut changed = tree.clone();
    // Insert elements before both targets and move the settings window.
    changed.root.children[1].children[2].children.insert(0, el("AXStaticText").value("Banner"));
    changed.root.children[1].children[0].children.insert(0, el("AXButton").title("Home"));
    shift(&mut changed.root.children[1], 40.0, 25.0);
    let found = save.resolve(&changed).unwrap();
    assert_eq!(tag(found.element), "save");
    assert!(found.confidence > 0.85, "{}", found.confidence);
    let found = back.resolve(&changed).unwrap();
    assert_eq!(tag(found.element), "Back");
    assert!(found.confidence > 0.7, "{}", found.confidence);
}

#[test]
fn a_renamed_element_is_found_by_position_with_less_confidence() {
    let tree = fixture();
    let back = capture(&tree, "button[title=\"Back\"]");
    let mut changed = tree.clone();
    changed.root.children[1].children[0].children[0].title = Some("Zurück".into());
    let found = back.resolve(&changed).unwrap();
    assert_eq!(found.path, ElementPath(vec![1, 0, 0]));
    assert!(matches!(found.strategy, Strategy::Path | Strategy::Frame), "{:?}", found.strategy);
    assert!(found.confidence > 0.3 && found.confidence < 0.8, "{}", found.confidence);
}

#[test]
fn a_removed_element_is_not_found_confidently() {
    let tree = fixture();
    let save = capture(&tree, "#save");
    let mut changed = tree.clone();
    changed.root.children[1].children[2].children.pop();
    if let Some(found) = save.resolve(&changed) {
        assert!(found.confidence < 0.6, "{} {:?}", found.confidence, found.element);
    }
}

#[test]
fn ambiguity_shows_in_the_runner_up() {
    let tree = fixture();
    let save = capture(&tree, "#save");
    let mut changed = tree.clone();
    // Two identical copies where there was one.
    let copy = changed.root.children[1].children[2].children[10].clone();
    changed.root.children[1].children[2].children.push(copy);
    let found = save.resolve(&changed).unwrap();
    let runner_up = found.runner_up.unwrap();
    assert!(found.confidence - runner_up < 0.15, "{} vs {runner_up}", found.confidence);
}

#[test]
fn hand_written_selectors_resolve_with_confidence_by_uniqueness() {
    let tree = fixture();
    let one = Locator::from_selector(Selector::parse("#save").unwrap()).resolve(&tree).unwrap();
    assert_eq!((tag(one.element), one.confidence), ("save".to_string(), 1.0));
    let two = Locator::from_selector(Selector::parse("button\"Save\"").unwrap());
    let found = Index::new(&tree).resolve_all(&two, 10);
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|r| (r.confidence - 0.5).abs() < 1e-6));
    assert!(Locator::from_selector(Selector::parse("slider").unwrap()).resolve(&tree).is_none());
}

#[test]
fn locators_serialize() {
    let tree = fixture();
    let locator = capture(&tree, "#content > text:first-child");
    let json = serde_json::to_string(&locator).unwrap();
    assert!(json.contains("\"selector\":"), "{json}");
    let back: Locator = serde_json::from_str(&json).unwrap();
    assert_eq!(back, locator);
    let minimal: Locator = serde_json::from_str(r##"{"selector": "#save"}"##).unwrap();
    assert_eq!(tag(minimal.resolve(&tree).unwrap().element), "save");
}

#[test]
fn random_trees_resolve_their_own_elements() {
    let mut rng = Rng::new(808);
    for seed in 0..40 {
        let root = random_tree(&mut rng, 2 + seed * 3);
        let index = Index::new(&root);
        let paths: Vec<ElementPath> = index.iter().map(|(_, p)| p).collect();
        for _ in 0..6 {
            let path = &paths[rng.below(paths.len())];
            let locator = index.locator(path).unwrap();
            let found = index.resolve(&locator).unwrap();
            // The generated selector is unique, so the element itself always wins.
            assert_eq!(&found.path, path, "seed {seed}: {locator:?}");
            assert!(found.confidence > 0.99);
            // And mutated trees never make resolution panic.
            let mut changed = root.clone();
            mutate(&mut changed, &mut rng);
            let _ = locator.resolve(&changed);
        }
    }
}

fn shift(e: &mut Element, dx: f64, dy: f64) {
    if let Some(f) = e.frame.as_mut() {
        *f = Rect::new(f.x + dx, f.y + dy, f.width, f.height);
    }
    e.children.iter_mut().for_each(|c| shift(c, dx, dy));
}

fn mutate(e: &mut Element, rng: &mut Rng) {
    if rng.chance(20) {
        let at = rng.below(e.children.len() + 1);
        e.children.insert(at, el("AXButton").title("Inserted"));
    }
    if rng.chance(10) && !e.children.is_empty() {
        let at = rng.below(e.children.len());
        e.children.remove(at);
    }
    if rng.chance(10) {
        e.title = Some("Renamed".into());
    }
    e.children.iter_mut().for_each(|c| mutate(c, rng));
}
