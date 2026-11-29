//! Hot-path benchmarks: window list (cached and uncached), hit-testing, occlusion, app list,
//! frontmost app, change hub, permissions.

use std::time::Duration;

use criterion::{black_box, criterion_group, criterion_main, Criterion};
use cu_apps::occlusion::{visibility, window_at_point, OcclusionOptions};
use cu_apps::{Apps, Change, ChangeMask, ChangeSource, SharingState, WindowDetails, WindowQuery};
use cu_core::{AppControl, Point, Rect, WindowId, WindowInfo};

fn synthetic_windows(n: u32) -> Vec<WindowDetails> {
    (0..n)
        .map(|i| WindowDetails {
            info: WindowInfo {
                id: WindowId(i + 1),
                pid: 100 + (i % 7) as i32,
                app_name: format!("App {}", i % 7),
                title: String::new(),
                bounds: Rect::new(f64::from(i * 23 % 900), f64::from(i * 17 % 600), 600.0, 400.0),
                layer: if i < 4 { 25 } else { 0 },
                on_screen: true,
            },
            alpha: 1.0,
            sharing: SharingState::ReadOnly,
            bundle_id: None,
            on_active_space: Some(true),
            memory_usage: None,
        })
        .collect()
}

fn os(c: &mut Criterion) {
    let apps = Apps::new();
    apps.warm_up();
    let uncached = Apps::new().with_window_cache_ttl(Duration::ZERO);
    let cached = Apps::new().with_window_cache_ttl(Duration::from_secs(3600));
    c.bench_function("windows (uncached: on-screen, all layers)", |b| b.iter(|| uncached.windows().unwrap()));
    c.bench_function("windows (cache hit)", |b| b.iter(|| cached.windows().unwrap()));
    c.bench_function("windows_with(app_windows) (cache hit)", |b| {
        let q = WindowQuery::app_windows();
        b.iter(|| cached.windows_with(&q).unwrap())
    });
    c.bench_function("window_details(app_windows) (cache hit)", |b| {
        let q = WindowQuery::app_windows();
        b.iter(|| cached.window_details(&q).unwrap())
    });
    c.bench_function("windows_with(all, incl. off-screen) (uncached)", |b| {
        let q = WindowQuery::all();
        b.iter(|| uncached.windows_with(&q).unwrap())
    });
    c.bench_function("window_at_point (cache hit)", |b| {
        b.iter(|| cached.window_at_point(black_box(Point::new(400.0, 300.0))).unwrap())
    });
    if let Some(front) = cached.window_details(&WindowQuery::app_windows()).unwrap().first() {
        let id = front.info.id;
        c.bench_function("visibility(front window) (cache hit)", |b| {
            b.iter(|| cached.visibility(id, &OcclusionOptions::default()).unwrap())
        });
    }
    if let Ok(front) = apps.frontmost_app() {
        c.bench_function("windows_for_app(frontmost) (cache hit)", |b| {
            b.iter(|| cached.windows_for_app(front.pid).unwrap())
        });
    }
    c.bench_function("running_apps (regular)", |b| b.iter(|| apps.running_apps().unwrap()));
    c.bench_function("running_apps_with(background)", |b| b.iter(|| apps.running_apps_with(true).unwrap()));
    c.bench_function("frontmost_app", |b| b.iter(|| apps.frontmost_app().unwrap()));
    c.bench_function("frontmost_pid", |b| b.iter(|| apps.frontmost_pid().unwrap()));
    c.bench_function("permissions::status (warm)", |b| b.iter(cu_apps::permissions::status));
    c.bench_function("permissions::attribution (cached)", |b| b.iter(cu_apps::permissions::attribution));
    c.bench_function("system::displays", |b| b.iter(|| cu_apps::system::displays().unwrap()));
    c.bench_function("system::session", |b| b.iter(|| cu_apps::system::session().unwrap()));
}

fn pure(c: &mut Criterion) {
    let ws = synthetic_windows(60);
    let displays = [Rect::new(0.0, 0.0, 1512.0, 982.0)];
    c.bench_function("occlusion::window_at_point (60 windows)", |b| {
        b.iter(|| window_at_point(&ws, black_box(Point::new(700.0, 500.0)), &displays))
    });
    c.bench_function("occlusion::visibility (back window of 60)", |b| {
        b.iter(|| visibility(&ws, WindowId(60), &displays, &OcclusionOptions::default()))
    });
    c.bench_function("window::signature (60 windows)", |b| b.iter(|| cu_apps::window::signature(&ws)));

    let hub = ChangeSource::new(1024);
    c.bench_function("ChangeSource::emit (no listeners)", |b| b.iter(|| hub.emit(Change::WindowsChanged)));
    let with_listener = ChangeSource::new(1024);
    let _sub = with_listener.subscribe(ChangeMask::ALL, |e| {
        black_box(e);
    });
    c.bench_function("ChangeSource::emit (1 listener)", |b| {
        b.iter(|| with_listener.emit(Change::AppLaunched { pid: 1 }))
    });
    let since = hub.latest().saturating_sub(16);
    c.bench_function("ChangeSource::events_since (16 of 1024)", |b| {
        b.iter(|| hub.events_since(black_box(since), ChangeMask::ALL))
    });
}

criterion_group!(benches, pure, os);
criterion_main!(benches);
