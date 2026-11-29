//! Differential fuzzing: every evaluation path of the engine — tree walk, index, memoized chain
//! search, walk-to-index fallback at arbitrary points, `select_first`, `count`, `matches`,
//! `Index::update` — must agree with the reference evaluator (`common::reference`) on random
//! trees of several shapes and random selectors. Deterministic: failures name their seed.

mod common;

use common::reference::Flat;
use common::{random_selector, random_tree, Rng};
use cu_core::{Element, Rect};
use cu_query::{set_memo_threshold_for_tests, ElementPath, Index, Selector};

/// Thresholds at which memoization (and the walk's fallback to an index) switches on; `None` is
/// the size-based default, which small trees never reach.
const THRESHOLDS: [Option<u64>; 4] = [None, Some(0), Some(2), Some(17)];

/// Check every evaluation path against the reference. Returns the number of matches.
fn check(root: &Element, selector: &Selector, rng: &mut Rng, what: &str) -> usize {
    let flat = Flat::new(root);
    let hits = flat.list(selector.ast());
    let expected: Vec<usize> = (0..flat.len()).filter(|&i| hits[i]).collect();
    let position = |el: &Element| flat.els.iter().position(|e| std::ptr::eq(*e, el)).expect("from the tree");
    let index = Index::new(root);
    for threshold in THRESHOLDS {
        set_memo_threshold_for_tests(threshold);
        let walked = selector.select_all(root);
        let got: Vec<usize> = walked.iter().map(|m| position(m.element)).collect();
        assert_eq!(got, expected, "{what}: walk (threshold {threshold:?}) vs reference for `{selector}`");
        let indexed: Vec<usize> = index.select_all(selector).iter().map(|m| position(m.element)).collect();
        assert_eq!(
            indexed, expected,
            "{what}: index (threshold {threshold:?}) vs reference for `{selector}`"
        );
        for m in &walked {
            assert!(
                std::ptr::eq(m.path.resolve(root).expect("path resolves"), m.element),
                "{what}: `{selector}`"
            );
        }
        assert_eq!(selector.count(root), expected.len(), "{what}: count `{selector}`");
        assert_eq!(index.count(selector), expected.len(), "{what}: index count `{selector}`");
        let first = selector.select_first(root).map(|m| position(m.element));
        assert_eq!(first, expected.first().copied(), "{what}: select_first `{selector}`");
        assert_eq!(index.select_first(selector).map(|m| position(m.element)), first, "{what}: `{selector}`");
        // `matches` on a sample of elements, matching or not.
        for _ in 0..4 {
            let i = rng.below(flat.len());
            let path = index.iter().nth(i).map(|(_, p)| p).expect("in range");
            assert_eq!(selector.matches(root, &path), hits[i], "{what}: matches {path} for `{selector}`");
            assert_eq!(index.matches(selector, &path), hits[i], "{what}: index matches {path} `{selector}`");
        }
    }
    set_memo_threshold_for_tests(None);
    expected.len()
}

/// Tree shapes that stress different parts of the matcher.
#[derive(Clone, Copy, Debug)]
enum Shape {
    /// Mostly a chain, occasionally branching.
    Deep,
    /// A few levels, very many siblings.
    Wide,
    /// Random parents, biased toward recent elements.
    Bushy,
}

/// A tree of `n` elements whose roles are drawn from `roles`; ids and labels come from the
/// shared random-element generator so attribute tests still have something to bite on.
fn shaped_tree(rng: &mut Rng, n: usize, shape: Shape, roles: &[&str]) -> Element {
    let template = random_tree(rng, n);
    let mut nodes: Vec<Element> = template
        .iter()
        .map(|(e, _)| {
            let mut e = Element { children: Vec::new(), ..e.clone() };
            e.role = rng.pick(roles).to_string();
            e
        })
        .collect();
    let parents: Vec<usize> = (0..nodes.len())
        .map(|i| match (i, shape) {
            (0, _) => 0,
            (_, Shape::Deep) => {
                if rng.chance(85) {
                    i - 1
                } else {
                    rng.below(i)
                }
            }
            (_, Shape::Wide) => rng.below(i.min(4)),
            (_, Shape::Bushy) => i - 1 - rng.below(i.min(5)),
        })
        .collect();
    for i in (1..nodes.len()).rev() {
        let child = std::mem::take(&mut nodes[i]);
        nodes[parents[i]].children.push(child);
    }
    fn fix(e: &mut Element) {
        e.children.reverse();
        e.children.iter_mut().for_each(fix);
    }
    let mut root = nodes.swap_remove(0);
    fix(&mut root);
    root
}

