//! Live Vision tests on text rendered into memory with CoreText (no screen capture, no
//! permissions). They check that known text is recognised at the right global coordinates.
#![cfg(target_os = "macos")]

mod common;

use std::sync::Arc;

use common::{iou, label, Canvas, Label, Placed, Shape};
use cu_core::{PixelFormat, Point, Rect, TextRecognizer};
use cu_ocr::{FindOptions, OcrOptions, OcrResult, RecognitionLevel, Tiling, VisionOcr};

fn labels() -> Vec<Label> {
    vec![
        label("Submit Order", 100.0, 200.0, 16.0),
        label("Cancel", 900.0, 650.0, 14.0),
        label("The quick brown fox jumps", 300.0, 400.0, 24.0),
        label("Settings", 40.0, 30.0, 13.0),
    ]
}

/// The recognised line matching `p`'s text, asserted to sit on `p`'s box.
fn assert_found(r: &OcrResult, p: &Placed) {
    let line = r
        .lines
        .iter()
        .find(|l| l.text == p.text)
        .unwrap_or_else(|| panic!("{:?} not recognised; got {:?}", p.text, r.text()));
    let d = line.bounds.center().distance(p.bounds.center());
    assert!(d < 3.0, "{:?}: centre off by {d:.2} pt ({:?} vs {:?})", p.text, line.bounds, p.bounds);
    assert!(iou(&line.bounds, &p.bounds) > 0.6, "{:?}: {:?} vs {:?}", p.text, line.bounds, p.bounds);
}

#[test]
fn recognises_text_at_retina_coordinates_both_levels() {
    let (frame, placed) = Canvas::retina(1280.0, 800.0).render(&labels(), &[]);
    let ocr = VisionOcr::new();
    for level in [RecognitionLevel::Fast, RecognitionLevel::Accurate] {
        let r = ocr.recognize_uncached(&frame, &OcrOptions { level, ..OcrOptions::default() }).unwrap();
        assert_eq!(r.lines.len(), placed.len(), "{level:?}: {:?}", r.text());
        placed.iter().for_each(|p| assert_found(&r, p));
        // Reading order: Settings (y 30), Submit (200), fox (400), Cancel (650).
        let order: Vec<_> = r.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(order, ["Settings", "Submit Order", "The quick brown fox jumps", "Cancel"]);
    }
}

#[test]
fn rgba_padded_stride_offset_display_1x() {
    // A 1x display left of and above the main one, RGBA, with row padding.
    let canvas = Canvas {
        width_pt: 1000.0,
        height_pt: 600.0,
        scale: 1.0,
        origin: (-1000.0, -600.0),
        format: PixelFormat::Rgba8,
        row_padding: 64,
        background: common::WHITE,
    };
    let (frame, placed) =
        canvas.render(&[label("Download Report", 120.0, 80.0, 20.0), label("Help", 800.0, 500.0, 18.0)], &[]);
    assert_eq!(frame.stride, 1000 * 4 + 64);
    let r = VisionOcr::new().recognize_uncached(&frame, &OcrOptions::default()).unwrap();
    placed.iter().for_each(|p| assert_found(&r, p));
    assert!(r.lines.iter().all(|l| l.bounds.x < 0.0 && l.bounds.y < 0.0));
}

#[test]
fn measured_word_boxes() {
    let (frame, placed) = Canvas::retina(1280.0, 800.0).render(&labels(), &[]);
    let fox = placed.iter().find(|p| p.text.starts_with("The quick")).unwrap();
    for level in [RecognitionLevel::Fast, RecognitionLevel::Accurate] {
        let opts = OcrOptions { level, word_boxes: true, ..OcrOptions::default() };
        let r = VisionOcr::new().recognize_uncached(&frame, &opts).unwrap();
        let line = r.lines.iter().find(|l| l.text == fox.text).unwrap();
        assert_eq!(line.words.len(), 5);
        for (w, (text, want)) in line.words.iter().zip(&fox.words) {
            assert_eq!(&w.text, text);
            assert!(w.measured, "{level:?} {text}: not measured");
            let dx = (w.bounds.center().x - want.center().x).abs();
            assert!(dx < 4.0, "{level:?} {text}: x centre off by {dx:.1} ({:?} vs {want:?})", w.bounds);
        }
    }
}

