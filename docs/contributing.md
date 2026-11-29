# Contributing

How to build, test and benchmark the workspace, how live tests are gated, and the conventions
for commits. Automated agents working in this tree must also follow [`AGENTS.md`](../AGENTS.md),
which takes precedence where the two differ.

> No licence has been chosen for this project yet. Until one is added, be aware that the terms
> under which contributions would be distributed are undecided.

## Prerequisites

- A recent stable Rust toolchain with `rustfmt` and `clippy` (`rustup component add rustfmt
  clippy`). The workspace declares `rust-version = "1.80"`; CI currently builds with the latest
  stable only, so the declared minimum is not yet verified.
- macOS for the real backends. The workspace also has to compile on Linux, where platform
  crates return `Error::Unsupported`.
- Optional: [`cargo-deny`](https://github.com/EmbarkStudios/cargo-deny) for the dependency
  audit.

## Build and check

```sh
cargo build --workspace
scripts/check.sh              # what CI runs, in the same order
scripts/check.sh cu-core      # the same, limited to one or more crates
```

`scripts/check.sh` runs, and CI enforces:

| Step | Command |
| --- | --- |
| Formatting | `cargo fmt --all -- --check` |
| Lints | `cargo clippy --workspace --all-targets -- -D warnings` |
| Tests | `cargo test --workspace` |
| API docs | `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` |
| Examples in Markdown | `scripts/doctest-docs.sh` |
| Dependency audit (if `cargo-deny` is installed) | `cargo deny check advisories bans sources` |

CI additionally runs `cargo check --workspace --all-targets` on Linux. To reproduce that from a
Mac: `rustup target add x86_64-unknown-linux-gnu`, then
`cargo check --workspace --all-targets --target x86_64-unknown-linux-gnu`.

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
- Depend on `cu-core` and the shared workspace dependencies with `*.workspace = true`. New
  third-party dependencies should be justified by what they save; the audit workflow rejects
  git and non-crates.io sources.

### Examples in documentation

Rust code blocks in `README.md` and `docs/*.md` are compiled and run by
`scripts/doctest-docs.sh`. Fence a block as `rust` only if it should compile and pass; give
every other block an explicit language (`sh`, `text`, `toml`), because rustdoc treats an
unlabelled block as Rust. Do not show code that has not been compiled.

## Tests

There are four kinds, and it matters which one you are writing.

1. **Unit tests** for anything that does not need the OS. This should be most of them.
2. **Mock-backed tests** for anything written against `cu_core::Backend`. Use
   `cu_core::mock::MockComputer`, set up the state you need, and assert on
   `mock.events()` / `mock.take_events()`.
3. **Read-only platform tests** that call the real OS without changing anything: listing
   displays, windows and apps, checking permissions, reading an accessibility tree, capturing
   a frame in memory. These run in a normal `cargo test`, so they must **skip, not fail**, when
   a permission is missing — check first and return early with a message.
4. **Live tests** — see below.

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

CI never sets `CU_LIVE_TESTS`; the workflow asserts that it is unset before running tests.
Automated agents must not run live tests.

When writing a live test, make it act only on something it created (its own window or a
dedicated test app), restore what it changed, and release every button and key it pressed even
when an assertion fails.

## Benchmarks

Speed is the point of the project, so claims about it need measurements.

- Put criterion benches for hot paths in the crate's `benches/` directory, with a `[[bench]]`
  entry (`harness = false`) in its `Cargo.toml`.
- Run them with `cargo bench -p <crate>`, optionally followed by `-- <filter>`. Benches build
  with the release profile (fat LTO, one codegen unit), so the first build is slow.
- A bench that needs a permission, or the real screen, must skip cleanly when it cannot run.
  A bench must never inject input unless `CU_LIVE_TESTS=1`, exactly like a test.
- The **Benchmarks** workflow in GitHub Actions is triggered manually and takes an optional
  crate and filter. Hosted runners are shared virtual machines without Screen Recording or
  Accessibility: use that workflow to compare two commits on the same image, not as a source
  of absolute numbers.
- Do not put a number in documentation, a commit message or a comment unless you measured it,
  and say on what hardware and macOS version. Do not write comparisons with other tools that
  you have not run.

`scripts/loc.sh` prints a per-crate line count, which is occasionally useful for seeing where
the code is.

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

| Workflow | Trigger | What it does |
| --- | --- | --- |
| `ci.yml` | push to `main`, pull requests | rustfmt; clippy, tests and Markdown examples on `macos-26` and `macos-15`; rustdoc with warnings denied; compile-only check on Linux. |
| `bench.yml` | manual | Runs criterion benches for one crate or the workspace and uploads the results as an artifact. |
| `audit.yml` | weekly, and when manifests change | `cargo deny check` for advisories, banned crates and sources. |

Actions are pinned to commit SHAs and updated by Dependabot. Workflows run with a read-only
token. There is no release or publish automation.

Licence checking in `cargo-deny` is configured but switched off until the project has a licence
of its own; see the note in `deny.toml`.
