# cu-image benchmarks

Measured on 2026-11-29 from the code at the commit that last touched this file. Everything
below "Reading the numbers" is pasted from real runs; nothing is estimated or carried over
from earlier versions of this document.

## Reading the numbers

- **Machine:** Apple M5 Pro (15 cores), 24 GB, macOS 26.6, rustc 1.98.1, release profile
  (fat LTO, `codegen-units = 1`).
- **The machine was not idle.** About twenty other agents were compiling and testing Rust on
  it at the same time. Two complete runs were made. The first (1-minute load average 40–30
  on 15 cores) was uniformly slower and is not shown. The tables below are from the second:
  load average 19.5 when criterion started, 21.5 when it ended, 23.5 after the bake-off.
  Every table therefore gives two figures: **best** (the fastest sample — closest to an idle
  machine) and **median** (what you get while competing for cores). Multi-threaded rows
  suffer most from contention; treat sub-millisecond differences as noise.
- **Input:** `cu_image::synth::desktop` — a deterministic synthetic Retina desktop (smooth
  noisy wallpaper, flat window chrome, a dark editor and a white page full of soft-edged
  text, a photographic block, a dock) as tightly packed BGRA, 2 px per point. Real
  screenshots were deliberately not used: screen contents must not leave the machine or enter
  the repository. Real desktops with large flat areas compress better than this frame; ones
  dominated by photos or video compress worse.
