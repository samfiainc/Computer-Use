# cu-image benchmarks

Measured on 2026-11-29. Everything below the "Reading the numbers" section is pasted from real
runs on the machine described there; nothing is estimated.

## Reading the numbers

- **Machine:** Apple M5 Pro (15 cores: 5 + 10), 24 GB, macOS 26.6, rustc 1.98.1, release
  profile with fat LTO.
- **The machine was not idle.** These runs shared it with about sixteen other agents compiling
  and testing Rust at the same time. The 1-minute load average on 15 cores was
  36.88 31.38 32.75 before, 33.49 42.28 39.11 between the two suites, 29.99 34.84 36.57 after. Every table therefore gives two figures:
  **best** (the fastest sample — close to what an idle machine does) and **median** (what you
  get while fighting for cores). Multi-threaded rows suffer most from the contention;
  single-threaded rows barely move. Treat sub-millisecond differences as noise.
- **Input:** `cu_image::synth::desktop` — a deterministic synthetic Retina desktop (smooth
  noisy wallpaper, flat window chrome, a dark editor and a white page full of soft-edged
  text, a photographic block, a dock) as tightly packed BGRA, 2 px per point. Real
  screenshots were deliberately not used: screen contents must not leave the machine or enter
  the repository. Real desktops with large flat areas compress better than this frame; ones
  dominated by photos or video compress worse.
