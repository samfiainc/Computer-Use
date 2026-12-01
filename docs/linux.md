# Linux

Linux/X11 is supported through the same `Backend` traits, `Computer` facade, `cu` CLI,
MCP server and daemon as macOS and Windows. The implementation promotes the existing
OSWorld benchmark backend into a local desktop backend; it is not a new HTTP service you
have to deploy.

## Supported desktop and dependencies

Use an **X11 session** with `DISPLAY` and the user's D-Bus session inherited by the process
running the harness. Native Wayland is not supported: use an Xorg session instead. An
XWayland display does not give access to the whole Wayland desktop. Headless machines need
a virtual X server such as Xvfb; a bare SSH shell without a display cannot drive a desktop.

On Ubuntu/Debian, install the system dependencies and create an environment that can see
the distribution's AT-SPI bindings:

```sh
sudo apt-get install python3-venv python3-xlib python3-pil python3-pyatspi python3-lxml wmctrl xdg-utils
python3 -m venv --system-site-packages .venv
.venv/bin/pip install pyautogui
export CU_LINUX_PYTHON="$PWD/.venv/bin/python"
cargo install --path crates/cu-cli --locked
cu displays
cu tree
```

`CU_LINUX_PYTHON` selects the Python interpreter; by default it is `python3`. The helper
imports capabilities on demand: screen/window reads do not require PyAutoGUI, and capture
and input do not require AT-SPI. Accessibility requires the applications themselves to
expose AT-SPI (including the browser's accessibility setting when necessary). Missing
modules or an unavailable desktop return errors, not permission prompts.

| Capability | Linux implementation |
| --- | --- |
| Capture | Pillow's X11 capture; region/window crop and size limits in Rust |
| Input | X11/PyAutoGUI; clicks and chords batched into one helper request |
| Accessibility | AT-SPI, normalized roles and stable process/path element handles |
| Apps/windows | X11 EWMH, desktop entries, `wmctrl` and `xdg-open` |
| OCR | Not bundled; attach a recognizer to your backend if needed |
| Coordinates | One point per X11 screen pixel; one combined X screen |

This is a Python-assisted X11 backend, not a native Wayland or all-Rust backend. It does
not yet provide per-monitor DPI mapping, event-driven AT-SPI waits, or background-window
input. Application enumeration means processes owning top-level X11 windows, not every
running process.

## Connect a harness once

For local Rust harnesses, existing `Computer::new()` / `computer_use::system_backend()`
select Linux automatically. Code that only needs backend traits can depend on `cu-linux`
directly, without the MCP frontend. The helper stays alive for the lifetime of the backend:
there is no HTTP round trip, helper upload, or Python process spawn on each operation.
Local text entry does not inherit the benchmark's 12 ms inter-character pacing. The
facade's native capture/accessibility/input-timing configuration fields are not mapped to
this helper yet; Linux uses helper defaults. Nondefault event-posting options are rejected
rather than silently sending background-targeted input to the foreground.

For an MCP client, use the same configuration as other platforms:

```json
{
  "mcpServers": {
    "computer": {
      "command": "cu",
      "args": ["mcp"],
      "env": { "CU_LINUX_PYTHON": "/absolute/path/to/.venv/bin/python" }
    }
  }
}
```

Keep one server process alive for the full run. Shell/JSON harnesses can use `cu session`
(one JSON response per input line) rather than starting a CLI process for every step. Use
`ctrl+c` / `ctrl+s` for Linux shortcuts; the core `cmd` modifier represents Super, not Ctrl.
Use `--mock` when developing a harness without touching a desktop.

### Existing OSWorld VMs

The benchmark's existing HTTP and optional VNC transports remain available. The official
CLI also selects them explicitly, without recompiling or writing a wrapper:

```sh
cu --osworld http://127.0.0.1:15000 mcp
cu --osworld http://127.0.0.1:15000 --vnc 127.0.0.1:15900 session
```

The VNC path keeps a framebuffer and a socket connection alive for screen/input, while
accessibility and app control still use the guest HTTP server. See
[the VNC transport guide](../crates/cu-osworld/docs/vnc.md) for protocol/security limits.
The Rust facade offers explicit OSWorld/VNC constructors under its `remote` feature;
low-level integrations can call `cu_osworld::connect` / `connect_vnc` directly. Disable
`cu-osworld`'s default features if you only need its backend transports, not its standalone
MCP binary and step-budget gate.

Treat guest HTTP and unauthenticated VNC as trusted-local-network transports. Keep them on
loopback or behind a secured tunnel; do not expose them publicly. The local helper uses
private process pipes and does not open a network listener.

## Verification

Unit/protocol tests do not need a desktop. The reproducible read-only integration check
creates its own Xvfb display, D-Bus session, window manager and GTK fixture; it does not
inject keyboard/mouse input or use a developer's desktop:

```sh
sudo apt-get install xvfb xauth dbus-x11 openbox python3-gi gir1.2-gtk-3.0
scripts/linux-smoke.sh
```

Linux CI checks the workspace, tests/clippy for the Linux/harness paths, and runs this
isolated read-only check. Input delivery, arbitrary desktop environments and hardware/DPI
combinations are not validated by this check. Do not mistake synthetic VNC benchmark
numbers for desktop end-to-end latency.

To isolate the process-startup improvement without injecting input or reading screen content:

```sh
xvfb-run -a python3 scripts/linux-helper-bench.py --samples 100
cargo bench -p cu-osworld --bench vnc
```

The first comparison times the same read-only screen-size request with a fresh Python
process versus a warm helper. It does **not** measure screen capture, action delivery, or an
agent step. The VNC suite includes sparse full-screen updates and unchanged-frame reads.
Run benchmarks on an otherwise idle machine before interpreting differences.
