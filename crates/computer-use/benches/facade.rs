//! What the facade adds on top of the raw backend, measured over the in-memory mock so the
//! numbers are the facade's own work (target resolution, selector evaluation, observation,
//! encoding) rather than the operating system's.

use std::hint::black_box;

use computer_use::core::{Action, Point};
use computer_use::image::{EncodeOptions, Fit};
use computer_use::{Computer, Target};
use criterion::{criterion_group, criterion_main, Criterion};

const OK: &str = r#"button[title="OK"]"#;

fn actions(c: &mut Criterion) {
    let computer = Computer::mock();
    let mock = computer.mock_computer().unwrap().clone();
    let at = Point::new(340.0, 415.0);
    let mut group = c.benchmark_group("click");
    group.bench_function("backend.perform(point)", |b| {
        b.iter(|| {
            computer.backend().perform(black_box(&Action::click(at))).unwrap();
            mock.take_events()
        })
    });
    group.bench_function("click(point)", |b| {
        b.iter(|| {
            computer.click(black_box(at)).unwrap();
            mock.take_events()
        })
    });
    group.bench_function("click(selector)", |b| {
        b.iter(|| {
            computer.click(black_box(OK)).unwrap();
            mock.take_events()
        })
    });
    computer.observe();
    group.bench_function("click(mark)", |b| {
        b.iter(|| {
            computer.click(black_box(Target::mark(2))).unwrap();
            mock.take_events()
        })
    });
    group.bench_function("click(text)", |b| {
        b.iter(|| {
            computer.click(black_box(Target::text("OK"))).unwrap();
            mock.take_events()
        })
    });
    group.finish();
}

fn queries(c: &mut Criterion) {
    let computer = Computer::mock();
    let mut group = c.benchmark_group("query");
    group.bench_function("find", |b| b.iter(|| computer.find(black_box(OK)).unwrap()));
    group.bench_function("find_one", |b| b.iter(|| computer.find_one(black_box(OK)).unwrap()));
    group.bench_function("exists", |b| b.iter(|| computer.exists(black_box(OK)).unwrap()));
    group.bench_function("locate(selector)", |b| b.iter(|| computer.locate(black_box(OK)).unwrap()));
    group.bench_function("observe", |b| b.iter(|| computer.observe()));
    group.bench_function("describe", |b| b.iter(|| computer.describe()));
    group.bench_function("permissions", |b| b.iter(|| computer.permissions()));
    group.finish();
}

fn screenshots(c: &mut Criterion) {
    let computer = Computer::mock();
    let capture = Default::default();
    let mut group = c.benchmark_group("screenshot_2560x1600");
    group.sample_size(20);
    group.bench_function("png_native", |b| b.iter(|| computer.screenshot().unwrap()));
    let jpeg = EncodeOptions::jpeg(80).with_fit(Fit::CLAUDE);
    group
        .bench_function("jpeg_fit_claude", |b| b.iter(|| computer.screenshot_with(&capture, &jpeg).unwrap()));
    group.bench_function("settle_still_screen", |b| b.iter(|| computer.settle().unwrap()));
    group.finish();
}

fn construction(c: &mut Criterion) {
    let mut group = c.benchmark_group("construct");
    group.bench_function("Computer::mock", |b| b.iter(Computer::mock));
    #[cfg(target_os = "macos")]
    {
        group.bench_function("system_backend", |b| b.iter(|| computer_use::system_backend().unwrap()));
        group.bench_function("Computer::new", |b| b.iter(|| Computer::new().unwrap()));
    }
    group.finish();
}

/// The agent step on a virtual clock, so the numbers are the facade's bookkeeping (baseline,
/// settle samples, observation, rendering) and not the quiet period it waits out.
#[cfg(feature = "wait")]
fn steps(c: &mut Criterion) {
    use computer_use::wait::{ChangeEvent, ChangeKind, ChangeKinds, ManualClock};
    use computer_use::{ObserveMode, Rect};
    use std::sync::Arc;

    let build = || {
        let computer = Computer::builder().mock().clock(Arc::new(ManualClock::new())).build().unwrap();
        // A small screen: the mock's default is a 16 MB frame, which would measure memcpy.
        let frame = computer_use::core::mock::MockComputer::test_pattern(
            320,
            200,
            Rect::new(0.0, 0.0, 1280.0, 800.0),
        );
        computer.mock_computer().unwrap().set_frame(frame);
        computer
    };
    let click = [Action::click(Point::new(340.0, 415.0))];
    let mut group = c.benchmark_group("step");

    let polled = build();
    group.bench_function("act+settle (polled)", |b| {
        b.iter(|| polled.step(black_box(&click), ObserveMode::None).unwrap())
    });
    let driven = build();
    driven.change_feed().declare(ChangeKinds::SCREEN);
    group.bench_function("act+settle (event-driven)", |b| {
        b.iter(|| driven.step(black_box(&click), ObserveMode::None).unwrap())
    });
    group.bench_function("act+settle+diff, nothing changed", |b| {
        b.iter(|| driven.step(black_box(&click), ObserveMode::Diff).unwrap())
    });
    group.bench_function("act+settle+tree", |b| {
        b.iter(|| driven.step(black_box(&click), ObserveMode::Tree).unwrap())
    });
    let feed = driven.change_feed();
    let event = ChangeEvent::new(ChangeKind::Screen).with_rect(Rect::new(10.0, 10.0, 40.0, 20.0));
    group.bench_function("change_feed.push", |b| b.iter(|| feed.push(black_box(event))));
    group.finish();
}

#[cfg(not(feature = "wait"))]
fn steps(_: &mut Criterion) {}

criterion_group!(benches, actions, queries, screenshots, construction, steps);
criterion_main!(benches);
