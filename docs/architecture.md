# Architecture

This document describes how the toolkit is put together and why. Everything that names a type
or method refers to the current API, and the Rust examples are compiled and run by
`scripts/doctest-docs.sh`. What it cannot tell you is how the platform crates behave against
the real OS: capture and accessibility reads have had one real-screen run, and input delivery
and app control have not been executed at all (see [status.md](status.md)).

## Layering

```text
 6  consumers     bindings/python   bindings/node   (outside the workspace)   cu-bench
                     │ link the facade and the crates below; add nothing platform-specific
 5  entry points  computer-use (facade)   cu-cli (`cu`)   cu-ffi (C ABI)
                     │ assemble a real, mock or daemon-backed Backend and expose it
 4  frontends     cu-mcp   cu-daemon   cu-agent
                     │ speak a protocol; lower every request to cu_core::Action
 3  services      cu-observe   cu-query   cu-wait   cu-safety   cu-record   cu-image
                     │ platform-free logic over cu_core types and cu_core::Backend
 2  core          cu-core: Point/Rect, Frame, Element/Tree, Action, Key, Error,
                     │      the five backend traits, Backend, mock::MockComputer
 1  platform      cu-capture   cu-input   cu-ax   cu-apps   cu-ocr
                       implement the traits with macOS APIs
```

Beside the stack sits `testapp/`, a Swift fixture app with a known UI, an event journal and a
control socket. It is what live tests and live benchmarks drive instead of a person's real
apps; it is built with `testapp/build.sh` and is not a Cargo crate.

The rules that keep this shape:

- **`cu-core` depends on nothing platform-specific.** It is `serde` and `thiserror` only. It
  defines the vocabulary every other crate uses.
- **Platform crates depend on `cu-core` and on Apple frameworks, not on each other.** Each one
  implements one trait: `cu-capture` → `ScreenCapture`, `cu-input` → `InputDriver`, `cu-ax` →
  `Accessibility`, `cu-apps` → `AppControl`, `cu-ocr` → `TextRecognizer`. The real
  implementations are platform-gated (macOS and Windows); unsupported implementations
  return `Error::Unsupported`. Linux/X11 uses `cu-linux`, which composes the shared
  `cu-osworld` adapters over a persistent local Python helper, without an HTTP service.
  Linux CI runs unit/protocol tests and isolated read-only Xvfb/AT-SPI integration tests.
- **Service and frontend crates never call the OS.** They take a `cu_core::Backend` (five
  `Arc<dyn Trait>` handles, OCR optional) and are therefore testable with `MockComputer` on any
  machine, with no permissions. Where a service can use a sibling (`cu-mcp` with `cu-image`,
  `cu-observe` or `cu-query`; `cu-wait` with `cu-image` or `cu-query`), the sibling is an
  optional feature.
- **Wrappers are backends too.** `cu-safety` (`GuardedBackend`), `cu-record`
  (`RecordingBackend`, `ReplayBackend`) and `cu-daemon` (`Client`) each take or produce a
  `Backend`, so a policy, a recording and a process boundary can be stacked under any frontend
  without the frontend knowing.
- **One place assembles the real machine.** `computer_use::system_backend()` wires the five
  platform crates into a `Backend`; `computer_use::Computer` adds observations, selectors,
  waiting, the safety policy and recording on top, and can equally be built over the mock, a
  running daemon or any other `Backend`. `cu-cli`, `cu-ffi` and both language bindings go
  through the facade for the real backend, so there is one wiring to validate.
- **One action vocabulary.** Whatever a frontend receives (an MCP tool call, a provider's
  computer-use tool schema, a daemon request, an FFI call, a `cu` command line) is lowered to
  `cu_core::Action`. `Backend::perform` routes element actions (`Press`, `SetValue`, `Focus`)
  to the accessibility backend and everything else to the input driver. Policy, recording and
  replay can therefore sit at a single choke point.

### What each entry point is for

