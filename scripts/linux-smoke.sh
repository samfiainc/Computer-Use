#!/bin/sh
# Read-only checks on a separate virtual desktop, never the user's session.
set -eu
cd "$(dirname "$0")/.."
if [ "${1:-}" != --inside ]; then
    for tool in Xvfb xvfb-run dbus-run-session openbox /usr/bin/python3; do
        command -v "$tool" >/dev/null || { echo "Missing $tool; see docs/linux.md" >&2; exit 1; }
    done
    exec xvfb-run -a -s '-screen 0 1280x800x24 -nolisten tcp' dbus-run-session -- "$0" --inside
fi
work=$(mktemp -d)
fixture=
wm=
cleanup() {
    [ -z "$fixture" ] || kill "$fixture" 2>/dev/null || :
    [ -z "$wm" ] || kill "$wm" 2>/dev/null || :
    rm -rf "$work"
}
trap cleanup EXIT HUP INT TERM
unset CU_LIVE_TESTS WAYLAND_DISPLAY
export XDG_SESSION_TYPE=x11 NO_AT_BRIDGE=0
# Distro Python can see distro-installed GTK, Xlib and AT-SPI modules.
export CU_LINUX_PYTHON=/usr/bin/python3
openbox >"$work/openbox.log" 2>&1 &
wm=$!
/usr/bin/python3 scripts/fixtures/linux_app.py "$work/ready" >"$work/fixture.log" 2>&1 &
fixture=$!
i=0
while [ ! -s "$work/ready" ]; do
    i=$((i + 1))
    if [ "$i" -ge 100 ] || ! kill -0 "$fixture" 2>/dev/null; then
        cat "$work/fixture.log" >&2
        exit 1
    fi
    sleep 0.1
done
export CU_LINUX_FIXTURE_PID="$fixture" CU_LINUX_READ_TESTS=1
cargo test -p cu-linux --locked --test x11 -- --nocapture
# Exercise the public facade/CLI and a warm JSON-lines harness, not just the raw backend.
cargo build -p cu-cli --locked
cu="${CARGO_TARGET_DIR:-target}/debug/cu"
"$cu" --no-daemon --json displays
"$cu" --no-daemon screenshot --max-dim 128 -o "$work/screen.png"
test -s "$work/screen.png"
printf 'displays\ntree --app %s\n' "$fixture" | "$cu" --no-daemon session >"$work/session.jsonl"
cat "$work/session.jsonl"
/usr/bin/python3 - "$work/session.jsonl" <<'PYTEST'
import json
import sys
with open(sys.argv[1]) as stream:
    responses = [json.loads(line) for line in stream]
assert len(responses) == 2, responses
assert all(response.get("ok") is True for response in responses), responses
PYTEST