/// Random selector text over roles `a`, `b`, `c`: combinators, `:has`, `:not`, positions,
/// states, labels and spatial tests, nested up to `depth`.
fn structural_selector(rng: &mut Rng, depth: usize, positional: bool) -> String {
    let mut out = String::new();
    let compounds = 1 + rng.below(4);
    for i in 0..compounds {
        if i > 0 {
            out.push_str(rng.pick(&[" ", " ", " > ", " > ", " + ", " ~ "]));
        }
        out.push_str(&structural_compound(rng, depth, positional));
    }
    out
}

fn structural_compound(rng: &mut Rng, depth: usize, positional: bool) -> String {
    let mut c = rng.pick(&["a", "b", "c", "*", "*", "a", "b"]).to_string();
    for _ in 0..rng.below(3) {
        let pick = rng.below(if depth == 0 { 6 } else { 10 });
        let part = match pick {
            0 => rng.pick(&[":enabled", ":disabled", ":selected", ":visible", ":actionable"]).to_string(),
            1 => rng
                .pick(&["[title]", "[title=\"Save\"]", "[label~=\"o\"]", "#dup", "\"OK\"", "[value]"])
                .to_string(),
            2 => rng
                .pick(&[":text(\"a\")", "[title^=\"S\"]", "[identifier*=\"a\"]", ":has-action(press)"])
                .to_string(),
            3 | 4 if positional => {
                rng.pick(&[":first", ":last", ":nth(1)", ":nth(-2)", ":nth(0)"]).to_string()
            }
            3 | 4 => ":enabled".to_string(),
            5 => rng
                .pick(&[":within(0, 0, 500, 400)", ":near(b, 40)", ":below(a)", ":right-of(c)"])
                .to_string(),
            6 | 7 => {
                let lead = rng.pick(&["", "", "> ", "+ ", "~ "]);
                let inner = structural_selector(rng, depth - 1, false);
                if rng.chance(20) {
                    let other = structural_selector(rng, depth - 1, false);
                    format!(":has({lead}{inner}, {other})")
                } else {
                    format!(":has({lead}{inner})")
                }
            }
            _ => format!(":not({})", structural_selector(rng, depth - 1, false)),
        };
        c.push_str(&part);
    }
    // Positional pseudo-classes may appear once per compound.
    if c.matches(":first").count() + c.matches(":last").count() + c.matches(":nth(").count() > 1 {
        return structural_compound(rng, depth, false);
    }
    c
}

#[test]
fn structural_selectors_on_shaped_trees() {
    let roles = ["a", "b", "c", "AXa", "B"];
    let (mut pairs, mut matched, mut nonempty) = (0usize, 0usize, 0usize);
    for seed in 0..360u64 {
        let mut rng = Rng::new(seed ^ 0xD1FF);
        let shape = [Shape::Deep, Shape::Wide, Shape::Bushy][seed as usize % 3];
        let n = 2 + rng.below(if seed % 10 == 0 { 70 } else { 28 });
        let root = shaped_tree(&mut rng, n, shape, &roles);
        for _ in 0..10 {
            let depth = if rng.chance(15) { 2 } else { 1 };
            let text = structural_selector(&mut rng, depth, true);
            let selector = Selector::parse(&text)
                .unwrap_or_else(|e| panic!("seed {seed}: generated `{text}` fails:\n{e}"));
            let hits = check(&root, &selector, &mut rng, &format!("seed {seed} {shape:?} n={n}"));
            pairs += 1;
            matched += hits;
            nonempty += usize::from(hits > 0);
        }
    }
    assert!(pairs == 3_600 && nonempty > 800 && matched > 4_000, "{pairs} {nonempty} {matched}");
}

#[test]
fn random_syntax_trees_on_random_trees() {
    let (mut matched, mut nonempty) = (0usize, 0usize);
    for seed in 0..220u64 {
        let mut rng = Rng::new(seed + 31_337);
        let n = 1 + rng.below(if seed % 15 == 0 { 90 } else { 40 });
        let root = random_tree(&mut rng, n);
        for _ in 0..10 {
            let selector = Selector::from_ast(random_selector(&mut rng));
            let hits = check(&root, &selector, &mut rng, &format!("seed {seed}"));
            matched += hits;
            nonempty += usize::from(hits > 0);
        }
    }
    assert!(nonempty > 400 && matched > 2_500, "{nonempty} {matched}");
}

#[test]
fn index_update_matches_a_fresh_index() {
    let mut rng = Rng::new(4242);
    let mut selectors: Vec<Selector> =
        (0..30).map(|_| Selector::from_ast(random_selector(&mut rng))).collect();
    selectors.push(Selector::parse("button:has(text)").unwrap());
    let trees: Vec<Element> = (0..20)
        .map(|_| {
            let n = 1 + rng.below(120);
            random_tree(&mut rng, n)
        })
        .collect();
    let mut index = Index::new(&trees[0]);
    for (round, tree) in trees.iter().enumerate().skip(1) {
        // Query before updating so lazily built tables exist and must be discarded.
        let _ = index.select_all(&selectors[0]);
        index = index.update(tree);
        let fresh = Index::new(tree);
        assert_eq!(index.len(), fresh.len());
        for s in &selectors {
            assert_eq!(index.select_all(s), fresh.select_all(s), "round {round}: `{s}`");
        }
    }
}

