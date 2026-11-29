# cu-bench report: 2026-11-29-mac17-9-macos26.6

**Machine:** Apple M5 Pro (Mac17,9), 15 logical CPUs (5P+10E), 24 GB RAM, macOS 26.6 (25G72), bare metal  
**Displays:** 1512×982 pt @2x (main), 1920×1080 pt @1x  
**Power:** Now drawing from 'AC Power'  
**Load average:** before 5.18 9.37 14.79, after 8.01 7.14 11.43  
**Permissions:** Screen Recording granted, Accessibility granted, post events granted  
**Build:** cu-bench 0.1.0 (release), git 62702f8edefa, rustc 1.98.1 (48a229cea 2026-09-01)  
**Baseline tools found:** osascript (version unknown), python3 (Python 3.9.6), screencapture (version unknown)

> **Warning:** machine was loaded: 1-min load average 8.0 on 15 logical CPUs (> 50%); treat medians as pessimistic and prefer min/p50 CIs.

> 1-minute load average during the run: min 3.8, mean 5.4, max 10.1 (80 samples, every 5 s)

All times are wall-clock per operation (median and tail of successful samples, warm-up excluded). Tiers: **T0** in-process library call, **T1** round trip to a resident server, **T2** fresh process per call. `cold` = first call in a fresh process. Bytes and tokens are medians of the produced payload; tokens use the `cu-observe` heuristic estimator, a labelled proxy, not a provider tokenizer.

## Accessibility

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A1 | is-trusted | cu | T0 | warm | 10000 | 321 ns | 375 ns | 642 ns | 24.3 µs | 100.0 | 0.0 | - | - |
| A1 | permissions | cu | T0 | warm | 2000 | 7.81 ms | 10.4 ms | 17.8 ms | 33.4 ms | 100.0 | 0.0 | - | - |
| A2 | element-at-centre | cu | T0 | warm | 2000 | 189 µs | 411 µs | 4.42 ms | 20.6 ms | 100.0 | 0.0 | - | - |
| A3 | focused-element | cu | T0 | warm | 1800 | 96.0 µs | 335 µs | 3.33 ms | 49.0 ms | 90.0 | 0.0 | - | - |
| A4 | Finder-full | cu | T0 | warm | 108 | 177 ms | 245 ms | 341 ms* | 409 ms | 100.0 | 0.0 | 822 items | - |
| A4 | Finder-limited-200 | cu | T0 | warm | 200 | 17.1 ms | 29.4 ms | 38.1 ms* | 47.4 ms | 100.0 | 0.0 | 200 items | - |
| A4 | Finder-visible | cu | T0 | warm | 200 | 29.3 ms | 42.8 ms | 53.5 ms* | 63.7 ms | 100.0 | 0.0 | 382 items | - |
| A4 | ax-tree-frontmost | cu | T0 | cold | 30 | 72.3 ms | 129 ms | 225 ms* | 231 ms | 100.0 | 0.0 | 450 B | - |

<details><summary>What each row measures</summary>

