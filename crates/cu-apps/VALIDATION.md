# Validating the platform crates on a real Mac

One checklist for the owner of the machine, covering `cu-apps`, `cu-capture`, `cu-ax`,
`cu-input` and `cu-ocr`. Much of their OS-facing code was written on a terminal without Screen
Recording or Accessibility permission, often with the screen locked, so it has never run. This
file is how to run it.

The order matters. Do the steps in sequence. Each step either only reads, or says plainly what
it does to the machine:

| Part | What it does | Permissions |
| --- | --- | --- |
| [1. Preflight](#1-preflight-read-only-no-permissions) | reads session, displays, permission state | none |
| [2. Grant permissions](#2-grant-permissions) | you change System Settings | — |
| [3. Read-only checks](#3-read-only-checks) | captures frames in memory, reads accessibility trees and window lists | Screen Recording, Accessibility |
| [4. Fixture-app input tests](#4-injects-input-fixture-app-live-tests) | **posts real input** to the fixture app; one step moves your cursor | Accessibility |
| [5. Tests that act on real apps](#5-acts-on-your-real-apps-optional) | **launches, quits, presses, moves** things in your own apps | Accessibility |

Nothing in parts 1–3 injects input, performs an accessibility action, launches or focuses an
app, writes a screenshot to disk or sends pixels anywhere. Nothing in this file triggers a
permission prompt. The steps that need a permission skip with a note when it is missing.

Run everything from the repository root, in one terminal, with:

```sh
export CARGO_TARGET_DIR=target/validation
```

## 1. Preflight (read-only, no permissions)

```sh
cargo run -p cu-apps --example preflight
```

This prints the macOS version, the session state (on console, screen locked), every display,
the state of each permission, and **which app macOS attributes the permissions to**. Usually
that is the terminal or IDE that launched cargo, not the test binary, and the output says which
pane to open for it. It ends with `ready for the live steps` or with the list of what to fix.

The screen must be **unlocked** for parts 3–5. While it is locked the accessibility API
exposes no windows, capture returns the lock screen or nothing, and input goes to the lock screen.

## 2. Grant permissions

In System Settings > Privacy & Security, enable the app named by the preflight under:

* **Screen & System Audio Recording**, for `cu-capture` and other apps' window titles in `cu-apps`;
* **Accessibility**, for `cu-ax` and for posting input with `cu-input`.

Then **quit and reopen that app** (a running process keeps its old answer) and run the
preflight again until it says `ready for the live steps`. Input Monitoring is not needed.

## 3. Read-only checks

Each command reads only. Run them in this order: the earlier ones are the cheapest diagnosis
when something is wrong.

### 3.1 Apps, windows, displays (`cu-apps`)

```sh
cargo test -p cu-apps -- --nocapture
cargo bench -p cu-apps
```

These list apps, windows, Spaces and displays, check permissions, and spawn `/bin/sleep` to see
process launch and exit observed. With Screen Recording granted, other apps' window titles are
no longer empty. Compare the benchmark numbers with the table in [README.md](README.md).

### 3.2 Screen capture (`cu-capture`)

```sh
cargo test -p cu-capture --release --test capture -- --nocapture --test-threads=1
cargo bench -p cu-capture --bench capture
```

The first runs every live capture path: stream start and first frame, cached and fresh
captures, scaling, regions, one-shots, on-demand frames and borrowed views, change watching,
window streams and (with a second display) composited regions. Frames stay in memory. The menu
bar shows the screen-recording indicator while it runs. Without the permission each test prints
`skipped`; with it every test must pass. What each printed line should show, and what a deviation
means, is in the table under "Validating the live paths" in
[`cu-capture/README.md`](../cu-capture/README.md#validating-the-live-paths).

### 3.3 Accessibility (`cu-ax`)

```sh
# Unit tests, the in-process AppKit fixture (this process's own windows) and the read-only live tests.
cargo test -p cu-ax

# The in-process window fixture with numbers: two-phase reads, a 100 000-row table, sheet, popover.
cargo test --release -p cu-ax --test inprocess -- --nocapture
cargo bench -p cu-ax --bench snapshot -- inprocess

# Cross-process reads of other apps.
cargo test --release -p cu-ax --test live -- --nocapture
cargo run --release -p cu-ax --example ax_probe -- --app Finder --compare --attributes --deadline 20
cargo bench -p cu-ax --bench snapshot -- live
```

The in-process tests print a `SKIPPED` line instead of numbers when the screen is locked.
`ax_probe` only reads. Its `--watch N` option also registers observers for N seconds, which is
still read-only. More targets (the frontmost app, a browser, an Electron app) and how to read
the output are in [`cu-ax/README.md`](../cu-ax/README.md#measuring-real-applications).

### 3.4 Input construction (`cu-input`), nothing posted

```sh
cargo test -p cu-input
cargo test -p cu-input --features skylight
cargo bench -p cu-input --bench construct
```

These build real `CGEvent`s and resolve the private SkyLight symbols without posting anything.
The pasteboard tests use a private, uniquely named pasteboard, never your clipboard.

### 3.5 Text recognition (`cu-ocr`)

```sh
cargo test -p cu-ocr
cargo bench -p cu-ocr --bench ocr
```

Vision runs on text rendered into memory with CoreText, so this needs no permission and gives
the same pixels on every machine. The full measurement tables (about 15 minutes) are produced by
`cargo run --release -p cu-ocr --example measure`, described in
[`cu-ocr/BENCHMARKS.md`](../cu-ocr/BENCHMARKS.md).

## 4. INJECTS INPUT: fixture-app live tests

> **These tests post real keyboard and mouse events.** They target the fixture app in
> `testapp/`, not your apps. Every test is `#[ignore]`d and does nothing unless
> `CU_LIVE_TESTS=1` is set and `CU_TESTAPP_SOCKET` names a running fixture app. Run them one
> step at a time, with `--test-threads=1`, because the tests share the app's state. Each test
> starts with a reset. Steps 4.2–4.4 must not move your cursor or activate the app. Step 4.5
> **moves the real cursor and clicks**.

```sh
# 4.1 Build the fixture app and start it in the background (not activated, cursor untouched).
testapp/build.sh
export CU_TESTAPP_SOCKET=/tmp/cu-testapp-$(id -u)-input.sock
open -g -n testapp/build/CUTestApp.app --args --socket "$CU_TESTAPP_SOCKET"

# 4.2 Background delivery: clicks, typing, chords, release_all, refusal outside the window.
#     Keep using the Mac normally meanwhile; nothing should reach your apps.
CU_LIVE_TESTS=1 cargo test -p cu-input --test live_testapp -- --ignored --test-threads=1 live_background

# 4.3 Paste strategy. Saves and restores your clipboard, and types instead if reading the
#     clipboard could show a prompt.
CU_LIVE_TESTS=1 cargo test -p cu-input --test live_testapp -- --ignored --test-threads=1 live_paste

# 4.4 The private SkyLight route.
CU_LIVE_TESTS=1 cargo test -p cu-input --features skylight --test live_testapp -- --ignored --test-threads=1 live_skylight

# 4.5 Foreground HID click. MOVES THE REAL CURSOR: keep the fixture window visible and unobstructed.
CU_LIVE_TESTS=1 cargo test -p cu-input --test live_testapp -- --ignored --test-threads=1 live_hid
CU_LIVE_TESTS=1 cargo test -p cu-input --lib -- --ignored live_noop_mouse_move

# 4.6 Quit the fixture app.
echo '{"cmd":"quit"}' | nc -U "$CU_TESTAPP_SOCKET"
```

The fixture's controls, geometry and socket protocol are documented in
[`testapp/README.md`](../../testapp/README.md) and [`testapp/PROTOCOL.md`](../../testapp/PROTOCOL.md).
`testapp/smoke.sh` checks the fixture by itself (build, background launch, socket, quit)
without any Rust code.

## 5. ACTS ON YOUR REAL APPS (optional)

> **These do not use the fixture.** They change state in apps you are using. Run them only when
> you are ready for that, one at a time, each with `--exact`.

```sh
# cu-ax: opens and cancels Finder's "View" menu with AXPress / AXCancel.
CU_LIVE_TESTS=1 cargo test -p cu-ax --test live -- --ignored --exact live_perform_action_on_finder_menu_bar

# cu-ax: focuses the first text field of the FRONTMOST app, writes into it, then restores its
#        value. Bring a scratch window (e.g. a new TextEdit document) to the front first.
CU_LIVE_TESTS=1 cargo test -p cu-ax --test live -- --ignored --exact live_set_value_and_focus

# cu-ax: switches on an Electron app's accessibility tree (AXManualAccessibility).
CU_LIVE_TESTS=1 CU_AX_ELECTRON_PID=<pid> cargo test -p cu-ax --test live -- --ignored --exact live_enhanced_ui_round_trip

# cu-apps: launches Calculator, activates, hides, unhides and force-quits it.
CU_LIVE_TESTS=1 cargo test -p cu-apps --test live -- --ignored --exact launch_activate_hide_quit_calculator

# cu-apps: focuses the frontmost window, moves it by 10 pt and puts it back.
CU_LIVE_TESTS=1 cargo test -p cu-apps --test live -- --ignored --exact focus_move_resize_frontmost_window

# cu-apps: opens https://example.com in the default browser.
CU_LIVE_TESTS=1 cargo test -p cu-apps --test live -- --ignored --exact open_url
```

## Reporting back

For each failure, record the step, the full test output, the macOS version from the preflight
and the display setup. Per-crate notes on what only a live run can confirm are in each crate's
`SOUNDNESS.md`. The expected numbers are in each crate's README (`cu-ocr`: `BENCHMARKS.md`).