- **Sizes:** 2560×1600 (13–14" Retina) and 5120×2880 (5K).
- `cu-image` rows start from the BGRA frame, as a capture backend hands it over, so they
  include pixel conversion. The `png` crate needs RGB, so it is handed pre-converted RGB (its
  best case); `jpeg-encoder` reads the BGRA frame directly.

## Headline

Encoding one screenshot (encode only, no base64), against the `png` and `jpeg-encoder`
crates at their default settings. Times are best / median in ms, from the bake-off below.

| encoder | 2560x1600 | size | 5120x2880 | size |
|---|---:|---:|---:|---:|
| `png` 0.18 default (`Balanced`) | 113.4 / 124.4 | 1.4 MiB | 506.5 / 599.0 | 5.1 MiB |
| `png` 0.18 `Fast` (fdeflate) | 13.2 / 15.0 | 2.2 MiB | 51.7 / 58.8 | 8.3 MiB |
| `mtpng` 0.4 `Fast` (threads, C zlib) | 11.0 / 13.3 | 1.7 MiB | 56.9 / 64.8 | 6.2 MiB |
| **`cu-image` PNG (default)** | **1.95 / 3.05** | 2.0 MiB | **6.0 / 10.4** | 7.5 MiB |
| `cu-image` PNG, zlib level 3 | 5.4 / 8.2 | 1.5 MiB | 18.1 / 23.0 | 5.5 MiB |
| `jpeg-encoder` 0.7 default (q80, 4:2:0) | 22.4 / 26.3 | 0.6 MiB | 89.6 / 103.5 | 2.0 MiB |
| **`cu-image` JPEG q80 (default)** | **2.09 / 3.04** | 0.6 MiB | **11.1 / 13.6** | 2.0 MiB |
| `qoi` 0.4 | 12.0 / 27.0 | 2.0 MiB | 45.6 / 50.4 | 7.3 MiB |
| **`cu-image` QOI** | **1.82 / 2.56** | 2.0 MiB | **6.2 / 9.1** | 7.3 MiB |
| `image-webp` 0.2 lossless (via `cu-image`) | 18.7 / 23.4 | 1.4 MiB | 71.9 / 79.3 | 5.3 MiB |

Criterion agrees (`encode/ref_*` vs `encode/png` and `encode/jpeg_q80`): at 2560×1600 the
`png` crate's default takes 108 ms best against 2.6 ms, and `jpeg-encoder` 24.8 ms against
4.2 ms. The JPEG output is the same size because it is the same encoder, run on strips in
parallel. The PNG default produces files about 35% larger than zlib level 6 (what the `png`
crate's default uses) in about 1/50 of the time; `PngCompression::Level(3)` gets within 6%
of level 6's size at under 3× the default's cost.

The whole post-capture pipeline with a reused `Encoder` — optional downscale, pixel
conversion, compression, base64, `data:` URL — in one call (bake-off, best / median ms):

| BGRA frame → `data:` URL | 2560x1600 | URL size | 5120x2880 | URL size |
|---|---:|---:|---:|---:|
| PNG native size | 2.02 / 3.19 | 2.6 MiB | 6.18 / 9.63 | 10.0 MiB |
| JPEG q80 native size | 2.95 / 4.41 | 0.7 MiB | 12.5 / 17.1 | 2.7 MiB |
| QOI native size | 2.12 / 3.14 | 2.6 MiB | 7.50 / 11.3 | 9.7 MiB |
| PNG, `Fit::POINTS` (fused 2× box) | 1.11 / 1.43 | 0.8 MiB | 3.02 / 5.54 | 3.2 MiB |
| JPEG q80, `Fit::POINTS` (fused 2× box) | 1.04 / 1.61 | 0.3 MiB | 3.30 / 5.50 | 0.9 MiB |
| PNG, `Fit::CLAUDE` (Catmull-Rom) | 3.27 / 4.70 | 1.2 MiB | 4.52 / 7.07 | 1.6 MiB |
| JPEG q80, `Fit::CLAUDE` (Catmull-Rom) | 2.87 / 4.61 | 0.3 MiB | 4.64 / 6.87 | 0.3 MiB |

`Fit::POINTS` is the 2×2 box downscale to point resolution, fused into the encoder;
`Fit::CLAUDE` is the long-edge ≤ 1568 px / ≤ 1.15 MP budget (one box halving, then
Catmull-Rom).

## What was chosen, and why

**PNG.** No existing crate was both fast and parallel, so `cu-image` has its own encoder:

- `png` + `fdeflate` is the fastest single-threaded pure-Rust path, but it is single-threaded
  and its fixed Huffman table only works on filtered data (the "no filter" row stores the
  image uncompressed).
- `mtpng` is parallel and compresses well, but it needs a C toolchain (`libz-sys`) and at its
  fastest level it is still several times slower than what is possible.
- `zune-png` 0.5's encoder does not compress at its defaults.
- `zlib-rs` (through `flate2`) is a solid pure-Rust general deflate, but general deflate
  spends its time searching for matches.

The encoder here cuts the frame into ~384 KiB strips and, per strip and per thread, converts
BGRA→RGB, applies the PNG filter, and deflates. Strips end at a sync point so their outputs
concatenate into one zlib stream; Adler-32 and CRC-32 are combined from per-strip checksums.
The default compressor (`PngCompression::Fastest`) is purpose-built for filtered scanlines:
zero runs found eight bytes at a time, plus a Huffman code fitted to each strip's histogram —
the `fdeflate` idea, with a dynamic table so it adapts per strip and cannot expand odd data.
`PngCompression::Level(n)` swaps in `zlib-rs` for the same strips when size matters more.

*Filters.* All fixed filters are written so LLVM vectorises them and cost about the same;
Paeth is the default because it is consistently the smallest fixed filter (see the PNG
bake-off table). The per-row adaptive heuristic is off by default: it costs more and gains
a couple of percent. `PngFilter::None` is fine with zlib but pointless with `Fastest`.

*When to pick zlib level 3.* It produces a file about a quarter smaller (2010 → 1563 KiB at
2560×1600) for under three times the CPU. If the image then crosses a slow uplink, that
trade wins; for a local model or a fast link, the default does. (JPEG is smaller than
either by another large factor.)

**JPEG.** `jpeg-encoder` is the only maintained pure-Rust baseline encoder that needs no
system library (`zune-jpeg` only decodes; `turbojpeg`/`mozjpeg` need CMake and NASM, so they
were ruled out). It is single-threaded and has no NEON path, so `cu-image` runs one instance
per strip of MCU rows and stitches the entropy-coded segments together with restart markers.
The output is a normal baseline JPEG; the parallel and single-threaded outputs decode to
identical pixels (tested). Colour conversion reads BGRA directly.

**QOI.** Implemented in-crate (it reads BGRA with stride and is strip-parallel; the
single-threaded output is byte-identical to the reference encoder). It is no longer the
"cheapest lossless" option, though: the PNG encoder above is as fast and its files are no
larger. QOI remains useful where the *decoder* must be trivial.

**Fused 2× downscale.** When a fit asks for an exact halving with the box filter
(`Fit::POINTS` on a Retina capture, the dominant case), PNG, JPEG and QOI strips average
their own source rows into a one-row buffer just before converting and compressing, instead
of box-filtering the whole frame into a scratch image first. The bytes are identical to the
two-step path (tested). Measured gain, `pipeline_to_data_url/*_points` vs `*_points_two_step`:
0–6% at 2560×1600 (where the halved image is small enough that the scratch copy stays in
cache) and 4–15% at 5120×2880; a separate back-to-back A/B at lower load showed 10–20%. It
is a modest win, not a dramatic one.

**Decoding.** `png`, `zune-jpeg` 0.5 (moved from 0.4, whose debug assertions fired on
corrupt input) and `image-webp`, plus the in-crate QOI decoder. Every decoder checks the
image's dimensions against a pixel budget (`DEFAULT_MAX_PIXELS`, 64 MP) before allocating,
so a hostile 30-byte header can no longer make `decode` reserve gigabytes.

**WebP.** `image-webp`'s lossless encoder is single-threaded but surprisingly quick, and
gives the smallest lossless files. It is exposed as `Format::WebP` for size-sensitive uses;
it is not competitive on latency. There is no pure-Rust lossy WebP encoder.

**Base64.** `base64-simd` (NEON/AVX2) fanned out over the thread pool in 48 KiB chunks; see
the table at the end.

**Pixel conversion.** NEON (`vld4q`/`vst3q`, `tbl`) on aarch64, SSSE3/AVX2 `pshufb` on
x86_64 with run-time detection. On this CPU the hand-written NEON and LLVM's auto-vectorised
scalar reference are within noise of each other single-threaded — both are limited by memory
bandwidth — so the win comes from spreading rows over cores (`frame_parallel` rows).

## Criterion results (`cargo bench -p cu-image`)

30 samples per benchmark. Throughput in parentheses is computed from the best sample:
GB/s of input for `convert` and `base64`, megapixels per second for `encode`.

### `pipeline_to_data_url`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| jpeg_q80_fit_claude | 4.20 ms | 3.78 ms | 5.76 ms | 4.61 ms |
| jpeg_q80_native | 3.72 ms | 3.24 ms | 14.01 ms | 12.09 ms |
| jpeg_q80_points | 1.87 ms | 1.65 ms | 5.06 ms | 4.35 ms |
| jpeg_q80_points_two_step | 1.89 ms | 1.63 ms | 7.11 ms | 4.54 ms |
| png_fit_claude | 4.71 ms | 3.90 ms | 6.02 ms | 5.02 ms |
| png_native | 2.54 ms | 2.08 ms | 7.77 ms | 6.95 ms |
| png_points | 1.64 ms | 1.33 ms | 4.14 ms | 3.60 ms |
| png_points_two_step | 1.64 ms | 1.41 ms | 4.94 ms | 4.24 ms |
| qoi_native | 2.93 ms | 2.33 ms | 10.04 ms | 8.64 ms |

### `encode`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| jpeg_q80 | 6.49 ms | 4.15 ms (986 MP/s) | 17.64 ms | 13.38 ms (1102 MP/s) |
| jpeg_q80_1thread | 36.05 ms | 26.08 ms (157 MP/s) | 93.65 ms | 84.71 ms (174 MP/s) |
| png | 3.08 ms | 2.63 ms (1559 MP/s) | 8.73 ms | 7.21 ms (2046 MP/s) |
| png_1thread | 13.55 ms | 12.80 ms (320 MP/s) | 47.20 ms | 45.82 ms (322 MP/s) |
| png_adaptive_filter | 3.37 ms | 2.81 ms (1460 MP/s) | 11.99 ms | 8.97 ms (1644 MP/s) |
| png_fresh_encoder | 4.37 ms | 2.64 ms (1553 MP/s) | 12.06 ms | 9.80 ms (1504 MP/s) |
| png_stored | 1.14 ms | 813.4 µs (5036 MP/s) | 4.42 ms | 2.58 ms (5716 MP/s) |
| png_zlib1 | 4.19 ms | 3.13 ms (1309 MP/s) | 14.53 ms | 11.94 ms (1235 MP/s) |
| png_zlib3 | 8.31 ms | 6.92 ms (592 MP/s) | 33.63 ms | 23.92 ms (616 MP/s) |
| png_zlib3_1thread | 47.47 ms | 41.21 ms (99 MP/s) | 192.83 ms | 178.10 ms (83 MP/s) |
| png_zlib6 | 26.25 ms | 19.83 ms (207 MP/s) | 86.16 ms | 66.28 ms (222 MP/s) |
| qoi | 4.28 ms | 2.94 ms (1396 MP/s) | 11.13 ms | 8.17 ms (1805 MP/s) |
| qoi_1thread | 16.67 ms | 15.81 ms (259 MP/s) | 55.78 ms | 51.30 ms (287 MP/s) |
| ref_jpeg_encoder_q80 | 25.69 ms | 24.84 ms (165 MP/s) | 90.63 ms | 81.80 ms (180 MP/s) |
| ref_png_crate_default | 116.48 ms | 108.15 ms (38 MP/s) | 493.53 ms | 376.47 ms (39 MP/s) |
| webp_lossless | 20.22 ms | 19.05 ms (215 MP/s) | 72.19 ms | 66.07 ms (223 MP/s) |

### `convert`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| bgra_to_rgb/frame_parallel | 367.2 µs | 262.9 µs (62.3 GB/s) | 899.3 µs | 576.8 µs (102.3 GB/s) |
| bgra_to_rgb/scalar_1thread | 779.8 µs | 682.8 µs (24.0 GB/s) | 2.72 ms | 2.48 ms (23.8 GB/s) |
| bgra_to_rgb/simd_1thread | 772.5 µs | 710.5 µs (23.1 GB/s) | 2.96 ms | 2.70 ms (21.9 GB/s) |
| bgra_to_rgba/cu_core_Frame_to_rgba | 1.25 ms | 1.18 ms (13.9 GB/s) | 4.62 ms | 4.00 ms (14.8 GB/s) |
| bgra_to_rgba/frame_parallel | 253.0 µs | 217.7 µs (75.3 GB/s) | 681.0 µs | 603.9 µs (97.7 GB/s) |
| bgra_to_rgba/scalar_1thread | 454.5 µs | 424.4 µs (38.6 GB/s) | 1.84 ms | 1.56 ms (37.7 GB/s) |
| bgra_to_rgba/simd_1thread | 378.7 µs | 346.3 µs (47.3 GB/s) | 2.29 ms | 1.59 ms (37.1 GB/s) |

### `scale`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| downscale_2x_box | 252.7 µs | 217.5 µs | 756.0 µs | 565.7 µs |
| fit_claude/auto | 2.68 ms | 1.95 ms | 3.60 ms | 2.91 ms |
| fit_claude/bilinear | 1.50 ms | 1.27 ms | 3.92 ms | 3.20 ms |
| fit_claude/box | 1.05 ms | 887.7 µs | 1.97 ms | 1.81 ms |
| fit_claude/catmull_rom | 2.59 ms | 2.25 ms | 7.15 ms | 5.78 ms |
| fit_claude/lanczos3 | 4.24 ms | 3.24 ms | 11.23 ms | 10.33 ms |

### `base64`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| data_url_png_bytes | 198.7 µs | 155.7 µs (13.2 GB/s) | 356.4 µs | 254.8 µs (30.9 GB/s) |
| encode_png_bytes | 169.2 µs | 152.2 µs (13.5 GB/s) | 342.8 µs | 299.2 µs (26.3 GB/s) |

### `diff`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| content_hash | 383.3 µs | 315.7 µs | 921.2 µs | 749.0 µs |
| crop_to_changes/400x300 | 606.7 µs | 496.9 µs | 1.17 ms | 933.9 µs |
| diff/400x300_changed | 386.2 µs | 346.2 µs | 933.7 µs | 756.2 µs |
| diff/everything_changed | 113.7 µs | 95.9 µs | 163.5 µs | 147.5 µs |
| diff/fragmented_every_3rd_tile | 2.78 ms | 2.65 ms | 845.3 µs | 711.7 µs |
| diff/identical | 352.7 µs | 266.4 µs | 864.0 µs | 665.4 µs |
| diff/tolerance_2_identical | 365.3 µs | 238.1 µs | 898.9 µs | 719.6 µs |
| frames_equal/identical | 330.8 µs | 267.9 µs | 1.47 ms | 916.3 µs |
| perceptual_hash | 18.4 µs | 17.0 µs | 21.9 µs | 20.0 µs |

### `annotate`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| crop_points_400x300 | 86.3 µs | 65.7 µs | 98.4 µs | 89.7 µs |
| set_of_marks_60/copy_draw_into_frame | 908.1 µs | 824.4 µs | 3.07 ms | 2.80 ms |
| set_of_marks_60/draw_only | 54.0 µs | 44.6 µs | 61.5 µs | 51.5 µs |

### `decode`

| benchmark | 2560x1600 median | 2560x1600 best |
|---|---:|---:|
| jpeg_q80 | 10.58 ms | 10.27 ms |
| png | 27.61 ms | 25.59 ms |
| qoi | 13.19 ms | 12.11 ms |

Notes:

- `encode/*` reuses one `Encoder`; `png_fresh_encoder` shows the cost of not doing so.
- `encode/ref_png_crate_default` and `encode/ref_jpeg_encoder_q80` are the `png` and
  `jpeg-encoder` crates at default settings (see "Reading the numbers" for their inputs).
- `pipeline_to_data_url/*_points_two_step` produce the same bytes as `*_points` by calling
  `downscale_2x` first and encoding the result; the difference is what the fused path saves.
- `convert/bgra_to_rgba/cu_core_Frame_to_rgba` is `cu_core::Frame::to_rgba`, the baseline the
  conversion helpers replace.
- `diff/*` compares two separately allocated frames. `identical` is the worst case for an
  unchanged screen (every byte is read); `everything_changed` exits each tile at its first
  differing row; `fragmented_every_3rd_tile` (≈460 isolated changed tiles at 2560×1600)
  exercises rectangle merging, which took ~40 ms before it was made O(n²).
- `perceptual_hash` samples a fixed grid, so it does not grow with the frame's pixel count.
- `annotate/set_of_marks_60/copy_draw_into_frame` includes copying the frame into a canvas
  and back into an `Arc<[u8]>`; `draw_only` is the drawing itself.

## Bake-off (`crates/cu-image/bakeoff`)

A plain timing loop (warm-up, then at least 5 samples and up to 1.5 s per row).

Threads: 15

### 2560x1600 (11.7 MiB raw RGB)

#### PNG

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** Fastest + Paeth (default) | 3.05 | 1.95 | 2010 | 16.7% |
| cu-image Fastest + Paeth, 1 thread | 14.11 | 12.37 | 2010 | 16.7% |
| cu-image Fastest + Up | 2.65 | 1.63 | 2447 | 20.4% |
| cu-image Fastest + Sub | 2.86 | 1.96 | 2414 | 20.1% |
| cu-image Fastest + Average | 3.38 | 2.15 | 2749 | 22.9% |
| cu-image Fastest + Adaptive | 4.49 | 2.77 | 1970 | 16.4% |
| cu-image Fastest + None | 3.48 | 2.03 | 7474 | 62.3% |
| cu-image zlib 1 + Paeth | 7.86 | 3.30 | 2519 | 21.0% |
| cu-image zlib 1 + Paeth, 1 thread | 26.78 | 20.66 | 2513 | 20.9% |
| cu-image zlib 1 + None | 6.14 | 3.65 | 3004 | 25.0% |
| cu-image zlib 2 + Paeth | 7.07 | 4.69 | 1672 | 13.9% |
| cu-image zlib 3 + Paeth | 8.20 | 5.42 | 1563 | 13.0% |
| cu-image zlib 3 + Up | 7.70 | 5.13 | 1556 | 13.0% |
| cu-image zlib 3 + Paeth, 1 thread | 43.40 | 40.11 | 1557 | 13.0% |
| cu-image zlib 6 + Paeth | 18.42 | 13.91 | 1479 | 12.3% |
| cu-image zlib 9 + Paeth | 153.60 | 141.26 | 1463 | 12.2% |
| cu-image Stored | 0.84 | 0.62 | 12003 | 100.0% |
| png 0.18 Fastest | 8.94 | 7.49 | 2853 | 23.8% |
| png 0.18 Fast (fdeflate, default filter) | 14.97 | 13.23 | 2231 | 18.6% |
| png 0.18 Fast, no filter | 18.61 | 16.35 | 12003 | 100.0% |
| png 0.18 Balanced | 124.41 | 113.39 | 1450 | 12.1% |
| zune-png 0.5 default | 11.76 | 8.74 | 12020 | 100.2% |
| mtpng 0.4 Fast (C zlib, threads) | 13.33 | 10.98 | 1750 | 14.6% |
| mtpng 0.4 Default (C zlib, threads) | 57.44 | 50.71 | 1481 | 12.3% |

#### Bare deflate of unfiltered scanlines, 1 thread (no PNG framing)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| fdeflate 0.3 | 12.60 | 10.51 | 13386 | 111.5% |
| miniz_oxide 0.8 level 1 | 32.82 | 31.06 | 2545 | 21.2% |
| zlib-rs (flate2) level 1 | 23.70 | 21.38 | 2990 | 24.9% |
| zlib-rs (flate2) level 2 | 40.84 | 36.90 | 2343 | 19.5% |
| zlib-rs (flate2) level 3 | 42.62 | 38.05 | 2142 | 17.9% |

#### JPEG

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** q80 4:2:0, parallel (default) | 3.04 | 2.09 | 572 | 4.8% |
| cu-image q80 4:2:0, 1 thread | 23.75 | 21.26 | 572 | 4.8% |
| cu-image q80 4:4:4, parallel | 5.58 | 3.78 | 698 | 5.8% |
| cu-image q90 4:2:0, parallel | 4.21 | 3.23 | 822 | 6.8% |
| cu-image q60 4:2:0, parallel | 3.62 | 2.73 | 409 | 3.4% |
| jpeg-encoder 0.7 q80 4:2:0 (BGRA in) | 26.34 | 22.37 | 572 | 4.8% |
| jpeg-encoder 0.7 q80 4:4:4 (BGRA in) | 51.42 | 40.67 | 698 | 5.8% |

#### QOI

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** parallel (default) | 2.56 | 1.82 | 2014 | 16.8% |
| cu-image 1 thread | 17.34 | 15.53 | 2014 | 16.8% |
| qoi 0.4 (RGB in) | 26.95 | 11.99 | 2014 | 16.8% |

#### WebP (lossless)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| cu-image via image-webp 0.2 | 23.36 | 18.66 | 1478 | 12.3% |

#### Whole pipeline: BGRA frame → data URL (base64 included)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| PNG native size | 3.19 | 2.02 | 2680 | 22.3% |
| JPEG q80 native size | 4.41 | 2.95 | 763 | 6.4% |
| QOI native size | 3.14 | 2.12 | 2686 | 22.4% |
| PNG, Fit::POINTS (2x box) | 1.43 | 1.11 | 852 | 7.1% |
| JPEG q80, Fit::POINTS (2x box) | 1.61 | 1.04 | 269 | 2.2% |
| PNG, Fit::CLAUDE (Catmull-Rom) | 4.70 | 3.27 | 1224 | 10.2% |
| JPEG q80, Fit::CLAUDE (Catmull-Rom) | 4.61 | 2.87 | 285 | 2.4% |

### 5120x2880 (42.2 MiB raw RGB)

#### PNG

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** Fastest + Paeth (default) | 10.38 | 6.02 | 7688 | 17.8% |
| cu-image Fastest + Paeth, 1 thread | 58.94 | 50.87 | 7688 | 17.8% |
| cu-image Fastest + Up | 6.90 | 5.07 | 8864 | 20.5% |
| cu-image Fastest + Sub | 7.63 | 5.42 | 9070 | 21.0% |
| cu-image Fastest + Average | 8.04 | 5.56 | 10063 | 23.3% |
| cu-image Fastest + Adaptive | 9.68 | 6.69 | 7479 | 17.3% |
| cu-image Fastest + None | 8.30 | 5.92 | 25785 | 59.7% |
| cu-image zlib 1 + Paeth | 12.21 | 9.05 | 9252 | 21.4% |
| cu-image zlib 1 + Paeth, 1 thread | 83.24 | 76.14 | 9230 | 21.4% |
| cu-image zlib 1 + None | 14.82 | 11.26 | 11466 | 26.5% |
| cu-image zlib 2 + Paeth | 19.92 | 14.96 | 6111 | 14.1% |
| cu-image zlib 3 + Paeth | 22.96 | 18.05 | 5683 | 13.2% |
| cu-image zlib 3 + Up | 23.09 | 17.86 | 5594 | 12.9% |
| cu-image zlib 3 + Paeth, 1 thread | 160.06 | 152.66 | 5661 | 13.1% |
| cu-image zlib 6 + Paeth | 59.47 | 45.71 | 5340 | 12.4% |
| cu-image zlib 9 + Paeth | 299.33 | 279.34 | 5285 | 12.2% |
| cu-image Stored | 4.88 | 2.15 | 43207 | 100.0% |
| png 0.18 Fastest | 39.68 | 31.98 | 10416 | 24.1% |
| png 0.18 Fast (fdeflate, default filter) | 58.84 | 51.67 | 8535 | 19.8% |
| png 0.18 Fast, no filter | 86.92 | 72.07 | 43206 | 100.0% |
| png 0.18 Balanced | 598.96 | 506.49 | 5189 | 12.0% |
| zune-png 0.5 default | 44.35 | 36.86 | 43269 | 100.2% |
| mtpng 0.4 Fast (C zlib, threads) | 64.81 | 56.85 | 6375 | 14.8% |
| mtpng 0.4 Default (C zlib, threads) | 246.15 | 219.69 | 5357 | 12.4% |

#### Bare deflate of unfiltered scanlines, 1 thread (no PNG framing)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| fdeflate 0.3 | 41.60 | 36.79 | 47401 | 109.7% |
| miniz_oxide 0.8 level 1 | 155.51 | 146.75 | 9530 | 22.1% |
| zlib-rs (flate2) level 1 | 120.40 | 107.87 | 11402 | 26.4% |
| zlib-rs (flate2) level 2 | 174.54 | 165.02 | 8866 | 20.5% |
| zlib-rs (flate2) level 3 | 202.85 | 196.48 | 8051 | 18.6% |

#### JPEG

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** q80 4:2:0, parallel (default) | 13.64 | 11.14 | 2082 | 4.8% |
| cu-image q80 4:2:0, 1 thread | 87.52 | 83.02 | 2081 | 4.8% |
| cu-image q80 4:4:4, parallel | 21.80 | 16.91 | 2559 | 5.9% |
| cu-image q90 4:2:0, parallel | 15.58 | 12.13 | 3032 | 7.0% |
| cu-image q60 4:2:0, parallel | 12.69 | 9.85 | 1457 | 3.4% |
| jpeg-encoder 0.7 q80 4:2:0 (BGRA in) | 103.49 | 89.64 | 2081 | 4.8% |
| jpeg-encoder 0.7 q80 4:4:4 (BGRA in) | 156.16 | 150.70 | 2559 | 5.9% |

#### QOI

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** parallel (default) | 9.10 | 6.19 | 7441 | 17.2% |
| cu-image 1 thread | 62.70 | 56.28 | 7440 | 17.2% |
| qoi 0.4 (RGB in) | 50.41 | 45.59 | 7440 | 17.2% |

#### WebP (lossless)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| cu-image via image-webp 0.2 | 79.27 | 71.87 | 5426 | 12.6% |

#### Whole pipeline: BGRA frame → data URL (base64 included)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| PNG native size | 9.63 | 6.18 | 10251 | 23.7% |
| JPEG q80 native size | 17.11 | 12.50 | 2775 | 6.4% |
| QOI native size | 11.28 | 7.50 | 9921 | 23.0% |
| PNG, Fit::POINTS (2x box) | 5.54 | 3.02 | 3266 | 7.6% |
| JPEG q80, Fit::POINTS (2x box) | 5.50 | 3.30 | 917 | 2.1% |
| PNG, Fit::CLAUDE (Catmull-Rom) | 7.07 | 4.52 | 1617 | 3.7% |
| JPEG q80, Fit::CLAUDE (Catmull-Rom) | 6.87 | 4.64 | 300 | 0.7% |

### base64 of 8 MiB

| encoder | median ms | best ms | GiB/s |
|---|---:|---:|---:|
| **cu-image** (base64-simd, chunked across threads) | 0.477 | 0.248 | 16.4 |
| base64-simd 0.8, 1 thread | 1.196 | 1.098 | 6.5 |
| base64 0.22 | 4.050 | 3.373 | 1.9 |

## Reproducing

```sh
export CARGO_TARGET_DIR=$PWD/target/cu-image
cargo bench -p cu-image                       # criterion, results under $CARGO_TARGET_DIR/criterion
cargo run --release --manifest-path crates/cu-image/bakeoff/Cargo.toml   # candidate bake-off
```

The bake-off is its own workspace so that its dependencies (including `mtpng`, which compiles
C) never enter the main build.
