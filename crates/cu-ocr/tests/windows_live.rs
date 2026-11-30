//! Live `Windows.Media.Ocr` tests on text rendered into memory with GDI (no screen capture, no
//! input, nothing shown on screen). They check that known text is recognised at the right
//! global coordinates, that the cache / search / tracker layers work on top, and measure the
//! cost of a 1080p frame.
//!
//! Ignored by default; run on a Windows machine with `CU_LIVE_TESTS=1 cargo test -p cu-ocr
//! --test windows_live -- --ignored --nocapture`. Tests skip (pass with a note) when no OCR
//! language pack is installed.
#![cfg(windows)]

use std::sync::Arc;
use std::time::Instant;

use cu_core::{Frame, PixelFormat, Rect, TextRecognizer};
use cu_ocr::{FindOptions, OcrOptions, TextTracker, TrackerOptions, VisionOcr, WINDOWS_OCR_CONFIDENCE};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GdiFlush,
    GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor, TextOutW, ANTIALIASED_QUALITY, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DIB_RGB_COLORS, FW_NORMAL, HGDIOBJ,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};

/// Whether live tests may run here, and an OCR language is installed.
fn ready() -> bool {
    if std::env::var("CU_LIVE_TESTS").as_deref() != Ok("1") {
        eprintln!("skipped: set CU_LIVE_TESTS=1");
        return false;
    }
    match VisionOcr::supported_languages(cu_ocr::RecognitionLevel::Fast) {
        Ok(langs) => {
            eprintln!("OCR languages: {langs:?}");
            true
        }
        Err(e) => {
            eprintln!("skipped: {e}");
            false
        }
    }
}

/// Text to draw: its string, top-left and size in points.
struct Label {
    text: &'static str,
    x: f64,
    y: f64,
    size: f64,
}

const fn label(text: &'static str, x: f64, y: f64, size: f64) -> Label {
    Label { text, x, y, size }
}

/// Render `labels` black on white with Segoe UI into a `width_pt` x `height_pt` frame at
/// `scale` pixels per point whose top-left is global point `origin`. Returns the frame and
/// each label's text cell (GDI's advance box) in global points.
fn render(
    width_pt: f64,
    height_pt: f64,
    scale: f64,
    origin: (f64, f64),
    labels: &[Label],
) -> (Frame, Vec<Rect>) {
    let (w, h) = ((width_pt * scale).round() as i32, (height_pt * scale).round() as i32);
    let mut boxes = Vec::new();
    // SAFETY: plain GDI calls on objects created and destroyed here; the DIB's bits are read
    // only after GdiFlush and before the bitmap is deleted.
    let data = unsafe {
        let dc = CreateCompatibleDC(None);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).expect("DIB");
        let pixels = std::slice::from_raw_parts_mut(bits.cast::<u8>(), (w * h * 4) as usize);
        pixels.fill(255);
        let old = SelectObject(dc, HGDIOBJ(dib.0));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0));
        for l in labels {
            let font = CreateFontW(
                -((l.size * scale).round() as i32),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let prev = SelectObject(dc, HGDIOBJ(font.0));
            let text: Vec<u16> = l.text.encode_utf16().collect();
            let (px, py) = ((l.x * scale).round() as i32, (l.y * scale).round() as i32);
            let _ = TextOutW(dc, px, py, &text);
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &text, &mut size);
            boxes.push(Rect::new(
                origin.0 + px as f64 / scale,
                origin.1 + py as f64 / scale,
                size.cx as f64 / scale,
                size.cy as f64 / scale,
            ));
            SelectObject(dc, prev);
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
        let _ = GdiFlush();
        // GDI leaves alpha at 0 (as BitBlt captures do); keep it, the recogniser must cope.
        let data = pixels.to_vec();
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(dc);
        data
    };
    let bounds = Rect::new(origin.0, origin.1, width_pt, height_pt);
    let frame = Frame::new(w as u32, h as u32, w as usize * 4, PixelFormat::Bgra8, bounds, data);
    (frame, boxes)
}

fn labels() -> Vec<Label> {
    vec![
        label("Submit Order", 100.0, 200.0, 16.0),
        label("Cancel", 900.0, 650.0, 14.0),
        label("The quick brown fox jumps", 300.0, 400.0, 24.0),
        label("Settings", 40.0, 30.0, 13.0),
    ]
}

/// Assert that `text` was read as one line whose centre is near `cell`'s.
fn assert_found(r: &cu_ocr::OcrResult, text: &str, cell: Rect) {
    let line = r
        .lines
        .iter()
        .find(|l| l.text == text)
        .unwrap_or_else(|| panic!("{text:?} not recognised; got {:?}", r.text()));
    let (c, e) = (line.bounds.center(), cell.center());
    assert!((c.x - e.x).abs() < 6.0, "{text:?}: x centre {:.1} vs {:.1}", c.x, e.x);
    assert!((c.y - e.y).abs() < cell.height * 0.5, "{text:?}: y centre {:.1} vs {:.1}", c.y, e.y);
    assert!(line.bounds.width > cell.width * 0.7 && line.bounds.width < cell.width * 1.2, "{text:?}");
    assert_eq!(line.confidence, WINDOWS_OCR_CONFIDENCE);
    assert!(line.words.iter().all(|w| w.measured && cell.intersects(&w.bounds)));
}

