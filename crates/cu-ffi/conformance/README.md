# Cross-language conformance vectors

`vectors.json` is one set of test vectors replayed against the in-memory mock computer by four
runners. All of them must produce the same mock event sequences and the same outputs:

| Runner | Goes through | Run it |
| --- | --- | --- |
| Rust reference | `cu-core` + `cu-bridge` directly | `cargo test -p cu-bridge --test conformance` |
| C ABI | the exported `cu_*` functions | `cargo test -p cu-ffi --test conformance` |
| Python | the public `computer_use` API | `pytest bindings/python/tests/test_conformance.py` |
| Node | the public `computer-use-native` API | `node --test bindings/node/test/conformance.test.mjs` |

Nothing here touches the real machine: every case runs on a fresh mock.

## File format

```json
{"version": 1, "cases": [{"name": "...", "about": "...", "steps": [
  {"op": "click", "x": 10, "y": 20},
  {"op": "take_events", "expect": [{"event": "mouse_move", "data": {"x": 10.0, "y": 20.0}}]},
  {"op": "key", "chord": "cmd+nosuchkey", "expect_error": "invalid_argument"}
]}]}
```

* Each case starts from a **fresh mock computer** (and no observer, no last observation, no
  named frames). Steps run in order and share that state.
* `expect_error`: the step must fail and the error's stable code (`cu_last_error_code()`,
  `ComputerUseError.code`, `err.code`) must equal the string.
* `expect`: the step must succeed and its *normalised result* (below) must equal the value.
  Compare as JSON with **numbers by value** (`1` equals `1.0`); object key order is irrelevant.
* Neither key: the step must succeed; its result is not compared.
* `version` is `cu_bridge::BRIDGE_VERSION`. A runner must fail on a version it does not know
  and on an `op` it does not implement — silently skipping would hide drift.

## Operations and their normalised results

Input primitives (result not compared):

| op | arguments |
| --- | --- |
| `click` | `x`, `y`, `button` = `"left"` \| `"right"` \| `"middle"` (default left), `count` 1–3 (default 1), `modifiers` ⊆ `["cmd","shift","alt","ctrl","fn"]` |
| `mouse_move` | `x`, `y` |
| `scroll` | `dx`, `dy`, optional `at` `{x, y}` |
| `drag` | `path` `[{x, y}, ...]`, `button` (default left), `duration_ms` (default 0) |
| `type_text` | `text` |
| `key` | `chord`, e.g. `"cmd+s"` |
| `key_down`, `key_up` | `key`, `modifiers` |
| `release_all` | — |
| `perform` | `action`: one object of the toolkit's JSON action vocabulary |

Everything else:

| op | arguments | normalised result |
| --- | --- | --- |
| `batch` | `actions`, `stop_on_error` | `{"completed": n, "steps": [{"status": "ok" \| "error" \| "skipped", "code"?: "..."}]}` — a failing step is reported, not raised; messages are dropped |
| `take_events` | — | the recorded events in the **canonical shape** (serde of `cu_core::mock::InputEvent`: `{"event": ..., "data": ...}`), then cleared |
| `clear_events` | — | — |
| `event_count` | — | number of recorded events |
| `release_all_count` | — | how many times `release_all` ran |
| `set_trusted` | `trusted` | — |
| `set_tree` | `tree` (the tree JSON shape) | — |
| `set_text` | `regions` | — |
| `query` | `selector` | `[{"role", "label", "id"}]` in document order (`label`/`id` null when absent) |
| `observe` | `options` (observe options, e.g. `{"ocr": "off"}`), `render` (render options) | `{"text": rendered text, "marks": [indices]}`; becomes the *last observation* |
| `click_mark` | `index` | acts on the last observation (one-shot or observer turn) |
| `observer_new` | `options` | creates / replaces the case's stateful observer |
| `observer_observe` | `render` | `{"text", "tokens", "full", "turn", "marks", "delta"}`; becomes the last observation |
| `observer_reset` | — | — |
| `settle` | `options` | `{"outcome", "changed", "net_changed"}` |
| `act_and_settle` | `actions`, `options` | `{"effect", "performed"}` |
| `wait_for` | `condition`, `options` | `{"value": ...}` |
| `step` | `request`, `observer` (bool: route through the case's observer) | `{"performed", "effect", "waited": {"value"} \| null, "observation": <observer_observe shape> \| null}`; an observation becomes the last observation |
| `capture` | `as` (frame name) | `{"width", "height"}` in pixels; stores a screenshot of the main display under that name |
| `annotate` | `frame`, `as`, `marks`, `style` | — (stores the annotated copy) |
| `annotate_observation` | `frame`, `as`, `style` | — (marks of the last observation) |
| `hash` | `frame` | 16 lowercase hex digits (`content_hash`) |
| `diff` | `a`, `b`, `options` | `{"identical", "changed_fraction", "changed_tiles", "total_tiles", "rects", "bounding", "bounds"}` |

The option objects (`settle`, `wait_for` conditions, `step` requests, render / observe
options, annotate styles, diff options) are documented on the functions of `cu-bridge`
(`crates/cu-ffi/bridge/src`). Timings (`elapsed_ms`, `polls`, ...) are deliberately left out
of every normalised result.

## Changing the vectors

Edit `make_vectors.py` (inputs only), then record the expectations with the Rust reference
and review the diff:

```sh
python3 crates/cu-ffi/conformance/make_vectors.py
CU_CONFORMANCE_BLESS=1 cargo test -p cu-bridge --test conformance
cargo test -p cu-ffi --test conformance      # and the Python and Node runners
```

A change that alters an existing expectation changes behaviour in every binding at once: bump
`BRIDGE_VERSION` if a published result changes meaning.
