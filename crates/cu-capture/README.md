# cu-capture

Low-latency macOS screen capture for the computer-use toolkit. `ScreenCapturer` implements
`cu_core::ScreenCapture` on top of persistent ScreenCaptureKit streams, so a screenshot is "take
the frame the stream already holds" rather than "ask the window server for one".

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
| Display, `max_age_ms == 0` | running stream, after it confirms the screen as of the call | up to ~2 frame intervals |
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
does (it used to be stopped and retried).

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

## Verification status

This crate was written and reviewed on a machine whose terminal does **not** have the Screen
Recording permission, so no ScreenCaptureKit stream or screenshot has ever run.

Verified by tests that run without the permission (`cargo test -p cu-capture`):

* All routing, caching, freshness, idle-stop, back-off, reconfiguration, window-stream,
  composite-region, on-demand and change-notification logic, against a fake platform.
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

Not verified (needs the permission — see below):

* That streams start, deliver frames and stop; frame timing and latency.
* That an unchanged screen produces "idle" samples at the frame interval. If it does not, fresh
  captures still return correct frames, via one-shots, after a shortened wait.
* That a stream delivers a first frame on a still screen. If it does not, the stream is kept and
  one-shots serve captures until it speaks.
* That completion handlers arrive off the main queue. If they do not, waits on the main thread
  service the run loop instead of deadlocking.
* The units of dirty rectangles on scaled streams. Rectangles that do not fit the frame are
  reported as "unknown" rather than converted on a guess.
* On-demand mode against real capture surfaces; window streams (especially of covered or
  minimised windows); composited regions on real multi-display setups; the CoreGraphics
  fallback and its cursor; the reconfiguration callback (needs a main run loop and a display
  change).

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
milliseconds.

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
