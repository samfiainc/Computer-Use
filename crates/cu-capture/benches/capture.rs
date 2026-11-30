//! Hot-path benchmarks.
//!
//! The `slot/*` and `pixels/*` groups need nothing from the OS. The `capture/*` group drives the
//! real capturer and only runs when this process has Screen Recording permission (it never
//! requests it); without it only the denied path and display listing are measured. On Windows,
//! where there is no such permission, `capture/*` measures Desktop Duplication streams and GDI
//! one-shots.

use std::hint::black_box;
use std::time::{Duration, Instant};

use std::sync::Arc;

use criterion::{criterion_group, criterion_main, Criterion};
use cu_capture::{
    has_permission, layout, pixels, CopyMode, FrameMeta, FrameSlot, PixelSource, ScreenCapturer,
};
use cu_core::{CaptureOptions, CaptureTarget, Frame, PixelFormat, Rect, ScreenCapture};

/// A 14" MacBook Pro panel: the size the stream copies on every changed frame.
const WIDTH: u32 = 3024;
const HEIGHT: u32 = 1964;

fn meta() -> FrameMeta {
    FrameMeta {
        width: WIDTH,
        height: HEIGHT,
        stride: WIDTH as usize * 4,
        format: PixelFormat::Bgra8,
        bounds: Rect::new(0.0, 0.0, 1512.0, 982.0),
        displayed_at: Instant::now(),
    }
}

fn retina_frame() -> Frame {
    let data: Vec<u8> = (0..WIDTH as usize * HEIGHT as usize * 4).map(|i| ((i * 31) >> 3) as u8).collect();
    Frame::new(
        WIDTH,
        HEIGHT,
        WIDTH as usize * 4,
        PixelFormat::Bgra8,
        Rect::new(0.0, 0.0, 1512.0, 982.0),
        data,
    )
}

/// A capture buffer that stays where it is until asked for: what an on-demand stream parks.
struct Parked(Arc<[u8]>);

impl PixelSource for Parked {
    fn fill(&self, out: &mut [u8]) -> bool {
        out.copy_from_slice(&self.0);
        true
    }

    fn lend(&self, visit: &mut dyn FnMut(&FrameMeta, &[u8])) -> bool {
        visit(&meta(), &self.0);
        true
    }
}

fn slot(c: &mut Criterion) {
    let source = retina_frame();
    let slot = FrameSlot::new();
    slot.publish(meta(), |out| out.copy_from_slice(&source.data));

    let mut group = c.benchmark_group("slot");
    // What a cached capture costs once the request is routed: no copy, no lock.
    group.bench_function("latest", |b| b.iter(|| black_box(slot.latest())));
    // What the stream callback costs per changed frame: one copy into a recycled buffer.
    group.bench_function("publish_3024x1964", |b| {
        b.iter(|| slot.publish(meta(), |out| out.copy_from_slice(black_box(&source.data))))
    });
    group.bench_function("publish_3024x1964_rgba", |b| {
        b.iter(|| {
            slot.publish(meta(), |out| {
                pixels::copy_rows(&source.data, source.stride, out, source.stride, WIDTH, HEIGHT, true)
            })
        })
    });
    // Copy-on-demand: what the stream callback costs per changed frame (no copy at all) ...
    let lazy = FrameSlot::new();
    group.bench_function("publish_lazy", |b| {
        b.iter(|| lazy.publish_lazy(meta(), Box::new(Parked(source.data.clone()))))
    });
    // ... what a capture of a frame nobody has read yet costs (the one copy) ...
    group.bench_function("lazy_first_read_3024x1964", |b| {
        b.iter(|| {
            lazy.publish_lazy(meta(), Box::new(Parked(source.data.clone())));
            black_box(lazy.latest())
        })
    });
    // ... what later captures of the same frame cost ...
    lazy.publish_lazy(meta(), Box::new(Parked(source.data.clone())));
    lazy.latest();
    group.bench_function("lazy_repeat_read", |b| b.iter(|| black_box(lazy.latest())));
    // ... and what reading it in place costs.
    lazy.publish_lazy(meta(), Box::new(Parked(source.data.clone())));
    group.bench_function("lazy_view", |b| {
        b.iter(|| lazy.with_latest(|view| black_box(view.data[view.data.len() / 2])))
    });
    group.finish();
}

