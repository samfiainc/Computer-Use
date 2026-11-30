# cu-bench report: 2026-11-29-mac17-9-macos26.6-batchfix

**Machine:** Apple M5 Pro (Mac17,9), 15 logical CPUs (5P+10E), 24 GB RAM, macOS 26.6 (25G72), bare metal  
**Displays:** 1512×982 pt @2x (main), 1920×1080 pt @1x  
**Power:** Now drawing from 'AC Power'  
**Load average:** before 5.93 6.78 8.53, after 5.93 6.78 8.53  
**Permissions:** Screen Recording granted, Accessibility granted, post events granted  
**Build:** cu-bench 0.1.0 (release), git 5777b79d0012, rustc 1.98.1 (48a229cea 2026-09-01)

> waited 100 s for the 1-minute load average to fall to ≤ 6 (it was 8.1 when waiting began, 5.9 when the run started)

> re-measures the cases the full run timed below clock resolution, after cu-bench 9efb005 (batching fix)

> 1-minute load average during the run: min 5.9, mean 5.9, max 5.9 (1 samples, every 5 s)

All times are wall-clock per operation (median and tail of successful samples, warm-up excluded). Tiers: **T0** in-process library call, **T1** round trip to a resident server, **T2** fresh process per call. `cold` = first call in a fresh process. Bytes and tokens are medians of the produced payload; tokens use the `cu-observe` heuristic estimator, a labelled proxy, not a provider tokenizer.

## Round trips and process overhead

| bench | variant | tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale% | bytes | tokens |
|---|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| X1 | ffi-abi-version | cu | T0 | warm | 10000 | 0.00 ns | 0.00 ns | 2.00 ns | 9.00 ns | 100.0 | 0.0 | - | - |
| X1 | ffi-cursor-mock | cu | T0 | warm | 10000 | 6.00 ns | 9.00 ns | 16.0 ns | 311 ns | 100.0 | 0.0 | - | - |
| X1 | trait-call-mock | cu | T0 | warm | 10000 | 5.00 ns | 6.00 ns | 10.0 ns | 438 ns | 100.0 | 0.0 | - | - |

<details><summary>What each row measures</summary>

- `X1/ffi-abi-version cu T0 warm` — cu_abi_version(): one call across the C boundary (the floor) (via C ABI, in-process (cu-ffi extern "C" functions); data: none)
- `X1/ffi-cursor-mock cu T0 warm` — cu_cursor_position on the mock: handle check + backend call + struct out-parameter (compare X1/trait-call-mock) (via C ABI, in-process (cu-ffi extern "C" functions); data: mock backend)
- `X1/trait-call-mock cu T0 warm` — cursor_position() through the Backend trait object (dispatch floor) (via Rust API, in-process; data: mock backend)

</details>

`*` p99 is indicative: fewer than 1,000 samples.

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
target/cu-bench/run/release/cu-bench run --wait-for-load 6 --wait-max-secs 300 --no-system --no-ipc --no-spawn --no-baselines --no-sim --no-5k --filter trait-call-mock --filter ffi-abi-version --filter ffi-cursor-mock --label 2026-11-29-mac17-9-macos26.6-batchfix --note re-measures the cases the full run timed below clock resolution, after cu-bench 9efb005 (batching fix) --out docs/benchmarks/results/2026-11-29-mac17-9-macos26.6-batchfix
```
