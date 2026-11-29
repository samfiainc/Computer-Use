//! Vision OCR benchmarks on synthetic screen-like frames rendered in memory.
//!
//! Run: `cargo bench -p cu-ocr --bench ocr`

#[cfg(target_os = "macos")]
#[path = "../tests/common/mod.rs"]
mod common;

use criterion::{criterion_group, criterion_main, Criterion};

#[cfg(target_os = "macos")]
mod macos {
    use std::hint::black_box;
    use std::time::Duration;

    use criterion::Criterion;
    use std::sync::Arc;

    use cu_core::{Frame, Rect};
    use cu_ocr::{
        column_order, content_hash, downscale, downscale_box, sort_reading_order, FindOptions, OcrOptions,
        PixelRect, RecognitionLevel, RegionTracker, TextIndex, TextTracker, TrackerOptions, VisionOcr,
    };

    use crate::common::corpus;
    use crate::common::{label, Canvas, Label};

    const WORDS: &[&str] = &[
        "File",
        "Edit",
        "View",
        "Window",
        "Help",
        "Settings",
        "Account",
        "Privacy",
        "Network",
        "Display",
        "Battery",
        "Sound",
        "Keyboard",
        "General",
        "Updates",
        "Storage",
        "Security",
        "Sharing",
        "Users",
        "Downloads",
        "Documents",
        "Desktop",
        "Recent",
        "Favorites",
        "Search",
        "Submit",
        "Cancel",
        "Apply",
    ];

    /// A screen-ish layout: menu bar, sidebar, title, body paragraphs, buttons. Positions in
    /// points over a `w` x `h` point canvas.
    fn screen_labels(w: f64, h: f64) -> Vec<Label> {
        let mut out = Vec::new();
        let word = |i: usize| WORDS[i % WORDS.len()];
        for i in 0..8 {
            out.push(label(word(i), 20.0 + i as f64 * 70.0, 4.0, 13.0));
        }
        let mut y = 50.0;
        let mut i = 0;
        while y < h - 40.0 {
            out.push(label(word(i + 3), 16.0, y, 13.0));
            y += 24.0;
            i += 1;
        }
        out.push(label("Network Preferences", 240.0, 50.0, 22.0));
        let mut y = 100.0;
        let mut k = 0;
        while y < h - 80.0 {
            let text: Vec<&str> = (0..9).map(|j| word(k * 7 + j * 3)).collect();
            out.push(label(&text.join(" ").to_lowercase(), 240.0, y, 13.0));
            if w > 1000.0 {
                out.push(label(&text[..4].join(" "), w * 0.62, y, 13.0));
            }
            y += 20.0;
            k += 1;
        }
        out.push(label("Cancel", w - 200.0, h - 50.0, 13.0));
        out.push(label("Apply", w - 100.0, h - 50.0, 13.0));
        out
    }

    /// (name, frame) at 1280x800 px (1x) and 2560x1600 px (2x), both 1280x800 points.
    fn frames() -> Vec<(&'static str, Frame)> {
        let labels = screen_labels(1280.0, 800.0);
        let one_x = Canvas { scale: 1.0, ..Canvas::retina(1280.0, 800.0) };
        vec![
            ("1280x800", one_x.render(&labels, &[]).0),
            ("2560x1600", Canvas::retina(1280.0, 800.0).render(&labels, &[]).0),
        ]
    }

