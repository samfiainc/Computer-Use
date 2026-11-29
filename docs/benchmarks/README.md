# Benchmarks

Measured latency of the toolkit, produced by `cu-bench` (`crates/cu-bench`), which implements
the suite specified in [`docs/research/benchmarks.md`](../research/benchmarks.md) §8.

**Read the labels.** Every number here carries a tier, a mode and the data it ran on, and a
number only means what its label says:

| label | meaning |
|---|---|
| **T0** | in-process library call (Rust API) |
| **T1** | round trip to a resident server in a *separate process*: the `cu-daemon` child over a Unix socket, or the `cu-mcp` stdio child over pipes |
| **T2** | a fresh process per call (spawn, set up, do the work, exit) |
| **warm** | after warm-up, in a process that has done the operation before |
| **cold** | the first call in a fresh process, measured inside that process |
| data: *mock backend* | `cu_core::mock::MockComputer`: isolates protocol / transport overhead, says nothing about the OS |
| data: *fixture* | the hand-built `cu-observe` app trees (Finder, Safari, Settings, Electron), or synthetic trees |
| data: *synthetic desktop* | `cu_image::synth::desktop`, a deterministic 2560×1600 Retina-like frame (real screenshots never enter the repository) |
| data: *live OS (read-only)* | the real macOS APIs, through a wrapper that refuses every input or app-control call |

"Fast" only counts if the result is also correct: live scenarios verify each effect against
the fixture app's journal and report a **stale rate** — an observation returned before the UI
reflected the action is a failure, not a fast success (research doc §3.1, §8.3).

## Results

| directory | what | status |
|---|---|---|
| [`results/2026-11-29-mac17-9-macos26.6/`](results/2026-11-29-mac17-9-macos26.6/REPORT.md) | non-live suite: encoders, observation, selectors, input planning, daemon / MCP round trips, process spawn, cold starts, read-only OS queries, Vision OCR on a synthetic frame, spawn-floor and `osascript` baselines | measured on a **heavily loaded** shared machine (see the report header); capture, AX and live numbers pending |

### Headline numbers from the first run (2026-11-29, non-live, loaded machine)

Apple M5 Pro, macOS 26.6, bare metal, release build. The 1-minute load average was 25.6 on
15 logical CPUs when the run started (about twenty agents were compiling on the same machine),
so medians are pessimistic and tails are inflated. No Screen Recording or Accessibility
permission. Medians, warm unless stated:

| what | tier | p50 | notes |
|---|---|---:|---|
| cursor position read | T0 | 104 ns | live OS, read-only |
| frontmost app | T0 | 1.46 µs | live OS, read-only |
| running apps (16) / window list (58) | T0 | 195 µs / 622 µs | live OS, read-only |
| `is_trusted` / uncached Screen Recording preflight | T0 | 458 ns / 12.0 ms | the preflight is the OS's cost; `cu-apps` caches it |
| plan a click / ⌘⇧A / 100 ASCII chars (events built, not posted) | T0 | 18 ns / 50 ns / 224 ns | `cu-input` + `NullSink` |
| 2560×1600 BGRA → JPEG q80 at the Claude size → base64 | T0 | 5.0 ms | synthetic desktop, 285 KiB of base64 |
| 2560×1600 BGRA → JPEG q80 ≤1280 px → base64 | T0 | 1.6 ms | 269 KiB |
| 2560×1600 BGRA → PNG native → base64 | T0 | 2.3 ms | 2.6 MiB |
| 5120×2880 BGRA → JPEG q80 at the Claude size → base64 | T0 | 4.7 ms | 300 KiB |
| observe + outline render, Finder fixture | T0 | 206 µs | 1,302 estimated tokens vs 31,353 for the raw tree as JSON |
| selector `button` on the Finder tree / `button:enabled` on a 10k-node tree | T0 | 7.6 µs / 210 µs | parse included |
| Vision OCR, fast / accurate, full 2560×1600 frame | T0 | 116 ms / 632 ms | synthetic frame, no capture involved |
| Vision OCR, fast, 800×600 px region | T0 | 40 ms | |
| daemon round trip: ping / mock click / 10-click batch | T1 | 8.3 µs / 8.4 µs / 12.9 µs | separate process, Unix socket |
| daemon: mock 2560×1600 frame via shared memory | T1 | 730 µs | |
| MCP stdio round trip: ping / mock click | T1 | 9.1 µs / 17.1 µs | separate process, JSON-RPC over pipes |
| MCP `screenshot` of the mock frame (JPEG, 1280 px) | T1 | 7.0 ms | 152 KiB response |
| construct `system_backend()` in a fresh process | cold | 29 ms | |
| whole process per call: no-op / cursor / window list | T2 | 6.8 ms / 35 ms / 53 ms | `cu-bench __once` standing in for the `cu` CLI |
| `/usr/bin/true` / `osascript -e 'return 0'` | T2 | 1.9 ms / 63 ms | baseline floors, same machine and session |

Not yet measured (need permissions or live input): every capture number, every AX number,
every input→effect latency and stale rate, and every competitor tool except the two floors
above (none of cliclick, Peekaboo, cua-driver, pyautogui, mss, Hammerspoon is installed here,
and `screencapture` needs Screen Recording). The exact commands are at the end of the report.
Finding for `cu-capture`: without Screen Recording, `ScreenCapture::displays()` returns an
empty list instead of the displays (or `PermissionDenied`); the suite counts that as a failure,
so the C1 rows are empty.

