# cu-input: unsafe / FFI soundness review

An independent review of every `unsafe` block and every Apple framework call in `src/`,
`tests/` and `benches/`, done on macOS 26 (Darwin 25.6, arm64). No event was posted, no app
was launched or focused, nothing that can prompt was called, and no `#[ignore]`d test was run.
Facts marked *observed* come from read-only probes: in-memory `CGEvent`s that were never posted,
Objective-C runtime type encodings, `malloc_size`, and autorelease-pool slot counts.

## What was checked

### `src/macos/ffi.rs` (hand-written externs)
- `AXIsProcessTrusted() -> Boolean`: was declared `-> bool`. **Fixed**: it is now read as `u8`
  and compared with 0.
- `TISCopyCurrentKeyboardLayoutInputSource` returns +1 (Copy rule) and is released once in
  `Source::drop`. `TISGetInputSourceProperty` follows the Get rule and is never released.
  `kTISPropertyUnicodeKeyLayoutData` is an immutable `CFStringRef` constant.
- `UCKeyTranslate` matches the C prototype exactly: `const UCKeyboardLayout*`, `UInt16` keycode,
  `UInt16` action, `UInt32` modifier state, `UInt32` keyboard type, `OptionBits` = `u32`,
  `UInt32*` dead-key state, `UniCharCount` = `unsigned long` = `usize` (both `max` and
  `actual`), `UniChar*` = `*mut u16`, and an `OSStatus` = `i32` return. `LMGetKbdType` returns
  `u8`.
- `CFRelease`, `CFDataGetBytePtr`, `CFDataGetLength` (`CFIndex` = `isize`),
  `clock_gettime_nsec_np(clockid_t)`, `sysctlbyname`, `pthread_main_np`, and
  `dispatch_async_f(queue, ctx, dispatch_function_t)`. The callback is an `extern "C" fn`, so a
  Rust panic inside it aborts instead of unwinding into libdispatch.
- `NSApp` was a non-`mut` extern static read with `read_volatile` while AppKit may write it from
  another thread. Rust may assume such a static never changes. **Fixed**: it is now declared
  `AtomicPtr<c_void>` (same layout) and read with an `Acquire` load.
- ABI: the framework blocks are now `extern "C-unwind"`, as in the objc2 crates, so an
  Objective-C exception crossing them is defined behaviour.

### `src/macos/layout.rs` (TIS + UCKeyTranslate)
- `CFDataGetBytePtr` lifetime: the slice borrows `&self` (the +1 source). The map is built
  while the source is alive. Only the pointer *value* is kept, for change detection, and the
  cached `Source` stays alive, so a reused address cannot be mistaken for the same layout (no
  ABA).
- `UCKeyTranslate` buffer: 4 units, and `max_string_length` = `buf.len()`. `len` is clamped
  before slicing. The dead-key state starts at 0 for every call, and results with a dead key
  (`dead != 0`) are dropped. Modifier bytes are `shiftKey >> 8` = 0x02 and `optionKey >> 8` =
  0x08. Both are correct.
- Threading: every TIS call holds the process-wide `TIS_LOCK`. In a UI app off the main thread,
  the refresh is hopped to the main queue with `Arc::into_raw` / `from_raw`, taken back exactly
  once. Lock order is always TIS lock then state lock, and the background waiter never takes the
  TIS lock, so there is no deadlock. Off-main TIS calls in a *non-UI* process are exercised by
  the test harness, whose test threads are never the main thread.
- **Fixed**: the final drop of the cached source (`SystemLayout` drop, or the end of
  `refresh_on_main`) ran outside `TIS_LOCK`. `Drop for Shared` now takes the lock.
- **Fixed**: each refresh left 4 TIS objects in the caller's autorelease pool (*observed*).

### `src/macos/mod.rs` (CGEvent construction)
- Every `CGEventCreate*` / `CGEventCreateCopy` result goes through objc2's
  `CFRetained::from_raw` (+1, released on drop). Checked against
  `objc2-core-graphics-0.3.2/src/generated/CGEvent.rs`.
