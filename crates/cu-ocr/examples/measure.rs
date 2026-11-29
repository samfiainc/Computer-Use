//! Measures Vision OCR latency and accuracy on the rendered corpus and prints Markdown tables
//! (the source of `BENCHMARKS.md`). Everything is rendered in memory; nothing touches the
//! screen and no permissions are needed.
//!
//! Run: `cargo run --release -p cu-ocr --example measure -- [section ...]`
//! Sections: env scale sizes scenes compute knobs revision batch concurrency hybrid detect
//! tracker index nonlatin (default: all).

#[cfg(target_os = "macos")]
#[path = "../tests/common/mod.rs"]
mod common;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("measure: Vision is only available on macOS");
}

#[cfg(target_os = "macos")]
fn main() {
    macos::main();
}

#[cfg(target_os = "macos")]
mod macos {
    use std::hint::black_box;
    use std::time::{Duration, Instant};

    use cu_core::{Frame, Rect};
    use cu_ocr::{
        ComputeDevice, FindOptions, OcrOptions, OcrResult, RecognitionLevel, TextIndex, TextTracker,
        TrackerOptions, VisionOcr,
    };

    use crate::common::corpus::{self, Scene};
    use crate::common::metrics::{score, Score};
    use crate::common::{label, Canvas, Placed};

    fn ms(d: Duration) -> f64 {
        d.as_secs_f64() * 1e3
    }

    /// Median and minimum wall time of `runs` calls (after one warm-up call), in ms.
    ///
    /// The machine these numbers come from is shared with other compile jobs, so the minimum
    /// is the better estimate of what the call costs; the median shows what it cost under load.
    fn time<T>(runs: usize, mut f: impl FnMut() -> T) -> (f64, f64) {
        black_box(f());
        let mut t: Vec<f64> = (0..runs)
            .map(|_| {
                let s = Instant::now();
                black_box(f());
                ms(s.elapsed())
            })
            .collect();
        t.sort_by(f64::total_cmp);
        (t[t.len() / 2], t[0])
    }

