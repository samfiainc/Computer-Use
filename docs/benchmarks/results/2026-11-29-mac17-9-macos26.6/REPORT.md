# cu-bench report: 2026-11-29-mac17-9-macos26.6

**Machine:** Apple M5 Pro (Mac17,9), 15 logical CPUs (5P+10E), 24 GB RAM, macOS 26.6 (25G72), bare metal  
**Power:** Now drawing from 'AC Power'  
**Load average:** before 25.59 27.13 63.45, after 15.85 21.16 49.41  
**Permissions:** Screen Recording not granted, Accessibility not granted, post events not granted  
**Build:** cu-bench 0.1.0 (release), git d0d1435f6831, rustc 1.98.1 (48a229cea 2026-09-01)  
**Baseline tools found:** osascript (version unknown), python3 (Python 3.9.6), screencapture (version unknown)

> **Warning:** machine was loaded: 1-min load average 25.6 on 15 logical CPUs (> 50%); treat medians as pessimistic and prefer min/p50 CIs.

> the capture backend reported no displays to this process (display metadata missing)

All times are wall-clock per operation (median and tail of successful samples, warm-up excluded). Tiers: **T0** in-process library call, **T1** round trip to a resident server, **T2** fresh process per call. `cold` = first call in a fresh process. Bytes and tokens are medians of the produced payload; tokens use the `cu-observe` heuristic estimator, a labelled proxy, not a provider tokenizer.

## Accessibility

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A1 | is-trusted | cu | T0 | warm | 10000 | 458 ns | 510 ns | 854 ns | 301 µs | 100.0 | 0.0 | - | - |
| A1 | permissions | cu | T0 | warm | 1566 | 12.0 ms | 16.6 ms | 23.1 ms | 89.0 ms | 100.0 | 0.0 | - | - |

<details><summary>What each row measures</summary>

- `A1/is-trusted cu T0 warm` — Accessibility is_trusted() (via Rust API, in-process; data: live OS (read-only))
- `A1/permissions cu T0 warm` — uncached Screen Recording preflight (via Rust API, in-process; data: live OS (read-only))

</details>

## Apps and windows

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| P1 | daemon-running-apps | cu | T1 | warm | 2000 | 60.5 µs | 151 µs | 859 µs | 3.64 ms | 100.0 | 0.0 | 16 items | - |
| P1 | daemon-windows | cu | T1 | warm | 2000 | 617 µs | 968 µs | 2.57 ms | 11.8 ms | 100.0 | 0.0 | 58 items | - |
| P1 | frontmost | cu | T0 | warm | 5000 | 1.46 µs | 1.75 µs | 11.8 µs | 2.11 ms | 100.0 | 0.0 | - | - |
| P1 | mcp-list-apps | cu | T1 | warm | 1000 | 116 µs | 280 µs | 2.31 ms | 10.5 ms | 100.0 | 0.0 | 2.8 KiB | - |
| P1 | mcp-list-windows | cu | T1 | warm | 1000 | 921 µs | 1.20 ms | 2.89 ms | 5.24 ms | 100.0 | 0.0 | 16.5 KiB | - |
| P1 | running-apps | cu | T0 | warm | 2000 | 195 µs | 373 µs | 2.01 ms | 8.83 ms | 100.0 | 0.0 | 16 items | - |
| P1 | running-apps | cu | T0 | cold | 30 | 24.3 ms | 42.9 ms | 113 ms* | 127 ms | 100.0 | 0.0 | 16 items | - |
| P1 | spawn-running-apps | cu | T2 | warm | 50 | 60.5 ms | 123 ms | 161 ms* | 182 ms | 100.0 | 0.0 | 16 items | - |
| P1 | spawn-windows | cu | T2 | warm | 50 | 53.1 ms | 69.9 ms | 117 ms* | 132 ms | 100.0 | 0.0 | 58 items | - |
| P1 | windows | cu | T0 | warm | 2000 | 622 µs | 910 µs | 2.26 ms | 19.4 ms | 100.0 | 0.0 | 58 items | - |
| P1 | windows | cu | T0 | cold | 30 | 18.0 ms | 24.8 ms | 29.6 ms* | 30.2 ms | 100.0 | 0.0 | 58 items | - |

<details><summary>What each row measures</summary>

