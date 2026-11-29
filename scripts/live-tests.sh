#!/bin/sh
# Run the live tests: the ones that are #[ignore]d and gated on CU_LIVE_TESTS=1 because they
# move the real mouse, type on the real keyboard, perform accessibility actions, or launch,
# focus and quit apps on THIS machine.
#
#   scripts/live-tests.sh <crate> [test-name-filter]
#   scripts/live-tests.sh --all   [test-name-filter]
#
# Before running:
#   * save your work and close anything you would not want clicked on or typed into;
#   * grant the terminal Screen Recording and Accessibility (see docs/permissions.md);
#   * do not touch the mouse or keyboard until it finishes.
#
# The script refuses to run in CI and asks for confirmation unless CU_LIVE_CONFIRM=yes is set.
# Automated agents working in this repository must not run it (see AGENTS.md).

set -eu

usage() {
  sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'
  exit 2
}

[ "$#" -ge 1 ] || usage
case $1 in
  -h | --help) usage ;;
  --all) scope=--workspace ;;
  -*) usage ;;
  *) scope="-p $1" ;;
esac
shift
filter=${1:-}

if [ -n "${CI:-}" ] || [ -n "${GITHUB_ACTIONS:-}" ]; then
  echo "live-tests.sh: refusing to run in CI; live tests need a real, permitted desktop session" >&2
  exit 1
fi
if [ "$(uname -s)" != Darwin ]; then
  echo "live-tests.sh: live tests only exist on macOS" >&2
  exit 1
fi

if [ "${CU_LIVE_CONFIRM:-}" != yes ]; then
  if [ ! -t 0 ]; then
    echo "live-tests.sh: not a terminal; set CU_LIVE_CONFIRM=yes to run unattended" >&2
    exit 1
  fi
  printf 'This will send REAL mouse and keyboard input to this Mac (%s).\n' "$scope"
  printf 'Type "yes" to continue: '
  read -r answer
  if [ "$answer" != yes ]; then
    echo "Aborted." >&2
    exit 1
  fi
fi

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

# One test at a time: live tests share the one cursor, keyboard focus and frontmost app.
# $scope is deliberately unquoted: it may hold two words.
# shellcheck disable=SC2086
if [ -n "$filter" ]; then
  CU_LIVE_TESTS=1 cargo test $scope -- --ignored --test-threads=1 "$filter"
else
  CU_LIVE_TESTS=1 cargo test $scope -- --ignored --test-threads=1
fi
