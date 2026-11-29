# Benchmark runbook

The exact, ordered commands for the owner of a Mac to produce publishable `cu-bench` results:
permissions, the permission-gated read-only suite, the live suite against the fixture app,
baseline tools, and publishing. Durations are what to expect on an Apple-silicon laptop; they
were estimated from the runs in `results/`, not timed end to end.

Everything runs from the repository root. Set this once per terminal:

```sh
export CARGO_TARGET_DIR=target/cu-bench
alias cub='target/cu-bench/release/cu-bench'
# after step 0: the machine slug used in result directory names (model + macOS, no host name)
SLUG=$(cub env | python3 -c 'import json,sys; print(json.load(sys.stdin)["machine_slug"])')
```

## 0. Build (5–10 min the first time, seconds afterwards)

```sh
cargo build -p cu-bench --release                                          # the harness
cargo build -p cu-cli --release                                            # cu, default build → target/cu-bench/release/cu
cargo build -p cu-cli --release --no-default-features --target-dir target/cu-bench/thin   # cu, thin build
cub list        # shows which cu binaries and baseline tools were found, and what blocks each
```

`cu-bench run` finds both `cu` binaries at those paths by itself (or pass `--cu PATH` /
`--cu-thin PATH`). Missing ones are reported as skipped cases, with the build command.

## 1. Before every measured run (2 min)

Quiet the machine: plug in to AC power, turn Low Power Mode off, quit compilers, browsers,
video calls and indexing-heavy apps, and let it sit for a minute. Then check:

```sh
uptime          # the 1-minute load average should be well under half the logical CPU count
pmset -g batt | head -1; pmset -g therm
```

`cu-bench run --wait-for-load 4` waits (at most 15 min, `--wait-max-secs` to change) for the
1-minute load to drop to 4 before starting, and records what it waited for. Every run also
records the load before, during (sampled every 5 s) and after in `env.json` and the report
header. The spec (`docs/research/benchmarks.md` §8.2) asks for three sessions on different
days, each after a fresh boot; compare them with `cub compare` (step 6).

## 2. Grant permissions and verify them (5 min)

`cu-bench` never asks for permissions and never triggers a prompt; you grant them by hand to the
terminal app that runs it (Terminal, iTerm, Ghostty, …):

1. System Settings ▸ Privacy & Security ▸ **Screen & System Audio Recording** → add / enable your terminal.
2. System Settings ▸ Privacy & Security ▸ **Accessibility** → add / enable your terminal.
3. Quit the terminal completely (⌘Q) and reopen it. Permissions apply to new processes only.

Verify (read-only, no prompt):

```sh
cub env | grep -A4 '"permissions"'     # expect screen_recording, accessibility, post_events: true
target/cu-bench/release/cu permissions # the same from the cu CLI
```

## 3. Permission-gated read-only suite (10–15 min)

Adds what the unprivileged run could not measure: cached and fresh display / window / region
capture, capture + encode, AX tree snapshots (full / visible / 200 nodes), `element_at`,
`focused_element`, a live observation, and the `screencapture` / Peekaboo / mss baselines if
installed. It sends **no input** and launches nothing; AX snapshots need the named apps already
running with a window open:

```sh
open -a Finder ~        # a Finder window for --ax-app Finder (cu-bench never launches apps)
cub run --wait-for-load 4 --ax-app Finder \
    --out docs/benchmarks/results/$(date +%F)-$SLUG-permissions
```

Add `--ax-app Safari` etc. for more apps (each must be running). Add `--raw` to also keep every
sample in `samples/` (git-ignored; tens of MB). The run writes `REPORT.md`, `report.html`,
`summary.json`, `env.json`, the packed `samples.jsonl.gz`, and the settle simulation and step
model (`settle-sim.md`, `model.md`); with Screen Recording and Accessibility the model picks up
the measured capture and AX costs in place of its assumptions.

## 4. Live suite: real input against the fixture app (15–20 min)

**Sends real mouse and keyboard input.** Run it on a Mac (or macOS VM) that nobody is using:
the harness clicks and types into the fixture window for several minutes. Three locks guard it
(the `--live` flag, `CU_LIVE_TESTS=1`, and an interlock that aborts the run if the fixture is
not frontmost or a target is outside its window), but a person using the machine would still be
interrupted.

