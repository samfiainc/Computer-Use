# computer-use

The front door of the toolkit: one handle, `Computer`, over screen capture, synthetic input,
accessibility, app and window control and OCR — with observations, selectors, event-driven
waiting, a safety policy, recording, a daemon, MCP and model adapters layered on top.

```rust
use computer_use::{Action, Computer, ObserveMode, Point};

fn main() -> computer_use::Result<()> {
    let computer = Computer::new()?;                           // connects locally; no prompts
    if let Some(help) = computer.permissions().help() { eprintln!("{help}"); }
    let seen = computer.step(&[], ObserveMode::Diff)?;         // settle + numbered UI outline
    println!("{}", seen.text.unwrap().text);
    let click = Action::click(Point::new(340.0, 415.0));
    let next = computer.step(&[click], ObserveMode::Diff)?;    // act, settle, what changed
    if next.nothing_changed() { println!("that click did nothing"); }
    computer.click_mark(2)?;                                   // marks keep their numbers
    Ok(())
}
```

Swap `Computer::new()` for `Computer::mock()` and the same code runs anywhere and touches
nothing. That is how to test code built on this crate, and how this crate is tested.

## The idea: return the instant the UI has settled

Computer-use stacks lose most of their time to fixed sleeps and polling. Here an action is
followed by exactly as much waiting as the UI takes:

- `settle`, `act`, `step` sleep until the capture stream delivers a frame with new pixels, and
  sample the screen only to confirm. A still screen costs two captures and no polling.
- `wait_for`, `wait_gone`, `wait_for_text`, `wait_for_window` sleep until something relevant
  is announced — an accessibility notification, a new frame, a window appearing — and check
  again only then. They are cancellable (the kill switch ends them at once) and carry a
  deadline.
- `settle_region` watches one rectangle: frames whose dirty rectangles lie elsewhere do not
  even wake it, so a video in another window does not keep it from settling.
- `step` is the whole agent turn in one call: perform a batch, settle, observe. Marks keep
  their numbers from step to step, a step that changed nothing says so in one line (and skips
  the tree walk), and the result carries the time each phase took. Connected to a daemon, the
  actions, the wait and the capture run server-side in one round trip.

Events come from three places on the real machine, subscribed by the first wait (never by
construction): the capture stream (needs Screen Recording), an accessibility observer on the
frontmost application (needs Accessibility), and the app and window monitor (needs nothing).
Whatever is missing — and every mock, daemon client and custom backend — **falls back to
polling with adaptive back-off**, which is always correct, just not as prompt.
`Computer::event_status()` says which sources are live; `Computer::change_feed()` lets a custom
backend or a test push its own events.

## Architecture

```text
                      your code / an agent loop / MCP client
                                      |
  +-----------------------------------v------------------------------------+
  | Computer            click · type · find · observe · step · wait_for    |
  |                     for_window(..) -> WindowScope  (non-disruptive)    |
  |                                                                        |
  |   targets --------> cu-query (selectors) · cu-observe (marks, diffs)   |
  |   waits ----------> cu-wait  Waiter <---- ChangeHub <----+             |
  |   encoding -------> cu-image                             |             |
  |                                                    change fan-out      |
  |   recording   (cu-record,  opt-in)                 (events.rs)         |
  |   safety guard (cu-safety, opt-in) + kill switch         ^             |
  +----------------------------|-----------------------------|-------------+
                               v                             |
                  cu_core::Backend (trait objects)           |  notifications
        +-----------+-----------+-----------+---------+      |
        | screen    | input     | a11y      | apps    | ocr  |
        +-----------+-----------+-----------+---------+------+
  real: cu-capture   cu-input    cu-ax       cu-apps   cu-ocr
        frames+dirty             AXObserver  monitor
        rects ---------------------+------------+------------^
  or:   MockComputer (tests) · cu-daemon client (another process) · any Backend

  frontends over the same Backend:  cu-daemon server (told of changes via
  ServerHandle::notify) · cu-mcp · cu-agent
```

Everything above the `Backend` line is platform-free and runs over the mock. Layers wrap the
backend in a fixed order — guard innermost, then the recording — so a recording shows what was
attempted and what the policy answered, and waits run through the finished stack.

## Sources and layers

