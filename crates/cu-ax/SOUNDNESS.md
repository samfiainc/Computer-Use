# cu-ax: unsafe / FFI soundness review

An independent review of every `unsafe` block and every ApplicationServices, CoreFoundation,
CoreGraphics and AppKit call in `src/`, `tests/` (including `tests/support/`), `benches/` and
`examples/`. It was done on macOS 26.6, Apple Silicon, against objc2 0.6.5 and objc2-* 0.3.2. This
terminal does **not** have the Accessibility permission. The screen was locked at the start of
the review and unlocked later, so the in-process window fixture ran for the first time.

## What was checked

### `src/macos/sys.rs` (the unsafe boundary)
- **Ownership of `Copy` results.** These calls return +1 objects, and each is wrapped with
  `CFRetained::from_raw` only on `kAXErrorSuccess` with a non-null result:
  `AXUIElementCopyAttributeValue`, `CopyMultipleAttributeValues`, `CopyAttributeValues`,
  `CopyAttributeNames`, `CopyActionNames` and `CopyElementAtPosition`.
  `AXUIElementCreateApplication` / `CreateSystemWide` go through objc2's constructors, which
  take the +1 reference.
- **Borrowed values.** `CFArrayGetValueAtIndex` (`item`) and `CFDictionaryGetValue`
  (`dict_get`) return +0 references. Their lifetimes are tied to the container, and anything
  kept is retained through `AxElement::from_cf` (`CFRetained::from(&T)`). Indices are
  bounds-checked against `CFArrayGetCount`.
- **Type checks before casts.** `downcast_ref` checks `CFGetTypeID` first. The local
  `cast::<T>` runs only after comparing the ids cached in `type_ids()`.
- **objc2 `Get` wrappers.** `AXObserverGetRunLoopSource`, `CFURLGetString` and
  `CFAttributedStringGetString` were read in the objc2 sources. All of them call
  `CFRetained::retain` (+0 to owned), so nothing is over-released.
- **`AXValueGetValue`.** It is called only with the type `AXValueGetType` reported, and with an
  out-parameter of exactly that struct: `CGPoint`, `CGSize`, `CGRect` (CGFloat = f64) or
  `CFRange` (two `CFIndex`). The `kAXValueAXErrorType` missing-attribute marker decodes to
  `None`. Unit tests round-trip all four types through `AXValueCreate`.
- **CFString conversion.** `CFStringGetMaximumSizeForEncoding` sizes the buffer for
  `CFStringGetBytes`, and the used length is honoured. The `CFStringGetCStringPtr` fast path
  was wrong (see fixes). `CFNumber` takes the float path when `CFNumberIsFloatType`, otherwise
  `as_i64`.
- **Integer conversions.** `AXUIElementGetAttributeValueCount` clamps negatives to 0. The
  ranged-read arguments could wrap negative (fixed). A pid from the window list
  (`i64 as Pid`) always fits.
- **`AXUIElementSetMessagingTimeout`.** This is per element *object*, a local float with no
  IPC. On the system-wide element it sets the process-wide default, which
  `AxBackend::with_config` does deliberately and documents.
- **Private `_AXUIElementGetWindow`.** Its signature is `AXError (*)(AXUIElementRef,
  CGWindowID *)`. It was linked directly (fixed: now resolved with `dlsym`).
- **CoreGraphics.** In the display list calls, `CGGetActiveDisplayList` and
  `CGGetOnlineDisplayList` write at most `max` ids into a 16-entry buffer. The window
  information path uses `CGWindowListCopyWindowInfo` (+1, owned by objc2),
  `CGRectMakeWithDictionaryRepresentation` with a valid out-parameter, and the `kCGWindow*`
  keys, which are immutable statics.
- **`kill(pid, 0)`.** `EPERM` counts as "exists", and pid ≤ 0 is rejected before the call.
- **`Send`/`Sync` on `AxElement`.** An AXUIElementRef is an immutable CF object, CF
  retain/release is atomic, and each AX call is an independent request. This is accepted, with
  one caveat under assumptions below.

