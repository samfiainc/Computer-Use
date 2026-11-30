# cu-bench report: 2026-11-29-mac17-9-macos26.6-full

**Machine:** Apple M5 Pro (Mac17,9), 15 logical CPUs (5P+10E), 24 GB RAM, macOS 26.6 (25G72), bare metal  
**Displays:** 1512×982 pt @2x (main), 1920×1080 pt @1x  
**Power:** Now drawing from 'AC Power'  
**Load average:** before 5.97 8.91 11.73, after 6.01 6.02 8.89  
**Permissions:** Screen Recording granted, Accessibility granted, post events granted  
**Build:** cu-bench 0.1.0 (release), git 68ee90dc47b2, rustc 1.98.1 (48a229cea 2026-09-01)  
**Baseline tools found:** osascript (version unknown), python3 (Python 3.9.6), screencapture (version unknown)

> waited 450 s for the 1-minute load average to fall to ≤ 6 (it was 15.7 when waiting began, 6.0 when the run started)

> binaries (cu-bench, cu default, cu thin) built from a git archive of HEAD 68ee90d, which includes cu-capture's fresh-capture fix (5430713, 0e12bd0); other agents' uncommitted edits excluded

> 1-minute load average during the run: min 3.6, mean 5.2, max 7.1 (93 samples, every 5 s)

All times are wall-clock per operation (median and tail of successful samples, warm-up excluded). Tiers: **T0** in-process library call, **T1** round trip to a resident server, **T2** fresh process per call. `cold` = first call in a fresh process. Bytes and tokens are medians of the produced payload; tokens use the `cu-observe` heuristic estimator, a labelled proxy, not a provider tokenizer.

## Accessibility

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A1 | is-trusted | cu | T0 | warm | 10000 | 300 ns | 383 ns | 1.29 µs | 64.3 µs | 100.0 | 0.0 | - | - |
| A1 | permissions | cu | T0 | warm | 2000 | 83.0 ns | 7.99 ms | 13.8 ms | 26.7 ms | 100.0 | 0.0 | - | - |
| A2 | element-at-centre | cu | T0 | warm | 2000 | 171 µs | 345 µs | 906 µs | 6.61 ms | 100.0 | 0.0 | - | - |
| A3 | focused-element | cu | T0 | warm | 1600 | 86.6 µs | 172 µs | 1.27 ms | 7.80 ms | 80.0 | 0.0 | - | - |
| A4 | Finder-full | cu | T0 | warm | 39 | 475 ms | 668 ms | 1.23 s* | 1.40 s | 100.0 | 0.0 | 822 items | - |
| A4 | Finder-limited-200 | cu | T0 | warm | 200 | 12.9 ms | 23.8 ms | 35.5 ms* | 49.8 ms | 100.0 | 0.0 | 200 items | - |
| A4 | Finder-visible | cu | T0 | warm | 200 | 22.7 ms | 38.8 ms | 87.9 ms* | 141 ms | 100.0 | 0.0 | 382 items | - |
| A4 | ax-tree-frontmost | cu | T0 | cold | 30 | 60.5 ms | 70.8 ms | 76.1 ms* | 76.8 ms | 100.0 | 0.0 | 586 B | - |

<details><summary>What each row measures</summary>

