# Cross-crate seams in the platform-independent crates

`cu-image`, `cu-query`, `cu-observe`, `cu-safety`, `cu-record`, `cu-daemon` and `cu-wait` were
written in parallel by authors who could not see each other's code, so several of them grew
their own version of the same thing. This file lists each duplicate: where the copies live,
how they differ, and what to do about it. Each one gets one of three recommendations:

* **keep separate**: the copies serve different contracts and sharing them would cost more
  than the duplication does;
* **converge**: one crate should use the other's copy, behind an optional feature where that
  adds a dependency;
* **cu-core**: the shared piece belongs in `cu-core`, which none of these crates may edit.

Where two copies gave **different answers on the same input**, that was a bug in one of them.
A differential test now feeds both the same input; the bugs are listed at the end of each
section and in the [summary](#bugs-found-by-the-differential-tests).

## Frame comparison: "did it change, and where?"

| Copy | Where | What it answers | Notes |
|---|---|---|---|
| `cu_image::diff::{diff, frames_equal, content_hash}` | `cu-image/src/diff.rs` | changed tiles merged into ≤ `max_rects` pixel rectangles; exact equality; 64-bit content hash | parallel; optional per-channel tolerance; errors on size/format mismatch |
| `cu_image::SettleDetector` | `cu-image/src/diff.rs` | "settled" after N calm frames | frame-count based, no clock |
| `SampledDiffer` / `ImageDiffer` | `cu-wait/src/diff.rs` | changed cells as rectangles in points, inside an optional region, minus masks | `SampledDiffer` compares every `row_step`-th row (4 by default; `exact()` = 1); masks are per pixel span |
| `SettleTracker` | `cu-wait/src/tracker.rs` | settled / still changing / no reaction, with noise (caret, clock, spinner) classification | clock-driven |
| `changed_tiles` | `cu-record/src/delta.rs` (private) | dirty 64-px tiles for delta frames | exact; storage only |
| `ContentHash::of_frame` | `cu-record/src/hash.rs` | 128-bit XXH3 of pixels + size + format | frame deduplication in trajectories |
| `frame_difference`, `region_difference` | `cu-record/src/replayer.rs`, `check.rs` | mean absolute RGB difference on a ≤128×128 sample grid | resolution-independent; for verification, not change detection |
| `fingerprint` | `cu-daemon/src/server/session.rs` (private) | 64-bit multiply-rotate hash of the rows | `act_and_observe`'s `frame_changed` / `frame_stable`; ignores the pixel format |
| frame events | `cu-daemon/src/server/watch.rs` | a new `(sequence, captured_at)`, not new pixels | the `frames` topic fires on every new capture, even an identical one |

**Agreement tested** (`cu-wait/tests/cross_diff.rs`): on 300 random frame pairs (odd sizes,
row padding with junk in it, both pixel formats, scale 1 / 1.5 / 2) `SampledDiffer::exact`,
`ImageDiffer`, `cu_image::diff`, `frames_equal`, `content_hash` and `ContentHash::of_frame`
agree on whether anything changed, every changed pixel lies inside the rectangles each differ
reports, and a format-only change counts as a change everywhere. With a region scope, neither
differ reports anything outside the region (within the one pixel of outward snapping both
share).

**Recommendation: keep separate, with one exception.** The contracts differ on purpose:
cu-image is a general image library (pixel rectangles, tolerance, errors on mismatch),
cu-wait needs points, regions, masks and a sampled fast path on the settle hot loop, cu-record
needs a collision-proof dedup key and fixed tiles that are part of its file format, and the
replayer needs a resolution-independent score. Two things are worth knowing:

* `SampledDiffer`'s default `row_step` of 4 can miss a change shorter than 4 pixel rows (a
  2-px focus ring). So `act_and_settle` can report `NoChange` where the daemon's
  `act_and_observe { until: frame_changed }`, which hashes every row, reports a change. The
  behaviour is documented in `SampledDiffer`, but callers that judge reactions should use
  `SampledDiffer::exact()` or `ImageDiffer`.
* **converge**: the daemon's `fingerprint` should be `cu_image::diff::content_hash` (or
  `frames_equal` against the baseline frame, which the server already holds) behind an
  optional `image` feature. Today it is a third hash with no tests of its own and it ignores
  the pixel format. The daemon's `frames` topic documentation should also say that it fires
  on new captures, not on changed pixels.

