//! Re-finding an element in a later snapshot exists twice: cu-query's [`Locator`] (scripts,
//! selectors) and the replayer's [`ElementDescriptor`] (stale element-id re-resolution). On
//! unambiguous changes — everything moved, a sibling inserted in front, a label edited under a
//! stable identifier — both must land on the same, correct element.

use cu_core::{Element, ElementId, Rect, Tree};
use cu_query::{Locator, Selector};
use cu_record::ElementDescriptor;

fn el(role: &str, id: &str, title: Option<&str>, identifier: Option<&str>, frame: (f64, f64)) -> Element {
    let mut e = Element::new(role);
    e.id = Some(ElementId::new(id));
    e.title = title.map(str::to_string);
    e.identifier = identifier.map(str::to_string);
    e.frame = Some(Rect::new(frame.0, frame.1, 80.0, 24.0));
    e
}

fn snapshot() -> Tree {
    let mut toolbar = el("AXToolbar", "toolbar", None, None, (0.0, 0.0));
    toolbar.children = vec![
        el("AXButton", "back", Some("Back"), Some("nav.back"), (10.0, 5.0)),
        el("AXButton", "forward", Some("Forward"), Some("nav.forward"), (100.0, 5.0)),
        el("AXTextField", "search", None, Some("search"), (300.0, 5.0)),
    ];
    let mut form = el("AXGroup", "form", None, None, (0.0, 50.0));
    let mut email = el("AXTextField", "email", None, None, (100.0, 90.0));
    email.description = Some("Email".into());
    form.children = vec![el("AXTextField", "name", Some("Name"), None, (100.0, 60.0)), email];
    let mut list = el("AXList", "list", None, None, (0.0, 150.0));
    list.children = (0..6)
        .map(|i| {
            el("AXRow", &format!("row{i}"), Some(&format!("Item {i}")), None, (0.0, 150.0 + 30.0 * i as f64))
        })
        .collect();
    let mut window = el("AXWindow", "window", Some("Document"), None, (0.0, 0.0));
    window.children = vec![
        toolbar,
        form,
        list,
        el("AXButton", "cancel", Some("Cancel"), Some("cancel"), (400.0, 500.0)),
        el("AXButton", "ok", Some("OK"), Some("ok"), (500.0, 500.0)),
    ];
    let mut app = el("AXApplication", "app", Some("App"), None, (0.0, 0.0));
    app.children = vec![window];
    Tree { pid: 1, app_name: "App".into(), root: app, truncated: false }
}

fn walk_mut(e: &mut Element, f: &mut impl FnMut(&mut Element)) {
    f(e);
    for c in &mut e.children {
        walk_mut(c, f);
    }
}

fn variants() -> Vec<(&'static str, Tree)> {
    let mut moved = snapshot();
    walk_mut(&mut moved.root, &mut |e| e.frame = e.frame.map(|f| f.offset(200.0, 120.0)));
    let mut inserted = snapshot();
    let banner = el("AXStaticText", "banner", Some("Update available"), None, (0.0, 0.0));
    inserted.root.children[0].children.insert(0, banner);
    inserted.root.children[0].children[3]
        .children
        .insert(0, el("AXRow", "new", Some("New item"), None, (0.0, 120.0)));
    let mut relabeled = snapshot();
    walk_mut(&mut relabeled.root, &mut |e| {
        if e.identifier.as_deref() == Some("ok") {
            e.title = Some("Done".into());
        }
    });
    vec![("identical", snapshot()), ("moved", moved), ("inserted", inserted), ("relabeled", relabeled)]
}

#[test]
fn locator_and_replayer_descriptor_find_the_same_element() {
    let before = snapshot();
    let all: Selector = "*".parse().unwrap();
    let matches = all.select_all(&before);
    for (name, after) in variants() {
        for m in &matches {
            let e = m.element;
            let distinctive = [&e.title, &e.description, &e.identifier].iter().any(|s| s.is_some());
            if !distinctive {
                continue;
            }
            let truth = e.id.clone();
            let locator = Locator::capture(&before, &m.path).expect("capture");
            let by_locator = locator.resolve(&after).map(|r| r.element.id.clone());
            let ancestors: Vec<String> = (0..m.path.depth())
                .map(|d| {
                    let prefix = cu_query::ElementPath::from(m.path.indices()[..d].to_vec());
                    prefix.resolve(&before.root).unwrap().role.clone()
                })
                .collect();
            let descriptor = ElementDescriptor::from_element(e, ancestors);
            let by_descriptor = descriptor.find_in(&after.root).map(|f| f.id.clone());
            assert_eq!(by_locator, Some(truth.clone()), "{name}: Locator lost {:?}", e.id);
            assert_eq!(by_descriptor, Some(truth), "{name}: ElementDescriptor lost {:?}", e.id);
        }
    }
}

/// When the element is gone, neither may claim a *different* element with full confidence:
/// the replayer would act on the wrong control.
#[test]
fn a_removed_element_is_not_confused_with_a_neighbour() {
    let before = snapshot();
    let all: Selector = "*".parse().unwrap();
    for m in all.select_all(&before) {
        let e = m.element;
        if e.identifier.is_none() && e.title.is_none() && e.description.is_none() {
            continue;
        }
        let mut after = snapshot();
        let gone = e.id.clone();
        fn remove(root: &mut Element, id: &Option<ElementId>) {
            root.children.retain(|c| &c.id != id);
            root.children.iter_mut().for_each(|c| remove(c, id));
        }
        remove(&mut after.root, &gone);
        if m.path.depth() == 0 {
            continue;
        }
        let locator = Locator::capture(&before, &m.path).unwrap();
        let by_locator =
            locator.resolve(&after).filter(|r| r.confidence >= 0.9).map(|r| r.element.id.clone());
        let ancestors: Vec<String> = (0..m.path.depth())
            .map(|d| {
                cu_query::ElementPath::from(m.path.indices()[..d].to_vec())
                    .resolve(&before.root)
                    .unwrap()
                    .role
                    .clone()
            })
            .collect();
        let by_descriptor =
            ElementDescriptor::from_element(e, ancestors).find_in(&after.root).map(|f| f.id.clone());
        assert_eq!(by_locator, None, "Locator confidently picked {by_locator:?} for removed {gone:?}");
        assert_eq!(by_descriptor, None, "ElementDescriptor picked {by_descriptor:?} for removed {gone:?}");
    }
}