Each directory holds `env.json` (machine, OS, load, permissions, git SHA), `samples/*.jsonl`
(every sample, one JSON object per line), `summary.json`, `REPORT.md` and a self-contained
`report.html` (open it locally; no scripts, no network).

## Running

```sh
export CARGO_TARGET_DIR=target/cu-bench
# Everything that is safe on any machine: no input, no permission prompts.
cargo run -p cu-bench --release -- run --out docs/benchmarks/results/<date>-<machine>
# A quick smoke run (10% of the samples; p99 indicative).
cargo run -p cu-bench --release -- run --quick
# Regenerate the reports of a result directory.
cargo run -p cu-bench --release -- report docs/benchmarks/results/<dir>
# Compare two runs; exits 1 when a case regressed (CI).
cargo run -p cu-bench --release -- compare <base-dir> <new-dir> --max-regression 10
```

`cu-bench run` measures, at every tier it can: display list, frontmost app, running apps,
window list, cursor read, permission preflight, `is_trusted`, Vision OCR (fast / accurate, full
frame and region, on the synthetic frame), downscale and encode (PNG / JPEG / base64 at the
sizes providers want, 2560×1600 and 5K), observation build and render on the fixtures with
token estimates, selector queries, element lookup and hit testing on a 10k-node tree, input
event construction (planned, never posted), daemon and MCP round trips, `cu-bench __once`
cold starts and process-per-call costs, and the baseline tools that are installed and need
no new permission. With Screen Recording it adds cached / fresh display, window and region
capture and capture + encode; with Accessibility it adds AX tree snapshots (full / visible /
limited) of the apps named with `--ax-app`, `element_at`, `focused_element` and a live
observation.

### Live scenarios (send real input)

`cu-bench live` drives the fixture app (`testapp/`) with real input and needs Accessibility
and Screen Recording. Run it only on a dedicated machine or VM (AGENTS.md):

```sh
testapp/build.sh
open -n testapp/build/CUTestApp.app --args --activate
CU_LIVE_TESTS=1 cargo run -p cu-bench --release -- live --live --start-delay 5 \
  --out docs/benchmarks/results/<date>-<machine>-live
# click the CUTestApp window during the 5-second countdown
```

Three locks guard it: the `--live` flag, `CU_LIVE_TESTS=1`, and an interlock that, before
every action, checks that the fixture is the frontmost app, that its main window is visible
and key, that a pointer target lies inside the window's content area with no other app's
window above it, and that accessibility actions target the fixture's pid. Any refusal aborts
the run. The harness never launches, activates or focuses an app itself.

Scenarios: click → app received (`I3`), keystroke → app received (`I8`), `AXPress` → app
received (`A6`), click → first fresh capture showing the probe's new colour with inject /
deliver / render / observe legs (`C7`), act → observation with and without settling, with the
stale rate (`S2`), a verified 10-step script (`S8`), and installed baseline tools' click
commands (`cliclick`, `pyautogui`, `peekaboo`; `osascript` needs Automation consent and is
never requested).

## Methodology

- **Clock:** `CLOCK_UPTIME_RAW` (= `mach_absolute_time`), the clock the fixture journals with.
- **Warm-up:** the first `max(5, 1%)` samples of each warm case are recorded (flagged
  `"warmup": true`) and excluded from summaries. Cold cases have no warm-up.
- **Batching:** operations under 2 µs are timed in batches (`"iters"` > 1 in the sample) so
  clock resolution does not dominate; their percentiles are of batch means.
- **Interleaving:** cases run in 20 rounds, each visiting every case in a freshly shuffled,
  seeded order, so drift spreads across cases (ABAB…, research doc §8.1).
- **Budgets:** each case stops at its target sample count or after `--max-case-secs` (20 s
  default), whichever comes first; the actual `n` is in every table.
- **Statistics:** p50 / p90 / p99 / p99.9 / min / max / mean / sd over successful samples;
  95% bootstrap CIs (10,000 resamples, seeded) on p50 and p99; p99 marked *indicative* below
  1,000 samples. `compare` uses a bootstrap CI of the ratio of medians and a Mann-Whitney U
  test; a case regresses only if the median slowed by more than the threshold **and** the CI
  excludes 1.0 **and** the change exceeds a 500 ns noise floor, or if its ok rate fell or its
  stale rate rose by more than one percentage point.
- **Tokens** are `cu-observe`'s heuristic estimate, a labelled proxy, not a provider tokenizer.
- **Environment:** `env.json` records model, chip, cores, memory, macOS build, VM or bare
  metal, displays, power source and Low Power Mode, thermal state, load average before and
  after (a warning is printed when the 1-minute load exceeds half the logical CPUs),
  permission states, git SHA and dirty flag, rustc, and baseline tool versions. For privacy,
  host name and running-app names are not recorded (only the count; `--record-app-names`
  opts in).
- **Fairness:** baselines get their own warm-up, write to a temp directory and are timed
  until their output is read back into memory; command lines are printed verbatim in the
  report. We publish no comparative claim against a tool we have not measured on the same
  machine in the same session.

Deviations from the spec, on purpose: cold samples are spaced by 200 ms rather than 1 s
(`--cold-gap-ms 1000` restores it); `cu-bench __once` stands in for the `cu` CLI at T2 until
that binary exists; FFI overhead is not measured yet (`cu-ffi` has no stable entry point to
call from Rust without going through the same code paths T0 already covers).