    /// CPU time this process has used so far (all threads), in ms. Unlike wall time it does
    /// not grow while the process waits for a core, so it stays meaningful on a busy machine
    /// (it does not include work Vision hands to the GPU or the Neural Engine).
    fn cpu_ms() -> f64 {
        #[repr(C)]
        struct Timespec {
            sec: i64,
            nsec: i64,
        }
        extern "C" {
            fn clock_gettime(clock: i32, ts: *mut Timespec) -> i32;
        }
        const CLOCK_PROCESS_CPUTIME_ID: i32 = 12;
        let mut ts = Timespec { sec: 0, nsec: 0 };
        // SAFETY: a valid out-pointer and a clock id macOS defines.
        unsafe { clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &mut ts) };
        ts.sec as f64 * 1e3 + ts.nsec as f64 / 1e6
    }

    /// Median CPU ms per call over `runs` calls.
    fn cpu_time<T>(runs: usize, mut f: impl FnMut() -> T) -> f64 {
        let mut t: Vec<f64> = (0..runs)
            .map(|_| {
                let s = cpu_ms();
                black_box(f());
                cpu_ms() - s
            })
            .collect();
        t.sort_by(f64::total_cmp);
        t[t.len() / 2]
    }

    fn load() -> String {
        std::process::Command::new("sysctl")
            .args(["-n", "vm.loadavg"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    }

    fn sysctl(key: &str) -> String {
        std::process::Command::new("sysctl")
            .args(["-n", key])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    }

    struct Rendered {
        scene: Scene,
        frame: Frame,
        placed: Vec<Placed>,
    }

    fn render(scenes: Vec<Scene>, scale: f64) -> Vec<Rendered> {
        scenes
            .into_iter()
            .map(|scene| {
                let (frame, placed) = scene.render(scale);
                Rendered { scene, frame, placed }
            })
            .collect()
    }

    fn pct(v: f64) -> String {
        format!("{:.1}", v * 100.0)
    }

    fn fast() -> OcrOptions {
        OcrOptions::fast()
    }

    fn accurate() -> OcrOptions {
        OcrOptions::accurate()
    }

    fn levels() -> [(&'static str, OcrOptions); 3] {
        [("fast", fast()), ("accurate", accurate()), ("hybrid", OcrOptions::hybrid())]
    }

    struct CorpusRun {
        score: Score,
        /// Median over scenes of the per-scene median wall time, ms.
        median: f64,
        /// Median over scenes of the per-scene minimum wall time, ms.
        min: f64,
        /// Median over scenes of the per-scene median CPU time, ms.
        cpu: f64,
    }

    /// Recognise every scene with `opts`: total score and per-frame latency.
    fn run_corpus(ocr: &VisionOcr, scenes: &[Rendered], opts: &OcrOptions, runs: usize) -> CorpusRun {
        let mut score_sum = Score::default();
        let (mut med, mut min, mut cpu) = (Vec::new(), Vec::new(), Vec::new());
        for r in scenes {
            let result = ocr.recognize_uncached(&r.frame, opts).unwrap();
            score_sum.add(&score(&r.placed, &result.lines, |_| true));
            let (m, lo) = time(runs, || ocr.recognize_uncached(&r.frame, opts).unwrap());
            med.push(m);
            min.push(lo);
            cpu.push(cpu_time(runs.min(3), || ocr.recognize_uncached(&r.frame, opts).unwrap()));
        }
        let mid = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        CorpusRun { score: score_sum, median: mid(&mut med), min: mid(&mut min), cpu: mid(&mut cpu) }
    }

    fn env() {
        println!("## Environment\n");
        println!("- Machine: {} ({} cores)", sysctl("machdep.cpu.brand_string"), sysctl("hw.ncpu"));
        println!("- macOS {} ({})", sysctl("kern.osproductversion"), sysctl("kern.osversion"));
        println!("- Load average at start (1/5/15 min): `{}`", load());
        let (revs, default) = VisionOcr::supported_revisions().unwrap();
        println!("- `VNRecognizeTextRequest` revisions: {revs:?}, default {default}");
        for (name, level) in [("fast", RecognitionLevel::Fast), ("accurate", RecognitionLevel::Accurate)] {
            let devices = VisionOcr::supported_compute_devices(level).unwrap();
            println!("- Compute devices, {name}: {devices:?}");
        }
        let probes = [
            "VNRecognizeTextRequest",
            "VNDetectTextRectanglesRequest",
            "VNRecognizeDocumentsRequest",
            "VNRecognizeDocumentElementsRequest",
            "VNDetectDocumentSegmentationRequest",
            "VNRecognizedTextBlockObservation",
            "VNDocumentObservation",
        ];
        let have: Vec<String> = probes
            .iter()
            .map(|p| format!("`{p}`: {}", if VisionOcr::has_vision_class(p) { "yes" } else { "no" }))
            .collect();
        println!("- Objective-C classes present: {}", have.join(", "));
        println!();
    }

    /// Latency and accuracy of each level at each pixel density, over the Latin corpus.
    fn scale(ocr: &VisionOcr, retina: &[Rendered]) {
        println!("## Level x scale (Latin corpus, 9 screens of 1280x800 pt)\n");
        println!("Rendered at 2x (2560x1600 px) and downscaled by `max_scale`; the last rows are text");
        println!("rendered natively at 1x. Latency is per screen: the median over the 9 scenes of each scene's best (and median) of 7 runs.\n");
        println!("| level | px/pt | pixels | best ms | median ms | CPU ms | char acc % | word acc % | labels found % | exact labels % | mean IoU | stray words |");
        println!("|---|---|---|---|---|---|---|---|---|---|---|---|");
        let row = |name: &str, s: f64, scenes: &[Rendered], opts: &OcrOptions| {
            let CorpusRun { score: sc, median: med, min, cpu } = run_corpus(ocr, scenes, opts, 7);
            let px = format!("{}x{}", (corpus::WIDTH * s) as u32, (corpus::HEIGHT * s) as u32);
            println!(
                "| {name} | {s} | {px} | {min:.1} | {med:.1} | {cpu:.0} | {} | {} | {} | {} | {:.3} | {} |",
                pct(sc.char_accuracy()),
                pct(sc.word_accuracy()),
                pct(sc.recall()),
                pct(sc.exact_rate()),
                sc.mean_iou(),
                sc.stray_words
            );
        };
        for (name, base) in levels() {
            for s in [2.0, 1.75, 1.5, 1.25, 1.0, 0.75] {
                let opts = if s < 2.0 { base.clone().with_max_scale(s) } else { base.clone() };
                row(name, s, retina, &opts);
            }
        }
        let native = render(corpus::latin(), 1.0);
        for (name, base) in levels() {
            row(&format!("{name}, native 1x render"), 1.0, &native, &base);
        }
        println!();
    }

    /// Character accuracy by font size for each level and scale: where the knee is.
    fn sizes(ocr: &VisionOcr, retina: &[Rendered]) {
        println!("## Font size x scale (system font, light and dark themes)\n");
        println!("Character accuracy % / labels read exactly %, per font size.\n");
        println!("| level | px/pt | 9 pt | 10 pt | 11 pt | 12 pt | 13 pt |");
        println!("|---|---|---|---|---|---|---|");
        let scenes: Vec<&Rendered> = retina.iter().filter(|r| r.scene.name.starts_with("sizes")).collect();
        for (name, base) in levels() {
            for s in [2.0, 1.75, 1.5, 1.25, 1.0, 0.75] {
                let opts = if s < 2.0 { base.clone().with_max_scale(s) } else { base.clone() };
                let mut cells = Vec::new();
                for g in ["9pt", "10pt", "11pt", "12pt", "13pt"] {
                    let mut sc = Score::default();
                    for r in &scenes {
                        let res = ocr.recognize_uncached(&r.frame, &opts).unwrap();
                        sc.add(&score(&r.placed, &res.lines, |p| p.group == g));
                    }
                    cells.push(format!("{} / {}", pct(sc.char_accuracy()), pct(sc.exact_rate())));
                }
                println!("| {name} | {s} | {} |", cells.join(" | "));
            }
        }
        println!();
    }

    /// Per-scene and per-group accuracy for the configurations worth choosing between.
    fn scenes(ocr: &VisionOcr, retina: &[Rendered]) {
        let configs: Vec<(&str, OcrOptions)> = vec![
            ("fast 2x", fast()),
            ("fast 1.5x", fast().with_max_scale(1.5)),
            ("fast 1x", fast().with_max_scale(1.0)),
            ("accurate 2x", accurate()),
            ("accurate 1.5x", accurate().with_max_scale(1.5)),
            ("accurate 1x", accurate().with_max_scale(1.0)),
            ("hybrid 2x", OcrOptions::hybrid()),
        ];
        println!("## Per scene\n");
        println!("Character accuracy % / labels found % / best ms.\n");
        println!("| scene | labels | {} |", configs.iter().map(|c| c.0).collect::<Vec<_>>().join(" | "));
        println!("|---|---|{}", "---|".repeat(configs.len()));
        let mut results: Vec<Vec<OcrResult>> = Vec::new();
        for r in retina {
            let mut cells = Vec::new();
            let mut row = Vec::new();
            for (_, opts) in &configs {
                let res = ocr.recognize_uncached(&r.frame, opts).unwrap();
                let sc = score(&r.placed, &res.lines, |_| true);
                let (_, med) = time(3, || ocr.recognize_uncached(&r.frame, opts).unwrap());
                cells.push(format!("{} / {} / {med:.0}", pct(sc.char_accuracy()), pct(sc.recall())));
                row.push(res);
            }
            println!("| {} | {} | {} |", r.scene.name, r.placed.len(), cells.join(" | "));
            results.push(row);
        }
        println!("\n## Per content group\n");
        println!("Character accuracy % / labels found %.\n");
        println!("| group | labels | {} |", configs.iter().map(|c| c.0).collect::<Vec<_>>().join(" | "));
        println!("|---|---|{}", "---|".repeat(configs.len()));
        let mut groups: Vec<&str> = Vec::new();
        for r in retina {
            for p in &r.placed {
                if !groups.contains(&p.group) {
                    groups.push(p.group);
                }
            }
        }
        for g in groups {
            let mut cells = Vec::new();
            let mut n = 0;
            for c in 0..configs.len() {
                let mut sc = Score::default();
                for (r, row) in retina.iter().zip(&results) {
                    sc.add(&score(&r.placed, &row[c].lines, |p| p.group == g));
                }
                n = sc.labels;
                cells.push(format!("{} / {}", pct(sc.char_accuracy()), pct(sc.recall())));
            }
            println!("| {g} | {n} | {} |", cells.join(" | "));
        }
        println!();
    }

    fn app_frame() -> (Frame, Vec<Placed>) {
        corpus::app_layout(false).render(2.0)
    }

    fn compute(ocr: &VisionOcr) {
        println!("## Compute device (`setComputeDevice:forComputeStage:`), app-light 2560x1600\n");
        println!("| level | device | supported | best ms | median ms | lines |");
        println!("|---|---|---|---|---|---|");
        let (frame, _) = app_frame();
        for (name, base, level) in
            [("fast", fast(), RecognitionLevel::Fast), ("accurate", accurate(), RecognitionLevel::Accurate)]
        {
            let supported = VisionOcr::supported_compute_devices(level).unwrap();
            for device in
                [ComputeDevice::Auto, ComputeDevice::Cpu, ComputeDevice::Gpu, ComputeDevice::NeuralEngine]
            {
                let ok = device == ComputeDevice::Auto || supported.iter().any(|(_, d)| d.contains(&device));
                let opts = OcrOptions { compute: device, ..base.clone() };
                let n = ocr.recognize_uncached(&frame, &opts).unwrap().lines.len();
                let (med, min) = time(7, || ocr.recognize_uncached(&frame, &opts).unwrap());
                let ok = if ok { "yes" } else { "no (falls back to auto)" };
                println!("| {name} | {device:?} | {ok} | {min:.1} | {med:.1} | {n} |");
            }
        }
        println!();
    }

    fn revision(ocr: &VisionOcr, retina: &[Rendered]) {
        println!("## Request revision (Latin corpus)\n");
        println!("| level | revision | best ms | char acc % | word acc % | labels found % |");
        println!("|---|---|---|---|---|---|");
        let (revs, default) = VisionOcr::supported_revisions().unwrap();
        for (name, base) in [("fast", fast()), ("accurate", accurate())] {
            for &rev in &revs {
                let opts = OcrOptions { revision: Some(rev), ..base.clone() };
                let CorpusRun { score: sc, min: med, .. } = run_corpus(ocr, retina, &opts, 3);
                let tag = if rev == default { " (default)" } else { "" };
                println!(
                    "| {name} | {rev}{tag} | {med:.1} | {} | {} | {} |",
                    pct(sc.char_accuracy()),
                    pct(sc.word_accuracy()),
                    pct(sc.recall())
                );
            }
        }
        println!();
    }

    /// N panels of one frame: separate calls, parallel calls, one batched call.
    fn batch(ocr: &VisionOcr) {
        println!("## Several regions of one frame (app-light 2560x1600, panels of 300x60 pt)\n");
        println!("| level | regions | sequential calls ms | parallel threads ms | one `performRequests` (ROIs) ms | lines seq / batch |");
        println!("|---|---|---|---|---|---|");
        let (frame, _) = app_frame();
        for (name, base) in [("fast", fast()), ("accurate", accurate())] {
            for n in [1usize, 2, 4, 8, 16] {
                let regions: Vec<Rect> = (0..n)
                    .map(|i| {
                        Rect::new(232.0 + (i % 2) as f64 * 320.0, 88.0 + (i / 2) as f64 * 84.0, 300.0, 60.0)
                    })
                    .collect();
                let seq_lines: usize = regions
                    .iter()
                    .map(|r| {
                        ocr.recognize_uncached(&frame, &base.clone().with_region(*r)).unwrap().lines.len()
                    })
                    .sum();
                let (_, seq) = time(5, || {
                    for r in &regions {
                        black_box(ocr.recognize_uncached(&frame, &base.clone().with_region(*r)).unwrap());
                    }
                });
                let (_, par) = time(5, || {
                    std::thread::scope(|s| {
                        for r in &regions {
                            let base = &base;
                            let frame = &frame;
                            s.spawn(move || {
                                black_box(
                                    ocr.recognize_uncached(frame, &base.clone().with_region(*r)).unwrap(),
                                )
                            });
                        }
                    })
                });
                let batch_lines: usize =
                    ocr.recognize_regions(&frame, &regions, &base).unwrap().iter().map(Vec::len).sum();
                let (_, bat) = time(5, || ocr.recognize_regions(&frame, &regions, &base).unwrap());
                println!("| {name} | {n} | {seq:.1} | {par:.1} | {bat:.1} | {seq_lines} / {batch_lines} |");
            }
        }
        println!();
    }

    /// Throughput of full-frame recognition with T threads each recognising the same frame.
    fn concurrency(ocr: &VisionOcr) {
        println!("## Concurrency (app-light 2560x1600, each thread recognises full frames)\n");
        println!("| level | threads | frames/s | mean latency per call ms | speed-up vs 1 thread |");
        println!("|---|---|---|---|---|");
        let (frame, _) = app_frame();
        for (name, base, per_thread) in [("fast", fast(), 6usize), ("accurate", accurate(), 3)] {
            black_box(ocr.recognize_uncached(&frame, &base).unwrap());
            let mut one = 0.0;
            for threads in [1usize, 2, 3, 4, 6, 8, 12, 16] {
                let start = Instant::now();
                let lat: Vec<f64> = std::thread::scope(|s| {
                    let handles: Vec<_> = (0..threads)
                        .map(|_| {
                            let (frame, base) = (&frame, &base);
                            s.spawn(move || {
                                let mut sum = 0.0;
                                for _ in 0..per_thread {
                                    let t = Instant::now();
                                    black_box(ocr.recognize_uncached(frame, base).unwrap());
                                    sum += ms(t.elapsed());
                                }
                                sum / per_thread as f64
                            })
                        })
                        .collect();
                    handles.into_iter().map(|h| h.join().unwrap()).collect()
                });
                let fps = (threads * per_thread) as f64 / start.elapsed().as_secs_f64();
                if threads == 1 {
                    one = fps;
                }
                let mean = lat.iter().sum::<f64>() / lat.len() as f64;
                println!("| {name} | {threads} | {fps:.1} | {mean:.1} | {:.2}x |", fps / one);
            }
        }
        println!();
    }

    /// The first-pass finding: does the accurate level drop sidebar labels the fast one finds?
    fn hybrid(ocr: &VisionOcr, retina: &[Rendered]) {
        println!("## Sidebar labels: fast vs accurate vs hybrid\n");
        println!("Labels found % per group in the app layouts (sidebar = one-word labels at 13 pt, 24 pt pitch).\n");
        println!(
            "| scene | level | px/pt | ms | sidebar | menubar | body | aside | title | button | lines |"
        );
        println!("|---|---|---|---|---|---|---|---|---|---|---|");
        for r in retina.iter().filter(|r| r.scene.name.starts_with("app")) {
            for (name, base) in levels() {
                for s in [2.0, 1.0] {
                    let opts = if s < 2.0 { base.clone().with_max_scale(s) } else { base.clone() };
                    let res = ocr.recognize_uncached(&r.frame, &opts).unwrap();
                    let (_, med) = time(5, || ocr.recognize_uncached(&r.frame, &opts).unwrap());
                    let cells: Vec<String> = ["sidebar", "menubar", "body", "aside", "title", "button"]
                        .iter()
                        .map(|g| pct(score(&r.placed, &res.lines, |p| p.group == *g).recall()))
                        .collect();
                    println!(
                        "| {} | {name} | {s} | {med:.1} | {} | {} |",
                        r.scene.name,
                        cells.join(" | "),
                        res.lines.len()
                    );
                }
            }
        }
        println!("\nWhat makes the accurate level drop the sidebar (sidebar labels found %, 2x and `max_scale` 1.5 / 1.0):\n");
        println!("| variant | accurate 2x | accurate 1.5x | accurate 1x | fast 2x | hybrid 2x |");
        println!("|---|---|---|---|---|---|");
        let base = corpus::AppLayout::new(false);
        let variants: Vec<(&str, corpus::AppLayout)> = vec![
            ("light, filled sidebar, 13 pt at 24 pt pitch, body text (app-light)", base),
            ("... dark theme (app-dark)", corpus::AppLayout { dark: true, ..base }),
            (
                "... no sidebar fill (white behind the labels)",
                corpus::AppLayout { sidebar_fill: false, ..base },
            ),
            ("... no body text right of the sidebar", corpus::AppLayout { body: false, ..base }),
            ("... no fill and no body", corpus::AppLayout { sidebar_fill: false, body: false, ..base }),
            ("... 20 pt pitch", corpus::AppLayout { sidebar_pitch: 20.0, ..base }),
            ("... 32 pt pitch", corpus::AppLayout { sidebar_pitch: 32.0, ..base }),
            ("... 48 pt pitch", corpus::AppLayout { sidebar_pitch: 48.0, ..base }),
            ("... 11 pt labels", corpus::AppLayout { sidebar_size: 11.0, ..base }),
            ("... 16 pt labels", corpus::AppLayout { sidebar_size: 16.0, ..base }),
            ("... two words per label", corpus::AppLayout { two_words: true, ..base }),
            ("dark, no sidebar fill", corpus::AppLayout { dark: true, sidebar_fill: false, ..base }),
            ("dark, 11 pt labels", corpus::AppLayout { dark: true, sidebar_size: 11.0, ..base }),
        ];
        for (name, cfg) in variants {
            let (frame, placed) = corpus::app_layout_with(cfg).render(2.0);
            let cells: Vec<String> = [
                accurate(),
                accurate().with_max_scale(1.5),
                accurate().with_max_scale(1.0),
                fast(),
                OcrOptions::hybrid(),
            ]
            .iter()
            .map(|o| {
                let res = ocr.recognize_uncached(&frame, o).unwrap();
                pct(score(&placed, &res.lines, |p| p.group == "sidebar").recall())
            })
            .collect();
            println!("| {name} | {} |", cells.join(" | "));
        }
        println!(
            "\nSidebar isolated (the sidebar column alone, as a 200 pt wide region) vs in the full frame:\n"
        );
        println!("| scene | level | full frame: sidebar found % | region only: sidebar found % |");
        println!("|---|---|---|---|");
        for r in retina.iter().filter(|r| r.scene.name.starts_with("app")) {
            for (name, base) in levels() {
                let full = ocr.recognize_uncached(&r.frame, &base).unwrap();
                let region = base.clone().with_region(Rect::new(0.0, 28.0, 200.0, corpus::HEIGHT - 28.0));
                let part = ocr.recognize_uncached(&r.frame, &region).unwrap();
                let f = score(&r.placed, &full.lines, |p| p.group == "sidebar").recall();
                let p = score(&r.placed, &part.lines, |p| p.group == "sidebar").recall();
                println!("| {} | {name} | {} | {} |", r.scene.name, pct(f), pct(p));
            }
        }
        println!();
    }

    fn detect(ocr: &VisionOcr, retina: &[Rendered]) {
        println!("## Text detection without recognition (`VNDetectTextRectanglesRequest`)\n");
        println!("| scene | px/pt | detect ms | boxes | labels covered % | fast recognise ms |");
        println!("|---|---|---|---|---|---|");
        for r in
            retina.iter().filter(|r| ["app-light", "table", "code", "sizes-dark"].contains(&r.scene.name))
        {
            for s in [2.0, 1.0] {
                let frame = if s < 2.0 {
                    cu_ocr::downscale(
                        &r.frame,
                        cu_ocr::PixelRect::new(0, 0, r.frame.width, r.frame.height),
                        r.frame.width / 2,
                        r.frame.height / 2,
                    )
                } else {
                    r.frame.clone()
                };
                let boxes = ocr.detect_text_boxes(&frame, None).unwrap();
                let covered = r
                    .placed
                    .iter()
                    .filter(|p| {
                        boxes
                            .iter()
                            .any(|b| b.intersection(&p.ink).is_some_and(|i| i.area() > 0.5 * p.ink.area()))
                    })
                    .count();
                let (_, det) = time(5, || ocr.detect_text_boxes(&frame, None).unwrap());
                let (_, rec) = time(5, || ocr.recognize_uncached(&frame, &fast()).unwrap());
                println!(
                    "| {} | {s} | {det:.1} | {} | {} | {rec:.1} |",
                    r.scene.name,
                    boxes.len(),
                    pct(covered as f64 / r.placed.len() as f64)
                );
            }
        }
        println!();
    }

    /// Steady-state cost of the change-driven tracker on a mostly static screen.
    fn tracker(retina: &[Rendered]) {
        println!("## Change-driven tracking (`TextTracker`), app-light 2560x1600\n");
        println!("| frame | what changed | ms | Vision calls | regions recognised | lines reused | lines re-read | lines only in tracker / only in a full pass |");
        println!("|---|---|---|---|---|---|---|---|");
        let scene = corpus::app_layout(false);
        let canvas = Canvas { background: scene.background, ..Canvas::retina(corpus::WIDTH, corpus::HEIGHT) };
        let base_labels = scene.labels.clone();
        let variant = |edit: &dyn Fn(&mut Vec<crate::common::Label>)| {
            let mut l = base_labels.clone();
            edit(&mut l);
            canvas.render(&l, &scene.shapes).0
        };
        let frames: Vec<(&str, Frame)> = vec![
            ("first frame (everything new)", variant(&|_| {})),
            ("nothing", variant(&|_| {})),
            ("one sidebar label", variant(&|l| l[10].text = "Extensions".into())),
            ("nothing", variant(&|l| l[10].text = "Extensions".into())),
            (
                "one body line",
                variant(&|l| {
                    l[10].text = "Extensions".into();
                    let i = l.iter().position(|x| x.group == "body").unwrap() + 6;
                    l[i].text = "Transfer complete. 3 files copied in 12 s.".into();
                }),
            ),
            (
                "a new line appears in empty space",
                variant(&|l| {
                    l[10].text = "Extensions".into();
                    l.push(label("Connection restored", 700.0, 50.0, 13.0));
                }),
            ),
            (
                "clock tick (5 px wide change in the menu bar)",
                variant(&|l| {
                    l[10].text = "Extensions".into();
                    l.push(label("Connection restored", 700.0, 50.0, 13.0));
                    l.push(label("15:09", 1200.0, 6.0, 13.0));
                }),
            ),
        ];
        let _ = retina;
        for (lname, opts) in [("fast", fast()), ("accurate", accurate())] {
            let ocr = std::sync::Arc::new(VisionOcr::with_options(opts.clone()).with_cache_capacity(0));
            let tracker = TextTracker::new(ocr.clone(), TrackerOptions::default());
            for (what, frame) in &frames {
                let start = Instant::now();
                let update = tracker.update(frame).unwrap();
                let elapsed = ms(start.elapsed());
                let full = ocr.recognize_uncached(frame, &opts).unwrap();
                let texts = |r: &OcrResult| r.lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>();
                let (a, b) = (texts(&update.result), texts(&full));
                let only_tracker = a.iter().filter(|t| !b.contains(t)).count();
                let only_full = b.iter().filter(|t| !a.contains(t)).count();
                let st = update.stats;
                println!(
                    "| {lname} | {what} | {elapsed:.2} | {} | {} | {} | {} | {} |",
                    st.vision_calls,
                    st.regions,
                    st.lines_reused,
                    st.lines_recognized,
                    format_args!("{only_tracker} / {only_full}")
                );
            }
        }
        println!();
    }

    fn index(retina: &[Rendered]) {
        println!("## Many queries on one frame (`TextIndex`), app-light\n");
        let ocr = VisionOcr::new();
        let r = retina.iter().find(|r| r.scene.name == "app-light").unwrap();
        let result = ocr.recognize_full(&r.frame).unwrap();
        let queries: Vec<&str> = vec![
            "Network",
            "Apply",
            "Cancel",
            "Bluetooth",
            "Passwords",
            "Storage almost full",
            "Export as PDF",
            "Battery",
            "Nonexistent label",
            "Keyboard Shortcuts",
            "Sharing",
            "Updates",
            "Wallet",
            "Help",
            "Move to Trash",
            "Sign in",
            "Trackpad",
            "Privacy",
            "Zoom to fit",
            "Print",
        ];
        let (_, build) = time(50, || TextIndex::new(&result));
        let idx = TextIndex::new(&result);
        println!(
            "{} lines, {} queries. Index build: {:.1} us.\n",
            result.lines.len(),
            queries.len(),
            build * 1e3
        );
        println!("| mode | `OcrResult::find` per query us | `TextIndex::find` per query us | same answers |");
        println!("|---|---|---|---|");
        for (name, opts) in [
            ("exact", FindOptions::exact()),
            ("case-insensitive", FindOptions::default()),
            ("fuzzy", FindOptions::fuzzy()),
        ] {
            let n = queries.len() as f64;
            let (_, scan) = time(200, || queries.iter().filter(|q| result.find(q, &opts).is_some()).count());
            let (_, indexed) = time(200, || queries.iter().filter(|q| idx.find(q, &opts).is_some()).count());
            let same = queries.iter().all(|q| result.find(q, &opts) == idx.find(q, &opts));
            println!(
                "| {name} | {:.2} | {:.2} | {} |",
                scan * 1e3 / n,
                indexed * 1e3 / n,
                if same { "yes" } else { "NO" }
            );
        }
        println!();
    }

    fn nonlatin(ocr: &VisionOcr) {
        println!("## Non-Latin scripts (accurate level, 11/13/16 pt)\n");
        println!("| script | languages | px/pt | ms | char acc % | lines exact % |");
        println!("|---|---|---|---|---|---|");
        for r in render(corpus::non_latin(), 2.0) {
            let langs: Vec<String> = r.scene.languages.iter().map(|s| s.to_string()).collect();
            let configs: Vec<(String, OcrOptions)> = vec![
                (langs.join(", "), OcrOptions { languages: langs.clone(), ..accurate() }),
                ("(default)".into(), accurate()),
                ("auto-detect".into(), OcrOptions { auto_detect_language: true, ..accurate() }),
                ("fast level, default".into(), fast()),
            ];
            for (lname, base) in configs {
                for s in [2.0, 1.0] {
                    let opts = if s < 2.0 { base.clone().with_max_scale(s) } else { base.clone() };
                    let res = ocr.recognize_uncached(&r.frame, &opts).unwrap();
                    let sc = score(&r.placed, &res.lines, |_| true);
                    let (_, med) = time(3, || ocr.recognize_uncached(&r.frame, &opts).unwrap());
                    println!(
                        "| {} | {lname} | {s} | {med:.0} | {} | {} |",
                        r.scene.name,
                        pct(sc.char_accuracy()),
                        pct(sc.exact_rate())
                    );
                }
            }
        }
        println!();
    }

    /// The other request options, one at a time against each level's default.
    fn knobs(ocr: &VisionOcr, retina: &[Rendered]) {
        println!("## Other request options (app-light and table, 2560x1600)\n");
        println!("| level | option | best ms | CPU ms | char acc % | labels found % |");
        println!("|---|---|---|---|---|---|");
        let scenes: Vec<&Rendered> =
            retina.iter().filter(|r| ["app-light", "table"].contains(&r.scene.name)).collect();
        for (name, base) in [("fast", fast()), ("accurate", accurate())] {
            let variants: Vec<(&str, OcrOptions)> = vec![
                ("defaults", base.clone()),
                ("word_boxes: false", OcrOptions { word_boxes: false, ..base.clone() }),
                ("language_correction: true", OcrOptions { language_correction: true, ..base.clone() }),
                ("auto_detect_language: true", OcrOptions { auto_detect_language: true, ..base.clone() }),
                ("candidates: 5", OcrOptions { candidates: 5, ..base.clone() }),
                ("revision: 1", OcrOptions { revision: Some(1), ..base.clone() }),
                ("revision: 2", OcrOptions { revision: Some(2), ..base.clone() }),
                ("min_text_height: 6 pt", OcrOptions { min_text_height: Some(6.0), ..base.clone() }),
                ("min_text_height: 9 pt", OcrOptions { min_text_height: Some(9.0), ..base.clone() }),
                ("min_text_height: 12 pt", OcrOptions { min_text_height: Some(12.0), ..base.clone() }),
                (
                    "tiling: 2 bands",
                    OcrOptions {
                        tiling: Some(cu_ocr::Tiling { max_band_px: 848, overlap_px: 96 }),
                        ..base.clone()
                    },
                ),
                (
                    "tiling: 3 bands",
                    OcrOptions {
                        tiling: Some(cu_ocr::Tiling { max_band_px: 600, overlap_px: 96 }),
                        ..base.clone()
                    },
                ),
                (
                    "tiling: 4 bands",
                    OcrOptions {
                        tiling: Some(cu_ocr::Tiling { max_band_px: 472, overlap_px: 96 }),
                        ..base.clone()
                    },
                ),
                ("hybrid", OcrOptions { hybrid: true, ..base.clone() }),
            ];
            for (vname, opts) in variants {
                let (mut best, mut cpu, mut sc) = (0.0, 0.0, Score::default());
                for r in &scenes {
                    let res = ocr.recognize_uncached(&r.frame, &opts).unwrap();
                    sc.add(&score(&r.placed, &res.lines, |_| true));
                    best += time(7, || ocr.recognize_uncached(&r.frame, &opts).unwrap()).1;
                    cpu += cpu_time(3, || ocr.recognize_uncached(&r.frame, &opts).unwrap());
                }
                let n = scenes.len() as f64;
                println!(
                    "| {name} | {vname} | {:.1} | {:.0} | {} | {} |",
                    best / n,
                    cpu / n,
                    pct(sc.char_accuracy()),
                    pct(sc.recall())
                );
            }
        }
        println!();
    }

    /// Dump what each level returns in the sidebar column (debugging aid).
    fn probe(ocr: &VisionOcr) {
        for (name, cfg) in [
            ("light", corpus::AppLayout::new(false)),
            (
                "dark 11pt",
                corpus::AppLayout { dark: true, sidebar_size: 11.0, ..corpus::AppLayout::new(false) },
            ),
        ] {
            let (frame, _) = corpus::app_layout_with(cfg).render(2.0);
            for (lname, opts) in [("accurate", accurate()), ("fast", fast())] {
                let res = ocr.recognize_uncached(&frame, &OcrOptions { candidates: 2, ..opts }).unwrap();
                println!("--- {name} / {lname}: lines with x < 200");
                for l in res
                    .lines
                    .iter()
                    .filter(|l| l.bounds.height > 30.0 || (l.bounds.x < 200.0 && lname == "accurate"))
                    .take(12)
                {
                    let b = l.bounds;
                    println!(
                        "  {:?} conf {:.2} box ({:.0},{:.0} {:.0}x{:.0}) angle {:.0} words {}",
                        l.text,
                        l.confidence,
                        b.x,
                        b.y,
                        b.width,
                        b.height,
                        l.angle_degrees(),
                        l.words.len()
                    );
                }
            }
        }
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let want = |s: &str| args.is_empty() || args.iter().any(|a| a == s || a == "all");
        let ocr = VisionOcr::new().with_cache_capacity(0);
        let retina = render(corpus::latin(), 2.0);
        if args.iter().any(|a| a == "probe") {
            return probe(&ocr);
        }
        if want("env") {
            env();
        }
        if want("scale") {
            scale(&ocr, &retina);
        }
        if want("sizes") {
            sizes(&ocr, &retina);
        }
        if want("scenes") {
            scenes(&ocr, &retina);
        }
        if want("compute") {
            compute(&ocr);
        }
        if want("knobs") {
            knobs(&ocr, &retina);
        }
        if want("revision") {
            revision(&ocr, &retina);
        }
        if want("batch") {
            batch(&ocr);
        }
        if want("concurrency") {
            concurrency(&ocr);
        }
        if want("hybrid") {
            hybrid(&ocr, &retina);
        }
        if want("detect") {
            detect(&ocr, &retina);
        }
        if want("tracker") {
            tracker(&retina);
        }
        if want("index") {
            index(&retina);
        }
        if want("nonlatin") {
            nonlatin(&ocr);
        }
        println!("Load average at end: `{}`", load());
    }
}
