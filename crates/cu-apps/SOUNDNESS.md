# cu-apps: unsafe / FFI soundness review

An independent review of every `unsafe` block and every Objective-C, CoreFoundation,
CoreGraphics, ApplicationServices, libproc and private-API call in `src/`, `tests/` and
`benches/`, done on macOS 26.6 (arm64). The terminal had no Accessibility or Screen Recording
permission, so nothing that needs those permissions, and nothing that acts on another app, was
run. Checked against objc2 0.6.5, objc2-* 0.3.2, block2 0.6.2 and the macOS SDK headers. C
layouts and symbol availability were measured with small clang programs.

## What was checked

### `mac/sys.rs` (libproc, `dlsym`, Process Manager, responsibility)
- `lookup` / `dyn_fn!`: `dlsym(RTLD_DEFAULT, …)` with the pointer size asserted, the result
  cached in a per-symbol `OnceLock` (thread-safe, and the cached fn pointers are `Copy` + `Send`).
  No `dlopen` handle exists, so there is no handle lifetime to manage. `RTLD_DEFAULT` only
  searches images that are already loaded. The Process Manager and `_AXUIElementGetWindow`
  symbols live in HIServices, which is loaded because `mac/ax.rs` links ApplicationServices by
  name for its public AX calls; with CoreGraphics alone they resolve to NULL (measured).
- `proc_listpids`: the return value is in **bytes**, which the code converts to a count. The
  buffer grows while the result fills it, and `set_len` only covers entries the kernel wrote.
- `proc_pidpath`: the buffer is `PROC_PIDPATHINFO_MAXSIZE` (4096, measured). The return value
  is a length, used without relying on a NUL terminator.
- `proc_pidinfo(PROC_PIDTBSDINFO)`: the result must equal `sizeof(proc_bsdinfo)` (136, which
  matches libc). The `pbi_name` / `pbi_comm` fields are read up to the first NUL and are never
  assumed to be terminated.
- `responsibility_get_pid_responsible_for_pid(pid_t) -> pid_t` (private, in libquarantine):
  resolved at run time; values ≤ 0 become `None`.
- Process Manager signatures checked against `Processes.h`:
  - `GetFrontProcess(PSN*) -> OSErr` (i16)
  - `GetProcessPID(const PSN*, pid_t*) -> OSStatus`
  - `GetProcessForPID(pid_t, PSN*) -> OSStatus`
  - `IsProcessVisible(const PSN*) -> Boolean`
  - `ProcessSerialNumber` is 8 bytes (measured).

### `mac/cg.rs` (window list, displays)
- `CGWindowListCopyWindowInfo` is wrapped in `CFRetained` by objc2, so its +1 result is owned.
  Measured retain count after the call: 1.
- `CFArray::get_unchecked` and `CFDictionary::get_unchecked` return borrowed references (+0).
  They are only used on that immutable copy, and the references do not outlive the array.
- `CGRectMakeWithDictionaryRepresentation` is called with a type-checked `CFDictionary`.
- Every value is downcast to `CFNumber`, `CFString` or `CFBoolean` before use.
- `CFNumber::as_f64` / `as_i64` return `None` for a lossy conversion.
- Window ids are range-checked to `0..=u32::MAX`, which also rejects NaN. Pid and layer use
  saturating `as` casts.
- `CGGetActiveDisplayList` / `CGGetOnlineDisplayList` get a 32-entry buffer and the returned
  count is clamped to it. `CGDisplayCopyDisplayMode` returns an owned `Option<CFRetained>`.

### `mac/ax.rs` (Accessibility)
- Owned (+1) values are wrapped with `CFRetained::from_raw`: `AXUIElementCreateApplication`,
  the `AXUIElementCopyAttributeValue` out-parameter (also NULL-checked on success) and
  `AXValueCreate`.
- Elements borrowed from the `AXWindows` array are retained before they are kept.
- Error codes, `kAXValueCGPointType` = 1 / `CGSizeType` = 2, and the `Boolean` return types all
  match `AXError.h` / `AXValue.h`.
- `AXIsProcessTrustedWithOptions` with the prompt option is used only by
  `permissions::request`, which was never called.
