# Benchmarks

Measured latency of the toolkit, produced by `cu-bench` (`crates/cu-bench`), which implements
the suite specified in [`docs/research/benchmarks.md`](../research/benchmarks.md) §8. To
reproduce or extend any of it, follow [`RUNBOOK.md`](RUNBOOK.md).

**Read the labels.** Every number carries a tier, a mode and the data it ran on, and means only
what its label says:

| label | meaning |
|---|---|
| **T0** | in-process library call (Rust API, or the C ABI where marked) |
| **T1** | round trip to a resident server in a *separate process*: the `cu-daemon` child over a Unix socket, or the `cu-mcp` stdio child over pipes |
| **T2** | a fresh process per call (spawn, set up, do the work, exit) |
| **warm** / **cold** | after warm-up / the first call in a fresh process, measured inside that process |
| data: *live screen*, *live OS (read-only)* | the real macOS APIs, through a wrapper that refuses every input or app-control call; pixels stay in memory |
| data: *mock backend* | `cu_core::mock::MockComputer`: isolates protocol / transport overhead, says nothing about the OS |
| data: *fixture*, *synthetic* | the hand-built `cu-observe` app trees, or `cu_image::synth::desktop` frames |
| **simulation** | the scripted settle experiment: a virtual clock and a scripted screen, no OS at all |

"Fast" only counts if the result is also correct: an observation returned before the UI showed
the effect of an action is a failure (a *stale* observation), not a fast success.

## Results

| directory | what | load (1-min, 15 CPUs) |
|---|---|---|
| [`2026-11-29-mac17-9-macos26.6-full/`](results/2026-11-29-mac17-9-macos26.6-full/REPORT.md) | **current reference**: everything non-live with Screen Recording + Accessibility granted, including the `cu` CLI (default and thin builds), the C ABI, the settle simulation and the step model; [comparison with the run before](results/2026-11-29-mac17-9-macos26.6-full/compare.md) and [with the first pass](results/2026-11-29-mac17-9-macos26.6-full/compare-first-pass.md) | mean 5.2 (min 3.6, max 7.1) |
| [`2026-11-29-mac17-9-macos26.6-batchfix/`](results/2026-11-29-mac17-9-macos26.6-batchfix/REPORT.md) | re-measures the three sub-10 ns cases after a batching fix in the runner (see below) | 5.9 |
| [`2026-11-29-mac17-9-macos26.6-permissions/`](results/2026-11-29-mac17-9-macos26.6-permissions/REPORT.md) | first real-screen run (by the coordinator), before cu-capture's fresh-capture fix; no `cu` CLI cases | mean 5.4 |
| [`2026-11-29-mac17-9-macos26.6/`](results/2026-11-29-mac17-9-macos26.6/REPORT.md) | first pass: no permissions, heavily loaded machine | 25.6 at start |

All runs: Apple M5 Pro (Mac17,9), 15 logical CPUs, 24 GB, macOS 26.6 (25G72), bare metal, AC
power, release build with fat LTO. Displays: 1512×982 pt @2x (main, 3024×1964 px) and
1920×1080 pt @1x. The machine is shared with other agents compiling; the load column says how
busy it was, and each report header has the full record. None of the runs sends input: the
live suite (input → effect latency and the live stale rate) is still to be run, on a machine
nobody is using ([`RUNBOOK.md`](RUNBOOK.md) §4).

### Headline numbers: the real-screen run

From `2026-11-29-mac17-9-macos26.6-full` (git `68ee90d`, Screen Recording and Accessibility
granted, 1-minute load 3.6–7.1 during the run). Medians, warm unless stated; p99 in brackets
where the tail matters.

