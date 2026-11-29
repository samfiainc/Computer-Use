# macOS permissions

macOS protects the capabilities this toolkit uses with its privacy database, TCC
("Transparency, Consent and Control"). This page explains what each permission gates, how to
grant it for the three ways the toolkit is run, and how the code finds out that one is missing.

Two facts explain most of the confusion people run into:

1. **Permissions are granted to a program, not to a library or a user.** macOS attributes a
   request to the *responsible process* — usually the app at the top of the chain that launched
   you. Run a binary from a terminal and it is the *terminal* that needs the permission.
2. **The program is identified by its code signature.** A stable bundle identifier and signing
   identity keep a grant across rebuilds. An unsigned or ad-hoc-signed binary is identified by
   its path and code hash, so rebuilding it can silently invalidate the grant even though the
   switch in System Settings still looks on.

All four permissions live in **System Settings > Privacy & Security**. (Recent macOS versions
label the Screen Recording pane "Screen & System Audio Recording".)

> **What this page is based on.** The development environment for this repository had neither
> Screen Recording nor Accessibility, so the *denied* paths described here have been exercised
> and the *granted* paths have not. Statements about how macOS behaves once a permission is
> granted come from Apple's documentation and headers unless they say otherwise;
> `cu_apps::permissions::caveats` labels each version-specific behaviour as documented, measured
> or unverified. The checklist for confirming the granted paths on a real Mac is
> [`crates/cu-apps/VALIDATION.md`](../crates/cu-apps/VALIDATION.md); see also
> [status.md](status.md).

## What each permission gates

| Permission (`cu_core::Permission`) | Gates | Crates that need it |
| --- | --- | --- |
| **Screen Recording** (`ScreenRecording`) | Capturing the pixels of the screen or of other apps' windows (ScreenCaptureKit and the CoreGraphics capture functions). Also the *titles* of other apps' windows in the window list — without it you still get window bounds, owner and layer, but not names. | `cu-capture`; `cu-apps` for other apps' window titles; `cu-ocr` only indirectly, when the frame it is given comes from a capture; `cu-safety` title-based rules, which fail open without it. |
| **Accessibility** (`Accessibility`) | The AXUIElement API for other processes: reading the accessibility tree, hit-testing, performing actions such as `AXPress`, setting values and focus. Posting synthetic mouse and keyboard events to other apps is controlled by the same switch. | `cu-ax`, `cu-input`; `cu-apps` for window control (focus, move, resize, minimise, full screen); `cu-safety` secure-field detection, which fails open without it. |
| **Input Monitoring** (`InputMonitoring`) | *Observing* the user's keyboard and mouse events system-wide (listen-only event taps, HID access). Not needed to send input. | Only the `cu-safety` kill-switch watcher in its event-tap mode (Cargo feature `watch`; `kill-switch` on the facade), which trips when the person presses Escape or takes the mouse. Its poll mode needs no permission. |
| **Automation** (`Automation`) | Sending Apple Events to another application. Granted per pair: "program X may control app Y". | Nothing in the core path. `cu_apps::permissions::automation` can check or request it for one target app. |

No permission is needed to list running apps, list displays, read window geometry, read the
cursor position, or run OCR on a frame you already hold. A process can also always read its own
accessibility tree.

Everything built on the platform crates inherits these requirements: the `computer-use` facade,
the `cu` command line, the MCP server, the daemon, the C ABI and the Python and Node bindings
need exactly what the calls they make need, in whichever process actually makes them.

Things worth knowing about each:

- **Screen Recording** takes effect for a process only after it is restarted; macOS says so
  when you flip the switch. Without the permission the older CoreGraphics capture calls do not
  fail — they return an image containing only the desktop picture and your own windows — so
  a successful call is not proof of access. Recent macOS versions also periodically ask the
  user to reconfirm that an app may keep recording the screen, and show an indicator in the
  menu bar while a capture is active.
- **Accessibility** takes effect immediately for running processes in most cases. A sandboxed
  app (App Sandbox) cannot be granted it at all, so a host that embeds this toolkit must not be
  sandboxed.
- **Synthetic input without the permission is dropped silently.** Posting an event returns no
  error; the event simply never arrives. Input code must therefore check up front rather than
  rely on a failure.
- **Automation** prompts the first time each target app is addressed, and a bundled app needs
  an `NSAppleEventsUsageDescription` string in its `Info.plist` (plus the
  `com.apple.security.automation.apple-events` entitlement under the hardened runtime) or the
  request is denied without a prompt.

## Granting permissions

### To a terminal (development, CLI use)

When you run `cargo test`, an example, or the `cu` command from a shell, the responsible
process is the terminal application: Terminal, iTerm, the editor whose integrated terminal you
are using, or the agent host that spawned the shell. That application is what needs the
permission.

1. Open **System Settings > Privacy & Security > Screen Recording** (and **Accessibility**).
2. Enable the terminal application. If it is not listed, add it with the **+** button.
3. Quit and reopen the terminal — required for Screen Recording, harmless for Accessibility.

To find out which application that is, and what it currently holds, without prompting:

