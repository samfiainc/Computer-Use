//! Hostile inputs: trees and selectors built to crash or stall a naive matcher. A daemon runs
//! queries from untrusted agents against trees from untrusted applications, so none of these
//! may overflow the stack, panic, or take more than a moment.

use std::time::{Duration, Instant};

use cu_core::{Element, Rect};
use cu_query::{find_best, parse, select_all, selector_for, ElementPath, Index, Selector};

/// `Element`'s derived `Drop` recurses, so a very deep tree must be dismantled by hand.
fn drop_iteratively(root: Element) {
    let mut stack = vec![root];
    while let Some(mut el) = stack.pop() {
        stack.append(&mut el.children);
    }
}

/// Owns a deep tree and dismantles it iteratively, also when a failed assertion unwinds.
struct Deep(Option<Element>);

impl Drop for Deep {
    fn drop(&mut self) {
        if let Some(root) = self.0.take() {
            drop_iteratively(root);
        }
    }
}

impl std::ops::Deref for Deep {
    type Target = Element;
    fn deref(&self) -> &Element {
        self.0.as_ref().expect("present until dropped")
    }
}

/// A chain `depth` elements deep; every element gets `role`, the innermost gets `leaf`.
fn chain(depth: usize, role: &str, leaf: &str) -> Element {
    let mut node = Element::new(leaf);
    node.frame = Some(Rect::new(0.0, depth as f64, 10.0, 10.0));
    for i in 0..depth {
        let mut parent = Element::new(role);
        parent.frame = Some(Rect::new(0.0, (depth - i) as f64, 10.0, 10.0));
        parent.children.push(node);
        node = parent;
    }
    node
}

/// A root with `n` flat children of `role`.
fn wide(n: usize, role: &str) -> Element {
    let mut root = Element::new("AXList");
    root.children = (0..n)
        .map(|i| {
            let mut e = Element::new(role);
            e.title = Some(format!("Item {i}"));
            e.frame = Some(Rect::new(0.0, i as f64 * 20.0, 100.0, 18.0));
            e
        })
        .collect();
    root
}

fn timed<T>(what: &str, limit: Duration, f: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let out = f();
    let took = started.elapsed();
    assert!(took < limit, "{what} took {took:?} (limit {limit:?})");
    out
}

/// Generous limits: tests run unoptimized on a busy machine. The quadratic versions of these
/// queries take minutes to hours.
const QUICK: Duration = Duration::from_secs(20);

/// Unoptimized builds use smaller trees; still far beyond what quadratic matching survives.
const fn scaled(n: usize) -> usize {
    if cfg!(debug_assertions) {
        n / 5
    } else {
        n
    }
}

#[test]
fn a_million_deep_tree_does_not_overflow_the_stack() {
    // Run on a small stack so a recursive implementation fails even on modest depths.
    let handle = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let depth = scaled(1_000_000);
            let root = chain(depth, "AXGroup", "AXButton");
            let button: Selector = "button".parse().unwrap();
            assert_eq!(button.count(&root), 1);
            let found = button.select_first(&root).unwrap();
            assert_eq!(found.path.depth(), depth);
            assert!(button.matches(&root, &found.path));
            assert_eq!(Selector::parse("group > button").unwrap().count(&root), 1);
            assert_eq!(Selector::parse("group:has(> button)").unwrap().count(&root), 1);
            assert_eq!(Selector::parse("group:has(button)").unwrap().count(&root), depth);
            let index = Index::new(&root);
            assert_eq!(index.count(&button), 1);
            assert_eq!(index.len(), depth + 1);
            drop(index);
            drop_iteratively(root);
        })
        .unwrap();
    handle.join().expect("deep-tree queries panicked or overflowed");
}

#[test]
fn deep_descendant_chains_are_linear() {
    // Every element is a candidate subject and the leftmost compound matches nothing, so a
    // matcher without memoization walks to the root from every element: O(depth²).
    let n = scaled(100_000);
    let root = chain(n, "AXButton", "AXButton");
    timed("walk `slider button`", QUICK, || {
        assert_eq!(Selector::parse("slider button").unwrap().count(&root), 0);
    });
    let index = Index::new(&root);
    timed("index `slider button`", QUICK, || {
        assert_eq!(index.count(&Selector::parse("slider button").unwrap()), 0);
    });
    timed("walk `button:not(slider *)`", QUICK, || {
        assert_eq!(Selector::parse("button:not(slider *)").unwrap().count(&root), n + 1);
    });
    drop_iteratively(root);
}