```sh
testapp/build.sh                                   # 1–2 min: builds testapp/build/CUTestApp.app
open -n testapp/build/CUTestApp.app --args --activate --window-mode normal
# Give the CUTestApp window focus, keep it uncovered, then within 5 s of starting:
CU_LIVE_TESTS=1 cub live --live --start-delay 5 \
    --out docs/benchmarks/results/$(date +%F)-$SLUG-live
```

Do not touch the mouse or keyboard until it prints `wrote …`. If you switch apps or move a
window over the fixture, the interlock aborts the run (the report says so); just start again.
What it measures: click / keystroke / `AXPress` → app received (`I3`, `I8`, `A6`); click →
first fresh capture showing the change, with inject / deliver / render / observe legs (`C7`);
act → observation **with the stale rate** under every wait strategy (`S2`: immediate, `cu-wait`
AX probe, `cu-wait` pixel settle, fixed 150 ms / 300 ms / 1 s / 2 s sleeps — the live
counterpart of the settle simulation); a verified 10-step script (`S8`); and the installed
baseline tools' click commands. `--samples 50` makes a quicker pass.

Quit the fixture afterwards (⌘Q in CUTestApp).

## 5. Baseline tools, for a fair comparison (15–30 min to install)

`cu-bench` never installs anything; it detects tools on `PATH` and skips what is missing, with
the reason. Install the ones you want compared, then re-run steps 3 and 4 **in the same session**
(results are only comparable on the same machine, same boot, same load):

| tool | install | then |
|---|---|---|
| cliclick | `brew install cliclick` | read-only `cliclick p` in step 3; clicks in step 4 |
| pyautogui, mss | `/usr/bin/python3 -m pip install --user pyautogui mss` | `python3 -c` per call |
| Peekaboo | `brew install steipete/tap/peekaboo` (check the Peekaboo README for the current tap) | grant it Screen Recording and Accessibility if it asks for its own |
| cua-driver | follow the `trycua/cua` README for the `cua-driver` CLI | confirm `cua-driver call get_desktop_state` works; the tool name comes from the research notes and may have changed |
| Hammerspoon | `brew install --cask hammerspoon`; put `require("hs.ipc")` in `~/.hammerspoon/init.lua`, reload, run `hs.ipc.cliInstall()` in its console | grant Hammerspoon Accessibility / Screen Recording itself |
| `screencapture`, `osascript` | built in | `osascript` System Events cases need Automation consent and are never requested |

```sh
cub list        # each baseline command with "runnable" or the reason it is blocked
```

Fairness rules the harness already applies (§8.7): every tool gets its own warm-up, writes to a
temp directory and is timed until its output is read back into memory; its exact command line is
printed in the report next to its numbers; per-call process spawn is labelled `T2`, resident
IPC `T1`, in-process `T0`, and tables never mix tiers. Re-check each tool's flags in
`crates/cu-bench/src/baselines.rs` against the installed version before publishing.

## 6. Publish results (10 min)

```sh
NEW=docs/benchmarks/results/<the directory written above>
PREV=docs/benchmarks/results/<the previous comparable run>
cub compare "$PREV" "$NEW" --out "$NEW/compare.md"   # exits 1 if anything regressed; read it either way
cub report "$NEW"                                     # regenerates REPORT.md / report.html (links compare.md)
git status --short docs/benchmarks                    # samples/ is git-ignored; samples.jsonl.gz is not
git add "$NEW" && git commit -m "benchmarks: <machine> <date> <what>" -- "$NEW"
```

Then update the results table and headline numbers in [`README.md`](README.md): copy medians
from `REPORT.md`, keep each number's tier and data label, state the load average from the report
header, and never put a competitor's number next to ours unless it was measured in the same
session (or is labelled as published elsewhere, with its source).

To reproduce a published directory's derived files from its data alone:

```sh
cub report "$NEW"
cub model --results "$NEW"          # assumptions printed; override with --model-base-ms etc.
cub settle-sim --trials 1000        # deterministic: the same seed gives the same tables
```

## Troubleshooting

- **Capture rows are skipped** although you granted Screen Recording: the terminal was not
  restarted, or a different terminal app holds the grant. `cub env` shows what this process has.
- **AX rows say "not running"**: start the app named by `--ax-app` with a window open.
- **The live run aborts immediately**: the fixture was not frontmost, or its window was covered
  or minimised; the abort reason is in the report notes.
- **`cu (thin) binary not found`**: build it with the exact command in step 0; the
  `--target-dir` keeps it from overwriting the default build.
