//! Criterion benches for everything that happens to a frame after capture.
//!
//! Run with `cargo bench -p cu-image`. Inputs are the deterministic synthetic desktop from
//! `cu_image::synth` at a 13" Retina size (2560x1600) and a 5K size (5120x2880), delivered the
//! way a capture backend delivers them: BGRA, 2 pixels per point.

use std::hint::black_box;
use std::time::Duration;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use cu_core::{Frame, PixelFormat, Rect};
use cu_image::annotate::{numbered_marks, Canvas, MarkStyle};
use cu_image::diff::{self, DiffOptions};
use cu_image::encode::{EncodeOptions, Encoder, PngCompression, PngFilter, PngOptions};
use cu_image::scale::{self, Filter, Fit};
use cu_image::{base64, convert, synth, PixelRect};

const SIZES: [(u32, u32); 2] = [(2560, 1600), (5120, 2880)];

fn frames() -> Vec<(String, Frame)> {
    SIZES.iter().map(|&(w, h)| (format!("{w}x{h}"), synth::desktop(w, h))).collect()
}

fn group<'a>(
    c: &'a mut Criterion,
    name: &str,
) -> criterion::BenchmarkGroup<'a, criterion::measurement::WallTime> {
    let mut g = c.benchmark_group(name);
    g.sample_size(30).warm_up_time(Duration::from_millis(400)).measurement_time(Duration::from_millis(1800));
    g
}

fn bench_convert(c: &mut Criterion) {
    let mut g = group(c, "convert");
    for (size, frame) in frames() {
        let n = frame.width as usize * frame.height as usize;
        g.throughput(Throughput::Bytes(n as u64 * 4));
        let mut rgb = vec![0u8; n * 3];
        let mut rgba = vec![0u8; n * 4];
        g.bench_function(BenchmarkId::new("bgra_to_rgb/simd_1thread", &size), |b| {
            b.iter(|| convert::bgra_to_rgb(black_box(&frame.data), &mut rgb))
        });
        g.bench_function(BenchmarkId::new("bgra_to_rgb/scalar_1thread", &size), |b| {
            b.iter(|| convert::scalar::bgra_to_rgb(black_box(&frame.data), &mut rgb))
        });
        g.bench_function(BenchmarkId::new("bgra_to_rgb/frame_parallel", &size), |b| {
            b.iter(|| convert::to_rgb_into(black_box(&frame), &mut rgb))
        });
        g.bench_function(BenchmarkId::new("bgra_to_rgba/simd_1thread", &size), |b| {
            b.iter(|| convert::swap_rb(black_box(&frame.data), &mut rgba))
        });
        g.bench_function(BenchmarkId::new("bgra_to_rgba/scalar_1thread", &size), |b| {
            b.iter(|| convert::scalar::swap_rb(black_box(&frame.data), &mut rgba))
        });
        g.bench_function(BenchmarkId::new("bgra_to_rgba/frame_parallel", &size), |b| {
            b.iter(|| convert::to_rgba_into(black_box(&frame), &mut rgba))
        });
        g.bench_function(BenchmarkId::new("bgra_to_rgba/cu_core_Frame_to_rgba", &size), |b| {
            b.iter(|| black_box(&frame).to_rgba())
        });
    }
    g.finish();
}

fn bench_scale(c: &mut Criterion) {
    let mut g = group(c, "scale");
    for (size, frame) in frames() {
        g.bench_function(BenchmarkId::new("downscale_2x_box", &size), |b| {
            b.iter(|| scale::downscale_2x(black_box(&frame)).unwrap())
        });
        let (w, h) = Fit::CLAUDE.size_for(&frame);
        for (name, filter) in [
            ("fit_claude/auto", Filter::Auto),
            ("fit_claude/box", Filter::Box),
            ("fit_claude/bilinear", Filter::Bilinear),
            ("fit_claude/catmull_rom", Filter::CatmullRom),
            ("fit_claude/lanczos3", Filter::Lanczos3),
        ] {
            g.bench_function(BenchmarkId::new(name, &size), |b| {
                b.iter(|| scale::resize(black_box(&frame), w, h, filter).unwrap())
            });
        }
    }
    g.finish();
}

