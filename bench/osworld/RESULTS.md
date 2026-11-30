# OSWorld pilot results

**Self-reported. Not an OSWorld-Verified result.** 30 of the 360 no-Google-Drive tasks, one run
each, on a non-reference guest (the official ARM Ubuntu image under QEMU/HVF on an Apple Silicon
Mac, not the x86 AWS image the verified board uses). The numbers say that the harness works and
roughly where it stands; they do not rank against the leaderboard.

How the environment, tools and runner work: [README.md](README.md).

## Headline

| | |
|---|---|
| Tasks | 30, stratified by domain from `test_nogdrive.json`, seed 20261129 ([tasks/pilot30.json](tasks/pilot30.json), drawn by [tasks/make_pilot.py](tasks/make_pilot.py)) |
| **Success** | **26 / 30 = 86.7%** — Wilson 95% interval **70.3%–94.7%** |
| Model | `claude-opus-5-5`, through Claude Code 2.1.332 headless (`claude -p`), default effort |
| Observation | accessibility tree + screenshots (both on demand, through `cu-osworld-mcp`) |
| Actions | GUI only (mouse, keyboard, AT-SPI press/set-value, launch app, open URL); no code-execution tool |
| Step budget | 100 executed actions per task (a `batch` of N counts N); none reached it (max 67, mean 14.9, median 10) |
| Guest | official `Ubuntu-arm.zip` (Ubuntu 22.04.4 aarch64, Chromium 138, LibreOffice 7.3.7), QEMU 11.1.3 + HVF, 4 vCPU / 4 GB, 1920x1080, SME hidden from the guest |
| Host | Apple M5 Pro, macOS 26.6 |
| OSWorld revision | `98c0c7082d428ab7c713446b7e740b9c502374d9` (2026-11-29); scoring is OSWorld's own `DesktopEnv.evaluate()` |
| Not used | proxy (6 pilot tasks are flagged `proxy`), Google accounts (the 8 Drive tasks are excluded from the manifest) |
| Run | 2026-11-29, [results/pilot](results/pilot) ([summary](results/pilot/summary.md)); 67 minutes of wall time, sequential |

The interval is wide because n = 30: this pilot cannot distinguish an 80% agent from a 92% one.

One task whose evaluation could not start (below) is counted as a failure. Over the 29 tasks
that were scored the rate is 26/29 = 89.7% (73.6%–96.4%).

### Why Opus 5.5 and not Fable

The runner defaults to the `fable` alias (the most capable model the account offers, resolved to
`claude-fable-5-2` on the day). One smoke task ran on it and passed
([results/smoke](results/smoke)). The account's weekly Fable allowance was then nearly used up by
other work, and the runner refuses to start when a rate-limit window is past its guard rather
than push usage into paid overage, so the smoke set and the pilot ran on `claude-opus-5-5`
(`--model opus`). Re-run with `--model fable` when the allowance has reset.

## By domain

| domain | tasks | score | rate |
|---|---|---|---|
| chrome | 4 | 3 | 75% |
| gimp | 2 | 1 | 50% |
| libreoffice_calc | 4 | 4 | 100% |
| libreoffice_impress | 4 | 2 | 50% |
| libreoffice_writer | 2 | 2 | 100% |
| multi_apps | 8 | 8 | 100% |
| os | 2 | 2 | 100% |
| thunderbird | 1 | 1 | 100% |
| vlc | 1 | 1 | 100% |
| vs_code | 2 | 2 | 100% |
| **all** | 30 | 26 | 86.7% |

Infeasible-by-design tasks: 1 in the pilot, answered `FAIL`, scored 1. Tasks flagged `proxy`
(run without one): 5 of 6 passed.

## The four failures

Read from the transcripts ([results/pilot/tasks](results/pilot/tasks); transcripts and
screenshots are kept locally, not committed).

