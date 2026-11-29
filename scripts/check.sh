#!/bin/sh
# Run the checks CI runs (.github/workflows/ci.yml), in the same order.
#
#   scripts/check.sh                 # workspace, bindings, fixture app
#   scripts/check.sh --rust-only     # workspace only: skip the bindings and the fixture app
#   scripts/check.sh cu-core cu-ax   # only these crates (fmt, clippy, test, doc)
#
# Every step runs even if an earlier one fails; the exit status is non-zero if any failed.
# A step whose tool is missing (maturin, npm, cargo-deny, swiftc, a toolchain) is reported as
# skipped, not failed. Live tests never run from here: CU_LIVE_TESTS is cleared. Use
# scripts/live-tests.sh for those.
#
# Cargo runs with --locked, as in CI: if a manifest changed, refresh Cargo.lock first
# (`cargo metadata --format-version 1 >/dev/null`) and commit it with the change.
#
# Environment:
#   CARGO_TARGET_DIR   keep this build separate from other cargo invocations
#   CU_CHECK_TOOLCHAIN toolchain for the main steps, e.g. 1.98.1 to match CI's RUST_PINNED
#                      (default: whatever `cargo` resolves to)

set -u

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root" || exit 1
unset CU_LIVE_TESTS

rust_only=0
if [ "${1:-}" = --rust-only ]; then
  rust_only=1
  shift
fi

if [ "$#" -eq 0 ]; then
  scope=--workspace
  fmt_scope=--all
  whole=1
else
  scope=
  for crate in "$@"; do
    scope="$scope -p $crate"
  done
  fmt_scope=$scope
  whole=0
fi

cargo=cargo
if [ -n "${CU_CHECK_TOOLCHAIN:-}" ]; then
  cargo="cargo +$CU_CHECK_TOOLCHAIN"
fi

failed=
skipped=
step() {
  name=$1
  shift
  printf '\n==> %s\n    %s\n' "$name" "$*"
  if "$@"; then
    printf '    ok: %s\n' "$name"
  else
    printf '    FAILED: %s\n' "$name"
    failed="$failed $name"
  fi
}
skip() {
  printf '\n==> %s\n    skipped: %s\n' "$1" "$2"
  skipped="$skipped $1"
}
have() {
  command -v "$1" >/dev/null 2>&1
}
# Run a command line in a directory, for use as a step.
in_dir() {
  dir=$1
  shift
  (cd "$dir" && "$@")
}

# $cargo, $scope and $fmt_scope are deliberately unquoted: they hold several words.
# shellcheck disable=SC2086
{
  step fmt $cargo fmt $fmt_scope -- --check
  # The -A list is MSRV_LINTS in .github/workflows/ci.yml; keep the two in step.
  step clippy $cargo clippy $scope --all-targets --locked --keep-going -- -D warnings \
    -A clippy::chunks_exact_to_as_chunks -A clippy::unnecessary_map_or \
    -A clippy::manual_is_multiple_of -A clippy::manual_repeat_n
  step test $cargo test $scope --locked --no-fail-fast
  step doc env RUSTDOCFLAGS="-D warnings" $cargo doc $scope --no-deps --locked --keep-going
}

if [ "$whole" -eq 1 ]; then
  step markdown-examples "$root/scripts/doctest-docs.sh"

  # The declared minimum (rust-version in the root Cargo.toml) must really build everything.
  msrv=$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml)
  if have rustup && rustup run "$msrv" rustc --version >/dev/null 2>&1; then
    step msrv cargo "+$msrv" check --workspace --all-targets --locked
  else
    skip msrv "toolchain $msrv is not installed (rustup toolchain install $msrv --profile minimal)"
  fi

  if have cargo-deny; then
    step deny cargo deny --all-features --locked check advisories bans sources
  else
    skip deny "cargo-deny is not installed (cargo install cargo-deny)"
  fi
fi

if [ "$whole" -eq 1 ] && [ "$rust_only" -eq 0 ]; then
  # The bindings are separate packages, excluded from the workspace, with their own lock files.
  # shellcheck disable=SC2086
  {
    step python-fmt $cargo fmt --manifest-path bindings/python/Cargo.toml -- --check
    step node-fmt $cargo fmt --manifest-path bindings/node/Cargo.toml -- --check
  }

  # Python: build the wheel, install it into a throwaway virtualenv, run pytest on the mock.
  py=
  for candidate in python3.13 python3.12 python3.11 python3.14 python3; do
    if have "$candidate" &&
      "$candidate" -c 'import sys; sys.exit(sys.version_info < (3, 11))' 2>/dev/null; then
      py=$candidate
      break
    fi
  done
  if [ -z "$py" ]; then
    skip python "needs Python 3.11 or newer"
  else
    python_binding() {
      work=${CARGO_TARGET_DIR:-$root/target}/check-python
      rm -rf "$work" && mkdir -p "$work" &&
        "$py" -m venv "$work/venv" &&
        "$work/venv/bin/python" -m pip install -q --disable-pip-version-check \
          "maturin>=1.9.4,<2" "pytest>=8" "numpy>=1.24" "pillow>=10" &&
        (cd bindings/python &&
          "$work/venv/bin/maturin" build --release --locked --out "$work/dist" \
            --interpreter "$work/venv/bin/python") &&
        "$work/venv/bin/python" -m pip install -q --disable-pip-version-check "$work"/dist/*.whl &&
        (cd bindings/python && "$work/venv/bin/python" -m pytest -q)
    }
    step python python_binding
  fi

  # Node: build the addon, check the generated typings did not drift, run the suite.
  if have npm; then
    step node-install in_dir bindings/node npm ci --ignore-scripts
    step node-build in_dir bindings/node npm run build
    step node-generated git diff --exit-code -- bindings/node/Cargo.lock bindings/node/lib/native.d.ts
    # Named by glob rather than `npm test` (`node --test test/`), which Node 22 rejects.
    step node-test in_dir bindings/node node --test "test/*.test.mjs" "test/*.test.cjs"
    step node-typecheck in_dir bindings/node npm run typecheck
  else
    skip node "npm is not installed"
  fi

  # The Swift fixture app. Built only; this script never launches it.
  if [ "$(uname -s)" = Darwin ] && have xcrun && xcrun --find swiftc >/dev/null 2>&1; then
    step testapp testapp/build.sh
  else
    skip testapp "needs macOS with the Swift toolchain (xcode-select --install)"
  fi
fi

if [ "$whole" -eq 1 ]; then
  printf '\nNot covered here: the Linux compile-only job and the advisory latest-stable job.\n'
  printf 'To reproduce the first:\n'
  printf '  rustup target add x86_64-unknown-linux-gnu\n'
  printf '  cargo check --workspace --all-targets --locked --target x86_64-unknown-linux-gnu\n'
fi

if [ -n "$skipped" ]; then
  printf '\nSkipped:%s\n' "$skipped"
fi
if [ -n "$failed" ]; then
  printf '\nFAILED:%s\n' "$failed"
  exit 1
fi
printf '\nAll checks that ran passed.\n'