fn bench_encode(c: &mut Criterion) {
    let mut g = group(c, "encode");
    let serial = |o: EncodeOptions| EncodeOptions { parallel: false, ..o };
    let png = |compression, filter| EncodeOptions {
        png: PngOptions { compression, filter },
        ..EncodeOptions::png()
    };
    for (size, frame) in frames() {
        g.throughput(Throughput::Elements(frame.width as u64 * frame.height as u64));
        let cases = [
            ("png", EncodeOptions::png()),
            ("png_1thread", serial(EncodeOptions::png())),
            ("png_adaptive_filter", png(PngCompression::Fastest, PngFilter::Adaptive)),
            ("png_zlib1", png(PngCompression::Level(1), PngFilter::Paeth)),
            ("png_zlib3", png(PngCompression::Level(3), PngFilter::Paeth)),
            ("png_zlib3_1thread", serial(png(PngCompression::Level(3), PngFilter::Paeth))),
            ("png_zlib6", png(PngCompression::Level(6), PngFilter::Paeth)),
            ("png_stored", png(PngCompression::Stored, PngFilter::None)),
            ("jpeg_q80", EncodeOptions::jpeg(80)),
            ("jpeg_q80_1thread", serial(EncodeOptions::jpeg(80))),
            ("qoi", EncodeOptions::qoi()),
            ("qoi_1thread", serial(EncodeOptions::qoi())),
            ("webp_lossless", EncodeOptions::webp()),
        ];
        let mut enc = Encoder::new();
        for (name, options) in cases {
            g.bench_function(BenchmarkId::new(name, &size), |b| {
                b.iter(|| enc.encode(black_box(&frame), &options).unwrap().bytes.len())
            });
        }
        // What a caller without a reusable Encoder pays (fresh buffers every time).
        g.bench_function(BenchmarkId::new("png_fresh_encoder", &size), |b| {
            b.iter(|| cu_image::encode(black_box(&frame), &EncodeOptions::png()).unwrap())
        });
        // Reference points: the `png` and `jpeg-encoder` crates at their default settings.
        // `png` cannot take BGRA, so it gets RGB converted outside the timed loop (its best
        // case); `jpeg-encoder` reads the BGRA frame directly.
        let rgb = convert::to_rgb_vec(&frame);
        g.bench_function(BenchmarkId::new("ref_png_crate_default", &size), |b| {
            b.iter(|| {
                let mut out = Vec::new();
                let mut e = png::Encoder::new(&mut out, frame.width, frame.height);
                e.set_color(png::ColorType::Rgb);
                e.set_depth(png::BitDepth::Eight);
                let mut w = e.write_header().unwrap();
                w.write_image_data(black_box(&rgb)).unwrap();
                w.finish().unwrap();
                out.len()
            })
        });
        g.bench_function(BenchmarkId::new("ref_jpeg_encoder_q80", &size), |b| {
            b.iter(|| {
                let mut out = Vec::new();
                jpeg_encoder::Encoder::new(&mut out, 80)
                    .encode(
                        black_box(&frame.data),
                        frame.width as u16,
                        frame.height as u16,
                        jpeg_encoder::ColorType::Bgra,
                    )
                    .unwrap();
                out.len()
            })
        });
    }
    g.finish();
}

fn bench_base64(c: &mut Criterion) {
    let mut g = group(c, "base64");
    for (size, frame) in frames() {
        let png = cu_image::encode(&frame, &EncodeOptions::png()).unwrap();
        g.throughput(Throughput::Bytes(png.len() as u64));
        let mut text = String::new();
        g.bench_function(BenchmarkId::new("encode_png_bytes", &size), |b| {
            b.iter(|| base64::encode_into(black_box(&png), &mut text))
        });
        g.bench_function(BenchmarkId::new("data_url_png_bytes", &size), |b| {
            b.iter(|| base64::data_url_into("image/png", black_box(&png), &mut text))
        });
    }
    g.finish();
}

fn bench_pipeline(c: &mut Criterion) {
    let mut g = group(c, "pipeline_to_data_url");
    for (size, frame) in frames() {
        let cases = [
            ("png_native", EncodeOptions::png()),
            ("jpeg_q80_native", EncodeOptions::jpeg(80)),
            ("qoi_native", EncodeOptions::qoi()),
            ("png_points", EncodeOptions::png().with_fit(Fit::POINTS)),
            ("jpeg_q80_points", EncodeOptions::jpeg(80).with_fit(Fit::POINTS)),
            ("png_fit_claude", EncodeOptions::png().with_fit(Fit::CLAUDE)),
            ("jpeg_q80_fit_claude", EncodeOptions::jpeg(80).with_fit(Fit::CLAUDE)),
        ];
        let mut enc = Encoder::new();
        for (name, options) in cases {
            g.bench_function(BenchmarkId::new(name, &size), |b| {
                b.iter(|| enc.encode_data_url(black_box(&frame), &options).unwrap().text.len())
            });
        }
        // The same Fit::POINTS output the unfused way — downscale into a new frame, then
        // encode it — to show what the fused path saves. The bytes are identical.
        for (name, options) in [
            ("png_points_two_step", EncodeOptions::png()),
            ("jpeg_q80_points_two_step", EncodeOptions::jpeg(80)),
        ] {
            g.bench_function(BenchmarkId::new(name, &size), |b| {
                b.iter(|| {
                    let half = scale::downscale_2x(black_box(&frame)).unwrap();
                    enc.encode_data_url(&half, &options).unwrap().text.len()
                })
            });
        }
    }
    g.finish();
}

