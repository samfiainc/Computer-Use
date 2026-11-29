#!/bin/sh
# Regenerate include/computer_use.h from the Rust source with cbindgen.
#
# cbindgen runs as a library inside the `header` integration test, so nothing needs to be
# installed. The same test (without the environment variable) fails when the header drifts.
set -eu
cd "$(dirname "$0")/.."
CU_FFI_UPDATE_HEADER=1 cargo test -p cu-ffi --no-default-features --test header -- --quiet
echo "wrote $(pwd)/include/computer_use.h"
