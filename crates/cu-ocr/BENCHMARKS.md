# cu-ocr benchmarks

Measured latency and accuracy of every recognition option the crate exposes, on rendered UI
text with ground truth. Everything here is reproducible:

```sh
cargo run --release -p cu-ocr --example measure            # all tables below (about 15 min)
cargo run --release -p cu-ocr --example measure -- scale   # one section; see the example's header
cargo bench -p cu-ocr --bench ocr                          # the criterion table at the end
```

Nothing touches the screen: the corpus is drawn into memory with CoreText
(`tests/common/corpus.rs`), so no permission is needed and the pixels are identical on every run.

## Environment

- Machine: Apple M5 Pro (15 cores)
- macOS 26.6 (25G72)
- `VNRecognizeTextRequest` revisions: [1, 2, 3], default 3
- Compute devices, fast: [("VNComputeStageMain", [Cpu])]
- Compute devices, accurate: [("VNComputeStageMain", [NeuralEngine, Gpu, Cpu])]
- Objective-C classes present: `VNRecognizeTextRequest`: yes, `VNDetectTextRectanglesRequest`: yes, `VNRecognizeDocumentsRequest`: yes, `VNRecognizeDocumentElementsRequest`: yes, `VNDetectDocumentSegmentationRequest`: yes, `VNRecognizedTextBlockObservation`: yes, `VNDocumentObservation`: yes
- **Load.** The machine was shared with other agents compiling and testing throughout. Load
  average (1/5/15 min) was `8.12 15.21 40.73` when the first table started and, at the end of
  each run of the measure tool: `9.69 11.59 28.67`, `9.53 9.99 22.60`, `6.98 9.72 19.64`, `9.13 9.35 17.22`, `12.93 9.99 13.24`. On 15 cores that is a busy but not saturated
  machine. Because of it, every latency below is the **best** of several runs unless it says
  median; the first table also gives the median and the process CPU time, which does not grow
  while a call waits for a core. Earlier runs at load averages of 50 to 400 gave latencies two
  to ten times higher and are not reported. Accuracy figures do not depend on load.
- **Objective-C equivalents of the Swift-only Vision API.** The runtime has
  `VNRecognizeDocumentsRequest`, `VNRecognizeDocumentElementsRequest` and
  `VNDocumentObservation` classes, but none of them is declared in the public Vision headers
  (they back the Swift `RecognizeDocumentsRequest`). They are private API, so the crate does
  not call them; `VisionOcr::has_vision_class` only reports their presence.

## Corpus and metrics

Nine Latin-script screens of 1280x800 pt (954 labels), rendered at 2x unless noted:

| scene | content |
|---|---|
| `sizes-light`, `sizes-dark` | system font at 9, 10, 11, 12 and 13 pt, 21 phrases per size, dark-on-white and light-on-dark |
| `low-contrast` | secondary, tertiary and disabled greys on white, light grey, near-black and dark grey panels, 11 and 13 pt |
| `buttons` | white or black bold captions on blue, red, green, orange, yellow and grey filled buttons, plus tinted link text, on both themes |
| `code` | Menlo 11 pt on a light editor and 12 pt on a dark one: Rust, Python, SQL, shell, JS, C++, CSS, HTML lines |
| `identifiers` | 36 tokens such as `kCGImageAlphaPremultipliedFirst`, `0x7ffee4b2a1c0`, `$1,234.56`, `Il1\|O0o`, in the system font (12 pt) and Menlo (11 pt) |
| `table` | a dense file list: 11 pt, 17 pt row pitch, five columns, zebra rows |
| `app-light`, `app-dark` | a window: menu bar, a sidebar of one-word 13 pt labels at 24 pt pitch, a 22 pt title, 13 pt body lines, 11 pt grey asides, two buttons |

plus four non-Latin screens (Cyrillic, Chinese, Japanese, Korean at 11, 13 and 16 pt).

For every label the harness knows the text, the typographic box and the tight ink box. A
recognised *word* is assigned to the label whose box contains its centre, the words of a label
are joined left to right, and that reading is compared with the truth:

- **char acc**: 1 − (edit distance / label length), summed over labels. A label that was not
  found counts as entirely wrong.
- **word acc**: share of ground-truth words read back exactly.
- **labels found**: share of labels with at least one recognised word on them (detection recall).
- **exact labels**: share of labels read back character for character.
- **mean IoU**: intersection over union of the recognised words' box and the label's ink box,
  over found labels.
- **stray words**: recognised words that landed on no label.

## Summary

Per 2560x1600 frame (the median scene of the corpus):

| configuration | best ms | char acc % | labels found % | use it for |
|---|---|---|---|---|
| fast, native pixels (the default) | 46 | 95.0 | 96.8 | finding and clicking labels; everything interactive |
| accurate, native pixels | 232 | 97.2 | 93.7 | reading code, identifiers, low-contrast and coloured text — but see the sidebar finding |
| hybrid (`OcrOptions::hybrid()`) | 286 | 99.5 | 100.0 | reading a whole screen once, correctly |
| `TextTracker`, unchanged frame | 0.5 to 2 | as its level | as its level | every frame after the first |
| `TextTracker`, one label changed (fast) | 5 to 20 | as its level | as its level | every frame after the first |

What the measurements say, in order of consequence:

