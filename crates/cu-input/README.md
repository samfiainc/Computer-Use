# cu-input

Synthetic mouse and keyboard input for macOS through Quartz Event Services (`CGEvent`).
`SystemInput` implements `cu_core::InputDriver`. Planning and delivery are separate:
`Driver<S: EventSink>` turns requests into plain-data `SynthEvent`s, and a sink delivers them.
`CgSink` builds and posts real events. `RecordingSink` captures them, which is how the whole
crate is tested without injecting input into the machine it runs on.

```rust
use cu_core::{InputDriver, Point};
let input = cu_input::SystemInput::new()?;           // HID-level, foreground
input.click(Point::new(200.0, 150.0), Default::default(), 2, Default::default())?;
input.key_chord("cmd+shift+t".parse()?)?;
input.type_text("hello 👋\n")?;
```

## What it does

- **Mouse**: the right down, up and drag event types for every button, click state for
  double and triple clicks, relative deltas, and modifiers carried on the event flags.
  Pointer motion is instant by default, or eased.
- **Scroll**: pixel-precise and momentum-free, with sub-pixel carry-over and optional
  chunking.
- **Keys**: a complete `Key` to keycode table and layout-aware `Key::Char` (read from the
  current layout, cached, refreshed when the layout changes). Media keys are sent as
  `NX_SYSDEFINED` events. Keypad keys (`keycode::parse_key("kp_5")`, `parse_chord("cmd+kp_plus")`)
  travel as `Key::Raw` and get the NumericPad flag. Held keys auto-repeat via
  `Driver::hold_key(chord, duration, Some(KeyRepeat))`.
- **Text**: Unicode payloads in grapheme-safe chunks of up to 20 UTF-16 units. Runs of plain
  ASCII skip grapheme segmentation (about 7x faster on mostly-ASCII text). Two opt-in
  strategies: layout keycodes (`TextOptions::layout_keycodes`) for apps that ignore Unicode,
  and **paste** (`TextStrategy::Paste`) for long text. Paste saves the clipboard, writes the
  text marked transient and concealed, presses Cmd+V, then restores the clipboard only if
  nobody else wrote to it in the meantime. Input methods and dead keys are covered in the
  `text` module docs.
- **Per-app quirks** (`quirks`): built-in data for apps that ignore Unicode payloads (remote
  desktop, VM consoles, VNC) or drop bursts of events (Chromium, Electron). You can add
  overrides and a resolver hook. Apply them with `Driver::type_text_for_app`.
- **Background delivery** (`background`): see the next section.
- **Delivery confirmation** (`confirm`): `CgSink::set_observer` sends a `DeliveryTicket`
  (sequence number, event type, route, timestamp) for every posted event. Feed sightings from
  your own listen-only event tap into a `ConfirmationTracker`, and `wait_seen` returns as soon
  as the system has seen the event. This crate never creates a tap. Every event carries
  `kCGEventSourceUserData == SYNTHETIC_USER_DATA` (`"CU-INPUT"`) and a timestamp set when it
  is built. The `confirm` module docs spell out the full contract.

## Never stuck

- Every operation is a transaction. If an event fails, everything that operation pressed is
  released before the error is returned. A panic in the sink is rolled back the same way
  before the panic resumes.
- `release_all()`, also available as `InputDriver::release_all`, can be called from any
  thread at any time. It cancels an operation that is in flight on another thread before that
  operation's next press, move or text event (it returns `Error::Cancelled`), then releases
  every key, modifier, media key and button.
- An operation run inside a `cu_core::Interrupt` (`Interrupt::run`) stops the same way once
  the interrupt is tripped from another thread, but releases only what that operation
  pressed. Pauses are then taken in 2 ms slices, so a 30 s timed drag stops within a few
  milliseconds with its button let go where the pointer is. The daemon uses this for its kill
  switch and `cancel`.
- Releases are never refused: not by cancellation and not by background window checks.
  Button releases go to wherever the last mouse event went.
- Dropping the driver releases anything still held. `Driver::retarget` releases before it
  switches background targets.

## Background delivery

`SystemInput::for_window(WindowTarget::window(pid, window_id, frame), config)` delivers
events to one app window **without moving the user's cursor and without activating the
app**:

- **Public route** (default): `CGEventPostToPid`. Mouse events keep global coordinates and are
  stamped with the target window (`kCGMouseEventWindowUnderMousePointer` and
  `...ThatCanHandleThisEvent`, plus field 51, which AppKit reads as `NSEvent.windowNumber`)
  and with the target pid. Keyboard events go to the app's key window.
- **Refuse rather than misdeliver**: a press, move, drag or scroll outside the window frame
  fails with `Error::Blocked`.
- **Virtual cursor**: `cursor_position()` reports where the last background event went.
- `CgSink::last_route()` reports how each event was actually delivered.

### Private SkyLight route: cargo feature `skylight`, off by default

```toml
cu-input = { path = "...", features = ["skylight"] }
```

```rust
input.sink().set_pid_route(cu_input::PidRoute::SkyLight)?;
```

This route uses `SLEventPostToPid`, which also tickles the activity monitor the way real
input does. Chromium and Catalyst apps reportedly need that. It also stamps the window
location and, for keys, attaches an `SLSEventAuthenticationMessage`.

> **Private API.** It can break in any macOS release and is not App Store compatible. Symbols
> are resolved at runtime. If they are missing, events fall back to the public route.

`skylight::availability()` shows which symbols resolved, and
`skylight::set_keyboard_authentication(false)` turns off the most fragile step. The module docs
cover the research, including focus-without-raise records and the Chromium primer click, which
are documented but not implemented.

**Unverified.** None of this crate's automated tests post events. The planning, refusal
rules, field stamping and symbol resolution are unit-tested by reading constructed events
back. Actual delivery to real apps has to be validated with the live tests below.

