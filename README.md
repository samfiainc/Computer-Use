# Computer-Use

A Rust toolkit that lets AI agents see and control a Mac, a Windows PC or a Linux/X11 desktop: screen capture, synthetic mouse and
keyboard input, the accessibility tree, app and window control, and on-device OCR, plus the
frontends that expose them: a Rust facade, the `cu` command line, an MCP server, a daemon, a C
ABI, Python and Node bindings, and adapters for LLM providers' computer-use tool schemas.

It is a library first. Every capability sits behind a small trait in one platform-free crate
(`cu-core`), so the same agent code runs against the real machine or against an in-memory mock.

> **Status: read paths have run against the real OS; input delivery has not.** With Screen
> Recording and Accessibility granted, ScreenCaptureKit capture and cross-process accessibility
> reads have now executed on a real screen: the first read-only run is recorded in
> [the permissions report](docs/benchmarks/results/2026-11-29-mac17-9-macos26.6-permissions/REPORT.md) (numbers and
> caveats under [Measured numbers](#measured-numbers)). On that machine `cu-capture`'s live
> read-only tests passed 16 of 17 and `cu-ax`'s 13 of 14; both failures are being fixed.
> **What has still not been executed is real input delivery (mouse, keyboard, accessibility
> actions) and launching, quitting or focusing applications.** Those steps are in the
> validation checklist [`crates/cu-apps/VALIDATION.md`](crates/cu-apps/VALIDATION.md) and the
> benchmark runbook [`docs/benchmarks/RUNBOOK.md`](docs/benchmarks/RUNBOOK.md).
> [docs/status.md](docs/status.md) says, crate by crate, what is verified and what is not, and
> [docs/ci-status.md](docs/ci-status.md) describes the state of CI, including the tests that
> fail on GitHub's hosted runners. Nothing is published, APIs will change, and no licence has
> been chosen. See [Open items](#open-items).

## Contents

- [Crate map](#crate-map)
- [Quick starts](#quick-starts): [Rust](#rust), [`cu` CLI](#the-cu-command-line),
  [MCP](#mcp-server), [Python](#python), [Node](#nodejs), [C](#c)
- [Measured numbers](#measured-numbers)
- [Building and testing](#building-and-testing)
- [macOS permissions](#macos-permissions)
- [Linux](#linux)
- [Windows](#windows)
- [Open items](#open-items)
- [Documentation](#documentation)

## Crate map

Each line is taken from the crate's own manifest description, README or crate documentation.

| Path | What it is |
| --- | --- |
| [`crates/cu-linux`](crates/cu-linux) | Local Linux/X11 backend: persistent helper, capture, input, AT-SPI and window control, reusing the OSWorld transports. |
| [`crates/cu-osworld`](crates/cu-osworld) | Remote benchmark/harness backend over HTTP or persistent VNC; optional standalone MCP server. |
| [`crates/cu-core`](crates/cu-core) | Core types and backend traits. No platform dependencies: points and rectangles, the action vocabulary, frames, elements and trees, the five backend traits (`ScreenCapture`, `InputDriver`, `Accessibility`, `AppControl`, `TextRecognizer`), the `Backend` bundle and the in-memory `mock::MockComputer`. |
| [`crates/cu-capture`](crates/cu-capture) | Low-latency macOS screen capture (ScreenCaptureKit / CoreGraphics). `ScreenCapturer` implements `ScreenCapture` on persistent streams. |
| [`crates/cu-input`](crates/cu-input) | Synthetic mouse and keyboard input for macOS (CGEvent). `SystemInput` implements `InputDriver`. |
| [`crates/cu-ax`](crates/cu-ax) | macOS accessibility tree snapshots and element actions (AXUIElement). `AxBackend` implements `Accessibility`. |
| [`crates/cu-apps`](crates/cu-apps) | macOS app, window, display and permission management. `Apps` implements `AppControl`. |
| [`crates/cu-ocr`](crates/cu-ocr) | On-device text recognition via the Vision framework. `VisionOcr` implements `TextRecognizer`. |
| [`crates/cu-image`](crates/cu-image) | Fast frame encoding, scaling, diffing and annotation. Pure Rust, platform independent. |
| [`crates/cu-query`](crates/cu-query) | Selector language for finding accessibility elements ([reference](crates/cu-query/SELECTORS.md)). |
| [`crates/cu-observe`](crates/cu-observe) | Compact, LLM-ready observations fused from the accessibility tree, OCR and window metadata, with numbered marks. |
| [`crates/cu-wait`](crates/cu-wait) | Event-driven settle and wait primitives: act, then return the moment the UI is stable. |
| [`crates/cu-safety`](crates/cu-safety) | Policy, guardrails, kill switch and audit log for computer-use actions ([threat model](crates/cu-safety/THREAT_MODEL.md)). |
| [`crates/cu-record`](crates/cu-record) | Trajectory recording and deterministic replay. |
| [`crates/cu-daemon`](crates/cu-daemon) | Wire protocol, persistent daemon and client for out-of-process control ([protocol](crates/cu-daemon/PROTOCOL.md), [security notes](crates/cu-daemon/SECURITY.md)). |
| [`crates/cu-mcp`](crates/cu-mcp) | Model Context Protocol server exposing computer-use tools, over stdio and Streamable HTTP. |
| [`crates/cu-agent`](crates/cu-agent) | Adapters between LLM provider computer-use tool schemas (Anthropic, OpenAI, Gemini) and core actions, plus a small agent loop ([what was verified](crates/cu-agent/PROVIDERS.md)). |
| [`crates/computer-use`](crates/computer-use) | High-level facade: one call to get a fully wired macOS computer-use backend. `Computer` layers observations, selectors, waiting, a safety policy and recording on top, and re-exports the sibling crates. |
| [`crates/cu-cli`](crates/cu-cli) | The `cu` command: screenshots, input, UI trees, selectors, OCR, apps, scripts, MCP and daemon. |
| [`crates/cu-ffi`](crates/cu-ffi) | C ABI for the toolkit, with a generated, checked-in header and C, Swift and Go examples. |
| [`crates/cu-bench`](crates/cu-bench) | Reproducible latency benchmark suite and baseline comparisons; produces [`docs/benchmarks/`](docs/benchmarks/README.md). |
| [`bindings/python`](bindings/python) | Native Python bindings (PyO3), `import computer_use`; one abi3 wheel for CPython 3.11 and later. Not part of the Cargo workspace. |
| [`bindings/node`](bindings/node) | Node.js and TypeScript bindings (`computer-use-native`), a napi-rs layer over the toolkit. Not part of the Cargo workspace; not published to npm. |
| [`testapp/`](testapp) | CUTestApp, a deterministic native fixture app (AppKit plus one SwiftUI window) with a known UI, an event journal and a control socket, for end-to-end tests and live benchmarks. Built with `testapp/build.sh`; not part of the Cargo workspace. |

How the crates are layered, and how one observe-act step flows through them, is in
[docs/architecture.md](docs/architecture.md).

## Quick starts

Every snippet here is taken from code that compiles or from a test that passes, and the source
is linked next to it. The examples that run use the in-memory mock (one 1280x800 pt display at
2x, one app, a window with a text field and an OK button): they touch nothing on your Mac and
need no permission. Driving the real machine is the same code with a different constructor; see
the status note at the top before relying on it.

Nothing is published to crates.io, PyPI or npm. Build from a checkout, or depend on the
repository by git.

### Rust

```toml
[dependencies]
computer-use = { git = "https://github.com/samfiainc/Computer-Use" }
```

Against the mock. This block is compiled and run by `scripts/doctest-docs.sh` (and in CI); it
follows [`crates/computer-use/examples/quick_start.rs`](crates/computer-use/examples/quick_start.rs)
and [`crates/computer-use/tests/facade.rs`](crates/computer-use/tests/facade.rs).

```rust
use computer_use::core::mock::InputEvent;
use computer_use::Computer;

fn main() -> computer_use::Result<()> {
    let computer = Computer::mock();

    // See: a frame plus encoded bytes.
    let shot = computer.screenshot()?;
    assert!(shot.width() > 0 && shot.height() > 0);

    // Understand: a compact outline with numbered marks.
    let outline = computer.describe();
    assert!(outline.contains(r#"[2] button "OK""#));

    // Act: on a selector, with the keyboard, or on a mark by number.
    computer.click(r#"textfield[description="Name"]"#)?;
    computer.type_text("Ada Lovelace")?;
    computer.key("return")?;
    computer.click_mark(2)?;

    // The mock recorded what would have been sent to the OS.
    let events = computer.mock_computer().expect("mock mode").events();
    assert!(events.contains(&InputEvent::TypeText("Ada Lovelace".into())));
    Ok(())
}
```

Against the real machine. This block is compiled but not run; it is the crate-level example of
[`crates/computer-use/src/lib.rs`](crates/computer-use/src/lib.rs).

```rust,no_run
use computer_use::Computer;

fn main() -> computer_use::Result<()> {
    let computer = Computer::new()?;                    // cheap; nothing prompts
    if let Some(help) = computer.permissions().help() { // what is missing and how to grant it
        eprintln!("{help}");
    }
    computer.screenshot()?.save("target/screen.png")?;  // frame + encoded bytes
    println!("{}", computer.describe());                // numbered, token-cheap UI outline
    computer.click_mark(3)?;                            // act on a mark by number...
    computer.click(r#"button[title="Save"]"#)?;         // ...or on a selector
    computer.type_text("hello")?;
    computer.key("cmd+s")?;
    Ok(())
}
```

Code written against the `cu-core` traits can take just the wired backend from
`computer_use::system_backend()`. More examples (all default to the mock) are in
[`crates/computer-use/examples/`](crates/computer-use/examples): `observe_and_click`,
`selectors`, `guarded_recording`, `agent_loop`, `daemon`, `mcp_stdio`.

```sh
cargo run -p computer-use --example quick_start      # mock; --real looks at, but does not touch, this Mac
```

### The `cu` command line

Source: [`crates/cu-cli/README.md`](crates/cu-cli/README.md). The `--mock` invocations below are
the ones [`crates/cu-cli/tests/cli.rs`](crates/cu-cli/tests/cli.rs) runs against the built binary.

```sh
cargo install --path crates/cu-cli       # installs `cu`

cu --mock displays                       # 1 (main)  0,0 1280x800  @2x  "Mock Display"
cu --mock tree                           # ... [1] textfield "Name" ... [2] button "OK"
cu --mock --json find button             # one JSON object: matches[] with role, label, id, center
cu --mock --json click 10 20             # the envelope lists the actions and the mock's events
cu --mock screenshot --max-dim 320 -o shot.png
printf 'tree\nclick-element 2\n' | cu --mock session   # one warm process, one JSON line per step
```

Without `--mock`, `cu` drives this Mac (through a running daemon if its socket answers, else
in-process). `cu doctor` reports permissions, versions and the latency of read-only primitives;
`cu permissions` shows what is granted; a command that needs a missing permission exits with
code 4 and prints a hint. `--dry-run` validates and logs actions without performing them, and
`--policy FILE` applies a `cu-safety` policy. `cu help <command>` lists every option.

### MCP server

Source: [`crates/cu-cli/README.md`](crates/cu-cli/README.md#mcp) for the subcommand and
[`crates/cu-mcp/README.md`](crates/cu-mcp/README.md#client-configuration) for client
configuration; [`crates/cu-cli/tests/servers.rs`](crates/cu-cli/tests/servers.rs) runs an MCP
stdio exchange through `cu --mock mcp`.

```sh
cu mcp                                   # stdio; configured with CU_MCP_* environment variables
cu mcp --http --addr 127.0.0.1:8765 --token "$CU_MCP_TOKEN"
cu mcp --tools                           # list what would be exposed, then exit
claude mcp add computer -- cu mcp        # register it with Claude Code
```

For clients configured with a JSON file (Claude Desktop's `claude_desktop_config.json`, Cursor's
`mcp.json`), the `cu-mcp` README shows the shape with a placeholder binary path. With the `cu`
binary the entry is the command plus the `mcp` argument; use the absolute path of the installed
binary if the client does not inherit your shell's `PATH`:

```json
{
  "mcpServers": {
    "computer": {
      "command": "cu",
      "args": ["mcp"],
      "env": { "CU_MCP_IMAGE_FORMAT": "jpeg", "CU_MCP_MAX_DIMENSION": "1280" }
    }
  }
}
```

macOS grants Screen Recording and Accessibility to the application that launches the server
(the terminal, Claude Desktop, Cursor, ...), not to `cu`. Tool profiles, the settings read from
`CU_MCP_*`, the HTTP transport's protections and the protocol revisions supported are described
in the `cu-mcp` README.

### Python

Source: [`bindings/python/README.md`](bindings/python/README.md) (sections "Building from
source" and "Testing your agent without touching the machine");
[`bindings/python/tests/`](bindings/python/tests) runs the same calls against the mock.

```sh
cd bindings/python
python3 -m venv .venv && . .venv/bin/activate
pip install maturin pytest numpy pillow
maturin build --release -o dist && pip install dist/*.whl
pytest
```

```python
from computer_use import Computer

c = Computer.mock()                   # 1280x800 pt display @2x, an app with an OK button
print(c.observe())                    # app: MockApp ... [1] textfield "Name" ... [2] button "OK"
c.click(340, 415)
print(c.mock_controls.take_events())  # [{'type': 'mouse_move', 'to': (340.0, 415.0)}, ...]
```

`Computer()` drives this Mac and `Computer.connect()` talks to a running daemon.

### Node.js

Source: [`bindings/node/README.md`](bindings/node/README.md) (sections "Quick start" and
"Develop against the mock"); [`bindings/node/test/api.test.mjs`](bindings/node/test/api.test.mjs)
asserts these events.

```sh
cd bindings/node
npm install
npm run build        # compiles the addon: computer-use.darwin-<arch>.node
npm test             # runs entirely against an in-memory mock
```

```js
import { Computer } from 'computer-use-native';

const computer = Computer.mock();
await computer.click(10, 20);
console.log(computer.mock.takeEvents());
// [ { type: 'mouse_move', x: 10, y: 20 },
//   { type: 'mouse_down', x: 10, y: 20, button: 'left', clickCount: 1, modifiers: {} },
//   { type: 'mouse_up', x: 10, y: 20, button: 'left', clickCount: 1, modifiers: {} } ]
```

`Computer.system()` drives this Mac.

### C

Source: [`crates/cu-ffi/examples/c/example.c`](crates/cu-ffi/examples/c/example.c), which the
test suite compiles and runs ([`crates/cu-ffi/tests/examples.rs`](crates/cu-ffi/tests/examples.rs));
the build commands are from [`crates/cu-ffi/README.md`](crates/cu-ffi/README.md). The header is
[`crates/cu-ffi/include/computer_use.h`](crates/cu-ffi/include/computer_use.h).

```sh
cargo build -p cu-ffi --release
cc -std=c11 -Icrates/cu-ffi/include crates/cu-ffi/examples/c/example.c -Ltarget/release -lcu_ffi -o example
./example
```

An excerpt of that example (error checks shortened to a `CHECK` macro defined in the file):

```c
#include "computer_use.h"

cu_computer_t *computer = NULL;
CHECK(cu_computer_create_mock(&computer));        /* or cu_computer_create_system */

/* What a language model would be shown: numbered, actionable elements. */
cu_observation_t *observation = NULL;
CHECK(cu_observe(computer, NULL, &observation));
char *text = NULL;
CHECK(cu_observation_text(observation, CU_OBSERVE_OUTLINE, 0, false, &text));
cu_string_free(text);

/* The model answers "click 2": resolved to an accessibility press, no mouse movement. */
CHECK(cu_observation_click(computer, observation, 2));
cu_observation_destroy(observation);

CHECK(cu_type_text(computer, "hello"));
CHECK(cu_key(computer, "cmd+s"));
cu_computer_destroy(computer);
```

## Measured numbers

These are the measurements that exist today. Read the caveats before the numbers:

- **Every run was taken on a loaded machine.** For the non-live run about twenty agents were
  compiling on the same Mac; for the real-screen run the 1-minute load average ranged from 3.8
  to 10.1 on 15 logical CPUs and the report carries its own warning. Medians are pessimistic
  and tails are inflated.
- **Real-screen numbers exist for read-only operations only** (capture and accessibility
  reads, one session). **No input-delivery number exists**: nothing below says how long a real
  click or keystroke takes to arrive. The input rows time event planning, not posting.
- Rows are labelled with what they ran on: the mock backend (protocol and transport overhead
  only, nothing about the OS), a synthetic frame, hand-built fixture trees, or read-only calls
  to the live OS.
- No comparison with other tools is made here. For the landscape of existing tools and how a
  fair comparison would be run, see [docs/research/landscape.md](docs/research/landscape.md) and
  [docs/research/benchmarks.md](docs/research/benchmarks.md).

### Real screen, read-only (Screen Recording and Accessibility granted)

Source: [the permissions report](docs/benchmarks/results/2026-11-29-mac17-9-macos26.6-permissions/REPORT.md).
Apple M5 Pro, macOS 26.6, bare metal, release build at `62702f8`, 2026-11-29, two displays
(1512x982 pt at 2x, 1920x1080 pt at 1x). One session, on a loaded machine: load average 5.18
before and 8.01 after, and the report warns to "treat medians as pessimistic". The benchmark
wrapper refuses every input and app-control call. T0, warm unless stated.

| What | p50 | p90 | Data |
| --- | ---: | ---: | --- |
| Capture main display, cached (`max_age` 50 ms) | 42 ns | 84 ns | live screen |
| **Capture main display, fresh (`max_age` 0)** | **149 ms** | 162 ms | live screen; being fixed, see below |
| Capture main display, fresh, first call in a fresh process | 3.21 s | 3.23 s | live screen; 6 samples, 85.7% succeeded (one timed out after 3 s) |
| Capture a 400x300 pt region, fresh | 149 ms | 159 ms | live screen |
| Capture the frontmost window | 41.6 ms | 51.0 ms | live screen |
| Fresh capture, JPEG q80 at the Claude size, base64 | 150 ms | 161 ms | live screen |
| List displays | 69.0 µs | 206 µs | live OS |
| `element_at` the centre of the main display | 189 µs | 411 µs | live OS |
| `focused_element` | 96.0 µs | 335 µs | live OS; 90% of calls succeeded (the rest: no focused element) |
| Accessibility tree of Finder: full (822 nodes) / visible only (382) / limited to 200 | 177 ms / 29.3 ms / 17.1 ms | 245 ms / 42.8 ms / 29.4 ms | live OS |
| Accessibility tree of the frontmost app, first call in a fresh process | 72.3 ms | 129 ms | live OS |
| Running apps (10) / window list (43) | 37.2 µs / 1.79 µs | 68.5 µs / 2.17 µs | live OS |

The fresh-capture figures are the unflattering ones and are stated as measured: a fresh frame
of a still screen took 149 ms at the median, and the first capture in a new process took over
three seconds and timed out once in seven attempts. Both are being worked on. The cached
capture row measures returning the stream's latest frame, not producing one.

### The `cu-bench` suite, non-live run

Source: [docs/benchmarks/README.md](docs/benchmarks/README.md), full tables in
[the report](docs/benchmarks/results/2026-11-29-mac17-9-macos26.6/REPORT.md). Apple M5 Pro,
macOS 26.6, bare metal, release build, 2026-11-29. The 1-minute load average was 25.6 on 15
logical CPUs when the run started. No Screen Recording or Accessibility permission. Medians
(p50), warm unless stated. T0 is an in-process library call, T1 a round trip to a resident
server in a separate process, T2 a fresh process per call.

| What | Tier | p50 | Data |
| --- | --- | ---: | --- |
| Cursor position read | T0 | 104 ns | live OS, read-only |
| Frontmost app | T0 | 1.46 µs | live OS, read-only |
| Running apps (16) / window list (58) | T0 | 195 µs / 622 µs | live OS, read-only |
| `is_trusted` / uncached Screen Recording preflight | T0 | 458 ns / 12.0 ms | live OS, read-only |
| Plan a click / a chord / 100 ASCII characters (events built, not posted) | T0 | 18 ns / 50 ns / 224 ns | `cu-input` with a null sink |
| 2560x1600 BGRA to JPEG q80 at the Claude size, then base64 | T0 | 5.0 ms | synthetic desktop |
| 2560x1600 BGRA to JPEG q80, at most 1280 px, then base64 | T0 | 1.6 ms | synthetic desktop |
| 2560x1600 BGRA to PNG at native size, then base64 | T0 | 2.3 ms | synthetic desktop |
| Observe and render an outline, Finder fixture | T0 | 206 µs | fixture tree; 1,302 estimated tokens against 31,353 for the raw tree as JSON |
| Selector `button` on the Finder tree / `button:enabled` on a 10k-node tree | T0 | 7.6 µs / 210 µs | fixture and synthetic trees, parse included |
| Vision OCR, fast / accurate, full 2560x1600 frame | T0 | 116 ms / 632 ms | synthetic frame, no capture involved |
| Vision OCR, fast, 800x600 px region | T0 | 40 ms | synthetic frame |
| Daemon round trip: ping / mock click / 10-click batch | T1 | 8.3 µs / 8.4 µs / 12.9 µs | mock backend, Unix socket |
| Daemon: mock 2560x1600 frame through shared memory | T1 | 730 µs | mock backend |
| MCP stdio round trip: ping / mock click | T1 | 9.1 µs / 17.1 µs | mock backend, JSON-RPC over pipes |
| MCP `screenshot` of the mock frame (JPEG, 1280 px) | T1 | 7.0 ms | mock backend |
| Construct `system_backend()` in a fresh process | cold | 29 ms | live OS |
| Whole process per call: no-op / cursor / window list | T2 | 6.8 ms / 35 ms / 53 ms | `cu-bench __once`, standing in for the `cu` CLI |

Token counts are `cu-observe`'s heuristic estimate, not a provider tokenizer. The same document
records a finding from that run: without Screen Recording, `ScreenCapture::displays()` returned
an empty list rather than the displays or `PermissionDenied`, so the display rows of the report
are empty.

### Image encoding

Source: [crates/cu-image/BENCHMARKS.md](crates/cu-image/BENCHMARKS.md). Apple M5 Pro, macOS
26.6, release profile, 2026-11-29; load average 19.5 to 23.5 on 15 cores during the run shown.
Input is a deterministic synthetic Retina desktop, not a real screenshot. Whole post-capture
pipeline with a reused `Encoder` (optional downscale, pixel conversion, compression, base64,
`data:` URL), best / median in ms:

| BGRA frame to `data:` URL | 2560x1600 | 5120x2880 |
| --- | ---: | ---: |
| PNG, native size | 2.02 / 3.19 | 6.18 / 9.63 |
| JPEG q80, native size | 2.95 / 4.41 | 12.5 / 17.1 |
| PNG, `Fit::POINTS` (2x box downscale) | 1.11 / 1.43 | 3.02 / 5.54 |
| JPEG q80, `Fit::POINTS` | 1.04 / 1.61 | 3.30 / 5.50 |
| JPEG q80, `Fit::CLAUDE` | 2.87 / 4.61 | 4.64 / 6.87 |

### Text recognition

Source: [crates/cu-ocr/BENCHMARKS.md](crates/cu-ocr/BENCHMARKS.md). Apple M5 Pro, macOS 26.6.
The corpus is UI text drawn into memory with CoreText with ground truth, so nothing touches the
screen and no permission is needed; the machine was shared with other agents throughout (1-minute
load average roughly 7 to 13 on 15 cores), and latencies are the best of several runs. Per
2560x1600 frame:

| Configuration | Best ms | Character accuracy | Labels found |
| --- | ---: | ---: | ---: |
| Fast, native pixels (the default) | 46 | 95.0% | 96.8% |
| Accurate, native pixels | 232 | 97.2% | 93.7% |
| Hybrid (`OcrOptions::hybrid()`) | 286 | 99.5% | 100.0% |
| `TextTracker`, unchanged frame | 0.5 to 2 | as its level | as its level |
| `TextTracker`, one label changed (fast) | 5 to 20 | as its level | as its level |

### Other measurements

Several crate READMEs carry their own tables, each with the conditions it was taken under:
[`cu-apps`](crates/cu-apps/README.md) (window and app queries, read-only),
[`cu-ax`](crates/cu-ax/README.md) (in-process only: the process reading its own AppKit UI),
[`cu-capture`](crates/cu-capture/README.md) (the benches that need no permission),
[`cu-mcp`](crates/cu-mcp/README.md#testing-and-benchmarks) (server latency against the mock) and
[`cu-cli`](crates/cu-cli/README.md#startup-time) (process start). They are not repeated here.

## Building and testing

The workspace declares `rust-version = "1.88"`. The real backends target macOS, Windows and Linux/X11
([Windows setup](docs/windows.md#building-and-running), [Linux setup](docs/linux.md)).
Linux uses a persistent local Python helper; native Wayland and bundled Linux OCR are not supported.

```sh
cargo build --workspace
cargo test --workspace      # never injects input; live tests are ignored and gated
scripts/check.sh            # the checks CI runs
scripts/doctest-docs.sh     # compiles and runs the Rust examples in this file and docs/*.md
```

Tests that would inject real input or control real apps are `#[ignore]`d and also require
`CU_LIVE_TESTS=1`; CI never sets it. See [docs/contributing.md](docs/contributing.md) for the
toolchain, the CI jobs, benchmarks, live tests and commit conventions.

## macOS permissions

macOS gates these capabilities behind per-application privacy (TCC) permissions, granted in
**System Settings > Privacy & Security**. The permission belongs to the *responsible process*:
the terminal you launch from, your app bundle, or the daemon binary, not to this library.

| Permission | Needed for |
| --- | --- |
| Screen Recording | Capturing pixels, and reading other apps' window titles. |
| Accessibility | Reading the accessibility tree, performing element actions, and posting synthetic mouse and keyboard events. |
| Input Monitoring | Only for observing the user's own input (for example the kill-switch watcher's event-tap mode). |
| Automation | Only if a component sends Apple Events to another app; asked per target app. |

A missing permission is reported as `Error::PermissionDenied(Permission::…)`; nothing prompts
in a loop and tests skip rather than fail. [docs/permissions.md](docs/permissions.md) covers how
to grant each permission to a terminal, an app bundle or a daemon, and how absence is detected.

## Linux

Linux/X11 is now a first-class system backend: `Computer::new()`, `cu mcp` and `cu session`
use the existing benchmark-tested X11/AT-SPI implementation through a persistent local helper.
No OSWorld VM or HTTP server is needed for local use. [Linux setup](docs/linux.md) covers
Python dependencies, desktop requirements, the capability matrix and verification limits.
Native Wayland and bundled OCR are not supported yet.

For a remote benchmark VM, connect your existing harness directly:

```sh
cu --osworld http://127.0.0.1:15000 mcp
cu --osworld http://127.0.0.1:15000 --vnc 127.0.0.1:15900 session
```

Keep the process alive across steps to reuse connections, helper state and buffers.

## Windows

The same crates, types and `system_backend()` run on Windows 10 (1903+) and 11. Each platform
crate has a `windows/` module next to its `macos/` one; frontends are unchanged.
[docs/windows.md](docs/windows.md) covers the architecture, the coordinate model, UIPI and
elevation, the key mapping (`cmd` is Ctrl), building with the MSVC or GNU toolchain, and the
MCP configuration for Claude Desktop and Claude Code.

| Capability | macOS | Windows |
| --- | --- | --- |
| Screen capture | ScreenCaptureKit streams | DXGI Desktop Duplication (dirty rects), Windows.Graphics.Capture for windows, GDI fallback |
| Input | CGEvent | batched `SendInput`; `PostMessage` for background windows |
| Accessibility | AXUIElement | UI Automation with cache requests (AX role names) |
| Apps and windows | NSWorkspace, CGWindowList, AX | Win32 window list, shell launch, WinEvent hooks |
| OCR | Vision | Windows.Media.Ocr |
| Change events for waits | capture stream, AXObserver, workspace notifications | dirty rects, UIA events, WinEvent hooks |
| Permissions | TCC grants (Screen Recording, Accessibility) | none to grant; UIPI blocks elevated windows unless the agent is elevated |
| Kill switch | HID poll or listen-only event tap | `GetAsyncKeyState` poll or low-level hooks |
| Daemon transport | Unix socket | AF_UNIX socket with SID checks |
| Verified on real hardware | read paths (one session) | not yet: unit tests and live tests on CI runners only |

Other unsupported systems compile, and their system backend returns `Error::Unsupported`.

## Open items

- **Real-OS validation is partial.** Capture and accessibility reads have run on a real screen
  (one session; one live test failing in each of `cu-capture` and `cu-ax`, being fixed). Input
  delivery and app launch, quit and focus have not been run. The checklist is
  [`crates/cu-apps/VALIDATION.md`](crates/cu-apps/VALIDATION.md); the live benchmark procedure
  is [`docs/benchmarks/RUNBOOK.md`](docs/benchmarks/RUNBOOK.md).
- **The licence has not been chosen.** Until the owner adds one, no licence is granted for this
  code, and the workspace crates carry no `license` field. Note that
  `bindings/python/pyproject.toml` (`MIT OR Apache-2.0`) and `bindings/node/package.json`
  (`MIT`) currently carry licence strings; the owner has not confirmed either.
- **Nothing is published**: no crates.io, PyPI or npm release, and no release automation.
- **Performance on the real paths is unmeasured**, and no comparison with other tools has been
  run.

## Documentation

- [docs/status.md](docs/status.md): per crate, what is verified and what is not
- [docs/ci-status.md](docs/ci-status.md): the CI jobs and their current state
- [docs/architecture.md](docs/architecture.md): layering, data flow, threading, latency, testing
- [docs/permissions.md](docs/permissions.md): TCC permissions and how to grant them
- [docs/linux.md](docs/linux.md): Linux/X11 setup, harness connections, capabilities and limitations
- [docs/windows.md](docs/windows.md): the Windows backends, coordinates, UIPI, keys, building
- [docs/contributing.md](docs/contributing.md): toolchain, build, test, bench, live tests, commits
- [docs/benchmarks/README.md](docs/benchmarks/README.md): benchmark results and methodology
- [docs/research/landscape.md](docs/research/landscape.md): survey of existing computer-use tools
- [docs/research/benchmarks.md](docs/research/benchmarks.md): benchmark design
- [AGENTS.md](AGENTS.md): rules for automated agents working in this tree