### `src/macos/observer.rs` (AXObserver)
- **Callback signature.** `unsafe extern "C-unwind" fn(NonNull<AXObserver>,
  NonNull<AXUIElement>, NonNull<CFString>, *mut c_void)` matches objc2's
  `AXObserverCallback`. The element is retained before it is logged.
- **The refcon hazard.** The README reports that HIServices on 26.x passes the refcon as a
  notification name. The mitigation is a null refcon, with state found through a global
  directory keyed by observer address that holds `Weak<Watched>`. It is sound:
  - The callback upgrades the `Weak` under the directory lock and then holds its own `Arc`.
  - `Watch::drop` removes the key *before* the observer field is released, so an address
    cannot be reused while it is still keyed.
  - Observers of exited apps are kept (`retired`) until the run-loop thread has been
    **joined**, so no callback can run for a released observer.
  - Notification names are leaked `CFString`s, never released.
- **Run loop.** The source comes from `AXObserverGetRunLoopSource` (retained). It is added to
  the dedicated `cu-ax-observer` thread's loop in `kCFRunLoopDefaultMode`, which is the mode
  `CFRunLoopRun` services. A far-future `CFRunLoopTimer` keeps that loop from returning.
  Add/remove from other threads is CF-thread-safe. Drop removes the sources, then keeps calling
  `CFRunLoopStop` + `CFRunLoopWakeUp` until the thread has finished, because a stop sent before
  the loop starts is lost. Only then does it release the observers.
- **Panics across FFI.** A panic was not contained (fixed). There was also a possible hang when
  the tracker is dropped on its own thread (fixed).

### `src/macos/{mod,source,attrs,cache}.rs`
- Safe Rust over `sys`. The batched-reply decoding relies on
  `AXUIElementCopyMultipleAttributeValues` (options 0) returning one entry per requested name,
  in order, with error markers in place of missing values. That is Apple's documented
  contract, and the code tolerates short replies through bounds-checked `item`.
- The static `Request` / `Names` arrays of constant strings are `Send + Sync`, which is
  justified: they are immutable CF objects.
- `adopt_element` is an `unsafe fn` with a documented contract (null or a live CF object),
  checked with `CFGetTypeID`.

### Tests, benches, examples
- **Main thread.** `tests/inprocess.rs` is `harness = false` and asserts a `MainThreadMarker`.
  The criterion bench's `main` checks `MainThreadMarker::new()` and skips otherwise. Every
  AppKit object in `tests/support/fixture.rs` is created through an `mtm`.
- **Fixture window.** Created with `setReleasedWhenClosed(false)` and closed in `Drop`. It is
  transparent, ignores the mouse, is ordered back, uses the accessory activation policy and is
  never activated. It acts only on this process.
- **Data source (`define_class!`).** The `numberOfRowsInTableView:` → `NSInteger` and
  `tableView:objectValueForTableColumn:row:` → `id` signatures match AppKit. The second returns
  an autoreleased object through `method_id`, which objc2 handles.
- **Fixture externs.** `NSAccessibilityPostNotification(id, NSString*)` is public.
  `NSAccessibilityCreateAXUIElementRef(id)` is **private and linked directly**, but test-only;
  see gaps.
- **Example and live tests.** `examples/ax_probe.rs` and `tests/live.rs` only read. The
  writing live tests are `#[ignore]` plus `CU_LIVE_TESTS=1`, and were not run.

## What was fixed