- `P1/daemon-running-apps cu T1 warm` — list running apps (bytes column = items returned) through the daemon (via cu-daemon child process over a Unix socket; data: live OS (read-only) in the daemon process)
- `P1/daemon-windows cu T1 warm` — list windows (bytes column = items returned) through the daemon (via cu-daemon child process over a Unix socket; data: live OS (read-only) in the daemon process)
- `P1/frontmost cu T0 warm` — frontmost app (via Rust API, in-process; data: live OS (read-only))
- `P1/mcp-list-apps cu T1 warm` — MCP tools/call list_apps round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: live OS (read-only) in the MCP server process)
- `P1/mcp-list-windows cu T1 warm` — MCP tools/call list_windows round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: live OS (read-only) in the MCP server process)
- `P1/running-apps cu T0 warm` — list running apps (bytes column = items returned) (via Rust API, in-process; data: live OS (read-only))
- `P1/running-apps cu T0 cold` — list running apps (bytes column = items returned) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once running-apps`
- `P1/spawn-running-apps cu T2 warm` — list running apps (bytes column = items returned) — whole process per call: spawn, backend setup, op, exit (via process spawn (cu-bench __once; stands in for the cu CLI until it lands); data: live OS (read-only)); command: `cu-bench __once running-apps`
- `P1/spawn-windows cu T2 warm` — list windows, front to back (bytes column = items returned) — whole process per call: spawn, backend setup, op, exit (via process spawn (cu-bench __once; stands in for the cu CLI until it lands); data: live OS (read-only)); command: `cu-bench __once windows`
- `P1/windows cu T0 warm` — list windows, front to back (bytes column = items returned) (via Rust API, in-process; data: live OS (read-only))
- `P1/windows cu T0 cold` — list windows, front to back (bytes column = items returned) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once windows`

</details>

## Capture, scaling and encoding

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| C1 | daemon-displays | cu | T1 | warm | 0 | - | - | - | - | 0.0 | 0.0 | - | - |
| C1 | displays | cu | T0 | warm | 0 | - | - | - | - | 0.0 | 0.0 | - | - |
| C1 | displays | cu | T0 | cold | 0 | - | - | - | - | 0.0 | 0.0 | - | - |
| C1 | spawn-displays | cu | T2 | warm | 0 | - | - | - | - | 0.0 | 0.0 | - | - |
| C2 | daemon-capture-shm-mock | cu | T1 | warm | 2000 | 730 µs | 1.37 ms | 6.49 ms | 39.7 ms | 100.0 | 0.0 | 15.62 MiB | - |
| C5 | box-2x-points | cu | T0 | warm | 1000 | 234 µs | 548 µs | 1.46 ms | 8.57 ms | 100.0 | 0.0 | 3.91 MiB | - |
| C5 | fit-claude | cu | T0 | warm | 1000 | 2.22 ms | 3.98 ms | 14.2 ms | 36.0 ms | 100.0 | 0.0 | 4.39 MiB | - |
| C5 | max-1280 | cu | T0 | warm | 1000 | 231 µs | 670 µs | 11.7 ms | 19.7 ms | 100.0 | 0.0 | 3.91 MiB | - |
| C6 | 5k-jpeg80-claude+b64 | cu | T0 | warm | 300 | 4.67 ms | 10.9 ms | 34.5 ms* | 65.2 ms | 100.0 | 0.0 | 299.7 KiB | - |
| C6 | 5k-png-native+b64 | cu | T0 | warm | 100 | 7.53 ms | 18.0 ms | 54.0 ms* | 78.3 ms | 100.0 | 0.0 | 10.01 MiB | - |
| C6 | base64-1MiB | cu | T0 | warm | 2000 | 122 µs | 312 µs | 4.46 ms | 15.9 ms | 100.0 | 0.0 | 1.33 MiB | - |
| C6 | encode-jpeg-claude | cu | T0 | cold | 30 | 4.79 ms | 13.2 ms | 23.3 ms* | 24.6 ms | 100.0 | 0.0 | 285.4 KiB | - |
| C6 | jpeg80-claude+b64 | cu | T0 | warm | 1000 | 5.03 ms | 11.4 ms | 32.0 ms | 89.0 ms | 100.0 | 0.0 | 285.4 KiB | - |
| C6 | jpeg80-max1280+b64 | cu | T0 | warm | 1000 | 1.62 ms | 4.14 ms | 15.1 ms | 22.4 ms | 100.0 | 0.0 | 269.4 KiB | - |
| C6 | jpeg80-native+b64 | cu | T0 | warm | 300 | 3.55 ms | 7.84 ms | 32.4 ms* | 46.1 ms | 100.0 | 0.0 | 763.2 KiB | - |
| C6 | jpeg80-openai-high+b64 | cu | T0 | warm | 1000 | 2.93 ms | 8.33 ms | 18.2 ms | 36.5 ms | 100.0 | 0.0 | 238.9 KiB | - |
| C6 | mcp-screenshot-mock | cu | T1 | warm | 300 | 7.01 ms | 8.94 ms | 24.4 ms* | 44.5 ms | 100.0 | 0.0 | 152.5 KiB | - |
| C6 | png-claude+b64 | cu | T0 | warm | 1000 | 3.63 ms | 11.9 ms | 29.3 ms | 49.5 ms | 100.0 | 0.0 | 1.20 MiB | - |
| C6 | png-native+b64 | cu | T0 | warm | 300 | 2.28 ms | 6.74 ms | 18.0 ms* | 30.5 ms | 100.0 | 0.0 | 2.62 MiB | - |
| C6 | png-points+b64 | cu | T0 | warm | 1000 | 1.66 ms | 7.74 ms | 16.8 ms | 31.5 ms | 100.0 | 0.0 | 851.6 KiB | - |
| C6 | spawn-encode-jpeg-claude | cu | T2 | warm | 50 | 92.6 ms | 134 ms | 177 ms* | 196 ms | 100.0 | 0.0 | 285.4 KiB | - |

