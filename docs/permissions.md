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

All four permissions live in **System Settings > Privacy & Security**.

## What each permission gates

| Permission (`cu_core::Permission`) | Gates | Crates that need it |
| --- | --- | --- |
| **Screen Recording** (`ScreenRecording`) | Capturing the pixels of the screen or of other apps' windows (ScreenCaptureKit and the CoreGraphics capture functions). Also the *titles* of other apps' windows in the window list — without it you still get window bounds, owner and layer, but not names. | `cu-capture`; `cu-apps` for window titles; `cu-ocr` indirectly, since it needs a frame. |
| **Accessibility** (`Accessibility`) | The AXUIElement API for other processes: reading the accessibility tree, hit-testing, performing actions such as `AXPress`, setting values and focus. Posting synthetic mouse and keyboard events to other apps is controlled by the same switch. | `cu-ax`, `cu-input`; `cu-apps` for raising a specific window. |
| **Input Monitoring** (`InputMonitoring`) | *Observing* the user's keyboard and mouse events system-wide (listen-only event taps, HID access). Not needed to send input. | Only features that watch the user — for example a global kill-switch hotkey, or detecting that the human has taken over. |
| **Automation** (`Automation`) | Sending Apple Events to another application. Granted per pair: "program X may control app Y". | Nothing in the core path. Only relevant if a component scripts another app through Apple Events. |

No permission is needed to list running apps, list displays, read window geometry, or read
the cursor position.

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

When you run `cargo test`, an example, or a CLI from a shell, the responsible process is the
terminal application: Terminal, iTerm, the editor whose integrated terminal you are using, or
the agent host that spawned the shell. That application is what needs the permission.

1. Open **System Settings > Privacy & Security > Screen Recording** (and **Accessibility**).
2. Enable the terminal application. If it is not listed, add it with the **+** button.
3. Quit and reopen the terminal — required for Screen Recording, harmless for Accessibility.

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

### To a daemon

`cu-daemon` exists so that one long-lived process holds the permissions and other programs
talk to it. That changes who needs what:

- **Run it as a LaunchAgent, not a LaunchDaemon.** Screen capture, accessibility and event
  posting need the logged-in user's graphical session. A system-wide daemon running as root
  outside that session cannot use them. A per-user agent (`~/Library/LaunchAgents`, loaded
  into the `gui/<uid>` domain) can.
- **The daemon's own executable is the responsible process** when launchd starts it, so it is
  the thing to enable in System Settings — add the binary with the **+** button (press
  ⌘⇧G in the file picker to type a path). Wrapping the binary in a signed `.app` bundle
  gives it a proper name in the list and an identity that survives updates.
- **Clients need no permissions.** A CLI, an MCP host or a language binding that only speaks
  the daemon's protocol never touches a gated API.
- **That makes the daemon a permission proxy.** Anything that can reach its socket can see the
  screen and drive the machine. Restricting who may connect, and applying `cu-safety` policy
  inside the daemon, is part of the design rather than an optional extra.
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

The platform mechanisms behind that contract are listed below. The platform crates are still
being written, so read this as what each check is built on, not as a statement that every path
is wired up; `cu-apps` is the intended home for a single "which permissions do I have"
query.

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
- GitHub-hosted runners have neither Screen Recording nor Accessibility and nobody to click a
  prompt, so CI covers platform-free and mock-backed code only, and never sets
  `CU_LIVE_TESTS`.
- The permission-denied path itself is tested with the mock, as in the example above.