- `_AXUIElementGetWindow` (private) was linked by name; this was fixed (see below).
- `AXUIElementSetMessagingTimeout` covered the application element only; this was fixed (see
  below).

### `mac/perm.rs` (Apple Events)
- `AECreateDesc` / `AEDisposeDesc` are called in a balanced pair.
- `AEDeterminePermissionToAutomateTarget` uses `typeWildCard` for both the class and the id,
  and `askUserIfNeeded` is passed through. Tests only ever pass `false`.
- The `AEDesc` layout was wrong; this was fixed (see below).

### `mac/workspace.rs`, `mac/registry.rs`, `mac/wincache.rs` (NSWorkspace / NSRunningApplication)
- Selector argument types match the objc2-app-kit 0.3.2 bindings. `NSRunningApplication` is
  `Send + Sync` in objc2-app-kit, which makes the `Retained` values in the static `Registry`
  sound. The header says it is "thread safe, in that its properties are returned atomically".
- `openApplicationAtURL:configuration:completionHandler:` and `openURL…` take an `RcBlock`.
  AppKit copies the block. It captures only a `SyncSender` and uses `try_send`, so a late or
  repeated call after a timeout is harmless. The block does nothing that can panic.
- Autorelease pools wrap every AppKit call path, including the monitor thread's scans.
- `kill(pid, 0)` treats `EPERM` as alive.

### `mac/watcher.rs` (NSNotificationCenter observers)
- `addObserverForName:object:queue:usingBlock:` is called with a nil queue, so the block runs
  on the posting (main) thread. The center copies the block. The returned token is
  deliberately leaked: the registration lasts for the whole process and is never removed.
- The block captures only `&'static Watcher` and a `Copy` enum.
- Panics that could unwind out of the block were not contained; this was fixed (see below).

### `mac/monitor.rs` (kqueue)
- `kevent` is given correctly sized change and event lists, and reads cover `..n` only.
- `EVFILT_PROC` + `NOTE_EXIT` works on processes we do not own. Measured: registering pid 1
  succeeds, and a dead pid gives `ESRCH`, which is reported as an exit. Only
  `NOTE_EXITSTATUS` would need parenthood.
- `EVFILT_TIMER` uses `NOTE_USECONDS`. The thread is never joined, by design.

### `spaces.rs` (private SkyLight/CGS)
- All four functions are resolved with `dlsym` once, behind `private_api_enabled()`; any
  missing symbol makes the whole API `None`, which maps to `Error::Unsupported`. Signatures
  (`CGSConnectionID` = i32, `CGSSpaceID` = u64, the mask is an int) match yabai's
  declarations:
  - `CGSMainConnectionID() -> i32`
  - `CGSGetActiveSpace(i32) -> u64`
  - `CGSCopyManagedDisplaySpaces(i32) -> CFArrayRef`
  - `CGSCopySpacesForWindows(i32, int mask, CFArrayRef) -> CFArrayRef`
- Ownership of the two `Copy` functions is +1, handled with `CFRetained::from_raw`. Measured:
  each returned array has a retain count of 1 (owned by the caller).
- Every dictionary and number is type-checked before use.

### `system.rs`
- `CFPreferencesCopyAppValue`, `CGSessionCopyCurrentDictionary` and `CFLocale` all return
  owned values through objc2.
- Session keys were checked against `CGSession.h` and against a live dictionary.

### `attribution.rs`, `permissions.rs`, `tests/live.rs`, `benches/apps.rs`
- Only safe wrappers are used.
- Every live test that acts on something is `#[ignore]`d and also checks `CU_LIVE_TESTS=1`.
- The benches only read.

### Availability
Nothing used is newer than macOS 14:
- `NSWorkspaceOpenConfiguration` and the `CGPreflight*` / `CGRequest*Access` functions need
  10.15.
- `AEDeterminePermissionToAutomateTarget` needs 10.14.
- `activateWithOptions:` is used, not the macOS 14 `activateFromApplication:`.

## What was fixed