<details><summary>What each row measures</summary>

- `C1/daemon-displays cu T1 warm` — list displays (bytes column = items returned) through the daemon (via cu-daemon child process over a Unix socket; data: live OS (read-only) in the daemon process); first error: returned no displays
- `C1/displays cu T0 warm` — list displays (bytes column = items returned) (via Rust API, in-process; data: live OS (read-only)); first error: returned no displays
- `C1/displays cu T0 cold` — list displays (bytes column = items returned) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once displays`; first error: returned no displays
- `C1/spawn-displays cu T2 warm` — list displays (bytes column = items returned) — whole process per call: spawn, backend setup, op, exit (via process spawn (cu-bench __once; stands in for the cu CLI until it lands); data: live OS (read-only)); command: `cu-bench __once displays`; first error: returned no displays
- `C2/daemon-capture-shm-mock cu T1 warm` — capture of the mock 2560x1600 frame through the daemon (pixels via shared memory) (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `C5/box-2x-points cu T0 warm` — downscale 2560x1600 BGRA to box-2x-points (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C5/fit-claude cu T0 warm` — downscale 2560x1600 BGRA to fit-claude (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C5/max-1280 cu T0 warm` — downscale 2560x1600 BGRA to max-1280 (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/5k-jpeg80-claude+b64 cu T0 warm` — BGRA frame → 5k-jpeg80-claude+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 5120x2880 desktop)
- `C6/5k-png-native+b64 cu T0 warm` — BGRA frame → 5k-png-native+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 5120x2880 desktop)
- `C6/base64-1MiB cu T0 warm` — base64 of 1 MiB (cu_image::base64::encode_into, reused buffer) (via Rust API, in-process; data: deterministic bytes)
- `C6/encode-jpeg-claude cu T0 cold` — JPEG q80 at Fit::CLAUDE + base64 of a synthetic frame — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: synthetic 2560x1600 desktop); command: `cu-bench __once encode-jpeg-claude`
- `C6/jpeg80-claude+b64 cu T0 warm` — BGRA frame → jpeg80-claude+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/jpeg80-max1280+b64 cu T0 warm` — BGRA frame → jpeg80-max1280+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/jpeg80-native+b64 cu T0 warm` — BGRA frame → jpeg80-native+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/jpeg80-openai-high+b64 cu T0 warm` — BGRA frame → jpeg80-openai-high+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/mcp-screenshot-mock cu T1 warm` — MCP tools/call screenshot round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: mock backend in the MCP server process)
- `C6/png-claude+b64 cu T0 warm` — BGRA frame → png-claude+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/png-native+b64 cu T0 warm` — BGRA frame → png-native+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/png-points+b64 cu T0 warm` — BGRA frame → png-points+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/spawn-encode-jpeg-claude cu T2 warm` — JPEG q80 at Fit::CLAUDE + base64 of a synthetic frame — whole process per call: spawn, backend setup, op, exit (via process spawn (cu-bench __once; stands in for the cu CLI until it lands); data: synthetic 2560x1600 desktop); command: `cu-bench __once encode-jpeg-claude`

</details>

## Input

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| I0 | click | cu | T0 | warm | 5000 | 18.0 ns | 20.0 ns | 24.0 ns | 1.62 µs | 100.0 | 0.0 | - | - |
| I0 | key-chord | cu | T0 | warm | 5000 | 50.0 ns | 58.0 ns | 61.0 ns | 760 ns | 100.0 | 0.0 | - | - |
| I0 | type-100-ascii | cu | T0 | warm | 5000 | 224 ns | 239 ns | 385 ns | 6.56 µs | 100.0 | 0.0 | - | - |
| I0 | type-100-unicode | cu | T0 | warm | 5000 | 1.58 µs | 1.92 µs | 4.58 µs | 1.03 ms | 100.0 | 0.0 | - | - |
| I1 | cursor | cu | T0 | warm | 10000 | 104 ns | 117 ns | 130 ns | 2.60 µs | 100.0 | 0.0 | - | - |
| I1 | cursor | cu | T0 | cold | 30 | 10.2 µs | 13.1 µs | 25.3 µs* | 28.8 µs | 100.0 | 0.0 | - | - |
| I1 | daemon-cursor | cu | T1 | warm | 2000 | 9.10 µs | 25.8 µs | 94.2 µs | 2.70 ms | 100.0 | 0.0 | - | - |
| I1 | spawn-cursor | cu | T2 | warm | 50 | 35.2 ms | 48.3 ms | 75.5 ms* | 75.7 ms | 100.0 | 0.0 | - | - |

<details><summary>What each row measures</summary>

- `I0/click cu T0 warm` — plan synthetic events for click: move + down + up (cu_input::Driver + NullSink: nothing is posted) (via Rust API, in-process; data: none (no OS calls))
- `I0/key-chord cu T0 warm` — plan synthetic events for key chord cmd+shift+a (modifier presses included) (cu_input::Driver + NullSink: nothing is posted) (via Rust API, in-process; data: none (no OS calls))
- `I0/type-100-ascii cu T0 warm` — plan synthetic events for type 100 ASCII characters (cu_input::Driver + NullSink: nothing is posted) (via Rust API, in-process; data: none (no OS calls))
- `I0/type-100-unicode cu T0 warm` — plan synthetic events for type 100 characters with accents, CJK and emoji (cu_input::Driver + NullSink: nothing is posted) (via Rust API, in-process; data: none (no OS calls))
- `I1/cursor cu T0 warm` — read cursor position (via Rust API, in-process; data: live OS (read-only))
- `I1/cursor cu T0 cold` — read cursor position — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once cursor`
- `I1/daemon-cursor cu T1 warm` — cursor position through the daemon (via cu-daemon child process over a Unix socket; data: live OS (read-only) in the daemon process)
- `I1/spawn-cursor cu T2 warm` — read cursor position — whole process per call: spawn, backend setup, op, exit (via process spawn (cu-bench __once; stands in for the cu CLI until it lands); data: live OS (read-only)); command: `cu-bench __once cursor`

