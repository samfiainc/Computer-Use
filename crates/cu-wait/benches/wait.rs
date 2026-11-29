//! Per-poll overhead of the settle and wait machinery on a 2560x1600 frame.
//!
//! `cargo bench -p cu-wait` (add `--features image` to compare against cu-image's differ).

use std::hint::black_box;
use std::time::Duration;

use criterion::{criterion_group, criterion_main, Criterion};
use cu_core::mock::MockComputer;
use cu_core::{Frame, Rect};
use cu_wait::testing::paint;
use cu_wait::{
    ChangeHub, ChangeKind, DiffScope, ElementMatcher, ElementState, FrameDelta, FrameDiffer, SampledDiffer,
    SettleOptions, SettleTracker, Tolerance, TrackerTiming, WaitOptions, Waiter,
};

const DISPLAY: Rect = MockComputer::DISPLAY;

/// The same pixels in a separate buffer, so comparisons cannot take the shared-buffer shortcut.
fn copy(frame: &Frame) -> Frame {
    Frame::new(frame.width, frame.height, frame.stride, frame.format, frame.bounds, frame.data.to_vec())
}

fn timing() -> TrackerTiming {
    TrackerTiming {
        quiet: Duration::from_millis(100),
        min_wait: Duration::ZERO,
        reaction_window: Duration::ZERO,
    }
}

fn diffing(c: &mut Criterion) {
    let base = MockComputer::test_pattern(2560, 1600, DISPLAY);
    let same = copy(&base);
    let caret = paint(&base, Rect::new(400.0, 300.0, 1.0, 16.0), [255, 255, 255, 255]);
    let dialog = paint(&base, Rect::new(340.0, 200.0, 600.0, 400.0), [240, 240, 240, 255]);
    let everything = paint(&base, DISPLAY, [0, 0, 0, 255]);
    let scope = DiffScope::default();
    let region = DiffScope { region: Some(Rect::new(340.0, 200.0, 600.0, 400.0)), masks: &[] };
    let masks = [Rect::new(1180.0, 0.0, 100.0, 24.0), Rect::new(390.0, 290.0, 20.0, 40.0)];
    let masked = DiffScope { region: None, masks: &masks };

    let mut g = c.benchmark_group("diff_2560x1600");
    let mut sampled = SampledDiffer::default();
    g.bench_function("sampled/shared_buffer", |b| b.iter(|| sampled.diff(&base, black_box(&base), &scope)));
    g.bench_function("sampled/unchanged", |b| b.iter(|| sampled.diff(&base, black_box(&same), &scope)));
    g.bench_function("sampled/caret", |b| b.iter(|| sampled.diff(&base, black_box(&caret), &scope)));
    g.bench_function("sampled/caret_masked", |b| b.iter(|| sampled.diff(&base, black_box(&caret), &masked)));
    g.bench_function("sampled/dialog", |b| b.iter(|| sampled.diff(&base, black_box(&dialog), &scope)));
    g.bench_function("sampled/everything", |b| {
        b.iter(|| sampled.diff(&base, black_box(&everything), &scope))
    });
    g.bench_function("sampled/unchanged_region_600x400pt", |b| {
        b.iter(|| sampled.diff(&base, black_box(&same), &region))
    });
    let mut exact = SampledDiffer::exact();
    g.bench_function("exact/unchanged", |b| b.iter(|| exact.diff(&base, black_box(&same), &scope)));
    g.bench_function("exact/dialog", |b| b.iter(|| exact.diff(&base, black_box(&dialog), &scope)));
    #[cfg(feature = "image")]
    {
        let mut image = cu_wait::ImageDiffer::default();
        g.bench_function("image/unchanged", |b| b.iter(|| image.diff(&base, black_box(&same), &scope)));
        g.bench_function("image/dialog", |b| b.iter(|| image.diff(&base, black_box(&dialog), &scope)));
        g.bench_function("image/everything", |b| {
            b.iter(|| image.diff(&base, black_box(&everything), &scope))
        });
    }
    g.finish();
}

fn tracking(c: &mut Criterion) {
    let mut g = c.benchmark_group("tracker_1280x800pt");
    let quiet = FrameDelta::default();
    let caret = FrameDelta { rects: vec![Rect::new(400.0, 288.0, 16.0, 32.0)] };
    let dialog = FrameDelta { rects: vec![Rect::new(336.0, 192.0, 608.0, 416.0)] };
    let full = FrameDelta { rects: vec![DISPLAY] };
    for (name, delta) in [("quiet", &quiet), ("caret", &caret), ("dialog", &dialog), ("everything", &full)] {
        g.bench_function(format!("observe/{name}"), |b| {
            let mut tracker =
                SettleTracker::new(DISPLAY, 16.0, Duration::ZERO, timing(), &Tolerance::default());
            let mut at = Duration::ZERO;
            b.iter(|| {
                at += Duration::from_millis(8);
                black_box(tracker.observe(at, black_box(delta)));
                black_box(tracker.is_stable())
            })
        });
    }
    g.bench_function("report_rects/dialog", |b| {
        let mut tracker = SettleTracker::new(DISPLAY, 16.0, Duration::ZERO, timing(), &Tolerance::default());
        tracker.observe(Duration::from_millis(8), &dialog);
        b.iter(|| black_box(tracker.changed_rects()))
    });
    g.finish();
}

fn polls(c: &mut Criterion) {
    let mut g = c.benchmark_group("poll");
    let base = MockComputer::test_pattern(2560, 1600, DISPLAY);
    let same = copy(&base);

    // One settle sample as the loop runs it: compare, feed the tracker, decide.
    g.bench_function("settle_sample/unchanged_2560x1600", |b| {
        let mut differ = SampledDiffer::default();
        let mut tracker = SettleTracker::new(DISPLAY, 16.0, Duration::ZERO, timing(), &Tolerance::default());
        let mut at = Duration::ZERO;
        b.iter(|| {
            at += Duration::from_millis(8);
            let delta = differ.diff(&base, black_box(&same), &DiffScope::default());
            tracker.observe(at, &delta);
            black_box((tracker.is_stable(), tracker.ready_at()))
        })
    });

    // A whole settle with nothing to wait for (quiet period zero): fixed overhead of a call,
    // including one mock capture.
    let mock = MockComputer::new();
    let waiter = Waiter::new(mock.backend());
    let instant = SettleOptions::default().with_quiet(Duration::ZERO);
    g.bench_function("settle_call/overhead", |b| {
        b.iter(|| black_box(waiter.settle(&instant).unwrap().samples))
    });

    // A condition wait that is satisfied on the first check: one mock tree clone and walk.
    let options = WaitOptions::default();
    g.bench_function("wait_for_element/first_check", |b| {
        b.iter(|| {
            let matcher = ElementMatcher::id(cu_core::ElementId::new("mock:ok"));
            black_box(waiter.wait_for_element(matcher, ElementState::Enabled, &options).unwrap().polls)
        })
    });

    let hub = ChangeHub::new();
    let sender = hub.sender();
    let mut cursor = hub.cursor();
    g.bench_function("hub/send", |b| b.iter(|| sender.send(ChangeKind::Screen)));
    g.bench_function("hub/poll", |b| b.iter(|| black_box(hub.poll(&mut cursor))));
    g.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default().warm_up_time(Duration::from_millis(300)).measurement_time(Duration::from_secs(1));
    targets = diffing, tracking, polls
}
criterion_main!(benches);