- `CGEventKeyboardSetUnicodeString(event, UniCharCount, *const UniChar)`: the length is in
  UTF-16 units and is at most `MAX_UNICODE_UNITS` = 20. That matches the `[20S]` payload in
  SkyLight's `SLSEventRecord` type encoding (*observed*). `UnicodeChunk::push_char`/`push_str`
  check capacity, so a surrogate pair is never split. `TextChunker` breaks only at grapheme
  boundaries, or at code points inside a cluster wider than 20 units.
- `CGEventCreateScrollWheelEvent2` with `i32` wheels: the values come from `scroll::chunks`,
  which caps each chunk at `i32::MAX` using `i128` arithmetic. Non-finite deltas and points are
  rejected in `Driver`.
- Timestamps: `clock_gettime_nsec_np(CLOCK_UPTIME_RAW)` gives nanoseconds. *Observed*: AppKit's
  `+[NSEvent eventWithCGEvent:]` reads the field as nanoseconds since boot (it matched
  `systemUptime`). A `mach_absolute_time` value would have been 41.67x off on Apple Silicon.
- Media keys: `+[NSEvent otherEventWithType:…]` is checked against the objc2-app-kit binding
  (`c_short` subtype, `NSInteger` data). `-CGEvent` returns `Retained`, and the result is copied
  with `CGEventCreateCopy`. **Fixed**: this path left 12 autoreleased objects per event in the
  caller's pool (*observed*).
- `Send`/`Sync` for the `CGEventSource` wrapper: the source is configured once and then only
  read by `CGEventCreate*`. Apple does not document `CGEventSource` as thread-safe; see
  assumptions.
- `macos_major_version`: uses a 32-byte buffer. `len` is clamped and trailing NULs are trimmed.

### `src/macos/pasteboard.rs` (NSPasteboard)
- `-releaseGlobally` is sent through `msg_send!` with no arguments and a `void` return
  (objc2-app-kit does not bind it). `NSPasteboardTypeString` is an immutable extern constant.
  `accessBehavior` (macOS 15.4+) is guarded by `respondsToSelector:`.
- **Fixed**: `save`, `write_text`, `restore`, `name`, `change_count`, `read_may_prompt`, the
  constructors and `Drop` left objects in the caller's pool. `save` left 13 and dropping a unique
  pasteboard left 1, autoreleased during `-dealloc`. The field is now a `ManuallyDrop` that is
  dropped inside a pool.
- The `Send`/`Sync` note is corrected. The mutex serializes this value only. The general
  pasteboard is a process-wide singleton that AppKit may use at the same time, and that relies
  on NSPasteboard's own locking.
- Tests: only `SystemPasteboard::unique()` is ever written. `for_window_driver_targets_the_pid…`
  constructs a general pasteboard handle but never reads or writes it. No non-ignored test
  touches the user's clipboard.

### `src/macos/skylight.rs` (private, feature `skylight`)
- Runtime resolution: `dlopen(SkyLight, RTLD_LAZY | RTLD_LOCAL)`, with Darwin values 0x1 and
  0x4, and `RTLD_DEFAULT` = -2. The handle is never closed. Symbols are cached in a `OnceLock`
  (fn pointers and `usize`, so it is `Send + Sync`). Every symbol is optional, and a missing
  `SLEventPostToPid` falls back to `CGEventPostToPid`. All six symbols the crate uses resolve on
  macOS 26 (*observed*).
- Factory signature: `+[SLSEventAuthenticationMessage messageWithEventRecord:pid:version:]` has
  type encoding `@32@0:8^{SLSEventRecord=…}16i24I28` (*observed*). That matches
  `AuthFactoryFn(Class, SEL, *mut record, i32, u32) -> id`. The class method is checked on the
  metaclass.
- `class_respondsToSelector` returns `BOOL`, which is `signed char` on x86_64. **Fixed**: it is
  now read as `u8`. **Fixed**: all fn-pointer types are now `"C-unwind"`.
- **Fixed (UB)**: `event_record` probed offsets 24, 32 and 16 on the claim that every `CGEvent`
  is larger than 40 bytes. *Observed*: `malloc_size(CGEvent)` is exactly 32, so offset 32 read
  past the allocation. Offset 16 is the `uint32_t` field plus padding, and reading it as a
  pointer could hand garbage to SkyLight. It now reads only offset 24, after checking the block
  size, and requires the result to be a live malloc block.