| Task | What happened | Kind | Re-run |
|---|---|---|---|
| `chrome/9f3f70fc` (women's Nike jerseys on the NBA store) | `nba.com` and `store.nba.com` answer "Access Denied" to this machine. The agent tried the open tab, a reload and two direct URLs, then reported `FAIL`. This is one of the tasks OSWorld flags as needing a residential proxy. | environment (no proxy) | not re-run: nothing to fix without a proxy |
| `gimp/06ca5602` (convert to palette-based) | The agent converted the image correctly. The image itself was broken: an earlier run of mine had been interrupted mid-download, and OSWorld's setup cache kept the 32 KB fragment and served it to this task, so GIMP showed and exported a mostly grey picture. | harness (operator error; the runner now deletes a task's cache when its setup is interrupted) | [rerun-prompt-v2](results/rerun-prompt-v2): **1.0** with the intact file ([0.0 again](results/rerun-prompt-v2-truncated-cache) before the fragment was found) |
| `libreoffice_impress/c82632a4` (insert a 1 cm image) | The agent finished and saved. `evaluate()` then raised "Postconfig setup failed": the guest's `/terminal` endpoint, which OSWorld polls before its pre-evaluation steps, did not answer for four minutes. Not reproduced since. | environment / harness (transient; the runner now retries once when evaluation cannot start) | [rerun-eval-error](results/rerun-eval-error): **1.0** |
| `libreoffice_impress/05dd4c1d` (align the first text box on slides 3, 4, 5) | The agent aligned more than the first text box on two slides, and said so. | model | [rerun-prompt-v2](results/rerun-prompt-v2): **0.0** again — on slides 4 and 5 it aligned a whole group of two boxes |

So: one model failure, one environment limit that would need a proxy, and two failures caused
by the harness or its operator, both fixed and passing on re-run. Substituting the two re-runs
gives 28/30 = 93.3% (78.7%–98.2%). That figure is post-hoc — only failures were re-run, which
can only raise it — and is given for orientation, not as the result.

No evaluator or task file was edited. I read evaluator code only to diagnose failures after the
fact; nothing from it went into the prompt.

### What was fixed on the way

Before the pilot proper, a first attempt was stopped after three Chrome tasks
([results/pilot-attempt1-sme](results/pilot-attempt1-sme), 0/3): Chromium tabs were crashing
with "Aw, Snap! Error code: 4". The M5's SME instructions are advertised to the guest but raise
SIGILL under HVF. The guest kernel now boots with `arm64.nosme` (see README); the pilot was then
run from the start on the rebuilt snapshot, and the same three tasks scored 1, 1, 0 (the 0 is the
NBA task above).