**Bug fixed:** `ImageDiffer` ignored the region while comparing and only clipped the merged
tile rectangles to it afterwards. A change *outside* the region that shared a 32-px tile with
it was therefore reported as a change *inside* it, so `wait_for` a region change and settle-in-region
fired on unrelated pixels. It now crops both frames to the region's pixels (rounded outward,
exactly as `SampledDiffer` does) before diffing (`595d95e`).

## Points to pixels

`Frame::point_to_pixel` followed by rounding is re-implemented in `cu_image::PixelRect::from_points`,
cu-wait's `to_pixels`, `cu_safety::redact::pixel_span`, `cu_record::redact::paint`,
`cu_record::check::region_difference`, `cu_image::Canvas::rect_px` and `cu_observe::marks`.
The finite cases agree (floor/ceil outward, some with a 1e-6 edge tolerance). Non-finite
rectangles split them: `cu_core::Rect::intersection` uses `f64::max`/`min`, which ignore NaN,
so a NaN edge means "unbounded on that side". cu-safety and cu-image follow that, while
cu-wait's `to_pixels` and (until now) cu-record treat the rectangle as empty.

**Recommendation: cu-core.** `Frame::pixel_rect(&Rect) -> Option<(x0, y0, x1, y1)>`, with the
NaN rule decided once, would remove seven copies. Until then, anything that *hides* pixels
must fail closed.

