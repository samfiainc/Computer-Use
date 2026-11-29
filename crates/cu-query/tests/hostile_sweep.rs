//! Hostile-input sweep: selector text, element paths and serialized locators arrive from
//! agents and files. Mutated real inputs must be rejected or evaluated without a panic (the
//! release profile aborts), a hang, or an outsized allocation. Uses the workspace's shared
//! deterministic mutator; raise `CU_FUZZ_ITERS` for a longer run.

use std::time::Duration;

use cu_core::mock::MockComputer;
use cu_core::{Accessibility, Tree, TreeOptions};
use cu_query::{find_best, parse, select_all, ElementPath, Index, Locator, Selector};
use cu_wait::testing::fuzz::{fuzz, nested, FuzzConfig, PeakAlloc};

#[global_allocator]
static A: PeakAlloc = PeakAlloc;

fn tree() -> Tree {
    MockComputer::new().tree(&TreeOptions::default()).unwrap()
}

const SELECTORS: &[&str] = &[
    r#"window[title~="mock"] button[title="OK"]:enabled"#,
    "textfield:above(button)",
    r#"button[title^="O" i]:nth(1), #ident > "Label" + * ~ text"#,
    r#"[title="don't save" in]:has(> button:not(:disabled))"#,
    "[width>100][height<=30.5][enabled=false]",
    "row:nth-child(2n+1):closest(table):in-window(\"Settings\")",
    "button:below(textfield):visible-in(0, 0, 100.5, 200)",
    "group:has(:has(:has(button)))",
    r#"*[value*="\u{263a}\n\"x\""]"#,
    "AXButton:last:first-child:only-child:empty",
];

fn config(name: &str) -> FuzzConfig {
    FuzzConfig::new(name).iterations(3_000).max_alloc(16 << 20).max_case_time(Duration::from_secs(2))
}

#[test]
fn selector_text_survives_mutation_and_evaluates_safely() {
    let tree = tree();
    let index = Index::new(&tree);
    let corpus: Vec<Vec<u8>> = SELECTORS.iter().map(|s| s.as_bytes().to_vec()).collect();
    let parsed = std::cell::Cell::new(0usize);
    let n = fuzz(&config("selector"), &corpus, |bytes| {
        let text = String::from_utf8_lossy(bytes);
        let _ = parse(&text);
        let Ok(selector) = Selector::parse(&text) else { return };
        parsed.set(parsed.get() + 1);
        // Whatever parses must print back to something that parses to the same selector.
        let printed = selector.to_string();
        let again = Selector::parse(&printed).unwrap_or_else(|e| panic!("{printed:?} does not reparse: {e}"));
        assert_eq!(again.to_string(), printed);
        let _ = select_all(&tree, &text);
        let _ = index.select_all(&selector);
        let _ = index.explain(&selector);
        if let Ok(json) = serde_json::to_string(&selector) {
            let _ = serde_json::from_str::<Selector>(&json);
        }
    });
    // The mutations must exercise the evaluator, not only the parser's error paths.
    assert!(parsed.get() * 50 >= n, "only {} of {n} mutated selectors parsed", parsed.get());
}

