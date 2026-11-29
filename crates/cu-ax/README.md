# cu-ax

macOS accessibility for the computer-use toolkit: tree snapshots, element reads and element
actions straight over the `AXUIElement` C API. `AxBackend` implements `cu_core::Accessibility`.

Reading one element is a synchronous round trip to the target application, and almost all of
a snapshot's time is the application computing its answers. So the crate is built around two
ideas: **ask for less** and **don't ask again**.

## What it does

| | |
|---|---|
| One request per element | All attributes of an element in one `AXUIElementCopyMultipleAttributeValues`. |
| `AXFrame` instead of position + size | Geometry is half of what an element costs AppKit to describe; `AXFrame` halves that. Elements (or whole applications) without it are asked the old way, automatically. |
| Culling without reading | With `visible_only`: closed menus, minimised windows, rows a table does not list as visible, anything outside its window / scroll area / every display. Sheets, popovers, drawers and open menus are *not* clipped by the window they hang off. |
| Two-phase reads | Structure (role, frame, children) first, details only for elements that survive culling. `Phases::Auto` switches to it inside scrolling containers once most of what it finds there is culled. |
| Role-tailored attribute sets (opt-in) | `AttributeProfile::Tailored`: static text is not asked for a title or focus state, containers not for a value. |
| Huge lists | Children of scroll areas are listed with a ranged read; a list longer than 512 is read through `AXVisibleRows` / `AXVisibleChildren` (never `AXRows`), or capped at `max_children` with `truncated` set. |
| Prioritised limits | With a time or node limit, the focused window is read first, then outwards from the focused element. |
| Adaptive threads | Per-thread queues with batching; the thread count follows the measured fetch latency. |
| Remembered action names | Action names are a round trip of their own; a snapshot reuses those read for the same element within `action_max_age` (10 s). |
| Patched cache (opt-in) | `cache_max_age`: an `AXObserver` logs which element each notification is about; the next snapshot re-reads only those subtrees. |
| Diffs | `tree_delta` returns the snapshot plus a `TreeDiff` against the previous one. |
| Change hook | `watch` / `on_change`: a waitable subscription or a callback per application, with `wait_quiet` for settling. No dependency on other crates. |
| Robustness | Cycle detection (AppKit really does list an application as its own child), a per-application circuit breaker for hung apps, deadlines everywhere. |
| Ids | `pid.slot.generation@rolehash/child/indices`: a registry handle for speed, a path that survives the registry forgetting the element. `element_pid` is free; `element_at` / `focused_element` return path-capable ids when the element was seen in a snapshot or can be located within `path_budget`. |

Everything is in the rustdoc (`cargo doc -p cu-ax --open`); `AxConfig` documents every knob.

## Permissions and safety

Reading another application needs the Accessibility permission. Without it every call returns
`Error::PermissionDenied`; nothing in this crate ever prompts. A process can always read
*itself*, which is how the in-process tests work.

Reads are read-only. The calls that write to an application are `perform_action`, `set_value`,
`focus` and `enable_enhanced_ui`; tests that use them against other applications are
`#[ignore]`d and additionally require `CU_LIVE_TESTS=1`.

## Measured on real applications

Cross-process, read-only, release build, Mac17,9 (Apple Silicon), macOS 26.6, Accessibility
granted, 2026-11-29. Other agents were compiling throughout (load average 6–10, at times 28), so
every comparison below is **interleaved** (configurations alternate round by round) and reports
the **median** of 5–7 rounds after a warm-up. Applications were the ones the user had open,
idle in the background; nothing was clicked, focused or written.

| Application, snapshot | Elements | Time |
|---|---|---|
| Finder, visible only, first snapshot | 382 | 27–33 ms (4 threads) |
| Finder, visible only, repeat (actions remembered) | 382 | 21 ms |
| Finder, visible only, repeat with `cache_max_age` | 382 | 9–20 µs (`Cached`) |
| Finder, everything | 818–826 | 130–570 ms (unstable: see the observer-cache note below) |
| Dia (Chromium), visible only, first / repeat | 1 881 | 146 / 90 ms |
| Discord (Electron, tree already enabled), visible only, first / repeat | 1 883 | 124 / 99 ms |
| System Settings, visible only | 141 | 40 ms |
| Messages, visible only | 103 | 420 ms (≈ 4 ms per element: Messages is slow to answer) |
| Any of the above, repeat with `cache_max_age` and an idle app | – | 10–55 µs (`Cached`) |
| `focused_element`, after the first call | – | p50 90–190 µs |
| `focused_element`, first call in a process | – | 25–40 ms (opens the window-server connection, once) |

