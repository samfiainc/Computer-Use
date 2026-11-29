#!/bin/sh
# Bring the committed lock files up to date with the committed manifests.
#
#   scripts/refresh-lock.sh            # root Cargo.lock
#   scripts/refresh-lock.sh --all      # also bindings/python/Cargo.lock and bindings/node/Cargo.lock
#   scripts/refresh-lock.sh --check    # change nothing; exit 1 if a lock file is stale
#
# CI builds with --locked, so a manifest change that is pushed without its lock file turns
# every job red. This script resolves against a clean export of HEAD, not the working tree:
# when several people (or agents) share one checkout, the working tree holds other people's
# uncommitted manifest edits, and a lock file generated from it does not match what is
# actually committed. Existing pins are kept; only entries the manifests now require are
# added, and entries nothing uses any more are dropped.
#
# The refreshed files are left in the working tree for you to review and commit:
#   git add Cargo.lock && git commit -m "Update Cargo.lock" -- Cargo.lock

set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

check=0
locks=Cargo.lock
for arg in "$@"; do
  case $arg in
    --all) locks="Cargo.lock bindings/python/Cargo.lock bindings/node/Cargo.lock" ;;
    --check) check=1 ;;
    *)
      sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//'
      exit 2
      ;;
  esac
done

work=$(mktemp -d "${TMPDIR:-/tmp}/cu-lock.XXXXXX")
trap 'rm -rf "$work"' EXIT INT TERM
git archive HEAD | tar -x -C "$work"

stale=0
for lock in $locks; do
  manifest=$(dirname "$lock")/Cargo.toml
  before=$(cksum <"$work/$lock")
  cargo metadata --format-version 1 --manifest-path "$work/$manifest" >/dev/null
  if [ "$before" = "$(cksum <"$work/$lock")" ]; then
    echo "up to date: $lock"
  elif [ "$check" -eq 1 ]; then
    echo "STALE: $lock (run scripts/refresh-lock.sh)"
    stale=1
  else
    cp "$work/$lock" "$lock"
    echo "refreshed:  $lock"
  fi
done
exit "$stale"
