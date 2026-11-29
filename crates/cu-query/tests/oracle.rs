//! An independent reference implementation of the selector semantics — set-based, left to
//! right, straight from the definitions in SELECTORS.md, with none of the engine's machinery
//! (no right-to-left matching, no early exits, no index) — compared against the engine on
//! random trees and random selectors.

mod common;

use common::reference::Flat;
use common::{random_selector, random_tree, Rng};
use cu_core::Element;
use cu_query::{Index, Selector};

fn compare(root: &Element, selector: &Selector) -> usize {
    let flat = Flat::new(root);
    let expected: Vec<usize> =
        flat.list(selector.ast()).iter().enumerate().filter(|(_, &hit)| hit).map(|(e, _)| e).collect();
    let position = |el: &Element| flat.els.iter().position(|e| std::ptr::eq(*e, el)).unwrap();
    let walked: Vec<usize> = selector.select_all(root).iter().map(|m| position(m.element)).collect();
    let indexed: Vec<usize> =
        Index::new(root).select_all(selector).iter().map(|m| position(m.element)).collect();
    assert_eq!(walked, expected, "walk vs reference for `{selector}`");
    assert_eq!(indexed, expected, "index vs reference for `{selector}`");
    expected.len()
}

#[test]
fn engine_agrees_with_the_reference_on_random_queries() {
    let (mut matched, mut nonempty) = (0usize, 0usize);
    for seed in 0..150 {
        let mut rng = Rng::new(seed + 5_000);
        let size = 1 + rng.below(50);
        let root = random_tree(&mut rng, size);
        for _ in 0..20 {
            let hits = compare(&root, &Selector::from_ast(random_selector(&mut rng)));
            matched += hits;
            nonempty += usize::from(hits > 0);
        }
    }
    assert!(nonempty > 400 && matched > 2_500, "{nonempty} non-empty results, {matched} matches");
}

#[test]
fn engine_agrees_with_the_reference_on_the_fixture() {
    let tree = common::fixture();
    for selector in [
        "button",
        "window group > button:enabled",
        "* * * button",
        "group > * ~ button",
        "text + textfield ~ checkbox + checkbox",
        "window:first button:last",
        "*:has(~ group checkbox)",
        "row:has(> text):not(:selected) text",
        "textfield:right-of(text):below(#search)",
        "*:near(button, 15):not(button)",
        "app > * > * > *:nth(-3)",
    ] {
        assert!(compare(&tree.root, &Selector::parse(selector).unwrap()) > 0, "{selector}");
    }
}

#[test]
fn combinator_heavy_selectors_agree_with_the_reference() {
    // Long chains of mixed combinators over few distinct roles exercise the matcher's
    // backtracking shortcuts, where a wrong "give up" would lose matches.
    let roles = ["a", "b", "c"];
    let (mut matched, mut nonempty) = (0usize, 0usize);
    for seed in 0..200 {
        let mut rng = Rng::new(seed + 77_000);
        let size = 2 + rng.below(40);
        let mut root = random_tree(&mut rng, size);
        fn relabel(e: &mut Element, rng: &mut Rng, roles: &[&str]) {
            e.role = rng.pick(roles).to_string();
            e.children.iter_mut().for_each(|c| relabel(c, rng, roles));
        }
        relabel(&mut root, &mut rng, &roles);
        for _ in 0..12 {
            let mut text = String::new();
            for i in 0..2 + rng.below(5) {
                if i > 0 {
                    text.push_str(rng.pick(&[" ", " ", " > ", " > ", " + ", " ~ "]));
                }
                text.push_str(rng.pick(&["a", "b", "c", "*", "*"]));
            }
            let hits = compare(&root, &Selector::parse(&text).unwrap());
            matched += hits;
            nonempty += usize::from(hits > 0);
        }
    }
    assert!(nonempty > 450 && matched > 1_500, "{nonempty} non-empty results, {matched} matches");
}

#[test]
fn descendant_chains_do_not_backtrack_exponentially() {
    // A 60-deep chain of groups ending in a button, and a selector whose leftmost compound
    // never matches: naive backtracking tries every way of assigning 15 `group` compounds to
    // 60 ancestors (about 5e13). This must return immediately.
    let mut root = Element::new("AXButton");
    for _ in 0..60 {
        let mut parent = Element::new("AXGroup");
        parent.children.push(root);
        root = parent;
    }
    let selector = Selector::parse(&format!("slider {}button", "group ".repeat(15))).unwrap();
    let started = std::time::Instant::now();
    assert_eq!(selector.count(&root), 0);
    assert_eq!(Index::new(&root).count(&selector), 0);
    let positive = Selector::parse(&format!("{}button", "group ".repeat(15))).unwrap();
    assert_eq!(positive.count(&root), 1);
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "took {:?}", started.elapsed());
}