fn pixel_ops(c: &mut Criterion) {
    let source = retina_frame();
    let mut group = c.benchmark_group("pixels");
    let region = Rect::new(100.0, 100.0, 400.0, 300.0);
    let (rect, bounds) = layout::region_to_pixels(source.bounds, WIDTH, HEIGHT, region).unwrap();
    group.bench_function("crop_800x600", |b| b.iter(|| pixels::crop(black_box(&source), rect, bounds)));
    let (w, h) = layout::fit_within(WIDTH, HEIGHT, Some(1568));
    group.sample_size(20);
    group
        .bench_function("downscale_3024_to_1568", |b| b.iter(|| pixels::downscale(black_box(&source), w, h)));
    // What a Windows duplication stream with `max_dimension` pays per changed frame: resampling
    // the mapped staging texture straight into the slot's recycled buffer (tables reused).
    let mut resampler = pixels::Resampler::default();
    let mut out = vec![0u8; w as usize * h as usize * 4];
    group.bench_function("resample_into_3024_to_1568", |b| {
        b.iter(|| {
            resampler.resample(
                black_box(&source.data),
                source.stride,
                (WIDTH, HEIGHT),
                &mut out,
                w as usize * 4,
                (w, h),
            )
        })
    });
    // A 400x300 pt region across a 2x and a 1x display, assembled at 2x.
    let left = pixels::crop(
        &source,
        layout::PixelRect { x: 0, y: 0, width: 400, height: 600 },
        Rect::new(-200.0, 0.0, 200.0, 300.0),
    );
    let right = pixels::crop(
        &source,
        layout::PixelRect { x: 0, y: 0, width: 200, height: 300 },
        Rect::new(0.0, 0.0, 200.0, 300.0),
    );
    let parts = [left, right];
    group.bench_function("composite_800x600_two_displays", |b| {
        b.iter(|| pixels::composite(black_box(&parts), 2.0, 1))
    });
    group.finish();
}

fn changes(c: &mut Criterion) {
    // Change notification as a consumer sees it: a capturer with nothing running still hands
    // out signals, and polling one is what a settle loop does between frames.
    let screen = ScreenCapturer::new();
    let signal = screen.changes();
    let mut group = c.benchmark_group("changes");
    group.bench_function("signal_count", |b| b.iter(|| black_box(signal.count())));
    group.bench_function("signal_wait_already_past", |b| {
        b.iter(|| black_box(signal.wait(u64::MAX, Duration::ZERO)))
    });
    group.bench_function("subscribe_unsubscribe", |b| b.iter(|| drop(screen.on_change(|_| {}))));
    group.finish();
}

fn capture(c: &mut Criterion) {
    let mut group = c.benchmark_group("capture");
    let screen = ScreenCapturer::new();
    group.bench_function("displays", |b| b.iter(|| screen.displays()));

    let cached = CaptureOptions { max_age_ms: 100, ..CaptureOptions::default() };
    if !has_permission() {
        eprintln!("capture/*: Screen Recording permission missing; live capture benchmarks skipped");
        group.bench_function("denied", |b| b.iter(|| screen.capture(black_box(&cached)).is_err()));
        group.finish();
        return;
    }

    // Start the streams outside the measurement.
    let scaled = CaptureOptions { max_dimension: Some(1568), ..cached };
    let region =
        CaptureOptions { target: CaptureTarget::Region(Rect::new(100.0, 100.0, 400.0, 300.0)), ..cached };
    for options in [&cached, &scaled, &region] {
        screen.capture(options).expect("warm-up capture");
    }
    group.bench_function("cached", |b| b.iter(|| screen.capture(black_box(&cached)).unwrap()));
    group.bench_function("cached_region_400x300pt", |b| {
        b.iter(|| screen.capture(black_box(&region)).unwrap())
    });
    // The same request with a change callback registered: the capture path must not notice.
    let subscription = screen.on_change(|change| {
        black_box(change.sequence);
    });
    group.bench_function("cached_while_watched", |b| b.iter(|| screen.capture(black_box(&cached)).unwrap()));
    drop(subscription);

    // Copy-on-demand: the first capture of each new frame copies it, repeats share the copy,
    // and a view reads the capture buffer in place.
    let lazy = ScreenCapturer::builder().copy_mode(CopyMode::OnDemand).build();
    lazy.capture(&cached).expect("warm-up capture");
    group.bench_function("on_demand_cached", |b| b.iter(|| lazy.capture(black_box(&cached)).unwrap()));
    group.bench_function("on_demand_view", |b| {
        b.iter(|| lazy.with_frame(black_box(&cached), |view| black_box(view.data[0])).unwrap())
    });
    eprintln!("on-demand stats: {:?}", lazy.stats());
    drop(lazy);

    // Alternating targets defeats the single-entry fast path: the general cached route.
    group.bench_function("cached_alternating", |b| {
        b.iter(|| (screen.capture(black_box(&cached)).unwrap(), screen.capture(black_box(&scaled)).unwrap()))
    });

    group.sample_size(20).measurement_time(Duration::from_secs(5));
    let fresh = CaptureOptions { max_age_ms: 0, ..CaptureOptions::default() };
    group.bench_function("fresh", |b| b.iter(|| screen.capture(black_box(&fresh)).unwrap()));

    let one_shot = ScreenCapturer::builder().streaming(false).build();
    group.bench_function("one_shot", |b| b.iter(|| one_shot.capture(black_box(&fresh)).unwrap()));
    let one_shot_scaled = CaptureOptions { max_dimension: Some(1568), ..fresh };
    group.bench_function("one_shot_1568", |b| {
        b.iter(|| one_shot.capture(black_box(&one_shot_scaled)).unwrap())
    });
    group.finish();
    eprintln!("capture stats: {:?}", screen.stats());
}

criterion_group!(benches, slot, pixel_ops, changes, capture);
criterion_main!(benches);
