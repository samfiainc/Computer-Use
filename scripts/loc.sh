#!/bin/sh
# Count lines of Rust per crate.
#
#   scripts/loc.sh
#
# Columns: files, total lines, blank lines, comment-only lines (// /// //!), and the rest
# ("code"). Block comments and test modules are not separated out; this is a quick size
# gauge, not a metrics tool. Counts src/, tests/, benches/ and examples/ of each crate.

set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"

printf '%-14s %6s %8s %8s %8s %8s\n' crate files lines blank comment code
for dir in crates/*/; do
  [ -f "${dir}Cargo.toml" ] || continue
  name=$(basename "$dir")
  find "$dir" -name target -prune -o -type f -name '*.rs' -print |
    LC_ALL=C sort |
    {
      files=0
      list=
      while IFS= read -r f; do
        files=$((files + 1))
        list="$list
$f"
      done
      if [ "$files" -eq 0 ]; then
        printf '%s 0 0 0 0 0\n' "$name"
      else
        printf '%s\n' "$list" | sed '/^$/d' | tr '\n' '\0' | xargs -0 cat |
          awk -v name="$name" -v files="$files" '
            /^[[:space:]]*$/ { blank++; next }
            /^[[:space:]]*\/\// { comment++; next }
            { code++ }
            END { printf "%s %d %d %d %d %d\n", name, files, NR, blank, comment, code }'
      fi
    }
done |
  awk '
    { printf "%-14s %6d %8d %8d %8d %8d\n", $1, $2, $3, $4, $5, $6
      f += $2; l += $3; b += $4; c += $5; k += $6 }
    END { printf "%-14s %6d %8d %8d %8d %8d\n", "total", f, l, b, c, k }'