| Commit | Defect | Severity |
|---|---|---|
| 1158f6b (coordinator) | `screens()` returned nothing while every display was asleep, because `CGGetActiveDisplayList` reports zero, which silently disabled `visible_only` culling. It now falls back to online displays minus mirrors, then the main display. | wrong result |
| 05bfea4 | `sys::string`: the `CFStringGetCStringPtr` fast path read the C string with `CStr::from_ptr`, which stops at an **embedded NUL**, so text was silently truncated. It now uses the fast path only when the byte length equals `CFStringGetLength`. Test: an 81-char ASCII string with a NUL. | wrong result |
| 3ca9002 | `_AXUIElementGetWindow` (private) was linked with `extern "C"`. If a macOS release dropped it, every binary using cu-ax would fail to load. It is now resolved once with `dlsym(RTLD_DEFAULT, …)`; when absent, `window_id()` returns `None` and window targets fall back to geometry matching. Test: the symbol resolves. | crash at load (future OS) |
| 47bbc99 | The AXObserver callback ran user `on_change` callbacks with no `catch_unwind`. A panic, including the `assert_eq!` inside the rich.rs callback, would unwind through HIServices and `CFRunLoopRun` frames. It is now contained at the FFI boundary. Test: a panicking listener does not escape `on_notification`. | UB |
| d82b4a6 | Dropping the backend from a callback on the observer thread (a callback holding the last reference) made `ChangeTracker::drop` wait forever for its own thread. It now stops the loop and detaches, leaking the observers instead of releasing them under a live callout. Test: a timer on the observer loop drops the tracker. Without the fix it hangs, verified. | hang |
| 8fd0a27 | Retired watches of exited apps kept their whole `Watched` state, a log of up to 512 retained `AXUIElement`s, until the backend died, which grows without bound in a daemon. The shared state is now released at retirement; only the observer is kept. Test included. | leak |
| 4f6fb16 | `copy_values` cast `usize` to `isize` with `as`, so `max_children + 1` with a huge cap became negative: AX rejected it and the list was silently cut to 513 entries. The arguments now saturate. Test included. | wrong result (absurd config) |
| dc7c63f | `AxBackend` said "any thread", but own-process requests are answered by AppKit on the caller's thread, and AppKit is main-thread-only. Documented. | doc |
| b6c9caa | First unlocked run of the window checks. `menu_checks` ran against the 100 000-row fixture, whose full snapshot is truncated by `max_children` and so, by design, never patched. It now runs on a menu-only fixture. The "scrolled" labels sat above the scroll view's initially visible band, which the AX frames confirmed: the area spans y 222–422 and "scrolled 0" is at y 186. They are now placed inside that band. | test bug |
| d8c2a49 | The 1.88 MSRV clippy lint: `map_or(true, …)` became `is_none_or`. | lint |

## Verified by this run (screen unlocked, no Accessibility permission)

`cargo test -p cu-ax`:
- 87 unit tests pass.
- The in-process fixture passes completely. That covers 1 507-element and rich windows, ids,
  limits, culling, the window target, writes to its own controls, the observer, the patched
  cache, sheet and popover.
- 14 live tests pass, skipping because the permission is missing. The 3 `#[ignore]` tests were
  not run.

Release numbers, in-process (this process reading its own AppKit UI, no IPC, load average
about 30 from other agents, so expect noise):

| Measurement | Result |
|---|---|
| 1 507-element window, full snapshot (actions all / interactive / none) | 73.8 / 64.1 / 65.4 ms (≈ 43–49 µs per element) |
| Rich window, visible-only (129 kept, 448 culled): single pass / auto two-phase / always two-phase / auto + tailored | 24.3 / 16.5 / 20.7 / 14.7 ms |
| 100 000-row table: `AXChildren` / `AXRows` in one request | 117 / 107 ms |
| 100 000-row table: `AXVisibleRows`; child count | 97 µs; 2.9 µs |
| Visible-only kept | 7 rows; 6 of 400 scrolled and 7 of 60 nested labels |
| After one value change: patched snapshot vs full visible-only walk | 252 µs (1 read) vs 17.9 ms |
| Window moved | patched in 16.2 ms |

`cargo bench -p cu-ax --bench snapshot -- inprocess` (criterion medians):

| Benchmark | Median |
|---|---|
| Menu, 43 elements: AXFrame / position+size | 3.78 / 6.72 ms |
| Menu, 114 settled: cached unchanged / walked | 531 ns / 5.72 ms |
| Menu, 114 settled: after one menu changed | 998 µs (4 372 of 4 372 patched) |
| `element_by_id` | 29 µs |
| `locate` by climbing parents | 142 µs |
| Window, 1 614 elements: actions all / none | 83.6 / 70.7 ms |
| Window, 1 614 elements: position+size | 101.9 ms |
| Window, 1 614 elements: tailored | 57.5 ms |
| Window, 1 614 elements: visible-only | 74.8 ms |
| Window, 1 614 elements: first 100 | 9.6 ms |
| Resolve window target | 5.0 ms |
| Cached unchanged: shared / cloned | 531 ns / 117 µs |
| After one value change | 304 µs |
| Rich visible-only: single / auto / two-phase / auto + tailored | 27.5 / 19.0 / 21.9 / 19.0 ms |
| Rich, everything with max_children 200 | 72.9 ms |
| Rich, 5 ms deadline, prioritised | 5.6 ms |

