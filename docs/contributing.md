# Contributing

How to build, test and benchmark the workspace, how live tests are gated, and the conventions
for commits. Automated agents working in this tree must also follow [`AGENTS.md`](../AGENTS.md),
which takes precedence where the two differ.

> No licence has been chosen for this project yet. Until one is added, be aware that the terms
> under which contributions would be distributed are undecided. Do not add a licence file or
> `license` metadata; that is the owner's decision. (`bindings/python/pyproject.toml` and
> `bindings/node/package.json` currently carry licence strings the owner has not confirmed.)

## Where things are

- `crates/` — the Cargo workspace, 19 crates: `cu-core`; the platform crates `cu-capture`,
  `cu-input`, `cu-ax`, `cu-apps`, `cu-ocr`; the services `cu-image`, `cu-query`, `cu-observe`,
  `cu-wait`, `cu-safety`, `cu-record`; the frontends `cu-mcp`, `cu-daemon`, `cu-agent`; the
  entry points `computer-use` (facade), `cu-cli` (the `cu` binary), `cu-ffi` (C ABI); and
  `cu-bench`. See [architecture.md](architecture.md).
- `bindings/python`, `bindings/node` — separate packages, excluded from the workspace, each
  with its own `Cargo.lock`.
- `testapp/` — the Swift fixture app that live tests and live benchmarks drive. Not a crate.
- `docs/` — these pages, `docs/research/`, and `docs/benchmarks/` (results and methodology).
- `scripts/` — `check.sh`, `doctest-docs.sh`, `refresh-lock.sh`, `loc.sh`, `live-tests.sh`.

## Prerequisites

- A stable Rust toolchain with `rustfmt` and `clippy` (`rustup component add rustfmt clippy`).
  Three versions matter:
  - **Minimum: 1.88**, the workspace's `rust-version`. The floor is set by dependencies in
    `Cargo.lock`, not by this code: `proptest` 1.12 needs 1.88 (tests), `jpeg-encoder` 0.7.1
    needs 1.87 and `criterion` 0.8 needs 1.86 (benches). The `msrv` CI job proves it with
    `cargo check --workspace --all-targets --locked` on that toolchain.
  - **Pinned: 1.98.1**, `RUST_PINNED` in `.github/workflows/ci.yml`. Every blocking CI job uses
    it, so a new stable release with new lints cannot turn `main` red on a commit that changed
    nothing. It is bumped deliberately. Use it locally if you want exactly CI's lints.
  - **Latest stable**: a non-blocking "latest stable (advisory)" job runs clippy with whatever
    stable is current, so what the next bump will need is visible beforehand.
- A supported desktop session for real backends: macOS, Windows, or Linux/X11.
  [Linux setup](linux.md) lists the Python dependencies and the isolated read-only smoke test.
  Other unsupported targets still compile and return `Error::Unsupported`.