```sh
cu doctor                                   # read-only: what to grant, to which app; then a latency self-test
cu permissions                              # what is granted
cu permissions explain accessibility        # which app macOS attributes it to, and where to enable it
cu permissions open screen-recording        # open System Settings at the right pane
cu permissions request screen-recording     # may show the one-time system prompt
cargo run -p cu-apps --example preflight    # the same diagnosis without installing `cu`
```

`PERMISSION` is `screen-recording`, `accessibility`, `input-monitoring` or `post-events`. These
commands are described in [`crates/cu-cli/README.md`](../crates/cu-cli/README.md) and the
preflight in [`crates/cu-apps/VALIDATION.md`](../crates/cu-apps/VALIDATION.md).

The panes can be opened directly:

```sh
open "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
open "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
open "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
open "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation"
```

Consequences to keep in mind:

- Granting a terminal a permission grants it to *everything* run from that terminal. Consider
  a separate terminal app or profile for computer-use work.
- A different terminal, a different editor or a multiplexer started from elsewhere is a
  different responsible process and needs its own grant.
- Over SSH there is no interactive desktop session attributed to you in the same way; screen
  capture and input injection generally do not work from a remote login shell. Use the daemon,
  started inside the logged-in user's session.

### To an app bundle (embedding the library)

An application that links the toolkit is itself the responsible process and appears under its
own name.

- Give it a **stable bundle identifier** and sign it with a **stable identity** (a Developer ID
  certificate for distribution; a consistent development certificate while iterating). With
  ad-hoc signing, expect to re-grant after rebuilds.
- Do **not** enable the App Sandbox if you need Accessibility or synthetic input.
- There is no `Info.plist` usage-description key for Screen Recording or Accessibility; the
  system supplies the prompt text. Automation does need `NSAppleEventsUsageDescription`.
- The app has to trigger the first request itself. For Screen Recording and for posting
  events, the system shows its prompt once per app; after a denial, further requests do
  nothing and the user must go to System Settings. For Accessibility, the system can show a
  dialog that points the user to the right pane. Ask once, at a moment the user expects it,
  and otherwise show your own explanation with a button that opens the pane.
- When a helper executable inside the bundle does the work, the grant normally still belongs
  to the enclosing app, provided the app launched the helper.

### To an MCP client

An MCP client that launches `cu mcp` as a stdio server is the responsible process: Claude
Desktop, Cursor, VS Code, or the terminal running Claude Code or Codex. Grant the permissions
to that application. Without them the server keeps running and tools return a "permission
denied" error.

### To a daemon

`cu-daemon` exists so that one long-lived process holds the permissions and other programs
talk to it (`cu daemon start`, or `cu daemon install-launchd` for a LaunchAgent). That changes
who needs what:

- **Run it as a LaunchAgent, not a LaunchDaemon.** Screen capture, accessibility and event
  posting need the logged-in user's graphical session. A system-wide daemon running as root
  outside that session cannot use them. A per-user agent (`~/Library/LaunchAgents`, loaded
  into the `gui/<uid>` domain) can.
- **The daemon's own executable is the responsible process** when launchd starts it, so it is
  the thing to enable in System Settings — add the binary with the **+** button (press
  ⌘⇧G in the file picker to type a path). Wrapping the binary in a signed `.app` bundle
  gives it a proper name in the list and an identity that survives updates.
- **Clients need no permissions.** A CLI, an MCP host or a language binding that only speaks
  the daemon's protocol never touches a gated API. `cu permissions` then reports the daemon's
  grants next to the calling process's own.
- **That makes the daemon a permission proxy.** Any process running as the same user can see
  the screen and drive the machine through the socket, including one macOS itself would not
  allow to. The socket admits the daemon's own user only, TCP is off unless asked for and needs
  a token, and there is no per-application access control. Read
  [`crates/cu-daemon/SECURITY.md`](../crates/cu-daemon/SECURITY.md) before running one, and run
  it only while it is wanted.
- If the daemon is started by hand from a terminal instead of by launchd, the terminal is the
  responsible process again and the grant on the daemon binary is not what is consulted.

### Managed machines

On machines managed with MDM, a privacy preferences (PPPC) profile can pre-approve
Accessibility for a signed app. Screen Recording cannot be pre-approved by a profile; a profile
can only allow a standard (non-admin) user to approve it themselves.

### Resetting

To return to a clean state while testing permission handling:

```sh
tccutil reset ScreenCapture            # every app
tccutil reset Accessibility com.example.MyApp
tccutil reset ListenEvent
tccutil reset AppleEvents
```

If a grant looks enabled but does not work — typical after rebuilding an unsigned binary —
remove the entry with the **−** button (or `tccutil reset`) and add it again.

## How the code detects a missing permission

The contract, defined in `cu-core`, is the same for every backend:

- A call that cannot proceed for lack of a permission returns
  `Error::PermissionDenied(Permission)`, naming which one. Its `Display` text tells the user
  where to grant it, and `Error::code()` is the stable string `"permission_denied"` for wire
  protocols and FFI.
- `Accessibility::is_trusted()` is a cheap, side-effect-free check a frontend can call before
  offering element features.
