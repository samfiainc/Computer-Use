#!/bin/bash
# Builds CUTestApp, launches it in the background (never activated), checks the control
# socket protocol (ping/read/clear/query/reset/set_frame/hit_test/wait/subscribe/layout), and
# quits it. Pass --hidden-only to skip phase 2, which orders in transparent click-through
# windows.
set -euo pipefail
cd "$(dirname "$0")"
./build.sh
exec /usr/bin/python3 tools/smoke.py "$@"
