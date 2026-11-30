# cu-capture: unsafe / FFI soundness review

An independent review of every `unsafe` block and every Objective-C, CoreFoundation,
CoreGraphics, CoreVideo, IOSurface, CoreMedia, ScreenCaptureKit and dispatch call in `src/`,
`tests/` and `benches/`. It was checked against the locked binding sources (objc2 0.6.5, the
objc2-* framework crates 0.3.2, block2 0.6.2, dispatch2 0.3.1).

The review ran on a machine **without** Screen Recording permission, with the screen locked
and the displays asleep. Anything that needs a running ScreenCaptureKit stream or screenshot
was checked by reading the code only. Those items are listed under
[Live-only assumptions](#live-only-assumptions).

## Fixed

| Commit | Defect | Severity |
| --- | --- | --- |
| `51285d8` (coordinator) | `displays()` returned an empty `Ok` while every display slept, because `CGGetActiveDisplayList` reports zero drawable displays. It now falls back to `CGGetOnlineDisplayList` without hardware-mirror secondaries, then to `CGMainDisplayID`, then returns `NotFound`. The engine never caches an empty list. | wrong result |
| `51285d8` (coordinator) | `ScreenCapture::has_permission()` is implemented. It only calls `CGPreflightScreenCaptureAccess` and never prompts. | missing API |
| `c676dd6` | `LockedPixels.data` was a `pub &'a [u8]` tied to the *buffer's* lifetime, not to the lock guard. Code could copy the slice out (`let d = LockedPixels::lock(&b)?.data;`) and read it after `Drop` had called `CVPixelBufferUnlockBaseAddress`. Nothing in the crate did this yet, but the type allowed it. The pixels now sit behind `fn data(&self)`, so the borrow cannot outlive the guard. Test: `locked_pixels_span_exactly_the_image`. | UB (latent) |
| `13efbf1` | `cg::image_to_frame` computed `width * 4 * height` without overflow checks. In release builds a huge size wraps, `pixels::zeroed` allocates a short buffer, and `CGBitmapContextCreate`/`CGContextDrawImage` then write past its end. The size is now checked (`bitmap_size`), and `draw()` checks the buffer it is handed before it creates the context. Test: `sizes_that_do_not_fit_in_memory_are_refused_before_drawing`. | UB (heap overflow; sizes come from window-server geometry, so unlikely to be reachable) |
| `cec3c9e` | `ChangeSignal::wait` (and with it `wait_quiet`), `FrameSlot::wait_until` and `main_thread::wait` computed `Instant::now() + timeout`, which panics for a timeout such as `Duration::MAX`. They now use `checked_add` and treat an overflow as "no deadline". Tests: `an_unrepresentable_timeout_means_no_deadline`, `wait_until_accepts_an_unrepresentable_timeout`. | crash (panic in the public API) |
| `04df9ee` | The SAFETY note on `CGDisplayRegisterReconfigurationCallback` said the callback "only touches an atomic", but it also runs the listeners. The note on `sck::supported()` said classes "would not resolve", but the framework is strongly linked, so the binary does not load at all below 12.3. | doc |
| `bc40bc4` | Clippy lints gated on the MSRV after the bump to 1.88 (`as_chunks`, `repeat_n`). Behaviour is unchanged. | lint |
| `5430713` | Found in the first permitted run. A static screen makes ScreenCaptureKit send nothing at all, so a fresh capture waited out `fresh_wait` (100 ms) for an idle sample that never came, then took a one-shot: 149 ms p50. Fresh captures now also accept the stream's silence for one refresh plus delivery slack after the call (see README, "Fresh captures"). The first-frame wait drops from 1 s to `max(6 frame intervals, 100 ms)`. Tests: `a_quiet_stream_answers_a_fresh_capture_within_a_frame_without_a_one_shot` and three siblings. | slow (wrong design assumption) |
| `0e12bd0` | A capture blocked on `startCaptureWithCompletionHandler` for up to the 3 s timeout. The completion is no longer awaited: a later error fails the stream, and a stream silent for four timeouts after starting is retired with back-off. Test: `a_stream_that_never_delivers_anything_is_retired_and_restarted_after_a_back_off`. | slow cold path |

## What was checked

### `macos/sck.rs` (ScreenCaptureKit)

- **Completion handlers.** Each handler is checked for its signature, ownership and lifetime:
  - `getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:` takes
    `Fn(*mut SCShareableContent, *mut NSError)`. The content is +0 and is taken with
    `Retained::retain`.
  - `SCScreenshotManager captureSampleBufferWithFilter:configuration:completionHandler:` takes
    `Fn(*mut CMSampleBuffer, *mut NSError)`. The sample is +0 and is taken with
    `CFRetained::retain`.
  - `startCaptureWithCompletionHandler:` and `stopCaptureWithCompletionHandler:` take
    `Fn(*mut NSError)`.

  Every handler is an `RcBlock` that captures only a `SyncSender`, plus the `KeepAlive` for
  stop. The callee copies the block. A handler that fires after the caller timed out and
  returned calls `try_send` on a disconnected channel and drops its value, so nothing dangles.
  block2 does not require captured state to be `Send`, so this was checked by hand: a
  `SyncSender` is `Send`, and `KeepAlive` holds only `Retained<SCStream>`,
  `Retained<StreamOutput>` and a dispatch queue, all of which are safe to release from any
  queue.
- **`StreamOutput` (`define_class!`).** The method selectors and argument types match the
  `SCStreamOutput` / `SCStreamDelegate` protocols:
  - `stream:didOutputSampleBuffer:ofType:` takes `&SCStream, &CMSampleBuffer,
    SCStreamOutputType`.
  - `stream:didStopWithError:` takes `&NSError`.

  Both bodies run inside `catch_unwind`. The few statements outside it in the idle-stop branch
  (`retain`, `RcBlock::new`) cannot panic. `init` goes through `msg_send![super(this), init]`
  after `set_ivars`. The ivars (`Arc<StreamShared>`) are `Send + Sync`, which is what concurrent
  calls from the sample queue and the delegate queue need. Test:
  `callback_object_responds_to_the_stream_selectors`.
- **Stream lifetime.** On drop, `Stream` stops the stream and moves stream, output and queue
  into the stop handler, so they outlive the stop. The idle stop started from the sample queue
  does the same. A start that fails or times out drops `this`, which stops whatever did start.
- **Availability.**
  - `setPreservesAspectRatio:`, `setIgnoreShadowsSingleWindow:`, `pointPixelScale` and
    `SCScreenshotManager` (all macOS 14.0) are behind `available!(macos = 14.0)` /
    `has_screenshot_manager()`.
  - `with_fallback` cannot reach `via_sck` without that check, and `window_scale` checks again
    itself.
  - Everything else used is from 12.3: `initWithDisplay:excludingApplications:exceptingWindows:`,
    `initWithDesktopIndependentWindow:`, `colorSpaceName`, `queueDepth`, `scalesToFit` and the
    `SCStreamFrameInfo*` keys.
  - Nothing newer than 14.0 is called, and nothing calls `captureMicrophone` or other
    14.2/15 properties.
- **Sample attachments.**
  - `CMSampleBufferGetSampleAttachmentsArray(false)` and `CMSampleBufferGetImageBuffer` are
    "Get" functions, and the generated wrappers retain them, which is correct.
  - `CFDictionaryGetValue` returns +0 and is then retained.
  - NSString keys and dictionary values rely on toll-free bridging.
  - Dirty rects are parsed with `CGRectMakeWithDictionaryRepresentation` or
    `NSValue::get_rect`. `get_rect` checks the encoding, so an `NSNumber` (an `NSValue`
    subclass) is rejected.
  - `dirty_pixels` rejects rects that are NaN or outside the frame.

  Tests: synthetic sample buffers built with `CMSampleBufferCreateReadyWithImageBuffer`
  (`sample_attachments_are_decoded`, `dirty_rectangles_*`, `on_sample` tests).
- **`Shared<T>` (`unsafe impl Send/Sync`).** It is private and wraps only `SCShareableContent`,
  `SCDisplay`, `SCWindow`, `SCRunningApplication`, `SCContentFilter`, `SCStream` and
  `StreamOutput`. That is justified by ScreenCaptureKit's documented use from arbitrary queues.
  `SharedSample` (`Send` only) carries an immutable `CMSampleBuffer`.
- **Error mapping.** `SCStreamErrorUserDeclined = -3801` is matched in `SCStreamErrorDomain`.
  Any failure while `CGPreflightScreenCaptureAccess` says "denied" becomes `PermissionDenied`.
  Test: `user_declined_maps_to_permission_denied`.

### `macos/pixel_buffer.rs` (CoreVideo / IOSurface)

- **Locking.**
  - `CVPixelBufferLockBaseAddress(ReadOnly)` is paired with an unlock using the same flags in
    `Drop`, and every early return after the lock goes through that `Drop`.
  - The format is checked before locking: `kCVPixelFormatType_32BGRA`, not planar.
  - Width and height go through `u32::try_from`, must be non-zero, and `stride >= width*4`.
  - The slice length is `stride*(h-1) + w*4`, which is ≤ `bytesPerRow*height`.
  - `CVPixelBufferGetDataSize` is not used, because it is unreliable for IOSurface-backed
    buffers.
- **`RetainedPixels` (`Send + Sync`).**
  - `CVPixelBufferGetIOSurface` is a Get function and the wrapper retains it.
  - `IOSurfaceIncrementUseCount` is balanced by a decrement in `Drop`, before the buffer and
    surface are released.
  - `fill` / `lend` only ever take read-only locks.
  - `lend` hands its slice to a higher-ranked `FnMut(&FrameMeta, &[u8])`, so the slice cannot
    escape the lock. A panic in `visit` unlocks while unwinding.
  - Tests use real `CVPixelBufferCreate` buffers, including IOSurface-backed ones
    (`a_parked_buffer_keeps_its_surface_in_use_until_it_is_replaced`).

### `macos/cg.rs` (CoreGraphics fallback)

- **Ownership.** `CGWindowListCopyWindowInfo`, `CGDisplayCreateImage`,
  `CGWindowListCreateImage` and `CGDataProviderCopyData` are Copy/Create functions, and the
  wrappers return `CFRetained` (+1) for them. `CGImageGetDataProvider` is a Get function and the
  wrapper retains it.
- **`kCGWindowBounds`.** The value is documented as a `CFDictionary` and is read through
  `CGRectMakeWithDictionaryRepresentation`. `window_bounds(0)` returns `None` (probed).
- **Bitmaps.** `CGBitmapContextCreate` writes into `out`, which is now checked to be big enough.
  The context is dropped before `out`. `copy_backing_store` checks that the `CFData` length
  covers `required_len(src_stride, …)` before `as_bytes_unchecked`; the `CFData` is an
  immutable copy.
- **Prompts.** The legacy capture calls can show the Screen Recording prompt by themselves.
  They are reached only after `Platform::ensure_permission`, which uses preflight only, or after
  ScreenCaptureKit failed for a reason other than a denial.

### `macos/display.rs` (displays, reconfiguration)

- **Display lists.** `CGGetActiveDisplayList` / `CGGetOnlineDisplayList` are called through a
  `fn` pointer whose type is checked against the bindings at compile time. Capacity is 32 and
  `count` is clamped. `CGDisplayCopyDisplayMode` is a Copy function, so +1 `CFRetained`.
- **Reconfiguration callback.** `CGDisplayRegisterReconfigurationCallback` gets a static
  `extern "C-unwind"` function and null `user_info`. It is registered once through `Once` and
  never unregistered. Listeners are `Weak` and run under `catch_unwind`. The engine's listener
  only uses `try_lock` on the stream list, so it cannot deadlock against a capture on the same
  thread.
- **Screen names.** `NSScreen::screens` / `deviceDescription["NSScreenNumber"]` run through
  `main_thread::run`, described in the next section.

### `macos/main_thread.rs`, `macos/cursor.rs`

- **`main_loop_running`.** It reads `CFRunLoopCopyCurrentMode(CFRunLoopGetMain())`, which is
  thread-safe in CF.
- **`run`.** It runs `work` in one of three ways:
  - directly, on the main thread;
  - on the main queue through `DispatchQueue::main().exec_async`, when the main run loop is
    running;
  - otherwise **inline, on the calling thread, with `MainThreadMarker::new_unchecked()`**
    (line 41).

  The third case is an assumption: AppKit's `NSScreen` / `NSCursor` reads are safe off the main
  thread while nothing services it. It is exercised read-only by
  `lists_at_least_a_main_display_when_a_session_exists` and
  `the_system_cursor_is_readable_or_absent`, both of which run on test worker threads; real
  display names and the cursor came back. The check-then-act is racy if the main thread starts
  its run loop at that moment.
- **`wait`.** On the main thread it calls `CFRunLoopRunInMode(default, 5 ms)` while waiting, so
  handlers delivered on the main queue still arrive.
- **`cursor::current`.**
  - `CGEventCreate(NULL)` + `CGEventGetLocation` need no permission.
  - `NSCursor.currentSystemCursor` (deprecated) falls back to `arrowCursor`.
  - `-[NSImage CGImageForProposedRect:context:hints:]` returns +0 autoreleased, and the binding
    retains it inside an `autoreleasepool`.
  - `Sprite: Send` carries an immutable `CGImage`.

### `macos/permission.rs`, `macos/clock.rs`, `macos/mod.rs`

- **Permission.** `has_permission`, `recheck` and `ensure` call only
  `CGPreflightScreenCaptureAccess`. `CGRequestScreenCaptureAccess` appears only in
  `request_permission`, at most once per process. It was not called during this review.
- **Clock.** The hand-written `extern "C"` declarations `mach_absolute_time() -> u64` and
  `mach_timebase_info(*mut {u32, u32}) -> i32` match `<mach/mach_time.h>`. `denom == 0` is
  guarded, and the arithmetic uses u128 with saturating `Duration`.
- **Autorelease pools.** Every `MacPlatform` method and `Stream::drop` drains its own
  `autoreleasepool`. Callbacks run on dispatch queues, which have pools of their own.

### `tests/`, `benches/`

The hand-written CF code in `tests/capture.rs::some_window` uses Get semantics on an array the
test owns. Live tests and benches check `has_permission()` and skip; they never request the
permission. No other `unsafe` exists outside `src/macos/`. `slot.rs`, `pixels.rs`, `layout.rs`
and `change.rs` are safe Rust; their panics on bad sizes are documented.

### `windows/` (Desktop Duplication, Windows.Graphics.Capture, GDI)

Written by the Windows port (not part of the review above), with these invariants:

* `d3d::Mapped` holds the only `Map` of a staging texture; its byte slice is built from
  `RowPitch × (height − 1) + width × 4` and lives no longer than the guard, whose `Drop` unmaps.
  Every map happens under the `Surface` mutex, and the device is multithread-protected, so the
  immediate context is never used by two threads at once (the duplication thread, parked
  on-demand frames read by capture threads, and Windows.Graphics.Capture pool threads).
* `AcquireNextFrame` is paired with `ReleaseFrame` on every path that acquired a frame (not on
  `DXGI_ERROR_WAIT_TIMEOUT` or other errors, where nothing was acquired). Metadata and pointer
  buffers are typed `Vec`s whose byte size is passed, then truncated to what the call reported.
* `gdi::Canvas` owns the screen DC, memory DC and DIB section and releases them in reverse
  order in `Drop`; the DIB's pixels are read only after `GdiFlush`. `GetIconInfo` bitmaps are
  deleted right away.
* `display::collect` (the `EnumDisplayMonitors` callback) dereferences the `LPARAM` only during
  the synchronous enumeration that owns the vector.
* `wgc::Agile` asserts `Send`/`Sync` for the WinRT `IDirect3DDevice` wrapper, which is
  free-threaded; everything else crossing threads is `Send`/`Sync` in the `windows` bindings.
* Nothing here was run on Windows from this machine: the OS paths are covered only by the
  ignored live tests the advisory CI job runs.

## Not fixed (known gaps)

- **Re-entrancy while pumping the main run loop** (`main_thread.rs:84`). A caller on the main
  thread pumps the default run loop mode while still holding `ContentCache`'s mutex (in
  `refresh`) or the engine's stream list (in `start_stream`). If a main-queue block that runs
  during the pump calls back into the same capturer, it locks the same `std::sync::Mutex` again
  and deadlocks. This is not UB. Pumping the default mode is what makes main-queue completion
  handlers arrive at all. A fix would mean restructuring so no lock is held across `wait`, which
  is out of scope for a minimal fix.
