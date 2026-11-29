//! Cost of the summary statistics: a full run summarises ~100 cases of up to 10,000 samples
//! with 10,000 bootstrap resamples each, so the bootstrap is the report generator's hot path.

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use cu_bench::stats::{bootstrap_quantile_ci, mann_whitney, quantile_select, Distribution, Rng};

fn data(n: usize) -> Vec<f64> {
    let mut rng = Rng::new(1);
    (0..n).map(|_| 1000.0 + (rng.next_u64() % 10_000) as f64).collect()
}

fn bench(c: &mut Criterion) {
    let d1k = data(1000);
    let d10k = data(10_000);
    c.bench_function("quantile_select/10k", |b| {
        let mut buf = d10k.clone();
        b.iter(|| {
            buf.copy_from_slice(&d10k);
            quantile_select(black_box(&mut buf), 0.99)
        })
    });
    let mut g = c.benchmark_group("bootstrap");
    g.sample_size(10);
    g.bench_function("p50_ci/1k_x_1000", |b| {
        b.iter(|| bootstrap_quantile_ci(black_box(&d1k), 0.5, 1000, 0.95, 7))
    });
    g.bench_function("distribution/10k_x_1000", |b| b.iter(|| Distribution::of(black_box(&d10k), 1000, 7)));
    g.finish();
    c.bench_function("mann_whitney/1k_vs_1k", |b| b.iter(|| mann_whitney(black_box(&d1k), black_box(&d1k))));
}

criterion_group!(benches, bench);
criterion_main!(benches);
