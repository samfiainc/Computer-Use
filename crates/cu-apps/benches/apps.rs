//! Hot-path benchmarks: window list and running-app list.

use criterion::{criterion_group, criterion_main, Criterion};
use cu_apps::{Apps, WindowQuery};
use cu_core::AppControl;

fn bench(c: &mut Criterion) {
    let apps = Apps::new();
    apps.warm_up();
    c.bench_function("windows (default: on-screen, all layers)", |b| b.iter(|| apps.windows().unwrap()));
    c.bench_function("windows_with(app_windows)", |b| {
        let q = WindowQuery::app_windows();
        b.iter(|| apps.windows_with(&q).unwrap())
    });
    c.bench_function("windows_with(all, incl. off-screen)", |b| {
        let q = WindowQuery::all();
        b.iter(|| apps.windows_with(&q).unwrap())
    });
    if let Ok(front) = apps.frontmost_app() {
        c.bench_function("windows_for_app(frontmost)", |b| {
            b.iter(|| apps.windows_for_app(front.pid).unwrap())
        });
    }
    c.bench_function("running_apps (regular)", |b| b.iter(|| apps.running_apps().unwrap()));
    c.bench_function("running_apps_with(background)", |b| b.iter(|| apps.running_apps_with(true).unwrap()));
    c.bench_function("frontmost_app", |b| b.iter(|| apps.frontmost_app().unwrap()));
    c.bench_function("frontmost_pid", |b| b.iter(|| apps.frontmost_pid().unwrap()));
    c.bench_function("permissions::status", |b| b.iter(cu_apps::permissions::status));
    c.bench_function("system::displays", |b| b.iter(|| cu_apps::system::displays().unwrap()));
}

criterion_group!(benches, bench);
criterion_main!(benches);