#[test]
fn spatial_tests_with_many_anchors_agree_with_the_reference() {
    // Enough anchors that the grid is used (more than a few dozen with frames).
    for seed in 0..40u64 {
        let mut rng = Rng::new(seed + 777);
        let n = 150 + rng.below(150);
        let mut root = random_tree(&mut rng, n);
        fn reframe(e: &mut Element, rng: &mut Rng) {
            if rng.chance(85) {
                let big = rng.chance(4);
                let (w, h) = if big {
                    (3000.0, 2000.0)
                } else {
                    (1.0 + rng.below(90) as f64, 1.0 + rng.below(40) as f64)
                };
                e.frame = Some(Rect::new(rng.below(900) as f64 - 50.0, rng.below(700) as f64 - 50.0, w, h));
            }
            e.children.iter_mut().for_each(|c| reframe(c, rng));
        }
        reframe(&mut root, &mut rng);
        for text in [
            "*:below(*)",
            "*:above(button)",
            "*:left-of(*)",
            "text:right-of(*)",
            "*:near(*, 0)",
            "*:near(*, 3.5)",
            "*:near(button, 120)",
            "button:below(*):not(:above(*))",
            "*:near(*:first, 200)",
        ] {
            let selector = Selector::parse(text).unwrap();
            check(&root, &selector, &mut rng, &format!("spatial seed {seed}"));
        }
    }
}

#[test]
fn matches_on_paths_that_do_not_exist() {
    let mut rng = Rng::new(9);
    let root = random_tree(&mut rng, 30);
    for text in ["*", "button:has(*)", "* + *", "*:nth(3)"] {
        let s = Selector::parse(text).unwrap();
        for path in [vec![999], vec![0, 999], vec![usize::MAX]] {
            assert!(!s.matches(&root, &ElementPath(path.clone())), "`{text}` {path:?}");
            assert!(!Index::new(&root).matches(&s, &ElementPath(path)));
        }
    }
}

#[test]
fn index_update_patches_tables_when_only_text_changes() {
    let mut rng = Rng::new(1717);
    let words = ["Save", "Open File", "Cancel", "", "Don\u{2019}t", "école", "x y z", "Save As"];
    let mut selectors: Vec<Selector> =
        (0..40).map(|_| Selector::from_ast(random_selector(&mut rng))).collect();
    for text in [
        "\"Save\"",
        "[title=\"Open File\"]",
        "#save",
        "button",
        "[value=\"x y z\" i]",
        "[subrole=\"AXCloseButton\"]",
    ] {
        selectors.push(Selector::parse(text).unwrap());
    }
    // A chain of snapshots with the same shape, each changing a few texts, roles or ids.
    let first = random_tree(&mut rng, 150);
    let mut trees = vec![first];
    for round in 0..12 {
        let mut next = trees.last().unwrap().clone();
        let mut edits = 0;
        fn edit(e: &mut Element, rng: &mut Rng, words: &[&str], round: usize, edits: &mut usize) {
            if rng.chance(4) {
                *edits += 1;
                match rng.below(6) {
                    0 => e.title = Some(rng.pick(words).to_string()),
                    1 => e.value = None,
                    2 => e.description = Some(rng.pick(words).to_string()),
                    3 => e.identifier = Some(format!("id{round}")),
                    4 if round % 4 == 3 => e.role = "AXSlider".into(),
                    _ => e.subrole = rng.chance(50).then(|| "AXCloseButton".into()),
                }
            }
            e.children.iter_mut().for_each(|c| edit(c, rng, words, round, edits));
        }
        edit(&mut next, &mut rng, &words, round, &mut edits);
        trees.push(next);
    }
    let mut index = Index::new(&trees[0]);
    for (round, tree) in trees.iter().enumerate().skip(1) {
        // Build every lazy table so the update has something to carry over.
        for s in &selectors {
            let _ = index.select_all(s);
        }
        let _ = index.find_best("save");
        index = index.update(tree);
        let fresh = Index::new(tree);
        for s in &selectors {
            assert_eq!(index.select_all(s), fresh.select_all(s), "round {round}: `{s}`");
        }
        for q in ["save", "open file", "cancel button", "ecole", "x"] {
            assert_eq!(index.find_best(q), fresh.find_best(q), "round {round}: find_best({q:?})");
        }
    }
}
