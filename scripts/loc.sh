#!/bin/sh
# Count lines of source per component.
#
#   scripts/loc.sh
#
# Rows: every crate under crates/ (Rust), then the two binding packages split into their Rust
# half and their Python / JavaScript+TypeScript half, then the Swift fixture app.
#
# Columns: files, total lines, blank lines, comment-only lines, and the rest ("code"). A
# comment-only line starts with // (Rust, JS, TS, Swift) or # (Python). Block comments,
# docstrings and test modules are not separated out; this is a quick size gauge, not a
# metrics tool. Build output (target, node_modules, build, dist, __pycache__) and generated
# or vendored files are not excluded beyond those directories.

set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

# count <label> <dir> <comment-regex> <extension>...
# Prints "label files lines blank comment code" for the files under dir with those extensions.
count() {
  label=$1
  dir=$2
  comment=$3
  shift 3
  expr=
  for ext in "$@"; do
    expr="$expr${expr:+ -o }-name *.$ext"
  done
  set -f
  # $expr is deliberately unquoted: it holds the find expression's words (globbing is off).
  # shellcheck disable=SC2086
  find "$dir" \( -name target -o -name node_modules -o -name build -o -name dist \
    -o -name __pycache__ -o -name .venv \) -prune -o -type f \( $expr \) -print0 |
    LC_ALL=C sort -z |
    xargs -0 awk -v label="$label" -v comment="$comment" '
      FNR == 1 { files++ }
      { lines++ }
      /^[[:space:]]*$/ { blank++; next }
      $0 ~ comment { comments++; next }
      { code++ }
      END { printf "%s %d %d %d %d %d\n", label, files, lines, blank, comments, code }' /dev/null
  set +f
}

slashes='^[[:space:]]*//'
hash='^[[:space:]]*#'

{
  for dir in crates/*/; do
    [ -f "${dir}Cargo.toml" ] || continue
    count "$(basename "$dir")" "$dir" "$slashes" rs
  done
  count bindings/python:rust bindings/python "$slashes" rs
  count bindings/python:python bindings/python "$hash" py pyi
  count bindings/node:rust bindings/node "$slashes" rs
  count bindings/node:js+ts bindings/node "$slashes" js cjs mjs ts
  count testapp:swift testapp "$slashes" swift
  count testapp:python testapp "$hash" py
} |
  awk '
    BEGIN { printf "%-24s %6s %8s %8s %8s %8s\n", "component", "files", "lines", "blank", "comment", "code" }
    { printf "%-24s %6d %8d %8d %8d %8d\n", $1, $2, $3, $4, $5, $6
      f += $2; l += $3; b += $4; c += $5; k += $6 }
    END { printf "%-24s %6d %8d %8d %8d %8d\n", "total", f, l, b, c, k }'
