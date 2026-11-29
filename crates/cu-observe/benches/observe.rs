//! Hot paths on 1k- and 10k-node trees: pruning, mark extraction, rendering, diffing, fusion and
//! the full `observe` pipeline against the mock backend.

use std::hint::black_box;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use cu_core::mock::MockComputer;
use cu_core::{Rect, TextRegion};
use cu_observe::marks::{extract, MarkOptions};
use cu_observe::{
    diff_marks, fixtures, fuse, observe, prune, render, Format, FuseOptions, MatchOptions, ObserveOptions,
    OcrMode, PruneOptions, RenderOptions,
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

criterion_group!(benches, bench_prune, bench_marks_and_render, bench_fuse, bench_observe);
criterion_main!(benches);
