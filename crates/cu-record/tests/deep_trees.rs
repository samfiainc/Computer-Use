//! Trees deeper than serde_json's default recursion limit (about 60 elements) are recorded,
//! saved, loaded and replayed whole; trees deeper than `MAX_TREE_DEPTH` are stored cut and
//! marked truncated instead of producing a file that cannot be read back.

mod common;

use std::sync::Arc;

use cu_core::mock::MockComputer;
use cu_core::{Element, Tree, TreeOptions};
use cu_record::{
    Outcome, RecordingBackend, ReplayBackend, ReplayOptions, Ret, Sink, Trajectory, MAX_TREE_DEPTH,
};

fn chain(depth: usize) -> Tree {
    let mut e = Element::new("AXButton");
    e.title = Some("deepest".into());
    for i in 0..depth {
        let mut p = Element::new("AXGroup");
        p.identifier = Some(format!("g{i}"));
        p.children = vec![e];
        e = p;
    }
    Tree { pid: MockComputer::PID, app_name: "Deep".into(), root: e, truncated: false }
}

fn depth(e: &Element) -> usize {
    e.iter().map(|(_, d)| d).max().unwrap_or(0)
}

fn record(tree: &Tree) -> Trajectory {
    let mock = MockComputer::new();
    mock.set_tree(tree.clone());
    let (backend, recorder) = RecordingBackend::wrap(mock.backend(), Sink::Memory, common::plain()).unwrap();
    backend.accessibility.tree(&TreeOptions::default()).unwrap();
    recorder.finish().unwrap().trajectory.unwrap()
}

fn stored_tree(t: &Trajectory) -> Tree {
    let r = t
        .calls()
        .find_map(|(_, c)| match &c.result {
            Outcome::Ok(Ret::Tree(r)) => Some(r.clone()),
            _ => None,
        })
        .unwrap();
    t.tree(&r).unwrap()
}

#[test]
fn deep_trees_survive_recording_saving_loading_and_replay() {
    let tree = chain(300);
    let t = record(&tree);
    assert!(stored_tree(&t) == tree);
    let dir = common::scratch("deep-trees");
    for sink in [Sink::Dir(dir.join("d")), Sink::Packed(dir.join("p.cutraj"))] {
        t.save(&sink).unwrap();
        let path = match &sink {
            Sink::Dir(p) | Sink::Packed(p) => p.clone(),
            Sink::Memory => unreachable!(),
        };
        let reopened = Trajectory::open(&path).unwrap();
        assert!(stored_tree(&reopened) == tree);
        let (replay, _) = ReplayBackend::serve(Arc::new(reopened), ReplayOptions::strict());
        assert!(replay.accessibility.tree(&TreeOptions::default()).unwrap() == tree);
    }
}

#[test]
fn trees_deeper_than_the_limit_are_stored_cut_and_marked() {
    let tree = chain(MAX_TREE_DEPTH + 50);
    let t = record(&tree);
    let stored = stored_tree(&t);
    assert!(stored.truncated);
    assert_eq!(depth(&stored.root), MAX_TREE_DEPTH);
}