- Detection never prompts. Checking and requesting are separate operations; nothing requests
  in a loop, and tests never request at all.

```rust
use cu_core::mock::MockComputer;
use cu_core::{Error, Permission, TreeOptions};

let mock = MockComputer::new();
let computer = mock.backend();
mock.set_trusted(false); // simulate Accessibility not being granted

assert!(!computer.accessibility.is_trusted());
match computer.accessibility.tree(&TreeOptions::default()) {
    Err(e @ Error::PermissionDenied(Permission::Accessibility)) => {
        assert_eq!(e.code(), "permission_denied");
        assert!(e.to_string().contains("System Settings"));
    }
    other => panic!("expected a permission error, got {other:?}"),
}
```

### Asking the toolkit what it has

`cu_apps::permissions` is the single home for "which permissions do I have": `status()` and
`check(permission)` (cached, never prompt), `require(permission)` (an `Error::PermissionDenied`
when missing), `request(permission)` (may show the system prompt, at most once per process),
`automation(bundle_id, ask)`, `open_settings(permission)`, `attribution()` (which binary macOS
attributes this process's permissions to) and `caveats(permission)`.

The facade wraps that as `Computer::permissions()`, which also answers for a mock or a
daemon-backed computer, and `Permissions::help()`, which returns the instructions to show a
person. `Computer::request_permission` is the one facade call that may show a dialog. Compiled
and run by `scripts/doctest-docs.sh`:

```rust
use computer_use::{Computer, Permission, PermissionScope};

let computer = Computer::mock();
let report = computer.permissions();
assert_eq!(report.scope, PermissionScope::Mock);
assert!(report.all_granted() && report.check().is_ok());
assert!(report.help().is_none());

// Simulate Accessibility not being granted.
computer.mock_computer().expect("mock mode").set_trusted(false);
let report = computer.permissions();
assert!(!report.can_read_ui());
assert_eq!(report.missing(), [Permission::Accessibility]);
assert!(report.help().is_some()); // step-by-step text for the user
```

How each frontend reports a missing permission:

| Frontend | What you get |
| --- | --- |
| `computer-use` | `Error::PermissionDenied`; `Computer::observe` degrades to a partial observation with notes instead of failing. |
| `cu` | Exit code 4 and a hint on stderr; with `--json`, `error.code` is `"permission_denied"`. It never prompts by itself. |
| `cu-mcp` | A tool error saying permission was denied; the server keeps running. An acting tool still returns the action's result with a line saying why there is no observation. |
| `cu-daemon`, `cu-ffi` | The stable code string `"permission_denied"` (`CU_ERR_*` status plus `cu_last_error_code()` in C). |
| Python | `PermissionDeniedError` (a `PermissionError`), with `.permission`. |
| Node | A rejected Promise or thrown error; see "Errors" in [`bindings/node/README.md`](../bindings/node/README.md). |

Two places deliberately do not fail when a permission is missing, and are worth knowing about:
`cu-apps` returns other apps' windows with empty titles, and `cu-safety` rules that depend on
window titles or on secure-field detection fail open (see
[`crates/cu-safety/THREAT_MODEL.md`](../crates/cu-safety/THREAT_MODEL.md)).

### The platform mechanisms

The checks are built on these calls.

| Permission | Check without prompting | Request (prompts at most once) | What absence looks like if you do not check |
| --- | --- | --- | --- |
| Screen Recording | `CGPreflightScreenCaptureAccess()` | `CGRequestScreenCaptureAccess()` | ScreenCaptureKit fails with a "user declined" error; legacy CoreGraphics capture succeeds but shows only the desktop and your own windows; window titles are missing. |
| Accessibility | `AXIsProcessTrusted()` | `AXIsProcessTrustedWithOptions` with the prompt option | AX calls return `kAXErrorAPIDisabled` (−25211), which `cu-ax` maps to `PermissionDenied(Accessibility)`. |
| Posting events | `CGPreflightPostEventAccess()` | `CGRequestPostEventAccess()` | Nothing: events are discarded without an error. The preflight is the only signal. |
| Input Monitoring | `CGPreflightListenEventAccess()` | `CGRequestListenEventAccess()` | Creating an event tap returns null. |
| Automation | `AEDeterminePermissionToAutomateTarget` with `askUserIfNeeded = false` | The same call with `true`, or sending the first event | Apple Events fail with `errAEEventNotPermitted` (−1743). |

### In tests and CI

- Tests that need a permission check for it first and **skip** when it is absent. A missing
  grant must never turn the suite red, because that is the normal state on a fresh machine.
- GitHub-hosted runners are not permission-less: the runner process holds Screen Recording,
  Accessibility, event posting and Input Monitoring on both `macos-26` and `macos-15`. There is nobody to click
  a prompt and no way to grant more. CI never sets `CU_LIVE_TESTS`, and it builds the fixture
  app (`testapp/`) but never launches it. The tests that misbehave under those grants are
  listed in [ci-status.md](ci-status.md).
- The development machine had neither permission for most of development and has both now;
  [status.md](status.md) has what has and has not been run with them.
- The permission-denied path itself is tested with the mock, as in the example above.
