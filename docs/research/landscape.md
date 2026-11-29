# Desktop computer-use landscape (macOS emphasis)

Survey date: 2026-11-29. Scope: how existing computer-use stacks capture the screen, inject input,
read the accessibility (AX) tree, present observations to a model, and how fast their primitives
are. The goal is to decide what this project has to build and measure to be the fastest stack on
macOS.

## How to read this

- **Verified in source** means I read the code at the commit listed in [Sources](#sources-and-method).
  Paths are repo-relative.
- **Vendor claim** means the number comes from the project's own README, changelog, blog or post
  and was not reproduced.
- **Third-party** means someone other than the vendor measured or reverse-engineered it.
- Nothing here was benchmarked by me. No latency number in this document is a measurement of this
  project.
- Model and product names are quoted as they appear in the sources.

## Headline findings

1. **The real competitor is `trycua/cua`'s `cua-driver`**: a ~77k-line MIT Rust crate for macOS
   (plus Windows and Linux) that already does ScreenCaptureKit capture, batched AX reads, SkyLight
   per-pid background input, an MCP server, a daemon, a C ABI and UniFFI SDKs. Synara, OpenClaw,
   Open Interpreter and several smaller tools embed it. It is thorough rather than fast: its
   primitives are wrapped in verification waits measured in hundreds of milliseconds.
2. **Nobody publishes microsecond-to-millisecond primitive numbers.** The best public data is
   Synara's measurement of its patched cua-driver (warm AX-only state read p50 219 ms, click with
   observation p50 659 ms) and Peekaboo's changelog (warm window screenshot about 290 ms, screenshot
   plus AX about 759 ms, both through a CLI). A stack that does these in single-digit milliseconds
   would be one to two orders of magnitude ahead, and nobody could currently dispute or confirm it
   because there is no shared primitive benchmark.
3. **Fixed sleeps, not OS APIs, dominate existing latency.** Anthropic's reference tool waits 2.0 s
   before each post-action screenshot; Ghost OS sleeps 150 to 300 ms around most actions; Synara
   adds a fixed 300 ms settle; cua-driver polls for window changes for up to 1,000 ms per action;
   UI-TARS sleeps 100 ms before each click.