| | |
|---|---|
| `Computer::new()` | the local desktop, in process (macOS, Windows, or Linux/X11) |
| `Computer::mock()` | an in-memory `MockComputer`: no permissions, no side effects |
| `Computer::connect()` | a running daemon, which holds the permissions and the warm capture stream |
| `Computer::connect_osworld(url)` | an OSWorld guest over its HTTP control server (`remote` feature) |
| `Computer::connect_vnc(url, addr)` | OSWorld control plus direct VNC screen and input (`remote` feature) |
| `Computer::from_backend(b)` | any `cu_core::Backend` |
| `.policy(p)` / `.guarded()` | allow / deny lists, off-limits regions, denied chords, rate limits, a kill switch |
| `.watch_for_user(cfg)` | trip the kill switch when the user presses Escape or takes the mouse (`kill-switch` feature) |
| `.record_to(sink)` | a trajectory of calls, results, frames and trees |
| `.keep_text(true)` | store typed text verbatim in the recording (default: salted hashes) |
| `.auto_settle(true)` | every action method returns once the screen is stable |
| `.event_driven(false)` | never subscribe to change notifications; always poll |

## Non-disruptive mode

`computer.for_window(id_or_title)` returns a `WindowScope` that drives one window without
taking the machine away from the person using it:

1. a target that is an element is acted on through accessibility (`AXPress`, set-value) — no
   events, no cursor, works on covered windows;
2. anything else (a point, on-screen text, typing, chords) is delivered as events addressed to
   the window's process, without moving the cursor or activating the app;
3. if the window cannot be resolved, has no frame, or the point is outside it, the action is
   refused (`NotFound` / `Blocked`) rather than delivered somewhere else.

Each call reports which route it took (`Delivery::Accessibility` / `Delivery::WindowEvents`).
The safety policy and kill switch apply to both. Read "Unverified" below before relying on
route 2.

## Features

Everything is on by default except the last two; turn off `default-features` and pick.

| feature | adds |
|---|---|
| `wait` | settles and waits on `cu-wait`: event-driven, adaptive, cancellable. Without it, a plain polling loop |
| `ocr` | on-device text recognition for the real backend; fuzzy `find_text` with word boxes |
| `safety` | policy guard, kill switch, audit log, screenshot redaction |
| `record` | trajectory recording and replay |
| `daemon` | client for, and server of, the out-of-process daemon; server-side `step` |
| `mcp` | Model Context Protocol server |
| `agent` | provider tool-schema adapters and an agent loop; `Computer::anthropic_agent` is the fast loop (scripted turns, streamed execution, event-driven settles: see `crates/cu-agent/docs/latency.md`) |
| `agent-http` (off) | blocking HTTPS transport for the bundled model clients |
| `kill-switch` (off) | `ComputerBuilder::watch_for_user`: the watcher that trips the kill switch |
| `remote` (off) | `Computer::connect_osworld` and `Computer::connect_vnc` for OSWorld guests |

On Linux, `Computer::new()` uses the current X11 desktop and reports `Unsupported` for
Wayland or when `DISPLAY` is unavailable. The local helper needs Python 3 plus `python-xlib`,
Pillow, `pyautogui`, `pyatspi`, and `lxml`; use `computer_use::linux::diagnostics()` to check
the active display and helper connection. Linux waits currently poll because the local helper
does not yet expose change notifications. Permission grant states are reported as unknown
(Linux does not use macOS TCC), and local Linux currently has no OCR backend.

For an OSWorld guest, enable `remote` and run `cargo run -p computer-use --example osworld
--features remote -- http://HOST:15000 [HOST:15900]`. The optional VNC address selects the
lower-latency screen and input path; the example prints the observed UI and saves a screenshot
to `target/osworld.png`.

`watch_for_user` in its default polling mode needs no permission. Its event-tap mode needs
**Input Monitoring**; nothing here asks for it on its own — `build()` fails with
`PermissionDenied(InputMonitoring)` and `Computer::request_permission` is the one call that may
show the system prompt.

## Permissions

macOS grants Screen Recording and Accessibility to the *responsible* app — usually the
terminal or IDE that launched your binary. Nothing in this crate prompts on its own: missing
permissions come back as `Error::PermissionDenied`, `observe` degrades to a partial
observation with notes, settles degrade to a short blind pause, and
`Computer::permissions().help()` prints exactly what to enable.

