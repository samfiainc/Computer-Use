//! Live Vision tests for the second-pass features on rendered UI (no screen capture, no
//! permissions): the accuracy corpus, downscaling, the hybrid level, region batching, rotated
//! text, column-aware order, relative lookups and change-driven tracking.
#![cfg(target_os = "macos")]

mod common;

use std::sync::Arc;

use common::corpus::{self, AppLayout};
use common::metrics::{score, Score};
use common::{label, Canvas, Font, Label, Shape};
use cu_core::Rect;
use cu_ocr::{
    ComputeDevice, Direction, FindOptions, OcrOptions, ReadingOrder, RecognitionLevel, TextIndex,
    TextTracker, TrackerOptions, VisionOcr,
};

fn ocr() -> VisionOcr {
    VisionOcr::new().with_cache_capacity(0)
}

fn corpus_score(opts: &OcrOptions) -> Score {
    let ocr = ocr();
    let mut total = Score::default();
    for scene in corpus::latin() {
        let (frame, placed) = scene.render(2.0);
        let r = ocr.recognize_uncached(&frame, opts).unwrap();
        total.add(&score(&placed, &r.lines, |_| true));
    }
    total
}

#[test]
fn corpus_accuracy_floors() {
    // Floors a little under the measured values in BENCHMARKS.md, to catch regressions in
    // the pipeline (coordinate mapping, scaling, merging), not to pin Vision's exact output.
    let fast = corpus_score(&OcrOptions::fast());
    assert!(fast.char_accuracy() > 0.90, "fast: {fast:?}");
    assert!(fast.recall() > 0.93, "fast: {fast:?}");
    assert!(fast.mean_iou() > 0.85, "fast: {fast:?}");
    let accurate = corpus_score(&OcrOptions::accurate());
    assert!(accurate.char_accuracy() > 0.93, "accurate: {accurate:?}");
    assert!(accurate.word_accuracy() > fast.word_accuracy(), "{accurate:?} vs {fast:?}");
    let hybrid = corpus_score(&OcrOptions::hybrid());
    assert!(hybrid.recall() >= accurate.recall(), "{hybrid:?} vs {accurate:?}");
    assert!(hybrid.char_accuracy() >= accurate.char_accuracy(), "{hybrid:?} vs {accurate:?}");
}

#[test]
fn downscaling_keeps_coordinates_and_13pt_text() {
    let (frame, placed) = corpus::app_layout(false).render(2.0);
    let ocr = ocr();
    for (opts, floor) in [
        (OcrOptions::fast().with_max_scale(1.5), 0.93),
        (OcrOptions::accurate().with_max_scale(1.5), 0.97),
        (OcrOptions::accurate().with_max_scale(1.0), 0.95),
    ] {
        let r = ocr.recognize_uncached(&frame, &opts).unwrap();
        let body = score(&placed, &r.lines, |p| p.group == "body");
        assert!(body.char_accuracy() > floor, "{opts:?}: {body:?}");
        // Boxes are still in global points on the original frame.
        assert!(body.mean_iou() > 0.6, "{opts:?}: {body:?}");
        assert_eq!(r.frame_bounds, frame.bounds);
    }
    // A scale at or above the frame's own is a no-op.
    let a = ocr.recognize_uncached(&frame, &OcrOptions::fast()).unwrap();
    let b = ocr.recognize_uncached(&frame, &OcrOptions::fast().with_max_scale(3.0)).unwrap();
    assert_eq!(a.lines, b.lines);
    // Region and scale together.
    let region = Rect::new(232.0, 80.0, 700.0, 200.0);
    let opts = OcrOptions::accurate().with_max_scale(1.0).with_region(region);
    let r = ocr.recognize_uncached(&frame, &opts).unwrap();
    assert!(!r.lines.is_empty() && r.lines.iter().all(|l| l.bounds.intersects(&region)));
}

