//! Query benchmarks on synthetic 1k / 10k / 100k-element trees, with and without an [`Index`].
//!
//! `cargo bench -p cu-query` (add `-- index` or `-- walk/10000` to filter).

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use cu_core::{Element, Rect};
use cu_query::{ElementPath, Index, Selector};

/// A tree shaped like a real application: windows containing nested groups whose leaves are
/// rows of label + field + button. Exactly `n` elements when `n` is at least a few dozen.
fn synthetic(n: usize) -> Element {
    fn leaf(role: &str, i: usize, x: f64, y: f64) -> Element {
        let mut e = Element::new(role);
        e.frame = Some(Rect::new(x, y, 90.0, 20.0));
        match role {
            "AXStaticText" => e.value = Some(format!("Label {i}")),
            "AXTextField" => {
                e.value = Some(format!("value {i}"));
                e.description = Some(format!("Field {i}"));
            }
            _ => {
                e.title = Some(format!("Save {i}"));
                e.actions = vec!["AXPress".into()];
                e.enabled = !i.is_multiple_of(7);
            }
        }
        if i.is_multiple_of(10) {
            e.identifier = Some(format!("id-{i}"));
        }
        e
    }
    let mut root = Element::new("AXApplication");
    root.title = Some("Bench".into());
    let mut made = 1;
    let mut window_no = 0;
    while made < n {
        let mut window = Element::new("AXWindow");
        window.title = Some(format!("Window {window_no}"));
        window.frame = Some(Rect::new(0.0, 0.0, 1200.0, 100_000.0));
        made += 1;
        // Each window holds up to 100 sections of up to 10 rows of 4 elements.
        let mut sections = 0;
        while made < n && sections < 100 {
            let mut section = Element::new("AXGroup");
            section.identifier = Some(format!("section-{window_no}-{sections}"));
            made += 1;
            let mut rows = 0;
            while made < n && rows < 10 {
                let i = made;
                let y = (sections * 10 + rows) as f64 * 24.0;
                let mut row = Element::new("AXRow");
                row.frame = Some(Rect::new(0.0, y, 400.0, 22.0));
                made += 1;
                for (k, role) in ["AXStaticText", "AXTextField", "AXButton"].into_iter().enumerate() {
                    if made < n {
                        row.children.push(leaf(role, i, k as f64 * 100.0, y));
                        made += 1;
                    }
                }
                section.children.push(row);
                rows += 1;
            }
            window.children.push(section);
            sections += 1;
        }
        root.children.push(window);
        window_no += 1;
    }
    root
}

const SIZES: [usize; 3] = [1_000, 10_000, 100_000];

/// `(name, selector)`; `{mid}` is replaced by the number of an element in the middle of the tree.
const QUERIES: &[(&str, &str)] = &[
    ("identifier", "#id-{mid}"),
    ("role_and_title", "button[title=\"Save {mid}\"]"),
    ("label", "\"Label {mid}\""),
    ("role_state", "button:disabled"),
    ("descendant_chain", "window group > row > button:enabled"),
    ("sibling", "text + textfield + button:has-action(AXPress)"),
    ("contains_ci", "textfield[description~=\"FIELD {mid}\"]"),
    ("regex", "button[title=~\"^Save \\d*77$\"]"),
    ("has", "row:has(> button:disabled)"),
    ("nth", "window:last button:nth(3)"),
    ("spatial", "textfield:right-of(\"Label {mid}\")"),
    ("miss", "slider[title=\"nope\"]"),
    ("nth_child", "group > row:nth-child(3) > button"),
    ("nth_child_of", "row > :nth-last-child(1 of :enabled)"),
    ("closest", "\"Label {mid}\":closest(group)"),
    ("numeric", "button[x>=200][width<100]"),
    ("in_window", "button:in-window(\"window 0\")"),
    ("normalized", "[title=\"save  {mid}\" in]"),
];

/// An `i` that `leaf` actually used: the element count just before some row in the middle.
fn mid_number(root: &Element) -> usize {
    let labels: Vec<&str> = root
        .iter()
        .filter(|(e, _)| e.role == "AXStaticText" && e.identifier.is_some())
        .filter_map(|(e, _)| e.value.as_deref())
        .collect();
    labels[labels.len() / 2].trim_start_matches("Label ").parse().expect("label number")
}