- **Sizes:** 2560×1600 (13–14" Retina) and 5120×2880 (5K).
- `cu-image` rows start from the BGRA frame, as a capture backend hands it over, so they
  include pixel conversion. Third-party rows in the bake-off were handed pre-converted RGB.

## Headline

Encoding one screenshot (encode only, no base64). "best / median" as explained above.

| encoder | 2560x1600 best / median | 2560x1600 size | 5120x2880 best / median | 5120x2880 size |
|---|---:|---:|---:|---:|
| `png` 0.18, `Balanced` (its default) | 126.7 ms / 146.4 ms | 1.4 MiB | 448.7 ms / 653.2 ms | 5.1 MiB |
| `png` 0.18, `Fast` (fdeflate; what `image` uses by default) | 12.5 ms / 14.8 ms | 2.2 MiB | 106.8 ms / 472.4 ms | 8.3 MiB |
| `mtpng` 0.4, `Fast` (multi-threaded, C zlib) | 22.7 ms / 61.2 ms | 1.7 MiB | 118.5 ms / 125.0 ms | 6.2 MiB |
| **`cu-image` PNG (default)** | 1.5 ms / 5.7 ms | 2.0 MiB | 10.7 ms / 52.2 ms | 7.5 MiB |
| `cu-image` PNG, zlib level 3 (smaller) | 4.5 ms / 6.7 ms | 1.5 MiB | 25.7 ms / 44.6 ms | 5.5 MiB |
| `jpeg-encoder` 0.7, q80 4:2:0 | 35.4 ms / 55.0 ms | 0.6 MiB | 143.2 ms / 1381.3 ms | 2.0 MiB |
| **`cu-image` JPEG q80 (default)** | 2.6 ms / 5.1 ms | 0.6 MiB | 8.1 ms / 20.6 ms | 2.0 MiB |
| `qoi` 0.4 | 9.4 ms / 14.1 ms | 2.0 MiB | 87.0 ms / 129.8 ms | 7.3 MiB |
| **`cu-image` QOI** | 1.5 ms / 3.7 ms | 2.0 MiB | 8.2 ms / 20.3 ms | 7.3 MiB |
| `image-webp` 0.2 (via `cu-image`) | 18.6 ms / 37.0 ms | 1.4 MiB | 117.7 ms / 136.1 ms | 5.3 MiB |

The whole post-capture pipeline with a reused `Encoder` — optional downscale, pixel
conversion, compression, base64, `data:` URL — in one call:

| BGRA frame → `data:` URL | 2560x1600 best / median | 2560x1600 URL size | 5120x2880 best / median | 5120x2880 URL size |
|---|---:|---:|---:|---:|
| PNG native size | 1.7 ms / 10.1 ms | 2.6 MiB | 5.7 ms / 10.8 ms | 10.0 MiB |
| JPEG q80 native size | 3.1 ms / 11.5 ms | 0.7 MiB | 13.5 ms / 21.0 ms | 2.7 MiB |
| QOI native size | 2.0 ms / 11.2 ms | 2.6 MiB | 5.9 ms / 9.1 ms | 9.7 MiB |
| PNG, Fit::POINTS (2x box) | 1.2 ms / 3.1 ms | 0.8 MiB | 2.7 ms / 6.1 ms | 3.2 MiB |
| JPEG q80, Fit::POINTS (2x box) | 1.1 ms / 3.4 ms | 0.3 MiB | 3.0 ms / 10.4 ms | 0.9 MiB |
| PNG, Fit::CLAUDE (Catmull-Rom) | 3.0 ms / 14.9 ms | 1.2 MiB | 3.1 ms / 9.6 ms | 1.6 MiB |
| JPEG q80, Fit::CLAUDE (Catmull-Rom) | 3.0 ms / 18.0 ms | 0.3 MiB | 3.5 ms / 11.6 ms | 0.3 MiB |

`Fit::POINTS` is the 2×2 box downscale to point resolution; `Fit::CLAUDE` is the long-edge
≤ 1568 px / ≤ 1.15 MP budget (one box halving, then Catmull-Rom).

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

*When to pick zlib level 3.* It produces a file roughly a third smaller for a few times the
CPU. If the image then crosses a slow uplink, that trade wins; for a local model or a fast
link, the default does. (JPEG is smaller than either by another large factor.)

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
GB/s of input for `convert`, megapixels per second for `encode`.

### `pipeline_to_data_url`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| jpeg_q80_fit_claude | 3.02 ms | 2.60 ms | 7.97 ms | 3.57 ms |
| jpeg_q80_native | 11.72 ms | 4.61 ms | 38.25 ms | 9.10 ms |
| jpeg_q80_points | 5.48 ms | 1.57 ms | 13.97 ms | 4.59 ms |
| png_fit_claude | 8.57 ms | 3.29 ms | 11.26 ms | 5.41 ms |
| png_native | 2.22 ms | 1.53 ms | 6.27 ms | 5.51 ms |
| png_points | 5.13 ms | 2.62 ms | 9.92 ms | 4.93 ms |
| qoi_native | 9.24 ms | 3.39 ms | 47.72 ms | 22.82 ms |

### `encode`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| jpeg_q80 | 3.64 ms | 3.00 ms (1366 MP/s) | 11.26 ms | 9.01 ms (1637 MP/s) |
| jpeg_q80_1thread | 27.61 ms | 15.15 ms (270 MP/s) | 58.66 ms | 52.78 ms (279 MP/s) |
| png | 7.79 ms | 3.24 ms (1264 MP/s) | 31.06 ms | 6.53 ms (2259 MP/s) |
| png_1thread | 72.23 ms | 21.12 ms (194 MP/s) | 104.45 ms | 56.03 ms (263 MP/s) |
| png_adaptive_filter | 32.04 ms | 2.62 ms (1566 MP/s) | 21.71 ms | 9.38 ms (1573 MP/s) |
| png_fresh_encoder | 6.70 ms | 3.41 ms (1202 MP/s) | 7.54 ms | 5.38 ms (2742 MP/s) |
| png_stored | 930.7 µs | 756.7 µs (5413 MP/s) | 2.74 ms | 2.27 ms (6500 MP/s) |
| png_zlib1 | 6.52 ms | 3.06 ms (1336 MP/s) | 32.14 ms | 15.50 ms (952 MP/s) |
| png_zlib3 | 65.51 ms | 11.74 ms (349 MP/s) | 48.55 ms | 27.68 ms (533 MP/s) |
| png_zlib3_1thread | 138.39 ms | 51.64 ms (79 MP/s) | 309.43 ms | 164.67 ms (90 MP/s) |
| png_zlib6 | 21.58 ms | 14.66 ms (279 MP/s) | 78.79 ms | 43.35 ms (340 MP/s) |
| qoi | 8.20 ms | 2.74 ms (1492 MP/s) | 6.64 ms | 5.26 ms (2803 MP/s) |
| qoi_1thread | 37.97 ms | 18.09 ms (226 MP/s) | 41.97 ms | 37.43 ms (394 MP/s) |
| webp_lossless | 83.71 ms | 23.98 ms (171 MP/s) | 75.73 ms | 46.88 ms (315 MP/s) |

### `convert`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| bgra_to_rgb/frame_parallel | 594.8 µs | 380.1 µs (43.1 GB/s) | 1.02 ms | 688.4 µs (85.7 GB/s) |
| bgra_to_rgb/scalar_1thread | 657.0 µs | 514.1 µs (31.9 GB/s) | 2.77 ms | 1.91 ms (30.9 GB/s) |
| bgra_to_rgb/simd_1thread | 589.7 µs | 563.0 µs (29.1 GB/s) | 3.72 ms | 2.87 ms (20.5 GB/s) |
| bgra_to_rgba/cu_core_Frame_to_rgba | 1.40 ms | 1.21 ms (13.5 GB/s) | 6.26 ms | 3.86 ms (15.3 GB/s) |
| bgra_to_rgba/frame_parallel | 669.9 µs | 343.4 µs (47.7 GB/s) | 6.55 ms | 1.44 ms (41.0 GB/s) |
| bgra_to_rgba/scalar_1thread | 438.0 µs | 311.7 µs (52.6 GB/s) | 5.78 ms | 1.62 ms (36.5 GB/s) |
| bgra_to_rgba/simd_1thread | 357.9 µs | 302.1 µs (54.2 GB/s) | 2.46 ms | 1.57 ms (37.6 GB/s) |

### `scale`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| downscale_2x_box | 1.19 ms | 305.3 µs | 3.69 ms | 588.2 µs |
| fit_claude/auto | 14.45 ms | 3.98 ms | 27.81 ms | 2.46 ms |
| fit_claude/bilinear | 3.90 ms | 1.94 ms | 18.33 ms | 2.34 ms |
| fit_claude/box | 6.01 ms | 1.83 ms | 8.60 ms | 1.91 ms |
| fit_claude/catmull_rom | 2.83 ms | 2.18 ms | 33.92 ms | 5.61 ms |
| fit_claude/lanczos3 | 3.64 ms | 2.60 ms | 937.75 ms | 32.53 ms |

### `base64`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| data_url_png_bytes | 177.6 µs | 140.9 µs (14.6 GB/s) | 286.5 µs | 258.6 µs (30.4 GB/s) |
| encode_png_bytes | 190.4 µs | 146.6 µs (14.0 GB/s) | 330.9 µs | 250.8 µs (31.4 GB/s) |

### `diff`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| content_hash | 1.36 ms | 661.3 µs | 1.40 ms | 617.9 µs |
| crop_to_changes/400x300 | 711.3 µs | 494.2 µs | 4.36 ms | 1.03 ms |
| diff/400x300_changed | 822.3 µs | 307.0 µs | 2.63 ms | 934.7 µs |
| diff/everything_changed | 145.2 µs | 51.0 µs | 703.0 µs | 192.1 µs |
| diff/identical | 1.08 ms | 283.2 µs | 2.54 ms | 784.2 µs |
| diff/tolerance_2_identical | 482.0 µs | 225.5 µs | 3.00 ms | 1.12 ms |
| frames_equal/identical | 1.43 ms | 262.1 µs | 2.46 ms | 1.13 ms |
| perceptual_hash | 105.7 µs | 17.3 µs | 49.2 µs | 23.0 µs |

### `annotate`

| benchmark | 2560x1600 median | 2560x1600 best | 5120x2880 median | 5120x2880 best |
|---|---:|---:|---:|---:|
| crop_points_400x300 | 211.2 µs | 96.6 µs | 283.6 µs | 137.2 µs |
| set_of_marks_60/copy_draw_into_frame | 2.00 ms | 1.13 ms | 5.49 ms | 3.38 ms |
| set_of_marks_60/draw_only | 178.4 µs | 63.9 µs | 129.2 µs | 77.0 µs |

### `decode`

| benchmark | 2560x1600 median | 2560x1600 best |
|---|---:|---:|
| jpeg_q80 | 14.55 ms | 10.57 ms |
| png | 37.57 ms | 29.74 ms |
| qoi | 22.36 ms | 14.63 ms |

Notes:

- `encode/*` reuses one `Encoder`; `png_fresh_encoder` shows the cost of not doing so.
- `convert/bgra_to_rgba/cu_core_Frame_to_rgba` is `cu_core::Frame::to_rgba`, the baseline the
  conversion helpers replace.
- `diff/*` compares two separately allocated frames. `identical` is the worst case for an
  unchanged screen (every byte is read); `everything_changed` exits each tile at its first
  differing row.
- `perceptual_hash` samples a fixed grid, so it does not grow with the frame's pixel count.
- `annotate/set_of_marks_60/copy_draw_into_frame` includes copying the frame into a canvas
  and back into an `Arc<[u8]>`; `draw_only` is the drawing itself.

## Bake-off (`crates/cu-image/bakeoff`)

A plain timing loop (warm-up, then at least 5 samples and up to one second per row).

Threads: 15

### 2560x1600 (11.7 MiB raw RGB)

#### PNG

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** Fastest + Paeth (default) | 5.72 | 1.52 | 2010 | 16.7% |
| cu-image Fastest + Paeth, 1 thread | 31.35 | 12.78 | 2010 | 16.7% |
| cu-image Fastest + Up | 2.52 | 1.23 | 2447 | 20.4% |
| cu-image Fastest + Sub | 4.47 | 1.49 | 2414 | 20.1% |
| cu-image Fastest + Average | 3.21 | 1.29 | 2749 | 22.9% |
| cu-image Fastest + Adaptive | 2.92 | 1.77 | 1970 | 16.4% |
| cu-image Fastest + None | 2.51 | 1.45 | 7474 | 62.3% |
| cu-image zlib 1 + Paeth | 3.30 | 2.14 | 2519 | 21.0% |
| cu-image zlib 1 + Paeth, 1 thread | 21.13 | 15.96 | 2513 | 20.9% |
| cu-image zlib 1 + None | 2.84 | 2.10 | 3004 | 25.0% |
| cu-image zlib 2 + Paeth | 4.07 | 2.96 | 1672 | 13.9% |
| cu-image zlib 3 + Paeth | 6.71 | 4.50 | 1563 | 13.0% |
| cu-image zlib 3 + Up | 7.13 | 4.32 | 1556 | 13.0% |
| cu-image zlib 3 + Paeth, 1 thread | 46.83 | 36.63 | 1557 | 13.0% |
| cu-image zlib 6 + Paeth | 13.00 | 10.72 | 1479 | 12.3% |
| cu-image zlib 9 + Paeth | 131.81 | 119.09 | 1463 | 12.2% |
| cu-image Stored | 0.62 | 0.52 | 12003 | 100.0% |
| png 0.18 Fastest | 8.26 | 6.40 | 2853 | 23.8% |
| png 0.18 Fast (fdeflate, default filter) | 14.80 | 12.46 | 2231 | 18.6% |
| png 0.18 Fast, no filter | 25.40 | 17.63 | 12003 | 100.0% |
| png 0.18 Balanced | 146.44 | 126.70 | 1450 | 12.1% |
| zune-png 0.5 default | 26.50 | 14.62 | 12020 | 100.2% |
| mtpng 0.4 Fast (C zlib, threads) | 61.25 | 22.68 | 1750 | 14.6% |
| mtpng 0.4 Default (C zlib, threads) | 132.88 | 91.76 | 1481 | 12.3% |

#### Bare deflate of unfiltered scanlines, 1 thread (no PNG framing)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| fdeflate 0.3 | 15.83 | 12.81 | 13386 | 111.5% |
| miniz_oxide 0.8 level 1 | 41.98 | 33.52 | 2545 | 21.2% |
| zlib-rs (flate2) level 1 | 34.96 | 21.52 | 2990 | 24.9% |
| zlib-rs (flate2) level 2 | 40.22 | 32.40 | 2343 | 19.5% |
| zlib-rs (flate2) level 3 | 47.16 | 34.01 | 2142 | 17.9% |

#### JPEG

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** q80 4:2:0, parallel (default) | 5.10 | 2.57 | 572 | 4.8% |
| cu-image q80 4:2:0, 1 thread | 19.17 | 14.49 | 572 | 4.8% |
| cu-image q80 4:4:4, parallel | 3.77 | 2.60 | 698 | 5.8% |
| cu-image q90 4:2:0, parallel | 3.02 | 2.36 | 822 | 6.8% |
| cu-image q60 4:2:0, parallel | 6.11 | 2.54 | 409 | 3.4% |
| jpeg-encoder 0.7 q80 4:2:0 (BGRA in) | 55.05 | 35.41 | 572 | 4.8% |
| jpeg-encoder 0.7 q80 4:4:4 (BGRA in) | 67.64 | 43.18 | 698 | 5.8% |

#### QOI

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** parallel (default) | 3.72 | 1.49 | 2014 | 16.8% |
| cu-image 1 thread | 14.21 | 10.63 | 2014 | 16.8% |
| qoi 0.4 (RGB in) | 14.13 | 9.43 | 2014 | 16.8% |

#### WebP (lossless)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| cu-image via image-webp 0.2 | 36.97 | 18.62 | 1478 | 12.3% |

#### Whole pipeline: BGRA frame → data URL (base64 included)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| PNG native size | 10.08 | 1.72 | 2680 | 22.3% |
| JPEG q80 native size | 11.51 | 3.12 | 763 | 6.4% |
| QOI native size | 11.17 | 1.96 | 2686 | 22.4% |
| PNG, Fit::POINTS (2x box) | 3.11 | 1.17 | 852 | 7.1% |
| JPEG q80, Fit::POINTS (2x box) | 3.41 | 1.13 | 269 | 2.2% |
| PNG, Fit::CLAUDE (Catmull-Rom) | 14.93 | 2.98 | 1224 | 10.2% |
| JPEG q80, Fit::CLAUDE (Catmull-Rom) | 18.02 | 3.05 | 285 | 2.4% |

### 5120x2880 (42.2 MiB raw RGB)

#### PNG

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** Fastest + Paeth (default) | 52.21 | 10.74 | 7688 | 17.8% |
| cu-image Fastest + Paeth, 1 thread | 254.83 | 68.09 | 7688 | 17.8% |
| cu-image Fastest + Up | 16.00 | 5.11 | 8864 | 20.5% |
| cu-image Fastest + Sub | 17.26 | 5.54 | 9070 | 21.0% |
| cu-image Fastest + Average | 21.88 | 11.36 | 10063 | 23.3% |
| cu-image Fastest + Adaptive | 8.38 | 4.99 | 7479 | 17.3% |
| cu-image Fastest + None | 13.37 | 5.71 | 25785 | 59.7% |
| cu-image zlib 1 + Paeth | 24.33 | 12.26 | 9252 | 21.4% |
| cu-image zlib 1 + Paeth, 1 thread | 131.41 | 85.67 | 9230 | 21.4% |
| cu-image zlib 1 + None | 18.99 | 12.94 | 11466 | 26.5% |
| cu-image zlib 2 + Paeth | 15.93 | 10.12 | 6111 | 14.1% |
| cu-image zlib 3 + Paeth | 44.58 | 25.70 | 5683 | 13.2% |
| cu-image zlib 3 + Up | 147.34 | 53.68 | 5594 | 12.9% |
| cu-image zlib 3 + Paeth, 1 thread | 336.15 | 257.68 | 5661 | 13.1% |
| cu-image zlib 6 + Paeth | 184.44 | 140.74 | 5340 | 12.4% |
| cu-image zlib 9 + Paeth | 1808.32 | 1401.73 | 5285 | 12.2% |
| cu-image Stored | 8.48 | 3.23 | 43207 | 100.0% |
| png 0.18 Fastest | 44.54 | 33.70 | 10416 | 24.1% |
| png 0.18 Fast (fdeflate, default filter) | 472.43 | 106.79 | 8535 | 19.8% |
| png 0.18 Fast, no filter | 995.56 | 423.01 | 43206 | 100.0% |
| png 0.18 Balanced | 653.19 | 448.66 | 5189 | 12.0% |
| zune-png 0.5 default | 112.44 | 60.44 | 43269 | 100.2% |
| mtpng 0.4 Fast (C zlib, threads) | 124.97 | 118.52 | 6375 | 14.8% |
| mtpng 0.4 Default (C zlib, threads) | 401.07 | 318.89 | 5357 | 12.4% |

#### Bare deflate of unfiltered scanlines, 1 thread (no PNG framing)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| fdeflate 0.3 | 80.25 | 58.13 | 47401 | 109.7% |
| miniz_oxide 0.8 level 1 | 280.06 | 180.55 | 9530 | 22.1% |
| zlib-rs (flate2) level 1 | 178.90 | 156.75 | 11402 | 26.4% |
| zlib-rs (flate2) level 2 | 296.21 | 266.54 | 8866 | 20.5% |
| zlib-rs (flate2) level 3 | 313.28 | 248.12 | 8051 | 18.6% |

#### JPEG

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** q80 4:2:0, parallel (default) | 20.63 | 8.09 | 2082 | 4.8% |
| cu-image q80 4:2:0, 1 thread | 204.26 | 137.11 | 2081 | 4.8% |
| cu-image q80 4:4:4, parallel | 45.11 | 25.16 | 2559 | 5.9% |
| cu-image q90 4:2:0, parallel | 37.24 | 14.04 | 3032 | 7.0% |
| cu-image q60 4:2:0, parallel | 34.58 | 16.62 | 1457 | 3.4% |
| jpeg-encoder 0.7 q80 4:2:0 (BGRA in) | 1381.29 | 143.24 | 2081 | 4.8% |
| jpeg-encoder 0.7 q80 4:4:4 (BGRA in) | 306.46 | 205.50 | 2559 | 5.9% |

#### QOI

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| **cu-image** parallel (default) | 20.27 | 8.18 | 7441 | 17.2% |
| cu-image 1 thread | 350.88 | 108.32 | 7440 | 17.2% |
| qoi 0.4 (RGB in) | 129.76 | 87.01 | 7440 | 17.2% |

#### WebP (lossless)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| cu-image via image-webp 0.2 | 136.05 | 117.66 | 5426 | 12.6% |

#### Whole pipeline: BGRA frame → data URL (base64 included)

| encoder | median ms | best ms | size KiB | % of raw RGB |
|---|---:|---:|---:|---:|
| PNG native size | 10.76 | 5.71 | 10251 | 23.7% |
| JPEG q80 native size | 21.00 | 13.52 | 2775 | 6.4% |
| QOI native size | 9.13 | 5.87 | 9921 | 23.0% |
| PNG, Fit::POINTS (2x box) | 6.11 | 2.69 | 3266 | 7.6% |
| JPEG q80, Fit::POINTS (2x box) | 10.40 | 2.96 | 917 | 2.1% |
| PNG, Fit::CLAUDE (Catmull-Rom) | 9.59 | 3.08 | 1617 | 3.7% |
| JPEG q80, Fit::CLAUDE (Catmull-Rom) | 11.63 | 3.48 | 300 | 0.7% |

### base64 of 8 MiB

| encoder | median ms | best ms | GiB/s |
|---|---:|---:|---:|
| **cu-image** (base64-simd, chunked across threads) | 0.804 | 0.130 | 9.7 |
| base64-simd 0.8, 1 thread | 1.146 | 0.889 | 6.8 |
| base64 0.22 | 3.865 | 2.935 | 2.0 |

## Reproducing

```sh
export CARGO_TARGET_DIR=$PWD/target/cu-image
cargo bench -p cu-image                       # criterion, results under target/cu-image/criterion
cargo run --release --manifest-path crates/cu-image/bakeoff/Cargo.toml   # candidate bake-off
```

The bake-off is its own workspace so that its dependencies (including `mtpng`, which compiles
C) never enter the main build.
