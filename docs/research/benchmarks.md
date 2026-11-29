# Computer-use benchmarks: survey and latency-suite spec

*Researched 2026-11-29. Benchmark scores and leaderboards change monthly; every number carries a link and a date. Re-check before quoting externally.*

**How to read the sources.**

- **Plain link.** The number was read from the primary source: a paper, official repo, dataset card or official leaderboard file.
- **(verified)** marks numbers we re-checked against the primary artifact on 2026-11-29. For example, we parsed the OSWorld-Verified results workbook ourselves.
- **(secondary)** means the number comes from an aggregator or a vendor post rather than from the benchmark maintainers.
- **(vendor-reported)** means a model vendor ran the benchmark on its own harness.
- **(unverified)** means we could not confirm the number. Do not quote it as fact.

---

## 0. The distinction that matters

Most of this document covers **task-success benchmarks**: OSWorld, macOSWorld, MacArena, MacAgentBench, WindowsAgentArena, OSUniverse and AndroidWorld. Each scores a full agent, meaning a model, a harness and a tool layer together, by whether the final OS state is correct. The model's ability to plan and to locate elements on screen dominates those scores. This project is **the tooling layer**: capture, input, accessibility (AX), app control, OCR, and the MCP, daemon and FFI frontends. It is not a model.

So we have to be honest about which scores we can claim.