    /// Second-pass options and pipelines, on the corpus app window (system font, sidebar,
    /// body text; 1280x800 pt at 2x).
    fn second_pass(c: &mut Criterion) {
        let scene = corpus::app_layout(false);
        let canvas = Canvas { background: scene.background, ..Canvas::retina(corpus::WIDTH, corpus::HEIGHT) };
        let (frame, _) = canvas.render(&scene.labels, &scene.shapes);
        let all = PixelRect::new(0, 0, frame.width, frame.height);
        let ocr = Arc::new(VisionOcr::new().with_cache_capacity(0));

        let mut g = c.benchmark_group("scale");
        g.sample_size(12).measurement_time(Duration::from_secs(6)).warm_up_time(Duration::from_secs(1));
        g.bench_function("downscale/2560x1600_to_1280x800", |b| {
            b.iter(|| black_box(downscale(&frame, all, frame.width / 2, frame.height / 2)))
        });
        g.bench_function("downscale/2560x1600_to_1920x1200", |b| {
            b.iter(|| black_box(downscale(&frame, all, frame.width * 3 / 4, frame.height * 3 / 4)))
        });
        g.bench_function("downscale_box/2560x1600_to_1920x1200", |b| {
            b.iter(|| black_box(downscale_box(&frame, all, frame.width * 3 / 4, frame.height * 3 / 4)))
        });
        for (lname, base) in [
            ("fast", OcrOptions::fast()),
            ("accurate", OcrOptions::accurate()),
            ("hybrid", OcrOptions::hybrid()),
        ] {
            for (sname, scale) in [("2.0", None), ("1.5", Some(1.5)), ("1.0", Some(1.0))] {
                let opts = OcrOptions { max_scale: scale, ..base.clone() };
                g.bench_function(format!("{lname}/app/max_scale_{sname}"), |b| {
                    b.iter(|| black_box(ocr.recognize_uncached(&frame, &opts).unwrap()))
                });
            }
        }
        g.finish();

        let mut g = c.benchmark_group("regions");
        g.sample_size(15).measurement_time(Duration::from_secs(5)).warm_up_time(Duration::from_secs(1));
        let regions: Vec<Rect> = (0..8)
            .map(|i| Rect::new(232.0 + (i % 2) as f64 * 320.0, 88.0 + (i / 2) as f64 * 84.0, 300.0, 60.0))
            .collect();
        let fast = OcrOptions::fast();
        g.bench_function("fast/8_regions/separate_calls", |b| {
            b.iter(|| {
                for r in &regions {
                    black_box(ocr.recognize_uncached(&frame, &fast.clone().with_region(*r)).unwrap());
                }
            })
        });
        g.bench_function("fast/8_regions/one_batched_call", |b| {
            b.iter(|| black_box(ocr.recognize_regions(&frame, &regions, &fast).unwrap()))
        });
        g.finish();

        // Change-driven tracking: what a frame costs once the screen has been read.
        let mut g = c.benchmark_group("tracker");
        g.sample_size(20).measurement_time(Duration::from_secs(5)).warm_up_time(Duration::from_secs(1));
        let edited = |text: &str| {
            let mut labels = scene.labels.clone();
            labels[10].text = text.into();
            canvas.render(&labels, &scene.shapes).0
        };
        let same = canvas.render(&scene.labels, &scene.shapes).0;
        let tracker = TextTracker::new(ocr.clone(), TrackerOptions::default());
        tracker.update(&frame).unwrap();
        g.bench_function("unchanged_frame/2560x1600", |b| {
            b.iter(|| black_box(tracker.update(&same).unwrap()))
        });
        let mut sequenced = frame.clone();
        sequenced.sequence = 7;
        tracker.update(&sequenced).unwrap();
        g.bench_function("same_sequence", |b| b.iter(|| black_box(tracker.update(&sequenced).unwrap())));
        // A label toggling between two states: both come from the region cache.
        let (on, off) = (edited("Extensions"), frame.clone());
        tracker.update(&on).unwrap();
        tracker.update(&off).unwrap();
        let mut flip = false;
        g.bench_function("toggle_cached_region/2560x1600", |b| {
            b.iter(|| {
                flip = !flip;
                black_box(tracker.update(if flip { &on } else { &off }).unwrap())
            })
        });
        // A label changing to text never seen before: one small region goes to Vision.
        let uncached =
            TextTracker::new(ocr.clone(), TrackerOptions { region_cache: 0, ..TrackerOptions::default() });
        uncached.update(&off).unwrap();
        g.bench_function("one_label_changed/2560x1600", |b| {
            b.iter(|| {
                flip = !flip;
                black_box(uncached.update(if flip { &on } else { &off }).unwrap())
            })
        });
        g.finish();

        // Platform-free helpers on a real result.
        let result = ocr.recognize_uncached(&frame, &fast).unwrap();
        let mut g = c.benchmark_group("text");
        g.bench_function("index_build", |b| b.iter(|| black_box(TextIndex::new(&result))));
        let index = TextIndex::new(&result);
        let queries =
            ["Network", "Apply", "Bluetooth", "Storage almost full", "Nonexistent label", "Sharing"];
        for (name, opts) in [("exact", FindOptions::exact()), ("fuzzy", FindOptions::fuzzy())] {
            g.bench_function(format!("find_6_queries/{name}/linear_scan"), |b| {
                b.iter(|| queries.iter().filter(|q| black_box(result.find(q, &opts)).is_some()).count())
            });
            g.bench_function(format!("find_6_queries/{name}/indexed"), |b| {
                b.iter(|| queries.iter().filter(|q| black_box(index.find(q, &opts)).is_some()).count())
            });
        }
        let rects: Vec<Rect> = result.lines.iter().map(|l| l.bounds).collect();
        g.bench_function("column_order", |b| b.iter(|| black_box(column_order(&rects))));
        g.bench_function("row_order", |b| {
            b.iter(|| {
                let mut lines = result.lines.clone();
                sort_reading_order(&mut lines);
                black_box(lines)
            })
        });
        let mut ids = RegionTracker::new();
        ids.assign(&result.lines);
        g.bench_function("region_ids_assign_unchanged", |b| b.iter(|| black_box(ids.assign(&result.lines))));
        g.finish();
    }

