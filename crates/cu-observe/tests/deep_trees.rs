//! Accessibility trees come from other applications and can be arbitrarily deep. Observing
//! one must neither overflow the stack (pruning and the mark walkers recurse per level) nor
//! recurse while dropping what pruning discards.

use cu_core::{Element, Rect, Tree};
use cu_observe::observe::Parts;
use cu_observe::prune::{prune, PruneOptions, MAX_DEPTH};
use cu_observe::{marks, Format, Observation, ObserveOptions, Observer, RenderOptions};

/// `depth` nested labelled groups (pruning cannot flatten them) around a button.
fn chain(depth: usize) -> Element {
    let mut e = Element::new("AXButton");
    e.title = Some("Deep".into());
    e.frame = Some(Rect::new(10.0, 10.0, 50.0, 20.0));
    e.actions = vec!["AXPress".into()];
    for i in 0..depth {
        let mut group = Element::new("AXGroup");
        group.title = Some(format!("level {i}"));
        group.frame = Some(Rect::new(0.0, 0.0, 800.0, 600.0));
        let mut sibling = Element::new("AXButton");
        sibling.title = Some(format!("b{i}"));
        sibling.frame = Some(Rect::new(0.0, 0.0, 10.0, 10.0));
        group.children = vec![e, sibling];
        e = group;
    }
    e
}

fn parts(depth: usize) -> Parts {
    Parts {
        tree: Some(Tree { pid: 1, app_name: "Deep".into(), root: chain(depth), truncated: false }),
        viewport: Some(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        ..Parts::default()
    }
}

/// Drop without recursion.
fn dismantle(e: Element) {
    let mut stack = vec![e];
    while let Some(mut e) = stack.pop() {
        stack.append(&mut e.children);
    }
}

#[test]
fn hundred_thousand_levels_observe_on_a_default_test_thread() {
    let obs = Observation::from_parts(parts(100_000), &ObserveOptions::default());
    assert!(!obs.marks.is_empty());
    let text = obs.render(&RenderOptions::new(Format::Outline)).text;
    assert!(!text.is_empty());

    let p = parts(100_000);
    let mut observer = Observer::new(ObserveOptions::default());
    assert!(!observer.observe_parts(&p).marks.is_empty());
    dismantle(p.tree.unwrap().root);
}

#[test]
fn borrowed_pruning_and_mark_extraction_stop_at_the_limit() {
    let root = chain(50_000);
    let (pruned, stats) = prune(&root, &PruneOptions { max_depth: usize::MAX, ..PruneOptions::default() });
    assert!(stats.too_deep > 0);
    assert!(pruned.iter().all(|(_, d)| d <= MAX_DEPTH + 1));
    // Marks straight from a raw deep tree: no overflow, and node numbers stay pre-order.
    let found = marks::extract(&root, &Default::default());
    assert!(!found.is_empty());
    let total = root.iter().count();
    assert!(found.iter().all(|m| m.node.is_some_and(|n| n < total)));
    dismantle(root);
    dismantle(pruned);
}

#[test]
fn shallow_trees_are_untouched_by_the_limit() {
    let a = Observation::from_parts(parts(40), &ObserveOptions::default());
    let b = Observation::from_parts_ref(&parts(40), &ObserveOptions::default());
    assert_eq!(a.marks.len(), b.marks.len());
    assert!(a.marks.iter().any(|m| m.label.as_deref() == Some("Deep")));
}