**What one read costs.** Finder answers one batched read in 87 µs on one thread; a single
attribute costs 11–30 µs, almost all of it the round trip, and the whole batch 39–65 µs, so
batching is what makes a read cheap. `AXFrame` beats `AXPosition` + `AXSize` clearly per element
(an `AXButton`'s structure read: 35 vs 94 µs) but only by ~6 % over a whole Finder walk. No
attribute dominates in Finder; tailored attribute sets save ~8 %, under the 10 % bar for a
default.

**Threads.** An application answers on its main thread, one request at a time, so threads only
overlap this side's share of each round trip — which is still worth a lot. Interleaved medians,
visible only:

| Threads | 1 | 2 | 3 | 4 | 8 | adaptive (default) |
|---|---|---|---|---|---|---|
| Finder, 382 elements | 45.5 | 34.5 | 33.8 | 31.6 | 33.0 | 30.7 ms |
| Dia, 448 elements | 84.1 | 68.0 | 66.0 | 66.2 | 66.7 | 67.1 ms |
| Discord, 1 881 elements | 243 | 158 | 148 | 150 | 136 | 140 ms |

The second thread is the win (20–35 %); past three there is nothing left, so the adaptive cap of
four stays. The per-read time measured with several threads includes the wait behind the other
threads' requests (Finder: 87 µs on one thread, 330–400 µs on four), which is why the adaptive
choice always lands on 3–4 for real applications — harmless, since 2–8 are within noise.

**Action names** are a separate round trip per element, and the most expensive part of a
snapshot that nobody had measured. Interleaved medians, adaptive threads:

| | all | interactive roles | none |
|---|---|---|---|
| Finder, everything | 327 | 202 | 164 ms |
| Dia, 448 elements visible | 59.8 | 57.9 | 20.3 ms |
| Discord, 1 878 elements visible | 133 | 106 | 101 ms |

`ActionMode::Interactive` is *not* a safe default: it drops `AXPress` from 351 clickable
`AXGroup`s in Discord, `AXOpen` from Finder's icon cells and Messages' per-message actions
(Reply, Tapback, …). Instead, action names are now remembered per element for
`AxConfig::action_max_age` (default 10 s): across ~30 000 re-reads of Finder, Dia, Discord,
Messages and System Settings no live element's action list ever changed. A repeat snapshot then
costs what one without actions costs (Dia 146 → 90 ms, Discord 124 → 99 ms, Finder visible
27.7 → 21.4 ms, Finder everything 391 → 240 ms), while single-element reads always ask.

**The observer cache** (`cache_max_age`) serves an unchanged application in 10–55 µs. One
exception: walking *everything* in Finder (closed menus included) makes Finder rebuild menu items
as they are read, and it posts 13–17 notifications per walk (`AXUIElementDestroyed` for menu items
the snapshot never held, `AXValueChanged` on images), so that snapshot is walked again every time
and its element count alternates 818 / 826. Its time also drifted from 130 ms to 380–570 ms over
the session while visible-only snapshots of the same Finder stayed at 21–33 ms; Finder was idle
(under 1 % CPU) between runs, so this is Finder's cost of rebuilding menus as they are read, not
something left behind, but why it grew is not explained. Visible-only snapshots do not touch closed menus and
cache normally. Control Center (the menu-bar clock and status items, 11 elements) polled every
200 ms for 70 s: 319 `Cached`, 8 `Patched`, 3 `Walked` (two at the 30 s age bound, one after an
element it never held was destroyed). Its patches re-read one subtree of 9 elements — a title
change that alters a button's width moves its frame, so everything below is re-read — and took
17–82 ms against 12–29 ms for a full walk: the application answers slowly while it is busy
posting the change. So the patch path saves reads, but on a tiny tree not time. Idle Dia,
Discord, Spotify and Messages posted nothing; whether Chromium posts
everything it should while in use was not measured (that needs interaction).

**Elements under two parents.** Finder lists each sidebar section's header text and "Show All"
button both inside the section's row and directly under the outline: 12 of 818 elements appear
twice, as two ids (two paths) sharing one registry handle. Patching refreshes every copy.

**Windows of other applications.** `_AXUIElementGetWindow` resolves them (Finder, Dia, Discord,
Spotify, System Settings, Messages: 45 µs–1.3 ms per call), so `TreeTarget::Window` resolves in
1–8 ms without the geometry fallback.

**The system-wide element needs a window-server connection.** Until the process has one, it
answers `AXFocusedUIElement` and `AXFocusedApplication` with `kAXErrorCannotComplete` in under a
microsecond, without asking anyone — every time. Hit-testing and any CoreGraphics window-list call
open the connection; `focused_element` now does so itself on that error and asks again.
Over 15 minutes of normal use (33 518 calls, connection open) the remaining failures were all
legitimate: 166 "no focused element" where the focused application itself reports none
(`kAXErrorNoValue`), 4 where focus was moving between applications, 1 timeout from an application
busy on its main thread.

**Ids for elements that cannot be placed.** `element_at` / `focused_element` climb `AXParent` to
give the id a path. Some elements are not among their parent's children (T3 Code's Electron text
area), so the climb fails — and used to fail again, for ~2.2 ms, on every call (p50 2.37 ms). A
failed climb is now remembered for 5 s: p50 137 µs.