- **We can win these outright, without a frontier model:**
  - primitive latency
  - per-step harness overhead
  - observation size in bytes and tokens
  - grounding accuracy of AX+OCR fusion against labelled ground truth
  - reliability (actions that land, observations that aren't stale)

  No public benchmark measures these on macOS today. That gap is ours to fill with a reproducible suite (§8).
- **We can move but not own these:** task-success leaderboards. The published evidence says the tool layer matters a lot:
  - MacAgentBench: Claude Opus 4.6 scores 39.2% bare and 73.7% with the OpenClaw harness. [arXiv 2606.22557](https://arxiv.org/abs/2606.22557) (verified)
  - ComponentBench: the observation and action space alone moves the same model by more than 30 points. [arXiv 2608.18307](https://arxiv.org/abs/2608.18307)
  - OSWorld-MCP: MCP tools take o3 from 8.3% to 17.6%. [arXiv 2510.24563](https://arxiv.org/abs/2510.24563)

  Any leaderboard entry is still "model X + our tooling". We should report it that way, publish an ablation against the same model on the benchmark's default tooling, and not present the score as the tooling's own.
- **Latency does not turn into task success automatically.** cua-speedrun (CMU, 2026-09-30) cut environment time per task from 12.68 s to 0.34 s. Total task time still *rose*, from 89.5 s to 99.0 s, because the agent received screenshots before the UI had updated and spent extra steps. [arXiv 2609.40284](https://arxiv.org/html/2609.40284) (verified)
  - The lesson: "nearly instant" must mean **fast and settled**. An observation that returns in 5 ms but shows the screen before the click has registered is a regression.
  - The real win is replacing fixed sleeps with event-driven settle detection. Current harnesses use fixed sleeps: OSWorld waits 2 s after each step, Anthropic's reference tool waits 2 s before each screenshot, and MacArena waits 3 s.

---

## 1. Survey table

Abbreviations used below:

- **SR**: success rate.
- **AX**: accessibility tree.
- **SoM**: Set-of-Mark, i.e. a screenshot with numbered boxes drawn over elements.
- **VZ**: Apple's Virtualization.framework.
- **CC-NC**: Creative Commons non-commercial.

### 1a. Task-success benchmarks

| Benchmark (date) | Platform | Tasks | Environment | Observation → action | Current top (date) | Data license |
|---|---|---|---|---|---|---|
| **OSWorld-Verified** (2025-07-28; board updated 2026-08-07) | Ubuntu (Windows optional, not on the board) | 369; 361 without Google Drive | VMware, VirtualBox, Docker/KVM, AWS; **no macOS guest** | screenshot / AX / SoM → pyautogui or `computer_13` | 90.19%, Intelligence-Indeed Agent, 100 steps, 2026-07-25 (verified) | Apache-2.0 |
| **OSWorld 2.0** (2026-06-26; v2.1 2026-09-16) | Ubuntu plus 31 self-hosted sites | 108 long-horizon | Docker/KVM, AWS | screenshot → tool calls, 500 steps | 44.33% binary, Claude Opus 5, 2026-09-17 (secondary) | Apache-2.0; gated Hugging Face access |
| **OSWorld-MCP** (2025-10-28) | Ubuntu | 250 | OSWorld Docker + 158 MCP tools | GUI + MCP | 49.5%, Agent-S2.5, 50 steps | see repo |
| **macOSWorld** (NeurIPS 2025) | **macOS** | 202 × 5 languages + 29 safety | AWS EC2 Mac (or community VMware port) | screenshot → VNC-style actions; 15 steps, 120 s/step | Claude CUA 37.1% (paper v4, Oct 2025) | CC BY-NC 4.0 (secondary) |
| **MacArena** (2026-06-04) | **macOS** | 421 | UTM on VZ; Apple Silicon | screenshot + optional AX (macapptree) → mouse/keyboard; 15 steps | OpenAI CUA 31.83% (verified) | paper CC BY-NC-SA; tasks taken from macOSWorld are NC |
| **MacAgentBench** (2026-06-21) | **macOS** Tahoe 26 | 676 | Docker-OSX / QEMU (non-Apple host) | screenshot + SSH → pyautogui + shell; 50 steps | 73.7% Pass@1, Claude Opus 4.6 + OpenClaw (verified) | code Apache-2.0 vs MIT (conflict); data CC-BY |
| **MacOSArena** (ScaleCUA, 2025) | **macOS** | 63–70 | Docker-QEMU | screenshot → GUI | 8.6%, UI-TARS-72B-DPO (Sep 2025) | see repo |
| **MMBench-GUI** L3/L4 macOS (CVPR 2026) | **macOS** (among 6 platforms) | 35 + 35 online | not described | screenshot only | L3 11.43% (Jul 2025) | paper CC BY 4.0 |
| **WindowsAgentArena** (ICML 2025) | Windows 11 | 154 ("150+") | Docker + QEMU/KVM, Azure ML | screenshot + UIA/OmniParser SoM → code | Agent S3 56.6% bo3 (unverified) | MIT; Windows Evaluation ISO |
| **WAA-V2** (2025) | Windows 11 | 141 | as WAA | as WAA | PC Agent-E 36.0% (secondary) | — |
| **OSUniverse** (2025-05-06) | Linux desktop (AgentDesk) | 160 | Docker | screenshot only; 5–200 steps by level | OpenAI CUA 47.80% | MIT |
| **AndroidWorld** (context) | Android emulator | 116 | Pixel 6 AVD | screenshot + UI tree → JSON actions | see sheet | Apache-2.0 |
| **Computer Agent Arena** (ICLR 2026) | cloud VMs | crowd tasks | xlang cloud | pairwise human votes | Elo; 12 agents | see repo |

### 1b. Efficiency, latency and cost benchmarks

| Benchmark (date) | What it measures | Key number |
|---|---|---|
| **cua-speedrun** (2026-09-30) | task time split into environment and agent; cost; turns; tokens; Pareto frontiers; per-action infrastructure latency | OSWorld infrastructure: click median 2515 ms, vs 27.6 ms for their Fast I/O (verified) |
| **OSWorld-Human** (2025-06; v2 2026-05) | step and latency efficiency vs human trajectories; the WES metric | LLM calls are 75–94% of latency; building the AX tree takes 3–26 s/step (Linux) |
| **ChronotopeGym** "One Step, Four Clocks" (2026-11-23) | staleness and lateness under live UI timing | planner-grounder agent: 96% (replayed) → 29% (live) |
| **AAPT** (2026-07-30) | correct-but-late failures | contested-window success 0.50 → 0.79 |
| **ComponentBench** (2026-08-18) | effect of observation/action space; time vs a human reference | GPT-5 mini 83.1% with AX vs 48.9% pixel-only |
| **HAL** (ICLR 2026) | cost-controlled evaluation | no desktop GUI benchmark; Online-Mind2Web costs only |
| **Speculative Actions** (ICLR 2026) | latency from speculating on the next action | up to 20% latency reduction |

### 1c. Grounding and screen-parsing benchmarks

Static screenshots; no live AX tree is included.

| Benchmark | macOS share | Size | Top (date) |
|---|---|---|---|
| **ScreenSpot** (2024) | 172 instructions | 1,272 | saturated |
| **ScreenSpot-v2** (2024-10) | as v1 | 1,272 | about 95% (GTA1-32B 95.2, UI-Venus-72B 95.3) |
| **ScreenSpot-Pro** (2025-04) | **511 / 1,581** (our count from the dataset card) | 1,581 | Holo2-235B 70.6 single-step (maintainer-run, secondary); vendor-reported: GPT-6 Astra 92.7, Claude Opus 4.8 82.3 without tools / 87.9 with tools |
| **OSWorld-G** (2025-05) | 0 (Ubuntu) | 564 | UI-Venus-2-27B 79.1 on the refined variant |
| **UI-Vision** (ICML 2025) | unknown split | 5,479 element grounding | Qwen-UI-Agent-27B 70.0 |
| **MMBench-GUI L2** | **345 basic + 346 advanced** | 1,787 × 2 | UI-TARS-72B-DPO 74.25 (paper) |
| **Showdown-clicks** (2025-03) | **557 / 557** | 557 dev | ace-control-medium 77.56%, at **533 ms** |
| **VenusBench-GD** (2025-12) | unknown | 6,166 | UI-Venus-2-27B 80.1 |
| **Screen2AX-Task** (MacPaw, 2025-07) | **all macOS, with AX metadata** | 166 eval images / 5,934 commands | Screen2AX 33.7% vs native AX 16.9% |

---

## 2. Task-success benchmarks in detail

### 2.1 OSWorld and OSWorld-Verified (XLANG Lab, HKU)

**What it measures.** Open-ended tasks on a real desktop OS, scored by execution-based checkers that inspect the final state. There are 134 evaluation functions, combined with AND or OR.

**Tasks.**

- 369 Ubuntu tasks across Chrome, VLC, Thunderbird, VS Code, LibreOffice Calc/Writer/Impress, GIMP and OS utilities. 27.4% span multiple apps and 8.1% are infeasible, so the correct action is `FAIL`.
- 8 tasks need Google Drive (two Google accounts plus OAuth). The officially supported set is therefore `test_nogdrive.json`, with **361 tasks**. [SETUP_GUIDELINE](https://raw.githubusercontent.com/xlang-ai/OSWorld/main/SETUP_GUIDELINE.md)
- There are 43 extra Windows tasks. They need user activation and are not on the board.
- Source: [arXiv 2404.07972](https://arxiv.org/abs/2404.07972)

**Provisioning.**

- Providers: `vmware`, `virtualbox`, `docker` (KVM), `aws`, plus Modal and Daytona. [README](https://github.com/xlang-ai/OSWorld)
- On a Mac host, the README recommends VMware Fusion because macOS hosts lack KVM.
- **There is no macOS guest image.** `os_type` is `Ubuntu` or `Windows`.
- OSWorld-Verified moved official runs to AWS, with up to 50 parallel environments, and shrank the image from 50 GB to 25 GB. [xlang blog, 2025-07-28](https://xlang.ai/blog/osworld-verified)

**Interface a tooling layer must implement.** Source: [`desktop_env.py`](https://github.com/xlang-ai/OSWorld/blob/main/desktop_env/desktop_env.py)

- **The `DesktopEnv` class.**
  - Constructor: `DesktopEnv(provider_name, action_space, os_type, screen_size=(1920,1080), require_a11y_tree, require_terminal, …)`.
  - `reset(task_config)`.
  - `step(action, pause=2)`, which returns `(obs, reward, done, info)`. **There is a fixed 2-second pause after every action.**
  - `evaluate()`.
- **Observation dict:** `screenshot` (PNG bytes), `accessibility_tree` (XML), `terminal`, `instruction`.
- **Action spaces:** `pyautogui` (Python source executed in the VM), `computer_13` (discrete), and vendor variants `claude_computer_use`, `gemini_computer_use` and `autoglm_computer_use`. Special actions are `WAIT`, `FAIL` and `DONE`.
- **The in-VM controller** is a Flask server on port 5000. [`server/main.py`](https://github.com/xlang-ai/OSWorld/blob/main/desktop_env/server/main.py)
  - Endpoints: `/screenshot`, `/accessibility`, `/execute`, `/run_python`, `/run_bash_script`, `/setup/*`, `/file`, `/cursor_position`, `/screen_size`, `/start_recording`, and others.
  - Its accessibility endpoint **already has a macOS branch** using `AXUIElement` via pyobjc. That is the natural shape for a drop-in replacement backed by our daemon.

**Leaderboard.** We parsed the official workbook ourselves: [`osworld_verified_results.xlsx`](https://github.com/os-world/os-world.github.io/blob/main/static/data/osworld_verified_results.xlsx), last commit 2026-08-07, 144 scored rows (verified).

| # | Agent | Category | Steps | Code actions? | AX tree? | Date | SR |
|---|---|---|---|---|---|---|---|
| 1 | Intelligence-Indeed Agent | Agentic framework | 100 | Yes | No | 2026-07-25 | 90.19% (325.59/361) |
| 2 | claude-fable-5 | General model | 100 | No | No | 2026-08-01 | 85.96% |
| 3 | Pointer Agent w/ Opus 4.7 | Agentic framework | 100 | Yes | No | 2026-05-21 | 83.64% |
| 4 | claude-opus-5 | General model | 100 | No | No | 2026-08-01 | 83.39% |
| 5 | Coasty CUA v1 | General model | 100 | Yes | No | 2026-07-01 | 82.81% |
| 6 | Holo3-35B-A3B | Specialized model | 100 | No | No | 2026-04-20 | 82.56% |
| 8 | Muse Spark 1.1 | General model | 100 | No | No | 2026-07-09 | 80.67% |

- **Human baseline:** 72.36%. [arXiv 2404.07972](https://arxiv.org/abs/2404.07972)
- **Vendor-reported scores on vendors' own harnesses, not on the board:** Qwen3.8-Max 86.1%; Claude Mythos 5 / Fable 5 85.0%. [steel.dev, 2026-10-11](https://leaderboard.steel.dev/leaderboards/osworld) (secondary)
- **Observation:** the workbook has columns for "Additional a11y tree used" and "Additional coding-based action". **Only 2 of 144 scored rows use the AX tree**, both `autoglm-os-9b` at about 47%. Every top entry is screenshot-only. Many top frameworks add code or terminal actions. Frontier models now ground well enough on Linux that the AX tree is not what separates them. The macOS picture differs: AX coverage is patchier (§2.10), and Retina scaling and high-resolution professional apps hurt pixel grounding (ScreenSpot-Pro).

**Rules on tools.** None published.

- OSWorld-Verified entries are run by the maintainers, and the agent implementation must be disclosed. [README](https://github.com/xlang-ai/OSWorld)
- Epoch AI found:
  - About 15% of tasks can be solved from the terminal alone, and about 30% more can swap much of their GUI work for code.
  - About 10% have serious errors.
  - About 10% depend on live web data.

  Source: [Epoch, 2025-10-30](https://epoch.ai/blog/osworld)
- Any entry using our tooling should declare its code and AX usage in those columns.

**Where tooling can legitimately help.**

- Faster `step()`: remove the fixed 2 s pause and settle on events instead.
- Element-level actions.
- Shell and AppleScript actions, disclosed.
- Fewer steps through batched actions.

There is no wall-clock limit, so latency affects cost and throughput but not score.

**License and access.** Apache-2.0. VMware Fusion or AWS is needed, plus Google accounts for the 8 Drive tasks.

### 2.2 OSWorld 2.0 (2026-06-26; v2.1 recommended since 2026-09-16)

- **Tasks:** 108 long-horizon tasks in 7 professional domains, using 31 self-hosted websites and a GitLab instance. Humans need a median of about 1.6 h per task, and each task has about 27 checkpoints. [osworld-v2.xlang.ai](https://osworld-v2.xlang.ai/), [repo](https://github.com/xlang-ai/OSWorld-V2), [arXiv 2606.29537](https://arxiv.org/abs/2606.29537)
- **Scoring:**
  - Primary: binary completion within **500 steps**.
  - Secondary: partial credit (the fraction of checkpoints passed).
  - **Efficiency axes:** output tokens, turns, actions and cost.
- **Results:**
  - Paper: Claude Opus 4.8 20.6% binary / 54.8% partial.
  - Board v2.1, 2026-09-17: Claude Opus 5 44.33% binary / 77.67% partial (secondary, via [presenc.ai](https://presenc.ai/research/osworld-computer-use-leaderboard-2026)).
- **Environment:** Ubuntu at 1920×1080, Docker/KVM or an AWS AMI. Apache-2.0, with gated Hugging Face assets.
- **Relevance:** the efficiency axes are the first official leaderboard columns where tooling shows up directly, through fewer turns and actions per task.

### 2.3 OSWorld-MCP (arXiv 2510.24563; ICLR 2026)

- **Setup:** 158 MCP tools (25 deliberate distractors) across 7 apps, served inside the Docker environment. 250 tasks where tools help.
- **Metrics:** accuracy, Tool Invocation Rate (TIR) and Average Completion Steps (ACS).
- **Results:** o3 goes from 8.3% to 17.6% with tools. The top entry is Agent-S2.5 at 49.5% (50 steps). The best TIR is only about 36%.
- **Sources:** [repo](https://github.com/x-plug/osworld-mcp), [arXiv](https://arxiv.org/abs/2510.24563)
- **Relevance:** this is the closest existing measure of MCP tool design, and our MCP frontend could be evaluated on it as a Linux reference. It also shows that tool *descriptions and selection* matter. Models under-use tools, so fewer, sharper tools beat many overlapping ones.

### 2.4 macOSWorld (Show Lab, NUS; NeurIPS 2025)

- **Tasks:** 202 interactive tasks across 30 apps, 28 of them macOS-only. 7 categories. Instructions and the OS UI come in 5 languages (en, zh, ar, ja, ru).
- **Safety subset:** 29 tasks with deceptive pop-ups. Claude CUA was distracted 72.4% of the time.
- **Sources:** [arXiv 2506.04135](https://arxiv.org/abs/2506.04135), [repo](https://github.com/showlab/macosworld), [site](https://macos-world.github.io/)
- **Provisioning:**
  - **AWS EC2 Mac dedicated hosts** at 1024×768. Each task restores from an AMI snapshot, then runs prep scripts. A task takes about 15–20 min, mostly snapshot restore.
  - EC2 Mac hosts have a 24 h minimum allocation. [AWS docs](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ec2-mac-instances.html)
  - A community port runs on VMware Workstation on an x86 Ubuntu host. It cuts restore to under 1 min but cannot run the iMovie tasks. [macosworld_vmware](https://github.com/yangpei-comp/macosworld_vmware) That setup runs macOS on non-Apple hardware, outside Apple's licence.
- **Interface:** screenshots only, with the last 3 kept. Actions follow VNC: mouse down/up/move/drag/click/scroll, keys, typing. Agents reach the guest over **VNC + SSH**. Defaults are `--max-steps 15` and **120 s per step**. There is no AX tree; SoM via OmniParser appeared only as an ablation.
- **Scoring:** AppleScript, JXA or zsh scripts run over SSH after the episode and return pass/fail.
- **Results (paper v4, Oct 2025, average over languages):**

  | Agent | SR |
  |---|---|
  | Claude CUA | 37.1% |
  | OpenAI CUA | 33.8% |
  | Gemini 2.5 Pro | 18.5% |
  | GPT-4o | 5.3% |
  | UI-TARS-7B-DPO | 4.8% |

  There is no maintained leaderboard. Paper v2 was withdrawn over an experiment-result error.
- **Tooling angle:** the per-step limit (120 s) is a real wall-clock budget. Because the interface is VNC and SSH, our layer can sit inside the guest as the agent's action and observation channel, with AX and OCR as extra observations, without touching the scorer.
- **License:** task data CC BY-NC 4.0 (as stated by MacArena; secondary). Non-commercial.

### 2.5 MacArena (MacPaw Research; arXiv 2606.06560, 2026-06-04)

This is the closest thing to a standard macOS benchmark that runs **on Apple hardware within Apple's licence**.

- **Tasks:** 421 (verified): 221 ported from OSWorld, 151 from macOSWorld and 49 new macOS-native tasks.
- **Provisioning:**
  - **UTM on Apple's Virtualization.framework.** UTM has no snapshot revert, so each episode copies the VM image.
  - **At most 2 macOS guests per host** (Apple's SLA).
  - Images are on Hugging Face. The host needs Homebrew, conda and `brew install --cask utm`.
- **Interface:**
  - Observation: screenshot plus an **optional AX tree from [macapptree](https://github.com/MacPaw/macapptree)**.
  - Actions: MOVE_TO, CLICK, RIGHT_CLICK, DOUBLE_CLICK, DRAG_TO, SCROLL, MOUSE_DOWN/UP, TYPING, PRESS, KEY_DOWN/UP, HOTKEY, WAIT, FAIL and DONE.
  - **15 steps**, with `--sleep_after_execution 3.0`.
  - The host↔guest controller API is not documented.
- **Scoring:** OSWorld evaluators for the ported tasks, shell scripts for the macOSWorld tasks, and custom checkers for the native ones.
- **Results (2 runs each):**

  | Model | Overall | macOS-native subset |
  |---|---|---|
  | OpenAI CUA | 31.83% | 36.73% |
  | Qwen3-VL 4B | 24.23% | — |
  | UI-TARS-1.5 7B | 21.14% | — |

  - OpenAI CUA scores 16.74% on the macOS port of OSWorld, against about 26% on Ubuntu, so the same tasks are harder on macOS.
  - No Claude or Gemini runs are reported.
  - [arXiv html](https://arxiv.org/html/2606.06560), [repo](https://github.com/MacPaw/MacArena)
- **License:** paper CC BY-NC-SA 4.0; tasks from macOSWorld are NC; code licence not stated.
- **Tooling angle:**
  - The AX observation is pluggable, so swapping macapptree for our AX+OCR fusion is a clean, disclosed ablation.
  - The fixed 3 s settle sleep sets the per-step latency bar our event-driven settle must beat while staying correct.
  - **This is our best primary macOS task-success target.**

### 2.6 MacAgentBench (SJTU / Shanghai AI Lab; arXiv 2606.22557, 2026-06-21)

- **Tasks:** 676, from 169 seeds × 4 variants, across 25 apps. 59.8% need **both GUI and CLI**.
- **Provisioning:**
  - **Docker-OSX (sickcodes) on QEMU 10**, macOS Tahoe 26, 4 cores and 4 GB per VM. Copy-on-write over a ~52 GB base image gives about 30 s startup, and up to 7 VMs fit per 64 GB host.
  - Image `JetLM/OpenClaw-macOS` on Hugging Face, VNC on `:5901`.
  - Docker-OSX normally runs on Linux/KVM, which is non-Apple hardware.
- **Interface:** full-screen screenshots plus SSH stdout/stderr. Actions are pyautogui-style GUI plus shell commands, mixed freely. **50 steps.**
- **Scoring:** deterministic, from 156 getters (88 shell, 48 AppleScript, 20 Python). Multi-app tasks have about 4.1 checkpoints each. No LLM judge.
- **Results (verified top):**

  | Harness + model | Pass@1 | Pass@4 | Pass^4 |
  |---|---|---|---|
  | OpenClaw + Claude Opus 4.6 | **73.7%** | 85.2% | 58.6% |
  | Agent-S3 + Opus 4.6 | 66.9% | — | — |
  | Bare Opus 4.6 | 39.2% | — | — |

  - The authors credit much of the gain to OpenClaw's skill library.
  - Live board: [jetastra.github.io/MacAgentBench](https://jetastra.github.io/MacAgentBench/)
- **License:** code Apache-2.0 per the paper but MIT per the README badge (conflict); data CC-BY.
- **Tooling angle:** **this is the clearest published evidence that the harness and tool layer roughly doubles macOS success** for the same model. Pass^4 (all 4 runs pass) also measures *reliability*, which flaky input or stale observations directly damage.

### 2.7 MacOSArena (ScaleCUA) and MMBench-GUI online macOS

- **MacOSArena** is the macOS online suite in [ScaleCUA](https://github.com/QiushiSun/ScaleCUA) ([arXiv 2509.15221](https://arxiv.org/html/2509.15221v2)).
  - MacAgentBench describes it as **63 tasks**, Docker-QEMU, about 40 GB per container and about 5 min startup.
  - Scores in the ScaleCUA paper step in increments of 1/70, which suggests it may be MMBench-GUI's 70 macOS online tasks (unverified).
  - Top result: UI-TARS-72B-DPO 8.6% at 15 or 50 steps. The paper says macOS results "remain uniformly low."
- **MMBench-GUI** ([arXiv 2507.19478](https://arxiv.org/html/2507.19478v1), CVPR 2026) has 35 L3 automation tasks and 35 L4 collaboration tasks on macOS, across 9 apps, screenshot-only.
  - L3 top: UI-TARS 11.43%.
  - It defines an efficiency-quality-aware metric (EQA).
  - Provisioning is not described.

### 2.8 Cua-Bench (trycua)

- Evaluates on OSWorld, ScreenSpot, Windows Arena and custom tasks; exports trajectories. [repo](https://github.com/trycua/cua)
- **Vendor-claimed result** (AI Engineer World's Fair 2026; companion article 2026-07-13): replacing the built-in computer tool with **Cua Driver** raised the pass rate on "Cua-Bench basic scaled to 4K" from about 62% to 80%, with 34% fewer tokens. Model and task count not given. [talk page](https://www.ai.engineer/talks/ZSQb5fzRFPw-computer-use-2-0-agents-just-got) (vendor-reported)
- No macOS-specific task set or leaderboard is published.
- Cua Driver is our most direct competitor and a baseline in §8.

### 2.9 WindowsAgentArena and WAA-V2 (context: the Windows analogue)

- **WindowsAgentArena** ([arXiv 2409.08264](https://arxiv.org/abs/2409.08264), [repo](https://github.com/microsoft/WindowsAgentArena)):
  - 154 Windows 11 tasks ("150+" in the paper), built on the OSWorld framework.
  - Docker + QEMU/KVM using the **Windows 11 Enterprise Evaluation ISO** (90-day trial, so no paid licence), about a 30 GB image. Azure ML runs it in parallel, as fast as 20 min per full run.
  - Agents implement `predict()` and `reset()`.
  - Screen parsing via `--som-origin`:
    - `oss`: GroundingDINO + Tesseract
    - `omni`: OmniParser
    - `a11y`: UIA
    - mixed modes
  - At publication: Navi 19.5%, humans 74.5%. Later: Agent S3 56.6% best-of-3 (unverified).
  - The FAQ cites about 35 min on 40 VMs: roughly $8 of VMs plus $100 of GPT-4o.
  - MIT.
- **WAA-V2** (GAIR-NLP, with PC Agent-E): 141 tasks with dependency and infeasibility fixes. PC Agent-E 36.0% (secondary).
- **Relevance:** the `a11y` vs `omni` vs `mixed` SoM switch is the same experiment we want on macOS, AX vs vision vs fusion. WAA reports it as a configuration knob, so a macOS equivalent is a natural ablation.

### 2.10 OSUniverse (Kentauros AI; arXiv 2505.03570)

- **Tasks:** 160 GUI-navigation tasks in 5 difficulty tiers (Paper → Gold) across browser, desktop, terminal, games, GIMP, LibreOffice and multi-app.
- **Environment:** AgentDesk Docker desktops (Linux), driven by the SurfKit runner. Screenshot-only.
- **Step limits:** 5–100 by tier in the paper, 5–200 in the repo defaults.
- **Scoring:** Gemini 2.0 Flash judges results, with 1.64% disagreement against humans.
- **Results:** OpenAI computer-use-preview 47.80%; Claude 3.5 Sonnet CU 28.36%.
- MIT. No updates since 2025. [arXiv](https://arxiv.org/html/2505.03570v1), [repo](https://github.com/agentsea/osuniverse)
- **Relevance:** low. It's Linux, screenshot-only and model-judged.

### 2.11 AndroidWorld (context only)

- 116 parameterised tasks in 20 apps on a Pixel 6 API 33 emulator.
- Observation is a screenshot plus UI elements; actions are JSON. Step budgets are about 2× human time.
- Humans 80.0%. Apache-2.0. The leaderboard is a Google Sheet linked from the repo.
- [repo](https://github.com/google-research/android_world), [arXiv 2405.14573](https://arxiv.org/abs/2405.14573)
- **Relevance:** its M3A reference agent's "a11y-tree leaves + SoM screenshot" observation is the mobile precedent for our fusion design.

### 2.12 Others worth knowing

- **Computer Agent Arena** (ICLR 2026): crowdsourced pairwise votes on cloud VMs, 2,201 votes over 12 agents. Rankings diverge from static benchmarks. No timing metric. [repo](https://github.com/xlang-ai/computer-agent-arena)
- **ScienceBoard** (ICLR 2026): 169 scientific-software tasks on an Ubuntu VMware image. [arXiv 2505.19897](https://arxiv.org/abs/2505.19897)
- **AgentNet / AgentNetBench (OpenCUA)**:
  - AgentNet has 22.6K trajectories, about 5K of them on macOS. Its capture tool records video, input **and AX trees**.
  - AgentNetBench is an offline step-matching benchmark of 100 tasks (39 macOS, 61 Windows).
  - OpenCUA-72B scores 45% on OSWorld-Verified.
  - [arXiv 2508.09123](https://arxiv.org/abs/2508.09123)
  - The trajectories are a possible source of realistic macOS action mixes for our scenario suite.

---

## 3. Efficiency, latency and cost benchmarks

### 3.1 cua-speedrun (CMU; arXiv 2609.40284, 2026-09-30)

The only rigorous published infrastructure-latency benchmark for computer-use agents. It runs on Linux VMs.

- **Metrics:**
  - Mean task time from instruction to termination, excluding setup and scoring, split into environment and agent time.
  - Cost per task, turns and tokens.
  - Pareto frontiers over score, time and cost.
- **Benchmarks covered:** OSWorld-Verified, OSWorld 2.0, CUA-World and MyPCBench.
- **Table 1: per-action latency, median of 20 calls (ms)** (verified):

  | Infrastructure | Click | Escape | Ctrl+U | Type 100 chars |
  |---|---|---|---|---|
  | Gym-Anything | 2758.70 | 2865.00 | 2858.29 | 3521.72 |
  | OSWorld | 2515.41 | 2707.74 | 2708.41 | 2756.47 |
  | Fast I/O (theirs: QEMU D-Bus display) | 27.58 | 2.43 | 2.91 | 14.98 |

  - About 2 s of the baselines is a **fixed post-action sleep**.
  - OSWorld's screenshot request takes 325–523 ms.
  - Fast I/O frame capture takes 0.77–1.03 ms, and command to screenshot takes 13.6–39.1 ms.
- **Key finding:** with GPT-6 Astra (low), Fast I/O cut environment time from 12.68 s to 0.34 s per task, but total time *rose* from 89.5 s to 99.0 s.
  - Screenshots sometimes came back before the UI had updated. In one case the Save As dialog was missing, and the agent asked again 5.8 s later.
  - Separately, limiting the model to one action per response raised time from 127 s to 183 s at an unchanged 91.6% score.
- **Code:** cuaspeedrun.com (licence not stated).
- **For us:** this is the template for a macOS-native equivalent, plus the cautionary result that defines our "settled observation" requirement (§8.3).

### 3.2 OSWorld-Human (arXiv 2506.16042; v2 2026-05-18; MLSys 2026)

- **Latency:** planning and reflection LLM calls account for **75–94%** of task latency, and later steps take up to 3× longer as context grows.
- **AX tree cost:** **building the AX tree took about 3–26 s per step** on Ubuntu via pyatspi, and added thousands of tokens.
- **Steps:** agents take 1.4–2.7× more steps than humans in v1, and 2.7–4.3× in v2.
- **Observation effects:** adding the AX tree *increased* steps in LibreOffice (Writer went from 21 to 50). SoM gave the fewest steps.
- **Metric:** a Weighted Efficiency Score (WES+ / WES−). The best WES+ was 28.2%, against a raw SR of 41.4%.
- Sources: [arXiv](https://arxiv.org/abs/2506.16042), [html v1](https://arxiv.org/html/2506.16042v1)
- **For us:**
  - A 3–26 s AX dump is the incumbent cost on Linux, and a fast, pruned AX snapshot on macOS is a straightforward win.
  - The step increase is a warning: a *bigger* observation can hurt. Token efficiency and pruning are part of the product, not polish.

### 3.3 Timing-aware evaluation (2026)

- **ChronotopeGym, "One Step, Four Clocks"** ([arXiv 2611.31522](https://arxiv.org/html/2611.31522), 2026-11-23):
  - Timestamps each step at four points: the environment changes (E), the observation is available (O), the agent decides (D), the app receives the action (A).
  - Classifies failures as Missed, Stale, Invalidated or Late.
  - A planner-grounder agent drops from 96% (replayed) to 29% (live).
  - **The E→O and D→A legs are exactly the tooling layer's latency.**
- **AAPT** ([arXiv 2607.28399](https://arxiv.org/abs/2607.28399), 2026-07-30): pre-authorised action trees fire when an event arrives. Contested-window success went from 0.50 to 0.79. This argues for event subscriptions in our API, such as AX notifications and frame-change triggers.
- **Speculative Actions** ([arXiv 2510.04371](https://arxiv.org/abs/2510.04371), ICLR 2026): up to 20% latency reduction.
- **UFO²** ([arXiv 2504.14603](https://arxiv.org/html/2504.14603)):
  - LLM inference takes about 10 s per call.
  - Non-LLM overhead is about 10 s per step for the base agent, and full UFO² adds about 1 s, mostly OmniParser.
  - Speculative multi-action cut steps by up to 51.5% on OSWorld-W.
- **ComponentBench** ([arXiv 2608.18307](https://arxiv.org/abs/2608.18307), 2026-08-18): 2,910 component-level tasks. Same model: 83.1% with AX, 48.9% pixel-only. The fastest configuration still took 3.7× the human time.
- **HAL** ([hal.cs.princeton.edu](https://hal.cs.princeton.edu/)): cost-controlled, but no desktop GUI benchmark. Online-Mind2Web costs range from $171 (SeeAct + GPT-5) to $1,577 (Browser-Use + Sonnet 4) for 300 tasks at about 40% SR.

---

## 4. GUI grounding and screen-parsing benchmarks

**Format and constraint.** Almost all grounding benchmarks are *static*: an image, an instruction and a ground-truth box, scored by whether the predicted click lands inside the box. They ship **no live AX tree**. An AX-based system therefore can't be scored on them as released. Only our *pixel* path can, meaning Vision OCR plus any detector, with a selector picking the element. That is the honest scope for OCR-only claims there. Testing AX or fusion grounding needs live re-capture or an AX-labelled dataset (Screen2AX, or our own; see §8.6).

### 4.1 The ScreenSpot family

- **ScreenSpot** (SeeClick, 2024) ([arXiv 2401.10935](https://arxiv.org/abs/2401.10935)):
  - 1,272 instructions across mobile, desktop and web, 172 of them macOS. Apache-2.0.
  - Saturated: OmniParser v1 + GPT-4V already reached 73.0.
- **ScreenSpot-v2** (OS-Atlas, [arXiv 2410.23218](https://arxiv.org/abs/2410.23218)): the same set with 11% re-annotated. About 95% saturated: GTA1-32B 95.2, UI-Venus-72B 95.3.
- **ScreenSpot-Pro** ([arXiv 2504.07981](https://arxiv.org/abs/2504.07981), [dataset](https://huggingface.co/datasets/likaixin/ScreenSpot-Pro)):
  - 1,581 instructions on high-resolution screenshots from 23 professional apps across 3 OSes. 62.6% of targets are text.
  - **macOS: 511 samples**, our sum of the card's per-app table: VS Code, PyCharm, Android Studio, VMware Fusion, DaVinci Resolve, Word, Excel, and 65 "macOS commons" samples.
  - MIT.
  - Leaderboard: [gui-agent.github.io/grounding-leaderboard](https://gui-agent.github.io/grounding-leaderboard/), updated 2026-11-10; the table could not be extracted.
  - **Known numbers:**

    | System | Score | Note |
    |---|---|---|
    | GPT-6 Astra | 92.7 | vendor-reported, no tools ([OpenAI](https://openai.com/index/gpt-6-astra/)) |
    | Claude Opus 4.8 | 82.3 without tools / 87.9 with tools | vendor system card 2026-05-28, read via search snippet (partly verified) |
    | Holo2-235B-A22B | 70.6 single-step / 78.5 with 3-step zoom | [HF blog 2026-02-03](https://huggingface.co/blog/Hcompany/introducing-holo2-235b-a22b) |
    | UI-Venus-2-27B | 74.1 | [arXiv 2609.00028](https://arxiv.org/html/2609.00028v1) |
    | GTA1-32B | 63.6 | — |
    | **OmniParser V2 + GPT-4o** | **39.6** | the parser + LLM reference ([MSR](https://www.microsoft.com/en-us/research/articles/omniparser-v2-turning-any-llm-into-a-computer-use-agent/)) |
    | GPT-4o alone | 0.8 | — |

  - Cropping, zoom and tool use change results a lot, so vendor numbers are not like-for-like.

### 4.2 Other grounding sets

- **OSWorld-G / Jedi** ([arXiv 2505.13227](https://arxiv.org/abs/2505.13227)):
  - 564 Ubuntu samples.
  - Better grounding data alone raised OSWorld success from 23% to 51%.
  - Refined-variant top: UI-Venus-2-27B 79.1.
- **UI-Vision** (ServiceNow, ICML 2025; [arXiv 2503.15661](https://arxiv.org/abs/2503.15661)):
  - 83 desktop apps; 5,479 element-grounding, 311 layout and 3,191 action samples.
  - OS split not stated. MIT.
  - Top: Qwen-UI-Agent-27B 70.0.
- **MMBench-GUI L2** ([arXiv 2507.19478](https://arxiv.org/html/2507.19478v1)): **the largest macOS grounding split** (345 basic + 346 advanced). Deliberately excludes AX and SoM. Top in paper: UI-TARS-72B-DPO 74.25.
- **Showdown-clicks** (General Agents; [HF](https://huggingface.co/datasets/generalagents/showdown-clicks)): **macOS-only**. 557 dev clicks from real human sessions at 1280×800–1680×1050. Click-in-box with bootstrap CIs. MIT. **It also reports latency** (verified):

  | System | Accuracy | Latency |
  |---|---|---|
  | ace-control-medium | 77.56% | 533 ms |
  | Operator | 64.27% | 6,385 ms |
  | Claude 3.7 CU | 53.68% | 9,656 ms |
  | OmniParser V2 + GPT-4o | 51.71% | 12,642 ms |
  | GPT-4o | 5.21% | 2,500 ms |

  - Holo2-30B-A3B reports 77.6 ([HF](https://huggingface.co/Hcompany/Holo2-30B-A3B)).
  - **Accuracy plus latency on macOS makes this the natural public target for "our parser + an LLM" against "OmniParser V2 + GPT-4o".**
- **VenusBench-GD** ([arXiv 2512.16501](https://arxiv.org/abs/2512.16501)): 6,166 pairs, including refusal samples.
- **UI-I2E-Bench**: Web, Windows and Android only.
- **IGG** ([arXiv 2610.32536](https://arxiv.org/html/2610.32536v1), EMNLP 2026): the target must first be revealed by scroll, hover or wait (secondary summary).
- **WinDeskGround** ([arXiv 2605.16402](https://arxiv.org/abs/2605.16402)): multi-window occlusion, Windows.

### 4.3 Screen parsing and AX quality

- **OmniParser v2** ([HF](https://huggingface.co/microsoft/OmniParser-v2.0)):
  - 0.6 s per frame on an A100 and 0.8 s on an RTX 4090.
  - `icon_detect` is AGPL-3.0; the caption model is MIT.
  - This is the incumbent "screen parser" our AX+OCR fusion competes with. We should beat it on latency by orders of magnitude on-device (Vision OCR plus AX), and must show we match or beat it on accuracy.
- **Screen2AX** (MacPaw; [arXiv 2507.16704](https://arxiv.org/abs/2507.16704)):
  - **Only 33% of macOS apps offer full accessibility support.**
  - Datasets: Screen2AX-Tree (1,127 screenshots from 112 apps), Element (44K boxes), Group, and Task (166 evaluation images, 5,934 commands).
  - **Task success:**

    | Method | Success |
    |---|---|
    | Native macOS AX | 16.9% |
    | OmniParser V2 | 28.0% |
    | Screen2AX | 33.7% |

  - Paper licence CC BY-NC-SA.
  - **The closest published analogue to our fusion layer.** Its native-AX baseline is directly comparable to our AX-only mode, and it shows why AX alone is not enough on macOS.

---

## 5. Published infrastructure numbers (macOS primitives)

Published per-primitive numbers for macOS are **scarce and mostly anecdotal**: single-machine notes in GitHub PRs, not controlled benchmarks. No published source measures `SCStream` capture-to-callback latency, `CGEventPost`→delivery latency, batched AX reads, or the cost of enabling Electron AX. **A careful suite from us would be the first public reference.**

### 5.1 Screen capture

| Source (date) | Measurement | Numbers | Setup |
|---|---|---|---|
| [snapr PR #3](https://github.com/CubityFirst/snapr/pull/3) (2026-10-18) | one-shot APIs | `CGWindowListCreateImage` ~16 ms; `CGDisplayCreateImage` ~23 ms; `SCScreenshotManager` ~53 ms | macOS 27, Apple Silicon, 3456×2234; 3×12 captures, 30 runs, ±10 ms noise |
| [xcreenshot PR #124](https://github.com/cberd1509/xcreenshot/pull/124) (2026-11-10) | xcap (CG) vs ScreenCaptureKit (SCK) | CG first 233 / warm 67 ms; SCK first 410 / warm 104 ms | 3600×2338 |
| [t3code PR #120](https://github.com/maschwenk/t3code/pull/120) (2026-11-27) | `screencapture` CLI vs in-process CG + ImageIO PNG | 100–250 ms (two process spawns) → 8–130 ms | macOS 26, heavily loaded host |
| [spectre PR #637](https://github.com/rock3r/spectre/pull/637) (2026-11-06) | new `SCStream` per still vs persistent helper | new stream ~340 ms to PNG (1.2 s to stop); `SCScreenshotManager` ~0.8 s; persistent warm 25–65 ms | macOS 27.2 |
| [OmniParser v2](https://huggingface.co/microsoft/OmniParser-v2.0) | parse (not capture) | 0.6–0.8 s/frame on GPU | A100 / 4090 |

What these suggest:

- One-shot `SCScreenshotManager` was slower than the deprecated CoreGraphics path in every published comparison.
- A **persistent `SCStream`**, keeping the latest frame, is the way to get latency down to milliseconds.
- Spawning a process per screenshot costs 100+ ms.

These are hypotheses for our suite, not facts we can quote.

### 5.2 Accessibility

- **AXTerminator** ([perf page](https://mikkoparkkola.github.io/axterminator/performance), M1 MacBook Pro, macOS 14.2, Criterion, Finder) (verified):

  | Operation | Time |
  |---|---|
  | Single attribute read | 53.6 µs |
  | window→child element access | 378.6 µs |
  | `AXRaise` | 20.4 µs |
  | Background click | ~1 ms (no method stated) |
  | 1,000 elements | ~380 ms (no method stated) |

  Its Appium (~500 ms) and XCUITest (~200 ms) comparisons are self-described estimates.
- **AX threading:** AX requests are served on the target app's main thread, so a busy app means timeouts. The timeout is set with `AXUIElementSetMessagingTimeout`. Single calls of up to 6 s have been reported. [accessibility-dev 2012](https://lists.apple.com/archives/accessibility-dev/2012/Dec/msg00020.html) The commonly cited 6 s default timeout is unverified.
- **Electron and Chromium** build their AX tree lazily. Electron enables it via `AXManualAccessibility`. [Electron docs](https://electronjs.org/docs/tutorial/accessibility) The cost of enabling it is unmeasured publicly.
- **Peekaboo `see`** ([docs](https://raw.githubusercontent.com/openclaw/Peekaboo/main/docs/commands/see.md)):
  - Defaults: depth 12, at most 1,000 elements, at most 250 children, 20 s timeout.
  - The AX cache lasts about 1.5 s; `--fresh` bypasses it.
  - The JSON output includes phase timings.
  - It publishes no official latency numbers. Third-party figures ("45 ms full screen") are unverified.
- **OSWorld on Linux** takes 3–26 s per AX dump (§3.2).

### 5.3 Input

- **No published `CGEventPost` microbenchmark.**
- **cliclick** waits at least 20 ms between events (`-w`, default and minimum 20). [README](https://github.com/BlueM/cliclick)
- **Anthropic's reference tool** ([computer.py](https://github.com/anthropics/anthropic-quickstarts/blob/main/computer-use-demo/computer_use_demo/tools/computer.py)):
  - Types in chunks of 50 characters with `xdotool type --delay 12`.
  - Sleeps 2.0 s before each screenshot.
  - Uses `scrot`/`gnome-screenshot`, then an ImageMagick resize.
- **pyautogui** pauses `PAUSE=0.1` s after every call by default.

### 5.4 OCR (Vision)

| Source | Numbers | Setup |
|---|---|---|
| [ocrmac](https://github.com/straussmaximilian/ocrmac) | accurate 207 ms, fast 131 ms, LiveText 174 ms | M3 Max, 7 runs, via PyObjC |
| [VOCR #51](https://github.com/chigkim/VOCR/issues/51) (2026-10-21) | `.fast` 10–56 ms on 1600×400; `.accurate` timed out on a regression | M1 Max |
| [macshot #439](https://github.com/sw33tLie/macshot/issues/439) (2026-09-30) | first `.accurate` call 26.9 s, then 0.13 s; `.fast` 0.07 s | "macOS 27.0", M4 Pro |

- First-call model load is a real cold-start cost that our suite must report separately.
- No numbers were found for the Swift `RecognizeTextRequest` API (macOS 15+).

### 5.5 Input-to-photon methodology (prior art)

- **Dan Luu, "Computer latency: 1977–2017"** ([danluu.com/input-lag](https://danluu.com/input-lag/)): a 240 fps camera, and 1000 fps for devices under 40 ms, timing from key travel to the screen update.
- **Dan Luu, terminal latency** ([danluu.com/term-latency](https://danluu.com/term-latency/)): keypress to internal screen capture, 10K samples. On macOS 10.12, Terminal.app had a median of 6 ms.
- **Typometer** ([pavelfatin/typometer](https://github.com/pavelfatin/typometer)): synthesises key events and polls a screen pixel via native APIs.
- **Is It Snappy** ([chadaustin.me](https://chadaustin.me/2017/04/announcing-is-it-snappy/)): counts frames in 240 fps phone video.

---

## 6. macOS VM provisioning

| Option | Apple hardware? | Reset | Parallelism | Used by |
|---|---|---|---|---|
| **AWS EC2 Mac** | yes | AMI restore, 10–15 min | 1 instance per dedicated host; 24 h minimum allocation | macOSWorld |
| **UTM on VZ** | yes | copy the image per episode | **2 guests per host** (SLA, enforced by VZ) | MacArena |
| **Lume** ([trycua](https://github.com/trycua/cua)) | yes (VZ) | clone; HTTP API on `:7777` | 2 per host | Cua |
| **Tart** ([cirruslabs/tart](https://github.com/cirruslabs/tart)) | yes (VZ) | `tart clone`, OCI images; Orchard for clusters | 2 per host | CI fleets (now under the OpenAI GitHub org) |
| **Docker-OSX / QEMU** | **no** (Linux/KVM) | copy-on-write, ~30 s | ~7 per 64 GB host | MacAgentBench, MacOSArena |
| **VMware on x86** | **no** | snapshot, <1 min | — | macOSWorld community port |

- **Licence:** Apple's macOS SLA allows up to **2 additional macOS VMs per Apple-branded computer** already running macOS. [SLA](https://www.apple.com/legal/sla/), [Eclectic Light](https://eclecticlight.co/2022/08/04/virtualisation-on-apple-silicon-macs-8-how-apple-limits-vms/) Docker-OSX and VMware-on-x86 setups fall outside that licence. We should run our own evaluations on Apple Silicon with Lume or Tart.
- **Fast reset:** `VZVirtualMachine.saveMachineStateTo(url:)` enables save and restore of memory state. [Apple docs](https://developer.apple.com/documentation/virtualization/vzvirtualmachine/savemachinestateto(url:completionhandler:)) The first macOS version that supports it is unverified.
- **VMs distort latency.** VZ guests use a paravirtualised GPU and display. Report latency **on bare metal and in a guest separately**, and never mix them in a single table.
- **Safety (from AGENTS.md):** any suite that injects input runs only in a VM or on a dedicated machine, behind `CU_LIVE_TESTS=1`, never on a developer's daily Mac.

---

## 7. Where we can win, and where we need a model

### 7.1 Ours to win: tooling metrics, model-free

| Metric | Why it's ours | Public bar to beat | How we prove it |
|---|---|---|---|
| **Primitive latency**: capture, input, AX query, OCR, app ops | Pure systems work; no model involved | No controlled macOS numbers exist. Anecdotal: CG one-shot ~16–67 ms, SCK one-shot 53–800 ms, `screencapture` 100–250 ms, AXTerminator 54 µs per attribute | §8 suite with p50/p99 against named baselines on the same machine |
| **Per-step harness overhead**: action → settled observation | Replaces fixed sleeps (OSWorld 2 s, Anthropic 2 s, MacArena 3 s) with event-driven settle | OSWorld ~2.5 s per click; cua-speedrun Fast I/O 13–39 ms (Linux) | Scenario S8/S9; report latency **and** stale-observation rate |
| **Observation token efficiency** | We choose what to serialise: pruned AX + OCR, deltas, crops | OSWorld-Human: the AX tree adds thousands of tokens; a full screenshot is about 1–1.8K tokens per step on Claude ([docs](https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool.md)), and up to ~11.9K re-encoded on-device ([NeurIPS 2026 workshop](https://neurips.cc/virtual/2026/171317)) | Bytes and tokens per observation on fixed scenes, plus a downstream ablation on a public benchmark |
| **AX+OCR grounding accuracy** (model-free resolver for "click the X button") | Deterministic lookup over our fused element list | Screen2AX-Task: native AX 16.9%, OmniParser 28.0%, Screen2AX 33.7% | Our labelled live-capture set (§8.6); Screen2AX-Task replay where AX can be re-captured |
| **Pixel-path grounding (OCR only) on static sets** | Vision OCR + selector, no model | none for OCR-only | ScreenSpot-Pro macOS 511, Showdown-clicks: report OCR-resolvable coverage and accuracy only, never as a model score |
| **Reliability** | Input that lands, focus handling, stable element IDs | Pass^k on MacAgentBench shows the gap (73.7 Pass@1 vs 58.6 Pass^4) | Fixture-verified action success over ≥10⁴ ops; stale-ID re-resolution rate |
| **Footprint**: CPU, RSS, idle cost | Systems work | Peekaboo cut idle MCP CPU from 0.68 s to 0.02 s per launch (changelog 4.9.1) | Measured in suite |

### 7.2 Movable only when paired with a strong model

These include our tooling as one component. Always report "model + cu" next to "same model + the benchmark's default tooling".

- **MacArena** (macOS, Apple hardware, pluggable AX): our best primary target. Ablation: macapptree vs cu fusion; fixed 3 s sleep vs event-driven settle.
- **MacAgentBench** (macOS, GUI+CLI, Pass^4): the harness gap is already 2×, and our AX, app control and shell exposure fit it directly. Its non-Apple-hardware VM conflicts with Apple's licence, so we would need to port it to a Lume or Tart guest and disclose the port.
- **macOSWorld**: the most cited. A 120 s per-step limit; EC2 Mac cost.
- **OSWorld-Verified / OSWorld 2.0** (Linux): our macOS backend doesn't apply. Our **MCP frontend and observation format** could be evaluated through a Linux backend later, and OSWorld 2.0's efficiency columns would show it. Out of scope until a Linux backend exists.
- **OSWorld-MCP**: tests MCP tool design. Useful once our MCP surface is stable.
- **ScreenSpot-Pro (macOS), Showdown-clicks, MMBench-GUI L2 (macOS)**: here our observations go *to* a grounding model. The fair claim is "model M with cu observations beats model M on raw pixels", and/or "cu + M beats OmniParser V2 + GPT-4o (39.6 / 51.71) at a fraction of the latency".

### 7.3 What not to claim

- Do not present a task-success score as a property of the tooling.
- Do not use undisclosed shell or AppleScript shortcuts on benchmarks that track them (OSWorld's "coding-based action" column).
- Do not compare bare-metal latency with someone else's in-VM numbers.
- Do not report warm-only numbers for a tool whose real usage pattern is one spawn per call, or the reverse.
- Do not trade correctness for speed: an observation returned before the UI settles counts as a failure (§8.3).

---

## 8. Proposed suite: `cu-bench` latency and reliability

This is a spec only. Nothing here has been installed or run.

### 8.1 Principles

1. **Same machine, same session, interleaved.** Every tool is measured on the same host, display configuration and macOS build, in randomised interleaved order (ABAB…) so drift and thermals spread evenly.
2. **Compare tier with tier.** Every measurement is tagged with an invocation tier, and tables never mix tiers:

   | Tier | Meaning | Examples |
   |---|---|---|
   | **T0 in-process** | library call in a warm process | Rust API, Swift, pyobjc, mss |
   | **T1 resident server** | warm IPC round trip to a long-lived process | cu daemon, MCP stdio server, Hammerspoon IPC, cua-driver mcp, Peekaboo MCP |
   | **T2 spawn per call** | fresh process per operation | `screencapture`, `cliclick`, `osascript`, `peekaboo` CLI, `cu` CLI |

3. **Cold and warm are reported separately.**
   - *Cold* is the first call in a fresh process: dylib and framework load, TCC check, `SCShareableContent` fetch, Vision model load.
   - *Warm* is any call after the warm-up.
   - *First after boot* is an optional third column.
4. **Fast only counts if correct.** Every action benchmark verifies its effect through the fixture app (§8.3). Every observation benchmark verifies freshness. A result is rejected if its observation predates the effect.
5. **Full distributions, not means.** Report p50, p90, p99, p99.9, max, mean and standard deviation, with bootstrap 95% CIs on p50 and p99.
6. **Reproducible from one command**, with raw samples committed.

### 8.2 Environment control and recording

Record in every result file:

- Mac model, chip, core counts, RAM
- macOS build
- display list: resolution, backing scale, refresh rate, ProMotion on/off
- power source and Low Power Mode
- `pmset -g therm` thermal state
- load average before and after
- whether Spotlight indexing is active
- a list of running apps
- bare metal vs VM guest (and which hypervisor)
- tool versions and the `cu` git SHA

**Procedure:**

- On AC power, with Low Power Mode off.
- Disable Spotlight indexing and Time Machine on the test volume.
- Close all apps except the fixture and the target app.
- Use one fixed display configuration per run, for example the built-in display at its default scaled mode, plus an optional 4K external run.
- Use a dedicated macOS user, VM or machine (AGENTS.md safety).

**Timing:**

- Clock: `mach_continuous_time` / `std::time::Instant`, converted with `mach_timebase_info`.
- T2 spawns are timed from `posix_spawn` to child exit, plus the time to read the result file into memory.
- T0 microbenchmarks use criterion. Scenario timings use a custom harness that writes raw samples.

### 8.3 The fixture app: ground truth for input→effect→pixel

`cu-fixture` is a small AppKit app shipped with the suite. One window holds:

- a full-bleed "flash" region drawn with Metal (`CAMetalLayer`)
- a grid of N labelled buttons (configurable: 10 / 100 / 1,000 / 10,000 elements)
- 5 text fields
- a scrollable list of 1,000 rows
- a menu bar with nested menus
- a modal "Save As"-style sheet

**Instrumentation.** Each event handler records several timestamps in mach time, which is the same clock the harness uses:

- `NSEvent.timestamp`, the system uptime when the event was created
- handler entry
- state mutation done
- `presentedHandler` on the next `MTLDrawable`: `presentedTime`, when the frame reached the display

The fixture reports `{seq, kind, t_event, t_handler, t_presented}` over a Unix socket. Each mutation changes the flash colour to an encoded sequence number (for example, 24-bit RGB = seq), so a captured frame can be matched to the exact event that caused it.

**Latency legs measured for every action:**

| Leg | Meaning |
|---|---|
| L1 inject | the harness's timestamp just before the API call (`CGEventPost`, `AXUIElementPerformAction`, CLI spawn, RPC send), to the call returning |
| L2 deliver | the call, to the fixture's `t_handler` (the event reached the app) |
| L3 render | `t_handler` to `t_presented` (mostly the fixture, and display cadence) |
| L4 observe | `t_presented` to the first captured frame whose decoded colour equals `seq`. For SCK, use the sample's `SCStreamFrameInfo.displayTime`; for one-shot tools, the time the image becomes available in memory |
| **E2E** | L1 start to L4 end: "action → observably done", the number an agent experiences |

- **Optional glass-truth calibration:** once per machine, run a photodiode on the flash region or a 240/1000 fps camera (Dan Luu / Is It Snappy method) to validate that `t_presented` matches photons.
- **Settle correctness:**
  - For "act-then-observe" APIs, a returned observation is **stale** if its frame or AX snapshot predates `t_presented` of the action's effect.
  - Report the stale rate next to every latency figure.
  - The sheet and menu scenarios deliberately add 0–300 ms of randomised app-side delay before the UI changes. This catches tools that just "return the next frame".

### 8.4 Primitives to time

Each primitive runs at T0 and T1 for `cu` (and T2 via the `cu` CLI), and at whatever tiers each baseline supports.

| ID | Primitive | Variants | Warm n | Cold n |
|---|---|---|---|---|
| C1 | List displays | — | 10,000 | 50 |
| C2 | Full-display capture to an in-memory BGRA frame | persistent stream vs one-shot; 1×/2× scale; 5K external | 2,000 | 50 |
| C3 | Window capture (fixture window) | occluded / unoccluded | 2,000 | 50 |
| C4 | Region capture, 400×300 | — | 2,000 | 50 |
| C5 | Capture + downscale to model target | 1280×800; 1568 px and 2576 px long edge | 1,000 | 30 |
| C6 | Capture + encode + base64, the MCP payload | PNG, JPEG q80, WebP; report bytes | 1,000 | 30 |
| C7 | Frame-change wait: time to detect a fixture mutation | — | 1,000 | — |
| I1 | Cursor position read | — | 10,000 | 50 |
| I2 | Mouse move | — | 5,000 | 50 |
| I3 | Left click at a point, verified in the fixture | — | 2,000 | 50 |
| I4 | Double-click; right-click | — | 1,000 | 30 |
| I5 | Drag along a 20-point path | — | 500 | 30 |
| I6 | Scroll by 10 lines | — | 1,000 | 30 |
| I7 | Key chord, ⌘A | — | 2,000 | 50 |
| I8 | Type text | 100 ASCII; 100 Unicode with emoji and CJK; 1,000 ASCII; check exact text received | 200 | 30 |
| A1 | `is_trusted` | — | 10,000 | 50 |
| A2 | `element_at(point)` | fixture; Finder; Safari; an Electron app | 2,000 | 50 |
| A3 | `focused_element` | — | 2,000 | 50 |
| A4 | Tree snapshot of the frontmost window | fixture at 100 / 1K / 10K elements; Finder; System Settings; Safari page; Xcode; VS Code / Slack (Electron) | 200 | 30 |
| A5 | Re-resolve a stored element ID after a UI change | — | 1,000 | — |
| A6 | `perform_action(AXPress)`, verified | — | 1,000 | 30 |
| A7 | `set_value` on a text field, verified | — | 1,000 | 30 |
| A8 | First-touch cost of enabling the Electron/Chromium AX tree | — | — | 30 |
| P1 | Running apps / frontmost / window list | — | 5,000 | 50 |
| P2 | Activate app, until it is frontmost and its first frame is stable | — | 200 | — |
| P3 | Launch app, until its first AX window exists | warm and cold app cache | 30 | 30 |
| P4 | Open URL in the default browser, until the page title is in AX | — | 30 | — |
| O1 | OCR full display | fast / accurate | 200 | 30, model-load cold reported separately |
| O2 | OCR 400×300 region | fast / accurate | 1,000 | 30 |
| F1 | Fused observation (AX + OCR + optional screenshot), end to end | — | 200 | 30 |
| X1 | No-op round trip per frontend | in-process, FFI, daemon RPC, MCP stdio, CLI | 10,000 | 50 |

For A4, record element count, depth, bytes and time; also report time per element. F1 additionally records element count, bytes, and tokens counted with the provider's token-counting endpoint for the target models, or a stated local tokenizer as a labelled proxy.

### 8.5 End-to-end scenarios (model-free, scripted)

The scenarios replay a fixed action script. **No LLM is involved**, so the result isolates tooling. Each is run 50 times; report total wall time, per-step distribution, stale rate and pass rate.

| ID | Scenario | Shows |
|---|---|---|
| S1 | Produce one model-ready observation of a busy screen (Finder + Safari + fixture) | observation latency and tokens |
| S2 | Find the button labelled "Apply" → press → verify (element-level vs coordinate click after OCR lookup) | element actions vs pixel actions |
| S3 | Fill a 5-field form and submit: `set_value` path vs typed-keystroke path | value-set shortcut and correctness |
| S4 | Menu navigation File ▸ Export… ▸ sheet appears, with randomised app delay | settle detection vs fixed sleeps |
| S5 | Type 1,000 characters into a text view and verify byte-exact | typing throughput and fidelity |
| S6 | Scroll a 1,000-row list until "Row 873" is visible, then click it | scroll + observe loop |
| S7 | Switch between 3 apps, capturing the first *stable* frame each time | app control + settle |
| S8 | Replay a 20-step macOS trajectory (taken from a MacArena or AgentNet task) through the backend API | harness overhead per task (the cua-speedrun "environment time") |
| S9 | S8 driven through each tool's **MCP server** by a scripted MCP client | the per-step overhead an agent actually pays |

For S8 and S9, also report the sum of each benchmark's fixed sleeps over the same trajectory as a reference line: OSWorld 2 s per step, MacArena 3 s, Anthropic reference 2 s per screenshot.

### 8.6 Grounding-accuracy track (model-free)

- **Dataset: `cu-ground`.** Live re-capture on a VM guest of about 30 apps, covering native AppKit, SwiftUI, Catalyst, Electron, Qt, Java and games/canvas apps.
  - Each scene stores the screenshot, the full AX snapshot and our fused element list.
  - Human-labelled instructions with ground-truth boxes, following the ScreenSpot format so external models can run on it too.
- **Metrics:**
  - click-in-box accuracy of a deterministic resolver (label and role matching over the fused list)
  - per-source coverage: AX-only, OCR-only, fused
  - resolver latency
- **External comparisons:**
  - Screen2AX-Task numbers: native AX 16.9%, OmniParser 28.0%, Screen2AX 33.7%.
  - OmniParser V2 run locally on the same scenes, as an accuracy and latency baseline.
- **Static public sets** (ScreenSpot-Pro macOS 511, Showdown-clicks 557): run **OCR-only** coverage and accuracy, clearly labelled. Optionally run "model M + cu observations" vs "model M raw" when a model is in scope.

### 8.7 Baselines and how to invoke them fairly

Pin exact versions in the result file. Disable artificial delays where the tool allows it, and report both the default and the zero-delay configuration. Flags below come from each tool's docs as of 2026-11. Re-check them when building the harness.

| Tool | Tiers | Capture | Input | AX / other | Fairness notes |
|---|---|---|---|---|---|
| **`screencapture`** (built in) | T2 | `screencapture -x -t png out.png`; `-R x,y,w,h` region; `-l <windowid>` window; `-D n` display | — | — | Spawn per call is its only mode. `-x` suppresses the sound. Time until the file is readable. |
| **CoreGraphics / SCK reference** (our own minimal Swift or Rust bench) | T0 | `CGWindowListCreateImage` (deprecated), `SCScreenshotManager.captureImage`, persistent `SCStream` | `CGEventPost` | `AXUIElementCopyAttributeValue` | The "raw OS floor": how close `cu` gets to the bare API |
| **cliclick** | T2 | — | `cliclick -w 20 c:x,y`, `m:x,y`, `dc:`, `t:"text"`, `kp:return`, `kd:cmd t:a ku:cmd` | — | `-w` is 20 ms minimum per event, which is built in. Report as is. Easing `-e 0`. |
| **AppleScript / System Events** | T2 (`osascript`), T1 (a persistent `NSAppleScript` host) | — | `tell application "System Events" to click at {x,y}`, `keystroke "…"`, `key code 0 using command down` | `entire contents of window 1 of process "X"`; `click button "Apply" of window 1 of process "X"`; JXA equivalents | Measure `osascript -e` per call *and* a precompiled script in a resident host |
| **pyautogui** (+ pyobjc) | T0 (warm Python), T2 (`python -c`) | `pyautogui.screenshot()` (shells out to `screencapture` on macOS via pyscreeze) | `pyautogui.click(x,y)`, `moveTo`, `write(text, interval=0)`, `hotkey('command','a')` | — | Set `pyautogui.PAUSE = 0` and `MINIMUM_DURATION = 0` for the zero-delay row; also report defaults (`PAUSE=0.1`) |
| **mss** | T0 | `mss.mss().grab(monitor)` | — | — | Python capture floor via CoreGraphics |
| **macapptree** (MacPaw) | T0 / T2 | — | — | AX tree dump for a bundle ID | MacArena's AX observation, so the most relevant AX baseline |
| **Peekaboo** | T2 (CLI), T1 (`peekaboo mcp`) | `peekaboo image --mode screen --path out.png`; `peekaboo see --no-elements` | `peekaboo click --coords x,y`, `peekaboo type "…"`, `peekaboo hotkey` | `peekaboo see --app X --json` (`--fresh` disables the ~1.5 s AX cache) | Report cached and `--fresh`. Use its JSON phase timings as a cross-check. |
| **Cua Driver** (trycua) | T1 (`cua-driver mcp`), T2 (`cua-driver call …`) | `get_window_state` / `get_desktop_state` | click / type tools | AX-based background actions | Closest competitor. Use its background-action mode and its default mode. |
| **cua computer-server** (legacy) | T1 (HTTP/WebSocket, port 8000) | `screenshot` | `left_click`, `type_text` | `get_accessibility_tree` | Deprecated in favour of `cua-spacesd` / Driver; include only if still installable |
| **Hammerspoon** | T1 (`hs -c` IPC) | `hs.screen.mainScreen():snapshot()` | `hs.eventtap.leftClick`, `hs.eventtap.keyStrokes` | `hs.axuielement` | IPC overhead is part of its real usage. Also time in-Lua loops to isolate it. |
| **AXTerminator** | T0 | — | background click | Rust AX reads | Criterion-to-criterion comparison for A1–A4 |
| **OSWorld macOS server branch** | T1 (Flask HTTP on :5000) | `/screenshot` | `/execute` (pyautogui) | `/accessibility` (pyobjc AX) | Shows what an OSWorld-style harness costs on macOS today |
| **OmniParser V2** | T0 (Python, Metal/CPU) | — | — | parse to element list | Grounding-track baseline only. State the hardware. |

**Fairness rules:**

- Each tool gets its own warm-up.
- Results go to an in-memory buffer or a RAM-backed temporary directory for every tool that writes files.
- Image formats match (PNG vs PNG). If a tool can only write PNG, compare it with `cu`'s PNG row.
- Report each tool's default resolution. Also report a normalised-pixel-count row.
- No tool gets a cache another doesn't, unless the cache is part of its default behaviour. Then report both rows.

### 8.8 Statistics

- **Warm sample counts:** ≥1,000 for primitives under 10 ms; ≥200 for 10–1,000 ms; ≥30 for slower operations. That is enough for a stable p99 with about 1% of samples above it at n ≥ 1,000. Otherwise label p99 "indicative".
- **Cold:** ≥30 fresh processes, with a 1 s idle gap between them.
- Discard the first k = max(5, 1%) warm samples.
- Report outliers rather than trimming them; p99.9 and max are kept.
- 95% CIs come from 10,000 bootstrap resamples.
- **Comparisons:** report a ratio of medians with a CI, and a Mann-Whitney U p-value. Do not claim "faster" when the CI crosses 1.0.
- **Run at least 3 independent sessions** on different days, each on a fresh boot, and report the spread across sessions.

### 8.9 Reporting format

Raw data goes to `docs/research/benchmarks/results/<YYYY-MM-DD>-<machine-slug>/`:

- `env.json`: the environment block from §8.2
- `samples/<bench_id>__<tool>__<tier>__<cold|warm>.jsonl`, one line per sample:

  ```json
  {"bench":"I3","tool":"cu","tier":"T1","mode":"warm","seq":412,"t_ns":{"l1":18250,"l2":402100,"l3":7810000,"l4":1630000,"e2e":9860350},"ok":true,"stale":false,"bytes":null}
  ```

- `summary.json`: per (bench, tool, tier, mode): n, p50, p90, p99, p99.9, max, mean, sd, CI bounds, ok-rate, stale-rate, plus bytes and tokens where relevant
- `REPORT.md`: generated tables, one per bench group, with columns `tool | tier | mode | n | p50 | p90 | p99 | max | ok% | stale%`. Each table has a header naming the machine, macOS build, display and bare-metal or VM, and a footer listing the exact command for each tool.

Headline charts:

- An ECDF per primitive, log-x axis, one line per tool.
- A stacked L1–L4 bar per action.
- Scenario wall time vs the fixed-sleep reference line.

**Publication rule:** a number goes into the README only if it comes from a committed results directory reproducible with `cu-bench run --suite <name>`. Mark every VM-guest number "(VM)".

### 8.10 Pairing runs (model + cu), later

Once the latency suite exists, run **MacArena** with a fixed model under three configurations:

1. Default: screenshot plus macapptree, 3 s sleep.
2. Default observations with cu's event-driven settle.
3. cu fused observations plus element actions.

Report SR, Pass^k, steps, wall time, tokens and cost for each. If the licence allows, repeat on a Lume or Tart port of MacAgentBench. The ablation, not the absolute score, is what the tooling claim rests on.

---

## 9. Open items to re-verify

- **OSWorld 2.0** board values come from a secondary page. Parse the official data the way we did for v1.
- **ScreenSpot-Pro** official leaderboard table; and whether the vendor figures for GPT-6 Astra and Opus 4.8 used tools or zoom.
- **macOSWorld** dataset licence (only stated second-hand as CC BY-NC 4.0); **MacAgentBench** code licence (Apache-2.0 vs MIT).
- **WindowsAgentArena** task count (154 vs "150+"); Agent S3 result.
- **OSUniverse** step limits differ between paper and repo.
- **Unpublished latencies:** Cua Driver, Peekaboo (official), `SCStream` frame delivery, `CGEventPost` delivery. These are for our suite to measure, not to cite.
- **The AX messaging timeout default** (often quoted as 6 s) is unconfirmed.
- **The macOS version** that introduced `VZVirtualMachine.saveMachineStateTo`.