</details>

## OCR

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| O1 | ocr-accurate | cu | T0 | warm | 24 | 632 ms | 871 ms | 927 ms* | 941 ms | 100.0 | 0.0 | 3.9 KiB | - |
| O1 | ocr-accurate | cu | T0 | cold | 19 | 679 ms | 927 ms | 1.02 s* | 1.03 s | 100.0 | 0.0 | 3.9 KiB | - |
| O1 | ocr-fast | cu | T0 | warm | 157 | 116 ms | 165 ms | 225 ms* | 364 ms | 100.0 | 0.0 | 4.1 KiB | - |
| O1 | ocr-fast | cu | T0 | cold | 30 | 157 ms | 227 ms | 362 ms* | 392 ms | 100.0 | 0.0 | 4.1 KiB | - |
| O1 | spawn-ocr-fast | cu | T2 | warm | 50 | 263 ms | 371 ms | 448 ms* | 487 ms | 100.0 | 0.0 | 4.1 KiB | - |
| O2 | ocr-accurate-region | cu | T0 | warm | 55 | 308 ms | 406 ms | 682 ms* | 735 ms | 100.0 | 0.0 | 1.4 KiB | - |
| O2 | ocr-fast-region | cu | T0 | warm | 451 | 40.1 ms | 53.9 ms | 81.8 ms* | 159 ms | 100.0 | 0.0 | 1.3 KiB | - |

<details><summary>What each row measures</summary>

- `O1/ocr-accurate cu T0 warm` — Vision OCR, accurate level, full synthetic 2560x1600 frame (via Rust API, in-process; data: synthetic desktop frame (no capture))
- `O1/ocr-accurate cu T0 cold` — Vision OCR, accurate level, full synthetic 2560x1600 frame — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: synthetic desktop frame (no capture)); command: `cu-bench __once ocr-accurate`
- `O1/ocr-fast cu T0 warm` — Vision OCR, fast level, full synthetic 2560x1600 frame (via Rust API, in-process; data: synthetic desktop frame (no capture))
- `O1/ocr-fast cu T0 cold` — Vision OCR, fast level, full synthetic 2560x1600 frame — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: synthetic desktop frame (no capture)); command: `cu-bench __once ocr-fast`
- `O1/spawn-ocr-fast cu T2 warm` — Vision OCR, fast level, full synthetic 2560x1600 frame — whole process per call: spawn, backend setup, op, exit (via process spawn (cu-bench __once; stands in for the cu CLI until it lands); data: synthetic desktop frame (no capture)); command: `cu-bench __once ocr-fast`
- `O2/ocr-accurate-region cu T0 warm` — Vision OCR, accurate level, 800x600 px region (via Rust API, in-process; data: synthetic desktop frame (no capture))
- `O2/ocr-fast-region cu T0 warm` — Vision OCR, fast level, 800x600 px region (via Rust API, in-process; data: synthetic desktop frame (no capture))

</details>