fn queries(c: &mut Criterion) {
    for n in SIZES {
        let root = synthetic(n);
        assert_eq!(root.count(), n);
        let mid = mid_number(&root).to_string();
        let index = Index::new(&root);
        for &(name, template) in QUERIES {
            let selector = Selector::parse(&template.replace("{mid}", &mid)).expect("bench selector parses");
            let expected = selector.select_all(&root).len();
            assert_eq!(index.select_all(&selector).len(), expected, "{name}");
            assert!(expected > 0 || name == "miss", "{name} matched nothing at n={n}");

            let mut group = c.benchmark_group(format!("select_all/{name}"));
            if n >= 100_000 {
                group.sample_size(20);
            }
            group.bench_with_input(BenchmarkId::new("walk", n), &n, |b, _| {
                b.iter(|| black_box(selector.select_all(black_box(&root))).len())
            });
            group.bench_with_input(BenchmarkId::new("index", n), &n, |b, _| {
                b.iter(|| black_box(index.select_all(black_box(&selector))).len())
            });
            group.finish();
        }

        let mut group = c.benchmark_group("select_first/button");
        let selector = Selector::parse("button:enabled").unwrap();
        group.bench_with_input(BenchmarkId::new("walk", n), &n, |b, _| {
            b.iter(|| selector.select_first(black_box(&root)))
        });
        group.bench_with_input(BenchmarkId::new("index", n), &n, |b, _| {
            b.iter(|| index.select_first(black_box(&selector)))
        });
        group.finish();

        let mut group = c.benchmark_group("index_build");
        if n >= 100_000 {
            group.sample_size(20);
        }
        group.bench_with_input(BenchmarkId::from_parameter(n), &n, |b, _| {
            b.iter(|| Index::new(black_box(&root)).len())
        });
        group.finish();

        let mut group = c.benchmark_group("find_best");
        if n >= 100_000 {
            group.sample_size(20);
        }
        let loose = format!("save {mid} button");
        assert_eq!(index.find_best(&loose)[0].element.title.as_deref(), Some(format!("Save {mid}").as_str()));
        group.bench_with_input(BenchmarkId::new("index", n), &n, |b, _| {
            b.iter(|| index.find_best(black_box(&loose)).len())
        });
        group.finish();

        let mut group = c.benchmark_group("index_update");
        if n >= 100_000 {
            group.sample_size(20);
        }
        // Same shape, about 1% of values changed: tables carry over, the word index is patched.
        let mut edited = root.clone();
        let mut k = 0;
        edit_values(&mut edited, &mut k);
        group.bench_with_input(BenchmarkId::new("same_shape_1pct_values", n), &n, |b, _| {
            b.iter_batched(
                || {
                    let index = Index::new(&root);
                    let _ = index.find_best("save");
                    let _ = index.select_all(&Selector::parse("#id-10").unwrap());
                    index
                },
                |index| index.update(black_box(&edited)).len(),
                criterion::BatchSize::LargeInput,
            )
        });
        group.bench_with_input(BenchmarkId::new("rebuild_with_tables", n), &n, |b, _| {
            b.iter(|| {
                let index = Index::new(black_box(&edited));
                let _ = index.find_best("save");
                index.len()
            })
        });
        group.finish();

        let mut group = c.benchmark_group("explain");
        let typo = Selector::parse(&format!("window button[title=\"Sav {mid}\"]")).unwrap();
        group.bench_with_input(BenchmarkId::new("index", n), &n, |b, _| {
            b.iter(|| index.explain(black_box(&typo)).alternatives.len())
        });
        group.finish();

        let mut group = c.benchmark_group("locator");
        let target = selector_target(&root, &mid);
        let locator = index.locator(&target).expect("locator");
        group.bench_with_input(BenchmarkId::new("resolve", n), &n, |b, _| {
            b.iter(|| index.resolve(black_box(&locator)).map(|r| r.confidence))
        });
        group.finish();

        let mut group = c.benchmark_group("selector_for");
        let target = selector_target(&root, &mid);
        group.bench_with_input(BenchmarkId::new("index", n), &n, |b, _| {
            b.iter(|| index.selector_for(black_box(&target)).map(|s| s.ast().selectors.len()))
        });
        group.finish();
    }
}

/// Change the value of every hundredth text field (same shape, about 1% of elements).
fn edit_values(e: &mut Element, k: &mut usize) {
    if e.role == "AXTextField" {
        *k += 1;
        if (*k).is_multiple_of(33) {
            e.value = Some(format!("edited {k}"));
        }
    }
    e.children.iter_mut().for_each(|c| edit_values(c, k));
}

/// Hostile shapes: a deep chain and a wide list, where matchers without memoization go
/// quadratic.
fn hostile(c: &mut Criterion) {
    let depth = 20_000;
    let mut deep = Element::new("AXButton");
    for _ in 0..depth {
        let mut parent = Element::new("AXButton");
        parent.children.push(deep);
        deep = parent;
    }
    let mut wide = Element::new("AXList");
    wide.children = (0..20_000)
        .map(|i| {
            let mut row = Element::new("AXRow");
            row.frame = Some(Rect::new(0.0, i as f64 * 20.0, 100.0, 18.0));
            row
        })
        .collect();
    let mut group = c.benchmark_group("hostile");
    group.sample_size(20);
    for (name, tree, selector) in [
        ("deep_slider_button", &deep, "slider button"),
        ("deep_has", &deep, "button:has(button:has(slider))"),
        ("deep_in_window", &deep, "button:in-window(\"x\")"),
        ("wide_subsequent", &wide, "slider ~ row"),
        ("wide_below", &wide, "row:below(row)"),
        ("wide_nth_child_of", &wide, "row:nth-child(2n of row)"),
    ] {
        let selector = Selector::parse(selector).unwrap();
        group.bench_function(name, |b| b.iter(|| selector.count(black_box(tree))));
    }
    group.finish();
    // Element's Drop recurses; dismantle the chain by hand.
    let mut stack = vec![deep];
    while let Some(mut e) = stack.pop() {
        stack.append(&mut e.children);
    }
}

/// The path of the text field in the middle row: it has no unique property of its own, so the
/// generator has to scope it to an ancestor.
fn selector_target(root: &Element, mid: &str) -> ElementPath {
    Selector::parse(&format!("\"Label {mid}\" + textfield"))
        .unwrap()
        .select_one(root)
        .expect("middle field")
        .path
}

fn parsing(c: &mut Criterion) {
    let mut group = c.benchmark_group("parse");
    for (name, text) in [
        ("simple", "button"),
        ("typical", r#"window[title~="Settings"] button[title="Save"]:enabled"#),
        (
            "complex",
            r#"window:first group:has(> text"Name") textfield:right-of("Name"):not(:disabled), #save, link:nth(-1)"#,
        ),
    ] {
        group.bench_function(name, |b| {
            b.iter(|| Selector::parse(black_box(text)).map(|s| s.ast().selectors.len()))
        });
    }
    group
        .bench_function("error", |b| b.iter(|| Selector::parse(black_box("window button:enabeld")).is_err()));
    group.finish();
}

criterion_group!(benches, parsing, queries, hostile);
criterion_main!(benches);