#[test]
fn accurate_drops_a_sidebar_that_hybrid_recovers() {
    // The first-pass finding, reproduced: a column of one-word 13 pt labels at 24 pt pitch.
    let (frame, placed) = corpus::app_layout(false).render(2.0);
    let ocr = ocr();
    let sidebar = |opts: &OcrOptions| {
        let r = ocr.recognize_uncached(&frame, opts).unwrap();
        (score(&placed, &r.lines, |p| p.group == "sidebar"), r)
    };
    let (fast, _) = sidebar(&OcrOptions::fast());
    let (accurate, _) = sidebar(&OcrOptions::accurate());
    let (hybrid, result) = sidebar(&OcrOptions::hybrid());
    assert!(fast.recall() > 0.95, "{fast:?}");
    assert!(hybrid.recall() > 0.95, "{hybrid:?}");
    // If a future Vision fixes this the hybrid level simply stops mattering; the assertion
    // that matters is that hybrid never does worse than either level.
    assert!(hybrid.recall() >= accurate.recall() && hybrid.recall() >= fast.recall());
    // No line is reported twice.
    for (i, a) in result.lines.iter().enumerate() {
        for b in &result.lines[i + 1..] {
            let overlap = a.bounds.intersection(&b.bounds).map_or(0.0, |r| r.area());
            assert!(overlap < 0.5 * a.bounds.area().min(b.bounds.area()), "{:?} / {:?}", a.text, b.text);
        }
    }
    // The body keeps the accurate level's reading.
    let body = score(&placed, &result.lines, |p| p.group == "body");
    assert!(body.char_accuracy() > 0.97, "{body:?}");
    // The dark 11 pt variant is where the accurate level returns a vertical line of garbage.
    let cfg = AppLayout { dark: true, sidebar_size: 11.0, ..AppLayout::new(true) };
    let (frame, placed) = corpus::app_layout_with(cfg).render(2.0);
    let r = ocr.recognize_uncached(&frame, &OcrOptions::hybrid()).unwrap();
    let s = score(&placed, &r.lines, |p| p.group == "sidebar");
    assert!(s.recall() > 0.9, "{s:?}");
}

#[test]
fn column_aware_order_reads_the_sidebar_before_the_body() {
    let (frame, _) = corpus::app_layout(false).render(2.0);
    let ocr = ocr();
    let columns = ocr.recognize_uncached(&frame, &OcrOptions::fast()).unwrap();
    let texts: Vec<&str> = columns.lines.iter().map(|l| l.text.as_str()).collect();
    let at = |t: &str| texts.iter().position(|x| x.contains(t)).unwrap_or_else(|| panic!("{t}: {texts:?}"));
    // Menu bar, then the whole sidebar, then the content.
    assert!(at("File") < at("General"));
    assert!(at("General") < at("Bluetooth") && at("Bluetooth") < at("Network Preferences"));
    let last_side =
        columns.lines.iter().rposition(|l| l.bounds.right() < 200.0 && l.bounds.y > 30.0).unwrap();
    assert!(last_side < at("Network Preferences"), "{texts:?}");
    // Row order interleaves them.
    let rows = OcrOptions { order: ReadingOrder::Rows, ..OcrOptions::fast() };
    let rows = ocr.recognize_uncached(&frame, &rows).unwrap();
    let texts: Vec<&str> = rows.lines.iter().map(|l| l.text.as_str()).collect();
    let at = |t: &str| texts.iter().position(|x| x.contains(t)).unwrap();
    assert!(at("Network Preferences") < at("Bluetooth"), "{texts:?}");
    assert_eq!(rows.lines.len(), columns.lines.len());
}

#[test]
fn table_rows_stay_together() {
    let scene = corpus::latin().into_iter().find(|s| s.name == "table").unwrap();
    let (frame, placed) = scene.render(2.0);
    let r = ocr().recognize_uncached(&frame, &OcrOptions::fast()).unwrap();
    let text = r.text();
    // The first data row's name and owner come before the second row's name.
    let cells: Vec<&common::Placed> = placed.iter().filter(|p| p.group == "table-cell").collect();
    let (name0, owner0, name1) = (&cells[0].text, &cells[4].text, &cells[5].text);
    let pos = |t: &str| text.find(t).unwrap_or_else(|| panic!("{t:?} not in {text}"));
    assert!(pos(name0) < pos(owner0) && pos(owner0) < pos(name1), "{text}");
}