**Bugs fixed** (`cu-record/tests/cross_redaction.rs` compares cu-safety's
`apply_redactions` with cu-record's `paint` pixel for pixel over hostile rectangles):

* `cu_record::redact::paint` skipped rectangles with NaN or infinite-and-undefined edges, so a
  frame the recorder was told to redact was stored with those pixels intact, while cu-safety
  blacked out the same rectangle. It now clips through `Rect::intersection` exactly as
  cu-safety does (`c565247`).
* `Redactor::text_regions` dropped OCR text with `Rect::intersects`, which is false for NaN, so
  text under a NaN redaction survived even though its pixels were painted. Fixed in `be60a2b`.

## Image codecs and base64

| Format | cu-image | cu-record |
|---|---|---|
| QOI | `encode/qoi.rs`: multi-strip (parallel), canonical RGBA order, optional alpha | `codec/qoi.rs`: single pass, bytes in *captured* order (BGRA stays BGRA), always 4 channels |
| PNG | `encode/png.rs` + `turbo.rs`: filtered, zlib-rs deflate, parallel | `codec/png.rs` (`encode_png_rgba`): unfiltered, one fixed-Huffman block, own CRC-32 and Adler-32 |
| base64 | `base64.rs`: SIMD (`base64-simd`), parallel above 192 KiB, data URLs | `report.rs` (private): 15-line scalar encoder for HTML reports |
| decode | PNG / JPEG / QOI / WebP with a pixel budget | QOI and raw only (others through `ImageEncoder` with `image-codecs`) |

**Agreement tested** (`cu-record/tests/cross_codecs.rs`, `report.rs::base64_agrees_with_cu_image`):
built-in QOI output decodes to the same bytes in cu-image and in the reference `qoi` crate.
cu-image's QOI, single-strip and multi-strip, decodes to the same pixels in the built-in
decoder. `encode_png_rgba` output decodes in cu-image, including rows wider than deflate's
32 KiB window. With `image-codecs`, every registered codec round-trips through `decode_as`.
Zero-area frames either round-trip or are refused by every codec, and the two base64 encoders
agree on every length around the padding and SIMD-block boundaries. No disagreements were
found.

**Recommendation: keep separate.** cu-record's codecs keep its default build free of image
dependencies, and its QOI byte order is part of the on-disk format (the `image-codecs` QOI
is registered under a different codec name for that reason). The report PNG and base64
encoders are small and cold. If cu-record ever depends on cu-image unconditionally, the PNG
writer and base64 encoder should go first.

## Content hashing (non-frame)

cu-record uses XXH3-128 (`ContentHash`, file names) and XXH3-64 with a per-recording salt
(redacted typed text). cu-safety's audit log uses a per-process `RandomState` (SipHash) for its
typed-text digests. cu-observe has an FxHash `Hasher` for its maps, cu-wait an FNV-1a
fingerprint of window lists in `PollingSource`, and cu-image a custom 64-bit multiply hash
(`content_hash`).

**Recommendation: keep separate.** These hashes serve different purposes: persistent names,
salted replay matching, unlinkable audit digests, and in-process hash maps. Nothing compares
them across crates. Audit digests are deliberately not comparable across runs, and a reader
of both a trajectory and an audit log cannot correlate typed text. That is a privacy feature,
so it should be documented and kept.

## Matching an element across snapshots

| Copy | Where | Inputs | Strategy |
|---|---|---|---|
| `match_marks` / `stabilize` | `cu-observe/src/diff.rs` | marks (interactive elements) | id → identifier → kind + label + nearby → kind + same frame → unique kind + label |
| `Locator` | `cu-query/src/locator.rs` | element trees | weighted score over generated selector, identifier, role, label, path, frame, ancestry; returns confidence and runner-up |
| `ElementDescriptor` | `cu-record/src/replayer.rs` | element trees | additive score: identifier ±, title / description / subrole / value, frame distance, ancestry; threshold 3.0 / 3.5 |
| `find_with_path` / `hit_with_path` | `cu-record/src/replayer.rs` | element trees | exact id / hit test |

**Agreement tested** (`cu-record/tests/cross_matching.rs`): when everything moves, a sibling is
inserted in front, or a label changes under a stable identifier, `Locator` and
`ElementDescriptor` both re-find every element that has a label or identifier. When the
element is removed, neither may confidently pick a neighbour.

**Bug fixed:** `ElementDescriptor::score` only compared like fields (title with title,
description with description). A text field recorded with the title "Name" therefore
re-resolved to the neighbouring field described as "Email", and the replayer would have typed
the name into the email field. A label carried in a different field now counts as a
conflict, as `Locator` already counts it (`84e3e99`).

**Recommendation: converge** the replayer's re-resolution onto `cu_query::Locator` behind an
optional `query` feature of cu-record. It is the more careful of the two: it gives a
confidence and a runner-up, which lets a replay stop and ask. Keep cu-observe's matcher, which
works on marks, must be allocation-light per turn, and has to keep numbers stable rather
than find one element. Note that `ElementDescriptor::find_in` is documented as returning "the
best-matching element with a usable id" but does not filter on ids, so re-resolution gives up
when the best candidate has no id even though a slightly lower one has one.

## Text matching and case folding

| Copy | Where | "ignoring case" means |
|---|---|---|
| cu-query `~=`, `i` flag, `:text`, index tokens | `cu-query/src/text.rs` | ASCII folding for ASCII; otherwise Unicode lowercase per character |
| cu-wait `TextMatch::ContainsIgnoreCase` | `cu-wait/src/wait.rs` | `str::to_lowercase` on both sides |
| cu-safety globs | `cu-safety/src/glob.rs` | first char of the Unicode lowercase, per character |
| cu-observe `fuzzy::normalize` | `cu-observe/src/fuzzy.rs` | alphanumerics lowercased, everything else a separator (OCR tolerance) |
| cu-query normalisation (the `n` flag: `[title="…" n]`, `:text("…" n)`) | `cu-query/src/text.rs` | whitespace, quotes, dashes and Latin diacritics folded; lowercased too when the comparison ignores case |
| cu-record assertion matchers | `cu-record/src/check.rs` | none: `~=` there is **case-sensitive** contains |

**Agreement tested** (`cu-wait/tests/cross_text.rs`): cu-wait's `TextMatch::{Exact, Contains,
ContainsIgnoreCase}` and cu-query's `=`, `*=`, `~=` and `*= … i`, both through the tree walk
and through the index, agree over ASCII, Latin, Greek (with final sigma), German ß, the KELVIN
SIGN, dotted capital I and titlecase digraphs.

**Bugs fixed:**

* cu-query lowercased the selector's text with `str::to_lowercase`, which turns a word-final
  `Σ` into `ς`, and the element's text per character (`Σ` → `σ`). So `[title~="ΟΔΟΣ"]` did not
  match the title "ΟΔΟΣ". Both sides now fold per character, with `ς` folded to `σ`. Also, an
  ASCII key took the ASCII-folding fast path even when the text contained the two non-ASCII
  characters whose lowercase is ASCII (KELVIN SIGN → `k`, `İ` → `i̇`), so `[title~="kelvin"]`
  missed "Kelvin" written with U+212A (`f8b7d9d`).
* cu-wait's `str::to_lowercase` lowercased a needle ending in `Σ` to `ς`, so "ΔΟΣ" was not found
  in "ΟΔΟΣΑ". It now folds exactly like cu-query (`2fec165`).
* cu-safety's glob folding left `ς` alone, so a window title spelled "τραπεζα οδος" slipped past
  a deny pattern written "ΤΡΑΠΕΖΑ ΟΔΟΣ" (`b6b9833`).

**Recommendation: cu-core**, as `cu_core::text::fold_lower(char)`, a single per-character
case fold that all three use; each crate now carries a three-line copy with the same rule.
cu-observe's OCR normalisation and cu-query's diacritic normalisation are different operations
and stay separate. cu-record's matcher syntax is a stored format and cannot change; its module
docs now say how it differs from cu-query (`3f67843`).

## Role vocabularies

cu-observe folds `(role, subrole)` into a `Kind` with a short display name (`role.rs`), while
cu-query canonicalises role names with aliases and matches the role attribute (`roles.rs`).
The cu-observe names an agent sees in an observation (`[19] searchfield "Search"`) are natural
to copy into a selector, and for 14 of the 42 kind names the selector of the same name selects
different elements. `searchfield`, `switch`, `tab` and `dialog` come from subroles to cu-observe
but from roles to cu-query. `button`, `textfield`, `window`, `list`, `table`, `outline` and
`group` are wider in cu-observe (menu buttons, secure fields, drawers, radio groups, grids,
browsers, layout areas). `stepper` maps to different roles in each. The exact list is pinned by
`cu-observe/tests/cross_roles.rs`.

**Recommendation: cu-core.** A shared role vocabulary (a `Role` enum or table that both crates
read) is the real fix. Short of that, cu-query could accept the subrole-derived names
(`searchfield` → `[subrole="AXSearchField"], searchfield`) additively, since today they almost
never match anything.

## Abort signals, clocks and the bridge

| Piece | Where | Semantics |
|---|---|---|
| `cu_wait::AbortSignal` | `cu-wait/src/clock.rs` | sticky (no reset); the first reason wins; wakes registered `Notify` waiters at once; `from_flag` adopts an `Arc<AtomicBool>` by polling it every 10 ms; `check()` → `Error::Cancelled(reason)` |
| `cu_safety::AbortHandle` | `cu-safety/src/abort.rs` | **resettable** (`reset`, for the human only); the first reason wins until reset; `on_abort` hooks run synchronously on the tripping thread; also carries synthetic-input timestamps for the kill-switch watcher; the guard turns it into `Error::Cancelled("aborted: <reason>")` |
| daemon kill switch | `cu-daemon/src/server/mod.rs` | `AtomicBool` plus reason, set over the wire (`set_kill_switch`), resettable; refuses mutating calls with **`Error::Blocked`** (wire code `blocked`) |
| daemon per-request cancel | `cu-daemon/src/server/session.rs` | wire code `cancelled` |
| `ReplayControl::cancel` | `cu-record/src/replayer.rs` | mutex-protected flag; pause / step / cancel |
| `cu_wait::Clock` | `cu-wait/src/clock.rs` | `now` + blocking `wait(notify, seen, timeout)` + `sleep`; `ManualClock` runs scheduled callbacks as virtual time passes; `SystemClock`'s origin is process-global |
| `cu_safety::Clock` | `cu-safety/src/rate.rs` | `now` only; `ManualClock` is an atomic nanosecond counter with `advance` / `set`; `SystemClock`'s origin is per instance |

The two `Clock` traits have the same name and the same `now` contract (monotonic `Duration`
since an arbitrary origin), but they are not interchangeable. cu-wait's needs to block and
wake; cu-safety's only reads. A cu-wait clock can serve as a cu-safety clock with a one-line
adapter, but not the other way round. The two `ManualClock`s cannot be shared in a test that
drives a guarded backend under a waiter: advancing one does not move the other.

The cancellation flags differ in one way that matters for bridging. An `AbortHandle` can be
reset and an `AbortSignal` cannot. A signal derived from a handle must therefore be created per
operation (or per run): once the handle trips, the derived signal stays cancelled even after
the human re-arms the handle.

**Kill-switch errors, resolved (`134473e`):** the daemon's kill switch used to reach Rust
clients as `Error::Blocked`, while cu-core documents `Error::Cancelled` for "kill switch,
client cancel, interrupt" and cu-safety's kill switch returns `Cancelled`. An agent loop over
a daemon client therefore treated a human pressing stop as one refused action and kept
going. The wire code stays `blocked` (it is documented, and the Python/TypeScript clients
match on it); the daemon's refusal is now recognisable (`WireError::kill_switch`, detail and
message both `kill switch engaged[: reason]`, which a backend's `Blocked` never produces) and
`WireError::into_error` turns it into `Cancelled`. The cross-crate test
`cu-daemon/tests/stack.rs` drives both kill switches through guard → recorder → daemon →
client → replay and checks `Cancelled` arrives everywhere, that the recorder stores it as
`cancelled`, that a strict replay reproduces it, and that `release_all` still reaches the
innermost driver (it is recorded twice: once from the client, once from the daemon's own
shutdown).

**Bridge (`b8f93e4`, feature `safety` of cu-wait):** `AbortSignal::from_abort_handle(&h)` /
`AbortSignal::from(&h)` registers an `on_abort` hook (holding only a weak reference) that
aborts the signal with the switch's reason and wakes blocked waits at once; a handle that
already tripped yields an aborted signal. `AbortSignal::reset` was added so a signal can be
re-armed along with the handle. Hooks cannot be removed from an `AbortHandle`, so convert
once per handle and reuse the signal. No bridge was added between the two `Clock` traits:
nothing in the lane needs to drive a guard and a waiter from one virtual clock yet, and the
adapter is one line.

**Recommendation: cu-core** for a minimal `Clock { fn now(&self) -> Duration }` and a
cancellation token with an explicit reset policy and a wake hook; until then, the glue above.

## Token and length-safe comparison

The only secret comparison in the lane is `cu_daemon::net::constant_time_eq` (the TCP token):
it runs over the expected length whatever was presented and folds the length mismatch into
the result. Nothing else compares secrets. cu-safety's audit digests and cu-record's salted
text hashes are compared for equality on purpose and are not secrets in that sense.
**Keep as is.**

## URL handling

cu-safety reads `open` targets in two places: `url::split` (the policy's parser, which follows
WHATWG on schemes, slashes, IPv4 forms and IDN, and refuses anything ambiguous) and
`AuditLog::loggable_url` (strips queries, fragments and credentials before logging). Nothing
else in the lane parses URLs.

**Bug fixed** (`audit.rs::logged_urls_keep_the_host_the_policy_judged` feeds both the same
targets): `loggable_url` ended the authority at the first `/` only, while browsers (and
`url::split`, which refuses it) also treat `\` as a separator. So
`https://evil.test\@good.test/` was written to the audit log as `https://good.test/`, a log
entry naming a host the agent never tried to open (`0091ae5`).