| Entry point | Use it when | Notes |
| --- | --- | --- |
| `computer-use` | You are writing Rust. | `Computer::new()` for this Mac, `Computer::mock()` for tests, `Computer::connect()` for a running daemon, `Computer::builder()` for policy, recording and backend configuration. Sibling crates are re-exported, most behind Cargo features. |
| `cu` (`cu-cli`) | A person, a shell script or an agent harness drives the machine. | One-shot commands, a warm `cu session` over stdin, `cu mcp`, `cu daemon`, `cu record` / `replay`. Uses a live daemon when its socket answers, else the in-process backend; `--mock` for neither. |
| `cu-mcp` | An MCP client drives the machine. | A library; `cu mcp` is the binary. stdio and Streamable HTTP. |
| `cu-daemon` | Several processes, or other languages, share one permitted process. | Unix socket (same user only), optional token-protected TCP. The protocol is in [`PROTOCOL.md`](../crates/cu-daemon/PROTOCOL.md). |
| `cu-agent` | You run a provider's computer-use tool loop yourself. | Schema adapters for Anthropic, OpenAI and Gemini, an executor that maps model coordinates to points, and a small agent loop. |
| `cu-ffi` | Any language with a C FFI embeds the toolkit in-process. | Checked-in generated header; opaque handles; status codes. |
| `bindings/python`, `bindings/node` | Python or Node. | Separate packages with their own lock files; they link the facade with `default-features = false` plus OCR, and can also be built mock-and-daemon-only. |

### Coordinates

Every coordinate in the public API is in **global logical points**: origin at the top-left of
the main display, y growing downward, spanning all displays (secondary displays can have
negative coordinates). This is the space CoreGraphics events and accessibility frames use, so
an element's `frame`, an OCR `TextRegion::bounds`, a window's `bounds` and a click target are
directly comparable.

Pixels exist only inside `Frame`. A frame carries the `bounds` rectangle (in points) that it
covers, so `Frame::point_to_pixel` / `Frame::pixel_to_point` convert without any global
knowledge of display scale — including for downscaled frames and window or region captures.
A model that points at pixel (x, y) in the image it was shown is converted once, at the edge.

## Data flow of one observe → act step

```text
 model ──request──▶ frontend ──▶ observe ─┬─▶ ScreenCapture::capture ──▶ Frame ──┐
                                          ├─▶ Accessibility::tree ─────▶ Tree  ──┤
                                          └─▶ TextRecognizer::recognize (optional)┤
                                                                                 ▼
 model ◀── compact observation (image and/or text) ◀── fuse, cull, encode ◀──────┘

 model ──tool call──▶ frontend ──lower──▶ Action ──▶ safety policy ──▶ Backend::perform
                                                          │                 ├─▶ Accessibility (element actions)
                                                          ▼                 └─▶ InputDriver   (pointer, keys, text)
                                                     audit / record
```

1. **Observe.** The frontend asks for what the model needs, no more. A screenshot is a
   `ScreenCapture::capture(&CaptureOptions)` call, which returns a `Frame` whose pixel buffer is
   an `Arc<[u8]>`: cloning a frame, handing it to OCR and handing it to the encoder all share
   one allocation. The accessibility tree is an `Accessibility::tree(&TreeOptions)` call that
   returns an owned `Tree` snapshot with opaque `ElementId` handles. OCR runs on the frame and
   returns `TextRegion`s already mapped to points.
2. **Fuse and compress** (`cu-observe`, `cu-image`, `cu-query`). The tree is culled to what is
   visible and actionable, OCR fills in what accessibility does not expose, and the result is
   serialised compactly; the frame is scaled and encoded only if an image is actually being
   returned. This step is pure computation over `cu-core` types.
3. **Decide.** The model replies with a tool call. That time is outside the toolkit, which is
   precisely why the toolkit's own share must be small.