#[test]
fn regions_batch_matches_separate_calls() {
    let (frame, _) = corpus::app_layout(false).render(2.0);
    let ocr = ocr();
    let regions = [
        Rect::new(232.0, 88.0, 700.0, 60.0),
        Rect::new(0.0, 36.0, 200.0, 120.0),
        Rect::new(5000.0, 0.0, 10.0, 10.0), // outside the frame
        Rect::new(960.0, 300.0, 300.0, 80.0),
    ];
    for opts in [OcrOptions::fast(), OcrOptions::accurate(), OcrOptions::hybrid()] {
        let batch = ocr.recognize_regions(&frame, &regions, &opts).unwrap();
        assert_eq!(batch.len(), regions.len());
        assert!(batch[2].is_empty());
        for (region, lines) in regions.iter().zip(&batch) {
            let alone = ocr.recognize_uncached(&frame, &opts.clone().with_region(*region)).unwrap();
            let texts = |ls: &[cu_ocr::TextLine]| ls.iter().map(|l| l.text.clone()).collect::<Vec<_>>();
            assert_eq!(texts(lines), texts(&alone.lines), "{:?} {region:?}", opts.level);
            for (a, b) in lines.iter().zip(&alone.lines) {
                assert!(
                    a.bounds.center().distance(b.bounds.center()) < 1.5,
                    "{:?} vs {:?}",
                    a.bounds,
                    b.bounds
                );
                assert!(region.inset(-2.0).contains_rect(&a.bounds), "{:?} outside {region:?}", a.bounds);
            }
        }
    }
}

#[test]
fn rotated_text_reports_its_quad() {
    let labels = vec![
        label("Horizontal reference line", 80.0, 60.0, 20.0),
        label("Rotated twenty degrees", 150.0, 150.0, 22.0).rotated(20.0),
        label("Quarterly Revenue", 700.0, 420.0, 22.0).rotated(-90.0),
    ];
    let (frame, placed) = Canvas::retina(900.0, 500.0).render(&labels, &[]);
    let r = ocr().recognize_uncached(&frame, &OcrOptions::accurate()).unwrap();
    let find =
        |t: &str| r.lines.iter().find(|l| l.text == t).unwrap_or_else(|| panic!("{t}: {:?}", r.text()));
    let flat = find("Horizontal reference line");
    assert!(flat.rotated.is_none());
    assert_eq!(flat.angle_degrees(), 0.0);
    assert!(common::iou(&flat.quad().bounding_rect(), &flat.bounds) > 0.999);
    for (text, angle, p) in
        [("Rotated twenty degrees", 20.0, &placed[1]), ("Quarterly Revenue", -90.0, &placed[2])]
    {
        let line = find(text);
        let quad = line.rotated.unwrap_or_else(|| panic!("{text}: no quad"));
        assert!((quad.angle_degrees() - angle).abs() < 4.0, "{text}: {} vs {angle}", quad.angle_degrees());
        // The quad sits on the drawn text and the axis-aligned bounds wrap it.
        let centre = common::iou(&quad.bounding_rect(), &p.bounds);
        assert!(centre > 0.5, "{text}: {quad:?} vs {:?}", p.bounds);
        assert!(line.bounds.inset(-1.0).contains_rect(&quad.bounding_rect()));
        let truth = cu_core::Point::new(
            p.quad.iter().map(|c| c.x).sum::<f64>() / 4.0,
            p.quad.iter().map(|c| c.y).sum::<f64>() / 4.0,
        );
        assert!(quad.center().distance(truth) < 6.0, "{text}: {:?} vs {truth:?}", quad.center());
        assert!(quad.contains(truth));
    }
}

fn form() -> (Vec<Label>, Vec<Shape>) {
    let sys = |t: &str, x: f64, y: f64| label(t, x, y, 13.0).font(Font::System);
    let labels = vec![
        sys("Create Account", 60.0, 30.0).font(Font::Bold),
        sys("Full name", 60.0, 90.0),
        sys("Maria Jensen", 190.0, 90.0),
        sys("Email", 60.0, 130.0),
        sys("Password", 60.0, 170.0),
        sys("Company", 60.0, 230.0),
        sys("Acme Robotics", 60.0, 256.0),
        sys("Sign Up", 520.0, 170.0),
    ];
    let field = |x: f64, y: f64| Shape::gray(Rect::new(x, y, 240.0, 24.0), 0.6, false);
    (labels, vec![field(180.0, 85.0), field(180.0, 125.0), field(180.0, 165.0), field(52.0, 251.0)])
}

