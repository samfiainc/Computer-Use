# CI status

What each CI job does, what is kept out of the blocking steps on GitHub's hosted runners and
why, and the failures that come from crate code and cannot be fixed from the workflow. For how
to run the same checks locally see [contributing.md](contributing.md); for what the tests cover
see [status.md](status.md).

Last full run this page describes: see [Current state](#current-state). Main moves every few
minutes while several agents push, so a push-triggered run is usually cancelled by the next
push; the runs referred to here were started by hand (`gh workflow run CI`). Pushes do not
cancel a dispatched run, and neither does a later dispatch: it waits until the running one
finishes (and is itself replaced if a third is dispatched meanwhile).

## Toolchains

| Name | Value | Where |
| --- | --- | --- |
| Pinned (`RUST_PINNED`) | 1.98.1 | every blocking job in `ci.yml`, and `bench.yml` |
| Minimum (`RUST_MSRV`, `rust-version`) | 1.88 | the `msrv` job; root `Cargo.toml` |
| Latest stable | whatever is current (1.100.1 at the time of writing) | the advisory `latest stable` job |

The blocking jobs do not follow `stable`. When they did, a new Rust release turned `main` red
on commits that had changed nothing (that is how CI was failing at the start of this wave:
1.100 deprecated `fetch_update`). The pin is bumped deliberately, after the advisory job is
clean.

**The minimum is 1.88, not the 1.80 the manifest used to declare.** It is set by dependencies
in `Cargo.lock`, not by this code: `proptest` 1.12 needs 1.88 (tests in `cu-agent`, `cu-image`),
`jpeg-encoder` 0.7.1 needs 1.87 (a normal dependency of `cu-image` and `cu-mcp`), `criterion`
0.8 needs 1.86 (benches). `cargo +1.88.0 check --workspace --all-targets --locked` passes
locally and in the `msrv` job. Still open: `bindings/python/Cargo.toml` and
`bindings/node/Cargo.toml` declare `rust-version = "1.80"`, and `bindings/python/README.md` says
"Rust 1.85+"; both should say 1.88.

Raising `rust-version` switched on four clippy lints that suggest APIs 1.80 did not have
(`as_chunks`, `is_none_or`, `is_multiple_of`, `repeat_n`). They fired at about sixty sites, so
the clippy step allows exactly those four (`MSRV_LINTS` in `ci.yml`, mirrored in
`scripts/check.sh`). `cu-core` and `cu-ax` have already been cleaned up. Still tripping them at
the last look: `cu-image` (29 sites, mostly `chunks_exact(4)`), `cu-observe` (8), `cu-daemon`
(7), `cu-record` (7), `cu-query` (5), `cu-safety` (3), `cu-capture` (2). Remove a lint from
`MSRV_LINTS` once nothing trips it.

## Lock files

`Cargo.lock` is committed and every cargo invocation in CI uses `--locked`. A manifest change
pushed without its lock file therefore fails every job with "cannot update the lock file ...
because --locked was passed". Fix: `scripts/refresh-lock.sh`, then commit `Cargo.lock`. The
script resolves against a clean export of `HEAD`; in a checkout shared by several agents a
plain `cargo metadata` would resolve against other people's uncommitted manifests and produce a
lock file that does not match what is committed (this happened during this wave).

The two bindings are separate packages with their own lock files, which go stale whenever a
workspace crate they depend on gains a dependency. maturin and napi-rs both run cargo without
`--locked`, so those jobs build first and check `git diff --exit-code -- Cargo.lock` as their
last step: the tests still run, and the job still fails on a stale lock.
`scripts/refresh-lock.sh --all` refreshes all three.

## Jobs

`ci.yml`, on every push to `main`, pull request and manual dispatch:

| Job | Runner | Blocking | What it checks |
| --- | --- | --- | --- |
| rustfmt | ubuntu-24.04 | yes | `cargo fmt --check` for the workspace and for each binding |
| macos-26, macos-15 | each | yes | clippy with warnings denied, then the tests (see below) |
| rustdoc | macos-26 | yes | `cargo doc --workspace --no-deps --keep-going`, warnings denied |
| docs examples | macos-26 | yes | `scripts/doctest-docs.sh`: the Rust blocks in `README.md` and `docs/*.md` |
| linux (X11 and harnesses) | ubuntu-24.04 | yes | Workspace check; Linux/facade/CLI/MCP unit tests and clippy; minimal feature builds; isolated read-only Xvfb/GTK capture and AT-SPI check (`scripts/linux-smoke.sh`) |
| msrv | macos-26 | yes | `rust-version` equals `RUST_MSRV`, and everything type-checks on it |
| latest stable (advisory) | macos-26 | no | clippy on current stable, with no allow-list |
| cu-ffi (header drift, C example) | macos-26 | yes | the checked-in C header matches the Rust source; the C example builds and runs on the mock |
| python binding (3.11, 3.13 on macOS; 3.13 on Linux) | macos-26, ubuntu-24.04 | yes | maturin wheel, installed, `pytest` on the mock; lock file |
| node binding | macos-26, ubuntu-24.04, Node 22 | yes | addon build, generated typings drift, tests, typecheck; lock file |
| fixture app (macos-26, macos-15) | each | yes | `testapp/build.sh --force`; the bundle is complete and signed. Never launched. |
| windows-latest | windows-latest | yes | clippy, then the tests under cargo-nextest (profile `ci-windows` in `.config/nextest.toml`) minus `HOSTED_SKIP`, and doc tests |
| windows (cross clippy from linux) | ubuntu-24.04 | yes | clippy for `x86_64-pc-windows-gnu` |
| windows-latest live tests (advisory) | windows-latest | no | the `#[ignore]`d live tests, with `CU_LIVE_TESTS=1`, on the throwaway runner's desktop |
| windows-latest end to end through MCP (advisory) | windows-latest | no | `cu mcp` driven over stdio against Notepad, then a latency benchmark |
| python binding (3.13, windows-latest), node binding (windows-latest) | windows-latest | no | the same binding suites on Windows |

`audit.yml`, weekly and whenever a manifest, a lock file or `deny.toml` changes: `cargo deny
check` for `advisories` and for `bans sources`, on the workspace and on each binding, with
`--locked`. Licences are not checked because the project has not chosen one. `bench.yml` is
manual only.

All jobs use a read-only token (`contents: read`), actions pinned to commit SHAs (Dependabot
keeps them current), `persist-credentials: false`, and per-ref concurrency with cancellation
(except that a manually dispatched CI run is never cancelled once started). Workflow inputs
reach scripts through `env:`, never by `${{ }}` interpolation into `run:`. The one tool
downloaded outside an action, cargo-nextest for the Windows jobs, is installed by
`scripts/ci-install-nextest.sh` at a pinned version with its SHA-256 checked; Dependabot does
not see it, so bump it by hand there.
`CU_LIVE_TESTS` is never set, and every job that runs tests fails if it finds it set.

## What hosted runners are, and what that broke

The tests were written on a machine with no Screen Recording and no Accessibility permission,
on the assumption that CI would be the same. It is not. `cu permissions`, run as an advisory
step on both images, prints:

```text
screen-recording  granted
accessibility     granted
post-events       granted
input-monitoring  granted
```

So on GitHub's `macos-26` and `macos-15` images the "skip when the permission is missing"
branches are not taken: real ScreenCaptureKit capture, real accessibility reads and real Vision
OCR execute, against a virtual display, on a slow and noisy virtual machine. No test injects
input or controls an app (those are `#[ignore]`d and need `CU_LIVE_TESTS=1`). This is useful
coverage that nobody planned for, and it found the failures below.

The blocking test steps leave these out; **every one of them still runs in the same job as an
advisory step** (`continue-on-error`), so its current state is visible on each run:

| Test | Where it fails | What happens | Kind | What would fix it |
| --- | --- | --- | --- | --- |
| `cu-ocr` `tests/live.rs`, `tests/ui.rs` (whole targets) | macos-15 | The process aborts: `Swift/SwiftNativeNSArray.swift:77: Fatal error: Array index out of range` (SIGTRAP), after `IOServiceMatching failed for: AppleM2ScalerParavirtDriver`. Passes on macos-26. | crash in or under Vision | Unknown whether the fault is Vision's on that image or ours. The message is what a Swift-bridged `NSArray` produces when indexed past its count, so the first thing to check is every index into an array Vision returns (`crates/cu-ocr/src/vision.rs`: results, `topCandidates`, box arrays) against its `count`. If the trap is inside Vision, detect the paravirtualised GPU and return `Error::Unsupported`. |
| `computer-use` `tests/live.rs`: `observe_never_fails`, `event_sources_come_up_on_the_first_settle`, `repeated_text_searches_reuse_the_tracker` | macos-15 | Same abort, reached through `observe()` and text search on the real screen. A test named "never fails" takes the process down. | same crash | Same as above. Until then `observe()` cannot honour its contract on that image. |
| `cu-ax` `tests/inprocess.rs` (no libtest harness, so the whole target) | both | macos-15: `inprocess.rs:139` panics with the OK button's frame `Rect { x: 226, y: 607, width: 88, height: 20 }`; the test wants about 100x30 at x = window + 20. macos-26: `support/rich.rs:521` (a patched snapshot differs from a fresh walk) and, in an earlier run, `rich.rs:230` (`AXLayoutChanged` re-walked 15,605 nodes in 3.5 s instead of patching). | assumptions about AppKit control metrics, and notification timing | Derive the expected button frame from the control's own `frame` instead of constants (control metrics differ between macOS 15 and 26). Give the patch-versus-walk assertions a retry or a longer pump on slow machines, or accept `Walked` when the walk exceeded the deadline. |
| `cu-capture` lib: `engine::tests::captures_keep_a_stream_from_idling_out` | both, every run | `engine_tests.rs:660`: a 40 ms idle deadline against 15 ms sleeps; one sleep overshoots on a VM. Fails even when run alone. | wall-clock timing | Inject the clock, or widen the ratio (for example 500 ms idle against 15 ms sleeps). |
| `cu-capture` lib: `engine::tests::a_stream_that_never_confirms_an_unchanged_screen_is_not_waited_on_for_long` | macos-15 | `engine_tests.rs:1060`: an elapsed-time bound, exceeded (170 on the left of the assertion). | wall-clock timing | Same. |
| `cu-capture` `tests/capture.rs`: `macos::live_fresh_capture_reflects_the_time_of_the_call` | macos-15 | Real capture ran (45 frames received, 18 idle frames), but 2 of 20 fresh captures fell back to one-shots and the worst took 235 ms; the test wants 0 fallbacks and under 250 ms. | real capture, timing | Related to the fresh-capture latency already being worked on (149 ms p50 on real hardware). Assert on behaviour, and report the latency instead of bounding it. |
| `cu-ax` lib: `walk::tests::slow_sources_are_pipelined` | macos-15, intermittent | `walk.rs:1526`: wants 4 threads more than twice as fast as 1; got 565 ms against 1.118 s (1.98x) on a 3-core VM. | wall-clock timing | Compare against a looser ratio, or count concurrent fetches instead of timing them. |
| `cu-record` `tests/replayer.rs`: `speed_step_pause_and_cancel` | both | `replayer.rs:176`: a 10x replay of 200 ms must finish in under 150 ms; took 335 ms. | wall-clock timing | Inject the sleep function and assert on requested delays. |
| `computer-use` `tests/step.rs`: `the_kill_switch_stops_a_step` | macos-15, once | `step.rs:324`: expects the kill switch to land after the first action and before the last. | race | Trip the switch from inside the mock's first action instead of from a timer. |
| `cu-cli` `tests/cli.rs`: `doctor_guides_and_bench_passes_through` | both, every run | `cli.rs:536`: `cu bench` with `PATH` set to a directory holding a fake `cu-bench` script returns exit 1 and no output; the test wants the script's exit code 42 and its output. Passes on the development Mac. | environment | Not diagnosed. Print stderr in the assertion; the likely suspects are how `cu bench` locates and executes the helper when `PATH` holds nothing else. |

New timing-sensitive tests were still landing while this was written (three of the rows above
did not exist at the start of the wave). The mechanism for adding one: put its name in
`HOSTED_SKIP` in `ci.yml` and in the matching advisory step, and add a row here. Better: do not
assert on wall-clock time in a test that is not `#[ignore]`d.

## Failures that need a change in a crate

These keep a blocking job red and cannot be fixed from the workflow.

### rustdoc (warnings denied)

| Location | Error | Minimal fix |
| --- | --- | --- |
| `crates/cu-bench/src/lib.rs:9` | `` `env` is both a module and a macro `` | write ``[`mod@env`]`` |
| `crates/cu-bench/src/settle_sim.rs:25` | unresolved link to `crate::model` (seen in one run; may already be fixed) | link an item that exists, or use plain backticks |
| `crates/cu-query/src/locator.rs:37` | public documentation for `Locator` links to private item `self` (the `locator` module is private) | replace `[module docs](self)` with plain text, or move the module docs onto `Locator` |
| `crates/cu-observe/src/fixtures/shapes.rs:528` | redundant explicit link target | ``[`electron`](super::electron)`` becomes ``[`electron`]`` |
| `crates/cu-ffi/bridge/src/events.rs:121` (`cu-bridge`) | public documentation for `close` links to private item `EventStream::SLICE` | plain backticks, or make the constant `pub` |

Reproduce: `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --keep-going`.
None of these depends on the toolchain version; rustdoc had simply never been run with
warnings denied on the whole workspace.

### Python binding on 3.11

`bindings/python/tests/test_buffer_protocol.py:15` uses `inspect.BufferFlags`, which exists
from Python 3.12, so collection fails on 3.11 with `AttributeError`. The wheel declares
`requires-python >= 3.11` and is tagged abi3-py311. The 3.13 job passes. Minimal fix: define
the flag constants in the test when `inspect.BufferFlags` is missing, or skip that module below
3.12; or raise the floor to 3.12 if 3.11 is not meant to be supported.

### Node binding

- `npm test` is `node --test test/`, which Node 22 rejects (`MODULE_NOT_FOUND`: it takes the
  directory for a module). CI runs `node --test "test/*.test.mjs" "test/*.test.cjs"` instead.
  Minimal fix in `bindings/node/package.json`: the same glob in the `test` script. Until then
  `engines: node >= 18.17` is not true of the test script.
- `test/workers.test.mjs:135`, "however a worker ends, the views it held are released", failed
  once on Node 22 with `worker failed on purpose` and passed on the next run. It depends on when
  a terminated worker's environment is torn down. If it recurs: wait for the view count to
  reach the baseline with a deadline instead of asserting it after a fixed settle.

### Latest stable (advisory, not blocking)

On 1.100.1, beyond the four MSRV lints above:

| Location | Lint | Minimal fix |
| --- | --- | --- |
| `crates/cu-mcp/src/transport/pool.rs:26`, `crates/cu-safety/src/rate.rs:143`, `crates/cu-ax/src/walk.rs:591` | `deprecated`: `fetch_update` was renamed `try_update` | `#[allow(deprecated)]` on the statement with a note; `try_update` is newer than the minimum toolchain, so it cannot be adopted yet |
| `crates/cu-observe/src/crops.rs:230` | `clippy::needless_range_loop` | `for (y, row) in self.covered.iter().enumerate()` |

These must be fixed before `RUST_PINNED` can move past 1.98.

## Root manifest

`[workspace.dependencies]` now also offers every sibling crate that something depends on, and
the third-party dependencies that more than one crate declares with the same version
requirement. No crate manifest was changed; these crates could adopt the entries
(`name.workspace = true`, plus their own `features` / `optional`):

| Entry | Crates that could adopt it |
| --- | --- |
| `cu-image` | computer-use, cu-agent, cu-bench, cu-cli, cu-ffi, cu-mcp, cu-record, cu-wait |
| `cu-observe` | computer-use, cu-agent, cu-bench, cu-cli, cu-ffi, cu-mcp |
| `cu-query` | computer-use, cu-bench, cu-cli, cu-ffi, cu-mcp, cu-wait |
| `cu-daemon` | computer-use, cu-bench, cu-cli, cu-ffi |
| `cu-apps`, `cu-mcp`, `computer-use` | cu-bench, cu-cli; computer-use for the first two; cu-ffi for the facade |
| `cu-capture`, `cu-input`, `cu-ocr` | computer-use, cu-bench |
| `cu-record`, `cu-safety` | computer-use, cu-cli |
| `cu-ax`, `cu-agent`, `cu-wait` | computer-use (and whichever crates took `cu-wait` during this wave) |
| `libc = "0.2"` | cu-apps, cu-ax, cu-bench, cu-daemon |
| `block2 = "0.6"` | cu-apps, cu-ax, cu-capture |
| `objc2 = "0.6"` | cu-apps, cu-ax, cu-capture, cu-ocr (cu-input turns default features off, which a workspace entry with defaults on cannot express; it would stay as it is) |
| `png = "0.18"`, `jpeg-encoder = "0.7"` | cu-image, cu-mcp |
| `proptest` (`default-features = false`, `std`) | cu-agent, cu-image |
| `xxhash-rust = "0.8"` | cu-ocr, cu-record (both add `features = ["xxh3"]`) |

Not offered, because the users disagree on the version: `criterion` (0.5 in thirteen crates,
0.8 in computer-use, cu-capture, cu-image, cu-input and cu-ocr, so two copies are built) and
the `objc2-*` framework crates (`"0.3"` in cu-apps, cu-capture and cu-ocr, `"0.3.2"` in cu-ax
and cu-input; they resolve to the same 0.3.2 today). Settling both on one requirement would
let them move into the table.

## Open items

- **No licence.** The owner has not chosen one, the workspace crates carry no `license` field,
  and `cargo deny check licenses` is not run. `bindings/python/pyproject.toml`
  (`MIT OR Apache-2.0`) and `bindings/node/package.json` (`MIT`) carry licence strings that the
  owner has not confirmed.
- **The Vision abort on macos-15** is the most serious finding here: it is a process crash
  reachable from `observe()`.
- **The fixture app is built but never launched in CI.** With the permissions the runners turn
  out to have, a job that launches it and runs the live input tests against it on the runner
  (not on anyone's Mac) is now possible. It was not added: it would be the first time real
  input is injected anywhere, and that deserves a deliberate decision.

## Current state

Filled in from the last manually dispatched run; see the link for the run itself.

Run [46324532664](https://github.com/samfiainc/Computer-Use/actions/runs/46324532664)
(manual dispatch, commit `4e15dd7`, 2026-11-29):

| Job | Result | Why, if not green |
| --- | --- | --- |
| rustfmt | failed | `crates/cu-observe/tests/deep_trees.rs` was pushed unformatted; fixed by its owner in `65ede8d`, after this run started |
| macos-26 | passed | clippy, every blocking test step, and every advisory step |
| macos-15 | passed | clippy and every blocking test step; the advisory steps fail as described above |
| rustdoc | failed | the broken links listed above in `cu-bench`, `cu-bridge`, `cu-query`, `cu-observe` |
| docs examples | passed | |
| linux (compile only) | passed | |
| msrv | passed | |
| latest stable (advisory) | failed, not blocking | the lints listed above |
| cu-ffi (header drift, C example) | passed | |
| python binding (3.13) | passed | |
| python binding (3.11) | failed | `inspect.BufferFlags` in the test suite, above |
| node binding | passed | |
| fixture app (macos-26) | passed | |
| fixture app (macos-15) | passed | |

Dependency audit: all six jobs passed on run
[46324531762](https://github.com/samfiainc/Computer-Use/actions/runs/46324531762). It fails
whenever a manifest is pushed ahead of its lock file, and did so again minutes later when a
new crate (`cu-osworld`) landed; `scripts/refresh-lock.sh` and a commit of `Cargo.lock` clear
it.

So the remaining red is three things, all in crate code: five broken rustdoc links, one
Python test module that needs 3.12, and (advisory) the lints for the next toolchain bump.