4. **Lower.** The frontend converts the call to an `Action`. `Action` is plain serialisable
   data (`{"type":"click","at":{"x":340,"y":415}}`), and keys accept the spellings models tend
   to produce (`"Return"`, `"ctrl+c"`, `"super+space"`).
5. **Check** (`cu-safety`). Policy sees the action before anything reaches the OS and can
   refuse it with `Error::Blocked`. This is where the kill switch and audit log belong.
6. **Act.** `Backend::perform` executes it. Element actions go through accessibility and do not
   move the cursor; pointer and keyboard actions go through the input driver. `InputDriver`
   implementors provide a handful of primitives (`mouse_down`, `key_down`, `type_text`, …) and
   inherit `click`, `key_chord`, `drag` and `perform` from provided methods — including the
   guarantee that a drag always releases the button, even if a move fails part-way.
7. **Settle** (`cu-wait`). Instead of a fixed sleep, the caller waits until the screen has
   been quiet for a short period, or for a condition (an element, a window, text), with a
   deadline and cancellation. The frontends that act and observe in one round trip (`cu-mcp`'s
   `observe` argument, the daemon's `act_and_observe`, `Computer::act`) do this between the
   action and the observation.
8. **Record** (`cu-record`). Because both observations and actions are plain data, a step can
   be written to a trajectory and replayed later. `RecordingBackend::wrap` records
   transparently around any `Backend`.

The same step against the mock, which is how frontends are tested (compiled and run by
`scripts/doctest-docs.sh`):

```rust
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Action, Error, ElementId, TreeOptions};

let mock = MockComputer::new();
let computer = mock.backend();

// Observe.
let frame = computer.screenshot().unwrap();
let tree = computer.accessibility.tree(&TreeOptions::default()).unwrap();
let text = computer.recognize_text(&frame).unwrap();
assert!(tree.root.count() >= 4 && !text.is_empty());

// Act: an element action is routed to accessibility, not to the mouse.
let action: Action = serde_json::from_str(r#"{"type":"press","element":"mock:ok"}"#).unwrap();
computer.perform(&action).unwrap();
assert_eq!(
    mock.take_events(),
    [InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() }]
);

// A handle that no longer resolves is a typed error the caller can react to by re-observing.
let gone = Action::Focus { element: ElementId::new("mock:closed-dialog") };
assert!(matches!(computer.perform(&gone), Err(Error::StaleElement(_))));
```

The same step through the facade, which keeps the last observation so that a mark number can
be acted on (also compiled and run):

```rust
use computer_use::core::mock::InputEvent;
use computer_use::core::ElementId;
use computer_use::Computer;

let computer = Computer::mock();

// Observe: a pruned outline with numbered marks instead of the raw tree.
let seen = computer.observe();
let ok = seen.marks.iter().find(|m| m.label.as_deref() == Some("OK")).expect("OK is marked");

// Act on the mark, then wait for the screen to settle before observing again.
let (_, after) = computer.act(|c| c.click_mark(ok.index)).unwrap();
assert!(after.settled);

// A mark whose element supports it is pressed through accessibility: no pointer movement.
let events = computer.mock_computer().expect("mock mode").events();
let press = InputEvent::ElementAction { id: ElementId::new("mock:ok"), action: "AXPress".into() };
assert_eq!(events, [press]);
```

## Threading model

- **Backend traits are synchronous and `Send + Sync`.** Every method may be called from any
  thread, and concurrently. There is no async in `cu-core` and no runtime dependency. The calls
  are meant to be short, so an async frontend calls them directly or on a blocking pool; a
  backend is never asked to be async.
- **`Backend` is `Clone`** (five `Arc`s). Hand a clone to each thread or task that needs one.
- **Values are owned snapshots.** `Frame`, `Tree`, `Element`, `WindowInfo` and friends hold no
  OS references and no lifetimes, so they cross threads and process boundaries freely. The
  price is that they go stale: an `ElementId` is only meaningful to the backend that minted it
  and only until the UI changes, and a backend reports `Error::StaleElement` rather than acting
  on the wrong thing.
- **The caller's thread does the work, including waiting.** `Action::Wait`, and a `Drag` with a
  non-zero duration, sleep on the calling thread. A frontend that must stay responsive (to
  serve a cancel or the kill switch) should run actions off its I/O thread.
- **Interior state is the backend's business.** A backend that caches (a frame cache, an
  element-handle registry, a reusable event source) synchronises it internally; `MockComputer`
  does this with one mutex. Where an Apple API has thread affinity or delivers results on its
  own queue (ScreenCaptureKit delivers frames on a dispatch queue; some AppKit state is
  main-thread only), the platform crate hides that behind the synchronous call.
