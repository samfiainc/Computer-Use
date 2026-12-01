# Status: what is verified and what is not

This page says, for every crate, binding and the fixture app, what has been verified and how,
what has not and why, and which document that statement comes from. It is compiled from the
crates' own documents (README, `BENCHMARKS.md`, `THREAT_MODEL.md`, `SECURITY.md`,
`PROVIDERS.md`, `VALIDATION.md`) and, where a crate has no such document, from its crate-level
rustdoc and the headers of its test files. Where those sources do not say, the cell reads
"not stated"; nothing here is inferred beyond what they say.

For whether the checks currently pass in CI, see [ci-status.md](ci-status.md). This page is
about what the checks cover, not about whether they are green today.

## The overall picture

- **For most of development the environment had no Screen Recording and no Accessibility
  permission**, the screen was often locked, and injecting input on the development machine
  was not allowed. The crates' own documents, which the tables below quote, were written in
  that state.
- **Both permissions have since been granted, and the read paths have run for real.**
  ScreenCaptureKit capture and cross-process accessibility reads executed on a real screen in
  the first read-only run,
  [the permissions report](benchmarks/results/2026-11-29-mac17-9-macos26.6-permissions/REPORT.md)
  (one session, loaded machine). On that machine `cu-capture`'s live read-only tests passed 16
  of 17 and `cu-ax`'s 13 of 14; both failures are being fixed. Where a row below still says a
  capture or cross-process read "has never run", that is the crate document speaking and it is
  out of date on that point.
- **Still not executed: real input delivery** (mouse, keyboard, accessibility actions) **and
  launching, quitting or focusing applications.** Tests that do those are `#[ignore]`d and
  also require `CU_LIVE_TESTS=1`. CI never sets it, and they have not been run.
- **GitHub's hosted runners also execute some real-OS paths**, which was not expected: the
  runner process holds Screen Recording, Accessibility, event posting and Input
  Monitoring on both images. Several
  tests fail there (a Vision abort on `macos-15`, timing assumptions, the in-process AppKit
  fixture). [ci-status.md](ci-status.md) lists each one.
- Everything that needs none of that has been executed throughout: unit tests, tests against
  `cu_core::mock::MockComputer`, in-process fixtures (a process reading its own AppKit UI, text
  rendered into memory, synthetic frames and sample buffers), read-only OS calls that need no
  permission, fuzz and property tests, and benchmarks on synthetic data.
- The checklist for running the rest on a permitted Mac is
  [`crates/cu-apps/VALIDATION.md`](../crates/cu-apps/VALIDATION.md) (it covers `cu-apps`,
  `cu-capture`, `cu-ax`, `cu-input` and `cu-ocr`). The live benchmark procedure is
  [`docs/benchmarks/RUNBOOK.md`](benchmarks/RUNBOOK.md).

Terms used below:

| Term | Meaning |
| --- | --- |
| mock | `cu_core::mock::MockComputer`, an in-memory computer that records input instead of sending it |
| in-process fixture | real OS code run against something the test process itself created (its own windows, a frame drawn in memory) |
| read-only OS call | a real macOS API that changes nothing: listing apps, windows and displays, checking permissions |
| live test | a test that injects input, performs an accessibility action, or launches, focuses or quits an app; gated twice, not run |

## Platform crates