    pub fn bench(c: &mut Criterion) {
        let frames = frames();
        let ocr = VisionOcr::new().with_cache_capacity(0);
        let mut g = c.benchmark_group("recognize");
        g.sample_size(15).measurement_time(Duration::from_secs(6)).warm_up_time(Duration::from_secs(2));
        for (name, frame) in &frames {
            for (lname, level) in [("fast", RecognitionLevel::Fast), ("accurate", RecognitionLevel::Accurate)]
            {
                let opts = OcrOptions { level, ..OcrOptions::default() };
                let n = ocr.recognize_uncached(frame, &opts).unwrap().lines.len();
                eprintln!("{name} {lname}: {n} lines");
                g.bench_function(format!("{lname}/{name}"), |b| {
                    b.iter(|| black_box(ocr.recognize_uncached(frame, &opts).unwrap()))
                });
            }
        }
        let big = &frames[1].1;
        for (lname, level) in [("fast", RecognitionLevel::Fast), ("accurate", RecognitionLevel::Accurate)] {
            let opts = OcrOptions { level, word_boxes: false, ..OcrOptions::default() };
            g.bench_function(format!("{lname}-no_word_boxes/2560x1600"), |b| {
                b.iter(|| black_box(ocr.recognize_uncached(big, &opts).unwrap()))
            });
        }
        // A new recogniser (fresh VNRecognizeTextRequest) per call vs the pooled one above.
        g.bench_function("fast/2560x1600/fresh_request", |b| {
            b.iter(|| black_box(VisionOcr::new().recognize_uncached(big, &OcrOptions::default()).unwrap()))
        });
        // Region: a 400x200 pt panel.
        let region = OcrOptions::default().with_region(Rect::new(240.0, 100.0, 400.0, 200.0));
        g.bench_function("fast/2560x1600/region_400x200pt", |b| {
            b.iter(|| black_box(ocr.recognize_uncached(big, &region).unwrap()))
        });
        g.finish();

        let mut g = c.benchmark_group("incremental");
        g.sample_size(20).measurement_time(Duration::from_secs(4));
        let opts = OcrOptions::default();
        let base = ocr.recognize_uncached(big, &opts).unwrap();
        let dirty = [Rect::new(240.0, 300.0, 200.0, 16.0)];
        g.bench_function("fast/2560x1600/one_line_dirty", |b| {
            b.iter(|| black_box(ocr.recognize_incremental(big, &base, &dirty, &opts).unwrap()))
        });
        g.bench_function("detect_text_boxes/2560x1600", |b| {
            b.iter(|| black_box(ocr.detect_text_boxes(big, None).unwrap()))
        });
        g.finish();

        second_pass(c);

        let mut g = c.benchmark_group("cache");
        let cached = VisionOcr::new();
        let mut seq_frame = big.clone();
        seq_frame.sequence = 42;
        cached.recognize_full(&seq_frame).unwrap();
        cached.recognize_full(big).unwrap();
        g.bench_function("hit_by_sequence", |b| {
            b.iter(|| black_box(cached.recognize_full(&seq_frame).unwrap()))
        });
        g.bench_function("hit_by_content_hash/2560x1600", |b| {
            b.iter(|| black_box(cached.recognize_full(big).unwrap()))
        });
        g.bench_function("content_hash/2560x1600", |b| b.iter(|| black_box(content_hash(big))));
        let result = cached.recognize_full(&seq_frame).unwrap();
        g.bench_function("find_fuzzy_on_result", |b| {
            b.iter(|| black_box(result.find("Netwrk Preferences", &FindOptions::fuzzy())))
        });
        g.bench_function("find_text_cached", |b| {
            b.iter(|| black_box(cached.find_text(&seq_frame, "Apply", &FindOptions::default()).unwrap()))
        });
        g.finish();
    }
}

fn benches(c: &mut Criterion) {
    #[cfg(target_os = "macos")]
    macos::bench(c);
    #[cfg(not(target_os = "macos"))]
    let _ = c;
}

criterion_group!(ocr, benches);
criterion_main!(ocr);