- **Colour space on the CoreGraphics fallback** (`cg.rs:62-74`). `is_native_bgra` does not
  check the colour space. An 8-bit Display P3 `CGDisplayCreateImage` is copied as is, not
  converted to sRGB, although the doc says "wide colour … is redrawn" and the ScreenCaptureKit
  path honours `ColorSpace::Srgb`. This gives wrong colours, not UB.
- **Class name `CUCaptureStreamOutput`.** Two copies of this crate in one process (two semver
  versions) would make `define_class!` panic on the duplicate class registration.
- **Strong framework link.** ScreenCaptureKit is linked strongly by
  `objc2-screen-capture-kit`, so the binary does not load below macOS 12.3. The README
  documents this; a library crate cannot change it, because `rustc-link-arg` does not propagate.

## Live-only assumptions

Status after the first permitted runs (2026-11-29: Screen Recording granted, screen unlocked,
displays awake, macOS 26.6):

* **Confirmed:** streams start and deliver; the start completion arrives 100–150 ms after the
  call and the first frame 5–8 ms after that, even when the display is quiet. Buffers are
  32BGRA and pass the runtime layout checks (no `frames_rejected` in any run). Dirty rectangles
  arrive and lie inside the display. Completion handlers work with the caller on the main
  thread: `fresh_probe` runs everything from `main()`, and one-shots took ~50 ms with no
  run-loop pumping delay. On-demand frames are read once per new frame. No crash or
  rejected frame was seen over several thousand frames (leaks were not measured).