- `A1/is-trusted cu T0 warm` — Accessibility is_trusted() (via Rust API, in-process; data: live OS (read-only))
- `A1/permissions cu T0 warm` — uncached Screen Recording preflight (via Rust API, in-process; data: live OS (read-only))
- `A2/element-at-centre cu T0 warm` — AX element_at(centre of main display) (via Rust API, in-process; data: live OS (read-only))
- `A3/focused-element cu T0 warm` — AX focused_element() (via Rust API, in-process; data: live OS (read-only)); first error: not found: no focused element: the focused application (pid 50887) reports none (system-wide: kAXErrorNoValue)
- `A4/Finder-full cu T0 warm` — AX tree snapshot of Finder (full); bytes column = node count (via Rust API, in-process; data: live OS (read-only))
- `A4/Finder-limited-200 cu T0 warm` — AX tree snapshot of Finder (limited-200); bytes column = node count (via Rust API, in-process; data: live OS (read-only))
- `A4/Finder-visible cu T0 warm` — AX tree snapshot of Finder (visible); bytes column = node count (via Rust API, in-process; data: live OS (read-only))
- `A4/ax-tree-frontmost cu T0 cold` — AX tree of the frontmost app (visible only) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once ax-tree-frontmost`

</details>

## Apps and windows

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| P1 | cli-apps | cu | T2 | warm | 50 | 40.1 ms | 48.4 ms | 63.6 ms* | 68.7 ms | 100.0 | 0.0 | 1.4 KiB | - |
| P1 | cli-thin-windows-daemon | cu | T2 | warm | 50 | 3.89 ms | 7.88 ms | 12.3 ms* | 15.0 ms | 100.0 | 0.0 | 1.7 KiB | - |
| P1 | cli-windows | cu | T2 | warm | 50 | 39.5 ms | 51.7 ms | 276 ms* | 322 ms | 100.0 | 0.0 | 1.7 KiB | - |
| P1 | cli-windows-daemon | cu | T2 | warm | 50 | 7.15 ms | 10.00 ms | 86.5 ms* | 98.7 ms | 100.0 | 0.0 | 1.7 KiB | - |
| P1 | daemon-running-apps | cu | T1 | warm | 2000 | 52.6 µs | 133 µs | 3.57 ms | 14.5 ms | 100.0 | 0.0 | 10 items | - |
| P1 | daemon-windows | cu | T1 | warm | 2000 | 10.1 µs | 23.4 µs | 213 µs | 1.28 ms | 100.0 | 0.0 | 48 items | - |
| P1 | ffi-windows-json-system | cu | T0 | warm | 2000 | 12.0 µs | 14.1 µs | 91.9 µs | 6.44 ms | 100.0 | 0.0 | 7.6 KiB | - |
| P1 | frontmost | cu | T0 | warm | 5000 | 1.04 µs | 1.42 µs | 4.97 µs | 318 µs | 100.0 | 0.0 | - | - |
| P1 | mcp-list-apps | cu | T1 | warm | 1000 | 80.2 µs | 178 µs | 547 µs | 1.27 ms | 100.0 | 0.0 | 2.0 KiB | - |
| P1 | mcp-list-windows | cu | T1 | warm | 1000 | 169 µs | 253 µs | 1.21 ms | 2.90 ms | 100.0 | 0.0 | 14.9 KiB | - |
| P1 | running-apps | cu | T0 | warm | 2000 | 38.5 µs | 62.2 µs | 248 µs | 5.15 ms | 100.0 | 0.0 | 10 items | - |
| P1 | running-apps | cu | T0 | cold | 30 | 14.0 ms | 20.1 ms | 24.2 ms* | 24.2 ms | 100.0 | 0.0 | 10 items | - |
| P1 | windows | cu | T0 | warm | 2000 | 1.79 µs | 2.46 µs | 34.7 µs | 2.60 ms | 100.0 | 0.0 | 48 items | - |
| P1 | windows | cu | T0 | cold | 30 | 12.7 ms | 14.3 ms | 16.9 ms* | 17.4 ms | 100.0 | 0.0 | 48 items | - |

<details><summary>What each row measures</summary>

- `P1/cli-apps cu T2 warm` — `cu --no-daemon apps`: build the in-process system backend, list running apps — whole process per call (via process spawn: `cu` CLI, default build; data: live OS (read-only commands), in-process backend); command: `/Users/sam/Computer-Use/target/cu-bench/run/release/cu --json --no-daemon apps`
- `P1/cli-thin-windows-daemon cu T2 warm` — `cu --daemon windows`: connect to a resident read-only daemon, list windows — whole process per call (via process spawn: `cu` CLI, thin build; data: live OS (read-only) via the suite's read-only daemon child); command: `/Users/sam/Computer-Use/target/cu-bench/run/thin/release/cu --json --daemon --socket /var/folders/wz/p__jwrv56ps8wdc7mk8pv04r0000gn/T/cu-bench-8675-system-2.sock windows`
- `P1/cli-windows cu T2 warm` — `cu --no-daemon windows`: build the in-process system backend, list windows — whole process per call (via process spawn: `cu` CLI, default build; data: live OS (read-only commands), in-process backend); command: `/Users/sam/Computer-Use/target/cu-bench/run/release/cu --json --no-daemon windows`
- `P1/cli-windows-daemon cu T2 warm` — `cu --daemon windows`: connect to a resident read-only daemon, list windows — whole process per call (via process spawn: `cu` CLI, default build; data: live OS (read-only) via the suite's read-only daemon child); command: `/Users/sam/Computer-Use/target/cu-bench/run/release/cu --json --daemon --socket /var/folders/wz/p__jwrv56ps8wdc7mk8pv04r0000gn/T/cu-bench-8675-system-2.sock windows`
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
| C1 | cli-displays | cu | T2 | warm | 50 | 40.1 ms | 51.3 ms | 76.1 ms* | 79.5 ms | 100.0 | 0.0 | 308 B | - |
| C1 | daemon-displays | cu | T1 | warm | 2000 | 79.4 µs | 199 µs | 325 µs | 3.24 ms | 100.0 | 0.0 | 2 items | - |
| C1 | displays | cu | T0 | warm | 10000 | 66.0 µs | 154 µs | 403 µs | 8.93 ms | 100.0 | 0.0 | 2 items | - |
| C1 | displays | cu | T0 | cold | 30 | 13.4 ms | 32.2 ms | 47.2 ms* | 48.8 ms | 100.0 | 0.0 | 2 items | - |
| C2 | capture-cached | cu | T0 | warm | 300 | 42.0 ns | 83.0 ns | 1.95 µs* | 6.69 ms | 99.0 | 0.0 | 22.78 MiB | - |
| C2 | capture-fresh | cu | T0 | warm | 400 | 25.0 ms | 27.3 ms | 27.4 ms* | 31.9 ms | 99.5 | 0.0 | 22.78 MiB | - |
| C2 | capture-fresh | cu | T0 | cold | 30 | 163 ms | 211 ms | 339 ms* | 355 ms | 100.0 | 0.0 | 22.78 MiB | - |
| C2 | daemon-capture-shm-mock | cu | T1 | warm | 2000 | 600 µs | 856 µs | 6.51 ms | 16.4 ms | 100.0 | 0.0 | 15.62 MiB | - |
| C2 | jpg-file | screencapture | T2 | warm | 100 | 107 ms | 142 ms | 429 ms* | 441 ms | 100.0 | 0.0 | 846.1 KiB | - |
| C2 | png-file | screencapture | T2 | warm | 100 | 179 ms | 217 ms | 297 ms* | 371 ms | 100.0 | 0.0 | 2.96 MiB | - |
| C3 | capture-window-frontmost | cu | T0 | warm | 300 | 42.9 ms | 51.8 ms | 68.8 ms* | 95.8 ms | 99.7 | 0.0 | 15.42 MiB | - |
| C4 | capture-region-400x300 | cu | T0 | warm | 300 | 24.5 ms | 27.3 ms | 27.4 ms* | 33.8 ms | 99.3 | 0.0 | 1.83 MiB | - |
| C4 | region-400x300-png | screencapture | T2 | warm | 100 | 94.5 ms | 117 ms | 141 ms* | 164 ms | 100.0 | 0.0 | 467.9 KiB | - |
| C5 | box-2x-points | cu | T0 | warm | 1000 | 173 µs | 297 µs | 1.14 ms | 9.53 ms | 100.0 | 0.0 | 3.91 MiB | - |
| C5 | fit-claude | cu | T0 | warm | 1000 | 1.29 ms | 1.59 ms | 2.18 ms | 13.1 ms | 100.0 | 0.0 | 4.39 MiB | - |
| C5 | max-1280 | cu | T0 | warm | 1000 | 181 µs | 274 µs | 628 µs | 4.96 ms | 100.0 | 0.0 | 3.91 MiB | - |
| C6 | 5k-jpeg80-claude+b64 | cu | T0 | warm | 300 | 2.57 ms | 3.32 ms | 22.7 ms* | 35.4 ms | 100.0 | 0.0 | 299.7 KiB | - |
| C6 | 5k-png-native+b64 | cu | T0 | warm | 100 | 3.96 ms | 14.6 ms | 42.3 ms* | 53.8 ms | 100.0 | 0.0 | 10.01 MiB | - |
| C6 | base64-1MiB | cu | T0 | warm | 2000 | 68.5 µs | 136 µs | 429 µs | 2.06 ms | 100.0 | 0.0 | 1.33 MiB | - |
| C6 | capture+jpeg80-claude+b64 | cu | T0 | warm | 200 | 28.9 ms | 32.9 ms | 36.2 ms* | 46.4 ms | 99.0 | 0.0 | 237.1 KiB | - |
| C6 | encode-jpeg-claude | cu | T0 | cold | 30 | 2.50 ms | 3.39 ms | 4.50 ms* | 4.93 ms | 100.0 | 0.0 | 285.4 KiB | - |
| C6 | jpeg80-claude+b64 | cu | T0 | warm | 1000 | 2.11 ms | 2.71 ms | 4.87 ms | 7.15 ms | 100.0 | 0.0 | 285.4 KiB | - |
| C6 | jpeg80-max1280+b64 | cu | T0 | warm | 1000 | 815 µs | 1.13 ms | 5.88 ms | 23.2 ms | 100.0 | 0.0 | 269.4 KiB | - |
| C6 | jpeg80-native+b64 | cu | T0 | warm | 300 | 1.99 ms | 2.73 ms | 6.05 ms* | 6.85 ms | 100.0 | 0.0 | 763.2 KiB | - |
| C6 | jpeg80-openai-high+b64 | cu | T0 | warm | 1000 | 1.60 ms | 2.00 ms | 3.34 ms | 11.8 ms | 100.0 | 0.0 | 238.9 KiB | - |
| C6 | mcp-screenshot-mock | cu | T1 | warm | 300 | 4.80 ms | 6.54 ms | 13.4 ms* | 20.3 ms | 100.0 | 0.0 | 152.5 KiB | - |
| C6 | png-claude+b64 | cu | T0 | warm | 1000 | 2.27 ms | 2.73 ms | 4.12 ms | 11.0 ms | 100.0 | 0.0 | 1.20 MiB | - |
| C6 | png-native+b64 | cu | T0 | warm | 300 | 1.40 ms | 2.62 ms | 7.98 ms* | 36.4 ms | 100.0 | 0.0 | 2.62 MiB | - |
| C6 | png-points+b64 | cu | T0 | warm | 1000 | 937 µs | 1.10 ms | 1.70 ms | 3.45 ms | 100.0 | 0.0 | 851.6 KiB | - |

<details><summary>What each row measures</summary>

- `C1/cli-displays cu T2 warm` — `cu --no-daemon displays`: build the in-process system backend, list displays — whole process per call (via process spawn: `cu` CLI, default build; data: live OS (read-only commands), in-process backend); command: `/Users/sam/Computer-Use/target/cu-bench/run/release/cu --json --no-daemon displays`
- `C1/daemon-displays cu T1 warm` — list displays (bytes column = items returned) through the daemon (via cu-daemon child process over a Unix socket; data: live OS (read-only) in the daemon process)
- `C1/displays cu T0 warm` — list displays (bytes column = items returned) (via Rust API, in-process; data: live OS (read-only))
- `C1/displays cu T0 cold` — list displays (bytes column = items returned) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS (read-only)); command: `cu-bench __once displays`
- `C2/capture-cached cu T0 warm` — capture main display, cached (max_age 50 ms) to an in-memory BGRA frame (via Rust API, in-process; data: live screen (pixels stay in memory)); first error: timed out after 3s: taking screenshot
- `C2/capture-fresh cu T0 warm` — capture main display, fresh (max_age 0) to an in-memory BGRA frame (via Rust API, in-process; data: live screen (pixels stay in memory)); first error: timed out after 3s: taking screenshot
- `C2/capture-fresh cu T0 cold` — main display capture, fresh (max_age 0) — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live screen (in memory only)); command: `cu-bench __once capture-fresh`
- `C2/daemon-capture-shm-mock cu T1 warm` — capture of the mock 2560x1600 frame through the daemon (pixels via shared memory) (via cu-daemon child process over a Unix socket; data: mock backend in the daemon process)
- `C2/jpg-file screencapture T2 warm` — screencapture jpg-file (JPEG output, read back into memory) (via spawn per call (screencapture); data: live screen (written to a temp file, then read back)); command: `screencapture -x -t jpg {out}`
- `C2/png-file screencapture T2 warm` — screencapture png-file (spawn per call is its only mode; timed until the PNG is read into memory) (via spawn per call (screencapture); data: live screen (written to a temp file, then read back)); command: `screencapture -x -t png {out}`
- `C3/capture-window-frontmost cu T0 warm` — capture frontmost normal-layer window to an in-memory BGRA frame (via Rust API, in-process; data: live screen (pixels stay in memory)); first error: timed out after 3s: taking screenshot
- `C4/capture-region-400x300 cu T0 warm` — capture 400x300 pt region at the centre of the main display to an in-memory BGRA frame (via Rust API, in-process; data: live screen (pixels stay in memory)); first error: timed out after 3s: taking screenshot
- `C4/region-400x300-png screencapture T2 warm` — screencapture region-400x300-png (region capture) (via spawn per call (screencapture); data: live screen (written to a temp file, then read back)); command: `screencapture -x -t png -R 100,100,400,300 {out}`
- `C5/box-2x-points cu T0 warm` — downscale 2560x1600 BGRA to box-2x-points (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C5/fit-claude cu T0 warm` — downscale 2560x1600 BGRA to fit-claude (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C5/max-1280 cu T0 warm` — downscale 2560x1600 BGRA to max-1280 (via Rust API, in-process; data: synthetic 2560x1600 Retina desktop (cu_image::synth::desktop))
- `C6/5k-jpeg80-claude+b64 cu T0 warm` — BGRA frame → 5k-jpeg80-claude+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 5120x2880 desktop)
- `C6/5k-png-native+b64 cu T0 warm` — BGRA frame → 5k-png-native+b64 (cu_image::Encoder, reused) (via Rust API, in-process; data: synthetic 5120x2880 desktop)
- `C6/base64-1MiB cu T0 warm` — base64 of 1 MiB (cu_image::base64::encode_into, reused buffer) (via Rust API, in-process; data: deterministic bytes)
- `C6/capture+jpeg80-claude+b64 cu T0 warm` — fresh capture → JPEG q80 at Fit::CLAUDE → base64 (the full MCP screenshot payload) (via Rust API, in-process; data: live screen (pixels stay in memory)); first error: timed out after 3s: taking screenshot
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
| I0 | click | cu | T0 | warm | 5000 | 13.0 ns | 15.0 ns | 27.0 ns | 459 ns | 100.0 | 0.0 | - | - |
| I0 | key-chord | cu | T0 | warm | 5000 | 36.0 ns | 41.0 ns | 93.0 ns | 861 ns | 100.0 | 0.0 | - | - |
| I0 | type-100-ascii | cu | T0 | warm | 5000 | 147 ns | 173 ns | 650 ns | 2.99 µs | 100.0 | 0.0 | - | - |
| I0 | type-100-unicode | cu | T0 | warm | 5000 | 1.06 µs | 1.46 µs | 6.52 µs | 62.3 µs | 100.0 | 0.0 | - | - |
| I1 | cursor | cu | T0 | warm | 10000 | 71.0 ns | 95.0 ns | 283 ns | 2.95 µs | 100.0 | 0.0 | - | - |
| I1 | cursor | cu | T0 | cold | 30 | 7.02 µs | 8.50 µs | 8.99 µs* | 9.00 µs | 100.0 | 0.0 | - | - |
| I1 | daemon-cursor | cu | T1 | warm | 2000 | 6.79 µs | 11.3 µs | 42.6 µs | 127 µs | 100.0 | 0.0 | - | - |
| I1 | ffi-cursor-system | cu | T0 | warm | 10000 | 70.0 ns | 103 ns | 276 ns | 26.0 µs | 100.0 | 0.0 | - | - |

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
| O1 | ocr-accurate | cu | T0 | warm | 46 | 368 ms | 474 ms | 564 ms* | 622 ms | 100.0 | 0.0 | 3.9 KiB | - |
| O1 | ocr-accurate | cu | T0 | cold | 24 | 521 ms | 593 ms | 815 ms* | 868 ms | 100.0 | 0.0 | 3.9 KiB | - |
| O1 | ocr-fast | cu | T0 | warm | 200 | 82.7 ms | 95.4 ms | 120 ms* | 128 ms | 100.0 | 0.0 | 4.1 KiB | - |
| O1 | ocr-fast | cu | T0 | cold | 30 | 118 ms | 150 ms | 268 ms* | 269 ms | 100.0 | 0.0 | 4.1 KiB | - |
| O2 | ocr-accurate-region | cu | T0 | warm | 100 | 178 ms | 217 ms | 306 ms* | 308 ms | 100.0 | 0.0 | 1.4 KiB | - |
| O2 | ocr-fast-region | cu | T0 | warm | 708 | 26.5 ms | 32.8 ms | 45.4 ms* | 52.8 ms | 100.0 | 0.0 | 1.3 KiB | - |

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
| F1 | cli-thin-tree-mock | cu | T2 | warm | 50 | 8.96 ms | 14.7 ms | 16.3 ms* | 16.3 ms | 100.0 | 0.0 | 1.9 KiB | - |
| F1 | cli-tree-mock | cu | T2 | warm | 50 | 11.7 ms | 16.9 ms | 26.7 ms* | 29.3 ms | 100.0 | 0.0 | 1.9 KiB | - |
| F1 | observe+outline-electron | cu | T0 | warm | 1000 | 113 µs | 202 µs | 393 µs | 1.35 ms | 100.0 | 0.0 | 2.0 KiB | 598 |
| F1 | observe+outline-finder | cu | T0 | warm | 1000 | 109 µs | 214 µs | 436 µs | 496 µs | 100.0 | 0.0 | 3.4 KiB | 1302 |
| F1 | observe+outline-safari | cu | T0 | warm | 1000 | 49.7 µs | 93.4 µs | 252 µs | 373 µs | 100.0 | 0.0 | 1.4 KiB | 392 |
| F1 | observe+outline-settings | cu | T0 | warm | 1000 | 45.8 µs | 78.9 µs | 210 µs | 505 µs | 100.0 | 0.0 | 1.9 KiB | 592 |
| F1 | observe+outline-synthetic-2k | cu | T0 | warm | 1000 | 177 µs | 313 µs | 529 µs | 3.31 ms | 100.0 | 0.0 | 1.3 KiB | 447 |
| F1 | observe-live | cu | T0 | warm | 200 | 20.4 ms | 23.5 ms | 32.2 ms* | 34.7 ms | 100.0 | 0.0 | 13.3 KiB | 3237 |
| F1 | observe-mock | cu | T0 | cold | 30 | 4.32 ms | 6.37 ms | 7.11 ms* | 7.36 ms | 100.0 | 0.0 | 3.4 KiB | 1302 |
| F1 | raw-tree-json-finder | cu | T0 | warm | 1000 | 92.2 µs | 114 µs | 211 µs | 357 µs | 100.0 | 0.0 | 90.3 KiB | 31353 |
| F1 | render-compact-finder | cu | T0 | warm | 2000 | 31.4 µs | 41.8 µs | 110 µs | 522 µs | 100.0 | 0.0 | 3.0 KiB | 1071 |
| F1 | render-html-finder | cu | T0 | warm | 2000 | 32.6 µs | 41.7 µs | 104 µs | 321 µs | 100.0 | 0.0 | 4.1 KiB | 1522 |
| F1 | render-json-finder | cu | T0 | warm | 2000 | 33.8 µs | 43.2 µs | 91.1 µs | 243 µs | 100.0 | 0.0 | 4.7 KiB | 1654 |
| F1 | render-markdown-finder | cu | T0 | warm | 2000 | 37.9 µs | 56.4 µs | 127 µs | 352 µs | 100.0 | 0.0 | 4.1 KiB | 1652 |
| F1 | render-outline-finder | cu | T0 | warm | 2000 | 24.6 µs | 31.8 µs | 74.9 µs | 146 µs | 100.0 | 0.0 | 3.4 KiB | 1302 |
| F2 | observer-delta-finder | cu | T0 | warm | 1000 | 116 µs | 209 µs | 432 µs | 1.19 ms | 100.0 | 0.0 | 61 B | 20 |

<details><summary>What each row measures</summary>

- `F1/cli-thin-tree-mock cu T2 warm` — `cu --mock tree`: observe + outline render of the mock computer's tree — whole process per call (via process spawn: `cu` CLI, thin build; data: mock backend); command: `/Users/sam/Computer-Use/target/cu-bench/run/thin/release/cu --json --mock tree`
- `F1/cli-tree-mock cu T2 warm` — `cu --mock tree`: observe + outline render of the mock computer's tree — whole process per call (via process spawn: `cu` CLI, default build; data: mock backend); command: `/Users/sam/Computer-Use/target/cu-bench/run/release/cu --json --mock tree`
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
| X1 | action-json-dispatch-mock | cu | T0 | warm | 5000 | 154 ns | 187 ns | 341 ns | 8.21 µs | 100.0 | 0.0 | - | - |
| X1 | backend | cu | T0 | cold | 30 | 21.3 ms | 26.6 ms | 32.9 ms* | 33.2 ms | 100.0 | 0.0 | - | - |
| X1 | cli-click-mock | cu | T2 | warm | 50 | 11.3 ms | 16.0 ms | 29.5 ms* | 40.0 ms | 100.0 | 0.0 | 538 B | - |
| X1 | cli-thin-click-mock | cu | T2 | warm | 50 | 8.53 ms | 11.8 ms | 18.8 ms* | 19.8 ms | 100.0 | 0.0 | 538 B | - |
| X1 | cli-thin-version | cu | T2 | warm | 50 | 3.34 ms | 6.65 ms | 9.96 ms* | 10.8 ms | 100.0 | 0.0 | 123 B | - |
| X1 | cli-version | cu | T2 | warm | 50 | 5.91 ms | 8.78 ms | 15.7 ms* | 17.4 ms | 100.0 | 0.0 | 123 B | - |
| X1 | daemon-batch10-mock | cu | T1 | warm | 2000 | 9.58 µs | 19.8 µs | 75.6 µs | 1.34 ms | 100.0 | 0.0 | - | - |
| X1 | daemon-click-mock | cu | T1 | warm | 5000 | 6.96 µs | 10.6 µs | 41.9 µs | 150 µs | 100.0 | 0.0 | - | - |
| X1 | daemon-cursor-mock | cu | T1 | warm | 10000 | 6.62 µs | 14.1 µs | 284 µs | 3.95 ms | 100.0 | 0.0 | - | - |
| X1 | daemon-ping | cu | T1 | warm | 10000 | 6.50 µs | 10.5 µs | 37.8 µs | 539 µs | 100.0 | 0.0 | - | - |
| X1 | ffi-abi-version | cu | T0 | warm | 10000 | 0.00 ns | 42.0 ns | 42.0 ns | 458 ns | 100.0 | 0.0 | - | - |
| X1 | ffi-click-mock | cu | T0 | warm | 5000 | 19.0 ns | 48.0 ns | 251 ns | 6.42 µs | 100.0 | 0.0 | - | - |
| X1 | ffi-cursor-mock | cu | T0 | warm | 10000 | 5.00 ns | 7.00 ns | 10.0 ns | 677 ns | 100.0 | 0.0 | - | - |
| X1 | ffi-error-path | cu | T0 | warm | 10000 | 141 ns | 169 ns | 451 ns | 60.5 µs | 100.0 | 0.0 | - | - |
| X1 | ffi-perform-json-mock | cu | T0 | warm | 5000 | 159 ns | 236 ns | 2.69 µs | 1.08 ms | 100.0 | 0.0 | - | - |
| X1 | mcp-click-mock | cu | T1 | warm | 5000 | 12.5 µs | 25.5 µs | 293 µs | 12.9 ms | 100.0 | 0.0 | 127 B | - |
| X1 | mcp-ping | cu | T1 | warm | 10000 | 7.42 µs | 17.3 µs | 64.4 µs | 2.00 ms | 100.0 | 0.0 | 40 B | - |
| X1 | mcp-tools-list | cu | T1 | warm | 2000 | 159 µs | 293 µs | 523 µs | 7.77 ms | 100.0 | 0.0 | 15.3 KiB | - |
| X1 | noop | osascript | T2 | warm | 200 | 43.6 ms | 54.0 ms | 65.2 ms* | 68.3 ms | 100.0 | 0.0 | - | - |
| X1 | spawn-floor | true | T2 | warm | 200 | 1.19 ms | 1.86 ms | 4.24 ms* | 5.72 ms | 100.0 | 0.0 | - | - |
| X1 | trait-call-mock | cu | T0 | warm | 10000 | 41.0 ns | 42.0 ns | 84.0 ns | 17.7 µs | 100.0 | 0.0 | - | - |

<details><summary>What each row measures</summary>

- `X1/action-json-dispatch-mock cu T0 warm` — parse an Action from JSON and Backend::perform it on MockComputer (via Rust API, in-process; data: mock backend)
- `X1/backend cu T0 cold` — construct computer_use::system_backend() — first call in a fresh process (measured inside the child) (via Rust API, fresh process (cu-bench __once); data: live OS); command: `cu-bench __once backend`
- `X1/cli-click-mock cu T2 warm` — `cu --mock click 100 100`: a click recorded by the mock computer (nothing is posted) — whole process per call (via process spawn: `cu` CLI, default build; data: mock backend); command: `/Users/sam/Computer-Use/target/cu-bench/run/release/cu --json --mock click 100 100`
- `X1/cli-thin-click-mock cu T2 warm` — `cu --mock click 100 100`: a click recorded by the mock computer (nothing is posted) — whole process per call (via process spawn: `cu` CLI, thin build; data: mock backend); command: `/Users/sam/Computer-Use/target/cu-bench/run/thin/release/cu --json --mock click 100 100`
- `X1/cli-thin-version cu T2 warm` — `cu version`: process start, argument parsing, output, exit (no backend) — whole process per call (via process spawn: `cu` CLI, thin build; data: no backend); command: `/Users/sam/Computer-Use/target/cu-bench/run/thin/release/cu --json version`
- `X1/cli-version cu T2 warm` — `cu version`: process start, argument parsing, output, exit (no backend) — whole process per call (via process spawn: `cu` CLI, default build; data: no backend); command: `/Users/sam/Computer-Use/target/cu-bench/run/release/cu --json version`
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
| Q1 | fuzzy-find-best | cu | T0 | warm | 2000 | 29.7 µs | 40.5 µs | 117 µs | 1.76 ms | 100.0 | 0.0 | 2 items | - |
| Q1 | index-build | cu | T0 | warm | 2000 | 3.83 µs | 4.79 µs | 36.4 µs | 214 µs | 100.0 | 0.0 | - | - |
| Q1 | select-all-buttons | cu | T0 | warm | 2000 | 3.00 µs | 5.79 µs | 24.7 µs | 917 µs | 100.0 | 0.0 | 12 items | - |
| Q1 | select-button-10k | cu | T0 | warm | 300 | 61.4 µs | 183 µs | 896 µs* | 1.09 ms | 100.0 | 0.0 | 589 items | - |
| Q1 | select-row-has-text | cu | T0 | warm | 2000 | 11.0 µs | 14.3 µs | 55.4 µs | 329 µs | 100.0 | 0.0 | 65 items | - |
| Q1 | select-search-field | cu | T0 | warm | 2000 | 5.67 µs | 7.13 µs | 31.6 µs | 2.21 ms | 100.0 | 0.0 | 41 items | - |
| Q2 | find-by-id-10k | cu | T0 | warm | 2000 | 19.5 µs | 23.6 µs | 111 µs | 1.79 ms | 100.0 | 0.0 | - | - |
| Q3 | hit-test-10k | cu | T0 | warm | 5000 | 18.4 µs | 24.8 µs | 84.5 µs | 8.43 ms | 100.0 | 0.0 | - | - |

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
| W1 | settle-cpu-120ms-2560x1600 | cu | T0 | warm | 300 | 309 µs | 568 µs | 3.67 ms* | 8.88 ms | 100.0 | 0.0 | 12 items | - |
| W1 | settle-cpu-never-2560x1600 | cu | T0 | warm | 300 | 3.71 µs | 5.17 µs | 62.4 µs* | 395 µs | 100.0 | 0.0 | 8 items | - |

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
| `C2/grab mss T2 warm` — mss grab (Python CoreGraphics capture floor (process per call; the in-process T0 number needs a resident Python host)) | python module mss not installed |
| `C2/image-screen peekaboo T2 warm` — peekaboo image-screen (CLI per call) | peekaboo not installed (cu-bench never installs tools) |
| `C2/screenshot pyautogui T2 warm` — pyautogui screenshot (pyscreeze shells out to screencapture on macOS) | python module pyautogui not installed |
| `C2/snapshot hammerspoon T1 warm` — hammerspoon snapshot (IPC overhead is part of its real usage) | hammerspoon not installed (cu-bench never installs tools) |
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
| `P1/list-apps peekaboo T2 warm` — peekaboo list-apps (conservatively treated as needing Screen Recording) | peekaboo not installed (cu-bench never installs tools) |
| `P1/system-events-processes osascript T2 warm` — osascript system-events-processes (needs Automation consent for System Events) | needs Automation consent; not run unattended because asking could show a prompt |

## Pending measurements and how to take them

- **Live scenarios: input→app-received (I3, I8, A6), input→pixels (C7), act→settled observation with stale rate (S2), 10-step script (S8), baseline click tools** — These send real input and need Accessibility + Screen Recording. Run on a dedicated machine or VM (AGENTS.md); start the fixture, then click its window within the start delay. The interlock refuses (and aborts) unless the fixture is frontmost and the target is inside its window. Step by step: docs/benchmarks/RUNBOOK.md §4.

  ```sh
  testapp/build.sh && open -n testapp/build/CUTestApp.app --args --activate && CU_LIVE_TESTS=1 CARGO_TARGET_DIR=target/cu-bench cargo run -p cu-bench --release -- live --live --start-delay 5 --out docs/benchmarks/results/2026-11-30-mac17-9-macos26.6-live
  ```

- **Session spread** — The spec asks for ≥3 independent sessions on different days after a fresh boot, on an idle machine on AC power. Compare sessions with:

  ```sh
  CARGO_TARGET_DIR=target/cu-bench cargo run -p cu-bench --release -- compare docs/benchmarks/results/<session-a> docs/benchmarks/results/<session-b>
  ```

## Reproduce

```sh
target/cu-bench/run/release/cu-bench run --wait-for-load 6 --wait-max-secs 900 --ax-app Finder --label 2026-11-29-mac17-9-macos26.6-full --note binaries (cu-bench, cu default, cu thin) built from a git archive of HEAD 68ee90d, which includes cu-capture's fresh-capture fix (5430713, 0e12bd0); other agents' uncommitted edits excluded --out docs/benchmarks/results/2026-11-29-mac17-9-macos26.6-full
```

## Further results in this directory

- [`settle-sim.md`](settle-sim.md): settle versus fixed sleeps, scripted simulation (not a live measurement)
- [`model.md`](model.md): end-to-end per-step latency and token model (a calculator over these results)
- [`compare.md`](compare.md): comparison against the previous committed run
