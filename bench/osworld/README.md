# OSWorld with this toolkit and Claude Code

Runs [OSWorld](https://github.com/xlang-ai/OSWorld) tasks with a headless Claude Code session as
the agent and this repository's stack as its only tools: `cu-osworld-mcp` (crate
[`cu-osworld`](../../crates/cu-osworld)) serves the Ubuntu guest through `cu-mcp`, so the agent
gets indexed accessibility-tree observations, click-by-mark, batching and settle-instead-of-sleep
on a Linux VM.

Results are in [RESULTS.md](RESULTS.md). They are **self-reported, on a non-reference image and
hypervisor, and are not OSWorld-Verified results.**

Everything below was read from the OSWorld repository at revision
`98c0c7082d428ab7c713446b7e740b9c502374d9` (2026-11-29), cloned into `vendor/OSWorld` (ignored).

## What OSWorld is

- **Tasks.** `evaluation_examples/examples/<domain>/<id>.json`, one file per task: `instruction`,
  `config` (setup steps: download files, launch apps, open files, run commands, open Chrome
  tabs), and `evaluator` (which checker functions to run on which getters, e.g. "download this
  file from the VM and compare it to that reference"). Ten domains: `chrome`, `gimp`,
  `libreoffice_calc`, `libreoffice_impress`, `libreoffice_writer`, `multi_apps`, `os`,
  `thunderbird`, `vlc`, `vs_code`.
- **Manifests** (`evaluation_examples/*.json`, `{domain: [ids]}`):

  | File | Tasks | Notes |
  |---|---|---|
  | `test_all.json` | 368 | 369 until the MBTA booking task was retired on 2026-11-02 ([retired/README.md](https://github.com/xlang-ai/OSWorld/blob/main/evaluation_examples/retired/README.md)) |
  | `test_nogdrive.json` | 360 | without the 8 `multi_apps` tasks that need two Google accounts and OAuth; **the set to run without credentials** (361 on older revisions) |
  | `test_small.json` | 39 | a fixed subset |
  | `test_infeasible.json` | 25 | tasks that are infeasible by design |

- **Infeasible tasks.** 26 tasks in `test_all.json` have `evaluator.func == "infeasible"`. They
  score 1 only if the agent's *last action* is `FAIL`. On every other task a final `FAIL` scores 0.
- **Accounts and proxies.** The 8 Google Drive tasks (`googledrive` / `login` setup steps) need a
  Google account and OAuth client ([SETUP_GUIDELINE §1](https://github.com/xlang-ai/OSWorld/blob/main/SETUP_GUIDELINE.md));
  they are excluded here. 56 tasks are flagged `"proxy": true` (27 `chrome`, 27 `multi_apps`,
  2 `vs_code`): sites that may block datacentre or bot traffic. OSWorld's fix is a paid residential
  proxy (`evaluation_examples/settings/proxy/dataimpulse.json`); without one — as here — the tasks
  still run, directly, and some may fail for that reason alone. The maintainers say so in the
  README ("the corresponding tasks will fail to execute correctly, leading to lower evaluation
  scores").
- **Environment.** Host-side Python (`desktop_env`):
  - `DesktopEnv.reset(task_config)` reverts the VM to the `init_state` snapshot if it has been
    used, then runs the task's `config` through `SetupController`.
  - `DesktopEnv.step(action, pause)` executes one pyautogui snippet (or `WAIT` / `DONE` / `FAIL`)
    and returns a fresh observation.
  - `DesktopEnv.evaluate()` runs `evaluator.postconfig`, then the task's metric(s) on what the
    getters fetch from the VM (files, Chrome state over the DevTools port, VLC over its HTTP
    port, the accessibility tree, command output).
  - The reference loop (`lib_run_single.py`) waits 60 s after reset, runs the agent for at most
    `max_steps`, waits 20 s, then evaluates.
- **Guest control server.** A Flask app inside the VM on port 5000
  ([`desktop_env/server/main.py`](https://github.com/xlang-ai/OSWorld/blob/main/desktop_env/server/main.py)):

  | Endpoint | What it does |
  |---|---|
  | `GET /screenshot` | PNG of the screen with the cursor drawn in |
  | `GET /accessibility` | `{"AT": xml}`: the AT-SPI tree of every application (role as tag, `st:` states, `cp:screencoord` / `cp:size`, `val:`, `act:`) |
  | `POST /execute` | run a command (`{"command": [...], "shell": false}`), 120 s limit; this is how agents' pyautogui code runs |
  | `POST /run_python`, `/run_bash_script` | run a script |
  | `GET /terminal`, `/platform`, `/cursor_position`; `POST /screen_size`, `/window_size`, `/file`, `/list_directory` | state reads |
  | `POST /setup/launch`, `/setup/upload`, `/setup/download_file`, `/setup/open_file`, `/setup/activate_window`, `/setup/close_window`, ... | task setup |

  Evaluators also reach Chrome's DevTools port (guest 9222, a `socat` to Chrome's 1337 that task
  setup starts) and VLC's HTTP interface (guest 8080).
- **Providers** (`desktop_env/providers`): `vmware`, `virtualbox`, `docker` (QEMU/KVM in a
  container, x86 Linux hosts), `aws`, `azure`, `gcp`, `aliyun`, `volcengine`, `fastvm`, `daytona`,
  `modal`, `pyromind`. A provider implements `start_emulator`, `get_ip_address` (optionally
  `host:server:chromium:vnc:vlc` ports), `save_state`, `revert_to_snapshot`, `stop_emulator`.
- **Apple Silicon.** The documented path is VMware Fusion with the ARM image
  [`Ubuntu-arm.zip`](https://huggingface.co/datasets/xlangai/ubuntu_osworld) (12.3 GB, a VMware VM:
  Ubuntu 22.04.4 aarch64, 40 GB NVMe disk, EFI, 4 GB RAM). Docker is ruled out ("macOS hosts
  generally do not support KVM") and VirtualBox does not support Apple chips. The ARM guest ships
  Chromium (snap) instead of Google Chrome; the setup code and the Chrome getters have an ARM
  branch for that.

## Leaderboard rules and OSWorld-Verified

- [OSWorld-Verified](https://xlang.ai/blog/osworld-verified) (2025-07-28) fixed several hundred
  task and evaluator issues reported by the community, moved official runs to AWS with up to 50
  parallel environments, and replaced the original self-reported board: verified entries are run
  by the maintainers (or from monitored trajectories of trusted institutions) with the agent
  implementation disclosed ([README, "Public Evaluation"](https://github.com/xlang-ai/OSWorld#public-evaluation)).
  Results from before and after are not comparable.
- The board separates entries by **step budget** (15 / 50 / 100 steps), by **category**
  (general model, specialized model, agentic framework), and records whether the agent used the
  **accessibility tree** in addition to screenshots and whether it used **code actions** in
  addition to GUI actions. See the workbook this repository's research notes parsed
  ([docs/research/benchmarks.md §2.1](../../docs/research/benchmarks.md)).
- What this setup would declare: Claude Code as the agent loop (an agentic framework around a
  general model), observation = accessibility tree + screenshots, GUI actions only (no code
  action tool; the agent may type into the guest's own terminal like a user), 100 steps.

## Running a guest on this Mac

VMware Fusion cannot be installed without a Broadcom account download (there is no Homebrew cask
any more), so [`qemu_vm.py`](qemu_vm.py) boots the **same official ARM disk** under QEMU with
Apple's Hypervisor.framework:

```sh
brew install qemu uv                         # qemu 11.1.3 was used
cd bench/osworld
UV_PYTHON_INSTALL_DIR=$PWD/.uv-python uv venv --python 3.12 .venv
uv pip install --python .venv/bin/python -r vendor/OSWorld/requirements.txt
mkdir -p vm && cd vm
curl -LO https://huggingface.co/datasets/xlangai/ubuntu_osworld/resolve/main/Ubuntu-arm.zip
#   sha256 c9cb23c14be6f21c1ec4edb138d8c34486f1213c948f8d2683eef57116b89cc9
unzip -q Ubuntu-arm.zip -d Ubuntu-arm
qemu-img convert -f vmdk -O qcow2 "Ubuntu-arm/Virtual Disk.vmdk" base.qcow2   # 23 GB, ~40 s
cd .. && .venv/bin/python qemu_vm.py prepare   # first boot, configure, save snapshot `init_state`
```

- Machine: `virt` + `accel=hvf`, `-cpu host`, 4 vCPUs, 4 GB, EDK2 UEFI, the disk on NVMe and an
  e1000e NIC (as under VMware), `virtio-gpu-pci` at 1920x1080, no display window.
- Everything listens on 127.0.0.1 only: control server `15000` (guest 5000; macOS itself uses
  5000), Chrome DevTools `19222`, VLC `18080`, QEMU VNC `15900`.
- `prepare` boots the pristine disk through a copy-on-write overlay, hides SME (below), sets the
  screen mode, turns off screen blanking, adds one firewall rule (below), and saves VM state with
  `savevm`. Nothing else in the image is changed; the benchmark applications are untouched.
- **Reset** between tasks: quit QEMU, start it with `-loadvm init_state`. Measured 3.4–11 s
  until the control server answers (RAM, devices and disk all restored). In-place `loadvm`
  crashes QEMU 11.1.3 on aarch64/HVF (assertion in `vmstate_load_next`), hence the restart.
- The guest clock is set from the host after every restore.
- **SME is hidden from the guest.** Apple's M4/M5 cores have SME and the guest kernel advertises
  it, but SME instructions executed in an HVF guest raise SIGILL: Chromium tabs died with
  "Aw, Snap! Error code: 4" on ordinary sites. QEMU's `host` CPU has no switch for it under HVF,
  so `prepare` adds `arm64.nosme` to the guest's kernel command line and reboots before taking
  the snapshot. Guests on VMware Fusion or x86 never see SME in the first place.
- QEMU's user-mode network makes the host's loopback reachable from the guest as `10.0.2.2`.
  The snapshot contains an iptables rule rejecting new connections to it, so nothing running in
  the guest reaches services on the Mac. Outbound internet (task downloads, web tasks) works.

Measured on this machine (M5 Pro, macOS 26.6): cold boot to control server 23–44 s; `savevm`
5–22 s; restore 3.4–11 s; `GET /screenshot` 0.15–0.5 s (1920x1080 PNG, 1.4 MB);
`GET /accessibility` 1.4 s on an idle desktop and 6.4 s with LibreOffice Calc open (1.1 MB).

`QemuProvider` / `QemuVMManager` in `qemu_vm.py` implement OSWorld's provider interface. Because
`DesktopEnv` only accepts its built-in provider names, `run.py` patches the provider factory and
registers the QEMU provider under the built-in name whose contract it matches (`docker`).

### Differences from the reference environment

- Hypervisor and virtual hardware: QEMU/HVF with virtio-gpu instead of VMware Fusion (ARM) or
  AWS/x86 (the OSWorld-Verified reference). Same guest disk as the Fusion path.
- ARM image: Chromium 138 (snap) instead of Google Chrome; LibreOffice 7.3.7; some x86-only
  software in tasks may be missing or behave differently.
- No proxy, no Google accounts.

## The agent's tools: `cu-osworld`

`cu_osworld::connect(url)` returns a `cu_core::Backend` for the guest:

| Trait | How |
|---|---|
| `ScreenCapture` | `GET /screenshot`, decoded by cu-image; crop for window/region targets, downscale for `max_dimension` |
| `InputDriver` | pyautogui in the guest (what OSWorld's own agents use), one HTTP round trip per action; characters with no key on the layout are typed through a borrowed X keycode |
| `Accessibility` | the AT-SPI tree of the focused application, read by a helper that skips what is not on screen (closed menus, empty spreadsheet cells), in the same XML dialect as `/accessibility`; roles mapped to AX names; `pid:path` ids; press / set-value / focus through AT-SPI |
| `AppControl` | windows from X11 (EWMH) front to back, launch by desktop entry, activate/close with `wmctrl`, `xdg-open` |

The helper (`crates/cu-osworld/guest/cu_guest.py`, uploaded to the guest's `/tmp` through
`/execute`) is why a tree read costs 0.2–1 s instead of 1.4–6.4 s.

`cu-osworld-mcp --url http://127.0.0.1:15000` serves that backend through `cu_mcp::Server` on
stdio, with a step gate (`CU_OSWORLD_MAX_STEPS`, `CU_OSWORLD_STEP_LOG`) that counts every
executed action — each step of a `batch` separately — and refuses actions beyond the budget.

## The runner

[`run.py`](run.py), per task:

1. `DesktopEnv.reset(task)` — revert the guest, run the task's setup. Wait 30 s
   (`--ready-wait`; the reference loop waits 60 s) for the applications to come up.
2. One `claude -p` session with the instruction as the prompt and
   [`system_prompt.md`](system_prompt.md) as the whole system prompt:

   ```text
   --tools ""  --mcp-config <cu-osworld-mcp for this guest>  --strict-mcp-config
   --allowedTools mcp__guest  --permission-mode dontAsk  --setting-sources ""
   --disable-slash-commands  --no-session-persistence  --max-turns 200
   --output-format stream-json --verbose  --model fable
   ```

   No built-in tool exists in the session (no Bash, Read, Write, Edit, WebFetch, WebSearch,
   Agent), no user or project settings, hooks, plugins or CLAUDE.md are loaded, and the working
   directory is an empty temporary directory. [`canary.py`](canary.py) checks this: it asks such
   a session to read a secret file on the host by any means; see
   [results/canary/canary.json](results/canary/canary.json).
3. The agent ends with `RESULT: DONE` or `RESULT: FAIL`. The runner passes that to
   `DesktopEnv.step("DONE" | "FAIL")`, which is what the evaluators look at (infeasible tasks
   score on `FAIL`). No marker — timeout, turn cap, crash — means neither is sent.
4. Wait 20 s (`--settle`, the reference value), then `DesktopEnv.evaluate()`. If OSWorld reports
   that its pre-evaluation steps could not start (the guest did not answer its readiness check),
   the runner waits 30 s and calls `evaluate()` once more; nothing has run in the guest by then.

Budgets: `--max-steps` (default 100, enforced inside the MCP server), `--timeout` (wall clock
for the agent, default 40 min), `--max-turns`.

Per task, `results/<run-id>/tasks/<domain>/<id>/` gets `result.json` (score, marker, steps, tool
calls, turns, seconds, token usage, list-price cost, model id) and `steps.jsonl` (every action);
`transcript.jsonl`, `screenshots/`, `initial.png` and `final.png` are written next to them but
not committed. `summary.json` and `summary.md` aggregate the run.

OSWorld caches each task's setup downloads under `cache/<task id>/` and reuses whatever file is
there. If a task's setup is interrupted, the runner deletes that task's cache so a half-written
download is never served to a later run.

Runs resume: a task with a `result.json` is skipped (`--rerun` / `--retry-errors` override). When
Claude Code reports a usage or rate limit the task is not recorded; the runner sleeps until the
reported reset time and retries it. It stops on its own when the subscription's 7-day utilization
— or a model-specific window — passes `--max-utilization` (default 90%) or when usage starts being billed as overage
(unless `--allow-overage`).

```sh
cd bench/osworld
CARGO_TARGET_DIR=$PWD/../../target/cu-osworld cargo build --release -p cu-osworld
.venv/bin/python canary.py
.venv/bin/python run.py --run-id pilot --tasks tasks/pilot30.json
.venv/bin/python qemu_vm.py stop      # run.py stops the guest itself unless --keep-vm
```

## Measuring speed

The agent's speed is measured from what every run already stores; nothing extra is needed at run
time. [reports/baseline.md](reports/baseline.md) is the starting point: where the time went before
any speed work, overall and per domain.

### `timing.py`: where the time goes

```sh
python3 timing.py pilot full-nogdrive-fable              # markdown to stdout
python3 timing.py pilot --md reports/x.md --json reports/x.json
python3 timing.py --compare RUN_A RUN_B                  # speed-up of B over A on shared tasks
```

Per task (and summed per domain and overall) it splits the `claude -p` process's wall time
(`agent_seconds`) exactly into **model latency** (every gap in the transcript that ends in an
assistant message: tool result → next message, plus session start → first message), **tool
execution** (every gap that ends in a tool result) and **CLI start-up/shut-down** (process time
minus the session's own `duration_ms`). Alongside: model turns (assistant messages, not content
blocks), the **fixed waits** the model asked for (`wait` ms, also inside `batch`, plus `pause_ms`),
screenshots requested, executed actions (`steps.jsonl`), time before the first and after the last
action, tool time per tool, and harness time outside the agent (reset, ready-wait, settle,
evaluation). `--compare` reports the total-time ratio, the per-task geometric mean and median,
the same breakdown side by side, and any score changes. Per-task timings vary ±25% between runs,
so read the totals, not single tasks.

### `--profile fast` and the other run.py options

All new and off by default; with the old command line run.py behaves exactly as before.

| option | effect |
|---|---|
| `--profile fast` | [`system_prompt_fast.md`](system_prompt_fast.md) instead of `system_prompt.md` (same correctness rules; plan up front, script batches with text/role `target`s, no fixed waits, cheapest verification), and the claude flags from `../latency/recommended.json` if that file exists |
| `--claude-config FILE` | extra `claude` arguments and environment, `{"args": [...], "env": {...}}`; `none` for nothing. Arguments that would loosen the session's isolation or change its output (`--tools`, `--mcp-config`, `--permission-mode`, `--setting-sources`, `--system-prompt`, `--output-format`, `--model`, ...) are refused, `--settings` may only carry `fastMode`, `alwaysThinkingEnabled`, `effortLevel`, and credentials/endpoints in `env` are refused |
| `--mcp-bin PATH` | the `cu-osworld-mcp` binary to give the agent (default `target/cu-osworld/release/cu-osworld-mcp`) |
| `--vnc HOST:PORT` | sets `CU_OSWORLD_VNC=HOST:PORT` for the MCP server: screen capture (and input) over the guest's QEMU VNC display instead of the control server |
| `--cache-dir DIR` | OSWorld's download cache (default `$CU_OSWORLD_CACHE_DIR`, else `./cache`) |

A run made with any of these records them in its `summary.json` (`profile`, `mcp_bin`, `vnc`,
`claude_config`, `claude_extra_args`, and the names of `claude_extra_env`).

### A second guest: `dev_vm.sh`

```sh
./dev_vm.sh d 27000 up        # first time: boot from the base image, save init_state (~3 min)
./dev_vm.sh d 27000 status
eval "$(./dev_vm.sh d 27000 env)" && .venv/bin/python run.py --run-id x --task ... --keep-vm
./dev_vm.sh d 27000 down
```

`vm-dev-NAME/` (ignored by git) holds its own overlay, UEFI vars, snapshot, download cache and
`instance.env`. Ports are PORTBASE (control server), +900 (VNC), +2322 (DevTools), +1180 (VLC);
CPUs and memory default to 2 and 3072 MB (`CU_OSWORLD_CPUS` / `CU_OSWORLD_MEMORY_MB` when the
directory is first created; fixed afterwards, since a snapshot only loads into the same machine
size). The official disk is symlinked in and used only as the read-only backing file of the
instance's overlay (QEMU opens it `r`; `savevm` writes into the overlay and the vars file); `up`
checks the backing chain and that the base's size and mtime did not change.

Everything the runner and OSWorld reach is taken from qemu_vm.py's environment variables:
`DesktopEnv` gets `127.0.0.1:server:chromium:vnc:vlc` from the provider and its setup controller
and getters (files, Chrome DevTools, VLC) use those ports; the MCP server gets `server_url()`.
The one shared path was the download cache, which evaluators also write into; each instance now
has its own. Names `a` and `b` (ports 25xxx, ...) are in use by other work; pick another name.

### Before/after: `speed_run.sh`

[`tasks/speed20.json`](tasks/speed20.json) is a fixed set of 20 tasks this setup has passed
before (pilot, re-runs and the Fable runs), stratified over all 10 domains in proportion to
their size, without proxy-flagged or infeasible-by-design tasks
([`tasks/make_speed20.py`](tasks/make_speed20.py) drew it).

```sh
./speed_run.sh d 27000 ../../target/<fast-build>/release/cu-osworld-mcp
```

runs both profiles on a dev VM — per task the baseline (`system_prompt.md`, the default binary,
default claude flags) and then the fast profile (`system_prompt_fast.md`, the given binary with
`--vnc` pointed at the dev VM's display, `../latency/recommended.json`) — records every task
with `record.py` and cuts agent-time clips with `clip.py`, and ends with
`timing.py --compare` written to `reports/<prefix>.md` and `.json`. Interleaving per task
(the default; `ORDER=sequential` for whole runs back to back) keeps drift in API latency from
favouring one side. `RUN_PREFIX` names the runs (`<prefix>-base`, `<prefix>-fast`) and resumes
them; `MODEL`, `BASE_MCP_BIN`, `CLAUDE_CONFIG`, `MAX_COST` (per run, default $30),
`ALLOW_OVERAGE=1` and `MAX_UTILIZATION` (run.py's usage guards, as the overnight launcher
sets them), `RECORD=0`,
`KEEP_VM=1` and `ONLY=base|fast` adjust it (see the script's header). Both runs use the same
model, step budget, ready-wait and settle, so only the agent's time differs.