**Recommendation: converge** inside cu-safety. `loggable_url` should be built from
`url::split`'s parts rather than its own scan.

## Element trees: depth and recursion

`cu_core::Element` derives `Clone`, `Drop`, `PartialEq`, `Debug` and serde, and every one of
them recurses once per level. Accessibility trees come from other applications, and cu-ax
has no depth limit of its own, so the depth is attacker-controlled. Measured on this machine
(Rust 1.98, a single-child chain, the depth at which the operation overflows):

| Operation | debug, 2 MiB thread | debug, 8 MiB | release, 2 MiB | release, 8 MiB |
|---|---|---|---|---|
| `Drop` | ~8,800 | ~35,000 | ~26,000 | ~106,000 |
| `Clone` | ~1,030 | ~4,200 | ~3,600 | ~14,000 |
| `PartialEq` | ~7,100 | ~28,000 | ~44,000 | ~180,000 |
| `Debug` (`{:?}`) | ~2,200 | ~8,800 | ~3,200 | ~12,700 |
| `serde_json` serialize | ~910 | ~3,700 | ~16,600 | ~67,000 |
| `serde_json` deserialize, recursion limit off | ~214 | — | ~1,140 | — |
| `serde_json` deserialize, default limit | refused past **63** elements (128 JSON levels, two per element) | | | |