- `A1/is-trusted cu T0 warm` — Accessibility is_trusted() (via Rust API, in-process; data: live OS (read-only))
- `A1/permissions cu T0 warm` — uncached Screen Recording preflight (via Rust API, in-process; data: live OS (read-only))
- `A2/element-at-centre cu T0 warm` — AX element_at(centre of main display) (via Rust API, in-process; data: live OS (read-only))
- `A3/focused-element cu T0 warm` — AX focused_element() (via Rust API, in-process; data: live OS (read-only)); first error: not found: no focused element
- `A4/Finder-full cu T0 warm` — AX tree snapshot of Finder (full); bytes column = node count (via Rust API, in-process; data: live OS (read-only))
- `A4/Finder-limited-200 cu T0 warm` — AX tree snapshot of Finder (limited-200); bytes column = node count (via Rust API, in-process; data: live OS (read-only))
- `A4/Finder-visible cu T0 warm` — AX tree snapshot of Finder (visible); bytes column = node count (via Rust API, in-process; data: live OS (read-only))
- `A4/ax-tree-frontmost cu T0 cold` — AX tree of the frontmost app (visible only) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once ax-tree-frontmost`

</details>

## Apps and windows

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| P1 | daemon-running-apps | cu | T1 | warm | 2000 | 47.2 µs | 116 µs | 737 µs | 24.1 ms | 100.0 | 0.0 | 10 items | - |
| P1 | daemon-windows | cu | T1 | warm | 2000 | 10.9 µs | 28.4 µs | 283 µs | 13.2 ms | 100.0 | 0.0 | 46 items | - |
| P1 | ffi-windows-json-system | cu | T0 | warm | 2000 | 11.0 µs | 13.0 µs | 102 µs | 5.36 ms | 100.0 | 0.0 | 7.4 KiB | - |
| P1 | frontmost | cu | T0 | warm | 5000 | 1.04 µs | 1.67 µs | 6.63 µs | 1.07 ms | 100.0 | 0.0 | - | - |
| P1 | mcp-list-apps | cu | T1 | warm | 1000 | 72.9 µs | 151 µs | 445 µs | 2.01 ms | 100.0 | 0.0 | 2.0 KiB | - |
| P1 | mcp-list-windows | cu | T1 | warm | 1000 | 161 µs | 253 µs | 1.17 ms | 3.21 ms | 100.0 | 0.0 | 13.4 KiB | - |
| P1 | running-apps | cu | T0 | warm | 2000 | 37.2 µs | 68.5 µs | 220 µs | 2.37 ms | 100.0 | 0.0 | 10 items | - |
| P1 | running-apps | cu | T0 | cold | 30 | 14.5 ms | 18.9 ms | 25.7 ms* | 26.3 ms | 100.0 | 0.0 | 10 items | - |
| P1 | windows | cu | T0 | warm | 2000 | 1.79 µs | 2.17 µs | 31.6 µs | 4.69 ms | 100.0 | 0.0 | 43 items | - |
| P1 | windows | cu | T0 | cold | 30 | 12.7 ms | 17.1 ms | 23.1 ms* | 25.3 ms | 100.0 | 0.0 | 46 items | - |

<details><summary>What each row measures</summary>

- `P1/daemon-running-apps cu T1 warm` — list running apps (bytes column = items returned) through the daemon (via cu-daemon child process over a Unix socket; data: live OS (read-only) in the daemon process)
- `P1/daemon-windows cu T1 warm` — list windows (bytes column = items returned) through the daemon (via cu-daemon child process over a Unix socket; data: live OS (read-only) in the daemon process)
- `P1/ffi-windows-json-system cu T0 warm` — cu_windows_json + cu_string_free on the system computer (compare P1/windows); bytes = JSON (via C ABI, in-process (cu-ffi extern "C" functions); data: live OS (read-only))
- `P1/frontmost cu T0 warm` — frontmost app (via Rust API, in-process; data: live OS (read-only))
- `P1/mcp-list-apps cu T1 warm` — MCP tools/call list_apps round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: live OS (read-only) in the MCP server process)
- `P1/mcp-list-windows cu T1 warm` — MCP tools/call list_windows round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: live OS (read-only) in the MCP server process)
- `P1/running-apps cu T0 warm` — list running apps (bytes column = items returned) (via Rust API, in-process; data: live OS (read-only))
- `P1/running-apps cu T0 cold` — list running apps (bytes column = items returned) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once running-apps`
- `P1/windows cu T0 warm` — list windows, front to back (bytes column = items returned) (via Rust API, in-process; data: live OS (read-only))
- `P1/windows cu T0 cold` — list windows, front to back (bytes column = items returned) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once windows`

</details>

## Capture, scaling and encoding

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| C1 | daemon-displays | cu | T1 | warm | 2000 | 98.8 µs | 255 µs | 2.95 ms | 18.8 ms | 100.0 | 0.0 | 2 items | - |
| C1 | displays | cu | T0 | warm | 10000 | 69.0 µs | 206 µs | 3.58 ms | 39.2 ms | 100.0 | 0.0 | 2 items | - |
| C1 | displays | cu | T0 | cold | 30 | 16.0 ms | 30.9 ms | 43.3 ms* | 44.5 ms | 100.0 | 0.0 | 2 items | - |
| C2 | capture-cached | cu | T0 | warm | 2000 | 42.0 ns | 84.0 ns | 5.38 µs | 1.82 ms | 100.0 | 0.0 | 22.78 MiB | - |
| C2 | capture-fresh | cu | T0 | warm | 131 | 149 ms | 162 ms | 178 ms* | 184 ms | 100.0 | 0.0 | 22.78 MiB | - |
| C2 | capture-fresh | cu | T0 | cold | 6 | 3.21 s | 3.23 s | 3.23 s* | 3.23 s | 85.7 | 0.0 | 22.78 MiB | - |
| C2 | daemon-capture-shm-mock | cu | T1 | warm | 2000 | 559 µs | 763 µs | 5.55 ms | 12.5 ms | 100.0 | 0.0 | 15.62 MiB | - |
| C2 | jpg-file | screencapture | T2 | warm | 100 | 106 ms | 127 ms | 173 ms* | 316 ms | 100.0 | 0.0 | 707.5 KiB | - |
| C2 | png-file | screencapture | T2 | warm | 100 | 165 ms | 195 ms | 235 ms* | 255 ms | 100.0 | 0.0 | 2.84 MiB | - |
| C3 | capture-window-frontmost | cu | T0 | warm | 440 | 41.6 ms | 51.0 ms | 60.7 ms* | 65.1 ms | 100.0 | 0.0 | 15.42 MiB | - |
| C4 | capture-region-400x300 | cu | T0 | warm | 129 | 149 ms | 159 ms | 185 ms* | 205 ms | 100.0 | 0.0 | 1.83 MiB | - |
| C4 | region-400x300-png | screencapture | T2 | warm | 100 | 85.3 ms | 120 ms | 358 ms* | 422 ms | 100.0 | 0.0 | 460.1 KiB | - |
| C5 | box-2x-points | cu | T0 | warm | 1000 | 174 µs | 252 µs | 474 µs | 4.11 ms | 100.0 | 0.0 | 3.91 MiB | - |
| C5 | fit-claude | cu | T0 | warm | 1000 | 1.30 ms | 1.63 ms | 2.40 ms | 5.94 ms | 100.0 | 0.0 | 4.39 MiB | - |
| C5 | max-1280 | cu | T0 | warm | 1000 | 174 µs | 246 µs | 410 µs | 756 µs | 100.0 | 0.0 | 3.91 MiB | - |
| C6 | 5k-jpeg80-claude+b64 | cu | T0 | warm | 300 | 2.65 ms | 3.64 ms | 24.7 ms* | 34.1 ms | 100.0 | 0.0 | 299.7 KiB | - |
| C6 | 5k-png-native+b64 | cu | T0 | warm | 100 | 4.00 ms | 15.2 ms | 37.8 ms* | 41.7 ms | 100.0 | 0.0 | 10.01 MiB | - |
| C6 | base64-1MiB | cu | T0 | warm | 2000 | 62.2 µs | 134 µs | 327 µs | 642 µs | 100.0 | 0.0 | 1.33 MiB | - |
| C6 | capture+jpeg80-claude+b64 | cu | T0 | warm | 131 | 150 ms | 161 ms | 182 ms* | 217 ms | 100.0 | 0.0 | 194.5 KiB | - |
| C6 | encode-jpeg-claude | cu | T0 | cold | 30 | 2.75 ms | 4.41 ms | 4.88 ms* | 4.95 ms | 100.0 | 0.0 | 285.4 KiB | - |
| C6 | jpeg80-claude+b64 | cu | T0 | warm | 1000 | 2.11 ms | 2.81 ms | 4.83 ms | 14.9 ms | 100.0 | 0.0 | 285.4 KiB | - |
| C6 | jpeg80-max1280+b64 | cu | T0 | warm | 1000 | 832 µs | 1.18 ms | 3.30 ms | 26.9 ms | 100.0 | 0.0 | 269.4 KiB | - |
| C6 | jpeg80-native+b64 | cu | T0 | warm | 300 | 1.97 ms | 2.45 ms | 3.00 ms* | 3.54 ms | 100.0 | 0.0 | 763.2 KiB | - |
| C6 | jpeg80-openai-high+b64 | cu | T0 | warm | 1000 | 1.59 ms | 2.11 ms | 3.19 ms | 5.81 ms | 100.0 | 0.0 | 238.9 KiB | - |
| C6 | mcp-screenshot-mock | cu | T1 | warm | 300 | 4.79 ms | 6.66 ms | 9.96 ms* | 13.0 ms | 100.0 | 0.0 | 152.5 KiB | - |
| C6 | png-claude+b64 | cu | T0 | warm | 1000 | 2.23 ms | 2.65 ms | 3.52 ms | 8.74 ms | 100.0 | 0.0 | 1.20 MiB | - |
| C6 | png-native+b64 | cu | T0 | warm | 300 | 1.36 ms | 2.13 ms | 5.75 ms* | 12.2 ms | 100.0 | 0.0 | 2.62 MiB | - |
| C6 | png-points+b64 | cu | T0 | warm | 1000 | 942 µs | 1.11 ms | 1.59 ms | 4.80 ms | 100.0 | 0.0 | 851.6 KiB | - |

<details><summary>What each row measures</summary>

- `C1/daemon-displays cu T1 warm` — list displays (bytes column = items returned) through the daemon (via cu-daemon child process over a Unix socket; data: live OS (read-only) in the daemon process)
- `C1/displays cu T0 warm` — list displays (bytes column = items returned) (via Rust API, in-process; data: live OS (read-only))
- `C1/displays cu T0 cold` — list displays (bytes column = items returned) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once displays`
- `C2/capture-cached cu T0 warm` — capture main display, cached (max_age 50 ms) to an in-memory BGRA frame (via Rust API, in-process; data: live screen (pixels stay in memory))
- `C2/capture-fresh cu T0 warm` — capture main display, fresh (max_age 0) to an in-memory BGRA frame (via Rust API, in-process; data: live screen (pixels stay in memory))
- `C2/capture-fresh cu T0 cold` — main display capture, fresh (max_age 0) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live screen (in memory only)); command: `cu-bench __once capture-fresh`; first error: timed out after 3s: taking screenshot
- `C2/daemon-capture-shm-mock cu T1 warm` — capture of the mock 2560x1600 frame through the daemon (pixels via shared memory) (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `C2/jpg-file screencapture T2 warm` — screencapture jpg-file (JPEG output, read back into memory) (via spawn per call (screencapture); data: live screen (written to a temp file, then read back)); command: `screencapture -x -t jpg {out}`
- `C2/png-file screencapture T2 warm` — screencapture png-file (spawn per call is its only mode; timed until the PNG is read into memory) (via spawn per call (screencapture); data: live screen (written to a temp file, then read back)); command: `screencapture -x -t png {out}`
- `C3/capture-window-frontmost cu T0 warm` — capture frontmost normal-layer window to an in-memory BGRA frame (via Rust API, in-process; data: live screen (pixels stay in memory))
- `C4/capture-region-400x300 cu T0 warm` — capture 400x300 pt region at the centre of the main display to an in-memory BGRA frame (via Rust API, in-process; data: live screen (pixels stay in memory))
- `C4/region-400x300-png screencapture T2 warm` — screencapture region-400x300-png (region capture) (via spawn per call (screencapture); data: live screen (written to a temp file, then read back)); command: `screencapture -x -t png -R 100,100,400,300 {out}`
- `C5/box-2x-points cu T0 warm` — downscale 2560x1600 BGRA to box-2x-points (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C5/fit-claude cu T0 warm` — downscale 2560x1600 BGRA to fit-claude (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C5/max-1280 cu T0 warm` — downscale 2560x1600 BGRA to max-1280 (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/5k-jpeg80-claude+b64 cu T0 warm` — BGRA frame → 5k-jpeg80-claude+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 5120x2880 desktop)
- `C6/5k-png-native+b64 cu T0 warm` — BGRA frame → 5k-png-native+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 5120x2880 desktop)
- `C6/base64-1MiB cu T0 warm` — base64 of 1 MiB (cu_image::base64::encode_into, reused buffer) (via Rust API, in-process; data: deterministic bytes)
- `C6/capture+jpeg80-claude+b64 cu T0 warm` — fresh capture → JPEG q80 at Fit::CLAUDE → base64 (the full MCP screenshot payload) (via Rust API, in-process; data: live screen (pixels stay in memory))
- `C6/encode-jpeg-claude cu T0 cold` — JPEG q80 at Fit::CLAUDE + base64 of a synthetic frame — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: synthetic 2560x1600 desktop); command: `cu-bench __once encode-jpeg-claude`
- `C6/jpeg80-claude+b64 cu T0 warm` — BGRA frame → jpeg80-claude+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/jpeg80-max1280+b64 cu T0 warm` — BGRA frame → jpeg80-max1280+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/jpeg80-native+b64 cu T0 warm` — BGRA frame → jpeg80-native+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/jpeg80-openai-high+b64 cu T0 warm` — BGRA frame → jpeg80-openai-high+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/mcp-screenshot-mock cu T1 warm` — MCP tools/call screenshot round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: mock backend in the MCP server process)
- `C6/png-claude+b64 cu T0 warm` — BGRA frame → png-claude+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/png-native+b64 cu T0 warm` — BGRA frame → png-native+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/png-points+b64 cu T0 warm` — BGRA frame → png-points+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))

</details>

## Input

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| I0 | click | cu | T0 | warm | 5000 | 13.0 ns | 16.0 ns | 21.0 ns | 428 ns | 100.0 | 0.0 | - | - |
| I0 | key-chord | cu | T0 | warm | 5000 | 36.0 ns | 41.0 ns | 95.0 ns | 1.08 µs | 100.0 | 0.0 | - | - |
| I0 | type-100-ascii | cu | T0 | warm | 5000 | 149 ns | 173 ns | 555 ns | 2.46 µs | 100.0 | 0.0 | - | - |
| I0 | type-100-unicode | cu | T0 | warm | 5000 | 1.08 µs | 1.46 µs | 5.00 µs | 1.87 ms | 100.0 | 0.0 | - | - |
| I1 | cursor | cu | T0 | warm | 10000 | 71.0 ns | 91.0 ns | 290 ns | 3.14 µs | 100.0 | 0.0 | - | - |
| I1 | cursor | cu | T0 | cold | 30 | 7.73 µs | 12.0 µs | 24.8 µs* | 28.8 µs | 100.0 | 0.0 | - | - |
| I1 | daemon-cursor | cu | T1 | warm | 2000 | 7.08 µs | 12.3 µs | 41.7 µs | 1.06 ms | 100.0 | 0.0 | - | - |
| I1 | ffi-cursor-system | cu | T0 | warm | 10000 | 71.0 ns | 83.0 ns | 271 ns | 6.83 µs | 100.0 | 0.0 | - | - |

<details><summary>What each row measures</summary>

- `I0/click cu T0 warm` — plan synthetic events for click: move + down + up (cu_input::Driver + NullSink: nothing is posted) (via Rust API, in-process; data: none (no OS calls))
- `I0/key-chord cu T0 warm` — plan synthetic events for key chord cmd+shift+a (modifier presses included) (cu_input::Driver + NullSink: nothing is posted) (via Rust API, in-process; data: none (no OS calls))
- `I0/type-100-ascii cu T0 warm` — plan synthetic events for type 100 ASCII characters (cu_input::Driver + NullSink: nothing is posted) (via Rust API, in-process; data: none (no OS calls))
- `I0/type-100-unicode cu T0 warm` — plan synthetic events for type 100 characters with accents, CJK and emoji (cu_input::Driver + NullSink: nothing is posted) (via Rust API, in-process; data: none (no OS calls))
- `I1/cursor cu T0 warm` — read cursor position (via Rust API, in-process; data: live OS (read-only))
- `I1/cursor cu T0 cold` — read cursor position — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once cursor`
- `I1/daemon-cursor cu T1 warm` — cursor position through the daemon (via cu-daemon child process over a Unix socket; data: live OS (read-only) in the daemon process)
- `I1/ffi-cursor-system cu T0 warm` — cu_cursor_position on the system computer (compare I1/cursor) (via C ABI, in-process (cu-ffi extern "C" functions); data: live OS (read-only))

</details>

## OCR

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| O1 | ocr-accurate | cu | T0 | warm | 46 | 371 ms | 480 ms | 525 ms* | 527 ms | 100.0 | 0.0 | 3.9 KiB | - |
| O1 | ocr-accurate | cu | T0 | cold | 24 | 526 ms | 626 ms | 1.00 s* | 1.10 s | 100.0 | 0.0 | 3.9 KiB | - |
| O1 | ocr-fast | cu | T0 | warm | 200 | 83.7 ms | 101 ms | 130 ms* | 139 ms | 100.0 | 0.0 | 4.1 KiB | - |
| O1 | ocr-fast | cu | T0 | cold | 30 | 117 ms | 145 ms | 235 ms* | 267 ms | 100.0 | 0.0 | 4.1 KiB | - |
| O2 | ocr-accurate-region | cu | T0 | warm | 98 | 180 ms | 223 ms | 305 ms* | 308 ms | 100.0 | 0.0 | 1.4 KiB | - |
| O2 | ocr-fast-region | cu | T0 | warm | 721 | 26.5 ms | 30.9 ms | 41.1 ms* | 58.0 ms | 100.0 | 0.0 | 1.3 KiB | - |

<details><summary>What each row measures</summary>

- `O1/ocr-accurate cu T0 warm` — Vision OCR, accurate level, full synthetic 2560x1600 frame (via Rust API, in-process; data: synthetic desktop frame (no capture))
- `O1/ocr-accurate cu T0 cold` — Vision OCR, accurate level, full synthetic 2560x1600 frame — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: synthetic desktop frame (no capture)); command: `cu-bench __once ocr-accurate`
- `O1/ocr-fast cu T0 warm` — Vision OCR, fast level, full synthetic 2560x1600 frame (via Rust API, in-process; data: synthetic desktop frame (no capture))
- `O1/ocr-fast cu T0 cold` — Vision OCR, fast level, full synthetic 2560x1600 frame — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: synthetic desktop frame (no capture)); command: `cu-bench __once ocr-fast`
- `O2/ocr-accurate-region cu T0 warm` — Vision OCR, accurate level, 800x600 px region (via Rust API, in-process; data: synthetic desktop frame (no capture))
- `O2/ocr-fast-region cu T0 warm` — Vision OCR, fast level, 800x600 px region (via Rust API, in-process; data: synthetic desktop frame (no capture))

</details>

## Observation build and render

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| F1 | observe+outline-electron | cu | T0 | warm | 1000 | 109 µs | 209 µs | 358 µs | 929 µs | 100.0 | 0.0 | 2.0 KiB | 598 |
| F1 | observe+outline-finder | cu | T0 | warm | 1000 | 103 µs | 186 µs | 396 µs | 2.65 ms | 100.0 | 0.0 | 3.4 KiB | 1302 |
| F1 | observe+outline-safari | cu | T0 | warm | 1000 | 48.2 µs | 73.2 µs | 205 µs | 1.48 ms | 100.0 | 0.0 | 1.4 KiB | 392 |
| F1 | observe+outline-settings | cu | T0 | warm | 1000 | 43.9 µs | 66.1 µs | 186 µs | 508 µs | 100.0 | 0.0 | 1.9 KiB | 592 |
| F1 | observe+outline-synthetic-2k | cu | T0 | warm | 1000 | 179 µs | 304 µs | 555 µs | 3.23 ms | 100.0 | 0.0 | 1.3 KiB | 447 |
| F1 | observe-live | cu | T0 | warm | 200 | 30.2 ms | 128 ms | 177 ms* | 186 ms | 100.0 | 0.0 | 8.7 KiB | 2203 |
| F1 | observe-mock | cu | T0 | cold | 30 | 4.92 ms | 7.17 ms | 8.50 ms* | 8.66 ms | 100.0 | 0.0 | 3.4 KiB | 1302 |
| F1 | raw-tree-json-finder | cu | T0 | warm | 1000 | 87.7 µs | 108 µs | 216 µs | 1.30 ms | 100.0 | 0.0 | 90.3 KiB | 31353 |
| F1 | render-compact-finder | cu | T0 | warm | 2000 | 31.3 µs | 42.6 µs | 145 µs | 39.1 ms | 100.0 | 0.0 | 3.0 KiB | 1071 |
| F1 | render-html-finder | cu | T0 | warm | 2000 | 31.8 µs | 44.6 µs | 103 µs | 200 µs | 100.0 | 0.0 | 4.1 KiB | 1522 |
| F1 | render-json-finder | cu | T0 | warm | 2000 | 33.5 µs | 48.8 µs | 120 µs | 2.03 ms | 100.0 | 0.0 | 4.7 KiB | 1654 |
| F1 | render-markdown-finder | cu | T0 | warm | 2000 | 39.6 µs | 50.4 µs | 135 µs | 633 µs | 100.0 | 0.0 | 4.1 KiB | 1652 |
| F1 | render-outline-finder | cu | T0 | warm | 2000 | 25.5 µs | 32.8 µs | 84.9 µs | 158 µs | 100.0 | 0.0 | 3.4 KiB | 1302 |
| F2 | observer-delta-finder | cu | T0 | warm | 1000 | 115 µs | 227 µs | 443 µs | 1.24 ms | 100.0 | 0.0 | 61 B | 20 |

<details><summary>What each row measures</summary>

- `F1/observe+outline-electron cu T0 warm` — observe() + outline render, electron fixture (prune, marks, fuse, render; tokens = estimate) (via Rust API, in-process; data: cu-observe fixture on MockComputer)
- `F1/observe+outline-finder cu T0 warm` — observe() + outline render, finder fixture (prune, marks, fuse, render; tokens = estimate) (via Rust API, in-process; data: cu-observe fixture on MockComputer)
- `F1/observe+outline-safari cu T0 warm` — observe() + outline render, safari fixture (prune, marks, fuse, render; tokens = estimate) (via Rust API, in-process; data: cu-observe fixture on MockComputer)
- `F1/observe+outline-settings cu T0 warm` — observe() + outline render, settings fixture (prune, marks, fuse, render; tokens = estimate) (via Rust API, in-process; data: cu-observe fixture on MockComputer)
- `F1/observe+outline-synthetic-2k cu T0 warm` — observe() + outline render, synthetic-2k fixture (prune, marks, fuse, render; tokens = estimate) (via Rust API, in-process; data: cu-observe fixture on MockComputer)
- `F1/observe-live cu T0 warm` — cu_observe::observe() of the frontmost app + outline render (tokens = estimate) (via Rust API, in-process; data: live OS (read-only))
- `F1/observe-mock cu T0 cold` — observe() + outline render of the Finder fixture — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: cu-observe Finder fixture on MockComputer); command: `cu-bench __once observe-mock`
- `F1/raw-tree-json-finder cu T0 warm` — serialize the raw Finder AX tree as JSON (the unpruned baseline payload) (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/render-compact-finder cu T0 warm` — render a built Finder observation as compact (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/render-html-finder cu T0 warm` — render a built Finder observation as html (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/render-json-finder cu T0 warm` — render a built Finder observation as json (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/render-markdown-finder cu T0 warm` — render a built Finder observation as markdown (via Rust API, in-process; data: cu-observe Finder fixture)
- `F1/render-outline-finder cu T0 warm` — render a built Finder observation as outline (via Rust API, in-process; data: cu-observe Finder fixture)
- `F2/observer-delta-finder cu T0 warm` — Observer::render turn on the Finder fixture where one button title changed since the last turn: observe + match + delta render (tokens = estimate; compare F1/observe+outline-finder) (via Rust API, in-process; data: cu-observe Finder fixture on MockComputer)

</details>

## Round trips and process overhead

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| X1 | action-json-dispatch-mock | cu | T0 | warm | 5000 | 159 ns | 180 ns | 361 ns | 2.93 µs | 100.0 | 0.0 | - | - |
| X1 | backend | cu | T0 | cold | 30 | 22.0 ms | 31.9 ms | 57.8 ms* | 65.4 ms | 100.0 | 0.0 | - | - |
| X1 | daemon-batch10-mock | cu | T1 | warm | 2000 | 8.58 µs | 24.3 µs | 100.0 µs | 587 µs | 100.0 | 0.0 | - | - |
| X1 | daemon-click-mock | cu | T1 | warm | 5000 | 6.96 µs | 13.0 µs | 91.8 µs | 11.9 ms | 100.0 | 0.0 | - | - |
| X1 | daemon-cursor-mock | cu | T1 | warm | 10000 | 6.83 µs | 9.46 µs | 31.8 µs | 168 µs | 100.0 | 0.0 | - | - |
| X1 | daemon-ping | cu | T1 | warm | 10000 | 6.75 µs | 11.0 µs | 49.5 µs | 1.33 ms | 100.0 | 0.0 | - | - |
| X1 | ffi-abi-version | cu | T0 | warm | 10000 | 0.00 ns | 42.0 ns | 42.0 ns | 375 ns | 100.0 | 0.0 | - | - |
| X1 | ffi-click-mock | cu | T0 | warm | 5000 | 19.0 ns | 39.0 ns | 296 ns | 3.19 µs | 100.0 | 0.0 | - | - |
| X1 | ffi-cursor-mock | cu | T0 | warm | 10000 | 5.00 ns | 10.0 ns | 11.0 ns | 955 ns | 100.0 | 0.0 | - | - |
| X1 | ffi-error-path | cu | T0 | warm | 10000 | 151 ns | 177 ns | 325 ns | 5.20 µs | 100.0 | 0.0 | - | - |
| X1 | ffi-perform-json-mock | cu | T0 | warm | 5000 | 141 ns | 201 ns | 1.23 µs | 14.4 µs | 100.0 | 0.0 | - | - |
| X1 | mcp-click-mock | cu | T1 | warm | 5000 | 13.2 µs | 19.9 µs | 67.7 µs | 291 µs | 100.0 | 0.0 | 127 B | - |
| X1 | mcp-ping | cu | T1 | warm | 10000 | 7.58 µs | 12.7 µs | 48.1 µs | 2.90 ms | 100.0 | 0.0 | 40 B | - |
| X1 | mcp-tools-list | cu | T1 | warm | 2000 | 170 µs | 310 µs | 556 µs | 2.02 ms | 100.0 | 0.0 | 15.3 KiB | - |
| X1 | noop | osascript | T2 | warm | 200 | 44.1 ms | 53.3 ms | 65.8 ms* | 259 ms | 100.0 | 0.0 | - | - |
| X1 | spawn-floor | true | T2 | warm | 200 | 1.20 ms | 2.00 ms | 3.91 ms* | 4.24 ms | 100.0 | 0.0 | - | - |
| X1 | trait-call-mock | cu | T0 | warm | 10000 | 41.0 ns | 42.0 ns | 83.0 ns | 12.8 µs | 100.0 | 0.0 | - | - |

<details><summary>What each row measures</summary>

- `X1/action-json-dispatch-mock cu T0 warm` — parse an Action from JSON and Backend::perform it on MockComputer (via Rust API, in-process; data: mock backend)
- `X1/backend cu T0 cold` — construct computer_use::system_backend() — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS); command: `cu-bench __once backend`
- `X1/daemon-batch10-mock cu T1 warm` — one batch call with 10 clicks through the daemon (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `X1/daemon-click-mock cu T1 warm` — Backend::perform(click) through the daemon (mock records it) (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `X1/daemon-cursor-mock cu T1 warm` — cursor_position() through the daemon (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `X1/daemon-ping cu T1 warm` — daemon ping round trip (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `X1/ffi-abi-version cu T0 warm` — cu_abi_version(): one call across the C boundary (the floor) (via C ABI, in-process (cu-ffi extern "C" functions); data: none)
- `X1/ffi-click-mock cu T0 warm` — cu_click on the mock (3 recorded events; compare I0/click) (via C ABI, in-process (cu-ffi extern "C" functions); data: mock backend)
- `X1/ffi-cursor-mock cu T0 warm` — cu_cursor_position on the mock: handle check + backend call + struct out-parameter (compare X1/trait-call-mock) (via C ABI, in-process (cu-ffi extern "C" functions); data: mock backend)
- `X1/ffi-error-path cu T0 warm` — cu_cursor_position(NULL): argument check, error formatting, thread-local error store (via C ABI, in-process (cu-ffi extern "C" functions); data: none)
- `X1/ffi-perform-json-mock cu T0 warm` — cu_perform with a JSON click on the mock (compare X1/action-json-dispatch-mock) (via C ABI, in-process (cu-ffi extern "C" functions); data: mock backend)
- `X1/mcp-click-mock cu T1 warm` — MCP tools/call click round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: mock backend in the MCP server process)
- `X1/mcp-ping cu T1 warm` — MCP ping round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: mock backend in the MCP server process)
- `X1/mcp-tools-list cu T1 warm` — MCP tools/list round trip; bytes = response line (via cu-mcp stdio child process (JSON-RPC over pipes); data: mock backend in the MCP server process)
- `X1/noop osascript T2 warm` — osascript noop (AppleScript runtime start with no Apple Events: the floor for any osascript-based tool) (via spawn per call (osascript); data: live OS); command: `osascript -e 'return 0'`
- `X1/spawn-floor true T2 warm` — true spawn-floor (process spawn floor: fork/exec/exit of a trivial binary) (via spawn per call (true); data: live OS); command: `/usr/bin/true`
- `X1/trait-call-mock cu T0 warm` — cursor_position() through the Backend trait object (dispatch floor) (via Rust API, in-process; data: mock backend)

</details>

## Selectors, lookup and hit testing

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Q1 | fuzzy-find-best | cu | T0 | warm | 2000 | 29.3 µs | 36.8 µs | 115 µs | 1.05 ms | 100.0 | 0.0 | 2 items | - |
| Q1 | index-build | cu | T0 | warm | 2000 | 3.83 µs | 4.88 µs | 29.1 µs | 182 µs | 100.0 | 0.0 | - | - |
| Q1 | select-all-buttons | cu | T0 | warm | 2000 | 2.83 µs | 3.62 µs | 24.5 µs | 2.29 ms | 100.0 | 0.0 | 12 items | - |
| Q1 | select-button-10k | cu | T0 | warm | 300 | 61.3 µs | 237 µs | 889 µs* | 1.28 ms | 100.0 | 0.0 | 589 items | - |
| Q1 | select-row-has-text | cu | T0 | warm | 2000 | 12.2 µs | 16.3 µs | 70.2 µs | 151 µs | 100.0 | 0.0 | 65 items | - |
| Q1 | select-search-field | cu | T0 | warm | 2000 | 5.67 µs | 8.58 µs | 32.0 µs | 219 µs | 100.0 | 0.0 | 41 items | - |
| Q2 | find-by-id-10k | cu | T0 | warm | 2000 | 18.5 µs | 26.3 µs | 124 µs | 67.7 ms | 100.0 | 0.0 | - | - |
| Q3 | hit-test-10k | cu | T0 | warm | 5000 | 18.7 µs | 23.7 µs | 90.5 µs | 1.10 ms | 100.0 | 0.0 | - | - |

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

## Settling (cu-wait)

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| W1 | settle-cpu-120ms-2560x1600 | cu | T0 | warm | 300 | 302 µs | 657 µs | 3.44 ms* | 11.1 ms | 100.0 | 0.0 | 12 items | - |
| W1 | settle-cpu-never-2560x1600 | cu | T0 | warm | 300 | 3.81 µs | 5.27 µs | 34.4 µs* | 140 µs | 100.0 | 0.0 | 8 items | - |

<details><summary>What each row measures</summary>

- `W1/settle-cpu-120ms-2560x1600 cu T0 warm` — cu-wait act_and_settle CPU time, `120ms` profile, 2560x1600 BGRA frames (scripted screen on a virtual clock: diffing and bookkeeping only, no waiting, capture cost excluded); bytes column = frames compared (via Rust API, in-process; data: scripted screen (cu_wait::testing::ScriptedScreen))
- `W1/settle-cpu-never-2560x1600 cu T0 warm` — cu-wait act_and_settle CPU time, `never` profile, 2560x1600 BGRA frames (scripted screen on a virtual clock: diffing and bookkeeping only, no waiting, capture cost excluded); bytes column = frames compared (via Rust API, in-process; data: scripted screen (cu_wait::testing::ScriptedScreen))

</details>

`*` p99 is indicative: fewer than 1,000 samples.

## Not measured in this run

| case | reason |
|---|---|
| `A4/see-finder peekaboo T2 warm` — peekaboo see-finder (cached (default, ~1.5 s AX cache)) | peekaboo not installed (cu-bench never installs tools) |
| `A4/see-finder-fresh peekaboo T2 warm` — peekaboo see-finder-fresh (--fresh bypasses the AX cache) | peekaboo not installed (cu-bench never installs tools) |
| `C1/cli-displays cu T2 warm` — `cu --no-daemon displays`: build the in-process system backend, list displays | cu (default) binary not found; build it with: CARGO_TARGET_DIR=target/cu-bench cargo build -p cu-cli --release |
| `C2/grab mss T2 warm` — mss grab (Python CoreGraphics capture floor (process per call; the in-process T0 number needs a resident Python host)) | python module mss not installed |
| `C2/image-screen peekaboo T2 warm` — peekaboo image-screen (CLI per call) | peekaboo not installed (cu-bench never installs tools) |
| `C2/screenshot pyautogui T2 warm` — pyautogui screenshot (pyscreeze shells out to screencapture on macOS) | python module pyautogui not installed |
| `C2/snapshot hammerspoon T1 warm` — hammerspoon snapshot (IPC overhead is part of its real usage) | hammerspoon not installed (cu-bench never installs tools) |
| `F1/cli-thin-tree-mock cu T2 warm` — `cu --mock tree`: observe + outline render of the mock computer's tree | cu (thin) binary not found; build it with: cargo build -p cu-cli --release --no-default-features --target-dir target/cu-bench/thin |
| `F1/cli-tree-mock cu T2 warm` — `cu --mock tree`: observe + outline render of the mock computer's tree | cu (default) binary not found; build it with: CARGO_TARGET_DIR=target/cu-bench cargo build -p cu-cli --release |
| `F1/get-desktop-state cua-driver T2 warm` — cua-driver get-desktop-state (CLI per call; tool name from the research doc, verify against the installed version) | cua-driver not installed (cu-bench never installs tools) |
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
| `P1/cli-apps cu T2 warm` — `cu --no-daemon apps`: build the in-process system backend, list running apps | cu (default) binary not found; build it with: CARGO_TARGET_DIR=target/cu-bench cargo build -p cu-cli --release |
| `P1/cli-windows cu T2 warm` — `cu --no-daemon windows`: build the in-process system backend, list windows | cu (default) binary not found; build it with: CARGO_TARGET_DIR=target/cu-bench cargo build -p cu-cli --release |
| `P1/list-apps peekaboo T2 warm` — peekaboo list-apps (conservatively treated as needing Screen Recording) | peekaboo not installed (cu-bench never installs tools) |
| `P1/system-events-processes osascript T2 warm` — osascript system-events-processes (needs Automation consent for System Events) | needs Automation consent; not run unattended because asking could show a prompt |
| `X1/cli-click-mock cu T2 warm` — `cu --mock click 100 100`: a click recorded by the mock computer (nothing is posted) | cu (default) binary not found; build it with: CARGO_TARGET_DIR=target/cu-bench cargo build -p cu-cli --release |
| `X1/cli-thin-click-mock cu T2 warm` — `cu --mock click 100 100`: a click recorded by the mock computer (nothing is posted) | cu (thin) binary not found; build it with: cargo build -p cu-cli --release --no-default-features --target-dir target/cu-bench/thin |
| `X1/cli-thin-version cu T2 warm` — `cu version`: process start, argument parsing, output, exit (no backend) | cu (thin) binary not found; build it with: cargo build -p cu-cli --release --no-default-features --target-dir target/cu-bench/thin |
| `X1/cli-version cu T2 warm` — `cu version`: process start, argument parsing, output, exit (no backend) | cu (default) binary not found; build it with: CARGO_TARGET_DIR=target/cu-bench cargo build -p cu-cli --release |

## Pending measurements and how to take them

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
./target/cu-bench/release/cu-bench run --out docs/benchmarks/results/2026-11-29-mac17-9-macos26.6-permissions --ax-app Finder
```

## Further results in this directory

- [`settle-sim.md`](settle-sim.md): settle versus fixed sleeps, scripted simulation (not a live measurement)
- [`model.md`](model.md): end-to-end per-step latency and token model (a calculator over these results)