## Live run with the permission (2026-11-29)

The Accessibility permission was granted to this process tree, so the cross-process paths ran
for the first time, read-only, against the applications the user had open (Finder, Dia, Discord,
Spotify, Messages, System Settings, the Dock). `cargo test -p cu-ax` passes (90 unit tests, the
in-process fixture, 15 live tests; the 3 `#[ignore]`d writing tests were not run).

Confirmed or refuted:

- **Cross-process ownership: confirmed in practice.** Thousands of cross-process snapshots
  (up to 1 883 elements each), patched snapshots, hit-tests and focus queries ran without a crash
  or leak symptom. Hung applications and `kAXErrorCannotComplete` mid-walk were still not seen.
- **`_AXUIElementGetWindow` on other processes' windows: confirmed.** It returned the window
  server's id for windows of Finder, Dia, Discord, Spotify, System Settings and Messages
  (45 µs–1.3 ms), and `kAXErrorIllegalArgument` for one Finder window element with no window id;
  `TreeTarget::Window` resolved through it, not the geometry fallback.
- **`AXFrame` on other toolkits: confirmed for Finder** (`reading_strategies_agree_on_a_real_tree`
  passes; same elements and frames as `AXPosition` + `AXSize`). Chromium and Electron trees
  (Dia, Discord) walk with `AXFrame` without falling back.
- **Thread safety of AXUIElement across threads: no counter-evidence.** Walks with 2–8 threads
  against real applications returned the same trees as single-threaded ones.
- **New: the system-wide element needs a window-server connection.** Before the process has one,
  `AXFocusedUIElement` / `AXFocusedApplication` on the system-wide element fail with
  `kAXErrorCannotComplete` in under a microsecond, every time; after any CoreGraphics window-list
  call, never. `focused_element` now opens the connection on that error and retries (12a22bc).
  Not a soundness issue, but it made the first `focused_element` of every process guess the
  frontmost application from the window list.
- **New: one element at two places in a tree.** Finder's sidebar lists 12 elements under two
  parents. Ids differ by path and share a registry handle, which is correct; the patched cache
  refreshed only one copy (a stale-data bug, fixed in a195387).

## Assumptions still unconfirmed

- **Hung applications.** No application stopped answering during the run, so the breaker and
  the partial-tree path have still only been exercised by unit tests.
- **The refcon hazard and its fix.** Both are reported from the original author's runs: crashes
  about one run in ten, and 300 clean runs since. This review confirms the null-refcon design is
  memory-safe, but cannot confirm HIServices' behaviour. The claim that HIServices keeps using
  an observer after `AXObserverAddNotification` returns, which is why observers are never
  released while the tracker lives, is likewise taken on trust.
- **Thread safety of AXUIElement, formally.** Apple documents none; the live run found no
  problem. `AXUIElementSetMessagingTimeout` on one element object from two threads is a racy
  float store inside HIServices: benign in practice, but formally a data race.
- **`AXFrame`** is not public API; it agreed wherever it was checked (AppKit, Finder).
- **Own-process requests run on the caller's thread.** Inferred from the fixture behaving only
  on the main thread; not confirmed from Apple documentation.

## Known gaps, not fixed

- **Private symbol in the fixture.** `tests/support/fixture.rs` links the private
  `NSAccessibilityCreateAXUIElementRef` directly (test binaries only). `rich.rs` leaks the +1
  reference it returns, once per run.
- **Pid reuse.** A watch keyed by a pid that exited and was reused before the next `watch` call
  keeps the dead process's observer. The cache then sees no notifications and serves snapshots
  up to `cache_max_age` old.
- **Display list cap.** `display_list` reads at most 16 displays.
- **Timing flake.** `walk::tests::slow_sources_are_pipelined` failed once at load average 30.
  It passes on rerun.