| what | tier | p50 | notes |
|---|---|---:|---|
| fresh capture, main display (3024×1964 px) | T0 | 25.0 ms (p99 27.4 ms) | ScreenCaptureKit stream; was 149 ms before cu-capture's fix (5430713, 0e12bd0) |
| fresh capture, 400×300 pt region | T0 | 24.5 ms | |
| capture of the frontmost window | T0 | 42.9 ms | |
| cached capture (latest frame, max_age 50 ms) | T0 | 42 ns | returns the frame already in hand |
| fresh capture → JPEG q80 at the Claude size → base64 | T0 | 28.9 ms | the whole MCP screenshot payload, 237 KiB |
| first fresh capture in a new process | cold | 163 ms | stream start; was 3.2 s before the fix |
| JPEG q80 at the Claude size + base64 of a 2560×1600 frame | T0 | 2.11 ms | synthetic frame, encode only |
| AX `element_at` / `focused_element` | T0 | 171 µs / 86.6 µs | `focused_element` found nothing in 20% of calls (no focused element) |
| AX tree of Finder: 200-node limit / visible (382) / full (822) | T0 | 12.9 ms / 22.7 ms / 475 ms | full was 177 ms in the previous run: flagged as a regression in `compare.md`, cause not investigated |
| live observation of the frontmost app (tree + prune + outline) | T0 | 20.4 ms | 3,237 estimated tokens |
| Observer delta turn after one title changed (Finder fixture) | T0 | 116 µs | 20 tokens, against 1,302 for the full outline |
| Vision OCR fast / accurate, full 2560×1600 frame | T0 | 82.7 ms / 368 ms | synthetic frame |
| Vision OCR fast, 800×600 px region | T0 | 26.5 ms | |
| displays / running apps / frontmost / cursor | T0 | 66 µs / 38.5 µs / 1.04 µs / 71 ns | |
| window list (48 windows) | T0 | 1.79 µs (cold 12.7 ms) | consistent with a cache hit in cu-apps (622 µs in the first pass); the cold number is the real enumeration |
| plan a click / ⌘⇧A / 100 ASCII chars (built, not posted) | T0 | 13 ns / 36 ns / 147 ns | `cu-input` + `NullSink` |
| daemon round trip: ping / mock click / 10-click batch | T1 | 6.50 µs / 6.96 µs / 9.58 µs | separate process, Unix socket |
| MCP stdio round trip: ping / mock click | T1 | 7.42 µs / 12.5 µs | separate process, JSON-RPC over pipes |
| C ABI: mock cursor / mock click / JSON action / NULL-handle error | T0 | 6 ns / 19 ns / 159 ns / 141 ns | `cu-ffi` `extern "C"`; Rust trait call on the same mock: 5 ns |
| C ABI: system cursor / window list as JSON | T0 | 70 ns / 12.0 µs | Rust API cursor: 71 ns |
| construct `system_backend()` in a fresh process | cold | 21.3 ms | |
| `cu version` per process: thin / default build | T2 | 3.34 ms / 5.91 ms | spawn, parse, print, exit; no backend |
| `cu windows` per process via a resident daemon: thin / default | T2 | 3.89 ms / 7.15 ms | the thin build links no Apple frameworks |
| `cu --no-daemon windows` / `apps` / `displays` per process | T2 | 39.5 / 40.1 / 40.1 ms | builds the in-process system backend each time |
| settle bookkeeping per act → settle, 2560×1600 frames | T0 | 309 µs | `cu-wait` diffing on a scripted screen: CPU only, no waiting |

**Measured on the same machine in the same session**, the only other tools installed:

| tool | what | tier | p50 |
|---|---|---|---:|
| `screencapture -x -t jpg` | display to a JPEG file, read back | T2 | 107 ms |
| `screencapture -x -t png` | display to a PNG file, read back | T2 | 179 ms |
| `screencapture -R 100,100,400,300 -t png` | region to PNG, read back | T2 | 94.5 ms |
| `osascript -e 'return 0'` | AppleScript runtime start, no Apple Events | T2 | 43.6 ms |
| `/usr/bin/true` | process spawn floor | T2 | 1.19 ms |