| Commit | Defect | Severity |
|---|---|---|
| 969a276 (coordinator) | `system::displays()` / `display_bounds()` returned an empty list while every display was asleep, because `CGGetActiveDisplayList` reports zero displays then. It now falls back to the online displays minus hardware mirrors, then the main display, else `NotFound`. | wrong result |
| 969a276 (coordinator) | `system::session()` looked up `"kCGSessionOnConsoleKey"`, but the window server's key is `"kCGSSessionOnConsoleKey"`, so `on_console` was always false. | wrong result |
| d799c05 | `AEDesc` was `repr(C)` (16 bytes, `dataHandle` at offset 8), but `AEDataModel.h` is under `#pragma pack(push, 2)` (12 bytes, offset 4, measured). It was harmless only because Rust never read the fields. Now `repr(C, packed(2))`, with a layout test. | ABI mismatch (latent) |
| 182ab48 | The private `_AXUIElementGetWindow` was linked by name, so any binary using the crate would fail to load if Apple removed it. It is now resolved with `dlsym`, and when it is missing the code falls back to frame matching. | load failure (latent) |
| 3becf7f | The 1 s `AXUIElementSetMessagingTimeout` was set only on the application element. The timeout applies to one element object (AXUIElement.h), so calls on window elements (minimize, raise, position, size) could block for the ~6 s default against a hung app. | hang / wrong doc |
| 746f20b | A panicking `FrontmostListener` unwound through NSNotificationCenter (block2 blocks are `C-unwind`) and skipped the remaining listeners. The block body and each listener now run under `catch_unwind`. | panic across FFI |
| bd67ceb | `+runningApplicationWithProcessIdentifier:` returns a new instance on every call (measured), so the `(pid, instance address)` metadata cache gained one entry per `app(pid)` lookup. Only `running_apps` ever pruned it. Now capped at 1024 entries. | leak |
| 3338c72 | Permission caveat strings contained runs of 10–22 spaces (lost line continuations). | user-facing text |
| 1bf731c | `map_or(true, …)` became `is_none_or` (clippy at MSRV 1.88); behaviour is identical. | lint |

## Known, not changed
- The `fixed_cache` key is the instance address, and every pid lookup creates a new instance,
  so `app(pid)` rarely hits the cache. That is a performance gap, not a correctness one; a
  process-start-time key would fix it.
- `spaces` caches `CGSMainConnectionID()` forever, even if it returned 0, for example in a
  session without a window server. In that case every later call fails anyway.
- `spaces::active_space()` turns a returned id of 0 into the "not available on this system"
  message.
- Symbols looked up through `RTLD_DEFAULT` are cached on the first call. If a host stopped
  loading ApplicationServices, the Process Manager fallbacks would stay `None`. That cannot
  happen while `mac/ax.rs` links the framework.

## Assumptions only a permitted live run can confirm
- The Spaces semantics:
  - mask 7 = all Spaces;
  - `CGSCopySpacesForWindows` accepts SInt64 `CFNumber` window ids (it worked for one on-screen
    window here);
  - the dictionary keys (`Current Space`, `Spaces`, `id64`, `ManagedSpaceID`, `type`, `uuid`,
    `Display Identifier`) and the `type` values are stable across macOS versions.
- `CGSSessionScreenIsLocked` appears, and is true, only while the screen is locked. During this
  review it was absent and `IOConsoleLocked` was false, so the locked case was not seen.
- The display-sleep fallback in 969a276 was not observed with the displays actually asleep.
- `NSWorkspace.sharedWorkspace.notificationCenter` works when used from a background thread
  (the first `Watcher::get` may run there). The notifications arrive only on the main thread,
  and only while its run loop runs.
- The Process Manager calls (`GetFrontProcess`, `IsProcessVisible`) are thread-safe from the
  monitor thread at 100 ms polling.
- AX window operations with the permission granted (focus, move, resize, minimize, full
  screen, title). This includes `_AXUIElementGetWindow` matching ids and the timeout fix taking
  effect. None of it ran here.
- `AEDeterminePermissionToAutomateTarget` with the corrected layout returned `NotDetermined`
  (-1744) for a running Finder with `ask = false`. That shows the target was resolved, but the
  `Granted` / `Denied` paths were not exercised.
- The launch / open completion handlers. `launch`, `open`, `activate`, `hide` and `quit` were
  never run.