#[test]
fn find_text_returns_click_points() {
    let (frame, placed) = Canvas::retina(1280.0, 800.0).render(&labels(), &[]);
    let ocr = VisionOcr::new();
    let submit = &placed[0];
    let m = ocr.find_text(&frame, "submit order", &FindOptions::default()).unwrap().unwrap();
    assert!(submit.bounds.contains(m.click_point), "{:?} not in {:?}", m.click_point, submit.bounds);
    // Sub-word: "Order" is the right part of the line.
    let m = ocr.find_text(&frame, "Order", &FindOptions::exact()).unwrap().unwrap();
    assert!(submit.words[1].1.inset(-2.0).contains(m.click_point));
    // Fuzzy: a typo still lands on the right line.
    let m = ocr.find_text(&frame, "Setings", &FindOptions::fuzzy()).unwrap().unwrap();
    assert_eq!(m.line_text, "Settings");
    assert!(placed[3].bounds.inset(-2.0).contains(m.click_point));
    assert!(ocr.find_text(&frame, "Nonexistent", &FindOptions::default()).unwrap().is_none());
    // One Vision pass served all of that.
    let a = ocr.recognize_full(&frame).unwrap();
    let b = ocr.recognize_full(&frame).unwrap();
    assert!(Arc::ptr_eq(&a, &b));
    assert_eq!(ocr.recognize(&frame).unwrap().len(), 4);
}

#[test]
fn region_of_interest_limits_and_maps_back() {
    let (frame, placed) = Canvas::retina(1280.0, 800.0).render(&labels(), &[]);
    let cancel = &placed[1];
    let region = cancel.bounds.inset(-30.0);
    let r = VisionOcr::new().recognize_uncached(&frame, &OcrOptions::default().with_region(region)).unwrap();
    assert_eq!(r.lines.len(), 1, "{:?}", r.text());
    assert_found(&r, cancel);
}

#[test]
fn min_text_height_filters_small_text() {
    let (frame, _) = Canvas::retina(1280.0, 800.0).render(&labels(), &[]);
    let opts = OcrOptions { min_text_height: Some(20.0), ..OcrOptions::default() };
    let r = VisionOcr::new().recognize_uncached(&frame, &opts).unwrap();
    assert_eq!(r.text(), "The quick brown fox jumps");
}

