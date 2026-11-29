//! Per-action overhead of the safety layer.

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use cu_safety::Pattern;

fn glob(c: &mut Criterion) {
    let pattern = Pattern::new("com.apple.*");
    c.bench_function("glob/prefix", |b| b.iter(|| pattern.matches(black_box("com.apple.Safari"))));
}

criterion_group!(benches, glob);
criterion_main!(benches);
