# Architecture

This document describes how the toolkit is put together and why. It describes the design the
crates are being built to; where something is not implemented yet it says so. `cu-core` is the
part that exists in full today, and everything here that names a type or method refers to its
current API.

## Layering

```text
 4  frontends     cu-mcp   cu-daemon   cu-agent          (later: facade, CLI, C/Python/Node)
                     │ speak a protocol; lower every request to cu_core::Action
 3  services      cu-observe   cu-query   cu-safety   cu-record   cu-image
                     │ platform-free logic over cu_core types and cu_core::Backend
 2  core          cu-core: Point/Rect, Frame, Element/Tree, Action, Key, Error,
                     │      the five backend traits, Backend, mock::MockComputer
 1  platform      cu-capture   cu-input   cu-ax   cu-apps   cu-ocr
                       implement the traits with macOS APIs
```

The rules that keep this shape:

- **`cu-core` depends on nothing platform-specific.** It is `serde` and `thiserror` only. It
  defines the vocabulary every other crate uses.
- **Platform crates depend on `cu-core` and on Apple frameworks, not on each other.** Each one
  implements one trait: `cu-capture` → `ScreenCapture`, `cu-input` → `InputDriver`, `cu-ax` →
  `Accessibility`, `cu-apps` → `AppControl`, `cu-ocr` → `TextRecognizer`. The real
  implementation is behind `#[cfg(target_os = "macos")]`; on other targets the crate still
  compiles and returns `Error::Unsupported`. CI enforces this with a Linux compile-only job.
- **Service and frontend crates never call the OS.** They take a `cu_core::Backend` — five
  `Arc<dyn Trait>` handles (OCR is optional) — and are therefore testable with `MockComputer`
  on any machine, with no permissions.
- **One action vocabulary.** Whatever a frontend receives (an MCP tool call, a provider's
  computer-use tool schema, a daemon request, an FFI call) is lowered to `cu_core::Action`.
  `Backend::perform` routes element actions (`Press`, `SetValue`, `Focus`) to the accessibility
  backend and everything else to the input driver. Policy, recording and replay can therefore
  sit at a single choke point.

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
7. **Record** (`cu-record`). Because both observations and actions are plain data, a step can
   be written to a trajectory and replayed later.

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

No measurements are published yet, so this section is about where the time structurally goes
and which mechanism addresses it — not about how fast anything is. Crates add criterion benches
under `benches/` for their hot paths; quote numbers from those, run on your own machine, and
nothing else.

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
| Waiting for the UI | Polling with a fixed sleep after every action. | Cheap re-observation (cached frames, narrow AX reads, frame diffing) makes it affordable to wait for a condition rather than for a duration. |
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
- **Replay** (`cu-record`, in progress). A recorded trajectory — observations and the actions
  taken — can be fed back through a mock-style backend, turning a real session into a
  deterministic regression test that needs neither the original app nor any permission.
- **Read-only platform tests** call the real OS without changing anything (list displays,
  windows and apps; check permissions; read a tree; capture a frame in memory). They must
  *skip*, not fail, when a permission is missing, which is the normal state on CI runners.
- **Live tests** inject real input or control real apps. They are `#[ignore]`d **and** check
  `CU_LIVE_TESTS=1`, so neither `cargo test` nor `cargo test -- --ignored` alone will run
  them. CI never sets the variable. See [contributing.md](contributing.md#live-tests).
- **Benchmarks** are criterion benches per crate, run on demand (locally or through the manual
  benchmark workflow). They are not part of the pass/fail gate.

What this strategy cannot prove is that a platform crate behaves correctly against every real
application; that is what live tests on a permitted machine, and eventually a dedicated test
app, are for.