fn bench_diff(c: &mut Criterion) {
    let mut g = group(c, "diff");
    for (size, frame) in frames() {
        // A separate allocation with identical pixels: the worst case for "nothing changed".
        let same = Frame { data: frame.data.to_vec().into(), ..frame.clone() };
        let small = synth::repaint(&frame, PixelRect::new(frame.width / 3, frame.height / 3, 400, 300), 7);
        let all = synth::repaint(&frame, PixelRect::new(0, 0, frame.width, frame.height), 7);
        let opts = DiffOptions::default();
        g.bench_function(BenchmarkId::new("frames_equal/identical", &size), |b| {
            b.iter(|| diff::frames_equal(black_box(&frame), &same))
        });
        g.bench_function(BenchmarkId::new("content_hash", &size), |b| {
            b.iter(|| diff::content_hash(black_box(&frame)))
        });
        g.bench_function(BenchmarkId::new("perceptual_hash", &size), |b| {
            b.iter(|| diff::perceptual_hash(black_box(&frame)))
        });
        g.bench_function(BenchmarkId::new("diff/identical", &size), |b| {
            b.iter(|| diff::diff(black_box(&frame), &same, &opts).unwrap())
        });
        g.bench_function(BenchmarkId::new("diff/400x300_changed", &size), |b| {
            b.iter(|| diff::diff(black_box(&frame), &small, &opts).unwrap())
        });
        g.bench_function(BenchmarkId::new("diff/everything_changed", &size), |b| {
            b.iter(|| diff::diff(black_box(&frame), &all, &opts).unwrap())
        });
        // Isolated changed tiles every third tile in both directions (a few hundred
        // fragments), merged down to the default 8 rectangles: the worst case for merging.
        let fragmented = {
            let mut data = frame.data.to_vec();
            for ty in (0..frame.height / 32).step_by(3) {
                for tx in (0..frame.width / 32).step_by(3) {
                    let i = (ty * 32) as usize * frame.stride + (tx * 32) as usize * 4;
                    data[i] ^= 0xFF;
                }
            }
            Frame { data: data.into(), ..frame.clone() }
        };
        g.bench_function(BenchmarkId::new("diff/fragmented_every_3rd_tile", &size), |b| {
            b.iter(|| diff::diff(black_box(&frame), &fragmented, &opts).unwrap())
        });
        g.bench_function(BenchmarkId::new("diff/tolerance_2_identical", &size), |b| {
            let opts = DiffOptions { tolerance: 2, ..opts };
            b.iter(|| diff::diff(black_box(&frame), &same, &opts).unwrap())
        });
        g.bench_function(BenchmarkId::new("crop_to_changes/400x300", &size), |b| {
            b.iter(|| diff::crop_to_changes(black_box(&frame), &small, &opts, 8).unwrap())
        });
    }
    g.finish();
}

fn bench_annotate(c: &mut Criterion) {
    let mut g = group(c, "annotate");
    for (size, frame) in frames() {
        let rects: Vec<Rect> = (0..60)
            .map(|i| {
                let (col, row) = ((i % 10) as f64, (i / 10) as f64);
                Rect::new(
                    40.0 + col * frame.bounds.width / 11.0,
                    60.0 + row * frame.bounds.height / 7.5,
                    90.0,
                    28.0,
                )
            })
            .collect();
        let marks = numbered_marks(&rects);
        let style = MarkStyle::default();
        g.bench_function(BenchmarkId::new("set_of_marks_60/draw_only", &size), |b| {
            let mut canvas = Canvas::from_frame(&frame);
            b.iter(|| canvas.draw_marks(black_box(&marks), &style))
        });
        g.bench_function(BenchmarkId::new("set_of_marks_60/copy_draw_into_frame", &size), |b| {
            b.iter(|| cu_image::annotate::draw_marks(black_box(&frame), &marks, &style))
        });
        g.bench_function(BenchmarkId::new("crop_points_400x300", &size), |b| {
            b.iter(|| cu_image::crop(black_box(&frame), Rect::new(100.0, 100.0, 400.0, 300.0)).unwrap())
        });
    }
    g.finish();
}

fn bench_decode(c: &mut Criterion) {
    let mut g = group(c, "decode");
    let frame = synth::desktop(2560, 1600);
    assert_eq!(frame.format, PixelFormat::Bgra8);
    for (name, options) in
        [("png", EncodeOptions::png()), ("jpeg_q80", EncodeOptions::jpeg(80)), ("qoi", EncodeOptions::qoi())]
    {
        let bytes = cu_image::encode(&frame, &options).unwrap();
        g.bench_function(BenchmarkId::new(name, "2560x1600"), |b| {
            b.iter(|| cu_image::decode::decode(black_box(&bytes)).unwrap())
        });
    }
    g.finish();
}

criterion_group!(
    benches,
    bench_convert,
    bench_scale,
    bench_encode,
    bench_base64,
    bench_pipeline,
    bench_diff,
    bench_annotate,
    bench_decode
);
criterion_main!(benches);
