#!/bin/sh
# Build the release library and install it, the header, the Swift module map, the pkg-config
# file and the CMake package under a prefix.
#
#   scripts/install.sh [PREFIX]            # default: /usr/local
#
# Environment:
#   CARGO_FLAGS   extra flags for cargo, e.g. "--no-default-features" for a library without
#                 the real macOS backend (mock and daemon client only).
#   CU_FFI_PANIC  "unwind" (default) or "abort". The workspace release profile is
#                 panic=abort, which is right for the toolkit's own binaries but wrong for a
#                 library loaded into somebody else's process: a Rust panic would kill the
#                 host. This script therefore builds with unwinding, so a panic is caught at
#                 the boundary and returned as CU_ERR_PANIC. Set "abort" only if you prefer
#                 a smaller library and a crash (cu_panic_aborts() then returns 1).
#
# Layout:
#   PREFIX/lib/libcu_ffi.{dylib,so}  PREFIX/lib/libcu_ffi.a
#   PREFIX/include/computer_use.h    PREFIX/include/module.modulemap
#   PREFIX/lib/pkgconfig/computer_use.pc
#   PREFIX/lib/cmake/ComputerUse/ComputerUseConfig.cmake (+ version and static-libs files)
set -eu

prefix=${1:-/usr/local}
crate=$(cd "$(dirname "$0")/.." && pwd)
cd "$crate"

# `cargo rustc --print native-static-libs` reports what a static link needs (frameworks on
# macOS, libm/libdl/pthread elsewhere) while building every crate type.
log=$(mktemp)
trap 'rm -f "$log"' EXIT
case "${CU_FFI_PANIC:-unwind}" in
  unwind | abort) ;;
  *) echo "CU_FFI_PANIC must be unwind or abort" >&2; exit 2 ;;
esac
# Overrides `panic` of the workspace's [profile.release] for this build only.
export CARGO_PROFILE_RELEASE_PANIC="${CU_FFI_PANIC:-unwind}"
# shellcheck disable=SC2086
cargo rustc -p cu-ffi --release ${CARGO_FLAGS:-} -- --print native-static-libs 2>&1 | tee "$log"
static_libs=$(sed -n 's/^note: native-static-libs: //p' "$log" | tail -n 1)

target_dir=${CARGO_TARGET_DIR:-$(cargo metadata --format-version 1 --no-deps |
  sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')}
release="$target_dir/release"
# "path+file:///.../cu-ffi#0.1.0" → "0.1.0"
version=$(cargo pkgid -p cu-ffi | sed 's/.*[#@]//')

mkdir -p "$prefix/lib/pkgconfig" "$prefix/lib/cmake/ComputerUse" "$prefix/include"
cp "$release/libcu_ffi.a" "$prefix/lib/"
if [ -f "$release/libcu_ffi.dylib" ]; then
  cp "$release/libcu_ffi.dylib" "$prefix/lib/"
  # Cargo bakes the build path into the library's install name; make it relocatable.
  install_name_tool -id "@rpath/libcu_ffi.dylib" "$prefix/lib/libcu_ffi.dylib"
elif [ -f "$release/libcu_ffi.so" ]; then
  cp "$release/libcu_ffi.so" "$prefix/lib/"
fi
cp include/computer_use.h include/module.modulemap "$prefix/include/"
cp cmake/ComputerUseConfig.cmake "$prefix/lib/cmake/ComputerUse/"
printf '%s\n' "$version" > "$prefix/lib/cmake/ComputerUse/ComputerUseVersion.txt"
printf '%s\n' "$static_libs" > "$prefix/lib/cmake/ComputerUse/ComputerUseStaticLibs.txt"
sed -e "s|@PREFIX@|$prefix|g" -e "s|@VERSION@|$version|g" -e "s|@LIBS_PRIVATE@|$static_libs|g" \
  computer_use.pc.in > "$prefix/lib/pkgconfig/computer_use.pc"

echo "installed computer-use $version to $prefix"