## Measured in-process

In-process (this process asking AppKit about its own UI: no IPC, so this is AppKit's cost
plus this crate's), release build, Apple Silicon, macOS 26.6.

| | before | after |
|---|---|---|
| Walker overhead, 9 331 elements, free source, 1 thread | 5.1 ms | 3.2 ms |
| Same, 4 threads forced | 7.9 ms | 3.4 ms |
| Walker, 259 elements at 20 µs each: 1 / 2 (adaptive) / 4 threads | – | 5.4 / 2.8 / 1.7 ms |
| AppKit menu tree, 37 elements, everything | 4.4 ms (position + size) | 2.2 ms (`AXFrame`) |
| AppKit menu tree, 108 elements, everything | 6.7 ms (position + size) | 4.5 ms (`AXFrame`) |
| One `AXMenuItem`: position + size vs `AXFrame` | 26 µs | 12 µs |
| One `AXMenuItem`: all attributes / structure only / details only | 49 µs | 32 µs / 20 µs |
| Snapshot of 108 elements, nothing changed (cache on) | 4.8 ms (walk) | 0.5 µs |
| Same, after one menu of 28 items changed | 4.8 ms (walk) | 1.4 ms (28 reads) |
| Same, after one element's title changed | 4.8 ms (walk) | 0.1–0.2 ms (1 read) |
| Diff for one renamed item | 108 elements | 1 element |

The 1 507-element fixture window: 57–66 ms full snapshot (38 µs per element). AppKit exposes no
windows of a process while the screen is locked (it then reports the application element as its
own child — which is how the cycle guard got a real test); menus stay readable. Run
`cargo test --release -p cu-ax --test inprocess -- --nocapture` and
`cargo bench -p cu-ax --bench snapshot -- inprocess` with the screen unlocked to get the window
numbers (two-phase reads on the 460 scrolled labels, the 100 000-row table, sheet and popover);
both print a `SKIPPED` line instead of numbers when they cannot.

### A HIServices hazard worth knowing

`AXObserverAddNotification` takes a `refcon` pointer for the callback. On macOS 26.6, when the
observed application has accessibility content served by helper processes (system menu items
are enough), HIServices re-registers the notifications for them on a private queue and passes
the **refcon where the notification name belongs**. With a refcon pointing at ordinary memory
the observing process segfaults a moment after registering (about one run in ten here); with a
`CFNumber` it dies with `-[__NSCFNumber length]: unrecognized selector`. This crate therefore
always passes a null refcon and finds its state by the observer's address; 300 consecutive
runs since have been clean.

## Measuring real applications

These commands are also part of the ordered owner checklist for all five platform crates,
[`cu-apps/VALIDATION.md`](../cu-apps/VALIDATION.md), which says what to run before and after them.

Once the terminal you use has the Accessibility permission (System Settings > Privacy &
Security > Accessibility), these give the cross-process numbers. All of them only read.

```sh
# 0. Sanity: the read-only live tests (they skip, not fail, without the permission).
cargo test --release -p cu-ax --test live -- --nocapture

# 1. Finder: every strategy side by side, attribute costs, and a 20 ms deadline.
cargo run --release -p cu-ax --example ax_probe -- --app Finder --compare --attributes --deadline 20

# 2. The frontmost application. Started from a terminal that is the terminal itself, so give
#    yourself three seconds to click the application you mean:
sleep 3; cargo run --release -p cu-ax --example ax_probe -- --frontmost --compare --attributes

# 3. A browser with a long page open (Safari shown; for Chrome use --app "Google Chrome").
#    While it watches, scroll the page, type in a field, open a menu, move the window.
cargo run --release -p cu-ax --example ax_probe -- --app Safari --compare --attributes --deadline 30 --watch 20

# 4. An Electron application (Slack shown; use `pgrep -lf <App>.app/Contents/MacOS` to find
#    the main process and pass `--pid <pid>` if the process name is not the app's name).
cargo run --release -p cu-ax --example ax_probe -- --app Slack --compare --attributes --watch 20

# 5. Criterion numbers for the frontmost application and Finder.
cargo bench -p cu-ax --bench snapshot -- live
```

`ax_probe` prints, per configuration: wall time (best of `--iterations`, default 5), elements,
reads, how many reads were structure-only, how many elements were culled, the mean time of one
read *inside the application*, and the threads used.

### What to look for

- **`us/read in the app`** in the default rows. This is the number everything else scales
  with; in-process AppKit is 30–70 µs. It decides whether the thread heuristic
  (`walk::threads_for_latency`: 1 thread under 8 µs, 2 under 30, 3 under 100, else 4) is right.
- **Threads.** If "4 thread(s), fixed" is not clearly faster than 1, the application serialises
  everything and the adaptive default should stay low; if 8 beats 4, raise the cap. The
  "adaptive" row should match the best fixed row within noise.
- **Geometry.** "AXFrame" should beat "AXPosition + AXSize" by 20–40 %. If the element counts
  or frames differ between the two rows (the live test `reading_strategies_agree_on_a_real_tree`
  checks this for Finder), that application's `AXFrame` is not trustworthy: set
  `AxConfig::frame_attribute = false` and report it. If reads roughly double in the AXFrame
  row, the application lacks `AXFrame` on many elements and each one costs a fallback request.
- **Phases.** On a long scrolled page, "auto" should show many structure-only reads and beat
  "single pass"; on a screen where everything is visible it should show none and tie. If
  "always two-phase" wins where "auto" shows no structure-only reads, the trigger
  (more than half of the elements inside scroll areas culled, after 16 samples) is too timid.
- **Attribute sets.** "tailored" against "full": worth making the default only if it saves
  more than ~10 % *and* the `--attributes` table shows the dropped attributes as `(-)` for
  text and containers in that application.
- **`--attributes`.** Any attribute far above the rest for a role (hundreds of µs) is where
  that application spends its time; `AXChildren` on tables and web areas is the usual one.
- **Lists.** Lines like `AXTable …: reports 48211 children, snapshot holds 37` show the large-
  list path working. A snapshot that holds thousands of rows with `visible_only` means the
  application reports no visible subset; `TRUNCATED` on "everything" means `max_children` cut it.
- **Ids with a path** should be all or nearly all; elements reached through visible rows of a
  large table are the expected exception.
- **`--deadline`.** "prioritised" should contain the focused element and "breadth-first" often
  should not, with similar element counts.
- **`--watch`.** Which notifications the application actually posts while you use it; then
  `next snapshot: Patched … N reads` should be a small fraction of a full walk, and the line
  `equal to a fresh walk taken right after` must say `true` if you had stopped interacting.
  `false` on an idle application is a cache bug: note the notification list. `Walked` instead
  of `Patched` means a notification could not be bounded (an element destroyed that the
  snapshot never held, application activation, more than 48 dirty elements).
- **Electron.** A tree of a few dozen elements means the application has not built its
  accessibility tree; it does so only once an assistive client sets `AXManualAccessibility`,
  which is a write (`AxBackend::enable_enhanced_ui`) and deliberately not part of these commands.
- **Hangs.** Probing an application that is beach-balling should return after one messaging
  timeout (1 s) with a partial tree, and the next call should fail immediately with
  "stopped answering" until the circuit's cool-down passes.

## Tests

```sh
cargo test -p cu-ax                      # unit tests, in-process AppKit fixture, read-only live tests
cargo clippy -p cu-ax --all-targets -- -D warnings
cargo check -p cu-ax --target x86_64-pc-windows-gnu   # any non-macOS target: the stub build
```

- Unit tests cover the walker (limits, culling, two-phase, priorities, cycles, thread
  adaptation, termination under many threads), patching (random edits: the patched tree must
  equal a fresh walk), diffs (random edits: applying the diff must reproduce the new tree), the
  breaker, the change hub, ids, the registry and attribute decoding.
- `tests/inprocess.rs` drives the real AX code path against windows this process owns: a
  1 500-label window, then one with a 100 000-row table, nested scroll views, a menu, a sheet
  and a popover. The windows are transparent, never key, and the process never activates.
- `tests/live.rs` reads Finder, the Dock and the frontmost application when permitted.