- For the bindings: Python 3.11 or later with `maturin`; Node.js 18.17 or later (CI uses 22).
- For the fixture app and the `cu-ffi` Swift example: the Xcode command-line tools.
- Optional: [`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny) for the dependency
  audit.

## Build and check

```sh
cargo build --workspace
scripts/check.sh              # the workspace checks CI runs, in the same order
scripts/check.sh cu-core      # the same, limited to one or more crates
```

`scripts/check.sh` clears `CU_LIVE_TESTS`, runs every step even if an earlier one fails, and
exits non-zero if any failed. A step whose tool is missing (maturin, npm, cargo-deny, swiftc,
the minimum toolchain) is reported as skipped. `scripts/check.sh --rust-only` stops after the
workspace steps. Its header comment is the reference; at the time of writing the steps are:

| Step | Command |
| --- | --- |
| Formatting | `cargo fmt --all -- --check` |
| Lints | `cargo clippy --workspace --all-targets --locked -- -D warnings` |
| Tests | `cargo test --workspace --locked --no-fail-fast` |
| API docs | `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --keep-going` |
| Examples in Markdown | `scripts/doctest-docs.sh` |
| Minimum toolchain (if installed) | `cargo +<rust-version> check --workspace --all-targets --locked` |
| Dependency audit (if `cargo-deny` is installed) | `cargo deny --all-features --locked check advisories bans sources` |
| Bindings: formatting | `cargo fmt --manifest-path bindings/<python or node>/Cargo.toml -- --check` |
| Python binding | wheel built with maturin into a throwaway virtualenv under the target directory, then `pytest` |
| Node binding | `npm ci --ignore-scripts`, `npm run build`, lock file and typings drift check, the test files by glob, `npm run typecheck` |
| Fixture app | `testapp/build.sh` (built, never launched) |

Given crate names (`scripts/check.sh cu-core cu-ax`) it runs only the first four steps, for
those crates. Unlike CI, the script runs every test, including the ones CI keeps out of its
blocking steps on hosted runners. Set `CU_CHECK_TOOLCHAIN=1.98.1` to use CI's pinned toolchain.

Because every cargo step uses `--locked`, a manifest change needs its lock file refreshed
first. `scripts/refresh-lock.sh` does that against a clean export of `HEAD` rather than the
working tree, so other people's uncommitted manifest edits in a shared checkout do not leak
into it; `--all` includes the two bindings' lock files and `--check` only reports.

When several people or agents build in the same checkout, give each its own target directory
so they do not wait on each other's cargo lock, and build one crate at a time:

```sh
export CARGO_TARGET_DIR="$PWD/target/<your-crate>"
cargo test -p <your-crate>
cargo clippy -p <your-crate> --all-targets -- -D warnings
```

### Style

- Formatting is whatever `cargo fmt` produces with the checked-in `rustfmt.toml`
  (110 columns). Do not hand-format around it.
- Clippy must be clean with warnings denied. If a lint is wrong for a specific line, use a
  targeted `#[allow(...)]` with a comment saying why, not a crate-wide allow.
- Public items get doc comments that tell a caller what they need to know. Rustdoc warnings
  (broken intra-doc links and the like) fail CI.
- `unsafe` lives in small modules behind safe wrappers, and every `unsafe` block carries a
  `// SAFETY:` comment.
- Platform code is behind `#[cfg(target_os = "macos")]`, with an `Error::Unsupported` fallback
  so the crate builds everywhere.
- New third-party dependencies should be justified by what they save; the audit workflow
  rejects git and non-crates.io sources.

### Dependencies and the lock file

- `[workspace.dependencies]` in the root `Cargo.toml` offers, for `name.workspace = true`:
  `cu-core`, `serde`, `serde_json` and `thiserror` (shared by every crate); the sibling crates
  that something depends on (`computer-use`, `cu-agent`, `cu-apps`, `cu-ax`, `cu-capture`,
  `cu-daemon`, `cu-image`, `cu-input`, `cu-mcp`, `cu-observe`, `cu-ocr`, `cu-query`,
  `cu-record`, `cu-safety`, `cu-wait`; the leaves `cu-bench`, `cu-cli` and `cu-ffi` are not
  listed); and the third-party crates that more than one crate declares with the same version
  requirement (`block2`, `jpeg-encoder`, `libc`, `objc2`, `png`, `proptest`, `xxhash-rust`).
  Features stay with the member: `png = { workspace = true, features = [...] }` adds to the
  shared entry. `criterion` and the `objc2` framework crates are not shared because their
  users ask for different versions.
- Platform crates depend on `cu-core` only, not on each other. A service or frontend crate
  that can use a sibling makes it an optional feature.
- **`Cargo.lock` is committed and CI builds with `--locked`.** If you change a dependency, the
  updated lock file has to land in the same push, or every job fails at resolution. During a
  multi-agent wave, agents do not edit the root manifest or the lock file (see `AGENTS.md`);
  the coordinator or CI owner refreshes the lock.
- `bindings/python` and `bindings/node` have their own `Cargo.lock` files (and Node its
  `package-lock.json`), also committed. The Node job fails if building changes `Cargo.lock` or
  the generated `lib/native.d.ts`.

### Examples in documentation

Rust code blocks in `README.md` and the top-level `docs/*.md` are compiled and run by
`scripts/doctest-docs.sh` (it honours `CARGO_TARGET_DIR`), and by the "docs examples" CI job.

- A block fenced as `rust` is compiled **and run**. It may use `computer_use` (the facade with
  its default features, which re-exports the sibling crates), `cu_core`, `cu_image`,
  `cu_observe`, `cu_query` and `serde_json`. It must run against `Computer::mock()` or
  `cu_core::mock::MockComputer` and must never touch the real screen or input.
- A snippet that has to show the real backend (`Computer::new()`, `system_backend()`) is fenced
  as `rust,no_run`: compiled, not executed.
- Every other block needs an explicit language (`sh`, `text`, `toml`, `json`, `python`, `js`,
  `c`), because rustdoc treats an unlabelled block as Rust.
- Do not show code that has not been compiled. For other languages, copy from an example or
  test that CI runs and link to it.

## Tests

There are five kinds, and it matters which one you are writing.

1. **Unit tests** for anything that does not need the OS. This should be most of them.
2. **Mock-backed tests** for anything written against `cu_core::Backend`. Use
   `cu_core::mock::MockComputer`, set up the state you need, and assert on
   `mock.events()` / `mock.take_events()`.
3. **Read-only platform tests** that call the real OS without changing anything: listing
   displays, windows and apps, checking permissions, reading an accessibility tree, capturing
   a frame in memory. These run in a normal `cargo test`, so they must **skip, not fail**, when
   a permission is missing — check first and return early with a message.
4. **In-process fixture tests** that run real OS code against something the test process
   itself owns and that needs no permission: `cu-ax` reading its own transparent, never-key
   windows; `cu-ocr` recognising text drawn into memory; `cu-capture` feeding its callback
   synthetic sample buffers. They must not activate the process or take focus.
5. **Live tests** — see below.

Tests of a built artefact follow the same rule as the rest: `cu-cli` runs the `cu` binary with
`--mock`, `cu-ffi` builds and runs its examples against the mock, and the Python and Node
suites use `Computer.mock()` and a mock-backed daemon.

Tests must never write screenshots outside `target/` or a temporary directory, never send
screen contents anywhere, and never trigger a permission prompt.

### Live tests

A live test is any test that moves the real mouse, types on the real keyboard, performs an
accessibility action, or launches, focuses or quits an application. On a developer's machine
that is a test that can click on, type into or close whatever happens to be in front.

Live tests are therefore gated twice:

- they are marked `#[ignore]`, so `cargo test` does not run them; **and**
- they return immediately unless the environment variable `CU_LIVE_TESTS=1` is set, so
  `cargo test -- --ignored` on its own does not run them either.

The shape of a live test:

```rust
/// True only when the person at the keyboard has opted in to real input.
fn live_tests_enabled() -> bool {
    std::env::var("CU_LIVE_TESTS").is_ok_and(|v| v == "1")
}

#[test]
#[ignore = "injects real input; run with scripts/live-tests.sh"]
fn clicks_the_real_mouse() {
    if !live_tests_enabled() {
        eprintln!("skipped: set CU_LIVE_TESTS=1 to run live tests");
        return;
    }
    // ... build the real backend and act on a window the test itself created ...
}
```

To run them, deliberately, on a machine where you are happy for that to happen:

```sh
scripts/live-tests.sh cu-input                 # one crate
scripts/live-tests.sh cu-input click           # one crate, tests matching "click"
scripts/live-tests.sh --all                    # everything
```

The script asks for confirmation, refuses to run in CI, sets `CU_LIVE_TESTS=1`, passes
`--ignored`, and runs one test at a time because live tests share one cursor and one keyboard
focus. Before running it: save your work, close anything you would not want typed into, grant
the terminal the permissions described in [permissions.md](permissions.md), and keep your hands
off the mouse and keyboard until it finishes.

CI never sets `CU_LIVE_TESTS`; every job that runs tests asserts that it is unset first.
Automated agents must not run live tests, and `scripts/live-tests.sh` is for humans only.

When writing a live test, make it act only on something it created or on the fixture app,
restore what it changed, and release every button and key it pressed even when an assertion
fails.

### The fixture app

`testapp/` is CUTestApp, a native app with a known UI: every control has a stable accessibility
identifier and a fixed frame, and every interaction goes into a journal served over a Unix
socket ([`testapp/README.md`](../testapp/README.md),
[`testapp/PROTOCOL.md`](../testapp/PROTOCOL.md)). Live tests and `cu-bench live` drive it
instead of real apps.

```sh
testapp/build.sh            # -> testapp/build/CUTestApp.app
testapp/smoke.sh            # build, launch in the background, check the socket protocol, quit
```

`smoke.sh` launches an app, so automated agents working under `AGENTS.md` must not run it;
`build.sh` only compiles. The owner's step-by-step procedure for the live paths is
[`crates/cu-apps/VALIDATION.md`](../crates/cu-apps/VALIDATION.md).

## Benchmarks

Speed is the point of the project, so claims about it need measurements.

- Put criterion benches for hot paths in the crate's `benches/` directory, with a `[[bench]]`
  entry (`harness = false`) in its `Cargo.toml`.
- Run them with `cargo bench -p <crate>`, optionally followed by `-- <filter>`. Benches build
  with the release profile (fat LTO, one codegen unit), so the first build is slow.
- A bench that needs a permission, or the real screen, must skip cleanly when it cannot run.
  A bench must never inject input unless `CU_LIVE_TESTS=1`, exactly like a test.
- `cu-bench` is the cross-crate latency suite; `cargo run -p cu-bench --release -- run` runs
  everything that is safe on any machine (no input, no permission prompts) and writes a result
  directory. Results, labels and methodology are in
  [docs/benchmarks/README.md](benchmarks/README.md); the procedure for the live scenarios is
  [docs/benchmarks/RUNBOOK.md](benchmarks/RUNBOOK.md).
- The **Benchmarks** workflow in GitHub Actions is triggered manually and takes an optional
  crate, a filter and a runner image. Hosted runners are shared virtual machines without
  Screen Recording or Accessibility: use that workflow to compare two commits on the same
  image, not as a source of absolute numbers.
- Do not put a number in documentation, a commit message or a comment unless you measured it,
  and say on what hardware and macOS version, under what load, and on what data (mock,
  fixture, synthetic or the live OS). Do not write comparisons with other tools that you have
  not run on the same machine in the same session.

`scripts/loc.sh` prints a line count per crate, binding and the fixture app, which is occasionally useful for seeing where
the code is; its header comment says what it counts.

## Commits

- **Small and frequent.** One logical step per commit — a type, a function with its tests, a
  fix — and every commit compiles.
- **Subject line:** `<area>: <what changed>`, imperative, no trailing period. The area is the
  crate name (`cu-ax: batch attribute reads`) or `docs`, `ci`, `infra` for repository-level
  work.
- **Body** (optional): why, and anything a reviewer could not guess from the diff.
- **Commit only your own paths.** Stage explicit paths; never `git add -A` or `git commit -a`
  in a shared tree.
- **Do not rewrite shared history:** no force-push, rebase, amend or reset of commits that
  have been pushed to `main`.
- Never commit secrets, screenshots of a real desktop, or recorded trajectories that contain
  real screen contents.
- Commits made by an AI agent end with the `Co-Authored-By:` trailer given in `AGENTS.md`.

Humans contributing from a fork should open a pull request against `main`; CI runs on pull
requests with a read-only token.

## Continuous integration

[ci-status.md](ci-status.md) describes every job, what is skipped on hosted runners and why,
and the current state. The summary:

| Workflow | Trigger | What it does |
| --- | --- | --- |
| `ci.yml` | push to `main`, pull requests, manual | The jobs in the next table. A newer push supersedes a run in progress; a manually dispatched run is not cancelled by the next push. |
| `bench.yml` | manual | Runs criterion benches for one crate or the workspace on `macos-26` or `macos-15` and uploads the results as an artifact. For comparing two commits on the same image, not for quoting. |
| `audit.yml` | weekly, when a manifest, a lock file or `deny.toml` changes, manual | `cargo deny check` against `deny.toml`, as a matrix of three packages (workspace, Python binding, Node binding) by two check sets (`advisories`; `bans sources`), with `--all-features --locked`. |

The `ci.yml` jobs, and how to run the same thing locally:

| Job | Runner | What it runs |
| --- | --- | --- |
| rustfmt | `ubuntu-24.04` | `cargo fmt --all -- --check`, then `cargo fmt --manifest-path bindings/python/Cargo.toml -- --check` and the same for `bindings/node` (the bindings are outside the workspace, so `--all` does not reach them). |
| `macos-26`, `macos-15` | each | `cargo clippy --workspace --all-targets --locked -- -D warnings`, then the tests with `--locked --no-fail-fast` in blocking steps (the workspace without `cu-ax` and `cu-ocr`, minus the tests named in `HOSTED_SKIP`; `cu-ax` without its in-process AppKit fixture; `cu-ocr`, whose Vision tests are advisory on `macos-15`), with `-A` for the four lints in `MSRV_LINTS` on the clippy step, then advisory steps that run everything that was kept out and print what the runner is permitted to do. Tests run even when clippy fails. [ci-status.md](ci-status.md) explains each exclusion. |
| rustdoc | `macos-26` | `cargo doc --workspace --no-deps --locked --keep-going` with warnings denied. |
| docs examples | `macos-26` | `scripts/doctest-docs.sh`. |
| linux (compile only) | `ubuntu-24.04` | `cargo check --workspace --all-targets --locked`. From a Mac: `rustup target add x86_64-unknown-linux-gnu`, then the same command with `--target x86_64-unknown-linux-gnu`. |
| msrv | `macos-26` | Checks that `rust-version` in the root manifest equals `RUST_MSRV`, then `cargo check --workspace --all-targets --locked` on that toolchain. |
| latest stable (advisory) | `macos-26` | `cargo clippy --workspace --all-targets --locked --keep-going -- -D warnings` on current stable. Not blocking. |
| cu-ffi (header drift, C example) | `macos-26` | `cargo test -p cu-ffi --locked --test header`, then `cargo test -p cu-ffi --locked --test examples`. |
| python binding | `macos-26`, Python 3.11 and 3.13 | In `bindings/python`: `maturin build --release --out dist`, install the wheel with `pytest`, `numpy` and `pillow`, `python -m pytest`, then `git diff --exit-code -- Cargo.lock` (the build must not have had to change the lock file). The suite uses the mock and a mock-backed in-process daemon only. |
| node binding | `macos-26`, Node 22 | In `bindings/node`: `npm ci --ignore-scripts`, `npm run build`, `git diff --exit-code -- lib/native.d.ts`, `node --test "test/*.test.mjs" "test/*.test.cjs"` (not `npm test`, whose `node --test test/` fails on Node 22), `npm run typecheck`, then `git diff --exit-code -- Cargo.lock`. |
| fixture app | `macos-26`, `macos-15` | `testapp/build.sh --force`, then checks that the bundle is complete and signed. The app is never launched. |

**CI never sets `CU_LIVE_TESTS`**, and every job that runs tests asserts that it is unset.
Hosted runners are not permission-less: the runner process holds Screen Recording,
Accessibility, event posting and Input Monitoring on both images, so some read-only real-OS paths do execute there,
on a slow virtual machine with a virtual display. Tests that need a permission the runner
lacks skip; the ones that fail under those conditions are advisory and listed in
[ci-status.md](ci-status.md).

Actions are pinned to commit SHAs and updated by Dependabot. Workflows run with a read-only
token. There is no release or publish automation.

Licence checking in `cargo-deny` is configured but switched off until the project has a licence
of its own; see the note in `deny.toml`.
