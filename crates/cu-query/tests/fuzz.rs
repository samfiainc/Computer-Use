//! Fuzz-style tests with a deterministic PRNG: the parser never panics, random syntax trees
//! round-trip through text, and the tree walk and the index always agree.

mod common;

use common::{check_consistent, random_selector, random_tree, Rng};
use cu_query::{find_best, parse, Index, Selector};

/// Fragments biased toward the selector grammar, plus things that tend to break lexers.
const FRAGMENTS: &[&str] = &[
    "button",
    "AXButton",
    "text",
    "*",
    "#id",
    "#",
    "\"Save\"",
    "'x'",
    "\"",
    "'",
    "[",
    "]",
    "(",
    ")",
    ":",
    "::",
    ",",
    ">",
    "+",
    "~",
    " ",
    "  ",
    "\t",
    "\n",
    "=",
    "!=",
    "*=",
    "^=",
    "$=",
    "~=",
    "=~",
    "!",
    "^",
    "$",
    "title",
    "value",
    "label",
    "[title=\"x\"]",
    "[title",
    "[title=",
    ":enabled",
    ":nth(",
    ":nth(1)",
    ":nth(-1)",
    ":has(",
    ":not(",
    ":near(",
    ":below(",
    ":within(",
    ":text(",
    ":has-action(",
    ":first",
    ":last",
    "1",
    "-1",
    "2.5",
    "1e9",
    "99999999999999999999",
    "px",
    "i",
    "\\",
    "\\\"",
    "\\u{",
    "\\u{41}",
    "\\u{110000}",
    "é",
    "…",
    "😀",
    "\u{0}",
    "\u{feff}",
    ".",
    "/",
    "@",
    "|",
    "-",
    "--",
    "_",
    "a-b",
    "a_b",
    ":not(:not(:not(",
    ")))",
    "[title=~\"(\"]",
    "[title=~\"a{1000}{1000}\"]",
    ", ,",
    "> >",
];

#[test]
fn parser_never_panics_on_garbage() {
    let mut rng = Rng::new(0xC0FFEE);
    let mut accepted = 0;
    for _ in 0..30_000 {
        let pieces = 1 + rng.below(12);
        let input: String = (0..pieces).map(|_| rng.pick(FRAGMENTS)).collect();
        match parse(&input) {
            Ok(ast) => {
                accepted += 1;
                // Whatever parses must print and reparse to the same tree.
                let text = ast.to_string();
                let again = parse(&text)
                    .unwrap_or_else(|e| panic!("{input:?} printed as {text:?}, which fails:\n{e}"));
                assert_eq!(again, ast, "{input:?} → {text:?}");
            }
            Err(e) => {
                // Errors must be well-formed and renderable.
                assert!(e.span.start <= e.span.end && e.span.end <= input.len(), "{input:?}: {:?}", e.span);
                assert!(
                    input.is_char_boundary(e.span.start) && input.is_char_boundary(e.span.end),
                    "{input:?}"
                );
                assert!(!e.message.is_empty());
                assert!(e.column() >= 1);
                let rendered = e.to_string();
                assert!(rendered.contains('^') || input.is_empty(), "{input:?}: {rendered}");
            }
        }
    }
    // The fragment mix should produce a healthy share of valid selectors too.
    assert!(accepted > 500, "only {accepted} inputs parsed");
}

#[test]
fn parser_never_panics_on_random_bytes_and_truncations() {
    let mut rng = Rng::new(7);
    for _ in 0..20_000 {
        let len = rng.below(24);
        let bytes: Vec<u8> = (0..len).map(|_| rng.below(256) as u8).collect();
        let _ = parse(&String::from_utf8_lossy(&bytes));
        let ascii: String = (0..len).map(|_| (0x20 + rng.below(0x5f) as u8) as char).collect();
        let _ = parse(&ascii);
    }
    // Every prefix and every single-character deletion of valid selectors.
    for seed in 0..300 {
        let text = random_selector(&mut Rng::new(seed)).to_string();
        let cuts: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
        for &cut in &cuts {
            let _ = parse(&text[..cut]);
            let mut deleted = text.clone();
            deleted.remove(cut);
            let _ = parse(&deleted);
        }
    }
}