* **Refuted:** "an unchanged screen produces idle samples at the frame interval". Idle samples
  arrive only while something else on the display changes; a static screen sends nothing.
  Fixed in `5430713`.
* **Still assumed** (items below, except as noted): 1 (exactly-once completion), 2 (delegate
  and output lifetimes), 3 (surface reuse while parked), 6 (reconfiguration callback), 7 (the
  periodic macOS 15+ confirmation; it was not shown during these runs), 8.

The original list:

1. ScreenCaptureKit invokes every completion handler exactly once or releases it without
   calling it, on a private queue rather than the main queue. If it ever used the main queue
   while the main thread is blocked outside `wait`, the call would end in a timeout, not a
   deadlock.
2. `SCStream` holds its delegate weakly and its outputs strongly (or captures them strongly in
   the blocks it enqueues). Once `stream:didStopWithError:` has fired, it sends nothing more to
   a released `StreamOutput`.
3. Holding a delivered pixel buffer plus an `IOSurfaceIncrementUseCount` keeps
   ScreenCaptureKit's pool from refilling that surface while a parked on-demand frame is read.
   Concurrent read-only `CVPixelBufferLockBaseAddress` calls on one buffer, from `with_frame`
   and `latest` at the same time, are permitted.
4. Stream and screenshot buffers really are non-planar `32BGRA` with `bytesPerRow*height`
   mapped bytes. This is validated at runtime; a mismatch is rejected, not read.
5. Dirty rects arrive in frame pixels, as `CGRect` dictionaries or `NSValue`s. Anything else
   is reported as "unknown".
6. `CGDisplayRegisterReconfigurationCallback` fires on the main thread, and only in processes
   whose main thread runs a run loop.
7. On macOS 15 and later, `SCShareableContent` and the legacy `CGDisplayCreateImage` /
   `CGWindowListCreateImage` fallback may show the system's periodic "bypass the private window
   picker" confirmation even with the permission granted. This cannot be avoided from code; it
   was not triggered here.
8. `getShareableContent…` is reached only after the preflight check passes, so it cannot show
   the Screen Recording prompt. If the grant is revoked while the process runs, the cached
   grant could let one call through before `recheck()` notices.
