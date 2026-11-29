//! Explain mode: where a selector stops matching and what came closest.

mod common;

use common::{fixture, Build};
use cu_query::{select_one, Index, QueryError, Selector};

fn explain(selector: &str) -> cu_query::Explanation {
    Selector::parse(selector).unwrap().explain(&fixture())
}

#[test]
fn a_typo_in_a_label_names_the_element_meant() {
    let e = explain("window button[title=\"Sav\"]");
    assert_eq!(e.matches, 0);
    let alt = &e.alternatives[0];
    assert_eq!(
        alt.steps.iter().map(|s| (s.selector.as_str(), s.matches)).collect::<Vec<_>>(),
        [("window", 2), ("window button[title=\"Sav\"]", 0)]
    );
    let failure = alt.failure.as_ref().unwrap();
    assert_eq!(failure.compound, 1);
    assert_eq!(failure.part.as_deref(), Some("[title=\"Sav\"]"));
    assert_eq!(
        failure.reason,
        "`window button` matches 5 elements, but none of them match `[title=\"Sav\"]`"
    );
    let best = &alt.near_misses[0];
    assert_eq!(best.selector.as_deref(), Some("#save"));
    assert_eq!(best.failed, ["[title=\"Sav\"]"]);
    assert_eq!(best.actual, ["title is \"Save\""]);
    assert!(best.score > 0.5 && best.score <= 1.0);
    // Every suggested selector really selects its element.
    let tree = fixture();
    for m in &alt.near_misses {
        let fix = Selector::parse(m.selector.as_deref().unwrap()).unwrap();
        assert_eq!(fix.select_one(&tree).unwrap().path, m.path);
    }
    let text = e.to_string();
    assert!(
        text.starts_with("`window button[title=\"Sav\"]` matches nothing\n  `window` matches 2 elements\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "- AXButton \"Save\" #save @(780,650 90x30) at /1/2/10: title is \"Save\" — use `#save`"
        ),
        "{text}"
    );
}

#[test]
fn the_right_kind_in_the_wrong_state_beats_another_kind() {
    let e = explain("window checkbox:selected");
    let misses = &e.alternatives[0].near_misses;
    assert_eq!(misses[0].actual, ["is not selected"]);
    assert!(misses[0].description.starts_with("AXCheckBox"));
}

#[test]
fn the_right_element_in_the_wrong_place() {
    let e = explain("#sidebar #save");
    let alt = &e.alternatives[0];
    assert_eq!(
        alt.failure.as_ref().unwrap().reason,
        "`#sidebar *` matches 7 elements, but none of them match `#save`"
    );
    assert_eq!(alt.near_misses[0].failed, ["(position)"]);
    assert_eq!(alt.near_misses[0].selector.as_deref(), Some("#save"));
}

#[test]
fn misspelled_roles_and_missing_identifiers() {
    let e = explain("buton");
    assert_eq!(
        e.alternatives[0].failure.as_ref().unwrap().reason,
        "no element has role `buton`; did you mean `button`?"
    );
    assert_eq!(e.alternatives[0].near_misses[0].actual, ["role is AXButton"]);
    let e = explain("#nope");
    assert_eq!(e.alternatives[0].failure.as_ref().unwrap().reason, "nothing matches `#nope`");
    assert!(e.alternatives[0].near_misses.iter().all(|m| m.actual[0].starts_with("identifier is")));
}

#[test]
fn matching_selectors_report_counts_and_no_misses() {
    let e = explain("window button");
    assert_eq!(e.matches, 5);
    let alt = &e.alternatives[0];
    assert!(alt.failure.is_none() && alt.near_misses.is_empty());
    assert_eq!(alt.steps.last().unwrap().matches, 5);
    assert_eq!(e.to_string(), "`window button` matches 5 elements\n  `window` matches 2 elements\n  `window button` matches 5 elements");
    // Lists explain each alternative.
    let e = explain("button, #nope");
    assert_eq!(e.matches, 5);
    assert_eq!(e.alternatives.len(), 2);
    assert!(e.alternatives[1].failure.is_some());
}

#[test]
fn select_one_names_the_nearest_miss() {
    let tree = fixture();
    let hint = |s: &str| match select_one(&tree, s).unwrap_err() {
        QueryError::NotFound { hint, .. } => hint.unwrap_or_default(),
        other => panic!("{s}: {other:?}"),
    };
    assert_eq!(
        hint("button[title=\"Cancle\"]"),
        "`button` matches 5 element(s), but none of them match `[title=\"Cancle\"]`; nearest: `#cancel` (title is \"Cancel\")"
    );
    assert_eq!(
        hint("link[title=\"Learn more\"]").split("; ").nth(1),
        Some("nearest: `link[title=\"Learn more…\"]` (title is \"Learn more…\")")
    );
    // Role typos already say what was meant.
    assert_eq!(hint("buton"), "no element has role `buton`; did you mean `button`?");
}

#[test]
fn explanations_agree_between_index_and_tree_and_never_panic() {
    let mut rng = common::Rng::new(5150);
    for seed in 0..60 {
        let root = common::random_tree(&mut rng, 1 + seed % 50);
        let index = Index::new(&root);
        for _ in 0..8 {
            let selector = Selector::from_ast(common::random_selector(&mut rng));
            let a = selector.explain(&root);
            assert_eq!(a, index.explain(&selector));
            assert_eq!(a.matches, selector.count(&root));
            let _ = a.to_string();
            for alt in &a.alternatives {
                assert_eq!(alt.failure.is_some(), alt.matches == 0);
                for m in &alt.near_misses {
                    assert!(std::ptr::eq(m.path.resolve(&root).unwrap(), index.get(&m.path).unwrap()));
                    assert!((0.0..=1.0).contains(&m.score));
                }
            }
        }
    }
    // Long and odd values are shortened, not dumped.
    let long = common::el("AXButton").title(&"x".repeat(500));
    let e = Selector::parse("button[title=\"y\"]").unwrap().explain(&long);
    assert!(e.to_string().len() < 400, "{e}");
}