#[test]
fn has_over_deep_trees_is_linear() {
    let n = scaled(100_000);
    let root = chain(n, "AXGroup", "AXGroup");
    for (selector, expected) in [
        ("group:has(button)", 0),
        ("group:has(group)", n),
        ("group:has(group:has(group:has(button)))", 0),
        ("group:has(group group)", n - 1),
        ("group:has(> group:has(slider))", 0),
        ("*:not(:has(slider))", n + 1),
    ] {
        let sel = Selector::parse(selector).unwrap();
        timed(selector, QUICK, || assert_eq!(sel.count(&root), expected, "{selector}"));
    }
    drop_iteratively(root);
}

#[test]
fn sibling_combinators_over_wide_lists_are_linear() {
    let n = scaled(100_000);
    let root = wide(n, "AXRow");
    for (selector, expected) in [
        ("slider ~ row", 0),
        ("row ~ row", n - 1),
        ("slider ~ row ~ row", 0),
        ("row:has(~ slider)", 0),
        ("row:has(~ row)", n - 1),
        ("row + row + row", n - 2),
    ] {
        let sel = Selector::parse(selector).unwrap();
        timed(selector, QUICK, || assert_eq!(sel.count(&root), expected, "{selector}"));
    }
}

#[test]
fn spatial_queries_over_many_anchors_are_fast() {
    let n = scaled(50_000);
    let root = wide(n, "AXRow");
    for (selector, expected) in [
        ("row:below(row)", n - 1),
        ("row:above(row)", n - 1),
        ("row:left-of(row)", 0),
        ("row:near(row, 2)", n),
        ("row:near(row, 1)", 0),
        ("row:near(slider)", 0),
    ] {
        let sel = Selector::parse(selector).unwrap();
        timed(selector, QUICK, || assert_eq!(sel.count(&root), expected, "{selector}"));
    }
}

#[test]
fn numbers_that_overflow_are_rejected_not_printed_as_inf() {
    let huge = "9".repeat(400);
    for text in [format!(":near(button, {huge})"), format!(":within(0, 0, {huge}, 1)")] {
        let err = parse(&text).unwrap_err();
        assert!(err.message.contains("too large"), "{err}");
    }
    // Large finite numbers are fine and print in a form that parses back.
    let ast = parse(&format!(":within(0, 0, {}, 1)", "9".repeat(300))).unwrap();
    assert_eq!(parse(&ast.to_string()).unwrap(), ast);
}

#[test]
fn deep_trees_through_every_entry_point() {
    let handle = std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let depth = scaled(200_000);
            let mut root = chain(depth, "AXGroup", "AXButton");
            root.children[0].title = Some("Save".into());
            let path = ElementPath(vec![0; depth]);
            assert!(selector_for(&root, &path).is_some());
            assert!(!find_best(&root, "button").is_empty());
            assert_eq!(select_all(&root, "button:below(group)").unwrap().len(), 1);
            assert!(Selector::parse("group group group button").unwrap().select_one(&root).is_ok());
            assert!(Selector::parse("button:nth(0)").unwrap().select_one(&root).is_ok());
            drop_iteratively(root);
        })
        .unwrap();
    handle.join().expect("deep-tree entry points panicked or overflowed");
}

#[test]
fn newer_pseudo_classes_stay_linear() {
    let n = scaled(100_000);
    let list = wide(n, "AXRow");
    for (selector, expected) in [
        ("row:nth-child(2 of row)", 1),
        ("row:nth-last-child(odd of :enabled)", n.div_ceil(2)),
        ("row:nth-child(n+3)", n - 2),
        ("row:closest(list)", 1),
        ("row:closest(row)", n),
        ("row:in-window(\"x\")", 0),
    ] {
        let sel = Selector::parse(selector).unwrap();
        timed(selector, QUICK, || assert_eq!(sel.count(&list), expected, "{selector}"));
    }
    let deep = Deep(Some(chain(n, "AXGroup", "AXButton")));
    for (selector, expected) in [
        ("button:in-window(\"x\")", 0),
        ("*:in-window(\"x\")", 0),
        ("button:closest(slider)", 0),
        ("*:closest(group)", n),
        ("group:closest(button)", 0),
        ("*:only-child", n + 1),
    ] {
        let sel = Selector::parse(selector).unwrap();
        timed(selector, QUICK, || assert_eq!(sel.count(&*deep), expected, "{selector}"));
    }
}