## Observation build and render

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| F1 | observe+outline-electron | cu | T0 | warm | 1000 | 208 µs | 325 µs | 597 µs | 2.34 ms | 100.0 | 0.0 | 2.0 KiB | 604 |
| F1 | observe+outline-finder | cu | T0 | warm | 1000 | 206 µs | 308 µs | 595 µs | 5.09 ms | 100.0 | 0.0 | 3.4 KiB | 1302 |
| F1 | observe+outline-safari | cu | T0 | warm | 1000 | 85.5 µs | 127 µs | 303 µs | 2.05 ms | 100.0 | 0.0 | 1.4 KiB | 398 |
| F1 | observe+outline-settings | cu | T0 | warm | 1000 | 90.1 µs | 140 µs | 256 µs | 1.01 ms | 100.0 | 0.0 | 1.9 KiB | 599 |
| F1 | observe+outline-synthetic-2k | cu | T0 | warm | 1000 | 260 µs | 382 µs | 926 µs | 15.8 ms | 100.0 | 0.0 | 1.4 KiB | 454 |
| F1 | observe-mock | cu | T0 | cold | 30 | 5.44 ms | 8.15 ms | 19.4 ms* | 23.4 ms | 100.0 | 0.0 | 3.4 KiB | 1302 |
| F1 | raw-tree-json-finder | cu | T0 | warm | 1000 | 122 µs | 153 µs | 242 µs | 2.55 ms | 100.0 | 0.0 | 90.3 KiB | 31353 |
| F1 | render-compact-finder | cu | T0 | warm | 2000 | 44.5 µs | 53.5 µs | 115 µs | 800 µs | 100.0 | 0.0 | 3.0 KiB | 1071 |
| F1 | render-html-finder | cu | T0 | warm | 2000 | 45.1 µs | 60.7 µs | 149 µs | 8.18 ms | 100.0 | 0.0 | 4.1 KiB | 1522 |
| F1 | render-json-finder | cu | T0 | warm | 2000 | 48.8 µs | 60.0 µs | 118 µs | 7.95 ms | 100.0 | 0.0 | 4.7 KiB | 1654 |
| F1 | render-markdown-finder | cu | T0 | warm | 2000 | 52.8 µs | 72.0 µs | 161 µs | 447 µs | 100.0 | 0.0 | 4.1 KiB | 1652 |
| F1 | render-outline-finder | cu | T0 | warm | 2000 | 36.6 µs | 46.6 µs | 110 µs | 282 µs | 100.0 | 0.0 | 3.4 KiB | 1302 |
| F1 | spawn-observe-mock | cu | T2 | warm | 50 | 13.2 ms | 21.0 ms | 52.4 ms* | 63.6 ms | 100.0 | 0.0 | 3.4 KiB | 1302 |

<details><summary>What each row measures</summary>

