# Windows

The toolkit runs on Windows 10 (1903 or later) and Windows 11 with the same public API as on
macOS: the same `cu-core` traits, the same type names in every platform crate, and
`computer_use::system_backend()` returns a working `Backend`. Frontends (the facade, MCP
server, agent adapters, daemon, CLI, FFI) are written against `cu_core::Backend` and run
unchanged. This page is the Windows counterpart of [architecture.md](architecture.md) and
[permissions.md](permissions.md).

> **Verification status.** No Windows machine was used to write this port. Every Windows
> module is type-checked from macOS against `x86_64-pc-windows-gnu`, and unit tests plus
> clippy run on GitHub's `windows-latest` runner (the `windows-latest` CI job). The
> `#[ignore]`d live tests — which draw their own windows and send real input on the throwaway
> runner VM — run in the advisory `windows-latest live tests` job. See
> [ci-status.md](ci-status.md) for what currently passes; nothing here is measured on real
> user hardware yet.

## Architecture

Each platform crate has a `windows/` module behind `#[cfg(windows)]` next to its `macos/` one,
and keeps a stub for other systems. Platform-free planning (key tables, coordinate maths,
message plans, role mapping) lives outside those modules and is unit-tested on every OS.

| Crate | Public type | Windows API | Why it is fast |
| --- | --- | --- | --- |
| `cu-capture` | `ScreenCapturer` | **DXGI Desktop Duplication** for displays; **Windows.Graphics.Capture** for single windows; GDI `BitBlt` / `PrintWindow` as fallbacks (remote sessions, some virtual GPUs) | One duplication thread per display, shared by every stream. It blocks in `AcquireNextFrame` and copies only the dirty and moved rectangles the compositor reports into a CPU-readable staging texture; nothing is copied while the screen is still. The same rectangles are the change signal for waits. `DXGI_ERROR_ACCESS_LOST` (UAC, lock screen, mode change) recreates the duplication. |
| `cu-input` | `SystemInput` (`Driver<CgSink>`) | **`SendInput`**, batched; `PostMessageW` for background windows; the clipboard for paste-typing | Every planned event of an action goes out in one `SendInput` call. Mouse records are absolute over the virtual desktop; text is `KEYEVENTF_UNICODE` pairs, independent of the layout. Before sending, the sink checks the input desktop (locked / secure desktop → `Error::Blocked`) and the foreground window's integrity level (UIPI → `Error::PermissionDenied`), because `SendInput` fails silently in both cases. |
| `cu-ax` | `AxBackend` | **UI Automation** (`IUIAutomation`) with **cache requests**; UIA event handlers | Every element is read with one cache request carrying every property an `Element` needs; a whole app or window is usually fetched in **one** cross-process round trip (`FindAllBuildCache` over the control view) and walked from memory. Roles are mapped to the AX names (`AXButton`, `AXTextField`, `AXSecureTextField`, ...) so selectors, observations and safety rules work unchanged. Element ids carry the UIA `RuntimeId`. |
| `cu-apps` | `Apps` | Win32 window list (`EnumWindows`, DWM frame bounds, cloaking), process queries, `ShellExecuteEx` / `shell:AppsFolder`; **WinEvent hooks** | An out-of-context `SetWinEventHook` thread reports foreground, show/hide, move and reorder events as they happen and keeps a short-lived window-list cache honest; process exits arrive through thread-pool waits on process handles. |
| `cu-ocr` | `VisionOcr` | **Windows.Media.Ocr** | One copy of the frame straight into the engine's `SoftwareBitmap`; an engine per language list, cached; crops larger than `OcrEngine::MaxImageDimension` are scaled or banded. Word boxes are mapped to global points. |
| `cu-safety` | `KillSwitchWatcher` (feature `watch`) | `GetAsyncKeyState` polling, or low-level keyboard / mouse hooks | Hooks tell the user's input from injected input exactly (`LLKHF_INJECTED` / `LLMHF_INJECTED`) and always pass the event on. |
| `computer-use` | `Computer`, `System` | all of the above | `System::with_config` builds the same five backends from the same constructors on both systems. Change events (capture dirty rects, UIA events, WinEvent hooks) feed `cu-wait`'s hub, so settles and waits sleep until something changes instead of polling. |

Names such as `CgSink` and `VisionOcr` are kept on Windows so that every caller compiles
unchanged; nothing about them involves CoreGraphics or Vision there.

## Coordinates

Every Windows crate implements the same model:

- The process is made **Per-Monitor-DPI-Aware V2** once
  (`SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`, failures from
  "already set" ignored) before any geometry call.
