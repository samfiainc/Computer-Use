//! Hot paths on 1k- and 10k-node trees: pruning, mark extraction, rendering, diffing, fusion and
//! the full `observe` pipeline against the mock backend.

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use cu_core::mock::MockComputer;
use cu_core::{Rect, TextRegion};
use cu_observe::marks::{extract, MarkOptions};
use cu_observe::{
    diff_marks, fixtures, fuse, observe, prune, render, Format, FuseOptions, MatchOptions, Observation,
    ObserveOptions, Observer, OcrMode, Parts, PruneOptions, RenderOptions,
};

const VIEW: Rect = Rect::new(0.0, 0.0, 1280.0, 800.0);

fn bench_prune(c: &mut Criterion) {
    let mut g = c.benchmark_group("prune");
    for n in [1_000, 10_000] {
        let tree = fixtures::synthetic(n);
        g.throughput(Throughput::Elements(n as u64));
        let opts = PruneOptions::default().with_viewport(VIEW);
        g.bench_with_input(BenchmarkId::new("balanced", n), &tree, |b, t| {
            b.iter(|| prune(black_box(&t.root), &opts))
        });
        let full = PruneOptions::profile(cu_observe::Profile::Full).with_viewport(VIEW);
        g.bench_with_input(BenchmarkId::new("full", n), &tree, |b, t| {
            b.iter(|| prune(black_box(&t.root), &full))
        });
    }
    g.finish();
}

fn bench_marks_and_render(c: &mut Criterion) {
    let mut g = c.benchmark_group("marks_render");
    for n in [1_000, 10_000] {
        let tree = fixtures::synthetic(n);
        let (pruned, _) = prune(&tree.root, &PruneOptions::default().with_viewport(VIEW));
        let marks = extract(&pruned, &MarkOptions::default());
        g.bench_with_input(BenchmarkId::new("extract", n), &pruned, |b, t| {
            b.iter(|| extract(black_box(t), &MarkOptions::default()))
        });
        for format in [Format::Outline, Format::Compact, Format::Json] {
            let o = RenderOptions::new(format);
            g.bench_function(BenchmarkId::new(format!("render_{}", format.name()), n), |b| {
                b.iter(|| render(Some(black_box(&pruned)), black_box(&marks), &o))
            });
        }
        let budget = RenderOptions::new(Format::Outline).with_budget(800);
        g.bench_function(BenchmarkId::new("render_outline_budget800", n), |b| {
            b.iter(|| render(Some(black_box(&pruned)), black_box(&marks), &budget))
        });
        // Diff against a copy with every value changed (worst-ish case: all matched, all changed).
        let mut changed = marks.clone();
        for m in &mut changed {
            m.value = Some("changed".into());
        }
        g.bench_function(BenchmarkId::new("diff", n), |b| {
            b.iter(|| {
                diff_marks(black_box(&marks), black_box(&changed), None, None, &MatchOptions::default())
            })
        });
    }
    g.finish();
}

fn bench_fuse(c: &mut Criterion) {
    let s = fixtures::electron();
    let (pruned, _) = prune(&s.tree.root, &PruneOptions::default().with_viewport(s.display));
    let marks = extract(&pruned, &MarkOptions { include_unlabelled_weak: true, ..Default::default() });
    let mut g = c.benchmark_group("fuse");
    g.bench_function("electron_9_regions", |b| {
        b.iter(|| {
            let mut m = marks.clone();
            fuse(&pruned, &mut m, black_box(&s.ocr), &FuseOptions::default())
        })
    });
    // A dense page of OCR text over a 10k-node tree.
    let tree = fixtures::synthetic(10_000);
    let (pruned, _) = prune(&tree.root, &PruneOptions::default().with_viewport(VIEW));
    let marks = extract(&pruned, &MarkOptions::default());
    let regions: Vec<TextRegion> = (0..400)
        .map(|i| TextRegion {
            text: format!("Word {i}"),
            bounds: Rect::new(20.0 + (i % 10) as f64 * 120.0, 60.0 + (i / 10) as f64 * 18.0, 80.0, 14.0),
            confidence: 0.9,
        })
        .collect();
    g.bench_function("synthetic10k_400_regions", |b| {
        b.iter(|| {
            let mut m = marks.clone();
            fuse(&pruned, &mut m, black_box(&regions), &FuseOptions::default())
        })
    });
    g.finish();
}

