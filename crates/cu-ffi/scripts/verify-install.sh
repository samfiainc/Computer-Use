#!/bin/sh
# Packaging check, no publishing: install the library under a scratch prefix exactly as a
# release would (scripts/install.sh), then build and run C consumers against the INSTALLED
# files only — through the pkg-config file (dynamic and static) and through the CMake
# package — and check that a Rust panic comes back as CU_ERR_PANIC in the release library.
#
#   scripts/verify-install.sh            # builds, installs to <target>/cu-ffi-install, verifies
#
# Environment: CARGO_FLAGS and CU_FFI_PANIC are passed on to install.sh; CC (default cc).
# Nothing outside cargo's target directory is written. Runs on the mock backend only.
set -eu

crate=$(cd "$(dirname "$0")/.." && pwd)
cd "$crate"
target_dir=${CARGO_TARGET_DIR:-$(cargo metadata --format-version 1 --no-deps |
  sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')}
prefix="$target_dir/cu-ffi-install"
work="$target_dir/cu-ffi-install-check"
rm -rf "$prefix" "$work"
mkdir -p "$work"
cc=${CC:-cc}

sh scripts/install.sh "$prefix"

for f in lib/libcu_ffi.a include/computer_use.h include/module.modulemap \
  lib/pkgconfig/computer_use.pc lib/cmake/ComputerUse/ComputerUseConfig.cmake \
  lib/cmake/ComputerUse/ComputerUseVersion.txt lib/cmake/ComputerUse/ComputerUseStaticLibs.txt; do
  [ -f "$prefix/$f" ] || { echo "missing from the install: $f" >&2; exit 1; }
done
cmp include/computer_use.h "$prefix/include/computer_use.h"

# pkg-config when it exists; otherwise read the same fields out of the .pc file, so the
# file is exercised either way.
pc="$prefix/lib/pkgconfig/computer_use.pc"
if command -v pkg-config >/dev/null 2>&1; then
  export PKG_CONFIG_PATH="$prefix/lib/pkgconfig"
  cflags=$(pkg-config --cflags computer_use)
  libs=$(pkg-config --libs computer_use)
  static_libs=$(pkg-config --libs --static computer_use)
  pkg-config --exists "computer_use = $(cat "$prefix/lib/cmake/ComputerUse/ComputerUseVersion.txt")"
else
  echo "pkg-config is not installed; reading $pc directly"
  field() { sed -n "s|^$1: *||p" "$pc" | sed "s|\${includedir}|$prefix/include|g; s|\${libdir}|$prefix/lib|g"; }
  grep -q "^prefix=$prefix\$" "$pc"
  cflags=$(field Cflags)
  libs=$(field Libs)
  static_libs="$libs $(field Libs.private)"
fi

run() {
  out=$("$@")
  printf '%s\n' "$out"
  [ "$(printf '%s\n' "$out" | tail -n 1)" = ok ] || { echo "$1 did not finish with ok" >&2; exit 1; }
}

for program in example selftest; do
  # Dynamic: the installed dylib has an @rpath install name.
  # shellcheck disable=SC2086
  "$cc" -std=c11 -Wall -Wextra -Werror -pedantic $cflags "examples/c/$program.c" $libs \
    "-Wl,-rpath,$prefix/lib" -o "$work/$program-dynamic"
  run "$work/$program-dynamic"
  # Static: libcu_ffi.a plus the system libraries rustc reported. Naming the archive itself
  # keeps the linker from preferring the dylib next to it.
  # shellcheck disable=SC2086
  "$cc" -std=c11 -Wall -Wextra -Werror -pedantic $cflags "examples/c/$program.c" \
    "$prefix/lib/libcu_ffi.a" $(printf '%s' "$static_libs" | sed "s|-L$prefix/lib||; s|-lcu_ffi||") \
    -o "$work/$program-static"
  run "$work/$program-static"
done
if command -v otool >/dev/null 2>&1; then
  otool -L "$work/selftest-dynamic" | grep -q "@rpath/libcu_ffi.dylib"
  ! otool -L "$work/selftest-static" | grep -q libcu_ffi
fi

if command -v cmake >/dev/null 2>&1; then
  for static in OFF ON; do
    cmake -S cmake/example -B "$work/cmake-$static" "-DComputerUse_DIR=$prefix/lib/cmake/ComputerUse" \
      "-DComputerUse_USE_STATIC=$static" -DCMAKE_BUILD_TYPE=Release >/dev/null
    cmake --build "$work/cmake-$static" >/dev/null
    DYLD_LIBRARY_PATH="$prefix/lib" LD_LIBRARY_PATH="$prefix/lib" run "$work/cmake-$static/example"
  done
else
  echo "cmake is not installed; skipped the CMake consumer"
fi

echo "verified the install at $prefix"
