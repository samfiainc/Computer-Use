# Working in this repository

A Rust toolkit that lets AI agents see and control macOS, Windows, and Linux/X11 desktops: screen capture, synthetic input,
accessibility, app/window control, OCR, plus the frontends (MCP server, daemon, CLI, FFI, LLM
adapters) that expose it. The goal is to be the fastest computer-use stack on supported desktops — every
primitive should cost microseconds to low milliseconds — and trivially embeddable.

## Layout

- `crates/cu-core` — platform-free types and backend traits (`ScreenCapture`, `InputDriver`,
  `Accessibility`, `AppControl`, `TextRecognizer`), the `Backend` bundle, and `mock::MockComputer`.
  **Read `crates/cu-core/src` in full before writing code.** Everything speaks these types.
- `crates/cu-*` — one concern per crate. Platform crates implement core traits; frontend crates
  are written against `cu_core::Backend` and tested with `MockComputer`.
- `crates/cu-linux` — local Linux/X11 backend, composing `cu-osworld` adapters over a
  persistent Python helper. `docs/linux.md` covers dependencies and unsupported Wayland/OCR.
- `crates/cu-osworld` — shared local/HTTP helper transport and remote VNC benchmark backend;
  its standalone MCP binary and step gate are behind the default `mcp` feature.
- `docs/` — design notes and research.

Coordinates are global logical points, origin top-left of the main display, y down. Pixels only
appear inside `Frame`.

## Rules when several agents work at once

Many agents share this one working tree and the `main` branch simultaneously.

1. **Stay in your lane.** Only create or modify files under the paths you were assigned. Never
   edit the root `Cargo.toml`, `AGENTS.md`, or another crate. Declare the dependencies you need
   in your own crate's `Cargo.toml` (use `cu-core.workspace = true`, `serde.workspace = true`,
   `serde_json.workspace = true`, `thiserror.workspace = true` for the shared ones).
2. **Need something from `cu-core` that isn't there?** Don't edit it. Define what you need
   locally, and list the proposed core change in your final report.
3. **Keep your manifest valid at all times** — a broken `Cargo.toml` breaks the workspace for
   everyone. Don't depend on sibling crates other than `cu-core` unless your brief says so.
4. **Use your own build directory** so you don't wait on other agents' cargo locks:
   `export CARGO_TARGET_DIR=/Users/sam/Computer-Use/target/<your-crate>` and build with
   `-p <your-crate>`, never `--workspace`.
5. **Commit small and often, straight to `main`, and push.** One logical step per commit
   (a type, a function with its tests, a fix), each one compiling. Commit only your own paths:

   ```sh
   git add <your paths> && git commit -q -m "<crate>: <what changed>" \
     -m "Co-Authored-By: Claude Fable 5.2 <noreply@anthropic.com>" -- <your paths>
   git push -q origin main   # if rejected or index.lock is busy: sleep 1-3s and retry
   ```

   Never `git add -A`, `git commit -a`, rebase, reset, stash, amend, force-push, or touch
   another agent's uncommitted files. If `.git/index.lock` exists, wait and retry — do not
   delete it. Commits should be real units of work, not padding.

6. **Second wave onward:** the workspace is rustfmt-clean — run `cargo fmt -p <your-crate>`
   before every commit. Existing public APIs are depended on by sibling crates: change them
   additively only (new items, new defaulted trait methods, new optional config), never rename
   or remove. Depend on sibling crates only where your brief allows it, as optional features
   when the brief says so. `computer_use::system_backend() -> cu_core::Result<Backend>` is a
   fixed contract. Leave the root `Cargo.lock` uncommitted; the coordinator commits it.

## Safety — this is a real person's Mac

- **Never inject real input** (mouse, keyboard, AX actions) or launch/quit/focus apps on this
  machine while developing or testing. Tests that would do so must be `#[ignore]`d and also
  check `CU_LIVE_TESTS=1`, and you must not run them.
- Read-only calls (listing displays/windows/apps, checking permissions, reading the AX tree,
  capturing a frame in memory) are fine. Screen Recording / Accessibility permission may not be
  granted to this terminal: code must return `Error::PermissionDenied` cleanly, and tests must
  skip (not fail) when a permission is missing.
- Never trigger permission prompts in a loop, never write screenshots outside `target/` or a
  temp dir, never send screen contents anywhere.

## Quality bar

- Speed is the product. Avoid allocations and syscalls on hot paths, reuse buffers, cache what
  the OS lets you cache, and measure — add criterion benches (`benches/`) for hot paths.
- `unsafe` FFI is expected; keep it in small modules with safe wrappers and `// SAFETY:` notes.
  Prefer the `objc2` family (`objc2`, `objc2-foundation`, `objc2-app-kit`, `objc2-core-graphics`,
  `objc2-core-foundation`, `objc2-screen-capture-kit`, `objc2-vision`, ...) for Apple APIs.
  Check the current crate docs on docs.rs rather than trusting memory for API shapes.
- Platform crates must still compile on non-macOS (`#[cfg(target_os = "macos")]` the real
  implementation; return `Error::Unsupported` elsewhere).
- Unit-test everything that doesn't need the OS. `cargo test -p <crate>` and
  `cargo clippy -p <crate> --all-targets -- -D warnings` must pass before your final report.
- Public items get doc comments that say what a caller needs to know. No filler code, no
  placeholder `todo!()` left behind — if something is out of reach, leave it out and say so.

## Final report

End with: what you built (public API summary), what is verified vs. unverified (and why), any
proposed `cu-core` changes, and known gaps.
