# cu-capture

Low-latency screen capture for the computer-use toolkit. `ScreenCapturer` implements
`cu_core::ScreenCapture` on top of persistent ScreenCaptureKit streams on macOS and DXGI Desktop
Duplication on Windows (see [Windows](#windows)), so a screenshot is "take the frame the stream
already holds" rather than "ask the window server for one".

```rust
use cu_core::{CaptureOptions, ScreenCapture};

let screen = cu_capture::ScreenCapturer::new();
// First call starts the stream; later calls return from memory.
let frame = screen.capture(&CaptureOptions { max_age_ms: 50, ..CaptureOptions::default() })?;
```

The crate documentation (`cargo doc -p cu-capture --open`) describes freshness, targets and
permissions in detail. This file covers what the API docs do not: which mode to pick, what has
and has not been run against a real screen, and how to validate the rest.

## What a capture costs

| Request | Served by | Cost |
| --- | --- | --- |
| Display, `max_age_ms > 0` | running stream | pointer load + refcount (tens of ns) |
| Display, `max_age_ms == 0` | running stream: the next sample shown after the call, or its silence for one refresh (see "Fresh captures") | 11–18 ms |
| Region on one display | crop of the display stream's frame, cached per frame | one small copy per new frame |
| Region across displays | crops of each display's frame, assembled at the highest density | crop + resample per new frame |
| Window | one-shot (`SCScreenshotManager`), or a per-window stream with `window_streams` | tens of ms, or as for displays |
| Anything, `streaming: false` | one-shot | tens of ms |

Options on `CaptureConfig` (all additive, defaults unchanged from the first version):

* `copy_mode: CopyMode::OnDemand` — the stream keeps the newest capture buffer retained instead
  of copying every changed frame. A stream nobody reads costs no copies at all; the first
  capture of each new frame pays the copy, later captures of that frame share it, and
  `ScreenCapturer::with_frame` reads the buffer in place (zero copies). Choose it when captures
  are occasional (an agent taking a screenshot per step); keep `Eager` when you capture far more
  often than the screen changes and want every capture to be a pointer load.
* `window_streams: true` — window captures come from a persistent stream filtered to that
  window. It keeps delivering the window's own pixels while other windows cover it. Each
  captured window occupies one of `max_streams`.

Two behaviours changed with the second version, without any API change: a region spanning
displays is now composited from all of them (it used to be clipped to the display it mostly
covered), and a stream that starts without delivering a first frame is kept and used once it
does (it used to be stopped and retried). The third version (after the first permitted runs)
made fresh captures trust a quiet stream and stopped blocking captures on stream start; see
"Fresh captures".

## Change notification

Streams know when the screen changes, so settling does not need polling:

```rust
let signal = screen.watch(&CaptureOptions::default())?;      // keeps the stream running
let seen = signal.count();
// ... act ...
match signal.wait(seen, Duration::from_secs(2)) {
    Wake::Changed { change, .. } => println!("changed: {:?}", change.dirty_bounds()),
    Wake::TimedOut => println!("nothing happened"),
    Wake::Stopped => println!("stream ended; watch again"),
}
let settled = signal.wait_quiet(Duration::from_millis(150), Duration::from_secs(2));
```

* `watch(options)` — a `ChangeSignal` for one display, window or region (a region signal only
  counts changes whose dirty rectangles touch it). The watched stream is exempt from
  `idle_stop` while the signal lives.
* `changes()` — a signal for every stream of the capturer; starts nothing.
* `on_change(callback)` — called on the capture thread for every changed frame. Keep it short.
* `FrameChange::dirty` — ScreenCaptureKit's `SCStreamFrameInfoDirtyRects`, converted to global
  points; `None` when the system does not attach them (treat everything as changed).

Only frames ScreenCaptureKit marks as complete are changes; its "idle" samples are not.
Everything is plain `std` (closures, a condvar-backed handle); there are no sibling-crate types.

## System requirements

| macOS | Behaviour |
| --- | --- |
| < 12.3 | Not supported: ScreenCaptureKit is linked unconditionally, the binary will not load. |
| 12.3 – 13 | Streams work. One-shots use the CoreGraphics fallback (`SCScreenshotManager` needs 14). Window frames may include the window shadow and may be letterboxed by a pixel (`ignoreShadowsSingleWindow`, `preservesAspectRatio` need 14). |
| 14 | Everything. |
| 15 – 26 | Everything. The CoreGraphics capture functions are deprecated but still present (checked on 26.6) and only used when ScreenCaptureKit fails. The system may periodically ask the user to re-confirm screen recording; a stream the user or system stops is reported and restarted on the next capture. |

Newer APIs are behind `available!` checks; nothing newer than macOS 14 is called.

## Windows

The same public API and engine (routing, freshness, caching, regions, change signals, idle
stop, stats) run on a Windows backend in `src/windows/`:

| Request | Served by |
| --- | --- |
| Display | a Desktop Duplication thread per display, shared by every stream and capturer of the process |
| Display, `max_dimension` | the same thread; each stream keeps a scaled copy and resamples only the dirty rectangles (box filter, CPU) |
| Region | crop of the native display stream, as on macOS |
| Window | Windows.Graphics.Capture one-shot (or a persistent session with `window_streams`), `PrintWindow` fallback |
| `streaming: false`, duplication unavailable (RDP, some virtual GPUs), fresh fallbacks | GDI `BitBlt` of the monitor |

* The duplication thread copies only moved and dirty rectangles into a staging texture; those
  rectangles are the `FrameChange` dirty rectangles. `AcquireNextFrame` timing out confirms the
  held frame (so `max_age_ms == 0` costs at most about one frame interval on a still screen).
* Rotated displays are turned upright on the CPU (mapping as in Microsoft's DesktopDuplication
  sample); the pointer is drawn from the shape DXGI reports (colour, masked colour, monochrome).
* `DXGI_ERROR_ACCESS_LOST` re-creates the duplication; while a secure desktop (UAC, lock screen)
  shows, captures report `PermissionDenied`; a display that changed resolution, position or
  rotation ends its streams and the next capture restarts them.
* `CopyMode::OnDemand` keeps the staging texture and maps it only when a capture asks;
  `with_frame` lends the mapped texture when no scaling, rotation or pointer is involved.
* No permission exists: `has_permission()` and `request_permission()` are true.
  `exclude_own_windows` and `color_space` have no effect.
* Geometry follows the toolkit's Windows convention: Per-Monitor-DPI-Aware-V2, a monitor's
  physical rectangle divided by dpi / 96 is its rectangle in points; display ids are the `n` of
  `\\.\DISPLAYn`; window ids are window handles; window bounds are DWM's extended frame
  bounds.

Verification: compiled and clippy-clean for `x86_64-pc-windows-gnu` here, and the pure parts
(rotation, rectangle mapping, pointer blending, incremental resampling, border cropping,
coordinate mapping, id parsing) are unit-tested on every platform. The OS paths are exercised
only by the `#[ignore]`d live tests in `tests/windows.rs`, which the advisory `windows-live` CI
job runs on a throwaway runner (they draw a window of their own and capture it as a display,
region and window, and wait for the change signal after repainting it).

## Verification status

The first two versions were written without the Screen Recording permission. Since
2026-11-29 the permission is granted on the development machine (Apple M5 Pro, macOS 26.6, a
120 Hz built-in display and a 240 Hz external one), and every read-only live path has run.

Verified by tests that run without the permission (`cargo test -p cu-capture`):

* All routing, caching, freshness (including the quiet rule below), idle-stop, back-off,
  reconfiguration, window-stream, composite-region, on-demand and change-notification logic,
  against a fake platform.
* The stream callback, fed synthetic `CMSampleBuffer`s with ScreenCaptureKit's attachments:
  status handling, display-time mapping, dirty-rectangle decoding (both encodings), eager and
  on-demand publishing.
* Pixel-buffer handling against real `CVPixelBuffer`s, including IOSurface-backed ones: stride,
  channel swap, retention, and that a parked buffer's surface stays marked in use.
* `CGImage` → frame conversion and cursor compositing against synthetic images; reading the
  system cursor; display enumeration, including while every display is asleep (the active list
  is then empty and the online displays are reported); window bounds.
* Selectors and protocol conformance of the delegate class, configuration values, error mapping.
* The denied path end to end: every capture returns `PermissionDenied` without prompting.

Verified live (`cargo test -p cu-capture --release --test capture`, the `fresh_probe` example
and `cargo bench -p cu-capture --bench capture`):

* Streams start (content query 35–75 ms, start completion 100–150 ms after the call, first
  frame 5–8 ms after that), deliver frames and idle samples, and stop. Delivery latency (shown
  on screen → readable here) is 1–5 ms typically, up to ~20 ms under load; a 3024×1964 eager
  copy takes 1.3–2 ms.
* While the screen changes, samples (changed or idle) arrive one frame interval apart (17.4 ms
  p50, p90 19 ms, max 28 ms at the 60 fps cap). **On a static screen ScreenCaptureKit sends
  nothing at all**, not even idle samples. Fresh captures therefore no longer wait for an idle
  sample: see "Fresh captures" below.
* One-shots: about 50 ms for a display or a window from a warm process, 100–230 ms for the
  first one; window streams; on-demand frames and borrowed views (one copy per new frame, 0.7 µs
  per view); dirty rectangles in frame pixels; completion handlers from the main thread.

* While the screen is locked or the main display sleeps, ScreenCaptureKit lists **no displays
  at all**: streams cannot start and SCK one-shots fail with "offers no displays right now"
  (the CoreGraphics fallback may still answer). The live tests skip in that state.

Still not verified: composited regions on a real side-by-side layout (the second display here
sits above the main one), the CoreGraphics fallback and its cursor, the reconfiguration callback,
and covered or minimised windows.

### Fresh captures (`max_age_ms == 0`)

A fresh capture returns a frame that was current at the moment of the call. The stream answers
it with whichever comes first:

* a sample shown at or after the call (a changed frame, or an idle confirmation);
* **quiet**: the stream has delivered nothing newer by
  `max(call + display refresh, last sample + frame interval) + latency slack`. A change shown at
  or before the call would have been captured at the next refresh, no sooner than one frame
  interval after the previous sample, and would have arrived after the delivery latency. So
  the held frame is still current. The slack is twice the smoothed delivery latency, clamped
  to 3–25 ms. Window streams use the refresh of the display they are on. Samples reporting blank,
  suspended or stopped capture switch the rule off until the next good sample.

Only when neither happens within `fresh_wait` (100 ms) is a one-shot taken. `CaptureStats`
counts quiet answers in `quiet_confirmations`.

| Fresh capture, warm process, 100 ms between calls | before | after |
| --- | --- | --- |
| Display, static screen (benchmark C2) | 149 ms p50 (100 ms wait + one-shot) | 11–14 ms when quiet (one 120/240 Hz refresh + slack) |
| Display, changing screen | 16.5 ms p50 | 16–17.5 ms p50 (the next sample; the 60 fps cap sets this) |
| Region 400×300 (benchmark C4) | 149 ms p50 static | 11.7 ms p50 on a mostly static display, 17 ms on a changing one |
| Window, `window_streams: true` | 45 ms p50 (window streams never send idle samples) | 13.8 ms p50 |
| Window, one-shot (default) | 41–50 ms p50 | unchanged |
| Cold first fresh capture, main thread | 3.2 s in the benchmark run (85.7 % success) | 180–230 ms from `fresh_probe`, 290–450 ms through `cu-bench __once` under load (8 of 8) |

The cold path changed in two ways. A capture no longer blocks on the stream's start completion
(it waited up to the 3 s timeout); it waits at most `max(6 frame intervals, 100 ms)` for the
first frame, then takes a one-shot. A stream that has delivered nothing for four timeouts after
starting counts as a failed start and is retried after the usual back-off. The 3.2 s cold
captures and their one failure (`timed out after 3s: taking screenshot`) could not be
reproduced on this machine afterwards (15 cold runs before and after the change, 150–450 ms,
all successful, on a changing screen). A
ScreenCaptureKit call that hangs is now bounded at the capture by the first-frame wait for
streams, but still by `timeout` for one-shots.

To measure on your own screen:

```sh
cargo run --release -p cu-capture --example fresh_probe -- [iterations] [pause_ms] [display_id] [window_id]
```

## Validating the live paths

The ordered owner checklist for all five platform crates (permissions first, read-only checks,
then the input tests) is [`cu-apps/VALIDATION.md`](../cu-apps/VALIDATION.md); this section is its
capture step in detail.

Grant Screen Recording to the terminal (System Settings → Privacy & Security → Screen & System
Audio Recording), restart the terminal, then run from the repository root:

```sh
export CARGO_TARGET_DIR=target/cu-capture

# 1. Live tests. Without the permission they print "skipped"; with it they must all pass.
cargo test -p cu-capture --release --test capture -- --nocapture --test-threads=1

# 2. Benchmarks, including the live `capture/*` group.
cargo bench -p cu-capture --bench capture
```

Nothing here injects input, writes screenshots to disk or sends pixels anywhere. The menu bar
shows the screen-recording indicator while the tests run.

What to look for in the test output:

| Line | Expect | If not |
| --- | --- | --- |
| `stream start + first frame` | 100 – 500 ms | > 1 s means no first frame arrived; captures then come from one-shots until the screen changes |
| `cached capture: … per call` | well under 1 µs (asserted < 1 ms) | — |
| `fresh capture: worst …` | 1 – 2 frame intervals, i.e. ≤ ~35 ms at 60 fps (asserted < 250 ms, and `fresh_fallbacks == 0`) | a failing `fresh_fallbacks` assertion means idle samples do not arrive as assumed |
| `samples in 1 s at 60 fps max: N idle, M changed` | N + M ≈ 60 on a still screen, mostly idle | N = 0 confirms the above; open an issue with the macOS version |
| `one-shot display capture` | 20 – 100 ms | — |
| `on-demand: X frames received, Y copied` | Y ≤ 2 however large X is | Y ≈ X means frames are being copied without being read |
| `borrowed view: … per call` | a few µs (an IOSurface lock/unlock), no copy | — |
| `change #…: N dirty rects` | appears when the screen changes during the 2 s window; rectangles lie inside the display | "no dirty rects" means the attachment is absent on this macOS version |
| `streamed window capture: … per call` | well under 1 ms, `one_shot_captures <= 1` | the assertion failing means the window stream never delivered |
| `live_composited_region` | runs only with a second display beside the main one | — |

`last_frame_latency` in the printed stats is the time from the window server showing a frame to
it being readable here: expect a few milliseconds to one frame interval. `last_copy_time` is the
per-frame copy: expect roughly 0.5 – 1.5 ms for a 3024×1964 display in eager mode and well under
10 µs in on-demand mode.

Benchmarks that need no permission, medians on an Apple-silicon laptop under heavy load (so
upper bounds rather than best cases):

| Benchmark | Median |
| --- | --- |
| `slot/latest` (a cached capture, routed) | 19 ns |
| `slot/publish_3024x1964` (eager copy per changed frame) | 0.51 ms |
| `slot/publish_lazy` (on-demand hand-off per changed frame) | 0.14 µs |
| `slot/lazy_first_read_3024x1964` (first capture of an on-demand frame) | 0.62 ms |
| `slot/lazy_repeat_read` / `slot/lazy_view` | 14 ns / 38 ns |
| `pixels/crop_800x600` | 0.11 ms |
| `pixels/composite_800x600_two_displays` | 0.30 ms |
| `changes/signal_count` / `changes/subscribe_unsubscribe` | 7 ns / 0.36 µs |
| `capture/displays` | 68 µs |
| `capture/denied` | 52 ns |

With the permission, `capture/cached` and `capture/cached_while_watched` should match
`slot/latest` plus a few tens of nanoseconds of routing, `capture/on_demand_view` should be a
few microseconds, `capture/fresh` about one frame interval and `capture/one_shot` tens of
milliseconds. Measured with the permission (load average 6–9): `capture/cached` 36 ns,
`capture/on_demand_view` 0.67 µs, `capture/fresh` 18.5 ms on a changing screen,
`capture/one_shot` 58 ms, `capture/displays` 79 µs.

## Known gaps

* Window streams do not follow a window that changes size or moves to a display with another
  pixel density without a restart: the next capture starts a stream of the new size. A stream
  of the old pixel size lingers until it idles out.
* `FrameChange::bounds` of a window stream is where the window was when its stream started.
  Captured frames carry the current bounds.
* A capturer running two streams of the same display (say native and `max_dimension`) reports
  each stream's frames as separate changes.
* Display reconfiguration is noticed immediately only in processes whose main thread runs a run
  loop; elsewhere within a second, by polling.
* No HDR, no audio, no capture of a display's sub-rectangle by the system (`sourceRect`):
  regions are cropped in software from the full frame.