`screencapture` is spawn-per-call by design, so it is compared at T2; `cu` at T2 is the
`cu` rows above. cliclick, Peekaboo, cua-driver, pyautogui, mss and Hammerspoon are not
installed here; nothing in this directory states a number for them except as published by
their authors, labelled as such, in the step model's context table.

**Not yet measured:** input → effect latency, input → pixels, the live stale rate under each
wait strategy, and every baseline tool's input commands. These need the live suite.

### Reading the comparisons

- [`compare.md`](results/2026-11-29-mac17-9-macos26.6-full/compare.md) (against the run before,
  same permissions, similar load): 14 improved, 18 regressed, 69 unchanged. The improvements that
  matter are cu-capture's fresh capture (149 → 25 ms), region capture (149 → 24.5 ms), capture +
  encode (150 → 28.9 ms) and the cold first capture (3.2 s → 163 ms). Most regressions are p99
  tails moving by tens of percent at microsecond scale, which is what a shared, compiling
  machine does; the one median that moved a lot is the full Finder AX tree (177 → 475 ms, n=39),
  noted above. `A1/permissions` reads 83 ns where the first pass measured 12 ms: the case is
  labelled "uncached preflight", so cu-apps now appears to answer it from a cache once the
  permission is granted; the label should be checked against cu-apps.
- [`compare-first-pass.md`](results/2026-11-29-mac17-9-macos26.6-full/compare-first-pass.md):
  60 improved, 9 regressed, but the first pass ran at load 25 without permissions, so most of
  that is the machine, not the code. Its `spawn-*` rows (the `cu-bench __once` stand-in) are
  replaced by the `cli-*` rows of the real `cu` binary, hence the "only in" counts.

### Known measurement artefacts

- `X1/ffi-abi-version` reads 0 ns: with fat LTO, linking `cu-ffi` as an rlib lets the compiler
  inline `cu_abi_version()` into a constant. A C, Swift or Go caller going through
  `libcu_ffi.dylib` pays a real call; that path is not measured here.
- In the full run, `X1/trait-call-mock` and `X1/ffi-abi-version` were timed one call per sample
  on the 41.7 ns mach-tick grid, because their warm-up median rounded to 0 ns and the runner
  only batched non-zero medians. That is fixed (cu-bench `9efb005`); the
  [batchfix run](results/2026-11-29-mac17-9-macos26.6-batchfix/REPORT.md) re-measures them:
  trait call 5 ns, C-ABI cursor 6 ns.

## The settle claim: what the simulation shows

The project's central claim is that settling on the screen's actual state beats the fixed sleeps
other stacks use. Until the live suite runs, the evidence is a **simulation**: the real,
unmodified `cu-wait` settle code against fixed sleeps, on a scripted screen with a virtual clock
and log-normally jittered UI response times, 1,000 paired trials per cell
([`settle-sim.md`](results/2026-11-29-mac17-9-macos26.6-full/settle-sim.md); `cu-bench
settle-sim` reproduces it exactly). The fixed waits are the ones the landscape survey found:
150 ms (Ghost OS), 300 ms (Synara), 1 s (cua-driver's poll ceiling), 2 s (Anthropic's reference
demo). These are their published constants, not measurements of those tools. Time is from the
action to an observation in hand. *Stale* means it did not show the final UI.

| UI profile (median response) | `cu-wait` defaults | sleep 150 ms | sleep 300 ms | sleep 1 s | sleep 2 s |
|---|---|---|---|---|---|
| instant | 122 ms, 0% stale | 155 ms, 0% | 305 ms, 0% | 1005 ms, 0% | 2005 ms, 0% |
| 30 ms | 145 ms, 0% | 155 ms, 0% | 305 ms, 0% | 1005 ms, 0% | 2005 ms, 0% |
| 120 ms | 288 ms, 0.7% | 155 ms, **29%** | 305 ms, 0.1% | 1005 ms, 0% | 2005 ms, 0% |
| 400 ms | 255 ms, **96%** | 155 ms, **100%** | 305 ms, **86%** | 1005 ms, 0.2% | 2005 ms, 0% |
| animated (~250 ms transition) | 414 ms, 0% | 155 ms, **100%** | 305 ms, **52%** | 1005 ms, 0% | 2005 ms, 0% |
| no visible effect | 255 ms, 0% | 155 ms, 0% | 305 ms, 0% | 1005 ms, 0% | 2005 ms, 0% |
| 120 ms + perpetual spinner | 527 ms, 0% | 155 ms, 28% | 305 ms, 0% | 1005 ms, 0% | 2005 ms, 0% |