/// Bounding box (global points) of the pixels that differ between two same-sized frames.
fn diff_rect(a: &cu_core::Frame, b: &cu_core::Frame) -> Option<Rect> {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..a.height {
        let (ra, rb) = (a.row(y), b.row(y));
        for x in 0..a.width {
            let i = x as usize * 4;
            if ra[i..i + 4] != rb[i..i + 4] {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    (x1 > 0).then(|| {
        let p0 = a.pixel_to_point(x0 as f64, y0 as f64);
        let p1 = a.pixel_to_point(x1 as f64, y1 as f64);
        Rect::new(p0.x, p0.y, p1.x - p0.x, p1.y - p0.y)
    })
}

#[test]
fn dirty_region_update_matches_full_pass() {
    let canvas = Canvas::retina(1280.0, 800.0);
    let (a, _) = canvas.render(&labels(), &[]);
    let mut changed = labels();
    changed[1] = label("Confirm", 900.0, 650.0, 14.0);
    let (b, placed_b) = canvas.render(&changed, &[]);
    let opts = OcrOptions::default();
    let full = VisionOcr::new().recognize_uncached(&b, &opts).unwrap();

    // With the dirty rectangle a frame differ would report.
    let ocr = VisionOcr::new();
    let first = ocr.recognize_with(&a, &opts).unwrap();
    let dirty = diff_rect(&a, &b).unwrap();
    let inc = ocr.recognize_dirty(&b, &[dirty], &opts).unwrap();
    assert_eq!(inc.text(), full.text());
    placed_b.iter().for_each(|p| assert_found(&inc, p));
    // The new frame is now cached.
    assert!(Arc::ptr_eq(&inc, &ocr.recognize_with(&b, &opts).unwrap()));

    // With a dirty rectangle that misses the end of the new word: the crop cuts "Confirm",
    // which is detected and the region grown.
    let tight = [Rect::new(905.0, 652.0, 30.0, 8.0)];
    let inc = ocr.recognize_incremental(&b, &first, &tight, &opts).unwrap();
    assert_eq!(inc.text(), full.text());
}

#[test]
fn tiling_finds_each_line_once() {
    // A tall 2x frame (800x2400 pt = 1600x4800 px) with labels straddling band boundaries.
    let canvas = Canvas::retina(800.0, 2400.0);
    let ys = [20.0, 380.0, 395.0, 760.0, 1180.0, 1555.0, 1990.0, 2350.0];
    let names = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel"];
    let ls: Vec<Label> = ys
        .iter()
        .zip(names)
        .enumerate()
        .map(|(i, (&y, n))| label(&format!("Row {n} item"), 60.0 + i as f64 * 40.0, y, 18.0))
        .collect();
    let (frame, placed) = canvas.render(&ls, &[]);
    let opts =
        OcrOptions { tiling: Some(Tiling { max_band_px: 800, overlap_px: 96 }), ..OcrOptions::default() };
    let r = VisionOcr::new().recognize_uncached(&frame, &opts).unwrap();
    assert_eq!(r.lines.len(), placed.len(), "{:?}", r.text());
    placed.iter().for_each(|p| assert_found(&r, p));
}

#[test]
fn concurrent_calls_are_safe() {
    let (frame, placed) = Canvas::retina(1280.0, 800.0).render(&labels(), &[]);
    let ocr = Arc::new(VisionOcr::new().with_cache_capacity(0));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                for _ in 0..3 {
                    let r = ocr.recognize_full(&frame).unwrap();
                    placed.iter().for_each(|p| assert_found(&r, p));
                }
            });
        }
    });
}

/// Vision releases the `CGImage` (and with it the frame's pixel buffer) asynchronously, after
/// `performRequests:` returns. Every path must still release it: a leaked provider, image,
/// handler or pooled result would pin the frame's buffer forever.
#[test]
fn frame_buffers_are_released_after_recognition() {
    let (frame, _) =
        Canvas::retina(400.0, 300.0).render(&[label("Hello there world", 20.0, 20.0, 18.0)], &[]);
    let ocr = VisionOcr::new().with_cache_capacity(0);
    for level in [RecognitionLevel::Fast, RecognitionLevel::Accurate] {
        let opts = OcrOptions { level, word_boxes: true, ..OcrOptions::default() };
        assert_eq!(ocr.recognize_with(&frame, &opts).unwrap().text(), "Hello there world");
        let regions = [Rect::new(0.0, 0.0, 200.0, 60.0), Rect::new(0.0, 100.0, 200.0, 60.0)];
        ocr.recognize_regions(&frame, &regions, &opts).unwrap();
    }
    ocr.detect_text_boxes(&frame, None).unwrap();
    ocr.detect_rectangles(&frame, None, 0.1, 4).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while Arc::strong_count(&frame.data) > 1 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // The recogniser (and its request pool) is still alive here.
    assert_eq!(Arc::strong_count(&frame.data), 1, "pixel buffer still referenced");
}

#[test]
fn candidates_and_blocks() {
    let ls = vec![
        label("First paragraph line one", 100.0, 100.0, 15.0),
        label("first paragraph line two", 100.0, 120.0, 15.0),
        label("Sidebar", 900.0, 100.0, 15.0),
    ];
    let (frame, _) = Canvas::retina(1280.0, 800.0).render(&ls, &[]);
    let opts = OcrOptions { level: RecognitionLevel::Accurate, candidates: 3, ..OcrOptions::default() };
    let r = VisionOcr::new().recognize_uncached(&frame, &opts).unwrap();
    assert!(r.lines.iter().all(|l| !l.candidates.is_empty() && l.candidates[0].text == l.text));
    let blocks = r.blocks();
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert_eq!(blocks[0].text, "First paragraph line one\nfirst paragraph line two");
}