- **Input is inherently serial.** There is one cursor and one keyboard focus. The traits do
  not serialise callers; two threads interleaving `mouse_down`/`mouse_up` will produce
  interleaved events. A frontend that accepts concurrent requests must order its actions
  itself — the daemon is the natural place for that queue.

## Where latency goes, and how each layer attacks it

This section is about where the time structurally goes and which mechanism addresses it. The
measurements that exist are in [docs/benchmarks/](benchmarks/README.md) and in the crates'
`BENCHMARKS.md` files, and the top-level README summarises them with their caveats: they were
taken on a heavily loaded machine, on mock, fixture or synthetic data, and **none of them
covers real capture, a real accessibility tree or real input delivery**. Treat every mechanism
in the capture, accessibility and input rows below as designed and unit-tested, not as measured
against the OS.

| Stage | Why it is slow by default | What the design does about it |
| --- | --- | --- |
| Process start | Spawning a helper per action pays process creation, framework loading and permission checks every time. | It is a library: link it and call a function. Where a process boundary is needed, `cu-daemon` keeps one process alive so the setup cost is paid once. |
| Screen capture | A one-shot capture sets up a capture session and copies a full-resolution buffer for every screenshot. | `cu-capture` is designed around a persistent capture stream, so a screenshot becomes "take the latest frame". `CaptureOptions::max_age_ms` lets a caller accept a recent cached frame; `Frame::sequence` lets it detect an unchanged one; `CaptureTarget::Window` / `Region` avoid capturing what is not needed. |
| Pixel handling | Copies and channel swaps over tens of megabytes per Retina frame. | `Frame` shares its buffer (`Arc<[u8]>`), keeps the native BGRA layout and the OS's row stride instead of repacking, and converts lazily (`row`, `rgba`, `to_rgba`). |
| Image encoding | Encoding a full Retina frame, then base64, dominates if done naively — and a larger image also costs model tokens and model time. | `CaptureOptions::max_dimension` downsizes at capture. `cu-image` owns scaling, encoding and frame diffing, so an unchanged or barely changed screen need not be re-sent. |
| Accessibility tree | Each attribute read is a synchronous IPC round trip to the target app; a deep tree is thousands of them, and a hung app can block the caller. | `TreeOptions` bounds the walk (`max_depth`, `max_nodes`, `visible_only`, `timeout_ms`) and the result says so (`Tree::truncated`). `cu-ax` is designed to batch attribute reads and reuse element handles. `element_at`, `focused_element` and `element(id)` answer narrow questions without a walk. |
| OCR | Text recognition is the most expensive primitive by far. | It is optional (`Backend::ocr` is an `Option`), run only when accessibility does not expose the text, on a region rather than the whole screen where possible, and cacheable against `Frame::sequence`. |
| Observation size | A raw tree or a full screenshot is large; the model's time to read it usually exceeds the time to produce it. | `cu-observe` culls and compacts; `cu-query` lets the model ask for specific elements instead of reading the whole tree. |
| Input | Fixed sleeps between events "to be safe", and character-by-character typing. | `InputDriver` exposes primitives with no built-in delay; `type_text` sends Unicode directly and independently of keyboard layout; `Action::Drag { duration_ms: 0 }` means as fast as the target tolerates. Element actions (`Press`, `SetValue`) skip pointer travel entirely. |
| Waiting for the UI | Polling with a fixed sleep after every action. | `cu-wait` returns when the screen has been quiet for a short period or a condition holds, telling real change from carets, clocks and spinners. It polls a `Backend` with adaptive back-off, and becomes event-driven where a platform crate attaches a `ChangeSource`. Cheap re-observation (cached frames, narrow AX reads, frame diffing) is what makes that affordable. |
| Round trips | One call to act, another to look, a third to check. | Frontends return the settled observation with the action's result (`cu-mcp` `observe`, daemon `act_and_observe` and atomic batches, `cu session` over one warm process). |
| Serialisation | Repeated conversions between representations at every boundary. | One set of serde types end to end: the wire format *is* the core type, with defaults and empty fields skipped. |