What this supports, and what it does not:

- Against the 1 s and 2 s waits, settling returns sooner on every profile: 1.9× (spinner) to
  8× (instant) sooner than 1 s, and 3.8× to 16× sooner than 2 s, at the same ~0% stale rate.
  The exception is the 400 ms profile, where only the 1 s+ waits are reliably correct (see the
  bullet on the defaults below).
- Against 300 ms, settling is faster only for quick responses (instant, 30 ms). At 120 ms it is
  equivalent, and it is far more correct for animations (0% vs 52% stale).
- Against 150 ms, settling is slower whenever the UI is quick. 150 ms is simply wrong 29–100% of
  the time for anything slower than ~120 ms.
- **The shipped defaults have a weakness the simulation exposes:** `after_action()`'s 250 ms
  reaction window concludes "nothing happened" before a 400 ms response arrives, so it is 96%
  stale there, as bad as a 300 ms sleep. A 1 s reaction window fixes that (0.2% stale, 564 ms)
  at the cost of 1 s on actions that truly do nothing. Two more costs: a perpetual spinner holds
  the settle ~400 ms until it is classified as noise, and polling back-off detects late changes
  up to one 64 ms poll interval late. These are findings for `cu-wait`, not fixed here.
- In the step model, with an assumed ~3.4–4 s model turn, the difference between settling and a
  300 ms sleep is about 1% of a step on the 120 ms profile. A 2 s sleep is 33–37% of every step,
  and 64% of a three-action batched turn. Stale observations dominate where they occur: the
  400 ms profile nearly doubles the cost per action under the default settle or a 300 ms sleep.

The live `S2` scenarios run every one of these strategies against the fixture app, and they are
what can confirm or refute this table.

## The step model