- **Global logical points.** A monitor with physical rectangle `(x, y, w, h)` in virtual-screen
  pixels and scale `s = dpi / 96` (`GetDpiForMonitor`, `MDT_EFFECTIVE_DPI`) has the logical
  rectangle `(x/s, y/s, w/s, h/s)`. Physical → logical: find the monitor containing the
  physical point (else the nearest) and divide by its scale. Logical → physical: find the
  monitor whose logical rectangle contains the point (else the nearest) and multiply.
- The origin is the top-left of the **primary** monitor (Windows' virtual-screen origin), y
  down — the same as "top-left of the main display" on macOS. Monitors left of or above the
  primary have negative coordinates.
- Pixels appear only inside `Frame`; `Frame::scale` is the scale of its display. A 3840×2160
  monitor at 150 % is 2560×1440 points and its frames carry `scale = 1.5`.

So code written for a Retina Mac works unchanged: a point is a point, and a screenshot pixel
divides by the frame's scale. The MCP server and the agent adapters map model pixels to points
through the screenshot they sent, so DPI never reaches the model.

With mixed-DPI monitors the logical rectangles of neighbouring monitors can overlap or leave
gaps (a 150 % monitor next to a 100 % one shrinks by a different factor); lookups use the rule
above, so every point resolves to exactly one monitor.

## Permissions, UIPI and elevation

Windows has nothing to grant. Any process in the interactive session may capture the screen,
read UI Automation and send input, so `Computer::permissions()` reports every permission as
`granted` and `Computer::request_permission` never shows anything. What does limit a process
is reported alongside, from `cu_apps::permissions::limits()`:

- **User Interface Privilege Isolation (UIPI).** A process that is not elevated cannot send
  input or window messages to, or read UI Automation of, windows of an elevated ("Run as
  administrator") process. Those calls fail with `Error::PermissionDenied(Accessibility)`
  (the closest `cu_core::Permission`); `SendInput` itself fails silently, so `cu-input` checks
  the foreground window's integrity level first. `Permissions::elevated` says whether this
  process is elevated (or has `uiAccess`, which is exempt). Run the agent elevated to drive
  elevated apps, or run those apps without elevation. `cu_apps::permissions::can_drive(pid)`
  answers per app.
- **The secure desktop.** While the lock screen, a UAC prompt or Ctrl+Alt+Del is showing,
  nothing can be captured and input reaches no application. `Permissions::session_locked`
  reports it; input fails with `Error::Blocked`, and capture recovers on its own once the
  normal desktop returns.
- **Session 0 / services.** A Windows service has no interactive desktop. Run the daemon or
  MCP server in the user's session (for example from the per-user `HKCU\...\Run` entry
  `cu-daemon` can install), not as a service.

`Permissions::limits()` turns these into sentences for a person or a model, and
`computer_use::explain` gives Windows-specific next steps for a `PermissionDenied` error
instead of System Settings instructions.

## Keys

`cu_core` key names are the same on both systems. On Windows:

| Name | Windows key |
| --- | --- |
| `cmd` / `command` | **Ctrl**, so `cmd+c` copies and `cmd+s` saves on both systems. `cmd` and `ctrl` together press Ctrl once. |
| `ctrl` / `control` | Ctrl |
| `alt` / `option` | Alt |
| `shift` | Shift |
| `fn` | nothing (no Windows equivalent; ignored) |
| `delete` / `backspace` | Backspace |
| `forward_delete` / `del` | Delete |
| `help` / `insert` | Insert |
| the Windows key | `raw:54` (the right-Command keycode, the key in the same place); `cu_input::win::keys::windows_key()`, or `win_key` / `lwin` through `cu_input::keycode::parse_key` |

The **model-facing parsers** (`cu-agent`'s `keys`, the MCP server's `press_key` and `computer`
tools) follow what models write on Windows: `ctrl+c` means Ctrl+C, `cmd+c` too, and the
*platform-key* names `super`, `Super_L`, `win`, `Meta` and `os` mean the **Windows key**:
`super` taps it (Start), `super+r` holds it while R is tapped. The PC keys a Mac keyboard lacks
— `Print`, `Pause`, `Scroll_Lock`, `Menu`, `Num_Lock` — are native virtual keys there instead
of errors. `cu_agent::keys::parse_key_for(name, windows)` selects either meaning explicitly
(for driving a Windows machine from another OS). The MCP tool descriptions and the agent's
system prompt use Windows shortcuts in their examples (`ctrl+c`, `ctrl+s`) and call the machine
"this Windows PC". `KeyOptions::mac_shortcuts` is a macOS adaptation; do not enable it for
Windows.

The **safety policy** treats `cmd` and `ctrl` as one modifier on Windows, so a rule for
`cmd+q` also refuses `ctrl+q`. Its Windows defaults:

- `keys.deny_chords`: `alt+f4` (close the app, or the shut-down dialog on the desktop),
  `cmd+q`, `cmd+shift+delete`;
- system shortcuts (`KeyRules::WINDOWS_SYSTEM_SHORTCUTS`): `ctrl+alt+delete`,
  `ctrl+shift+escape` (Task Manager);
- launchers (`KeyRules::WINDOWS_LAUNCHERS`, on under an app allow list): `alt+tab`,
  `ctrl+alt+tab`, `alt+escape`, `ctrl+escape` (Start);
- raw keycodes stay refused unless `keys.allow_raw_keycodes` is set, and that includes the
  **Windows key** and everything it opens (`Win+R` runs commands, `Win+L` locks): allowing raw
  keycodes on Windows allows all of it;
- `urls.deny_file_types` adds Windows executables, scripts, installers and shortcuts (`exe`,
  `bat`, `cmd`, `ps1`, `vbs`, `js`, `msi`, `lnk`, `reg`, ...), `urls.RISKY_SCHEMES` adds
  `ms-settings:`, `ms-msdt:`, `search-ms:` and other protocol handlers, `terminals.apps` adds
  Command Prompt, PowerShell and Windows Terminal, and `elements.deny_titles` adds the Start
  menu's `Sign out`, `Lock` and `Switch user`.

The **kill switch** (`ComputerBuilder::watch_for_user`, feature `kill-switch`) needs no
permission on Windows. Poll mode reads `GetAsyncKeyState` and the cursor; `WatchMode::EventTap`
installs `WH_KEYBOARD_LL` / `WH_MOUSE_LL` hooks that ignore injected events. Extra trip keys in
`WatchConfig::extra_keycodes` are Windows virtual-key codes there.

## Background input (`Computer::for_window`)

A `WindowScope` acts on one window without moving the user's cursor or activating the app.
Element targets go through UI Automation patterns (Invoke, Value, Toggle, ...), the reliable
route. Everything else is posted as window messages (`WM_LBUTTONDOWN`, `WM_MOUSEWHEEL`,
`WM_KEYDOWN`, `WM_CHAR`) to the window under the point or the window's focused control.
Limits: posted modifiers do not change the target's keyboard state, so `ctrl+s` usually does
nothing in the background (typed text arrives as characters and works); apps that read raw
input or poll key state ignore posted messages; mouse capture is not set up, so some drags end
early; elevated windows refuse the messages (UIPI).

## Building and running

The workspace builds with either Windows toolchain. Rust 1.88 or later.

**MSVC** (the default on Windows, what CI uses):

```powershell
# Visual Studio Build Tools with the "Desktop development with C++" workload, then:
rustup default stable-x86_64-pc-windows-msvc
cargo build --release -p cu-cli          # target\release\cu.exe
cargo test -p computer-use               # never injects input; live tests are ignored
```

**GNU** (MinGW-w64), on Windows or cross-compiling from macOS / Linux:

```sh
rustup target add x86_64-pc-windows-gnu
# macOS: brew install mingw-w64    Debian/Ubuntu: apt install mingw-w64
cargo build --release -p cu-cli --target x86_64-pc-windows-gnu
cargo clippy -p computer-use --all-targets --target x86_64-pc-windows-gnu -- -D warnings
```

A cross build from macOS or Linux can be checked and linked but not run; the live tests need a
real interactive Windows desktop. They are `#[ignore]`d and also require `CU_LIVE_TESTS=1`:

```powershell
$env:CU_LIVE_TESTS = "1"; cargo test -p cu-input -- --ignored    # sends real input
```

Run them only on a machine you can afford to have clicked and typed on (CI uses a throwaway
runner VM).

From Rust:

```rust,no_run
fn main() -> computer_use::Result<()> {
    let computer = computer_use::Computer::new()?; // same call on macOS and Windows
    println!("{}", computer.permissions());        // all granted; elevation and lock state
    computer.key("cmd+s")?;                        // Ctrl+S on Windows
    Ok(())
}
```

## MCP server for Claude

`cu mcp` serves the tools over stdio. `cu mcp config CLIENT` prints the snippet with the
absolute path of the running `cu.exe`; by hand:

**Claude Code:**

```powershell
claude mcp add computer -- C:\path\to\cu.exe mcp
```

**Claude Desktop**: `%APPDATA%\Claude\claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "computer": {
      "command": "C:\\path\\to\\cu.exe",
      "args": ["mcp"]
    }
  }
}
```

Backslashes are doubled in JSON. Restart Claude Desktop after editing. The server runs with
the privileges of the client that starts it: to drive elevated apps, start the client elevated
(and accept that everything it runs is elevated too).

## Measured on GitHub's windows-latest runner

The advisory `windows-e2e` CI job runs the product the way a user does: it starts the release
`cu mcp` binary, speaks MCP to it over stdio, and does everything through tool calls
(`crates/cu-cli/tests/windows_e2e.rs`). Against Notepad it launches the app, reads the UI tree
and finds the text area by role (`textarea`), focuses it and types a two-line Unicode string
(accents, `—`, `✓`, `日本語`, `€`), reads the value back from the tree, runs a `batch` that
clicks the area by `target`, presses `ctrl+a` and types over the selection with an attached
`wait_for` on the new value, takes a screenshot, finds the typed text with OCR (`find_text`),
waits for it as screen text, then closes the window by its Close button and answers the save
prompt with the "Don't Save" button found in the tree. Every step is asserted and timed.

Source: [run 46539559204](https://github.com/samfiainc/Computer-Use/actions/runs/46539559204)
at `c857b2c`, 2026-11-30. Image `windows-2025-vs2026` (Windows Server 2025, classic Notepad),
a hosted VM with no GPU, screen set to 1920x1080 at 100 %. Release build. Wall time per MCP
tool call measured by the client, so JSON-RPC, base64 and image encoding are included. One
run on a shared VM: treat tails as noisy.

| MCP tool call | n | p50 | p95 |
| --- | ---: | ---: | ---: |
| Start `cu mcp` and answer `initialize` | 1 | 13.8 ms | — |
| `screenshot` (JPEG, 1280 px), unchanged screen | 50 | 25.9 ms | 50.1 ms |
| `screenshot` (JPEG, 1280 px), right after the screen changed | 50 | 26.8 ms | 48.8 ms |
| `get_ui_tree` of Notepad | 30 | 35.7 ms | 36.7 ms |
| `click` at x/y, returns once the screen has settled | 30 | 197 ms | 220 ms |
| `type_text`, one character, settled | 30 | 163 ms | 206 ms |
| `press_key` (`end`, nothing visibly changes), settled | 30 | 316 ms | 348 ms |
| `click` as a `batch` step with `settle: false` | 30 | 1.2 ms | 1.9 ms |
| `type_text`, one character, `settle: false` | 30 | 0.66 ms | 0.75 ms |
| `find_text`, whole 1920x1080 screen OCR, first call in the process | 1 | 87.7 ms | — |
| `find_text`, whole 1920x1080 screen OCR | 20 | 28.9 ms | 78.7 ms |

Steps of the end-to-end run: `launch_app` 479 ms (to a pid; the window was listed 1 ms later),
`type_text` of the two-line string 317 ms, the four-step `batch` 718 ms, `screenshot` 26 ms,
first `find_text` of the process 758 ms, closing through the save prompt about 800 ms in
three calls.

How to read it:

- **Settled actions are mostly waiting.** The input itself costs about a millisecond through
  MCP (the `settle: false` rows). A settled action then waits for the screen to react and go
  quiet; an action with no visible effect waits out the reaction window (250 ms by default,
  `CU_MCP_SETTLE_REACTION_MS`), which is the `press_key` row. Repeated clicks on the *same*
  spot are slower again: `cu-input` waits out the double-click time (500 ms) so that they are
  not merged into a double-click, which is why the benchmark alternates between two points.
- **Screenshots** are the same cost whether or not the screen changed: DXGI duplication
  already holds the latest frame, and the time is the downscale, JPEG encode and base64 of a
  1080p frame. The macOS row closest to this one (the README's "Fresh capture, JPEG q80 at the
  Claude size, base64", 150 ms p50, a different machine and in-process) is dominated by
  ScreenCaptureKit producing a fresh frame, which DXGI does not need to do.
- **OCR** (Windows.Media.Ocr, capture included) is fast once its engine exists; the very first
  recognition in a process took 0.76 s in the end-to-end run.

The job summary carries the same tables for every run, and the `windows-e2e` artifact has the
raw samples as JSON (`speed.json`, `e2e.json`).

## Known gaps

- **Not run on real hardware.** Everything above is compiled, unit-tested on CI and exercised
  by live tests on a CI VM; latency numbers, multi-monitor mixed-DPI behaviour and real apps
  have not been measured on a user's machine.
- **Background input is best effort** (see above); there is no equivalent of the macOS SkyLight
  route.
- **The Windows key needs raw keycodes** under a safety policy, which also unlocks every other
  raw key; there is no finer rule for it yet.
- **Secure desktop.** Nothing can capture or drive the lock screen, UAC prompts or
  Ctrl+Alt+Del, by design of Windows.
- **Sensitive-app defaults are partly guessed on Windows.** The safety policy's lists add
  Windows password managers, the credential prompt (`CredentialUIBroker.exe`), Settings and
  its account / sign-in pages by the names `cu-apps` is expected to report; how real apps are
  named there has not been checked on a real machine. Extend `sensitive.apps` /
  `sensitive.settings_panes` as needed.
- **`cu_core::Error::PermissionDenied`'s message** still says "grant it in System Settings";
  use `computer_use::explain` for the Windows wording.