#[test]
fn text_anchored_relative_lookups() {
    let (labels, shapes) = form();
    let (frame, placed) = Canvas::retina(640.0, 320.0).render(&labels, &shapes);
    let ocr = VisionOcr::new();
    let opts = FindOptions::default().whole_word();
    // A filled field: the click lands on the value.
    let r = ocr.find_relative(&frame, "Full name", Direction::Right, &opts).unwrap().unwrap();
    assert_eq!(r.neighbor.as_ref().unwrap().text, "Maria Jensen");
    assert!(placed[2].bounds.inset(-2.0).contains(r.click_point), "{:?}", r.click_point);
    // An empty field right of its label: the click lands inside the drawn field.
    let email_field = Rect::new(180.0, 125.0, 240.0, 24.0);
    let r = ocr.find_relative(&frame, "Email", Direction::Right, &opts).unwrap().unwrap();
    assert!(email_field.contains(r.click_point), "{:?} not in {email_field:?}", r.click_point);
    assert!(r.gap.width > 100.0);
    // "Password" has "Sign Up" far to its right: still the empty field, not the button.
    let r = ocr.find_relative(&frame, "Password", Direction::Right, &opts).unwrap().unwrap();
    assert_eq!(r.neighbor.as_ref().unwrap().text, "Sign Up");
    assert!(Rect::new(180.0, 165.0, 240.0, 24.0).contains(r.click_point), "{:?}", r.click_point);
    // A value below its label, and the label above a value.
    let index = TextIndex::new(&ocr.recognize_full(&frame).unwrap());
    // The index alone guesses; with the frame's pixels the guess is snapped into the field.
    let mut r = index.relative("Email", Direction::Right, &opts).unwrap();
    assert!(r.snap_to_edge(&frame) && email_field.contains(r.click_point));
    let r = index.relative("Company", Direction::Below, &opts).unwrap();
    assert_eq!(r.neighbor.as_ref().unwrap().text, "Acme Robotics");
    assert!(placed[6].bounds.inset(-2.0).contains(r.click_point));
    let r = index.relative("Acme Robotics", Direction::Above, &opts).unwrap();
    assert_eq!(r.neighbor.unwrap().text, "Company");
    assert!(ocr.find_relative(&frame, "Phone", Direction::Right, &opts).unwrap().is_none());
    // Hit-testing through the index.
    let li = index.line_at(placed[7].bounds.center()).unwrap();
    assert_eq!(index.lines()[li].text, "Sign Up");
}

#[test]
fn options_for_compute_device_and_revision() {
    let (frame, placed) =
        Canvas::retina(600.0, 200.0).render(&[label("Compute device check", 40.0, 60.0, 20.0)], &[]);
    let ocr = ocr();
    let (revisions, default) = VisionOcr::supported_revisions().unwrap();
    assert!(revisions.contains(&default), "{revisions:?} / {default}");
    for level in [RecognitionLevel::Fast, RecognitionLevel::Accurate] {
        // Every device option works, supported or not (unsupported ones fall back).
        for compute in
            [ComputeDevice::Auto, ComputeDevice::Cpu, ComputeDevice::Gpu, ComputeDevice::NeuralEngine]
        {
            let opts = OcrOptions { level, compute, ..OcrOptions::default() };
            let r = ocr.recognize_uncached(&frame, &opts).unwrap();
            assert_eq!(r.text(), placed[0].text, "{level:?} {compute:?}");
        }
        for &revision in revisions.iter().chain(&[9999]) {
            let opts = OcrOptions { level, revision: Some(revision), ..OcrOptions::default() };
            let r = ocr.recognize_uncached(&frame, &opts).unwrap();
            assert_eq!(r.text(), placed[0].text, "{level:?} rev {revision}");
        }
        let devices = VisionOcr::supported_compute_devices(level).unwrap();
        assert!(devices.iter().all(|(stage, _)| !stage.is_empty()));
    }
    assert!(VisionOcr::has_vision_class("VNRecognizeTextRequest"));
    assert!(!VisionOcr::has_vision_class("VNNoSuchRequestClass"));
}