General rules for hot paths, from `AGENTS.md`: avoid allocations and syscalls, reuse buffers,
cache what the OS lets you cache, and add a bench before claiming an improvement.

## Testing strategy: mock and replay

The trait boundary exists as much for testing as for portability.

- **Unit tests** cover everything that does not need the OS: geometry, parsing, serde shapes,
  tree traversal, encoders, selectors, policy. These run everywhere, including the Linux job.
- **Mock-backed tests** cover frontends and services end to end. `MockComputer` is a fake
  computer (one 1280×800 pt display at 2×, one app, one window with a text field and a button)
  whose state can be replaced (`set_tree`, `set_frame`, `set_text`, `set_windows`, `set_apps`)
  and whose Accessibility permission can be revoked (`set_trusted(false)`) to exercise the
  permission-denied path. Every input call is recorded as a `mock::InputEvent`, so a test
  asserts on exactly what would have been sent to the OS — down to click counts and
  modifiers — without sending anything. `MockComputer::test_pattern` gives encoders and
  differs a deterministic frame.
- **Replay** (`cu-record`). A recorded trajectory (observations and the actions taken) can be
  served back as a `Backend` with `ReplayBackend::serve`, fully offline, turning a session into
  a deterministic regression test that needs neither the original app nor any permission.
- **In-process fixtures** exercise real OS code without touching anything else: `cu-ax` reads
  windows its own test process creates, `cu-ocr` recognises text it draws into memory,
  `cu-capture` feeds its stream callback synthetic sample buffers.
- **Read-only platform tests** call the real OS without changing anything (list displays,
  windows and apps; check permissions; read a tree; capture a frame in memory). They must
  *skip*, not fail, when a permission is missing, which is the normal state on CI runners.
- **Live tests** inject real input or control real apps. They are `#[ignore]`d **and** check
  `CU_LIVE_TESTS=1`, so neither `cargo test` nor `cargo test -- --ignored` alone will run
  them. CI never sets the variable. See [contributing.md](contributing.md#live-tests).
- **The fixture app** (`testapp/`) is what live tests act on: every control has a stable
  accessibility identifier and a fixed frame, and every interaction is journaled with
  timestamps and served over a Unix socket, so a test can check that a click or keystroke
  arrived and when.
- **Language-level tests** run the built artefacts against the mock: `cu-cli` runs the `cu`
  binary with `--mock`, `cu-ffi` compiles and runs its C, Swift and Go examples, and the Python
  and Node suites use `Computer.mock()`.
- **Benchmarks** are criterion benches per crate plus the `cu-bench` suite, run on demand
  (locally or through the manual benchmark workflow). They are not part of the pass/fail gate.

What this strategy cannot prove is that a platform crate behaves correctly against the real OS
and real applications. Capture and accessibility reads have been run once on a permitted
machine; the live tests that deliver input or control apps have not been run. See
[status.md](status.md) for what is and is not verified per crate, and
[`crates/cu-apps/VALIDATION.md`](../crates/cu-apps/VALIDATION.md) for the checklist.