1. **Steady state is a millisecond, not 46 or 232.** `TextTracker` hashes the frame in tiles
   and calls Vision only for tiles that changed: an unchanged 2560x1600 frame costs only the
   hash (0.5 to 2 ms; 63 ns when the frame carries the same `sequence`), and a changed label
   costs one small region. See [Change-driven tracking](#change-driven-tracking).
2. **Downscaling buys almost nothing.** Vision resamples its input internally: the fast level
   takes 46 ms at 2560x1600 and 44 ms at 1280x800, the accurate level 232 ms and 231 ms. The
   fast level loses accuracy quickly below 1.75 px/pt (9 and 10 pt text first), the accurate
   level holds until about 1.25 px/pt. So `max_scale` stays `None` by default; it is worth
   setting (to 1.25, accurate or hybrid only) only to save memory. See
   [Level x scale](#level-x-scale) and [Font size x scale](#font-size-x-scale).
3. **The accurate level loses columns of short labels.** It reads a sidebar of one-word
   labels, or the narrow columns of a table, as a single line of *vertical* text and returns
   nothing (or one rotated line of garbage) for it: 56% of sidebar labels and 83% of table
   cells found, against 100% for the fast level. `hybrid` fixes it — 100% of labels found over
   the whole corpus — for 23% more time than accurate alone. See
   [The sidebar finding](#the-sidebar-finding).
4. **The fast level is not uniformly worse.** It is as good as the accurate level on 11 to
   13 pt dark-on-light and light-on-dark UI text (99.9 to 100% characters) and finds table
   cells and sidebar labels the accurate level drops, with tighter boxes (IoU 0.94 against
   0.70). It is clearly worse on code and identifiers (87 to 94%), on white-on-orange and
   grey-on-grey text, and it cannot read non-Latin scripts at all.
5. **Vision does not scale with parallel requests.** Two concurrent fast requests give about
   1.2 to 1.3 times the throughput of one and more give nothing; concurrent accurate requests
   give 1.0 times. Batching regions into one `performRequests:` and pinning a compute
   device change nothing either. The crate therefore gates concurrency (two fast, one
   accurate) instead of oversubscribing. See [Concurrency](#concurrency).
6. **A text-detection-first pipeline is not worth it on this OS.**
   `VNDetectTextRectanglesRequest` costs a third of a fast recognition pass at 2x and finds
   almost nothing at 1x; comparing pixels costs half a millisecond and is exact. See
   [Text detection first](#text-detection-first).

## Level x scale

Latin corpus. Frames are rendered at 2x (2560x1600 px) and downscaled by
`OcrOptions::max_scale` (vImage Lanczos; 2:1 is a box average); the last three rows are text
rendered natively at 1x instead. Latency is per screen: the median over the 9 scenes of each
scene's best (and median) of 7 runs; CPU is process CPU time per call.

| level | px/pt | pixels | best ms | median ms | CPU ms | char acc % | word acc % | labels found % | exact labels % | mean IoU | stray words |
|---|---|---|---|---|---|---|---|---|---|---|---|
| fast | 2 | 2560x1600 | 46.4 | 49.6 | 47 | 95.0 | 87.9 | 96.8 | 80.5 | 0.939 | 0 |
| fast | 1.75 | 2240x1400 | 57.6 | 63.4 | 57 | 96.4 | 88.5 | 98.5 | 78.4 | 0.930 | 1 |
| fast | 1.5 | 1920x1200 | 47.8 | 49.7 | 50 | 94.7 | 84.3 | 97.0 | 70.5 | 0.929 | 1 |
| fast | 1.25 | 1600x1000 | 48.7 | 52.4 | 52 | 90.7 | 75.9 | 94.8 | 52.9 | 0.921 | 4 |
| fast | 1 | 1280x800 | 43.7 | 45.7 | 47 | 71.6 | 48.9 | 78.7 | 21.4 | 0.907 | 0 |
| fast | 0.75 | 960x600 | 33.7 | 34.6 | 34 | 24.6 | 2.4 | 42.7 | 1.3 | 0.810 | 5 |
| accurate | 2 | 2560x1600 | 231.9 | 235.7 | 396 | 97.2 | 94.5 | 93.7 | 88.8 | 0.701 | 0 |
| accurate | 1.75 | 2240x1400 | 237.0 | 244.1 | 402 | 97.1 | 94.2 | 93.6 | 88.4 | 0.683 | 0 |
| accurate | 1.5 | 1920x1200 | 275.2 | 286.2 | 449 | 97.0 | 94.0 | 93.6 | 87.2 | 0.681 | 0 |
| accurate | 1.25 | 1600x1000 | 257.3 | 259.9 | 425 | 96.6 | 93.6 | 92.8 | 86.6 | 0.693 | 0 |
| accurate | 1 | 1280x800 | 231.0 | 234.6 | 358 | 93.8 | 91.0 | 87.9 | 79.8 | 0.692 | 1 |
| accurate | 0.75 | 960x600 | 222.9 | 225.3 | 414 | 96.2 | 90.0 | 96.1 | 81.6 | 0.610 | 5 |
| hybrid | 2 | 2560x1600 | 286.2 | 296.8 | 469 | 99.5 | 97.2 | 100.0 | 94.7 | 0.716 | 0 |
| hybrid | 1.75 | 2240x1400 | 295.4 | 300.0 | 442 | 99.5 | 97.2 | 100.0 | 94.5 | 0.699 | 1 |
| hybrid | 1.5 | 1920x1200 | 259.3 | 262.4 | 420 | 99.3 | 96.7 | 100.0 | 93.2 | 0.697 | 0 |
| hybrid | 1.25 | 1600x1000 | 259.1 | 264.8 | 431 | 99.4 | 96.6 | 100.0 | 92.8 | 0.708 | 0 |
| hybrid | 1 | 1280x800 | 244.5 | 250.4 | 363 | 97.7 | 93.8 | 98.1 | 85.3 | 0.716 | 1 |
| hybrid | 0.75 | 960x600 | 230.3 | 234.2 | 418 | 96.9 | 90.1 | 98.7 | 81.9 | 0.616 | 5 |
| fast, native 1x render | 1 | 1280x800 | 42.0 | 43.8 | 43 | 72.3 | 48.4 | 79.3 | 21.8 | 0.900 | 10 |
| accurate, native 1x render | 1 | 1280x800 | 215.3 | 222.7 | 341 | 94.5 | 91.1 | 89.9 | 81.6 | 0.690 | 1 |
| hybrid, native 1x render | 1 | 1280x800 | 271.9 | 291.2 | 406 | 98.0 | 93.8 | 98.4 | 86.4 | 0.711 | 1 |

Reading it: latency is flat in the pixel count for both levels (within the noise of a shared
machine), so there is no knee to exploit for speed. Accuracy has one: the fast level is at its
best at 1.75 to 2 px/pt and falls off below 1.5; the accurate and hybrid levels are flat down
to 1.25 px/pt. Hybrid costs the sum of the two levels, not the maximum, because Vision runs
them one after the other even when they are issued in parallel.

## Font size x scale

The two `sizes-*` scenes (system font, light and dark). Character accuracy % / labels read
exactly %.

| level | px/pt | 9 pt | 10 pt | 11 pt | 12 pt | 13 pt |
|---|---|---|---|---|---|---|
| fast | 2 | 98.5 / 78.6 | 99.3 / 88.1 | 99.9 / 97.6 | 99.9 / 97.6 | 100.0 / 100.0 |
| fast | 1.75 | 99.2 / 90.5 | 99.3 / 88.1 | 99.7 / 92.9 | 99.3 / 90.5 | 99.5 / 95.2 |
| fast | 1.5 | 95.1 / 61.9 | 93.6 / 35.7 | 99.8 / 95.2 | 99.3 / 90.5 | 99.3 / 95.2 |
| fast | 1.25 | 53.6 / 2.4 | 87.8 / 40.5 | 97.5 / 54.8 | 97.1 / 64.3 | 97.9 / 73.8 |
| fast | 1 | 29.0 / 0.0 | 28.2 / 0.0 | 71.8 / 7.1 | 90.8 / 40.5 | 89.1 / 57.1 |
| fast | 0.75 | 0.7 / 0.0 | 5.9 / 0.0 | 8.1 / 0.0 | 24.5 / 0.0 | 39.3 / 0.0 |
| accurate | 2 | 100.0 / 100.0 | 99.9 / 97.6 | 99.9 / 97.6 | 100.0 / 100.0 | 100.0 / 100.0 |
| accurate | 1.75 | 100.0 / 100.0 | 99.9 / 97.6 | 99.8 / 97.6 | 100.0 / 100.0 | 100.0 / 100.0 |
| accurate | 1.5 | 100.0 / 100.0 | 99.8 / 95.2 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| accurate | 1.25 | 99.9 / 97.6 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| accurate | 1 | 83.5 / 73.8 | 99.7 / 92.9 | 100.0 / 100.0 | 99.9 / 97.6 | 100.0 / 100.0 |
| accurate | 0.75 | 99.2 / 83.3 | 87.8 / 66.7 | 89.8 / 76.2 | 99.1 / 92.9 | 100.0 / 100.0 |
| hybrid | 2 | 100.0 / 100.0 | 99.9 / 97.6 | 99.9 / 97.6 | 100.0 / 100.0 | 100.0 / 100.0 |
| hybrid | 1.75 | 100.0 / 100.0 | 99.9 / 97.6 | 99.8 / 97.6 | 100.0 / 100.0 | 100.0 / 100.0 |
| hybrid | 1.5 | 100.0 / 100.0 | 99.8 / 95.2 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| hybrid | 1.25 | 99.9 / 97.6 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| hybrid | 1 | 89.9 / 73.8 | 99.7 / 92.9 | 100.0 / 100.0 | 99.9 / 97.6 | 100.0 / 100.0 |
| hybrid | 0.75 | 99.2 / 83.3 | 88.4 / 66.7 | 90.2 / 76.2 | 99.1 / 92.9 | 100.0 / 100.0 |

The knee for typical 11 to 13 pt UI text: the fast level needs at least 1.5 px/pt (and 1.75
for 9 to 10 pt); the accurate level reads 10 to 13 pt at 1.0 px/pt and 9 pt at 1.25. A 1x
display is therefore fine for the accurate level and marginal for the fast one — on a 1x
frame prefer accurate or hybrid for text under 12 pt.

## Per scene

Character accuracy % / labels found % / best ms, at 2560x1600 and with `max_scale` 1.5 and 1.0.

| scene | labels | fast 2x | fast 1.5x | fast 1x | accurate 2x | accurate 1.5x | accurate 1x | hybrid 2x |
|---|---|---|---|---|---|---|---|---|
| sizes-light | 105 | 99.5 / 100.0 / 46 | 98.1 / 99.0 / 44 | 51.7 / 60.0 / 33 | 99.9 / 100.0 / 207 | 100.0 / 100.0 / 203 | 98.6 / 99.0 / 200 | 99.9 / 100.0 / 253 |
| sizes-dark | 105 | 99.5 / 100.0 / 47 | 96.7 / 100.0 / 47 | 71.1 / 90.5 / 47 | 100.0 / 100.0 / 217 | 100.0 / 100.0 / 213 | 94.3 / 96.2 / 214 | 100.0 / 100.0 / 252 |
| low-contrast | 108 | 80.7 / 81.5 / 43 | 96.5 / 97.2 / 45 | 62.5 / 68.5 / 38 | 99.9 / 100.0 / 226 | 99.8 / 100.0 / 228 | 99.5 / 100.0 / 218 | 99.9 / 100.0 / 258 |
| buttons | 132 | 95.5 / 93.2 / 32 | 87.0 / 81.8 / 30 | 70.3 / 67.4 / 26 | 100.0 / 100.0 / 157 | 99.8 / 100.0 / 157 | 99.7 / 100.0 / 153 | 100.0 / 100.0 / 184 |
| code | 88 | 87.5 / 100.0 / 60 | 82.5 / 100.0 / 61 | 63.3 / 96.6 / 54 | 97.5 / 100.0 / 300 | 96.4 / 98.9 / 312 | 96.4 / 97.7 / 289 | 97.5 / 100.0 / 354 |
| identifiers | 72 | 91.8 / 97.2 / 28 | 89.7 / 97.2 / 28 | 76.7 / 93.1 / 24 | 98.4 / 100.0 / 129 | 98.2 / 100.0 / 129 | 97.1 / 100.0 / 119 | 98.4 / 100.0 / 154 |
| table | 225 | 99.2 / 100.0 / 51 | 96.8 / 100.0 / 49 | 69.7 / 77.3 / 43 | 89.3 / 83.1 / 247 | 89.1 / 83.1 / 243 | 72.0 / 64.4 / 205 | 99.6 / 100.0 / 295 |
| app-light | 102 | 99.8 / 99.0 / 62 | 99.6 / 99.0 / 61 | 87.0 / 83.3 / 55 | 93.3 / 73.5 / 261 | 93.1 / 72.5 / 254 | 92.6 / 69.6 / 267 | 100.0 / 100.0 / 318 |
| app-dark | 102 | 99.6 / 99.0 / 62 | 99.6 / 100.0 / 61 | 86.0 / 84.3 / 60 | 100.0 / 100.0 / 295 | 100.0 / 100.0 / 292 | 98.3 / 92.2 / 285 | 100.0 / 100.0 / 370 |

## Per content group

Character accuracy % / labels found %.

| group | labels | fast 2x | fast 1.5x | fast 1x | accurate 2x | accurate 1.5x | accurate 1x | hybrid 2x |
|---|---|---|---|---|---|---|---|---|
| 9pt | 42 | 98.5 / 100.0 | 95.1 / 97.6 | 29.0 / 57.1 | 100.0 / 100.0 | 100.0 / 100.0 | 83.5 / 88.1 | 100.0 / 100.0 |
| 10pt | 42 | 99.3 / 100.0 | 93.6 / 100.0 | 28.2 / 45.2 | 99.9 / 100.0 | 99.8 / 100.0 | 99.7 / 100.0 | 99.9 / 100.0 |
| 11pt | 42 | 99.9 / 100.0 | 99.8 / 100.0 | 71.8 / 88.1 | 99.9 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 99.9 / 100.0 |
| 12pt | 42 | 99.9 / 100.0 | 99.3 / 100.0 | 90.8 / 92.9 | 100.0 / 100.0 | 100.0 / 100.0 | 99.9 / 100.0 | 100.0 / 100.0 |
| 13pt | 42 | 100.0 / 100.0 | 99.3 / 100.0 | 89.1 / 92.9 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| grey-secondary-light | 18 | 98.8 / 100.0 | 98.8 / 100.0 | 85.7 / 94.4 | 100.0 / 100.0 | 100.0 / 100.0 | 99.8 / 100.0 | 100.0 / 100.0 |
| grey-tertiary-light | 18 | 100.0 / 100.0 | 99.8 / 100.0 | 85.6 / 94.4 | 99.3 / 100.0 | 98.9 / 100.0 | 97.4 / 100.0 | 99.3 / 100.0 |
| grey-on-grey-light | 18 | 83.9 / 88.9 | 82.8 / 83.3 | 62.5 / 72.2 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| grey-secondary-dark | 18 | 100.0 / 100.0 | 100.0 / 100.0 | 72.5 / 77.8 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| grey-tertiary-dark | 18 | 0.0 / 0.0 | 98.8 / 100.0 | 0.0 / 0.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| grey-on-grey-dark | 18 | 99.3 / 100.0 | 98.0 / 100.0 | 65.6 / 72.2 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| button-blue | 18 | 100.0 / 100.0 | 91.9 / 100.0 | 40.4 / 50.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| button-red | 18 | 92.5 / 100.0 | 63.4 / 66.7 | 32.3 / 38.9 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| button-green | 18 | 100.0 / 100.0 | 50.4 / 50.0 | 48.7 / 50.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| button-orange | 18 | 53.1 / 50.0 | 52.0 / 50.0 | 45.9 / 50.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| button-yellow | 18 | 100.0 / 100.0 | 98.9 / 100.0 | 73.4 / 83.3 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| button-grey | 18 | 100.0 / 100.0 | 99.0 / 100.0 | 78.4 / 94.4 | 100.0 / 100.0 | 97.9 / 100.0 | 97.9 / 100.0 | 100.0 / 100.0 |
| link | 24 | 100.0 / 100.0 | 99.6 / 100.0 | 88.6 / 95.8 | 100.0 / 100.0 | 100.0 / 100.0 | 99.8 / 100.0 | 100.0 / 100.0 |
| mono-11-light | 45 | 86.8 / 100.0 | 81.3 / 100.0 | 52.7 / 93.3 | 97.9 / 100.0 | 98.1 / 100.0 | 98.2 / 100.0 | 97.9 / 100.0 |
| mono-12-dark | 43 | 88.2 / 100.0 | 83.7 / 100.0 | 74.3 / 100.0 | 97.1 / 100.0 | 94.6 / 97.7 | 94.5 / 95.3 | 97.1 / 100.0 |
| identifiers-12 | 36 | 93.9 / 97.2 | 91.3 / 97.2 | 80.8 / 97.2 | 98.3 / 100.0 | 97.8 / 100.0 | 97.1 / 100.0 | 98.3 / 100.0 |
| identifiers-mono-11 | 36 | 89.7 / 97.2 | 88.0 / 97.2 | 72.6 / 88.9 | 98.5 / 100.0 | 98.5 / 100.0 | 97.1 / 100.0 | 98.5 / 100.0 |
| table-header | 5 | 100.0 / 100.0 | 100.0 / 100.0 | 40.0 / 60.0 | 100.0 / 100.0 | 100.0 / 100.0 | 70.0 / 60.0 | 100.0 / 100.0 |
| table-cell | 220 | 99.1 / 100.0 | 96.8 / 100.0 | 70.0 / 77.7 | 89.1 / 82.7 | 89.0 / 82.7 | 72.0 / 64.5 | 99.6 / 100.0 |
| menubar | 12 | 91.7 / 83.3 | 95.8 / 91.7 | 54.2 / 50.0 | 100.0 / 100.0 | 100.0 / 100.0 | 87.5 / 83.3 | 100.0 / 100.0 |
| sidebar | 62 | 99.6 / 100.0 | 99.8 / 100.0 | 84.1 / 88.7 | 55.1 / 56.5 | 53.7 / 54.8 | 40.4 / 40.3 | 99.8 / 100.0 |
| title | 2 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| body | 62 | 99.9 / 100.0 | 99.6 / 100.0 | 96.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |
| aside | 62 | 99.4 / 100.0 | 99.6 / 100.0 | 56.7 / 67.7 | 100.0 / 100.0 | 100.0 / 100.0 | 99.9 / 100.0 | 100.0 / 100.0 |
| button | 4 | 100.0 / 100.0 | 100.0 / 100.0 | 90.9 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 | 100.0 / 100.0 |

Notes: `grey-tertiary-dark` (#48484a on #1c1c1e) is invisible to the fast level at native
resolution yet read at 1.5 px/pt — the fast level's character detector is sensitive to edge
sharpness as well as contrast. Monospace code is the fast level's weakest content (symbols
and spacing); the accurate level's remaining code errors are mostly spaces around punctuation.

## The sidebar finding

The first pass noted that the accurate level dropped a sidebar column the fast level found.
Reproduced on the app window scenes — labels found %, per group:

| scene | level | px/pt | ms | sidebar | menubar | body | aside | title | button | lines |
|---|---|---|---|---|---|---|---|---|---|---|
| app-light | fast | 2 | 64.2 | 100.0 | 83.3 | 100.0 | 100.0 | 100.0 | 100.0 | 100 |
| app-light | fast | 1 | 55.8 | 87.1 | 50.0 | 100.0 | 67.7 | 100.0 | 100.0 | 84 |
| app-light | accurate | 2 | 276.6 | 12.9 | 100.0 | 100.0 | 100.0 | 100.0 | 100.0 | 74 |
| app-light | accurate | 1 | 275.3 | 3.2 | 83.3 | 100.0 | 100.0 | 100.0 | 100.0 | 70 |
| app-light | hybrid | 2 | 331.7 | 100.0 | 100.0 | 100.0 | 100.0 | 100.0 | 100.0 | 101 |
| app-light | hybrid | 1 | 343.1 | 90.3 | 83.3 | 100.0 | 100.0 | 100.0 | 100.0 | 97 |
| app-dark | fast | 2 | 74.1 | 100.0 | 83.3 | 100.0 | 100.0 | 100.0 | 100.0 | 100 |
| app-dark | fast | 1 | 65.4 | 90.3 | 50.0 | 100.0 | 67.7 | 100.0 | 100.0 | 85 |
| app-dark | accurate | 2 | 304.8 | 100.0 | 100.0 | 100.0 | 100.0 | 100.0 | 100.0 | 102 |
| app-dark | accurate | 1 | 290.0 | 77.4 | 83.3 | 100.0 | 100.0 | 100.0 | 100.0 | 93 |
| app-dark | hybrid | 2 | 360.3 | 100.0 | 100.0 | 100.0 | 100.0 | 100.0 | 100.0 | 102 |
| app-dark | hybrid | 1 | 354.2 | 100.0 | 83.3 | 100.0 | 100.0 | 100.0 | 100.0 | 100 |

What makes the accurate level drop the sidebar (sidebar labels found %, 2x and `max_scale` 1.5 / 1.0):

| variant | accurate 2x | accurate 1.5x | accurate 1x | fast 2x | hybrid 2x |
|---|---|---|---|---|---|
| light, filled sidebar, 13 pt at 24 pt pitch, body text (app-light) | 12.9 | 9.7 | 3.2 | 100.0 | 100.0 |
| ... dark theme (app-dark) | 100.0 | 100.0 | 77.4 | 100.0 | 100.0 |
| ... no sidebar fill (white behind the labels) | 3.2 | 3.2 | 3.2 | 100.0 | 100.0 |
| ... no body text right of the sidebar | 3.2 | 3.2 | 3.2 | 100.0 | 100.0 |
| ... no fill and no body | 3.2 | 3.2 | 3.2 | 100.0 | 100.0 |
| ... 20 pt pitch | 2.7 | 2.7 | 2.7 | 100.0 | 100.0 |
| ... 32 pt pitch | 26.1 | 21.7 | 30.4 | 100.0 | 100.0 |
| ... 48 pt pitch | 100.0 | 100.0 | 100.0 | 100.0 | 100.0 |
| ... 11 pt labels | 3.2 | 3.2 | 3.2 | 100.0 | 100.0 |
| ... 16 pt labels | 100.0 | 100.0 | 100.0 | 100.0 | 100.0 |
| ... two words per label | 100.0 | 100.0 | 100.0 | 100.0 | 100.0 |
| dark, no sidebar fill | 100.0 | 100.0 | 90.3 | 100.0 | 100.0 |
| dark, 11 pt labels | 6.5 | 12.9 | 3.2 | 100.0 | 100.0 |

Sidebar isolated (the sidebar column alone, as a 200 pt wide region) vs in the full frame:

| scene | level | full frame: sidebar found % | region only: sidebar found % |
|---|---|---|---|
| app-light | fast | 100.0 | 100.0 |
| app-light | accurate | 12.9 | 100.0 |
| app-light | hybrid | 100.0 | 100.0 |
| app-dark | fast | 100.0 | 100.0 |
| app-dark | accurate | 100.0 | 100.0 |
| app-dark | hybrid | 100.0 | 100.0 |

Characterisation:

- It is the accurate level's *detector*, not its recogniser: the same sidebar read as a
  200 pt wide region on its own is found completely.
- The trigger is a vertical stack of short lines: one word each, 13 pt or smaller, at a pitch
  of 32 pt or less. Two words per label, 16 pt labels, or a 48 pt pitch all make it go away.
  Neither the panel fill nor the body text beside it matters; the dark theme is affected for
  11 pt labels but not 13 pt ones.
- What it returns instead is either nothing or, in the dark 11 pt variant, one observation
  64x789 pt covering the whole column, rotated −90°, confidence 0.3, text `ШЕОНИЕЦИЦИНШИ!?`:
  the stack is taken for one line of vertical text.
- Downscaling makes it worse, not better. Banding the frame (`tiling`, 2 bands) recovers most
  of it (labels found 80% to 96% on app-light plus table) for about 15% more time; hybrid
  recovers all of it for about the same cost (see
  [Other request options](#other-request-options)).

`OcrOptions::hybrid` therefore runs both levels and returns the accurate lines plus every fast
line less than half covered by accurate ones, after discarding accurate lines rotated more
than 30° that have two or more horizontal fast lines inside them. The same failure hits
dense tables: 83% of `table-cell` labels found by accurate, 100% by fast and hybrid.

## Other request options

Each option alone against its level's defaults, averaged over `app-light` and `table`.

| level | option | best ms | CPU ms | char acc % | labels found % |
|---|---|---|---|---|---|
| fast | defaults | 58.0 | 62 | 99.5 | 99.7 |
| fast | word_boxes: false | 52.6 | 54 | 99.5 | 99.7 |
| fast | language_correction: true | 166.6 | 170 | 99.5 | 99.7 |
| fast | auto_detect_language: true | 57.2 | 59 | 99.5 | 99.7 |
| fast | candidates: 5 | 60.7 | 64 | 99.5 | 99.7 |
| fast | revision: 1 | 61.3 | 61 | 99.5 | 99.7 |
| fast | revision: 2 | 60.6 | 59 | 99.5 | 99.7 |
| fast | min_text_height: 6 pt | 58.4 | 59 | 99.5 | 99.7 |
| fast | min_text_height: 9 pt | 50.9 | 53 | 65.7 | 49.2 |
| fast | min_text_height: 12 pt | 46.2 | 48 | 41.8 | 15.3 |
| fast | tiling: 2 bands | 65.9 | 73 | 99.5 | 99.7 |
| fast | tiling: 3 bands | 81.4 | 83 | 99.5 | 99.7 |
| fast | tiling: 4 bands | 80.9 | 93 | 99.5 | 99.7 |
| fast | hybrid | 343.7 | 436 | 99.8 | 100.0 |
| accurate | defaults | 286.2 | 377 | 91.5 | 80.1 |
| accurate | word_boxes: false | 289.4 | 375 | 91.5 | 80.1 |
| accurate | language_correction: true | 638.6 | 1302 | 91.3 | 79.8 |
| accurate | auto_detect_language: true | 293.7 | 401 | 91.5 | 80.1 |
| accurate | candidates: 5 | 273.6 | 357 | 91.5 | 80.1 |
| accurate | revision: 1 | 272.4 | 348 | 91.5 | 80.1 |
| accurate | revision: 2 | 265.5 | 351 | 91.5 | 80.1 |
| accurate | min_text_height: 6 pt | 271.1 | 364 | 91.5 | 80.1 |
| accurate | min_text_height: 9 pt | 271.6 | 356 | 91.5 | 80.1 |
| accurate | min_text_height: 12 pt | 271.2 | 367 | 91.5 | 80.1 |
| accurate | tiling: 2 bands | 330.7 | 458 | 98.3 | 96.3 |
| accurate | tiling: 3 bands | 449.4 | 569 | 97.3 | 93.9 |
| accurate | tiling: 4 bands | 417.9 | 526 | 97.1 | 94.2 |
| accurate | hybrid | 314.9 | 414 | 99.8 | 100.0 |

- `language_correction` costs 2.2x (accurate) to 2.9x (fast) and does not help UI text; it
  stays off by default.
- `min_text_height` does not speed the accurate level up at all, and buys the fast level 10
  to 20% only by dropping the text below the limit.
- `word_boxes` (measured per-word boxes) costs the fast level under 10% and the accurate
  level nothing; it stays on.
- Request revisions 1, 2 and 3 produce identical text at indistinguishable speed (also over
  the whole corpus):

| level | revision | best ms | char acc % | word acc % | labels found % |
|---|---|---|---|---|---|
| fast | 1 | 46.0 | 95.0 | 87.9 | 96.8 |
| fast | 2 | 45.9 | 95.0 | 87.9 | 96.8 |
| fast | 3 (default) | 49.7 | 95.0 | 87.9 | 96.8 |
| accurate | 1 | 251.6 | 97.2 | 94.5 | 93.7 |
| accurate | 2 | 241.4 | 97.2 | 94.5 | 93.7 |
| accurate | 3 (default) | 251.7 | 97.2 | 94.5 | 93.7 |

## Compute device

`-[VNRequest setComputeDevice:forComputeStage:]` (macOS 14+) on the one stage text recognition
has, `VNComputeStageMain`. The fast level supports only the CPU; the accurate level lists
Neural Engine, GPU and CPU.

| level | device | supported | best ms | median ms | lines |
|---|---|---|---|---|---|
| fast | Auto | yes | 59.9 | 61.4 | 100 |
| fast | Cpu | yes | 59.8 | 60.8 | 100 |
| fast | Gpu | no (falls back to auto) | 60.5 | 62.4 | 100 |
| fast | NeuralEngine | no (falls back to auto) | 60.0 | 63.7 | 100 |
| accurate | Auto | yes | 263.2 | 265.0 | 74 |
| accurate | Cpu | yes | 259.1 | 263.8 | 74 |
| accurate | Gpu | yes | 273.5 | 278.2 | 74 |
| accurate | NeuralEngine | yes | 266.7 | 276.2 | 74 |

Pinning the accurate level to any device changes nothing measurable, and line counts are
identical. `OcrOptions::compute` stays `Auto`. (`usesCPUOnly` is deprecated and maps to the
same thing.)

## Concurrency

Each of N threads recognises the same full frame several times; throughput is total frames
per second. With the gate at two fast and one accurate request (the shipped setting):

| level | threads | frames/s | mean latency per call ms | speed-up vs 1 thread |
|---|---|---|---|---|
| fast | 1 | 13.5 | 73.8 | 1.00x |
| fast | 2 | 17.3 | 111.2 | 1.28x |
| fast | 3 | 16.9 | 168.6 | 1.24x |
| fast | 4 | 17.6 | 213.8 | 1.30x |
| fast | 6 | 17.6 | 316.0 | 1.30x |
| fast | 8 | 17.2 | 432.3 | 1.27x |
| fast | 12 | 17.0 | 652.1 | 1.26x |
| fast | 16 | 14.4 | 1032.1 | 1.06x |
| accurate | 1 | 3.2 | 310.8 | 1.00x |
| accurate | 2 | 3.2 | 567.1 | 1.01x |
| accurate | 3 | 3.3 | 812.5 | 1.02x |
| accurate | 4 | 3.3 | 1059.8 | 1.03x |
| accurate | 6 | 3.3 | 1576.9 | 1.01x |
| accurate | 8 | 3.3 | 2089.5 | 1.01x |
| accurate | 12 | 3.2 | 3155.8 | 1.00x |
| accurate | 16 | 3.4 | 3992.7 | 1.05x |

Per-call latency grows linearly with the number of waiting threads while throughput stays
flat: the work is serialised inside Vision whether or not the crate queues it. A run with the
gate at four fast and two accurate requests showed the same ceiling (fast: 1.19x at two
threads, 1.13x at three, 1.07x at four; accurate: 1.03x at two), which is why the limits are
two and one. For the same reason the hybrid level's two passes cost their sum.

## Several regions of one frame

N panels of 300x60 pt: one call per region in sequence, one call per region on parallel
threads, and `VisionOcr::recognize_regions` (one image, one `performRequests:` with a request
per region using `regionOfInterest`).

| level | regions | sequential calls ms | parallel threads ms | one `performRequests` (ROIs) ms | lines seq / batch |
|---|---|---|---|---|---|
| fast | 1 | 5.7 | 5.6 | 5.7 | 5 / 5 |
| fast | 2 | 10.5 | 9.5 | 10.1 | 8 / 8 |
| fast | 4 | 24.0 | 19.5 | 21.3 | 16 / 16 |
| fast | 8 | 48.8 | 38.4 | 43.8 | 29 / 29 |
| fast | 16 | 92.2 | 76.8 | 85.8 | 62 / 63 |
| accurate | 1 | 40.7 | 40.7 | 39.7 | 3 / 3 |
| accurate | 2 | 72.3 | 72.0 | 71.3 | 6 / 6 |
| accurate | 4 | 141.1 | 143.5 | 137.6 | 12 / 12 |
| accurate | 8 | 292.4 | 288.9 | 281.7 | 23 / 23 |
| accurate | 16 | 606.4 | 596.0 | 598.7 | 47 / 47 |

Cost is linear in the number of regions any way it is issued: about 6 ms per small region
for the fast level and 40 ms for the accurate one. There is no per-call setup worth
amortising. `recognize_regions` remains the convenient form (one call, aligned results) and is
what the tracker uses for several dirty regions.

## Text detection first

`VNDetectTextRectanglesRequest` alone, against a fast recognition pass on the same frame:

| scene | px/pt | detect ms | boxes | labels covered % | fast recognise ms |
|---|---|---|---|---|---|
| sizes-dark | 2 | 15.8 | 106 | 100.0 | 45.5 |
| sizes-dark | 1 | 4.8 | 1 | 20.0 | 42.8 |
| code | 2 | 20.5 | 129 | 90.9 | 60.3 |
| code | 1 | 7.1 | 3 | 0.0 | 54.2 |
| table | 2 | 17.0 | 225 | 100.0 | 51.4 |
| table | 1 | 5.8 | 0 | 0.0 | 45.8 |
| app-light | 2 | 21.2 | 100 | 99.0 | 64.1 |
| app-light | 1 | 8.0 | 1 | 1.0 | 59.0 |

Detection costs 30 to 35% of a fast pass at 2x and finds almost nothing at 1x (its boxes need text
of roughly 13 px or more), so "detect, then recognise only changed boxes" would add a third
to every changed frame and lose small text. The tracker gets the same effect from the pixels
instead: tiles that hash the same cannot contain changed text. Detection is kept as an
opt-in gate (`TrackerOptions::detect_first`) for changed areas that had no text before, which
only pays for itself on the accurate level with large textless areas changing (video).

## Change-driven tracking

`TextTracker::update` over a sequence of frames of the app window; every frame is a fresh
pixel buffer. "Vision calls" counts `performRequests:` invocations.

| frame | what changed | ms | Vision calls | regions recognised | lines reused | lines re-read | lines only in tracker / only in a full pass |
|---|---|---|---|---|---|---|---|
| fast | first frame (everything new) | 136.46 | 1 | 0 | 0 | 100 | 0 / 0 |
| fast | nothing | 1.86 | 0 | 0 | 100 | 0 | 0 / 0 |
| fast | one sidebar label | 7.60 | 1 | 1 | 98 | 2 | 0 / 0 |
| fast | nothing | 1.66 | 0 | 0 | 100 | 0 | 0 / 0 |
| fast | one body line | 11.08 | 1 | 1 | 97 | 3 | 0 / 0 |
| fast | a new line appears in empty space | 15.45 | 1 | 2 | 97 | 4 | 0 / 0 |
| fast | clock tick (5 px wide change in the menu bar) | 6.85 | 1 | 1 | 101 | 1 | 0 / 0 |
| accurate | first frame (everything new) | 437.67 | 1 | 0 | 0 | 74 | 0 / 0 |
| accurate | nothing | 0.44 | 0 | 0 | 74 | 0 | 0 / 0 |
| accurate | one sidebar label | 39.63 | 2 | 1 | 74 | 2 | 1 / 4 |
| accurate | nothing | 0.49 | 0 | 0 | 76 | 0 | 1 / 4 |
| accurate | one body line | 70.61 | 1 | 1 | 71 | 5 | 1 / 4 |
| accurate | a new line appears in empty space | 71.21 | 1 | 2 | 73 | 4 | 1 / 3 |
| accurate | clock tick (5 px wide change in the menu bar) | 14.83 | 1 | 1 | 77 | 1 | 0 / 2 |

- Unchanged frame: tile hashing only (128x32 px tiles, xxh3), no Vision call.
- A changed label is re-read as one region grown to whole lines. A region grows (and is read
  again) only when ink continues past its edge, so one call is the norm.
- With the fast level the merged result is identical to a full pass on every frame. With the
  accurate level it differs, in the tracker's favour for small regions (a region re-read
  finds sidebar labels the full-frame pass drops) and unpredictably otherwise: which of the
  sidebar labels the accurate level reports in a full pass changes when an unrelated label
  changes, so there is no single "full pass" answer to agree with. Use the fast or hybrid
  level under the tracker when stable output matters.
- States seen before (a blinking caret, a toggling highlight) come from the per-region
  pixel-hash cache without a Vision call: see `tracker/toggle_cached_region` below.

## Many queries on one frame

100 lines, 20 queries. Index build: 30.8 us.

| mode | `OcrResult::find` per query us | `TextIndex::find` per query us | same answers |
|---|---|---|---|
| exact | 7.50 | 1.38 | yes |
| case-insensitive | 8.32 | 1.81 | yes |
| fuzzy | 66.59 | 53.21 | yes |

The index removes per-line preparation and skips lines that lack the query's characters, which
is decisive for exact and case-insensitive search. Fuzzy search is dominated by the edit-
distance scan of the lines that survive, so the gain there is small.

## Non-Latin scripts

| script | languages | px/pt | ms | char acc % | lines exact % |
|---|---|---|---|---|---|
| cyrillic | ru-RU, en-US | 2 | 92 | 100.0 | 100.0 |
| cyrillic | ru-RU, en-US | 1 | 83 | 100.0 | 100.0 |
| cyrillic | (default) | 2 | 91 | 100.0 | 100.0 |
| cyrillic | (default) | 1 | 84 | 100.0 | 100.0 |
| cyrillic | auto-detect | 2 | 99 | 100.0 | 100.0 |
| cyrillic | auto-detect | 1 | 120 | 100.0 | 100.0 |
| cyrillic | fast level, default | 2 | 28 | 3.1 | 0.0 |
| cyrillic | fast level, default | 1 | 21 | 4.1 | 0.0 |
| chinese | zh-Hans, en-US | 2 | 155 | 100.0 | 100.0 |
| chinese | zh-Hans, en-US | 1 | 130 | 99.3 | 95.8 |
| chinese | (default) | 2 | 71 | 0.0 | 0.0 |
| chinese | (default) | 1 | 69 | 0.0 | 0.0 |
| chinese | auto-detect | 2 | 139 | 100.0 | 100.0 |
| chinese | auto-detect | 1 | 132 | 99.3 | 95.8 |
| chinese | fast level, default | 2 | 19 | 0.0 | 0.0 |
| chinese | fast level, default | 1 | 13 | 0.0 | 0.0 |
| japanese | ja-JP, en-US | 2 | 154 | 100.0 | 100.0 |
| japanese | ja-JP, en-US | 1 | 153 | 100.0 | 100.0 |
| japanese | (default) | 2 | 81 | 0.0 | 0.0 |
| japanese | (default) | 1 | 80 | 0.0 | 0.0 |
| japanese | auto-detect | 2 | 185 | 100.0 | 100.0 |
| japanese | auto-detect | 1 | 186 | 100.0 | 100.0 |
| japanese | fast level, default | 2 | 25 | 0.0 | 0.0 |
| japanese | fast level, default | 1 | 18 | 0.0 | 0.0 |
| korean | ko-KR, en-US | 2 | 139 | 100.0 | 100.0 |
| korean | ko-KR, en-US | 1 | 140 | 100.0 | 100.0 |
| korean | (default) | 2 | 79 | 0.0 | 0.0 |
| korean | (default) | 1 | 75 | 0.0 | 0.0 |
| korean | auto-detect | 2 | 141 | 100.0 | 100.0 |
| korean | auto-detect | 1 | 150 | 100.0 | 100.0 |
| korean | fast level, default | 2 | 24 | 1.0 | 0.0 |
| korean | fast level, default | 1 | 17 | 1.0 | 0.0 |

The fast level supports Latin-script languages only. The accurate level reads Cyrillic with
its default language list but needs the language named (or `auto_detect_language`) for
Chinese, Japanese and Korean; all four are read essentially perfectly down to 11 pt, at 1x too.

## Criterion

`cargo bench -p cu-ocr --bench ocr`, criterion's point estimate (the mean, so somewhat above
the best-of-N figures above on this shared machine).

| benchmark | what | time |
|---|---|---|
| `recognize/fast/2560x1600` | fast level, first-pass synthetic screen (Helvetica), 2560x1600 | 72.379 ms |
| `recognize/accurate/2560x1600` | accurate level, same screen | 296.31 ms |
| `recognize/fast/1280x800` | fast level, same screen rendered at 1x | 77.198 ms |
| `recognize/accurate/1280x800` | accurate level, same screen rendered at 1x | 247.79 ms |
| `recognize/fast-no_word_boxes/2560x1600` | fast, `word_boxes: false` | 65.072 ms |
| `recognize/fast/2560x1600/region_400x200pt` | fast, 400x200 pt region | 18.604 ms |
| `scale/fast/app/max_scale_2.0` | fast, corpus app window, native 2x | 73.935 ms |
| `scale/fast/app/max_scale_1.5` | fast, `max_scale` 1.5 | 69.809 ms |
| `scale/fast/app/max_scale_1.0` | fast, `max_scale` 1.0 | 64.143 ms |
| `scale/accurate/app/max_scale_2.0` | accurate, corpus app window, native 2x | 304.63 ms |
| `scale/accurate/app/max_scale_1.5` | accurate, `max_scale` 1.5 | 296.24 ms |
| `scale/accurate/app/max_scale_1.0` | accurate, `max_scale` 1.0 | 308.02 ms |
| `scale/hybrid/app/max_scale_2.0` | hybrid, corpus app window, native 2x | 371.02 ms |
| `scale/hybrid/app/max_scale_1.0` | hybrid, `max_scale` 1.0 | 378.66 ms |
| `scale/downscale/2560x1600_to_1280x800` | `downscale` 2560x1600 to 1280x800 (2:1 box average) | 2.3194 ms |
| `scale/downscale/2560x1600_to_1920x1200` | `downscale` 2560x1600 to 1920x1200 (vImage Lanczos) | 3.3345 ms |
| `scale/downscale_box/2560x1600_to_1920x1200` | `downscale_box` 2560x1600 to 1920x1200 (portable area average) | 16.159 ms |
| `regions/fast/8_regions/separate_calls` | fast, eight 300x60 pt regions, eight calls | 64.945 ms |
| `regions/fast/8_regions/one_batched_call` | fast, the same eight regions, one batched call | 53.993 ms |
| `incremental/fast/2560x1600/one_line_dirty` | `recognize_incremental`, one dirty line | 6.9577 ms |
| `incremental/detect_text_boxes/2560x1600` | `detect_text_boxes`, full frame | 24.064 ms |
| `tracker/unchanged_frame/2560x1600` | `TextTracker::update`, unchanged pixels in a new buffer | 505.97 µs |
| `tracker/same_sequence` | `TextTracker::update`, same `Frame::sequence` | 63.045 ns |
| `tracker/toggle_cached_region/2560x1600` | `TextTracker::update`, label toggling between two seen states (region cache) | 660.17 µs |
| `tracker/one_label_changed/2560x1600` | `TextTracker::update`, one label changed (region cache off) | 4.9769 ms |
| `cache/hit_by_sequence` | result cache hit by sequence | 26.120 ns |
| `cache/content_hash/2560x1600` | `content_hash` of a 2560x1600 frame | 494.54 µs |
| `text/index_build` | `TextIndex::new`, 100 lines | 37.206 µs |
| `text/find_6_queries/exact/linear_scan` | six exact queries, `OcrResult::find` | 46.870 µs |
| `text/find_6_queries/exact/indexed` | six exact queries, `TextIndex::find` | 7.2454 µs |
| `text/find_6_queries/fuzzy/linear_scan` | six fuzzy queries, `OcrResult::find` | 559.32 µs |
| `text/find_6_queries/fuzzy/indexed` | six fuzzy queries, `TextIndex::find` | 467.38 µs |
| `text/column_order` | column-aware reading order, 100 lines | 32.029 µs |
| `text/row_order` | row reading order, 100 lines (includes cloning them) | 35.300 µs |
| `text/region_ids_assign_unchanged` | `RegionTracker::assign`, 100 unchanged lines | 10.952 µs |