## Windows

The same `Driver` plans the same events; on Windows the sink (still called `CgSink`, so
`SystemInput` is one type on both systems) translates them in `win::translate`, which is
platform-free and unit-tested on every OS. `windows/` only copies the records into `INPUT`
structs and calls the system.

| | Windows behaviour |
|---|---|
| Coordinates | Global logical points → per-monitor DPI physical pixels → `MOUSEEVENTF_ABSOLUTE \| MOUSEEVENTF_VIRTUALDESK` (0..65535 over the virtual screen, aimed at the pixel centre). The process is made Per-Monitor-DPI-Aware V2 on first use. |
| Mouse | One `SendInput` record per event, position included on presses and releases. Buttons left/right/middle/X1/X2, honouring swapped buttons. Windows decides double clicks itself; a separate single click that would merge into a double click waits out the double-click time (`TranslateOptions::separate_single_clicks`). |
| Modifiers | `cmd` → **Ctrl** (so `cmd+s` saves everywhere), `ctrl` → Ctrl (shared, reference-counted), `alt`/`option` → Alt, `shift` → Shift, `fn` → nothing. The Windows key is `win::keys::windows_key()` (`keycode::parse_key("win_key")`). Modifiers a click or flags-only keystroke needs are pressed around that event. |
| Keys | Virtual key + scan code + extended flag; main-block keys are positional and resolved on the foreground window's layout (`MapVirtualKeyEx`); `Key::Char` uses `VkKeyScanEx` (AltGr included). `win::keys::win_vk_key(vk)` sends any native virtual key. |
| Text | `KEYEVENTF_UNICODE` down/up pairs (surrogate pairs as two units), one `SendInput` per chunk of up to 20 units; CR/LF → Enter, Tab → Tab. Paste uses `CF_UNICODETEXT` with the clipboard saved and restored and the history/cloud-sync opt-out formats set, then Ctrl+V. |
| Scroll | `MOUSEEVENTF_WHEEL` / `HWHEEL`; 100 points = one notch (120 units), fractions carried; optional whole-notch mode for old apps. |
| Background | `SystemInput::for_window` (window id = `HWND`) posts `WM_KEY*` / `WM_CHAR` / `WM_*BUTTON*` / `WM_MOUSEWHEEL` to the target (focus window or the child under the point) without moving the cursor or focus. Posted modifiers do not change the target's key state, so shortcuts generally need the foreground route; see `win::post`. |
| Blocked input | Locked workstation / secure desktop → `Error::Blocked`; elevated foreground app while this process is not (UIPI) → `Error::PermissionDenied`. Every `INPUT` carries `dwExtraInfo = SYNTHETIC_USER_DATA`. `user_input_state()` reads the real cursor, modifiers and buttons. |

Live tests (`tests/live_windows.rs`) create their own window with an `EDIT` control and check
what it received; they run only with `CU_LIVE_TESTS=1` on the CI runner.

## Tests

```sh
export CARGO_TARGET_DIR=target/cu-input
cargo test -p cu-input                       # recording sink + CGEvent construction; posts nothing
cargo test -p cu-input --features skylight   # adds SkyLight symbol-resolution/stamping tests
cargo clippy -p cu-input --all-targets --features skylight -- -D warnings
```

The macOS construction tests read the private, uniquely named pasteboard they create. They
never read or write your clipboard.

## Validating live delivery (owner only)

These steps are part 4 of the ordered owner checklist for all five platform crates,
[`cu-apps/VALIDATION.md`](../cu-apps/VALIDATION.md): run its preflight and read-only parts first.

The live tests **post real input**. Each one is `#[ignore]`d and also requires
`CU_LIVE_TESTS=1`. They drive the fixture app in `testapp/` and check its event journal over
its control socket. The terminal needs the Accessibility permission. Without it, the tests
skip.

```sh
# 1. Build the fixture app and launch it in the background (not activated, cursor untouched).
testapp/build.sh
export CU_TESTAPP_SOCKET=/tmp/cu-testapp-$(id -u)-input.sock
open -g -n testapp/build/CUTestApp.app --args --socket "$CU_TESTAPP_SOCKET"

# 2. Background delivery: clicks, typing, chords, release_all, refusal outside the window.
#    Must not move your cursor or activate the app. Keep using the Mac normally meanwhile.
CU_LIVE_TESTS=1 cargo test -p cu-input --test live_testapp -- --ignored --test-threads=1 live_background

# 3. Paste strategy (saves and restores your clipboard; types instead if reading it could prompt).
CU_LIVE_TESTS=1 cargo test -p cu-input --test live_testapp -- --ignored --test-threads=1 live_paste

# 4. Private SkyLight route.
CU_LIVE_TESTS=1 cargo test -p cu-input --features skylight --test live_testapp -- --ignored --test-threads=1 live_skylight

# 5. Foreground HID click. MOVES THE REAL CURSOR: keep the fixture window visible and unobstructed.
CU_LIVE_TESTS=1 cargo test -p cu-input --test live_testapp -- --ignored --test-threads=1 live_hid
CU_LIVE_TESTS=1 cargo test -p cu-input --lib -- --ignored live_noop_mouse_move

# 6. Quit the fixture app.
echo '{"cmd":"quit"}' | nc -U "$CU_TESTAPP_SOCKET"
```

`--test-threads=1` is required because the tests share the app's state. Each test starts
with a `reset`.

## Benchmarks

```sh
cargo bench -p cu-input --bench construct
```

The benchmarks cover planning against `NullSink` (clicks, chords, text, scroll, hold with
repeat, paste, background planning, confirmation bookkeeping) and real `CGEvent` construction,
including window-targeted events. Nothing is posted.