- `F1/observe+outline-electron cu T0 warm` — observe() + outline render, electron fixture (prune, marks, fuse, render; tokens = estimate) (via Rust API, in-process; data: cu-observe fixture on MockComputer)
- `F1/observe+outline-finder cu T0 warm` — observe() + outline render, finder fixture (prune, marks, fuse, render; tokens = estimate) (via Rust API, in-process; data: cu-observe fixture on MockComputer)
- `F1/observe+outline-safari cu T0 warm` — observe() + outline render, safari fixture (prune, marks, fuse, render; tokens = estimate) (via Rust API, in-process; data: cu-observe fixture on MockComputer)
- `F1/observe+outline-settings cu T0 warm` — observe() + outline render, settings fixture (prune, marks, fuse, render; tokens = estimate) (via Rust API, in-process; data: cu-observe fixture on MockComputer)
- `F1/observe+outline-synthetic-2k cu T0 warm` — observe() + outline render, synthetic-2k fixture (prune, marks, fuse, render; tokens = estimate) (via Rust API, in-process; data: cu-observe fixture on MockComputer)
- `F1/observe-mock cu T0 cold` — observe() + outline render of the Finder fixture — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: cu-observe Finder fixture on MockComputer); command: `cu-bench __once observe-mock`
- `F1/raw-tree-json-finder cu T0 warm` — serialize the raw Finder AX tree as JSON (the unpruned baseline payload) (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/render-compact-finder cu T0 warm` — render a built Finder observation as compact (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/render-html-finder cu T0 warm` — render a built Finder observation as html (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/render-json-finder cu T0 warm` — render a built Finder observation as json (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/render-markdown-finder cu T0 warm` — render a built Finder observation as markdown (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/render-outline-finder cu T0 warm` — render a built Finder observation as outline (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/spawn-observe-mock cu T2 warm` — observe() + outline render of the Finder fixture — whole process per call: spawn, backend setup, op, exit (via process spawn (cu-bench __once; stands in for the cu CLI until it lands); data: cu-observe Finder fixture on MockComputer); command: `cu-bench __once observe-mock`

</details>

## Round trips and process overhead

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| X1 | action-json-dispatch-mock | cu | T0 | warm | 5000 | 220 ns | 250 ns | 279 ns | 16.9 µs | 100.0 | 0.0 | - | - |
| X1 | backend | cu | T0 | cold | 30 | 29.1 ms | 39.8 ms | 55.3 ms* | 60.6 ms | 100.0 | 0.0 | - | - |
| X1 | daemon-batch10-mock | cu | T1 | warm | 2000 | 12.9 µs | 33.9 µs | 191 µs | 5.78 ms | 100.0 | 0.0 | - | - |
| X1 | daemon-click-mock | cu | T1 | warm | 5000 | 8.38 µs | 22.5 µs | 98.6 µs | 6.89 ms | 100.0 | 0.0 | - | - |
| X1 | daemon-cursor-mock | cu | T1 | warm | 10000 | 7.67 µs | 20.2 µs | 88.4 µs | 2.68 ms | 100.0 | 0.0 | - | - |
| X1 | daemon-ping | cu | T1 | warm | 10000 | 8.29 µs | 21.8 µs | 98.3 µs | 6.39 ms | 100.0 | 0.0 | - | - |
| X1 | mcp-click-mock | cu | T1 | warm | 5000 | 17.1 µs | 48.7 µs | 195 µs | 9.00 ms | 100.0 | 0.0 | 127 B | - |
| X1 | mcp-ping | cu | T1 | warm | 10000 | 9.12 µs | 28.2 µs | 251 µs | 9.00 ms | 100.0 | 0.0 | 40 B | - |
| X1 | mcp-tools-list | cu | T1 | warm | 2000 | 273 µs | 411 µs | 2.08 ms | 8.10 ms | 100.0 | 0.0 | 16.0 KiB | - |
| X1 | noop | osascript | T2 | warm | 200 | 63.3 ms | 97.1 ms | 150 ms* | 181 ms | 100.0 | 0.0 | - | - |
| X1 | spawn-floor | true | T2 | warm | 200 | 1.93 ms | 3.06 ms | 3.92 ms* | 4.78 ms | 100.0 | 0.0 | - | - |
| X1 | spawn-noop | cu | T2 | warm | 50 | 6.78 ms | 9.98 ms | 23.1 ms* | 31.1 ms | 100.0 | 0.0 | - | - |
| X1 | trait-call-mock | cu | T0 | warm | 10000 | 6.00 ns | 8.00 ns | 11.0 ns | 6.70 µs | 100.0 | 0.0 | - | - |

<details><summary>What each row measures</summary>

- `X1/action-json-dispatch-mock cu T0 warm` — parse an Action from JSON and Backend::perform it on MockComputer (via Rust API, in-process; data: mock backend)
- `X1/backend cu T0 cold` — construct computer_use::system_backend() — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS); command: `cu-bench __once backend`
- `X1/daemon-batch10-mock cu T1 warm` — one batch call with 10 clicks through the daemon (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `X1/daemon-click-mock cu T1 warm` — Backend::perform(click) through the daemon (mock records it) (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `X1/daemon-cursor-mock cu T1 warm` — cursor_position() through the daemon (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `X1/daemon-ping cu T1 warm` — daemon ping round trip (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `X1/mcp-click-mock cu T1 warm` — MCP tools/call click round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: mock backend in the MCP server process)
- `X1/mcp-ping cu T1 warm` — MCP ping round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: mock backend in the MCP server process)
- `X1/mcp-tools-list cu T1 warm` — MCP tools/list round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: mock backend in the MCP server process)
- `X1/noop osascript T2 warm` — osascript noop (AppleScript runtime start with no Apple Events: the floor for any osascript-based tool) (via spawn per call (osascript); data: live OS); command: `osascript -e 'return 0'`
- `X1/spawn-floor true T2 warm` — true spawn-floor (process spawn floor: fork/exec/exit of a trivial binary) (via spawn per call (true); data: live OS); command: `/usr/bin/true`
- `X1/spawn-noop cu T2 warm` — no-op (process start + exit only) — whole process per call: spawn, backend setup, op, exit (via process spawn (cu-bench __once; stands in for the cu CLI until it lands); data: none); command: `cu-bench __once noop`
- `X1/trait-call-mock cu T0 warm` — cursor_position() through the Backend trait object (dispatch floor) (via Rust API, in-process; data: mock backend)

</details>

## Selectors, lookup and hit testing

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1 | fuzzy-find-best | cu | T0 | warm | 2000 | 52.2 µs | 67.4 µs | 137 µs | 2.40 ms | 100.0 | 0.0 | 2 items | - |
| Q1 | index-build | cu | T0 | warm | 2000 | 52.2 µs | 65.5 µs | 147 µs | 2.50 ms | 100.0 | 0.0 | - | - |
| Q1 | select-all-buttons | cu | T0 | warm | 2000 | 7.62 µs | 8.59 µs | 42.1 µs | 3.43 ms | 100.0 | 0.0 | 12 items | - |
| Q1 | select-button-10k | cu | T0 | warm | 300 | 210 µs | 490 µs | 1.58 ms* | 3.11 ms | 100.0 | 0.0 | 589 items | - |
| Q1 | select-row-has-text | cu | T0 | warm | 2000 | 19.3 µs | 23.3 µs | 77.4 µs | 531 µs | 100.0 | 0.0 | 65 items | - |
| Q1 | select-search-field | cu | T0 | warm | 2000 | 12.8 µs | 14.3 µs | 40.5 µs | 2.00 ms | 100.0 | 0.0 | 41 items | - |
| Q2 | find-by-id-10k | cu | T0 | warm | 2000 | 29.6 µs | 45.6 µs | 171 µs | 6.75 ms | 100.0 | 0.0 | - | - |
| Q3 | hit-test-10k | cu | T0 | warm | 5000 | 28.2 µs | 46.8 µs | 127 µs | 6.10 ms | 100.0 | 0.0 | - | - |

<details><summary>What each row measures</summary>

- `Q1/fuzzy-find-best cu T0 warm` — cu_query::find_best("search") ranking on the Finder tree; bytes column = matches (via Rust API, in-process; data: cu-observe Finder fixture)
- `Q1/index-build cu T0 warm` — cu_query::Index::new on the Finder tree (via Rust API, in-process; data: cu-observe Finder fixture)
- `Q1/select-all-buttons cu T0 warm` — cu_query::select_all("button") on the Finder tree, parse included; bytes column = matches (via Rust API, in-process; data: cu-observe Finder fixture)
- `Q1/select-button-10k cu T0 warm` — cu_query::select_all("button:enabled") on a 10003-node tree; bytes column = matches (via Rust API, in-process; data: synthetic 10k-node tree)
- `Q1/select-row-has-text cu T0 warm` — cu_query::select_all("row:has(text)") on the Finder tree, parse included; bytes column = matches (via Rust API, in-process; data: cu-observe Finder fixture)
- `Q1/select-search-field cu T0 warm` — cu_query::select_all("searchfield, textfield") on the Finder tree, parse included; bytes column = matches (via Rust API, in-process; data: cu-observe Finder fixture)
- `Q2/find-by-id-10k cu T0 warm` — Element::find_by_id, worst case (last of 10003 nodes) (via Rust API, in-process; data: synthetic 10k-node tree)
- `Q3/hit-test-10k cu T0 warm` — Element::hit_test on a 10003-node tree (via Rust API, in-process; data: synthetic 10k-node tree)

</details>

`*` p99 is indicative: fewer than 1,000 samples.

## Not measured in this run

| case | reason |
|---|---|
| `A2/element-at-centre cu T0 warm` — AX element_at(centre of main display) | no main display reported, so no point to hit-test |
| `A3/focused-element cu T0 warm` — AX focused_element() | Accessibility not granted to this process |
| `A4/Finder-full cu T0 warm` — AX tree snapshot of Finder (full); bytes column = node count | Accessibility not granted to this process |
| `A4/Finder-limited-200 cu T0 warm` — AX tree snapshot of Finder (limited-200); bytes column = node count | Accessibility not granted to this process |
| `A4/Finder-visible cu T0 warm` — AX tree snapshot of Finder (visible); bytes column = node count | Accessibility not granted to this process |
| `A4/ax-tree-frontmost cu T0 cold` — AX tree of the frontmost app (visible only) — first call in a fresh process (measured inside the child) | Accessibility not granted to this process |
| `A4/see-finder peekaboo T2 warm` — peekaboo see-finder (cached (default, ~1.5 s AX cache)) | peekaboo not installed (cu-bench never installs tools) |
| `A4/see-finder-fresh peekaboo T2 warm` — peekaboo see-finder-fresh (--fresh bypasses the AX cache) | peekaboo not installed (cu-bench never installs tools) |
| `C2/capture-cached cu T0 warm` — capture main display, cached (max_age 50 ms) to an in-memory BGRA frame | Screen Recording not granted to this process |
| `C2/capture-fresh cu T0 warm` — capture main display, fresh (max_age 0) to an in-memory BGRA frame | Screen Recording not granted to this process |
| `C2/capture-fresh cu T0 cold` — main display capture, fresh (max_age 0) — first call in a fresh process (measured inside the child) | Screen Recording not granted to this process |
| `C2/grab mss T2 warm` — mss grab (Python CoreGraphics capture floor (process per call; the in-process T0 number needs a resident Python host)) | python module mss not installed |
| `C2/image-screen peekaboo T2 warm` — peekaboo image-screen (CLI per call) | peekaboo not installed (cu-bench never installs tools) |
| `C2/jpg-file screencapture T2 warm` — screencapture jpg-file (JPEG output, read back into memory) | Screen Recording not granted (the child would inherit the denial or prompt) |
| `C2/png-file screencapture T2 warm` — screencapture png-file (spawn per call is its only mode; timed until the PNG is read into memory) | Screen Recording not granted (the child would inherit the denial or prompt) |
| `C2/screenshot pyautogui T2 warm` — pyautogui screenshot (pyscreeze shells out to screencapture on macOS) | python module pyautogui not installed |
| `C2/snapshot hammerspoon T1 warm` — hammerspoon snapshot (IPC overhead is part of its real usage) | hammerspoon not installed (cu-bench never installs tools) |
| `C2/spawn-capture-fresh cu T2 warm` — main display capture, fresh (max_age 0) — whole process per call: spawn, backend setup, op, exit | Screen Recording not granted to this process |
| `C3/capture-window-frontmost cu T0 warm` — capture frontmost normal-layer window to an in-memory BGRA frame | Screen Recording not granted to this process |
| `C4/capture-region-400x300 cu T0 warm` — capture 400x300 pt region at the centre of the main display to an in-memory BGRA frame | Screen Recording not granted to this process |
| `C4/region-400x300-png screencapture T2 warm` — screencapture region-400x300-png (region capture) | Screen Recording not granted (the child would inherit the denial or prompt) |
| `C6/capture+jpeg80-claude+b64 cu T0 warm` — fresh capture → JPEG q80 at Fit::CLAUDE → base64 (the full MCP screenshot payload) | Screen Recording not granted to this process |
| `F1/get-desktop-state cua-driver T2 warm` — cua-driver get-desktop-state (CLI per call; tool name from the research doc, verify against the installed version) | cua-driver not installed (cu-bench never installs tools) |
| `F1/observe-live cu T0 warm` — cu_observe::observe() of the frontmost app + outline render (tokens = estimate) | Accessibility not granted to this process |
| `I1/mouse-position hammerspoon T1 warm` — hammerspoon mouse-position (hs IPC round trip to a running Hammerspoon (needs hs.ipc loaded)) | hammerspoon not installed (cu-bench never installs tools) |
| `I1/position cliclick T2 warm` — cliclick position (prints the cursor position; read-only) | cliclick not installed (cu-bench never installs tools) |
| `I1/position pyautogui T2 warm` — pyautogui position (python -c per call (T2); PAUSE=0) | python module pyautogui not installed |
| `I3/click peekaboo T2 warm` — peekaboo click (CLI per call) | peekaboo not installed (cu-bench never installs tools) |
| `I3/click-default pyautogui T2 warm` — pyautogui click-default (default configuration (PAUSE=0.1 s after the call)) | python module pyautogui not installed |
| `I3/click-pause0 pyautogui T2 warm` — pyautogui click-pause0 (zero-delay configuration) | python module pyautogui not installed |
| `I3/click-w20 cliclick T2 warm` — cliclick click-w20 (-w 20 ms is the built-in minimum per event; reported as is) | cliclick not installed (cu-bench never installs tools) |
| `I3/system-events-click osascript T2 warm` — osascript system-events-click (System Events click) | sends input: only run by `cu-bench live` against the fixture app |
| `I7/cmd-a cliclick T2 warm` — cliclick cmd-a (key chord via key down/up) | cliclick not installed (cu-bench never installs tools) |
| `I8/system-events-keystroke osascript T2 warm` — osascript system-events-keystroke (System Events keystroke) | sends input: only run by `cu-bench live` against the fixture app |
| `I8/type cliclick T2 warm` — cliclick type (typing) | cliclick not installed (cu-bench never installs tools) |
| `P1/list-apps peekaboo T2 warm` — peekaboo list-apps (conservatively treated as needing Screen Recording) | peekaboo not installed (cu-bench never installs tools) |
| `P1/system-events-processes osascript T2 warm` — osascript system-events-processes (needs Automation consent for System Events) | needs Automation consent; not run unattended because asking could show a prompt |

## Pending measurements and how to take them

- **Capture (C2–C4, C6 with capture), AX (A2–A4, F1 observe-live), screencapture / peekaboo baselines** — Screen Recording and Accessibility not granted to the process that ran this suite. Grant it to the terminal in System Settings ▸ Privacy & Security, restart the terminal, then run (read-only, no input; docs/benchmarks/RUNBOOK.md §2–3):

  ```sh
  CARGO_TARGET_DIR=target/cu-bench cargo run -p cu-bench --release -- run --out docs/benchmarks/results/2026-11-29-mac17-9-macos26.6-permissions --ax-app Finder
  ```

- **Live scenarios: input→app-received (I3, I8, A6), input→pixels (C7), act→settled observation with stale rate (S2), 10-step script (S8), baseline click tools** — These send real input and need Accessibility + Screen Recording. Run on a dedicated machine or VM (AGENTS.md); start the fixture, then click its window within the start delay. The interlock refuses (and aborts) unless the fixture is frontmost and the target is inside its window. Step by step: docs/benchmarks/RUNBOOK.md §4.

  ```sh
  testapp/build.sh && open -n testapp/build/CUTestApp.app --args --activate && CU_LIVE_TESTS=1 CARGO_TARGET_DIR=target/cu-bench cargo run -p cu-bench --release -- live --live --start-delay 5 --out docs/benchmarks/results/2026-11-29-mac17-9-macos26.6-live
  ```

- **Session spread** — The spec asks for ≥3 independent sessions on different days after a fresh boot, on an idle machine on AC power. Compare sessions with:

  ```sh
  CARGO_TARGET_DIR=target/cu-bench cargo run -p cu-bench --release -- compare docs/benchmarks/results/<session-a> docs/benchmarks/results/<session-b>
  ```

## Reproduce

```sh
target/cu-bench/release/cu-bench run --out docs/benchmarks/results/2026-11-29-mac17-9-macos26.6
```