#[test]
fn tracker_rereads_only_what_changed() {
    let scene = corpus::app_layout(false);
    let canvas = Canvas { background: scene.background, ..Canvas::retina(corpus::WIDTH, corpus::HEIGHT) };
    let render = |edit: &dyn Fn(&mut Vec<Label>)| {
        let mut labels = scene.labels.clone();
        edit(&mut labels);
        canvas.render(&labels, &scene.shapes).0
    };
    let ocr = Arc::new(ocr());
    let tracker = TextTracker::new(ocr.clone(), TrackerOptions::default());
    let sorted = |r: &cu_ocr::OcrResult| {
        let mut t: Vec<String> = r.lines.iter().map(|l| l.text.clone()).collect();
        t.sort();
        t
    };
    let full = |f: &cu_core::Frame| sorted(&ocr.recognize_uncached(f, &OcrOptions::fast()).unwrap());

    // First frame: one full pass, every line new.
    let base = render(&|_| {});
    let first = tracker.update(&base).unwrap();
    assert!(first.stats.full_pass);
    assert_eq!(first.stats.vision_calls, 1);
    assert_eq!(first.diff.added.len(), first.result.lines.len());
    assert_eq!(first.ids.len(), first.result.lines.len());
    assert_eq!(sorted(&first.result), full(&base));

    // The same pixels in a new buffer: no Vision call, same result object, same ids.
    let again = tracker.update(&render(&|_| {})).unwrap();
    assert_eq!(again.stats.vision_calls, 0);
    assert!(Arc::ptr_eq(&again.result, &first.result));
    assert_eq!(again.ids, first.ids);
    assert!(again.diff.is_empty() && again.dirty.is_empty());
    assert_eq!(again.stats.lines_reused, first.ids.len());

    // One sidebar label changes: a small region is re-read, the label keeps its id.
    let edit_side = |l: &mut Vec<Label>| l[10].text = "Extensions".into();
    let old_text = scene.labels[10].text.clone();
    let changed = render(&edit_side);
    let upd = tracker.update(&changed).unwrap();
    assert!(!upd.stats.full_pass);
    assert!(upd.stats.vision_calls >= 1 && upd.stats.vision_calls <= 3, "{:?}", upd.stats);
    assert!(upd.stats.dirty_fraction < 0.02, "{:?}", upd.stats);
    assert!(upd.stats.lines_recognized <= 4, "{:?}", upd.stats);
    assert!(upd.stats.lines_reused >= first.ids.len() - 4, "{:?}", upd.stats);
    assert_eq!(sorted(&upd.result), full(&changed));
    assert_eq!(upd.diff.changed.len(), 1, "{:?}", upd.diff);
    assert_eq!(upd.diff.changed[0].old_text, old_text);
    assert_eq!(upd.line(upd.diff.changed[0].id).unwrap().text, "Extensions");
    assert!(upd.diff.added.is_empty() && upd.diff.removed.is_empty(), "{:?}", upd.diff);
    assert_eq!(upd.ids.len(), first.ids.len());

    // Back to the first state and forth again (a toggle): the second visit to each state
    // comes from the region cache without calling Vision.
    let back = tracker.update(&base).unwrap();
    assert_eq!(sorted(&back.result), full(&base));
    let forth = tracker.update(&changed).unwrap();
    assert_eq!(forth.stats.vision_calls, 0, "{:?}", forth.stats);
    assert!(forth.stats.lines_cached >= 1);
    assert_eq!(sorted(&forth.result), full(&changed));
    let back = tracker.update(&base).unwrap();
    assert_eq!(back.stats.vision_calls, 0, "{:?}", back.stats);
    assert_eq!(sorted(&back.result), full(&base));
    assert_eq!(back.ids, first.ids, "ids survive the round trip");

    // New text in empty space is found and reported as added.
    let with_new = render(&|l| l.push(label("Connection restored", 700.0, 50.0, 13.0)));
    let upd = tracker.update(&with_new).unwrap();
    assert_eq!(sorted(&upd.result), full(&with_new));
    assert_eq!(upd.diff.added.len(), 1, "{:?}", upd.diff);
    assert_eq!(upd.line(upd.diff.added[0]).unwrap().text, "Connection restored");
    // And when it goes away it is reported as removed.
    let upd = tracker.update(&base).unwrap();
    assert_eq!(upd.diff.removed.len(), 1, "{:?}", upd.diff);
    assert_eq!(upd.diff.removed[0].text, "Connection restored");

    // A different screen entirely: full pass.
    let other = corpus::latin().into_iter().find(|s| s.name == "table").unwrap().render(2.0).0;
    let upd = tracker.update(&other).unwrap();
    assert!(upd.stats.full_pass, "{:?}", upd.stats);
    assert_eq!(sorted(&upd.result), full(&other));
    // A different geometry starts over; reset forgets ids' history but never reuses them.
    let small = Canvas::retina(400.0, 100.0).render(&[label("Tiny window", 20.0, 30.0, 18.0)], &[]).0;
    let upd = tracker.update(&small).unwrap();
    assert!(upd.stats.full_pass);
    assert_eq!(upd.result.text(), "Tiny window");
    let max_id = *upd.ids.iter().max().unwrap();
    tracker.reset();
    assert!(tracker.latest().is_none());
    let upd = tracker.update(&small).unwrap();
    assert!(upd.ids.iter().all(|&id| id > max_id));
}