2 MiB is the default for spawned threads and test threads, so an unoptimised build cannot
even clone a 1,100-level tree. The serde_json limit is the subtler bug: it is not a crash, but
any tree deeper than 63 elements, which real web content reaches, failed to cross the daemon
in JSON and failed to load back from a recording.

What each crate does now:

| Crate | Entry point | Bound | Commit |
|---|---|---|---|
| cu-daemon | every tree / element reply | cut to `codec::MAX_ELEMENT_DEPTH` (512, what the binary decoder already accepted), `truncated` set, cut subtrees dismantled iteratively; non-finite frames cleared (JSON cannot carry NaN) so both encodings carry the same tree | `132ac27` |
| cu-daemon | JSON decode of server messages | serde_json's limit is retried, after an iterative nesting pre-scan (`codec::MAX_JSON_NESTING`), on a 32 MiB thread with the limit off; client messages never carry trees and keep the default limit; `float_roundtrip` so coordinates are bit-exact | `132ac27` |
| cu-record | stored trees | cut to `MAX_TREE_DEPTH` (512) on the writer thread (8 MiB stack) and in `TrajectoryWriter::add_tree`; the caller-thread copy is a bounded iterative copy past the limit; loading accepts deep blobs as the daemon does | `1fc367e` |
| cu-observe | `observe`, `prune*`, `marks::extract` | `prune::MAX_DEPTH` (256): pruning and the mark/affordance walkers recurse per level and overflowed a 2 MiB debug thread at ~400 levels; owned inputs are cut iteratively first; node counting is iterative; mark extraction skips (but still numbers) deeper subtrees | `5137a3c` |
| cu-wait | element waits | each polled tree is dropped iteratively | `e7c0802` |
| cu-safety | secure-field redaction scan | the fetched tree is dropped iteratively (the scan itself was already iterative) | `83d776b` |
| cu-query | all | already iterative and memoised (tested to a million levels); it only borrows trees | — |