#[test]
fn detect_text_boxes_locates_text() {
    let (frame, placed) = Canvas::retina(1280.0, 800.0).render(&labels(), &[]);
    let boxes = VisionOcr::new().detect_text_boxes(&frame, None).unwrap();
    for p in &placed {
        assert!(boxes.iter().any(|b| b.intersects(&p.bounds)), "no box for {:?}: {boxes:?}", p.text);
    }
}

#[test]
fn detect_rectangles_on_bordered_ui() {
    let shapes = [
        Shape::gray(Rect::new(100.0, 100.0, 400.0, 250.0), 0.2, false),
        Shape::gray(Rect::new(700.0, 300.0, 300.0, 300.0), 0.3, true),
    ];
    let (frame, _) = Canvas::retina(1280.0, 800.0).render(&[], &shapes);
    let rects = VisionOcr::new().detect_rectangles(&frame, None, 0.05, 16).unwrap();
    for s in &shapes {
        assert!(rects.iter().any(|(r, _)| iou(r, &s.rect) > 0.8), "{:?} not detected: {rects:?}", s.rect);
    }
    // A NaN minimum size means "no minimum", not "find nothing".
    let any_size = VisionOcr::new().detect_rectangles(&frame, None, f32::NAN, 16).unwrap();
    for s in &shapes {
        assert!(
            any_size.iter().any(|(r, _)| iou(r, &s.rect) > 0.8),
            "{:?} not detected: {any_size:?}",
            s.rect
        );
    }
    let _ = Point::ZERO;
}

#[test]
fn empty_and_tiny_frames() {
    let (frame, _) = Canvas::retina(2.0, 2.0).render(&[], &[]);
    assert!(VisionOcr::new().recognize_uncached(&frame, &OcrOptions::default()).unwrap().lines.is_empty());
    let (frame, _) = Canvas::retina(300.0, 200.0).render(&[], &[]);
    assert!(VisionOcr::new().recognize_full(&frame).unwrap().lines.is_empty());
    // A region outside the frame yields nothing rather than an error.
    let opts = OcrOptions::default().with_region(Rect::new(5000.0, 5000.0, 10.0, 10.0));
    assert!(VisionOcr::new().recognize_uncached(&frame, &opts).unwrap().lines.is_empty());
}

#[test]
fn language_options_apply() {
    let (frame, placed) =
        Canvas::retina(800.0, 300.0).render(&[label("Größe ändern über Straße", 50.0, 100.0, 22.0)], &[]);
    let opts = OcrOptions {
        level: RecognitionLevel::Accurate,
        languages: vec!["de-DE".into(), "en-US".into()],
        language_correction: true,
        custom_words: vec!["Straße".into()],
        ..OcrOptions::default()
    };
    let ocr = VisionOcr::new();
    let r = ocr.recognize_uncached(&frame, &opts).unwrap();
    assert_found(&r, &placed[0]);
    // Reusing the pooled request with different options re-applies them.
    let auto = OcrOptions { auto_detect_language: true, ..OcrOptions::accurate() };
    assert!(ocr.recognize_uncached(&frame, &auto).unwrap().text().contains("ndern"));
    // Vision ignores unknown codes rather than failing, hence `supported_languages`.
    let bad = OcrOptions { languages: vec!["xx-INVALID".into()], ..OcrOptions::accurate() };
    assert!(ocr.recognize_uncached(&frame, &bad).is_ok());
    for level in [RecognitionLevel::Fast, RecognitionLevel::Accurate] {
        let langs = VisionOcr::supported_languages(level).unwrap();
        assert!(langs.iter().any(|l| l == "en-US"), "{level:?}: {langs:?}");
    }
    assert!(VisionOcr::supported_languages(RecognitionLevel::Accurate).unwrap().iter().any(|l| l == "de-DE"));
}