#[test]
fn tracker_with_detection_gate_skips_textless_changes() {
    // A flat rectangle changes colour in an area with no text: with `detect_first` the
    // tracker asks the detector and does not run recognition.
    let labels =
        vec![label("Steady headline text", 60.0, 40.0, 24.0), label("Footer note", 60.0, 520.0, 18.0)];
    let canvas = Canvas::retina(900.0, 600.0);
    let frame = |gray: f64| {
        canvas.render(&labels, &[Shape::gray(Rect::new(400.0, 200.0, 300.0, 200.0), gray, true)]).0
    };
    let ocr = Arc::new(ocr());
    let tracker = TextTracker::new(
        ocr,
        TrackerOptions { detect_first: true, region_cache: 0, ..TrackerOptions::default() },
    );
    let first = tracker.update(&frame(0.5)).unwrap();
    assert_eq!(first.result.lines.len(), 2);
    let upd = tracker.update(&frame(0.7)).unwrap();
    assert!(upd.stats.dirty_fraction > 0.0 && !upd.stats.full_pass);
    assert_eq!(upd.stats.lines_recognized, 0);
    assert_eq!(upd.stats.regions, 0, "{:?}", upd.stats);
    assert_eq!(upd.ids, first.ids);
    assert!(upd.diff.is_empty());
}

#[test]
fn everything_is_safe_from_many_threads() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TextTracker>();
    assert_send_sync::<TextIndex>();
    assert_send_sync::<VisionOcr>();
    let (frame, placed) = corpus::app_layout(true).render(1.0);
    let ocr = Arc::new(VisionOcr::new());
    let tracker = Arc::new(TextTracker::new(ocr.clone(), TrackerOptions::default()));
    let want = score(&placed, &ocr.recognize_uncached(&frame, &OcrOptions::fast()).unwrap().lines, |_| true);
    let regions = [Rect::new(232.0, 88.0, 700.0, 60.0), Rect::new(0.0, 36.0, 200.0, 120.0)];
    // Not the main thread: the test harness runs each test on its own thread, and every
    // worker below is another one.
    std::thread::scope(|s| {
        for t in 0..6 {
            let (ocr, tracker, frame, placed) = (&ocr, &tracker, &frame, &placed);
            s.spawn(move || {
                for _ in 0..2 {
                    match t % 3 {
                        0 => {
                            let upd = tracker.update(frame).unwrap();
                            assert_eq!(upd.ids.len(), upd.result.lines.len());
                            let got = score(placed, &upd.result.lines, |_| true);
                            assert_eq!(got.found, want.found);
                        }
                        1 => {
                            let r = ocr
                                .recognize_uncached(frame, &OcrOptions::hybrid().with_max_scale(1.0))
                                .unwrap();
                            assert!(!r.lines.is_empty());
                            let m =
                                ocr.find_relative(frame, "Cancel", Direction::Right, &FindOptions::default());
                            assert_eq!(m.unwrap().unwrap().neighbor.unwrap().text, "Apply");
                        }
                        _ => {
                            let batch = ocr.recognize_regions(frame, &regions, &OcrOptions::fast()).unwrap();
                            assert!(batch.iter().all(|lines| !lines.is_empty()));
                        }
                    }
                }
            });
        }
    });
}