Every crate carries its own ten-line `dismantle` and cut helpers because they share no
dependency but cu-core. **Recommendation: cu-core** — an iterative `Drop` for `Element`
(move children onto a heap stack), an iterative `Clone`, and `Element::truncate_depth(max) ->
bool`. That would remove the crash class at its source, including in frontends outside this
lane that clone or drop backend trees, and the per-crate helpers could go.

## Backend wrappers and defaulted trait methods

Five crates wrap a `cu_core::Backend` and re-implement the five traits: cu-safety's guard,
cu-record's recorder and replayer, cu-daemon's client and pool (plus test doubles in
cu-wait). A wrapper that does not override a *defaulted* method silently answers with the
default (`None`, a no-op, `Unsupported`) instead of forwarding. All five shipped without
`ScreenCapture::has_permission`, so a guarded, recorded or remote backend always said "cannot
tell" (`21600b4`, `dd5ac9f`, `4f8d1a5` — the daemon gained a capability-gated
`screen_permission` method, and later `permissions`).

Guards against the next one:

* `cu_wait::testing::forwarding::ForwardingProbe` answers every defaulted method
  distinctively; `unforwarded(&probe, &wrapped)` lists what did not get through. Each wrapper
  has a test with it, and `cu-daemon/tests/stack.rs` runs it through guard → recorder →
  daemon → client in both encodings.
* `cu-wait/tests/forwarding_guard.rs` reads cu-core's `traits.rs`, checks the probe's list of
  defaulted methods against it (so a new defaulted method fails the build until the probe
  knows it), and scans every trait `impl` in the seven crates' `src/` for a missing override.

**Recommendation: cu-core** could make this unnecessary by having no lossy defaults (a
`Forward` blanket helper, or defaults that are documented as "wrappers must override"); until
then the scan is the cheapest net.

## Bugs found by the differential tests

| Crate | What disagreed | Wrong side | Commit |
|---|---|---|---|
| cu-wait | `ImageDiffer` vs `SampledDiffer` with a region scope | `ImageDiffer` reported changes outside the region | `595d95e` |
| cu-record | `redact::paint` vs `cu_safety::apply_redactions` on non-finite rectangles | cu-record skipped them (fail open) | `c565247` |
| cu-record | `Redactor::text_regions` vs `paint` on the same rectangle | OCR text survived a NaN rectangle | `be60a2b` |
| cu-query | `~=` key vs element text lowercasing (final sigma); ASCII fast path vs Unicode | cu-query | `f8b7d9d` |
| cu-wait | `ContainsIgnoreCase` vs cu-query `~=` | cu-wait (needle ending in Σ) | `2fec165` |
| cu-safety | glob folding vs cu-query / cu-wait | globs (final sigma) | `b6b9833` |
| cu-record | `ElementDescriptor` vs `Locator` after an element is removed | `ElementDescriptor` picked a differently labelled field | `84e3e99` |
| cu-safety | `loggable_url` vs `url::split` on `\` in the authority | `loggable_url` | `0091ae5` |
| cu-daemon | kill switch error vs cu-safety's kill switch and cu-core's docs | daemon (`Blocked` instead of `Cancelled`) | `134473e` |
| cu-safety | guarded OCR vs cu-record's `Redactor::text_regions` | the guard returned text under redacted windows when given a frame that had not come through its own capture | `42598d5` |
| cu-daemon | JSON vs binary encoding of the same tree | JSON refused trees deeper than 63 elements and NaN frames; binary carried them | `132ac27` |