#[test]
fn random_syntax_trees_round_trip_through_text() {
    for seed in 0..5_000 {
        let ast = random_selector(&mut Rng::new(seed));
        let text = ast.to_string();
        let parsed = parse(&text).unwrap_or_else(|e| panic!("seed {seed}: `{text}` does not parse:\n{e}"));
        assert_eq!(parsed, ast, "seed {seed}: `{text}`");
        assert_eq!(parsed.to_string(), text, "seed {seed}");
        // Selector equality and serde agree with the syntax tree.
        let selector = Selector::from_ast(ast);
        let json = serde_json::to_string(&selector).unwrap();
        assert_eq!(serde_json::from_str::<Selector>(&json).unwrap(), selector, "seed {seed}");
    }
}

#[test]
fn walk_and_index_agree_on_random_queries() {
    let mut matched = 0usize;
    for seed in 0..400 {
        let mut rng = Rng::new(seed);
        let size = 1 + rng.below(if seed % 20 == 0 { 600 } else { 80 });
        let root = random_tree(&mut rng, size);
        for _ in 0..25 {
            let selector = Selector::from_ast(random_selector(&mut rng));
            matched += check_consistent(&root, &selector).len();
            // The textual form means the same thing.
            let reparsed = Selector::parse(&selector.to_string()).unwrap();
            assert_eq!(reparsed.select_all(&root), selector.select_all(&root), "`{selector}`");
        }
    }
    // Guard against the generators drifting into selectors that never match anything.
    assert!(matched > 5_000, "random selectors matched only {matched} elements in total");
}

#[test]
fn select_one_never_panics_and_candidates_are_exact() {
    for seed in 0..150 {
        let mut rng = Rng::new(seed + 10_000);
        let size = 1 + rng.below(60);
        let root = random_tree(&mut rng, size);
        let index = Index::new(&root);
        for _ in 0..10 {
            let selector = Selector::from_ast(random_selector(&mut rng));
            let walked = selector.select_one(&root);
            let indexed = index.select_one(&selector);
            match (&walked, &indexed) {
                (Ok(a), Ok(b)) => assert_eq!(a, b),
                (Err(a), Err(b)) => {
                    assert_eq!(a.to_string(), b.to_string());
                    if let cu_query::QueryError::Ambiguous { candidates, count, .. } = a {
                        assert_eq!(*count, selector.count(&root));
                        for c in candidates {
                            let fix = Selector::parse(c.selector.as_deref().unwrap()).unwrap();
                            assert_eq!(fix.select_one(&root).unwrap().path, c.path);
                        }
                    }
                }
                _ => panic!("`{selector}`: walk {walked:?} vs index {indexed:?}"),
            }
        }
    }
}

#[test]
fn fuzzy_finder_never_panics() {
    let words = [
        "save",
        "button",
        "text field",
        "the",
        "open file",
        "é",
        "İstanbul",
        "x",
        "",
        " ",
        "\"",
        "tab",
        "naïve café",
        "dup",
    ];
    for seed in 0..100 {
        let mut rng = Rng::new(seed + 99);
        let size = 1 + rng.below(120);
        let root = random_tree(&mut rng, size);
        for _ in 0..10 {
            let query: Vec<&str> = (0..rng.below(4)).map(|_| rng.pick(&words)).collect();
            let query = query.join(" ");
            let found = find_best(&root, &query);
            assert!(found.len() <= 10);
            assert!(found.windows(2).all(|w| w[0].score >= w[1].score), "{query:?}");
            for c in &found {
                assert!((0.3..=1.0).contains(&c.score), "{query:?}: {}", c.score);
                assert!(std::ptr::eq(c.path.resolve(&root).unwrap(), c.element));
            }
        }
    }
}