- **Fixed**: the auth message's autoreleased reference is drained in a pool.
  *Observed*: `SLEventSetAuthenticationMessage` retains the message (retain count 1 to 2), so the
  event keeps it alive.
- `CGEventSetWindowLocation(CGEventRef, CGPoint)` passes the `CGPoint` by value (`repr(C)`, two
  doubles). `SLEventSetIntegerValueField(CGEventRef, u32, i64)`. These prototypes come from the
  reference implementation, not from a type encoding.

### Elsewhere (`event.rs`, `scroll.rs`, `driver.rs`, `text.rs`, `background.rs`, tests, benches)
- Integer conversions: button numbers are validated as 31 or less before `1 << button` and
  `as u8`. `click_state` is `u8` widened to `i64`. Keycodes are `u16`. `UnicodeChunk.len` is at
  most 20 and fits `u8`. Media `data1` goes `i64 -> isize` (64-bit). Pids are encoded with
  `.max(0)` and fit `i32`.
- Scroll: `f64 as i64` saturates, and NaN or infinity is rejected first. `chunks` divides with
  `div_ceil` and splits in `i128`.
- `tests/live_testapp.rs` and `live_noop_mouse_move` are `#[ignore]`d and also gated on
  `CU_LIVE_TESTS=1`. The benches only construct events.

## Fixes (commits on `main`)
- `bf5df8b` skylight `event_record` reads only offset 24, inside the 32-byte block (was an
  out-of-bounds read / garbage pointer).
- `4a17193` drains autoreleased AppKit/TIS/SkyLight objects per call (an unbounded leak on
  worker threads). Has a pool-slot-counting regression test.
- `d78d4df` `Boolean`/`BOOL` returns read as `u8`, `NSApp` as `AtomicPtr`, `C-unwind` ABI.
- `ec91b4b` the last cached TIS source is released under `TIS_LOCK`.
- `51c1893` clippy is clean at MSRV 1.88.

## Not fixed (deliberately)
- Huge finite scroll deltas saturate to `i64::MAX` pixels. Without `scroll_chunk_px` that plans
  about 4.3e9 events of `i32::MAX` each. This is defined behaviour and cancellable with
  `release_all`, but any cap is a product decision.
- `PostTarget::Pid(negative)` is silently stored as pid 0.
- In a UI app whose main queue is never serviced, `lookup_via_main` leaks one `Arc` and stays
  "refresh pending" forever. Lookups then fall back to the last map, or to Unicode events.
- *Observed* in the probe: releasing a `CGEvent` that carries an auth message does not drop the
  message's retain count. SkyLight may leak one message per authenticated key event. This is
  outside this crate.

## Assumptions only a permitted live run can confirm
(Accessibility granted, event posting allowed, against the fixture app.)
1. `CGEventPostToPid` delivers window-targeted events, with fields 51/91/92 plus the target pid,
   to a background window without activating it, and points outside the window are never sent.
2. The SkyLight prototypes: `SLEventPostToPid(pid_t, CGEventRef)`,
   `CGEventSetWindowLocation(CGEventRef, CGPoint)` (window-local on 27+, global before),
   `SLEventSetAuthenticationMessage(CGEventRef, id)`. Also that an authenticated key event is
   accepted by Chromium-like targets, and that `version = 0` is right.
3. The 20-unit Unicode payload survives posting intact, and grapheme-chunked text arrives
   unsplit.
4. Media-key `NX_SYSDEFINED` events built off the main thread are honoured.
5. Paste typing restores the general pasteboard, and `read_may_prompt` predicts the macOS
   15.4+ paste alert correctly.
6. TIS from the main-queue hop inside a real UI host (an `NSApp` process) behaves as designed,
   with no HIToolbox main-thread assertion. Only the non-UI, off-main path runs in tests.
7. Sharing one `CGEventSource` across threads while posting is safe. Concurrent construction is
   tested; concurrent posting is not.