[`model.md`](results/2026-11-29-mac17-9-macos26.6-full/model.md) (`cu-bench model --results
DIR`) estimates wall time per agent step for screenshot-only, AX-text, AX-diff and batched
AX-diff loops. It uses measured primitives where this run has them: capture, AX read, encode,
MCP transport and the Observer delta. Where it does not, the input is marked **ASSUMED** with its
basis (event posting, 0.1 ms). It adds the settle simulation's waits and stated model-latency
assumptions (1.5 s fixed + observation tokens at 5,000 tokens/s + 150 output tokens at 80
tokens/s), all printed and overridable. Screenshot tokens use Anthropic's published
`width × height / 750` estimate, labelled as not measured by us. Other stacks appear only in a
separate context table, with their published numbers, sources and conditions (Synara's
vendor-measured 659 ms click on an M4 Pro VM, Peekaboo's changelog, Anthropic's 2.0 s constant,
cua-speedrun's OSWorld click), each labelled *not measured by us* and explicitly not compared
with our rows.

Headline from it (assumptions as above, 120 ms UI profile): an AX-diff step with `cu-wait`
settling is about 3.7 s, of which 8% is tooling. The same step with a 2 s sleep is 5.4 s, 37%
tooling. Batching three actions per turn brings the cost per action to 1.4 s.

## Running

```sh
export CARGO_TARGET_DIR=target/cu-bench
cargo build -p cu-bench --release
cargo build -p cu-cli --release                                                          # cu, default build
cargo build -p cu-cli --release --no-default-features --target-dir target/cu-bench/thin  # cu, thin build
B=target/cu-bench/release/cu-bench
$B run --wait-for-load 4 --out docs/benchmarks/results/<date>-<machine>   # safe: no input, no prompts
$B run --quick                                       # smoke run (10% of the samples)
$B report docs/benchmarks/results/<dir>              # regenerate REPORT.md / report.html
$B compare <base-dir> <new-dir> --out <new-dir>/compare.md   # exits 1 on a regression (CI)
$B settle-sim [--trials N --capture-ms MS --jitter SIGMA]    # the simulation alone
$B model --results <dir> [--model-base-ms … --profile 400ms] # the step model alone
$B pack <dir> --remove-raw                           # turn a full samples/ into samples.jsonl.gz
```

`run` covers, at every tier it can: display list, frontmost app, running apps, window list,
cursor, permission checks, Vision OCR, downscale and encode at the sizes providers want
(2560×1600 and 5K), observation build / render / delta with token estimates, selectors and hit
testing on a 10k-node tree, input event construction (planned, never posted), the C ABI, daemon
and MCP round trips, the `cu` binary per call (default and thin builds, in-process, through a
read-only daemon child, and against the mock), cold starts, `cu-wait` settle CPU, and the
installed baseline tools that need no new permission. With Screen Recording it adds display /
window / region capture and capture + encode; with Accessibility, AX snapshots of the apps named
with `--ax-app` (they must already be running), `element_at`, `focused_element` and a live
observation. It also writes the settle simulation and the step model next to the results.

The live suite (`cu-bench live --live`, `CU_LIVE_TESTS=1`) sends real input to the fixture app
behind a three-lock interlock; see [`RUNBOOK.md`](RUNBOOK.md) §4 for how to run it safely.

## Methodology

- **Clock:** `CLOCK_UPTIME_RAW` (= `mach_absolute_time`, 41.7 ns ticks on Apple silicon), the
  clock the fixture journals with.
- **Warm-up:** the first `max(5, 1%)` samples of each warm case are recorded, flagged and
  excluded from summaries. Cold cases have no warm-up.
- **Batching:** side-effect-free operations under 2 µs are timed in batches (`"iters"` > 1),
  including those below one clock tick; their percentiles are of batch means.
- **Interleaving:** 20 rounds, each visiting every case in a freshly shuffled, seeded order.
- **Budgets:** each case stops at its target sample count or after 20 s; `n` is in every table.
- **Statistics:** p50 / p90 / p99 / p99.9 / min / max / mean / sd; 95% bootstrap CIs on p50 and
  p99; p99 marked *indicative* below 1,000 samples; Wilson intervals on stale rates in the
  simulation. `compare` flags a regression only if the median slowed by more than 10% **and**
  the bootstrap CI of the ratio of medians excludes 1 **and** the change exceeds 500 ns, or the
  p99 rose by more than 25% with ≥ 1,000 samples a side, or the ok rate fell / stale rate rose by
  more than one point.
- **Load:** `--wait-for-load L` waits (bounded) for a quiet moment; every run records the load
  before, during (every 5 s) and after.
- **Tokens** are `cu-observe`'s heuristic estimate, a labelled proxy, not a provider tokenizer.
- **Raw data:** summaries are computed from every sample; the committed `samples.jsonl.gz` holds a
  seeded uniform subsample of at most 1,000 samples per case (plus failures), about 0.4 MB per
  run. Full output (`--raw`, tens of MB) goes to `samples/`, which `.gitignore` keeps out of git.
  The first pass's full raw samples are in git history at `2a7c826`.
- **Fairness:** baselines get their own warm-up, write to a temp directory and are timed until
  their output is read back into memory; command lines are printed verbatim in each report. No
  comparative claim is made against a tool not measured on the same machine in the same session,
  except as a cited, labelled published number.

Deviations from the spec, on purpose: cold samples are spaced 200 ms apart, not 1 s
(`--cold-gap-ms 1000` restores it). The spec asks for three sessions on different days after a
fresh boot; these runs are all one day, one boot.