#[test]
#[ignore = "live: needs Windows OCR; set CU_LIVE_TESTS=1"]
fn recognises_text_at_global_coordinates_and_scales() {
    if !ready() {
        return;
    }
    let ocr = VisionOcr::new();
    for (scale, origin) in [(1.0, (0.0, 0.0)), (1.5, (-1280.0, 200.0)), (2.0, (1920.0, 0.0))] {
        let (frame, cells) = render(1280.0, 800.0, scale, origin, &labels());
        let r = ocr.recognize_uncached(&frame, &OcrOptions::default()).unwrap();
        eprintln!("scale {scale}: {:?}", r.text());
        for (l, cell) in labels().iter().zip(&cells) {
            assert_found(&r, l.text, *cell);
        }
        let order: Vec<_> = r.lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(order, ["Settings", "Submit Order", "The quick brown fox jumps", "Cancel"]);
    }
}

#[test]
#[ignore = "live: needs Windows OCR; set CU_LIVE_TESTS=1"]
fn search_region_and_trait_work_on_top() {
    if !ready() {
        return;
    }
    let (frame, cells) = render(1280.0, 800.0, 1.0, (0.0, 0.0), &labels());
    let ocr = Arc::new(VisionOcr::new());
    let m = ocr.find_text(&frame, "submit ordr", &FindOptions::fuzzy()).unwrap().expect("fuzzy match");
    assert!(cells[0].contains(m.click_point), "{:?} not in {:?}", m.click_point, cells[0]);
    let regions = TextRecognizer::recognize(&*ocr, &frame).unwrap();
    assert_eq!(regions.len(), 4);
    // A region restricts recognition to its pixels.
    let only = ocr.recognize_uncached(
        &frame,
        &OcrOptions::default().with_region(Rect::new(850.0, 600.0, 300.0, 100.0)),
    );
    assert_eq!(only.unwrap().text(), "Cancel");
    // Batched regions, aligned with the input.
    let per = ocr
        .recognize_regions(&frame, &[cells[3].inset(-4.0), cells[1].inset(-4.0)], &OcrOptions::hybrid())
        .unwrap();
    assert_eq!(per.iter().map(|l| l.len()).collect::<Vec<_>>(), [1, 1]);
    assert_eq!(per[1][0].text, "Cancel");
    // Text boxes without reading (recognition-backed on Windows).
    assert_eq!(ocr.detect_text_boxes(&frame, None).unwrap().len(), 4);
    // The tracker: an identical frame costs no recognition.
    let tracker = TextTracker::new(ocr.clone(), TrackerOptions::default());
    let first = tracker.update(&frame).unwrap();
    assert_eq!(first.result.lines.len(), 4);
    let again = tracker.update(&frame).unwrap();
    assert_eq!(again.result.text(), first.result.text());
}

#[test]
#[ignore = "live: needs Windows OCR; set CU_LIVE_TESTS=1"]
fn frames_beyond_max_image_dimension_are_scaled_and_banded() {
    if !ready() {
        return;
    }
    // Taller than any engine limit seen so far (10000 px): banded, with lines near the seams.
    let height = 12_000.0;
    let mut ls = vec![label("Top of the page", 20.0, 10.0, 20.0)];
    let marks = ["Alpha line", "Bravo line", "Charlie line", "Delta line", "Echo line", "Foxtrot line"];
    for (i, t) in marks.iter().enumerate() {
        ls.push(label(t, 40.0, 1_900.0 * (i + 1) as f64, 22.0));
    }
    ls.push(label("Bottom of the page", 20.0, height - 40.0, 20.0));
    let (frame, _) = render(900.0, height, 1.0, (0.0, 0.0), &ls);
    let r = VisionOcr::new().recognize_uncached(&frame, &OcrOptions::default()).unwrap();
    for l in &ls {
        assert_eq!(r.lines.iter().filter(|x| x.text == l.text).count(), 1, "{:?} in {:?}", l.text, r.text());
    }
}

#[test]
#[ignore = "live: needs Windows OCR; set CU_LIVE_TESTS=1"]
fn time_per_1080p_frame() {
    if !ready() {
        return;
    }
    let words = ["File", "Edit", "View", "Window", "Help", "Search settings", "Network", "Display", "Sound"];
    let mut ls = Vec::new();
    for row in 0..24 {
        for col in 0..4 {
            ls.push(label(
                words[(row * 4 + col) % words.len()],
                20.0 + col as f64 * 470.0,
                20.0 + row as f64 * 43.0,
                14.0,
            ));
        }
    }
    let (mut frame, _) = render(1920.0, 1080.0, 1.0, (0.0, 0.0), &ls);
    // Captured frames carry a sequence number, which keys the cache without hashing pixels.
    frame.sequence = 1;
    let ocr = VisionOcr::new();
    let opts = OcrOptions::default();
    let t = Instant::now();
    let first = ocr.recognize_uncached(&frame, &opts).unwrap();
    let first_ms = t.elapsed().as_secs_f64() * 1000.0;
    let n = 5;
    let t = Instant::now();
    for _ in 0..n {
        ocr.recognize_uncached(&frame, &opts).unwrap();
    }
    let ms = t.elapsed().as_secs_f64() * 1000.0 / n as f64;
    ocr.recognize_full(&frame).unwrap();
    let t = Instant::now();
    ocr.recognize_full(&frame).unwrap();
    let hit_ms = t.elapsed().as_secs_f64() * 1000.0;
    // Written to the process's stderr directly, which the test harness does not capture, so
    // the figure shows in CI logs even when the test passes.
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr(),
        "cu-ocr windows: 1920x1080 frame, {} lines: {ms:.1} ms per recognition (first call {first_ms:.1} ms), \
         cache hit {hit_ms:.3} ms",
        first.lines.len()
    );
    assert!(first.lines.len() >= ls.len() / 2, "read only {} lines", first.lines.len());
}
