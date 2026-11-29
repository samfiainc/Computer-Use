#!/bin/sh
# Run the checks CI runs (.github/workflows/ci.yml), in the same order.
#
#   scripts/check.sh                 # whole workspace
#   scripts/check.sh cu-core cu-ax   # only these crates
#
# Every step runs even if an earlier one fails; the exit status is non-zero if any failed.
# Live tests never run from here: CU_LIVE_TESTS is cleared. Use scripts/live-tests.sh for those.
#
# Set CARGO_TARGET_DIR to keep your build separate from other cargo invocations.

set -u

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root" || exit 1
unset CU_LIVE_TESTS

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

failed=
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

# $scope and $fmt_scope are deliberately unquoted: they hold several words.
# shellcheck disable=SC2086
{
  step fmt cargo fmt $fmt_scope -- --check
  step clippy cargo clippy $scope --all-targets -- -D warnings
  step test cargo test $scope
  step doc env RUSTDOCFLAGS="-D warnings" cargo doc $scope --no-deps
}

if [ "$whole" -eq 1 ]; then
  step markdown-examples "$root/scripts/doctest-docs.sh"
  if command -v cargo-deny >/dev/null 2>&1; then
    step deny cargo deny check advisories bans sources
  else
    printf '\n==> deny\n    skipped: cargo-deny is not installed (cargo install cargo-deny)\n'
  fi
  printf '\nNot covered locally: the Linux compile-only job. To reproduce it, run\n'
  printf '  cargo check --workspace --all-targets --target x86_64-unknown-linux-gnu\n'
  printf 'after `rustup target add x86_64-unknown-linux-gnu`.\n'
fi

if [ -n "$failed" ]; then
  printf '\nFAILED:%s\n' "$failed"
  exit 1
fi
printf '\nAll checks passed.\n'