/// Selectors assembled from grammar fragments: mostly valid, often odd, so the evaluator and
/// printer see far more variety than byte mutation alone produces.
#[test]
fn generated_selectors_print_reparse_and_evaluate() {
    const PARTS: &[&str] = &[
        "button",
        "*",
        "AXWindow",
        "#ident",
        "\"OK\"",
        "[title=\"OK\"]",
        "[title~=\"mo\" i]",
        "[width>1e308]",
        "[height<-0]",
        "[enabled=false]",
        ":enabled",
        ":nth(0)",
        ":nth(18446744073709551615)",
        ":nth-child(-2n+3)",
        ":has(",
        ":not(",
        ":is(",
        ")",
        ":closest(window)",
        ":below(button)",
        ":visible-in(0,0,1e9,1e9)",
        ":in-window(\"\")",
        " ",
        " > ",
        " + ",
        " ~ ",
        ", ",
        ":first",
        ":last",
        ":empty",
        "[value$=\"\\\"\"]",
    ];
    let tree = tree();
    let index = Index::new(&tree);
    let mut rng = cu_wait::testing::fuzz::Rng::new(0x5e1ec7);
    let iterations = std::env::var("CU_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(5_000usize);
    let mut parsed = 0;
    for _ in 0..iterations {
        let n = 1 + rng.below(10);
        let text: String = (0..n).map(|_| PARTS[rng.below(PARTS.len())]).collect();
        let Ok(selector) = Selector::parse(&text) else { continue };
        parsed += 1;
        let printed = selector.to_string();
        let again =
            Selector::parse(&printed).unwrap_or_else(|e| panic!("{text:?} printed as {printed:?}: {e}"));
        assert_eq!(again.to_string(), printed, "{text:?}");
        assert_eq!(index.select_all(&selector).len(), index.select_all(&again).len(), "{text:?}");
        let _ = index.explain(&selector);
    }
    assert!(parsed * 10 >= iterations, "only {parsed} of {iterations} generated selectors parsed");
}

#[test]
fn fuzzy_queries_survive_mutation() {
    let tree = tree();
    let corpus: Vec<Vec<u8>> = ["ok button", "name field", "", "Mock Window close", "\u{1F600} x"]
        .iter()
        .map(|s| s.as_bytes().to_vec())
        .collect();
    fuzz(&config("find_best").iterations(1_500), &corpus, |bytes| {
        let _ = find_best(&tree, &String::from_utf8_lossy(bytes));
    });
}

#[test]
fn element_paths_survive_mutation() {
    let tree = tree();
    let corpus: Vec<Vec<u8>> =
        ["/", "/0/1", "/0/0/0", "/18446744073709551615"].iter().map(|s| s.as_bytes().to_vec()).collect();
    fuzz(&config("ElementPath"), &corpus, |bytes| {
        let text = String::from_utf8_lossy(bytes);
        if let Ok(path) = text.parse::<ElementPath>() {
            let _ = path.resolve(&tree.root);
            let _ = Locator::capture(&tree, &path);
        }
        let _ = serde_json::from_slice::<ElementPath>(bytes);
    });
}

#[test]
fn serialized_locators_survive_mutation() {
    let tree = tree();
    let index = Index::new(&tree);
    let corpus: Vec<Vec<u8>> = index
        .iter()
        .filter_map(|(_, path)| index.locator(&path))
        .map(|l| serde_json::to_vec(&l).unwrap())
        .chain([br#"{"selector":"button","path":[0,1],"ancestry":["AXWindow"]}"#.to_vec()])
        .collect();
    assert!(corpus.len() > 2);
    fuzz(&config("Locator"), &corpus, |bytes| {
        if let Ok(locator) = serde_json::from_slice::<Locator>(bytes) {
            let _ = locator.resolve(&tree);
            let _ = index.resolve_all(&locator, 8);
        }
    });
}

#[test]
fn deeply_nested_selector_text_is_rejected_without_overflowing() {
    // Run on a default-sized test thread on purpose: a recursive parser would overflow here.
    let tree = tree();
    for (open, close) in [(":has(", ")"), (":not(", ")"), (":is(", ")"), ("(", ")"), ("[", "]"), ("\"", "\"")]
    {
        let text = nested(open, "button", close, 100_000);
        assert!(Selector::parse(&text).is_err(), "{open}…{close} nested 100k deep parsed");
        let _ = select_all(&tree, &text);
        let json = serde_json::to_string(&text).unwrap();
        assert!(serde_json::from_str::<Selector>(&json).is_err());
    }
    // A long flat chain of combinators is bounded too.
    let chain = vec!["group"; 100_000].join(" > ");
    assert!(Selector::parse(&chain).is_err());
    let alternatives = vec!["button"; 100_000].join(", ");
    let _ = Selector::parse(&alternatives);
    // Deep JSON around a locator is refused by serde_json's limit, not the stack.
    let deep = nested(r#"{"selector":"#, r#""button""#, "}", 50_000);
    assert!(serde_json::from_str::<Locator>(&deep).is_err());
}