4. **The field has moved to AX-first observation with screenshots as fallback**, per-snapshot
   element indices, and background (no focus steal, no real-cursor movement) delivery. OpenAI's
   Codex, cua-driver, Peekaboo, agent-desktop and Aside all work this way. Screenshot-only loops
   (Anthropic's API tool, Gemini, UI-TARS, Agent S3) remain the model-vendor default.
5. **Model round trips are the largest cost per task**, so every serious stack now batches:
   Anthropic's toolset allows several actions per turn, OpenAI's `computer_call` carries an
   `actions` array and OpenAI recommends a code-execution harness, cua-driver has
   `run_steps`/`run_script`. A fast primitive layer has to expose a batch entry point or the
   speed is invisible to users.

## The three names the user asked about

| Name | What it is | Confidence |
| --- | --- | --- |
| **aside** | Aside, a Chromium-based AI browser from Aside Computer Inc. (reported as Y Combinator F25, browser launched about June 2026). Its agent gained "Computer Use" for desktop apps on Mac and Windows: changelog entry 2026-10-23 (Max subscribers), all users 2026-11-07, public launch post 2026-11-06. Closed source. | High that this is the product meant. Internals unknown. |
| **Codex** | OpenAI's Codex desktop app (now inside the ChatGPT desktop app). Its macOS Computer Use plugin launched 2026-04-16 and is built on the Sky app OpenAI acquired; the service binary is `SkyComputerUseService`. AX-first, background, own cursor. Closed source; the open `openai/codex` tree only references the plugin id `computer-use@openai-bundled`. | High. |
| **Synara** | An MIT, local-first Electron desktop workspace for running coding agents (Claude Code, Codex, Cursor and others), started as a clone of T3 Code. Version 0.9.0 added a Computer Use beta on macOS. It is **not its own driver**: it embeds a patched cua-driver (0.28.2 plus "Synara native revision 40"). Its docs contain the most detailed public latency measurements in this survey. | High, verified in source. |

## Comparison table

| Project | Licence | Language | Screen capture | Input injection | AX tree | Observation to model | Surface | Published latency |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **cua-driver** (trycua/cua) | MIT (perception extension AGPL) | Rust | `SCScreenshotManager` per window, 2 s plan cache; private `SLSHWCaptureWindowList` off-Space; `screencapture` CLI fallback; PNG | `SLEventPostToPid` (private) with `CGEventPostToPid` fallback; AX actions preferred; global HID as foreground route | Yes. `AXUIElementCopyMultipleAttributeValues`, depth 25, 2,000 nodes, 2 s messaging timeout | Markdown AX outline with `[N]` indices and `snapshot_id:N` tokens, optional PNG | MCP stdio, daemon, CLI, C ABI, UniFFI Python/TS | None from vendor. Third-party (Synara): see below |
| **Synara** | MIT | TypeScript (Electron) + patched cua-driver | via cua-driver, 1536 px long edge | via cua-driver, plus fixed 300 ms settle | via cua-driver, 1,024 elements, depth 25 | AX text plus screenshot | In-app MCP tools for nine agent providers | Vendor-measured p50: state 219 ms, state+shot 349 to 431 ms, click 659 ms |
| **OpenAI Codex Computer Use** | Proprietary | Swift/ObjC service (third-party recon) | Key-window screenshot (API not public) | Not public; background with own overlay cursor | Yes, primary | Screenshot plus AX tree, per-observation element indices | Bundled MCP service, 10 tools | None from vendor. Third-party: 8 clicks plus AX read in 2.9 s |
| **Aside** | Proprietary | Unknown | Unknown ("screen reads", "snapshots") | Unknown; background across apps on macOS | Appears to use AX (changelog mentions accessibility information) | Unknown | Built into the browser | Vendor claims only: "2.7x faster, 65% fewer tokens vs Codex", "up to 77% faster" next version |
| **Claude computer use (Desktop, Cowork, Claude Code)** | Proprietary | Unknown | Screenshots, downscaled (3456x2234 to about 1372x887) | Accessibility permission; hides other apps, or background on macOS | Not documented | Screenshot | Built-in `computer-use` MCP server | None. Docs call it "the broadest and slowest" tool |
| **Anthropic API tool + reference demo** | MIT (demo) | Python | Demo: `gnome-screenshot`/`scrot` on Linux. Best-practices repo: `pyautogui.screenshot()` on macOS, JPEG | Demo: `xdotool`. Best-practices: `pyautogui` | None | Screenshot only, plus `zoom` | Messages API toolset, 17 member tools | None. Demo hard-codes a 2.0 s screenshot delay |
| **OpenAI API computer tool / sample app** | MIT (sample) | TypeScript, Python | Playwright or PyAutoGUI | Playwright or PyAutoGUI | None in the tool | Screenshot; or model-written code | Responses API; `ComputerToolset` SDK helper | None |
| **Gemini computer use** | Apache-2.0 (reference repo) | Python | Playwright `page.screenshot` in the reference | Playwright | None | Screenshot, coordinates normalised to 0 to 999 | Gemini API; browser, mobile and desktop environments | None |
| **Peekaboo** | MIT | Swift | `SCScreenshotManager` with plan cache; legacy and `screencapture` fallbacks | `CGEvent` to `.cghidEventTap`; background via `SLEventPostToPid` and `postToPid` | Yes, batched reads, 50 ms messaging timeouts on hot probes | Annotated screenshot plus element IDs from a snapshot store | CLI, MCP, bridge daemon, app | Vendor changelog: screenshot about 290 ms, `see` about 759 ms warm |
| **agent-desktop** (Vercel Labs) | Apache-2.0 | Rust | `/usr/sbin/screencapture` subprocess | AX actions first; `CGEvent::post_to_pid` for keys | Yes, batched, deadline-driven timeouts | JSON tree with `@snapshot:eN` refs; no screenshots by default | CLI (JSON envelopes), npm, FFI crate | None found |
| **Ghost OS** | MIT | Swift | `CGWindowListCreateImage` (deprecated API), SCK fallback | `CGEvent` to `.cghidEventTap`, AX actions via AXorcist | Yes | AX text, optional annotated screenshot, recipes | MCP, 29 tools | None. 150 to 300 ms sleeps throughout |
| **mcp-server-macos-use** (mediar-ai) | BSL 1.1 | Swift | `CGWindowListCreateImage` in a helper subprocess | MacosUseSDK (CGEvent, AX) with cursor save/restore and an input guard | Yes | Full traversal on open, **diff** after each action | MCP, 9 tools | None |
| **macOS-use** (browser-use) | MIT | Python (pyobjc) | None | AX actions only, `osascript` | Yes, one IPC per attribute | Indexed AX text lines | Python library | None. Stale since 2025-03 |
| **Terminator** (mediar-ai) | MIT | Rust | n/a on macOS | n/a on macOS | Windows UI Automation only | Selectors | SDK, MCP, CLI | README claim "100x faster" than vision agents; **Windows only** |
| **Agent S / Simular** | Apache-2.0 | Python; Swift app | App: `SCScreenshotManager` for display; host tool: `screencapture` + `sips` | `pyautogui` code strings | S1 only (pyobjc); S2 and S3 are screenshot-only | Screenshot plus grounding model | Python library, Mac app | OSWorld scores only |
| **UI-TARS desktop** | Apache-2.0 | TypeScript (Electron) | nut-js `screen.grab()` | nut-js; clipboard paste for text | None | Screenshot only | Electron app, SDK | None |
| **Open Interpreter** | Apache-2.0 | Rust (Codex fork) | Delegates to trycua for native apps | Delegates | Delegates | Delegates | CLI, skills | None |
| **Playwright MCP** | Apache-2.0 | TypeScript | `page.screenshot` (optional) | Playwright | Browser accessibility snapshot | Text snapshot with element refs | MCP, CLI | None |
| **cliclick / AppleScript / Hammerspoon MCP servers** | Mostly MIT | TypeScript, Python, Lua | `screencapture` subprocess or `hs.screen` | `cliclick` subprocess, `osascript`, Hammerspoon IPC | Rarely | Screenshot | MCP | None. One process spawn per action |

## Per-project notes

### trycua/cua and cua-driver

- **What**: an MIT monorepo. The part that matters here is `libs/cua-driver`, described in its
  README as a "background computer-use driver" that "drives native macOS apps without stealing
  focus". The rest is VM and sandbox infrastructure, agent SDKs and benchmarks. Driver version at
  the commit read: 0.68.1.
- **Capture** (`libs/cua-driver/rust/crates/platform-macos/src/capture.rs`): window capture uses
  `SCScreenshotManager::capture_image` with a desktop-independent window filter through the
  `screencapturekit` crate. A process-local cache (TTL 2 s, 32 entries) keeps the `SCContentFilter`
  and `SCStreamConfiguration` so warm captures skip `SCShareableContent`. It is explicitly not a
  persistent `SCStream`. Windows on another Space go through the private `SLSHWCaptureWindowList`.
  The fallback is the `screencapture` CLI writing a temp file. Output is PNG, converted through
  vImage, then base64 for MCP.
- **Input** (`.../input/skylight.rs`, `.../input/mouse.rs`, `.../tools/click.rs`): routes are
  ordered AX action, browser CDP, window-local pointer, then per-pid keyboard. Per-pid posting uses
  the private `SLEventPostToPid`, resolved with `dlsym`, because the public `CGEventPostToPid` skips
  an activity-monitor step that Chromium and Catalyst apps require. On macOS 14 and later keyboard
  events for Chromium-like targets also carry an `SLSEventAuthenticationMessage`. The design
  document `libs/cua-driver/docs/macos-background-input-v1-plan.md` (2026-08-04) states the rule:
  refuse rather than deliver input to the wrong window.
- **AX** (`.../ax/tree.rs`, `.../ax/batch.rs`): depth-first walk, default depth 25 and 2,000
  nodes, 2.0 s messaging timeout, 17 attributes per node fetched in one
  `AXUIElementCopyMultipleAttributeValues` call. Electron apps are enabled with
  `AXManualAccessibility`, falling back to `AXEnhancedUserInterface`, followed by a 500 ms wait. I
  found no `AXObserverCreate` in the macOS crate: change detection is polling
  (`window_change_detector.rs`, 1,000 ms default timeout, 25 ms poll).
- **Observation**: `get_window_state` returns a Markdown outline where actionable nodes carry an
  index, plus a `snapshot_id`; actions take `element_token: "<snapshot_id>:N"`
  (`libs/cua-driver/docs/tool-output-format.md`). Action results are a closed `ActionResult` with
  `effect`, `route`, `delivery` and `escalation` rather than a boolean.
- **Surface**: `cua-driver mcp` (stdio), `cua-driver serve` (daemon), `cua-driver call` (CLI), a
  versioned C ABI (`rust/include/cua_driver_abi.h`) and UniFFI Python and TypeScript packages that
  load the runtime in-process.
- **Lume and Lumier**: Lume is a Swift CLI for macOS and Linux VMs on Apple's Virtualization
  framework. Lumier (Docker wrapper around Lume) is marked deprecated in its README.
- **Latency**: no primitive numbers in the repo. Hard-coded waits are visible: 40 ms and 100 ms
  sleeps in `input/mouse.rs`, a 250 ms focus-request floor and 200 to 250 ms selection read-back
  windows in `tools/click.rs`, 250 ms and 1,500 ms front-settle constants in `tools/type_text.rs`.
- **Cua Driver Bench** (`libs/cua-driver-bench`, licence FSL-1.1-MIT): ten tasks scored on
  completion plus eight "user undisturbed" criteria. It measures agent success, not primitive
  latency. Vendor blog (2026-11-06), macOS background full pass: cua-driver 23/40, Codex Computer
  Use 13/40, agent-desktop 8/40, browser-use harness 1/40. The benchmark is run by the vendor of the
  winning driver, partly with Scale AI's AgentEnv.
- **Weaknesses**: PNG encode on every capture; one-shot capture rather than a stream; polling
  rather than notifications; cursor animation awaited before click dispatch (Synara's analysis);
  heavy dependence on private SkyLight symbols; a very large tool surface.
- **Worth adopting**: snapshot-scoped element tokens; refusal instead of wrong-window delivery;
  structured action results; capture identity validation (pid, layer, bounds) before trusting a
  cached plan; excluding the driver's own overlay window from captures.

### Synara

- **What**: MIT Electron app (`Emanuele-web04/synara`). Computer Use docs are in
  `docs/computer-use-cua/`. The driver pin is `packages/shared/src/cuaDriverRelease.json`.
- **Measured latency** (`docs/computer-use-cua/workstream-c-speed-spec.md`, native rev 17, M4 Pro
  VM, macOS 26.5.2, n=30, vendor-measured, with contention noted by the authors):

  | Operation (warm) | p50 | p95 |
  | --- | --- | --- |
  | `get_state`, AX only | 219 ms | 1.2 s |
  | `get_state` with 1536 px screenshot | 349 to 431 ms | 1.3 s |
  | click, input plus observation | 659 ms | 742 ms |
  | type via AX insert, write leg | 1,122 ms | not given |
  | scroll, single leg | 743 ms | 823 ms |
  | trivial driver call (socket round trip) | 0.7 ms | not given |
  | host cold start | 55 ms | 108 ms |

- The same document records that parallel attribute fetch cut tree walks from about 673 ms to about
  207 ms, and that a 1,024 px screenshot budget lost click precision, which is why they use 1,536.
- **Codex comparison** (`docs/computer-use-cua/calculator-performance-2026-09-11.md`, two recorded
  runs, not a benchmark): eight Calculator clicks took 20.8 s in Synara (2.4 to 3.1 s each) against
  2.9 s in Codex including the final AX read. Their diagnosis: a fresh AX tree per click, repeated
  window enumeration, a permission helper process spawned per refresh, cursor animation awaited
  before dispatch, and the 1,000 ms window-change poll.
- **Worth adopting**: their per-leg timing split (resolve, dispatch, settle, capture, encode) and
  the rule to report p95 because that is what users feel.

### OpenAI: Codex Computer Use, the API tool, Operator

- **Codex Computer Use** (docs at `learn.chatgpt.com/docs/computer-use`): macOS and Windows.
  Needs Screen Recording and Accessibility. Per-app approval. On macOS it can run in the background
  and, since 2026-05, on a locked Mac through an authorization plug-in. On Windows it takes the
  foreground. It cannot drive terminals or ChatGPT itself.
- **Mechanism**: MacStories (about 2026-04-17) reports it reads each window's AX tree as model
  context, with screenshots and coordinate clicks as fallback, and uses parallel virtual cursors.
  Synara's read-only recon of the installed bundle (third-party, 2026-09-21) lists ten MCP tools:
  `list_apps`, `get_app_state`, `click`, `perform_secondary_action`, `set_value`, `select_text`,
  `scroll`, `drag`, `press_key`, `type_text`, with per-observation element indices and a rule that
  `get_app_state` is called once per turn before acting.
- **API tool** (`developers.openai.com/api/docs/guides/tools-computer-use`): `{type: "computer"}`
  returns a `computer_call` with an ordered `actions` array. OpenAI documents three harness shapes
  and recommends code execution, where the model writes Python or JavaScript against a persistent
  runtime. The sample app (`openai/openai-cua-sample-app`, MIT) uses Playwright and PyAutoGUI.
- **Operator**: not mentioned in the current API guide. I did not verify its present status.
- **Weaknesses**: closed; the benchmark above reports no hover or pointer-move action and
  disturbed the user in 11 of 24 completed background trials.

### Anthropic: API tool, reference implementations, Claude apps

- **API tool** (`platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool`): the
  current declaration is `computer_toolset_20260801`, a nameless toolset with 17 member tools
  including `zoom`. Several member calls may arrive in one turn and must be run in order, stopping
  at the first failure. Coordinates are in the pixel space of the screenshot returned. Newer models
  accept up to 2,576 px on the long edge; earlier ones 1,568 px and about 1.15 MP. The docs suggest
  roughly 500 ms after clicks before the next screenshot.
- **Reference demo** (`anthropics/claude-quickstarts`, `computer-use-demo/computer_use_demo/tools/computer.py`):
  Linux only. `xdotool` for input, `gnome-screenshot` or `scrot` to a file, ImageMagick `convert`
  to resize, `_screenshot_delay = 2.0` seconds, typing in 50-character chunks at 12 ms per key.
- **Best-practices repo** (`computer-use-best-practices/`, macOS only): `pyautogui` with
  `PAUSE = 0.05`, JPEG screenshots, a `computer_batch` tool, and `computer_use/image.py`, which
  pre-resizes to the API's limits. Its comment says a server-side second resize caused about 14%
  click drift on a 16:10 MacBook screen.
- **Claude Code and Desktop** (`code.claude.com/docs/en/computer-use`): a built-in `computer-use`
  MCP server, research preview. One session at a time holds a lock. Other apps are hidden while it
  works unless background mode is used (macOS). The terminal is excluded from screenshots. A global
  Esc aborts. Apps are tiered view-only, click-only or full. The docs do not describe AX use.
- **Weaknesses**: screenshot-only observation; the docs themselves rank it last and slowest.

### Google Gemini computer use

- **API** (`aistudio.google.com/docs/computer-use`): browser, mobile and desktop environments
  with predefined actions. Coordinates are normalised to a 1000-wide grid, so the client always
  rescales. The reference repo (`google/computer-use-preview`, Apache-2.0, last commit 2026-07-28)
  only implements Playwright and Browserbase backends, with a 0.5 s sleep before screenshots.
- **Gemini app for Mac**: computer use for native apps launched 2026-11-19 (TechCrunch),
  background capable, Apple Silicon and macOS 15 or later. Mechanism not published.

### Aside

- Closed. Verified from its changelog (`docs.aside.com/changelog/components`): 2026-11-13 "screen
  reads are faster, stale UI elements recover more smoothly"; 2026-11-18 "Mac desktop actions are
  faster". Speed claims come from X posts and are based on the vendor's internal evals. A claim of
  top placement on Cua Driver Bench appears in secondary coverage; I could not find a scorecard.
- The useful signal is competitive: a browser vendor is marketing computer use on speed and token
  count, with Codex as the reference point.

### Peekaboo and AXorcist

- **What**: MIT Swift CLI, MCP server and menu-bar app by Peter Steinberger, version 4.9.10
  (2026-11-20). OpenClaw uses it as its default macOS driver.
- **Capture**: `Core/PeekabooAutomationKit/Sources/PeekabooAutomationKit/Services/Capture/`.
  `ScreenCaptureKitCaptureGate.swift` wraps `SCScreenshotManager.captureImage` in a 3 s owned
  operation; there is a window plan cache, a legacy operator and a `screencapture` fallback.
- **Input**: foreground events go to `.cghidEventTap` (`Services/UI/SyntheticInputDriver.swift`).
  Background delivery uses `SLEventPostToPid` via `dlsym` with public `postToPid` as fallback
  (`BackgroundInputDriver.swift`, `WindowRoutedPointerDriver.swift`). Text uses
  `keyboardSetUnicodeString`. Mouse movement is deliberately humanised (about 300 ms for short
  hops, `docs/human-mouse-move.md`).
- **AX**: batched reads in `Services/UI/AXDescriptorReader.swift`; 50 ms messaging timeouts on hot
  probes.
- **Latency** (vendor changelog, 3.0.0 betas, a "Playground" test app, CLI invocations): warm app
  screenshot about 290 ms; `see` (screenshot plus AX) about 759 ms; element detection reduced from
  about 286 ms to about 130 ms through batching and scoping; 30 to 35 ms saved by not probing the
  bridge socket.
- **Weakness**: process-per-command CLI as the main path, so every call pays startup. **Worth
  adopting**: the `see` then act flow with a snapshot store, and role-gated attribute probes.

### agent-desktop (Vercel Labs)

- **What**: Apache-2.0 Rust CLI that returns the AX tree as JSON with refs and no screenshots by
  default. Reached through `lahfir/agent-desktop`, whose README points to `vercel-labs`.
- **Verified**: batched AX reads with a per-call remaining-deadline messaging timeout
  (`crates/macos/src/tree/properties/ax_ipc.rs`); keyboard through `post_to_pid`
  (`crates/macos/src/input/keyboard/keyboard_event.rs`); screenshots through a
  `/usr/sbin/screencapture` subprocess (`crates/macos/src/system/screenshot.rs`).
- **Weakness**: subprocess capture; one CLI process per command; the benchmark above reports it
  often raises the app or takes focus. **Worth adopting**: deadline-propagated AX timeouts and the
  `complete` flag on snapshots.

### Ghost OS and Daemon OS

- MIT Swift MCP servers built on AXorcist. Capture prefers `CGWindowListCreateImage`
  (`Sources/GhostOS/Screenshot/ScreenCapture.swift`), which Apple has deprecated in favour of
  ScreenCaptureKit. `Sources/GhostOS/Actions/Actions.swift` sleeps 50 to 300 ms around most
  actions. The distinctive idea is recorded, parameterised "recipes" replayed without a model.
  Daemon OS (`hammadxcm/daemon-os`) has the same layout; I did not read it in depth.

### mediar-ai: mcp-server-macos-use and Terminator

- **mcp-server-macos-use**: Swift, Business Source License 1.1 (not open source in the OSI
  sense). Every tool is "act and traverse": after a click, type or key press it returns a diff of
  added, removed and modified elements rather than the full tree (`Sources/MCPServer/main.swift`).
  Screenshots run in a helper subprocess to contain a framework memory leak.
- **Terminator**: MIT Rust. The README states it supports Windows only; there is no macOS backend
  in `crates/terminator/src/platforms/`. Its "100x faster" claim compares deterministic replay with
  vision agents and is not a primitive measurement.

### browser-use macOS-use

- MIT Python, last commit 2025-03-05. AX only through pyobjc, one IPC call per attribute, depth 30
  (`mlx_use/mac/tree.py`). It does create an `AXObserver` (`mlx_use/mac/context.py`). The
  "browser-use macOS harness 0.2.1" in Cua Driver Bench is a newer, separate artefact that I did
  not locate or read.

### Agent S / Simular, UI-TARS desktop, Open Interpreter

- **Agent S**: Apache-2.0. S1 linearised the AX tree with pyobjc (`gui_agents/s1/aci/MacOSACI.py`);
  S2 and S3 are screenshot-only with a grounding model and emit `pyautogui` code strings with
  0.5 to 1.0 s sleeps (`gui_agents/s3/agents/grounding.py`). The new Mac app's host tool shells out
  to `screencapture` and `sips -Z 1600` (`app/macos/Sources/AgentSCore/MacAgent.swift`). Their
  strength is planning and benchmark scores, not primitives.
- **UI-TARS desktop**: Apache-2.0 Electron app. `packages/ui-tars/operators/nut-js/src/index.ts`
  uses `screen.grab()`, sleeps 100 ms before clicks, and types by swapping the clipboard and
  pasting. Last commit 2026-10-09.
- **Open Interpreter**: now an Apache-2.0 Rust fork of OpenAI's Codex CLI. Its README delegates
  native app control to trycua. The original Python project with its OS mode lives on as a
  community fork, which I did not read.

### Playwright-style accessibility snapshots

- Playwright MCP (Apache-2.0) gives the model a text snapshot of the page's accessibility tree
  with element refs, and acts on refs rather than pixels. Its README notes that coding agents
  increasingly prefer CLI and skill invocations over MCP because tool schemas and verbose trees
  cost tokens. Recent options add bounding boxes per element and a snapshot search tool that
  returns matching nodes with context. Both ideas transfer directly to desktop AX trees.

### cliclick, AppleScript and Hammerspoon MCP servers

- Examples: `ruchit-p/macwright` (`screencapture`, `cliclick`, AppleScript),
  `steipete/macos-automator-mcp` (MIT, runs AppleScript and JXA through `osascript`),
  `ashwwwin/automation-mcp` (MIT, Bun with nut-js/libnut), and two Hammerspoon bridges listed on
  glama.ai that go through `hs.ipc`. I read only the repository layouts of the second and third,
  not their hot paths, and did not read the Hammerspoon bridges at all.
- Common shape: one process spawn per action and a PNG written to disk per screenshot. They are
  the slow end of the landscape and useful mainly as a baseline.

### Other things found

- **beans-picker** (hobby project, dev.to, 2026-09-24): an MCP server on top of cua-driver that
  builds a short candidate-action list from the AX tree and lets a small model pick. Author's
  numbers over 8 tasks: median 28.1 s against 49.7 s and 118k against 646k tokens for cua-driver
  alone. Small sample, author-written tasks.
- **native-devtools-mcp** (Rust crate on docs.rs, 0.10.1): AX snapshots, Vision OCR fallback, JPEG
  screenshots, CDP tools. Not read in source.
- **Perplexity Personal Computer** (Mac, 2026-05): reported by MacStories as screen recording plus
  simulated clicks plus AppleScript. Not investigated further.

## What it takes to be fastest

Ordered by expected effect on what a user or a benchmark would see.

### 1. Define the benchmark, because nobody else has

There is no public primitive benchmark for macOS computer use. Publishing one is the cheapest way
to make "fastest" a checkable claim.

- Measure p50, p95 and p99 for: display capture, window capture, capture plus encode at the model's
  size, AX tree of a native app, AX tree of an Electron app, AX tree of a browser, element at
  point, click, type 100 characters, key chord, and a full "act then observe" step.
- Report cold and warm separately, and split each step into resolve, dispatch, settle, capture
  and encode, as Synara does.
- Run the same harness against cua-driver, Peekaboo and agent-desktop on the same machine, since
  all three are open source. The reference points to beat are Synara's 219 ms state read and 659 ms
  click, and Peekaboo's 290 ms screenshot.
- Keep task-level success separate. Cua Driver Bench already covers that and a fast driver that
  fails its tasks has not won anything.

### 2. Replace fixed sleeps with event-driven settling

This is where competitors lose most of their time, and it is an architectural choice rather than
tuning.

- Use `AXObserver` notifications (value changed, focused element changed, window created, layout
  changed) and ScreenCaptureKit frame arrival to decide when the UI has settled. cua-driver polls;
  Anthropic's demo, Ghost OS, Synara and UI-TARS sleep.
- Return as soon as the first relevant change arrives, with a short quiet period and a hard cap.
  Report which condition ended the wait.
- Never animate before dispatch. If a visible agent cursor is wanted, draw it concurrently.

### 3. Keep a capture stream warm instead of taking one-shot screenshots

- Every open project uses `SCScreenshotManager` one-shots or a subprocess. A persistent `SCStream`
  per target delivers the latest `IOSurface` without a per-call round trip to the capture service,
  and its frame status tells you whether anything changed.
- This also gives cheap change detection (dirty rectangles or a frame hash) for settling and for
  skipping unchanged observations.
- Keep a one-shot path for cold calls and for windows on other Spaces. Whether a warm stream is
  actually faster end to end on current macOS is the first thing to measure; I have not verified it.

### 4. Make encode and resize a first-class hot path

- Resize exactly once, to the target model's limit, and remember the scale so coordinates map
  back. Anthropic's best-practices code documents the click drift that a second resize causes.
- Default to JPEG or another fast codec for model-bound frames; PNG encoding of a Retina frame is
  likely to cost more than the capture. Use vImage or SIMD scaling into reused buffers.
- Do not go below about 1,500 px on the long edge without testing aim precision; Synara tried
  1,024 px and reverted.
- Avoid base64 where the transport allows it (shared memory or a file descriptor for the daemon
  and FFI frontends; base64 only at the MCP boundary).

### 5. AX tree: batch, parallelise, bound, cache

- Batch attributes per node with `AXUIElementCopyMultipleAttributeValues`. This is now standard.
- Walk sibling subtrees concurrently. Synara measured about 673 ms to about 207 ms from bounded
  parallel fetch. Check how far this scales, since the target app answers on its main thread.
- Set the messaging timeout from the remaining deadline, as agent-desktop does, so one hung app
  cannot stall a step for seconds.
- Cache per-pid state with a real lifetime: Electron enablement, window lists, and the last tree
  with an observer-driven invalidation flag. Synara's slow clicks came from rebuilding all of this
  per action.
- Offer scoped reads: one window, one subtree, visible elements only, interactive elements only,
  and a text search over the last snapshot.

### 6. Shape the observation for tokens as well as milliseconds

Model time dominates a step, so a smaller observation is a faster step.

- Compact indexed text for actionable elements, with snapshot-scoped tokens so stale references
  fail loudly.
- Return a diff after an action instead of a full tree (mcp-server-macos-use).
- Let the caller choose AX only, screenshot only, or both. Do not attach an image to an AX-only
  read; Synara found its driver doing this.
- Keep the MCP tool list short. Codex ships ten tools. Synara lost about 9k tokens in one turn to a
  model listing its full catalogue.

### 7. Batch actions in one call

- Provide a single call that runs an ordered list of actions with an optional observation at the
  end and stop-on-first-failure semantics. This matches Anthropic's toolset contract and OpenAI's
  `actions` array, and it is what makes primitive speed visible: eight clicks in one call is where
  Codex's 2.9 s came from.
- Consider a scriptable variant later; OpenAI now recommends code execution as the harness.

### 8. Background delivery is now a baseline expectation

- Codex, Claude, Gemini, Aside, cua-driver and Peekaboo all advertise working without taking focus
  or moving the user's pointer.
- The order that works: AX action, then per-pid events, then global HID events as an explicit
  foreground mode. Chromium and Catalyst apps reportedly ignore public `CGEventPostToPid` events,
  which is why cua-driver and Peekaboo use the private `SLEventPostToPid`. Private SkyLight symbols
  are a maintenance and distribution risk, so resolve them at runtime, keep a public fallback, and
  make the route visible in the result.
- Refuse when the exact target window cannot be proven, rather than acting on a sibling window.

### 9. Stay in process and stay resident

- CLI-per-command tools pay process start, permission checks and cache rebuild on every call.
  Peekaboo's changelog shows tens of milliseconds going to bridge probing alone.
- A resident daemon with warm streams, observers and caches, plus an in-process FFI path, removes
  that. Synara measured 0.7 ms for a trivial warm daemon call, so the transport is not the
  bottleneck; the work behind it is.
- Never spawn a helper process on a hot path (permission checks, `screencapture`, `osascript`).

### 10. Report honestly

- Structured results that say which route was used and whether the effect was confirmed.
- Completeness flags on trees that hit a depth, node or time limit.
- Timing fields on every result, so users can see where a slow step went.

### Where others are slow, in one table

| Cost | Who pays it | Size (source) |
| --- | --- | --- |
| Fixed post-action delay | Anthropic demo | 2.0 s (verified) |
| Fixed settle before observation | Synara | 300 ms (vendor doc) |
| Window-change polling per action | cua-driver | up to 1,000 ms (verified constant) |
| Sleeps around actions | Ghost OS, UI-TARS, Agent S | 50 to 1,000 ms (verified) |
| Electron AX enablement wait | cua-driver | 500 ms once per pid (vendor doc) |
| Subprocess screenshot | agent-desktop, Agent S app, cliclick-style MCPs | not measured |
| PNG encode plus base64 | cua-driver, most MCP servers | not measured |
| Per-attribute AX IPC | macOS-use, Agent S1 | not measured |
| Process per command | Peekaboo CLI, agent-desktop | not measured |
| Full tree and screenshot every step | most | tokens: 646k against 118k in one small study |

### Suggestions for `cu-core` to consider

These are observations from the survey, not edits; `cu-core` is outside this document's lane.

- `ElementId` values tied to a snapshot identifier, with a distinct stale-reference error.
- A batch entry point on `Backend` that takes a slice of `Action` and an observation option.
- A delivery mode (background or foreground) and a target window on input actions, and a result
  type that reports route and confirmation rather than `()`.
- A wait-for-settle primitive on `Accessibility` or `ScreenCapture`, with a deadline.
- A completeness flag and timing on `Tree`; a frame sequence number or change flag on `Frame`.

## Gaps in this survey

- Aside, Claude's apps, Gemini's Mac app and Perplexity are closed; their mechanisms are inferred
  from documentation and press, or unknown.
- Codex internals come from MacStories and from Synara's third-party inspection, not from OpenAI.
- I did not run any tool, so every latency figure is someone else's measurement.
- Not read in source: Hammerspoon bridges, MacWright, native-devtools-mcp, Daemon OS, macbeth,
  AgentiLoop Agent, the browser-use macOS harness, Hermes and Kiro computer use, OmniParser.
- Operator's current status was not verified.

## Sources and method

Repositories were shallow-cloned on 2026-11-29 and read without building or running them.

| Repository | Commit | Last commit date |
| --- | --- | --- |
| [trycua/cua](https://github.com/trycua/cua) | `6444c9a` | 2026-11-29 |
| [Emanuele-web04/synara](https://github.com/Emanuele-web04/synara) | `e4556f3` | 2026-11-29 |
| [steipete/Peekaboo](https://github.com/steipete/Peekaboo) | `cd4b643` | 2026-11-21 |
| [steipete/AXorcist](https://github.com/steipete/AXorcist) | `9c4116c` | 2026-11-24 |
| [vercel-labs/agent-desktop](https://github.com/vercel-labs/agent-desktop) (cloned via lahfir/agent-desktop) | `e3d65c2` | 2026-11-27 |
| [ghostwright/ghost-os](https://github.com/ghostwright/ghost-os) | `991aa48` | 2026-03-23 |
| [mediar-ai/mcp-server-macos-use](https://github.com/mediar-ai/mcp-server-macos-use) | `205c888` | 2026-09-30 |
| [mediar-ai/terminator](https://github.com/mediar-ai/terminator) | `73a381c` | 2026-06-01 |
| [browser-use/macOS-use](https://github.com/browser-use/macOS-use) | `7bb5003` | 2025-03-05 |
| [anthropics/claude-quickstarts](https://github.com/anthropics/claude-quickstarts) | `4a4224b` | 2026-11-06 |
| [openai/openai-cua-sample-app](https://github.com/openai/openai-cua-sample-app) | `6dd34b4` | 2026-10-18 |
| [google/computer-use-preview](https://github.com/google/computer-use-preview) | `77c9797` | 2026-07-28 |
| [simular-ai/Agent-S](https://github.com/simular-ai/Agent-S) | `8019cba` | 2026-11-29 |
| [bytedance/UI-TARS-desktop](https://github.com/bytedance/UI-TARS-desktop) | `3ac2cb8` | 2026-10-09 |
| [openinterpreter/open-interpreter](https://github.com/openinterpreter/open-interpreter) | `c172332` | 2026-11-28 |
| [microsoft/playwright-mcp](https://github.com/microsoft/playwright-mcp) | `2337aff` | 2026-11-18 |

Documentation and articles:

- Anthropic: [computer use tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool),
  [Claude Code computer use](https://code.claude.com/docs/en/computer-use),
  [Claude Desktop](https://code.claude.com/docs/en/desktop.md)
- OpenAI: [Computer Use in the app](https://learn.chatgpt.com/docs/computer-use.md),
  [API guide](https://developers.openai.com/api/docs/guides/tools-computer-use)
- Google: [Gemini computer use](https://aistudio.google.com/docs/computer-use),
  [TechCrunch on the Mac app, 2026-11-19](https://techcrunch.com/2026/11/19/google-gives-gemini-the-ability-to-use-your-mac-for-you/)
- Aside: [changelog](https://docs.aside.com/changelog/components),
  [launch post](https://x.com/AsideAI/status/2118783186859884688),
  [secondary coverage](https://agentplaybox.com/news/aside-computer-use-ai-browser-agent-desktop-apps/)
- Cua: [Cua Driver Bench blog, 2026-11-06](https://cua.ai/blog/cua-driver-bench)
- MacStories: [Codex computer use review](https://www.macstories.net/?p=196899)
- OpenClaw: [computer use node](https://docs.openclaw.ai/nodes/computer-use.md)
- beans-picker: [dev.to write-up](https://dev.to/mimo-3/macos-computer-use-18x-faster-85-cheaper-than-cua-driver-alone-3f1e)