Other harness bugs found by driving the guest by hand and by the smoke runs, fixed before the pilot: a launched application's
window did not take focus under GNOME (typing went to the previous window); `Delete` was sent as
Backspace (the toolkit's key names follow macOS); GNOME Shell's labels showed up as disabled text
fields; LibreOffice's zero-height duplicate menu bar put phantom menu items over the toolbar.

After the pilot the system prompt was changed in two general ways (change only the one object a
task names; save in place but never export or overwrite unless asked). The pilot numbers above
are from the earlier prompt (as of git `3424e90`); only the re-runs used the new one.

## Cost per task (pilot, Opus 5.5)

| | mean | median | max |
|---|---|---|---|
| executed actions | 14.9 | 10 | 67 |
| tool calls | 12.4 | 9 | — |
| agent time | 71 s | 47 s | 327 s |
| wall time incl. reset, setup, 30 s start wait, 20 s pre-evaluation wait, evaluation | 130 s | 104 s | — |
| tokens (all kinds) | 240,290 | — | — |
| of which output | 2,060 | — | — |
| list-price cost as reported by Claude Code | $0.22 | — | — |

Totals for the 29 scored tasks: 483,209 cache-write, 6,424,318 cache-read, 638 uncached input
and 60,231 output tokens; $6.36 at list price. A subscription is not billed that amount; it is
the closest measure of usage Claude Code reports. Guest reset took 3–11 s per task.

## All 30 tasks

| domain | task id | score | said | actions | tool calls | agent s | tokens | list $ | note |
|---|---|---|---|---|---|---|---|---|---|
| chrome | `06fe7178-4491-4589-810f-2e2bc9502122` | 1.0 | DONE | 2 | 3 | 12.0 | 31,145 | 0.07 | proxy-flagged |
| chrome | `6c4c23a1-42a4-43cc-9db1-2f86ff3738cc` | 1.0 | DONE | 15 | 9 | 70.7 | 147,455 | 0.18 | proxy-flagged |
| chrome | `9f3f70fc-5afc-4958-a7b7-3bb4fcb01805` | 0.0 | FAIL | 4 | 3 | 28.0 | 40,981 | 0.06 | proxy-flagged |
| chrome | `f79439ad-3ee8-4f99-a518-0eb60e5652b0` | 1.0 | DONE | 13 | 6 | 46.8 | 89,891 | 0.12 | proxy-flagged |
| gimp | `06ca5602-62ca-47f6-ad4f-da151cde54cc` | 0.0 | DONE | 9 | 16 | 52.3 | 257,121 | 0.25 |  |
| gimp | `554785e9-4523-4e7a-b8e1-8016f565f56a` | 1.0 | DONE | 8 | 8 | 35.7 | 131,002 | 0.16 |  |
| libreoffice_calc | `1954cced-e748-45c4-9c26-9855b97fbc5e` | 1.0 | DONE | 22 | 20 | 83.2 | 343,939 | 0.32 |  |
| libreoffice_calc | `347ef137-7eeb-4c80-a3bb-0951f26a8aff` | 1.0 | DONE | 39 | 44 | 281.9 | 1,136,042 | 0.74 |  |
| libreoffice_calc | `4188d3a4-077d-46b7-9c86-23e1a036f6c1` | 1.0 | DONE | 10 | 9 | 43.4 | 160,616 | 0.17 |  |
| libreoffice_calc | `f9584479-3d0d-4c79-affa-9ad7afdd8850` | 1.0 | DONE | 27 | 4 | 34.1 | 63,979 | 0.12 |  |
| libreoffice_impress | `05dd4c1d-c489-4c85-8389-a7836c4f0567` | 0.0 | DONE | 30 | 15 | 80.4 | 265,943 | 0.31 |  |
| libreoffice_impress | `15aece23-a215-4579-91b4-69eec72e18da` | 1.0 | DONE | 10 | 5 | 28.6 | 75,721 | 0.12 |  |
| libreoffice_impress | `3b27600c-3668-4abd-8f84-7bcdebbccbdb` | 1.0 | DONE | 67 | 62 | 327.2 | 1,757,944 | 1.01 |  |
| libreoffice_impress | `c82632a4-56b6-4db4-9dd1-3820ee3388e4` | — | DONE | 16 | 9 | 48.3 | 130,585 | 0.14 | ERROR: evaluation raised RuntimeError: Postconfig setup failed |
| libreoffice_writer | `0e763496-b6bb-4508-a427-fad0b6c3e195` | 1.0 | DONE | 7 | 4 | 19.6 | 50,649 | 0.07 |  |
| libreoffice_writer | `adf5e2c3-64c7-4644-b7b6-d2f0167927e7` | 1.0 | DONE | 48 | 28 | 183.8 | 739,052 | 0.58 |  |
| multi_apps | `20236825-b5df-46e7-89bf-62e1d640a897` | 1.0 | DONE | 3 | 3 | 22.1 | 30,872 | 0.06 |  |
| multi_apps | `26660ad1-6ebb-4f59-8cba-a8432dfe8d38` | 1.0 | DONE | 5 | 11 | 100.6 | 127,469 | 0.15 | proxy-flagged |
| multi_apps | `510f64c8-9bcc-4be1-8d30-638705850618` | 1.0 | DONE | 2 | 2 | 17.7 | 26,097 | 0.03 |  |
| multi_apps | `81c425f5-78f3-4771-afd6-3d2973825947` | 1.0 | DONE | 15 | 11 | 67.1 | 156,226 | 0.19 |  |
| multi_apps | `8e116af7-7db7-4e35-a68b-b0939c066c78` | 1.0 | DONE | 23 | 16 | 101.6 | 341,402 | 0.36 |  |
| multi_apps | `aceb0368-56b8-4073-b70e-3dc9aee184e0` | 1.0 | DONE | 12 | 12 | 81.3 | 219,191 | 0.28 |  |
| multi_apps | `b5062e3e-641c-4e3a-907b-ac864d2e7652` | 1.0 | DONE | 8 | 9 | 60.7 | 119,378 | 0.17 |  |
| multi_apps | `e135df7c-7687-4ac0-a5f0-76b74438b53e` | 1.0 | DONE | 11 | 21 | 76.0 | 105,189 | 0.14 | proxy-flagged |
| os | `13584542-872b-42d8-b299-866967b5c3ef` | 1.0 | DONE | 2 | 3 | 16.8 | 18,969 | 0.05 |  |
| os | `c288e301-e626-4b98-a1ab-159dcb162af5` | 1.0 | FAIL | 2 | 4 | 22.8 | 42,557 | 0.04 | infeasible by design |
| thunderbird | `a10b69e1-6034-4a2b-93e1-571d45194f75` | 1.0 | DONE | 8 | 9 | 33.6 | 111,776 | 0.15 |  |
| vlc | `386dbd0e-0241-4a0a-b6a2-6704fba26b1c` | 1.0 | DONE | 6 | 6 | 33.2 | 88,876 | 0.13 |  |
| vs_code | `6ed0a554-cbee-4b44-84ea-fd6c042f4fe1` | 1.0 | DONE | 20 | 13 | 79.1 | 258,208 | 0.28 |  |
| vs_code | `e2b5e914-ffe1-44d2-8e92-58f8c5d92bb2` | 1.0 | DONE | 3 | 3 | 17.1 | 30,706 | 0.06 |  |

`said` is the agent's final `RESULT:` line; `list $` is Claude Code's list-price figure.

## What a full run would take

The standard set is `test_nogdrive.json`: 360 tasks at this revision.

- **Time.** 130 s per task sequentially on one guest gives about **13 hours** (360 × 130 s);
  multi-app tasks are over-represented among the long ones, so allow 13–16 h. It can be stopped
  and resumed at any task boundary. Two guests in parallel would fit in this Mac's 24 GB but the
  runner does not do that yet.
- **Usage on Opus 5.5.** About 360 × $0.22 ≈ **$80 at list price**, 86 million tokens (97% of
  them cache reads), 0.74 million output tokens.
- **Usage on Fable 5.2.** One task was run on both models: $0.25 on Fable against $0.13 on
  Opus. At that ratio a full Fable run is roughly **$150 at list price**. One data point; treat
  it as ±50%.
- **Subscription impact.** The account's 7-day all-model window, as Claude Code reports it to
  the session (whole percentage points), did not move by more than one point across the smoke
  runs, the pilot and the re-runs together (about 40 Opus task runs, while other sessions were
  also using the account). A full Opus run would therefore be on the order of ten points of one
  week's window — an upper-bound extrapolation from a one-point resolution, not a measurement.
  Fable has its own weekly window, which is what ran out; a full Fable run should start right
  after that window resets.
- The runner stops by itself at 90% of any window (`--max-utilization`) and never continues
  into overage unless told to (`--allow-overage`).

```sh
cd bench/osworld
CARGO_TARGET_DIR=$PWD/../../target/cu-osworld cargo build --release -p cu-osworld
.venv/bin/python canary.py                      # the agent cannot reach the host
.venv/bin/python run.py --run-id full-nogdrive --model opus --timeout 1500 \
    --tasks vendor/OSWorld/evaluation_examples/test_nogdrive.json
# resume after any stop: the same command (finished tasks are skipped;
#   add --retry-errors to redo tasks that errored before evaluation)
python3 report.py results/full-nogdrive         # tables for this file
```

The full run has **not** been started.

## Comparability

- **Not verified.** OSWorld-Verified entries are run by the maintainers on their AWS
  infrastructure. This is one self-run pilot.
- **Different guest.** ARM image, Chromium instead of Chrome, QEMU/HVF virtual hardware with
  software rendering, a kernel flag hiding SME, and one firewall rule. Tasks can behave
  differently from the x86 reference in either direction.
- **No proxy.** 56 of the 360 tasks are flagged as needing one; some of those will fail here for
  that reason alone (one did in the pilot).
- **Shorter waits.** 30 s between setup and the agent (the reference loop waits 60 s); the 20 s
  wait before evaluation is the reference value.
- **Step counting.** Steps here are executed actions, counted inside the tool server; looking
  (tree reads, screenshots) is free. The reference loop counts model turns, each of which may
  carry several pyautogui calls. Neither count reached 100 in any pilot task.
- **Agent category.** Claude Code is an agent loop around a general model, with the
  accessibility tree as an extra observation. On the board that is an "agentic framework" entry
  with "additional a11y tree: yes, additional coding-based action: no" — although nothing stops
  the agent from typing shell commands into the guest's own terminal, which it does.
- **One run per task**, no repeats, so no estimate of run-to-run variance.

### Published numbers, for orientation only — not reproduced here

From the OSWorld-Verified workbook
([`osworld_verified_results.xlsx`](https://github.com/os-world/os-world.github.io/blob/main/static/data/osworld_verified_results.xlsx),
last commit 2026-08-07, as parsed in [docs/research/benchmarks.md §2.1](../../docs/research/benchmarks.md)
on 2026-11-29), 361-task set, 100 steps:

| Entry | Category | Date | Success |
|---|---|---|---|
| Intelligence-Indeed Agent | agentic framework | 2026-07-25 | 90.19% |
| claude-fable-5 | general model, screenshot only | 2026-08-01 | 85.96% |
| claude-opus-5 | general model, screenshot only | 2026-08-01 | 83.39% |
| human baseline ([paper](https://arxiv.org/abs/2404.07972)) | — | 2024-04 | 72.36% |

Those are full-set, maintainer-run results on the reference environment. A 30-task pilot on a
different guest with a ±12-point interval says nothing about where this setup would land among
them.
