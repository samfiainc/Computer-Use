# The VNC path: screen and input without the guest's HTTP server

`cu_osworld::vnc` reads the guest's screen from, and sends input to, QEMU's VNC server
(RFB 3.8 on the host's loopback) instead of the OSWorld control server inside the guest.
Accessibility and application control are unchanged (HTTP).

## Enabling it

```sh
CU_OSWORLD_VNC=127.0.0.1:15900 cu-osworld-mcp --url http://127.0.0.1:15000
```

or, in code, `cu_osworld::connect_vnc(url, "127.0.0.1:15900")`, which returns the `Backend`
and the `Arc<VncClient>` (for `wait_stable` / `wait_change`). With the variable unset the
binary behaves exactly as before. The port is the one `bench/osworld/qemu_vm.py` passes to
`-vnc` (`CU_OSWORLD_VNC_PORT`, default 15900). The step gate and step log sit above the
backend and record the same lines either way.

## What it does

| Piece | Behaviour |
|---|---|
| `VncClient` | One background thread: connect (no auth, shared), full update once, then incremental requests. Raw rectangles are compared with the local framebuffer before they are copied. Reconnects every 200 ms while the server is away. |
| Damage | `sequence()` advances only when a pixel (or the screen size) really changed; `damage()` / `damage_since(seq)` give the changed bounding rectangle; the same picture after a reconnect keeps its sequence. |
| `frame()` / `VncScreen::capture` | The local framebuffer as a `Bgra8` frame. Frames with the same sequence share one buffer; a new one costs one 8.3 MB copy. Crops and `max_dimension` scalings are cached per sequence. |
| `wait_stable(quiet, max)` | Returns once nothing changed for `quiet`, confirmed by the server (see below). |
| `wait_change(since, max)` | Returns at the first change after sequence `since`. |
| `VncInput` | PointerEvent / KeyEvent with X11 keysyms; pacing per device; HTTP fallback for what QEMU's keyboard and pointer cannot do. |

### Why "no update arrived" needs a probe

QEMU looks at its display on a timer: every 30 ms while updates flow, backing off by 50 ms per
idle tick up to 3 s (`ui/vnc.c`, `vnc_refresh`). An incremental request is answered only when
something changed. After a few seconds of calm, a change could therefore take hundreds of
milliseconds to be reported, and "nothing arrived for 100 ms" would prove nothing.

Two facts from the QEMU source fix this:

* any client message other than SetPixelFormat / SetEncodings / FramebufferUpdateRequest resets
  the timer to 30 ms and, if a refresh is overdue, runs it at once. The client sends a QEMU
  "extended key event" releasing key code 0, which QEMU drops (the key is not down), purely
  for that side effect — only to servers whose desktop name starts with `QEMU`;
* a non-incremental request must be answered by the next refresh, together with every change
  that refresh found.

A *probe* is both: the kick plus a non-incremental request for one pixel on the bottom row
(22 bytes out, about 80 back). When the answer to a probe sent at `t` arrives, the framebuffer
is known to contain everything QEMU had seen by `t`. `frame` probes when the last confirmation
is older than 100 ms (and waits for the answer: 0.2–6 ms measured), and keeps probing every
8 ms while it is being polled, so a polling caller never waits. `wait_stable` accepts a quiet
period only when a probe sent after its end has been answered, which adds up to one refresh
(30 ms) to `quiet`.

### Encodings

Only Raw. A whole 1920x1080 screen is 8.3 MB; over loopback, including the comparison with
the old contents and the copy into a new frame, that takes 2.3 ms (`cargo bench -p cu-osworld
--bench vnc`, in-process server); connecting to QEMU and receiving the first frame takes
29–42 ms in all. Incremental updates are a few 16-pixel tiles. Hextile or ZRLE would move the cost
into QEMU's encoder for no gain on loopback, so none is implemented.

### The pointer is not in the picture

The guest draws its pointer on a hardware cursor plane (virtio-gpu); QEMU passes it to VNC
viewers as a separate cursor shape, not as pixels. So frames from `VncScreen` carry no pointer
(the HTTP screenshot paints one in), `show_cursor` has no effect, and moving the pointer alone
is not damage — which is what a settle loop wants.

## What the guest needs between input events

All measured with `examples/vnc_live.rs` against the published OSWorld ARM image (Ubuntu 22.04,
GNOME on Xorg, libinput) under QEMU 11.1.3 with `usb-kbd` and `usb-tablet` on `qemu-xhci`.

**Keyboard: one scancode per 10.9 ms.** The emulated USB keyboard is read once per polling
interval (`bInterval` 10 ms) and hands over one scancode per read. 300 characters (646
scancodes) arrive in 7.05–7.12 s whether they are sent in 4.9 s or 9.3 s; sent all at once,
only the first ~340 events survive, and a dropped key *release* leaves the key auto-repeating
in the guest. `Pacing` therefore allows a burst of 8 scancodes and then one per 12 ms (the
navigation keys and Super cost two). Consequence: text over VNC lands at about 45 characters a
second.

**Text: VNC up to ~20 characters, the HTTP helper beyond.** The helper needs 130–160 ms to
start and then types at 14.3 ms a character through XTest, which has no polling limit.
`type_text` estimates both and takes the faster; text with any character outside printable
ASCII goes to the helper whole. QEMU maps keysyms to keys of its own `en-us` keymap:
`eacute`, `EuroSign` and Unicode keysyms (`0x01000000 + code point`) were sent and nothing
arrived, so there is no way to type them over VNC. Mixed sequences were checked for order
(20 rounds of VNC / HTTP / VNC / HTTP typing, 20 rounds of `"ab é cd"` then `"xy"`: all exact).

| Text | VNC keys: last character on screen | HTTP helper |
|---|---|---|
| 5 characters | 114–150 ms | 231–290 ms |
| 12 characters | 269–309 ms | 350–451 ms |
| 25 characters | 593 ms | 508–530 ms |
| 50 characters | 1190 ms | 833–916 ms |
| 100 characters | 2384 ms | 1486–1582 ms |

**Mouse buttons: 40 ms between a release and the next press of the same button.** libinput
treats a release followed by a press within 25 ms as contact bounce and swallows both:

| Gap between the clicks of a double click | 0 ms | 10 ms | 20 ms | 26 ms | 30 ms | 40 ms |
|---|---|---|---|---|---|---|
| Recognised as double clicks, of 10 | 0 | 0 | 3 | 8–10 | 10 | 10 |

Forty single right clicks at different places, back to back: 1 arrived with no gap, 38 of 40
with 26 ms, 40 of 40 (each at the aimed pixel) with 30 and 40 ms. The driver waits out the
rest of 40 ms before pressing a button it has just released; a first click costs nothing.

**Pointer moves and the wheel: no pause needed.** The tablet is polled every millisecond and
QEMU merges consecutive moves and wheel notches. 100 notches arrive as 100 scroll events at
1–4 ms pacing; a move sent with a wheel notch reaches GTK 0–2 ms before it. The pointer bucket
(8 events, then one per 2 ms) only guards QEMU's 15-slot queue against button changes in
bulk. Horizontal wheel buttons (RFB 6 / 7) are not mapped by QEMU: nothing arrived, so
`scroll` with `dx` uses the HTTP helper (about 200 ms).

**Drags** press, dwell 60 ms, move in steps of at most 25 px at least 8 ms apart, dwell 60 ms,
release — at least 200 ms in all. GTK received the press, every held move and the release at
the right pixel even with all pauses at zero; the dwells are kept for drag-and-drop targets
that answer asynchronously (XDND), which was not measured.

**Not sent over VNC** (HTTP instead): media keys (QEMU masks keysyms to 16 bits, so
`XF86AudioRaiseVolume` would become Pause), F13 and up, and Ctrl+Alt+1..9, which QEMU keeps for
its own console switching.

## Measurements

Dev VM: 2 vCPUs, 3 GB, same image as the benchmark's; host M-series Mac. Medians unless a range
is given. "First damage" and "last change" are counted from just before the call.

### Capture

| | HTTP (`GET /screenshot` + PNG decode) | VNC |
|---|---|---|
| Desktop with wallpaper (1.2 MB PNG) | 398–435 ms (552–888 ms in another run) | — |
| Application windows (96–139 kB PNG) | 46–150 ms | — |
| Any screen, polled every 2 ms | — | 0.001 ms (p90 0.036 ms, worst 23 ms) |
| Any screen, after 2.5 s without contact | — | 0.4–1.5 ms (worst 6.5 ms) |
| Screen that just changed (new 8.3 MB frame) | — | 0.18–0.57 ms |
| `max_dimension` 1280, unchanged screen | — | under 0.001 ms (cached) |
| Connect and receive the first frame | — | 29–42 ms |

In-process (criterion): unchanged `frame()` 80 ns; a 64x64 change to a new frame 165 µs; a
full-screen Raw change to a new frame 2.3 ms.

### Input: call time, first damage, last change

| Action | VNC | HTTP |
|---|---|---|
| Click that repaints a window | 0 / 36 / 61 ms | 223 / 223 / 245 ms |
| Key press, one character | 0 / 64 / 93 ms | 139 / 147 / 174 ms |
| Ctrl+A | 0 / 31–61 / 64–113 ms | 210–232 ms call |
| Scroll, 3 notches | 0 / 32 / 55 ms | 148 / 149 / 170 ms |

A key press shows later than a click (64 ms against 36 ms); the keyboard's 10 ms poll is the
likely reason, but that was not isolated.

### One agent step: click, wait for the screen, look

| | Time |
|---|---|
| VNC: click, `wait_stable(100 ms)`, capture | 156–161 ms, of which 100 ms is the quiet period |
| HTTP: click, screenshots until two agree (flat window) | 315–433 ms |
| HTTP: click, one screenshot, no settling (flat window) | 268–318 ms |

Through the MCP server (`cu-osworld-mcp`, same calls, dev VM): `screenshot` 1–6 ms with VNC
against 43–64 ms; `press_key` 261–347 ms against 463–520 ms; `scroll` 139 ms against 356 ms; a
two-step `batch` 377 ms against 739 ms. Most of what remains is cu-mcp's own settling.

### Click to settled, desktop operations (VNC)

| Operation | First damage | Settled (last change) |
|---|---|---|
| Toggle the Activities overview | 60–93 ms | 143–562 ms |
| Open / close the system menu | 31–64 ms | 74–598 ms |
| Context menu on the desktop, then Esc 400 ms later | 403 ms | 445–464 ms |

(The ranges are two runs, before and after restoring the VM from its snapshot.)

### Reconnect

Restoring the dev VM from its snapshot (`qemu_vm.py revert`, 2.8 s) under a connected client:
connection reported down, up again 2.07 s later, the restored screen arrived 39 ms after
that as one change.

## Accessibility tree timing (unchanged, HTTP)

| Application | `get_ui_tree` path, visible only | Everything | OSWorld's `GET /accessibility` |
|---|---|---|---|
| Chromium (new window) | 156–448 ms, 83 elements | 241–363 ms, 233 elements | 2051 ms, 292 kB |
| LibreOffice Calc (empty sheet) | 636–936 ms, 247 elements | 2.98–3.96 s, 2088 elements | 2286 ms, 1.2 MB |
| LibreOffice Writer (empty document) | 306–449 ms, 173 elements | 1.36–1.45 s, 1092 elements | 1057 ms, 664 kB |

Where the time goes, from a profile of the helper inside the guest:

* Fixed cost per call, about 70–80 ms: the control server starts a Python process (a helper
  call that does nothing takes 21–29 ms end to end), which imports pyatspi (49 ms cold, 17–25 ms
  warm together with lxml) and finds the active application over X11 and AT-SPI (19–28 ms).
* The walk: 1.2–2.7 ms per element (96 ms for 73 nodes in Chromium, 247 ms for 134 in Writer,
  518 ms for 195 in Calc). Every element costs ten or more synchronous D-Bus round trips to the
  application (name, role, states, attributes, extents, and one query each for the Text, Value
  and Action interfaces whether or not the element has them).
* Calc only: finding the visible cells takes about 220 ms on top (about 900 child lookups and
  970 character-count calls for one screen of cells).

Nothing was installed or changed in the guest. Things that would cut this, none done here: keep
the helper running between calls (saves the fixed 70–80 ms); ask for the Text / Value / Action
interfaces only on roles that have them; fetch cells through the Table interface's row and
column extents instead of probing each cell.

## Not covered

* Authentication, TLS, and encodings other than Raw: QEMU on loopback needs none.
* A VM started with `-k <layout>` would make the kick log a warning per probe in QEMU; the
  launcher here does not use it.
* Drag-and-drop between applications was exercised only as press / held moves / release in a
  test window.
* The keyboard's 10.9 ms per scancode is a property of `usb-kbd`; a `virtio-keyboard-pci`
  device in the VM would be the place to remove it.
