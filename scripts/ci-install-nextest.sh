#!/bin/sh
# Install a pinned, checksum-verified cargo-nextest into $CARGO_HOME/bin. Used by the Windows
# jobs in .github/workflows/ci.yml (Git Bash on an x86_64 Windows runner).
#
# Pinned rather than `curl https://get.nexte.st/latest/... | tar`: an unpinned download runs
# whatever was published last, unverified, on a runner that holds the checkout. Dependabot does
# not see this file; to bump, take the version and the x86_64-pc-windows-msvc .tar.gz digest
# from https://github.com/nextest-rs/nextest/releases and change both lines below.

set -eu

version=0.9.152
sha256=0384fc89a5a547d4fd5e183fcc101d31dba2837feafd8e64d5ea003a0ddb1941
target=x86_64-pc-windows-msvc

case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) ;;
  *)
    echo "ci-install-nextest.sh: only the $target build is pinned here" >&2
    exit 1
    ;;
esac

url="https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$version/cargo-nextest-$version-$target.tar.gz"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM

curl -fsSL --retry 5 --retry-all-errors -o "$work/nextest.tar.gz" "$url"
(cd "$work" && echo "$sha256  nextest.tar.gz" | sha256sum -c -)
tar -xzf "$work/nextest.tar.gz" -C "${CARGO_HOME:-$HOME/.cargo}/bin"
cargo nextest --version