## Verified / unverified

**Verified** — by tests that run over the mock, with scripted change events and a virtual
clock where timing matters (`cargo test -p computer-use`):

- Event-driven waiting, as logic: a still screen settles on two captures; `act` returns as
  soon as an announced change has gone quiet; `wait_for` wakes at the instant of the event and
  not before; an unannounced change is caught by the fallback look; waits poll with back-off
  when nothing announces changes; a region settle ignores frames elsewhere; deadlines and
  cancellation.
- `step`: stable marks across steps, deltas, "nothing changed" reported distinctly and without
  a tree walk, a failed action mid-batch, the kill switch, per-phase timings, and the
  server-side path against a real daemon process boundary (a daemon serving the mock over a
  Unix socket).
- `for_window`: route selection, every refusal rule, window moves and closes, the policy and
  kill switch on both routes, recording notes.
- Recording privacy defaults and `keep_text`; daemon subscribers being pushed changes; the
  permission report; every feature combination compiling warning-free.
- On the real machine, read-only: construction is silent, the app and window monitor comes up
  on the first wait, nothing is subscribed without the permission it needs, a window scope
  resolves a real window or refuses.

**Unverified** — nothing here has been run against a real, permitted screen by this crate's
tests, because the machine they run on grants this process neither Screen Recording nor
Accessibility, and because the project never injects input in tests:

- That the real capture stream's frame notifications and the accessibility observer actually
  drive settles and waits end to end. The bridge is a few lines over APIs their own crates
  test, but the latency numbers a real UI produces have not been measured here.
- Applications do not announce every change through accessibility. A wait for an element
  therefore also wakes on new frames, and looks anyway every 250 ms
  (`ComputerBuilder::event_fallback`); a change that neither notifies nor draws is noticed
  that late.
- **Background event delivery to real applications** (`WindowScope` route 2). No test in this
  project posts an event. Per-process delivery is application-dependent: some apps ignore
  per-process mouse events or act only on their key window, some activate themselves when
  clicked, keyboard events go to the app's key window (which may not be the scoped one), and
  Chromium / Catalyst apps reportedly need `cu-input`'s private `skylight` route, which this
  crate does not enable. Treat it as best effort and check the result of each step.
- `find_text` through the incremental `TextTracker` (real machine only) and its measured word
  boxes: exercised only as far as "it is constructed and skipped without permission".
- The kill-switch watcher (`watch_for_user`): compiled and linted, never started by a test.

## What the facade costs

Over the mock, on a virtual clock (so this is the facade's own bookkeeping, not the time a UI
takes), `cargo bench -p computer-use --bench facade -- step` on an M-series Mac:

| | |
|---|---|
| `step`: act + settle | 3.8 µs event-driven, 4.7 µs polled |
| `step`: act + settle + diff, nothing changed | 4.0 µs |
| `step`: act + settle + full outline | 10.8 µs |
| `ChangeFeed::push` (one event to every consumer) | 22 ns |

Subscribing to the real machine's notifications is a one-time cost of roughly 100 ms (debug
build, measured: the app and window monitor's first snapshot), paid by the first wait or by
`Computer::connect_events()`.

## Known gaps

- A window scope's settle polls the window's own capture; it is not event-driven.
- Under a safety policy, a window scope's event route has its own rate-limit counters, and the
  policy judges a point by what is frontmost there (for a covered window, another window).
- Through a daemon, `step` learns only "the frame was stable", so whether anything changed is
  judged from the text observation; ask for a text mode to get `nothing_changed()`.
- Once subscribed, the capture stream stays running and the window list stays watched for the
  life of the `Computer`. Use `.event_driven(false)` for a process that must idle completely.

## Examples

```sh
cargo run -p computer-use --example quick_start      # look, find, act (mock; --real to look at your Mac)
cargo run -p computer-use --example step_loop        # the agent step, timings, window scope
cargo run -p computer-use --example observe_and_click
cargo run -p computer-use --example selectors
cargo run -p computer-use --example guarded_recording
cargo run -p computer-use --example daemon
cargo run -p computer-use --example mcp_stdio
cargo run -p computer-use --example agent_loop
```