| Crate | Verified, and how | Not verified, and why | Source |
| --- | --- | --- | --- |
| `cu-capture` | Routing, caching, freshness, idle-stop, back-off, reconfiguration, window-stream, composite-region, on-demand and change-notification logic, against a fake platform. The stream callback fed synthetic `CMSampleBuffer`s. Pixel-buffer handling against real `CVPixelBuffer`s, IOSurface-backed ones included. `CGImage` to frame conversion and cursor compositing on synthetic images; reading the system cursor; display enumeration; window bounds. The denied path end to end: every capture returns `PermissionDenied` without prompting. | The README says "No ScreenCaptureKit stream or screenshot has ever run"; since then streams and screenshots have run on a real screen (16 of 17 live read-only tests pass; fresh capture measured at 149 ms p50, being fixed). Listed by the README as not verified, and not yet individually confirmed: that streams start, deliver frames and stop; frame timing and latency; idle samples on an unchanged screen; a first frame on a still screen; completion-handler queues; dirty-rectangle units on scaled streams; on-demand mode on real surfaces; window streams; composited regions on real multi-display setups; the CoreGraphics fallback; the reconfiguration callback. | [README](../crates/cu-capture/README.md#verification-status) |
| `cu-input` | Planning, refusal rules, field stamping and symbol resolution, unit-tested by reading constructed events back through a recording sink. With `--features skylight`, SkyLight symbol resolution and stamping. | "None of this crate's automated tests post events." Actual delivery to real apps, on the public route and the private SkyLight route, needs the live tests against the fixture app (Accessibility, real input). | [README](../crates/cu-input/README.md) |
| `cu-ax` | Unit tests of the walker, patching and diffs (random edits), the circuit breaker, change hub, ids, registry and attribute decoding. `tests/inprocess.rs` drives the real AX code path against windows the test process owns. `tests/live.rs` reads Finder, the Dock and the frontmost application when permitted, and skips otherwise. The stub builds on a non-macOS target. | The README says cross-process reads need the Accessibility permission and "cross-process numbers ... have not been taken yet"; since then they have run (13 of 14 live read-only tests pass; Finder tree numbers in the permissions report). The in-process window fixture could not be re-measured for the latest pass because the screen was locked (menus stayed readable). Writes to other applications (`perform_action`, `set_value`, `focus`, `enable_enhanced_ui`) are live tests. | [README](../crates/cu-ax/README.md) |
| `cu-apps` | Unit tests over JSON fixtures, including real macOS 26 two-display and locked-screen window lists with names anonymised. Read-only live tests that list apps and windows, check permissions, and spawn `/bin/sleep` to check that process launch and exit are observed. | Launching, focusing, moving or quitting anything: those tests are live tests. Other apps' window titles need Screen Recording. `caveats(permission)` marks each version-specific behaviour as documented, measured or unverified. | [README](../crates/cu-apps/README.md), [VALIDATION](../crates/cu-apps/VALIDATION.md) |
| `cu-ocr` | Latency and accuracy of every recognition option, measured with the real Vision framework on UI text drawn into memory with CoreText, with ground truth (nine Latin-script screens, four non-Latin). `tests/live.rs` checks that known rendered text is recognised at the right global coordinates. No permission is needed for either. | Recognition of frames captured from a real screen: "nothing touches the screen" in the corpus. Otherwise not stated. | [BENCHMARKS](../crates/cu-ocr/BENCHMARKS.md) |

One contradiction between documents, not resolved here: the `cu-capture` README lists display
enumeration as verified without the permission, while the benchmark run recorded that, without
Screen Recording, `ScreenCapture::displays()` returned an empty list to the benchmark process
instead of the displays or `PermissionDenied`
([docs/benchmarks/README.md](benchmarks/README.md)).

## Core and service crates

These crates are platform-free: they work on `cu-core` types and a `cu_core::Backend`.

| Crate | Verified, and how | Not verified, and why | Source |
| --- | --- | --- | --- |
| `cu-core` | No status document. Unit tests in `src/`; its mock is what every other crate's tests run against. | Not stated. | [crate docs](../crates/cu-core/src/lib.rs) |
| `cu-image` | Encoders, scaling, conversion, diffing, annotation and decoding benchmarked on a deterministic synthetic Retina desktop at 2560x1600 and 5120x2880; tests under `tests/` for allocation limits and robustness. | Real screenshots were deliberately not used ("screen contents must not leave the machine or enter the repository"); the document notes real desktops with large flat areas compress better than its frame, and photo- or video-heavy ones worse. Numbers were taken on a machine that was not idle. | [BENCHMARKS](../crates/cu-image/BENCHMARKS.md) |
| `cu-query` | `tests/docs.rs` keeps the selector reference honest (the diagnostics it quotes and the behaviours it promises); `tests/differential.rs` checks every evaluation path against the others; there are also parser, fuzz, hostile-input and oracle test files. All on fixture trees and the mock. | Not stated. | [SELECTORS](../crates/cu-query/SELECTORS.md) |
| `cu-observe` | No status document. Golden tests (`tests/golden`) over the bundled hand-built fixtures (Finder, Safari, Settings, Electron) and unit tests; the crate docs give the fixture size reductions recorded in `tests/golden/sizes.txt`. | Not stated. Token counts are a heuristic estimate, not a provider tokenizer. | [crate docs](../crates/cu-observe/src/lib.rs) |
| `cu-wait` | No status document. Unit tests in `src/` against the mock; time comes from an injectable clock (`ManualClock`) so waits are deterministic in tests. | Not stated. The crate docs say everything works by polling a backend unless a platform crate attaches a `ChangeSource`. | [crate docs](../crates/cu-wait/src/lib.rs) |
| `cu-safety` | Every attack listed under "Attacks tried" has a test in `tests/bypass.rs` or `tests/guard.rs` that goes through the public `cu_core::Backend` surface, on the mock. The defaults and every preset lint free of dangers. | Residual risks R1 to R9 are documented, among them: a last-microsecond race between re-validation and delivery; deny lists weaker than allow lists; the clipboard; heuristic detection of sensitive contexts. Without Screen Recording, title-based rules fail open; without Accessibility, secure-field detection fails open. Behaviour in front of real applications is not stated. | [THREAT_MODEL](../crates/cu-safety/THREAT_MODEL.md), [README](../crates/cu-safety/README.md) |
| `cu-record` | No status document. Test files for recording, replay, storage, privacy, hostile files, image codecs, golden outputs and the viewer, on the mock and fixtures. Readers treat files as untrusted input with bounded sizes. | Not stated. Encryption at rest is deliberately not implemented. | [crate docs](../crates/cu-record/src/lib.rs) |

## Frontends

| Crate | Verified, and how | Not verified, and why | Source |
| --- | --- | --- | --- |
| `computer-use` | No status document. `tests/facade.rs` exercises every facade method over the mock; `tests/layers.rs` covers the layers; `tests/live.rs` is read-only smoke tests against the real machine that skip when the permission they need is not granted. The Rust examples in the top-level README and `docs/*.md` are compiled and run against the mock by `scripts/doctest-docs.sh`. | Not stated by the crate. Its real-machine behaviour is that of the platform crates above. | [crate docs](../crates/computer-use/src/lib.rs) |
| `cu-cli` | `cargo test -p cu-cli` runs the built binary with `--mock` for every subcommand, and covers stdin sessions, an MCP stdio exchange, a mock daemon on a private socket (start, status, commands through it, stop) and record, replay and report. | "No test touches the real machine." Commands against the real backend are therefore not covered by tests; otherwise not stated. | [README](../crates/cu-cli/README.md#testing) |
| `cu-mcp` | Every test runs against the mock, over in-memory pipes and real localhost sockets: wire shapes against the examples published with the specification, the opening moves of real clients, security (DNS rebinding, tokens, size limits, framing), observations, version negotiation, cancellation, and every tool against the exact events the mock records. | The header of `tests/clients.rs` says which client behaviours were verified from source or documentation and which were not: Claude Desktop, Cursor and VS Code `initialize` payloads are not documented, and which protocol version Codex requests was not verified. "Nothing touches the real machine." | [README](../crates/cu-mcp/README.md#testing-and-benchmarks), [tests/clients.rs](../crates/cu-mcp/tests/clients.rs) |
| `cu-daemon` | Deterministic mutation fuzzing of every message in both encodings and of damaged frame streams, plus mutated traffic against a live daemon (`tests/fuzz.rs`); hostile bytes, connection limits, socket permissions, single instance, stale shared memory, TCP token handling (`tests/robustness.rs`); slow-reader isolation and caps (`tests/features.rs`); symlink and permission handling in `src/net.rs` unit tests. | "Not defended", by design: same-user processes are trusted completely; no per-application access control; no TLS on the TCP transport; some denial-of-service and input-lock fairness cases. Operation with a real backend behind it is not stated. | [SECURITY](../crates/cu-daemon/SECURITY.md), [PROTOCOL](../crates/cu-daemon/PROTOCOL.md) |
| `cu-agent` | Provider schemas (Anthropic, OpenAI, Gemini) read from the providers' official documentation on 2026-11-29, with a second independent pass the same day against the documentation and the providers' open-source type definitions. Tests run on fixtures and the mock. | "No model API was called and no API key was used." Each provider section has a "Not verified / our choice" list for what the code relies on that the documentation does not state. | [PROVIDERS](../crates/cu-agent/PROVIDERS.md) |
| `cu-ffi` | `cargo test -p cu-ffi` fails if the checked-in header is stale, if a `#[no_mangle]` function is missing from it, or if an example no longer builds as strict C11, C++17, Swift or Go. The examples run against the mock. | Not stated. The examples do not touch the real machine. | [README](../crates/cu-ffi/README.md) |
| `cu-bench` | The non-live suite ran once (2026-11-29, heavily loaded machine): encoders, observation, selectors, input planning, daemon and MCP round trips, process spawn, cold starts, read-only OS queries, Vision OCR on a synthetic frame. | "Not yet measured (need permissions or live input)": every capture number, every AX number, every input-to-effect latency and stale rate, and every other tool except two process-spawn floors. The live scenarios drive the fixture app with real input and have not been run. | [docs/benchmarks/README.md](benchmarks/README.md) |

## Bindings and fixture app

| Component | Verified, and how | Not verified, and why | Source |
| --- | --- | --- | --- |
| `bindings/python` | The pytest suite runs against `Computer.mock()` and a mock-backed in-process daemon (`MockDaemon`): "every test runs against the in-memory mock; nothing touches the real Mac". The overhead benchmark also runs on the mock. | Not stated. The real backend (`Computer()`) is not exercised by the suite. | [README](../bindings/python/README.md), [tests/conftest.py](../bindings/python/tests/conftest.py) |
| `bindings/node` | `npm test` "runs entirely against an in-memory mock"; `npm run typecheck` compiles `test/types.ts` against the published typings. "The test suite and benchmark use the mock only." | Not stated. Not published to npm; the prebuilt-binary packaging layout exists but "nothing here has been published". | [README](../bindings/node/README.md) |
| `testapp/` | `testapp/smoke.sh` builds the app, launches it in the background, checks the socket protocol and quits; it also reports drift between the layout tables and the app. CI builds the bundle and verifies its signature but never launches it. | Whether the smoke script has been run is not stated. Known limitations: mouse events inside open menus are not journaled; the popover has not been tested in offscreen mode; differences between accessibility frames and view frames are not measured. The live tests and live benchmarks that drive it have not been run. | [README](../testapp/README.md), [PROTOCOL](../testapp/PROTOCOL.md) |

## Discrepancies between documents

Found while compiling this page, and left for the owners of the documents:

- Display enumeration without Screen Recording: `cu-capture` README against the benchmark
  finding (described under [Platform crates](#platform-crates)).
- The Python binding's README says building needs "Rust 1.85+"; the workspace declares
  `rust-version = "1.88"`.
- The `cu-mcp` README says the binary that connects it to the real backends "lives in another
  crate" and uses a placeholder path `/usr/local/bin/cu-mcp`; that binary is `cu mcp` from
  `cu-cli`. The same README says `cu-wait` "had not published an API when this was written".
- `docs/benchmarks/README.md` says `cu-bench __once` stands in for the `cu` CLI "until that
  binary exists"; the binary exists now, and the `cu-cli` README has its own start-up table.

## Open items

- Real-OS validation: run [`crates/cu-apps/VALIDATION.md`](../crates/cu-apps/VALIDATION.md) and
  [`docs/benchmarks/RUNBOOK.md`](benchmarks/RUNBOOK.md) on a permitted Mac and record the
  results.
- The licence has not been chosen. The workspace crates carry no `license` field, and licence
  checking in `cargo-deny` is switched off. `bindings/python/pyproject.toml`
  (`MIT OR Apache-2.0`) and `bindings/node/package.json` (`MIT`) currently carry licence
  strings that the owner has not confirmed.
- Nothing is published to crates.io, PyPI or npm.

## Linux/X11 support

`cu-linux` promotes the OSWorld X11/AT-SPI backend to local use through a persistent Python
helper. The facade selects it on Linux, and the CLI accepts explicit OSWorld/VNC harness
connections. [Linux setup and limits](linux.md) lists dependencies, unsupported Wayland/OCR,
and the isolated read-only integration check. Unit and fake-transport tests do not establish
input delivery on real desktops; the Xvfb smoke test exercises reads only.
