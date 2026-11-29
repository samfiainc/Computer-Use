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

## Measured so far

All in-process (this process asking AppKit about its own UI: no IPC, so this is AppKit's cost
plus this crate's), release build, Apple Silicon, macOS 26.6. Cross-process numbers need the
Accessibility permission and have not been taken yet — see the next section.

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

The first pass measured its 1 507-element fixture window at 113 ms (65 µs per element). That
window could not be measured again for this pass: the screen locked during development, and
AppKit exposes no windows of a process while it is (it then reports the application element
as its own child — which is how the cycle guard got a real test). Menus stay readable, so
everything above that says "menu" is the real `AXUIElement` path against real AppKit elements.
Run `cargo test --release -p cu-ax --test inprocess -- --nocapture` and
`cargo bench -p cu-ax --bench snapshot -- inprocess` with the screen unlocked to get the
window numbers (two-phase reads on the 460 scrolled labels, the 100 000-row table, sheet and
popover); both print a `SKIPPED` line instead of numbers when they cannot.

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