fn bench_observe(c: &mut Criterion) {
    let mut g = c.benchmark_group("observe");
    for n in [1_000, 10_000] {
        let mock = MockComputer::new();
        mock.set_tree(fixtures::synthetic(n));
        let backend = mock.backend();
        let opts = ObserveOptions { ocr: OcrMode::Off, ..Default::default() };
        g.bench_function(BenchmarkId::new("mock_synthetic", n), |b| {
            b.iter(|| observe(black_box(&backend), &opts))
        });
    }
    for s in fixtures::all() {
        let backend = s.mock().backend();
        let opts = ObserveOptions { ocr: OcrMode::Off, ..Default::default() };
        g.bench_function(BenchmarkId::new("fixture", s.name), |b| {
            b.iter(|| observe(black_box(&backend), &opts).render(&RenderOptions::default()))
        });
    }
    g.finish();
}

/// The pipeline alone — prune, extract, focus — on a tree the caller already holds, so the
/// backend's own cost (for the mock: cloning and dropping the whole tree) is excluded. `sparse`
/// is the scrolled document of the other benches; `dense` has every node on screen.
fn bench_pipeline(c: &mut Criterion) {
    let mut g = c.benchmark_group("pipeline");
    for n in [1_000, 10_000] {
        for (name, tree) in [("sparse", fixtures::synthetic(n)), ("dense", fixtures::synthetic_dense(n))] {
            let parts = Parts { tree: Some(tree), viewport: Some(VIEW), ..Default::default() };
            let opts = ObserveOptions { ocr: OcrMode::Off, ..Default::default() };
            g.throughput(Throughput::Elements(n as u64));
            g.bench_with_input(BenchmarkId::new(format!("from_parts_{name}"), n), &parts, |b, p| {
                b.iter(|| Observation::from_parts_ref(black_box(p), &opts))
            });
            let dropped = ObserveOptions { keep_tree: false, ..opts.clone() };
            g.bench_with_input(BenchmarkId::new(format!("from_parts_{name}_no_tree"), n), &parts, |b, p| {
                b.iter(|| Observation::from_parts_ref(black_box(p), &dropped))
            });
            // A turn through the stateful observer: pipeline + stable numbering + delta.
            let mut changed = parts.clone();
            if let Some(t) = &mut changed.tree {
                edit_values(&mut t.root);
            }
            let mut observer = Observer::new(opts.clone());
            let mut flip = false;
            g.bench_function(BenchmarkId::new(format!("observer_turn_{name}"), n), |b| {
                b.iter(|| {
                    flip = !flip;
                    observer.observe_parts(black_box(if flip { &changed } else { &parts })).marks.len()
                })
            });
        }
    }
    let table = fixtures::shapes::table(10_000);
    let parts = Parts { tree: Some(table.tree.clone()), viewport: Some(table.display), ..Default::default() };
    let opts = ObserveOptions { ocr: OcrMode::Off, ..Default::default() };
    g.throughput(Throughput::Elements(table.tree.root.count() as u64));
    g.bench_function("from_parts_table_10k_rows", |b| {
        b.iter(|| Observation::from_parts_ref(black_box(&parts), &opts))
    });
    g.finish();
}

/// Change the value of every text field, as typing would.
fn edit_values(e: &mut cu_core::Element) {
    if e.role == "AXTextField" {
        e.value = Some("edited".into());
    }
    e.children.iter_mut().for_each(edit_values);
}

fn bench_tokens(c: &mut Criterion) {
    let s = fixtures::finder();
    let obs = observe(&s.mock().backend(), &s.options(cu_observe::Profile::Balanced));
    let text = obs.render(&RenderOptions::default()).text;
    let mut g = c.benchmark_group("tokens");
    g.throughput(Throughput::Bytes(text.len() as u64));
    g.bench_function("heuristic_finder_outline", |b| {
        b.iter(|| cu_observe::tokens::heuristic(black_box(&text)))
    });
    g.bench_function("chars_div4_finder_outline", |b| {
        b.iter(|| cu_observe::tokens::chars_div4(black_box(&text)))
    });
    g.finish();
}

criterion_group!(
    benches,
    bench_prune,
    bench_marks_and_render,
    bench_fuse,
    bench_observe,
    bench_pipeline,
    bench_tokens
);
criterion_main!(benches);
