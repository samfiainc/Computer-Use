# cu-apps

macOS and Windows app, window, display and permission control for the computer-use toolkit.
`Apps` implements `cu_core::AppControl` and adds richer, option-taking calls, with the same
API on both systems (see [Windows](#windows) for what differs). Everything works in any host
process — GUI app, CLI or daemon — whether or not it runs the main run loop. Every call is
safe from any thread. On other platforms the crate compiles and returns `Error::Unsupported`.

```rust
use cu_apps::{Apps, ChangeMask, Change, OcclusionOptions, WindowQuery};
use std::time::Duration;

let apps = Apps::new();                       // starts the background monitor (idle until needed)
let front = apps.frontmost_app()?;
let windows = apps.window_details(&WindowQuery::app_windows())?;  // alpha, sharing, bundle id, Space
let target = apps.window_at_point((640.0, 400.0).into())?;        // z-order aware, skips overlays
let vis = apps.visibility(windows[0].info.id, &OcclusionOptions::default())?;

// Wait for a change you are about to cause: declare interest and read `latest` first.
let changes = apps.changes();
let _watch = changes.keep_alive(ChangeMask::WINDOWS);
let since = changes.latest();
/* ... click something ... */
changes.wait(since, ChangeMask::WINDOWS, Duration::from_secs(2));
```

## What's in it

| Area | API |
| --- | --- |
| Apps | `running_apps[_with]`, `frontmost_app`, `frontmost_pid`, `app`, `resolve` |
| Windows | `windows[_with]`, `window_details`, `window`, `windows_for_app`, `frontmost_window`, `window_at_point`, `window_details_at_point`, `visibility`, `invalidate_window_cache` |
| Lifecycle | `launch[_with]`, `activate`, `hide`, `unhide`, `quit[_with]`, `open[_with]` |
| Window control (Accessibility) | `focus_window`, `move_window`, `resize_window`, `set_window_frame`, `minimize_window`, `set_fullscreen`, `is_fullscreen`, `window_title_ax` |
| Changes | `changes()` → `ChangeSource` (`wait`, `wait_for`, `events_since`, `subscribe`, `channel`, `keep_alive`), `watch_process`, `set_poll_interval` |
| Pure logic | `window` (parsing, filters, signature), `occlusion` (hit classes, hit-testing, visible regions), `changes::diff_sorted`, `resolve` |
| Permissions | `permissions::{check, status, require, request, automation, open_settings, attribution, caveats}` |
| System | `system::{os_version, displays, dark_mode, locale, session, system_info}` |
| Spaces (private API) | `spaces::{display_spaces, active_space, spaces_for_window, set_private_api_enabled}` |

## How it stays fresh without a main run loop

`NSWorkspace.runningApplications` and `NSRunningApplication` properties "only change when the
main run loop runs in a common mode" (Apple documentation), and workspace notifications are
delivered on the main thread. A private run-loop thread does not help. So:

* **App list:** `proc_listpids` (~25 µs for ~1200 processes) plus
  `+[NSRunningApplication runningApplicationWithProcessIdentifier:]` for pids not seen before.
  Young non-app pids are re-asked for 5 s, because apps register with LaunchServices shortly
  after starting. No Process Manager calls.
* **Exits:** kqueue `EVFILT_PROC`/`NOTE_EXIT` on every known app and every `watch_process` pid,
  on a monitor thread the crate owns. Instant, zero cost while idle.
* **Launches, frontmost changes, window-list changes, any-process launches/exits:** while
  someone is interested (`subscribe`, `wait`, `keep_alive`), the monitor polls every 100 ms
  (configurable) and diffs. With no interest, it does nothing.
* **When the main run loop does run**, `NSWorkspace` notifications are used too; every source
  goes through one deduplicating path, so each change is emitted once.
* **Frontmost app:** there is no supported API that is accurate without the main run loop.
  Order: live `NSWorkspace` notification cache → deprecated `GetFrontProcess` (resolved with
  `dlsym`, ~1.5 µs) → owner of the frontmost normal window (heuristic). The deprecated
  `IsProcessVisible` is likewise only a fallback for fresh hidden state.

## Window list

`CGWindowListCopyWindowInfo` costs ~1 ms. The parsed list is cached process-wide for
`DEFAULT_WINDOW_CACHE_TTL` (25 ms, per-`Apps` via `with_window_cache_ttl`) and invalidated
early by workspace notifications, app exits, monitor polls and `invalidate_window_cache`.
Repeated queries within a step cost a few µs.

`WindowDetails` adds alpha, `kCGWindowSharingState`, the owner's bundle id, active-Space
membership and memory usage. Without Screen Recording permission, other apps' titles are empty
and every window except the window server's reports sharing state `None` (observed on macOS 26).

`window_at_point` and `visibility` classify windows (`occlusion::hit_class`): the cursor,
window-server overlays, fully transparent windows and desktop-level windows are never targets.
Full-display overlays (the Dock's transparent surface at layer 20, screen-tint tools) only count
when nothing opaque is under the point, and never occlude. A locked screen shows up as a
`loginwindow` window covering everything; `system::session()` says so directly.

## Spaces

Public API only says "on screen", which means "on the active Space and not minimized or hidden".
`spaces` uses private SkyLight calls (`CGSGetActiveSpace`, `CGSCopyManagedDisplaySpaces`,
`CGSCopySpacesForWindows`), resolved at run time. If they are missing, everything returns
`Unsupported`. Call `spaces::set_private_api_enabled(false)` to forbid them.

## Permissions

* `status()` / `check()` are cached. Checks that are not granted cost ~16 ms each on macOS 26.
  The cache key is the metadata of the TCC databases, which `stat` can read even though their
  contents are protected. While those files are unchanged, answers are reused for minutes; when
  they change, the next call asks again. A warm `status()` takes ~0.5 µs.
* `attribution()` answers the most common setup question: which binary gets the permission. It
  finds the responsible process with the private `responsibility_get_pid_responsible_for_pid`,
  or walks parent processes if that call is missing. It reports a host kind (terminal, IDE, app,
  app bundle, launchd, SSH). `explain(permission)` gives a sentence to show the user.
* `caveats(permission)` lists version-specific behaviour, such as the periodic Screen Recording
  re-confirmation on macOS 15+, and marks each item as documented, measured or unverified.

## Windows

`src/windows/` implements the same API; the platform-free rules it applies (DPI conversion,
window classification, app references, quoting, error mapping) live in `src/winlogic.rs` and
are unit-tested on every OS.

* **Coordinates.** The process is made Per-Monitor-DPI-Aware-V2 once (and each calling thread
  checked); a monitor with physical rect (x, y, w, h) and scale s = effective DPI / 96 has the
  logical rect (x/s, y/s, w/s, h/s). Window bounds are DWM's extended frame bounds (no invisible
  resize borders), divided by the scale of the monitor the window mostly lies on. Display ids
  are the `n` of `\\.\DISPLAYn`.
* **Windows.** `EnumWindows` order is front to back. On screen = visible, not minimized, not
  cloaked (`DWMWA_CLOAKED`: other virtual desktops, suspended UWP apps). Layers map onto the
  macOS numbers: 0 normal, 3 non-topmost tool windows, 8 topmost, 20 taskbar, 101 menus and
  tooltips, 102 topmost click-through overlays, desktop below everything. `WindowId` is the
  `HWND`. `sharing` is `ReadOnly` unless the app excluded the window from capture
  (`SetWindowDisplayAffinity`). Hit-testing asks the OS first (`WindowFromPoint`).
* **Apps** are processes with an Alt+Tab-style window; UWP frames are attributed to the app
  process. `bundle_id` = AppUserModelID when there is one, else the executable path; the name
  is the Start-menu name for packaged apps, else the executable's FileDescription. "Hidden" =
  all app windows minimized.
* **Launch** resolves running apps, the Start menu (`shell:AppsFolder`), `App Paths`, `PATH`,
  then fuzzy names; starts `.exe`s with `CreateProcessW` (an app that needs elevation fails
  with `PermissionDenied` rather than raising a UAC prompt), packaged apps with
  `IApplicationActivationManager`, the rest with `ShellExecuteExW`, and follows hand-offs
  (single-instance apps, the Windows 11 `notepad.exe` stub) to the process that shows the
  window.
* **Activate / focus** restore minimized windows and call `SetForegroundWindow`, then — only if
  refused — retry attached to the foreground thread's input queue, then after one zero-distance
  relative mouse move (`SendInput`, which lifts the foreground lock); each step is verified.
* **Quit** posts `WM_CLOSE` to the app's windows; it counts as quit once the process exits or
  stays windowless for a second (tray apps, suspended UWP). `force` terminates after the timeout.
* **Changes** come from a monitor thread with out-of-context WinEvent hooks (foreground and
  minimize always; window create/destroy/show/hide/reorder/location/cloak while someone is
  interested), thread-pool waits on app process handles for exits, and a backup poll.
* **Permissions**: nothing needs granting, so checks report `Granted`. `permissions::limits()`,
  `can_drive(pid)` and `help()` report what does stop an agent: UIPI (a non-elevated process
  cannot drive elevated apps; access-denied errors become `PermissionDenied`) and the secure
  desktop (lock screen, UAC prompt).
* **Virtual desktops** (the `spaces` API): window membership via the public
  `IVirtualDesktopManager`; the desktop list and current desktop from Explorer's undocumented
  registry state (disabled by `spaces::set_private_api_enabled(false)`).

Verified by cross-compiling (`x86_64-pc-windows-gnu`, clippy clean) and by the Windows CI jobs;
the live tests (`tests/live_windows.rs`) run only on the disposable CI runner.

## Measured (macOS 26.6, `cargo bench -p cu-apps`, two displays)

| Call | Time |
| --- | --- |
| `windows()` cache hit / uncached | ~2.5 µs / ~1.1 ms |
| `windows_with(app_windows)` cache hit | ~0.7 µs |
| `windows_with(all)` uncached (≈270 windows, Space lookups cached) | ~5 ms |
| `occlusion::visibility`, 60 windows (pure) | ~3 µs |
| `occlusion::window_at_point`, 60 windows (pure) | ~11 ns |
| `running_apps()` (fresh, no run loop) | ~0.25 ms |
| `frontmost_app()` | ~5 µs |
| `permissions::status()` warm | ~2 µs |
| `ChangeSource::emit` | ~70 ns |

## Tests and benches

`cargo test -p cu-apps` runs these:

* Unit tests over JSON fixtures, including real macOS 26 two-display and locked-screen window
  lists with names anonymised.
* Read-only live tests: they list apps and windows, check permissions, and spawn `/bin/sleep` to
  check that process launch and exit are observed.

Tests that launch, focus, move or quit anything are `#[ignore]`d and also require
`CU_LIVE_TESTS=1`. Run the benches with `cargo bench -p cu-apps`.

[VALIDATION.md](VALIDATION.md) is the owner checklist for validating this crate and the other
platform crates (`cu-capture`, `cu-ax`, `cu-input`, `cu-ocr`) on a real Mac once permissions are
granted. `cargo run -p cu-apps --example preflight` is its read-only first step.
