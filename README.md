# Computer-Use

A Rust toolkit that lets AI agents see and control a Mac: screen capture, synthetic mouse and
keyboard input, the accessibility tree, app and window control, and on-device OCR, plus the
frontends that expose them (an MCP server, a daemon, adapters for LLM tool schemas).

It is a library first. Every capability sits behind a small trait in one platform-free crate,
so the same agent code runs against the real machine or against an in-memory mock.

> **Status: early work in progress.** The core types, traits and mock backend exist and are
> tested. The platform and frontend crates are being written now and are incomplete. Nothing is
> published, APIs will change, and no licence has been chosen yet. See [Status](#status).

## Design principles

- **Speed is the product.** An agent's observe → act loop should be limited by the model, not
  by the tooling. Each primitive is meant to cost microseconds to low milliseconds: reuse
  buffers, cache what the OS allows, avoid allocations and syscalls on hot paths, and measure
  with benchmarks rather than assume. (No numbers are quoted here because none have been
  published yet; see [Status](#status).)
- **Points, not pixels.** Every coordinate in the API is in global logical points, origin at
  the top-left of the main display, y growing downward — the same space macOS uses for events
  and accessibility frames. Pixels only appear inside a captured `Frame`, which knows how to
  map between the two, so a Retina screenshot and a click target never disagree by a factor
  of two.
- **Trait-based backends, with mocks.** `ScreenCapture`, `InputDriver`, `Accessibility`,
  `AppControl` and `TextRecognizer` are plain synchronous traits. Frontends are written
  against the `Backend` bundle of trait objects and tested with `MockComputer`, which records
  every input call instead of sending it. Platform crates compile on non-macOS targets and
  return `Error::Unsupported` there.
- **Safety is a layer, not an afterthought.** Controlling a real person's computer needs
  policy, a kill switch and an audit trail between the model and the input driver. Tests that
  would inject real input are ignored by default and gated behind an explicit environment
  variable.

## Architecture at a glance

```text
        LLM / agent
             │
   ┌─────────┴──────────┐   frontends: speak a protocol, lower everything to cu_core::Action
   │ cu-mcp   cu-agent  │
   │ cu-daemon          │
   └─────────┬──────────┘
   ┌─────────┴──────────┐   services: platform-free logic over cu_core::Backend
   │ cu-observe cu-query│
   │ cu-safety cu-record│
   │ cu-image           │
   └─────────┬──────────┘
   ┌─────────┴──────────┐   cu-core: types, traits, Backend, MockComputer
   └─────────┬──────────┘
   ┌─────────┴──────────┐   platform crates: implement the traits on macOS
   │ cu-capture cu-input│
   │ cu-ax cu-apps      │
   │ cu-ocr             │
   └────────────────────┘
```

| Crate | What it is for |
| --- | --- |
| `cu-core` | Platform-free types (`Point`, `Rect`, `Frame`, `Element`, `Action`, `Key`), the backend traits, the `Backend` bundle and `mock::MockComputer`. Everything else speaks these types. |
| `cu-capture` | Low-latency screen capture (ScreenCaptureKit / CoreGraphics); implements `ScreenCapture`. |
| `cu-input` | Synthetic mouse and keyboard input (CGEvent); implements `InputDriver`. |
| `cu-ax` | Accessibility tree snapshots and element actions (AXUIElement); implements `Accessibility`. |
| `cu-apps` | App, window, display and permission management; implements `AppControl`. |
| `cu-ocr` | On-device text recognition via the Vision framework; implements `TextRecognizer`. |
| `cu-image` | Frame encoding, scaling, diffing and annotation. |
| `cu-query` | A selector language for finding accessibility elements. |
| `cu-observe` | Compact, LLM-ready observations fused from the AX tree, OCR and pixels. |
| `cu-safety` | Policy, guardrails, kill switch and audit log for actions. |
| `cu-record` | Trajectory recording and deterministic replay. |
| `cu-daemon` | Wire protocol, persistent daemon and client for out-of-process control. |
| `cu-mcp` | Model Context Protocol server exposing the toolkit as tools. |
| `cu-agent` | Adapters between LLM providers' computer-use tool schemas and core actions. |

Planned but not started: a facade crate that assembles the real macOS `Backend` in one call, a
CLI, C / Python / Node bindings, and a benchmark suite.

The layering, the data flow of one observe → act step, the threading model and the testing
strategy are described in [docs/architecture.md](docs/architecture.md).

## Quick start

There is no facade crate yet, so there is no one-line way to get a `Backend` wired to the real
machine. What exists today is the `cu-core` API, which is what every frontend will be written
against. The example below runs against the in-memory `MockComputer`: it touches nothing on
your Mac and needs no permissions. It is compiled and run as a doc-test by
`scripts/doctest-docs.sh` (and in CI), so it reflects the API as it is.

Nothing is published to crates.io; depend on the crate by path or git:

```toml
[dependencies]
cu-core = { git = "https://github.com/samfiainc/Computer-Use" }
```

```rust
use cu_core::mock::{InputEvent, MockComputer};
use cu_core::{Action, ElementId, KeyChord, Point, TreeOptions};

fn main() -> cu_core::Result<()> {
    // A fake computer: one 1280x800 pt display at 2x, one app with a small window.
    let mock = MockComputer::new();
    // `Backend` is what frontends hold. The real one will come from the platform crates.
    let computer = mock.backend();

    // Observe: a frame knows which region of the point space it covers.
    let frame = computer.screenshot()?;
    assert_eq!((frame.width, frame.height), (2560, 1600)); // pixels
    assert_eq!(frame.scale_x(), 2.0); // pixels per point

    // Observe: walk the accessibility tree and find a button by its label.
    let tree = computer.accessibility.tree(&TreeOptions::default())?;
    let ok = tree.root.find(|e| e.role == "AXButton" && e.label() == Some("OK")).expect("OK button");
    let target = ok.frame.expect("button has a frame").center(); // global points

    // The same point, located in the screenshot's pixels.
    assert_eq!(frame.point_to_pixel(target), (target.x * 2.0, target.y * 2.0));

    // Act: every action, from any frontend, is a `cu_core::Action`.
    computer.perform(&Action::click(target))?;
    computer.perform(&Action::type_text("hello"))?;
    computer.perform(&Action::key("cmd+a".parse::<KeyChord>()?))?;

    // Element actions go through accessibility and never move the mouse.
    let field = ElementId::new("mock:field");
    computer.perform(&Action::SetValue { element: field.clone(), value: "Ada".into() })?;
    assert_eq!(computer.accessibility.element(&field)?.value.as_deref(), Some("Ada"));

    // Actions are plain data: this is the JSON a model or a wire protocol would send.
    let from_json: Action = serde_json::from_str(r#"{"type":"click","at":{"x":340,"y":415}}"#).unwrap();
    assert_eq!(from_json, Action::click(Point::new(340.0, 415.0)));

    // The mock recorded exactly what would have been sent to the OS.
    let events = mock.take_events();
    assert_eq!(events[0], InputEvent::MouseMove(target));
    assert!(events.contains(&InputEvent::TypeText("hello".into())));
    Ok(())
}
```

Higher-level examples — capturing the real screen, driving a real app, running the MCP server —
are pending the platform crates and the facade crate.

## Building

Requires a recent stable Rust toolchain (the workspace declares `rust-version = "1.80"`).
The real backends target macOS; the workspace is also expected to compile on Linux, where
platform crates return `Error::Unsupported`.

```sh
cargo build --workspace
cargo test --workspace      # never injects input; live tests are ignored by default
scripts/check.sh            # everything CI runs: fmt, clippy, tests, rustdoc, doc examples
```

See [docs/contributing.md](docs/contributing.md) for benchmarks, live tests and conventions.

## macOS permissions

macOS gates these capabilities behind per-application privacy (TCC) permissions, granted in
**System Settings > Privacy & Security**. The permission belongs to the *responsible process*:
the terminal you launch from, your app bundle, or the daemon binary — not to this library.

| Permission | Needed for |
| --- | --- |
| Screen Recording | Capturing pixels, and reading other apps' window titles. |
| Accessibility | Reading the accessibility tree, performing element actions, and posting synthetic mouse and keyboard events. |
| Input Monitoring | Only for observing the user's own input (for example a global kill-switch hotkey). |
| Automation | Only if a component sends Apple Events to another app; asked per target app. |

A missing permission is reported as `Error::PermissionDenied(Permission::…)`; nothing prompts
in a loop and tests skip rather than fail. [docs/permissions.md](docs/permissions.md) covers how
to grant each permission to a terminal, an app bundle or a daemon, and how absence is detected.

## Status

This repository is at the start of its life. Honest summary:

- **Exists and is tested:** `cu-core` — geometry, frames, elements, the action vocabulary, key
  and chord parsing, the five backend traits, `Backend`, and `MockComputer`.
- **In progress:** every other crate in the table above. Some have partial implementations,
  some are still a one-line stub. Do not assume any of them works end to end yet.
- **Not started:** the facade crate, the CLI, language bindings, the benchmark suite.
- **Not measured:** performance. Speed is the design goal, and crates carry criterion benches
  for their hot paths, but no results are published and no comparison with other tools is
  claimed.
- **Not decided:** the licence. Until the owner adds one, no licence is granted for this code.
- **Not published:** there are no crates.io releases and no release automation.

Continuous integration runs formatting, clippy, tests and rustdoc on macOS and a compile-only
check on Linux. Hosted runners have no Screen Recording or Accessibility grant, so CI exercises
only mock-backed and platform-free code.

## Documentation

- [docs/architecture.md](docs/architecture.md) — layering, data flow, threading, latency, testing
- [docs/permissions.md](docs/permissions.md) — TCC permissions and how to grant them
- [docs/contributing.md](docs/contributing.md) — build, test, bench, live tests, commit conventions
- [AGENTS.md](AGENTS.md) — rules for automated agents working in this tree
