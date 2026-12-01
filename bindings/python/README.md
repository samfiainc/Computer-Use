# computer-use for Python

Native Python bindings (PyO3) for the computer-use toolkit: screenshots, synthetic input,
accessibility trees, LLM-ready observations, app control and OCR on macOS and Linux, from one
`import computer_use`. Every call releases the GIL, errors are real Python exceptions, and
screenshots expose their pixels to NumPy without copying.

One abi3 wheel covers CPython 3.11 and later.

## Quick start

```python
from computer_use import Computer

computer = Computer()                     # this machine; Computer.mock() for tests,
                                          # Computer.connect() for a running cu-daemon
print(computer.permissions())             # {'accessibility': True, 'screen_recording': None}

# See
shot = computer.screenshot()              # main display, native resolution
shot.save("/tmp/screen.png")
pixels = shot.to_numpy()                  # (height, width, 4) uint8 view, zero-copy
small = shot.fit(points=True).jpeg(80)    # 1 px per point, JPEG bytes

obs = computer.observe()                  # numbered interactive elements ("marks")
print(obs)
# app: Finder
# window "Documents"
#   [9] button "Back"
#   [19] searchfield "Search"
computer.click_mark(19)

# Act
computer.click(640, 400)
computer.type("quarterly report")
computer.key("return")
computer.hotkey("cmd", "shift", "4")
computer.scroll(dy=300)                   # points; positive reveals content further down
computer.drag((100, 100), (400, 300))

# Accessibility
ok = computer.find_one('button[title="OK"]:enabled')   # cu-query selector
ok.press()                                # AXPress, no mouse movement
computer.find_one("textfield").set_value("Sam")
best, score = computer.find_best("save button")[0]

# Act, wait for the UI to react, and look: one call
result = computer.step({"type": "key", "chord": "cmd+s"}, observe=True)
print(result.effect, result.observation)  # "settled", then the marks of the new screen
computer.wait_for_element('button[title="Save"]:enabled', timeout=10)

# Apps, windows, text
computer.launch("TextEdit")
computer.activate("Finder")
for w in computer.windows("Finder"):
    print(w["id"], w["title"])
for region in computer.find_text("Submit"):
    computer.click(region["center"])
```

Coordinates are global logical **points** (not pixels), origin at the top-left of the main
display, y growing downward. A `Screenshot` knows its `bounds` and `scale`;
`shot.pixel_to_point(x, y)` converts.

## API overview

| Area | Calls |
| --- | --- |
| Construction | `Computer()` / `Computer("mock")` / `Computer("daemon", socket=...)`, `Computer.system()`, `Computer.mock()`, `Computer.connect(socket=None)` |
| Screen | `screenshot(region=None, *, window, display, max_dimension, show_cursor)`, `displays()`, `size()`, `position()` |
| `Screenshot` | `.png(compression)`, `.jpeg(quality)`, `.encode(fmt, max_dimension=)`, `.base64()`, `.data_url()`, `.save(path)`, `.resize()`, `.fit()`, `.crop()`, `.pixel()`, `.tobytes()`, `.rgba()`, `.to_numpy(order)`, `.to_pil()`, buffer protocol, `.size`, `.bounds`, `.scale`, `.stride`, `.format` |
| Pointer | `click(x, y, *, button, clicks, modifiers)`, `double_click`, `triple_click`, `right_click`, `middle_click`, `move`, `mouse_down`, `mouse_up`, `drag(start, end)`, `drag_path(points)`, `scroll(dy, dx, *, at)` |
| Keyboard | `type(text)`, `key("cmd+c", repeat=1)`, `hotkey(*keys)`, `key_down`, `key_up`, `release_all()` |
| Generic | `perform({"type": "click", "at": {"x": 1, "y": 2}})` (the toolkit's action vocabulary) |
| Accessibility | `tree(app, *, window, max_depth, max_nodes, visible_only, timeout)`, `find`, `find_one`, `find_first`, `find_best`, `element_at`, `focused_element`, `press`, `set_value`, `focus` |
| `Tree` / `Element` | `.find*()`, `.walk()`, iteration, `.role`, `.title`, `.value`, `.label`, `.frame`, `.center`, `.children`, `.press()`, `.set_value()`, `.focus()`, `.click()`, `.refresh()`, `.selector()`, `.to_dict()` |
| Observation | `observe(*, app, profile, ocr, screenshot, stabilize, options)`, `click_mark(i)`; `obs.text(format, budget=, coords=, options=)`, `.marks`, `.mark(i)`, `.find_mark(text)`, `.click(i)`, `.diff(prev)`, `.overlay()`, `.screenshot` |
| Settle and wait | `settle(**options)`, `act_and_settle(actions, **options)`, `wait_for(condition, *, timeout, poll)`, `wait_for_element(selector, state)`, `wait_for_text(text)`, `wait_for_window(title)` |
| Step | `step(actions, *, settle, wait_for, wait, observe, observer)` → `StepResult` with `.observation`, `.screenshot` |
| Stateful observer | `observer(**observe_options)` → `Observer`: `.observe(**render_options)` → `Turn`, `.reset()`, `.turns`, `.last`, `.set_options()` |
| Marks on pixels | `shot.annotate(marks_or_observation, **style)`, `shot.diff(other, **options)`, `shot.content_hash()`, `shot.same_pixels(other)` |
| Cancellation | `CancelToken()`: `.cancel(reason)`, `.cancelled`, `.child()`; passed as `cancel=` to the blocking calls |
| Daemon events | `subscribe(topics, *, interval, capture, transport)` → `Subscription`: `for` / `async for`, `.next(timeout)`, `.close()` |
| asyncio | `computer_use.aio.AsyncComputer`: every method above as a coroutine |
| Apps | `apps()`, `frontmost_app()`, `windows(app=None)`, `launch`, `activate`, `quit`, `hide`, `unhide`, `focus_window`, `open` |
| OCR | `ocr(region=None)`, `find_text(text, *, region, exact, case_sensitive)` |
| Misc | `permissions()`, `tool_executor(provider)`, `with computer:` (releases held keys/buttons on exit) |

Points can be given as two numbers, an `(x, y)` tuple, a `{"x", "y"}` dict (e.g. a mark's
`point`), or an `Element` (its centre). Apps can be given as a pid or a name / bundle id.
Records (apps, windows, displays, marks, OCR regions) are plain dicts in the toolkit's JSON
shape. Full signatures and docs are in `computer_use/_native.pyi`.

## Settle, wait, step

Agents spend most of their time waiting for the UI. These calls wait for exactly as long as
needed, with the GIL released, and stop on Ctrl-C or a `CancelToken`.

```python
# Wait until the screen stops changing (quiet for 100 ms by default, at most 3 s).
report = computer.settle()                      # options as keywords: quiet_ms=200, region=(x, y, w, h), ...
report.outcome, report.changed                  # "stable" | "timeout", did anything change
report.screenshot                               # the settled screen: no need to capture again

# Act, then wait for the reaction to finish.
report = computer.act_and_settle([{"type": "click", "at": {"x": 640, "y": 400}}])
report.effect                                   # "no_change" | "settled" | "unsettled"

# Wait for a condition; TimedOutError when the deadline (default 5 s) passes.
computer.wait_for({"type": "element", "selector": 'button[title="OK"]', "state": "enabled"}, timeout=10)
computer.wait_for({"type": "app", "name": "TextEdit", "state": "frontmost"})
computer.wait_for({"type": "screen_change", "region": (0, 0, 400, 300)})
computer.wait_for_element("sheet", "gone")      # shorthands for the common conditions
computer.wait_for_text("Upload complete", timeout=60)
computer.wait_for_window("Save", app="TextEdit")

# All of it in one call: act, settle, wait, observe.
result = computer.step(
    [{"type": "click", "at": {"x": 640, "y": 400}}, {"type": "type_text", "text": "report"}],
    wait_for={"type": "element", "selector": 'button[title="Done"]'}, wait=5,
    observe={"format": "compact", "token_budget": 800})
result.performed, result.effect                 # 2, "settled"
result.observation                              # an Observation: result.observation.click(3)
result.screenshot                               # the settled screen
```

The reports are plain dicts in the toolkit's JSON shape (`SettleReport`, `WaitReport`,
`StepResult`: `json.dumps(report)` works, `report["outcome"]` and `report.outcome` are the same
thing), with the objects that are not JSON as attributes: `.screenshot` and `.observation`.
The same option names, conditions and report shapes are used by the C and Node bindings; they
come from one shared implementation and are pinned by cross-language conformance vectors
(`crates/cu-ffi/conformance`, replayed by `tests/test_conformance.py`). Durations inside
option dicts and reports are milliseconds (`quiet_ms`, `elapsed_ms`); the Python-level
`timeout=` / `poll=` / `interval=` arguments are seconds, like everywhere else in this API.
Options are validated before anything happens, so a misspelt settle option costs no input.
Settling needs screen capture; pass `settle=False` to `step()` to act without it.

### Stable mark numbers across turns

`computer.observe()` numbers marks from scratch each time. An `Observer` keeps a number on
its element for as long as the element is on screen, never reuses a retired number, and
after the first turn sends only what changed when that is shorter:

```python
observer = computer.observer(ocr="off")        # keyword arguments patch the observe options
turn = observer.observe()                      # Turn: text, tokens, full, turn, marks, delta
print(turn.text)                               # full outline on turn 1
computer.click_mark(7)                         # or turn.observation.click(7)
turn = observer.observe(token_budget=800)      # '+ [12] button "Save"\n- [7] ...' (a delta)
result = computer.step(actions, observe=True, observer=observer)   # steps keep the numbering too
observer.reset()                               # when the model's context is cleared
```

An `Observer` is thread-safe; turns requested from several threads run one after another.

### Marks on the picture

```python
obs = computer.observe(screenshot=True)
marked = obs.screenshot.annotate(obs)          # outline + number tag per mark ("set of marks")
marked = shot.annotate([{"rect": {"x": 300, "y": 400, "width": 80, "height": 30}, "label": "1"}],
                       thickness=3, palette=["#ff0000"])
before.diff(after)                             # {"identical", "changed_fraction", "rects", "bounds", ...}
before.content_hash() == after.content_hash()  # 16 hex digits, stable across processes and languages
```

## Cancellation

Every call that can block for long — `settle`, `act_and_settle`, `wait_for` and its helpers,
`step`, `Subscription.next` — can be stopped in three ways:

- **Ctrl-C.** `KeyboardInterrupt` is raised within about 20 ms of the signal, after the call
  has unwound: no further action of a batch is performed, and no thread is left behind.
  (Python delivers signals to the main thread only. A blocking call made there runs on a
  short-lived helper thread while the main thread waits with the GIL released and polls for
  signals; this costs about 20 µs per call. Calls made on other threads run inline.)
- **A `CancelToken`.** Pass `cancel=token` and call `token.cancel("reason")` from any thread:
  the call raises `CancelledError`. Tokens are sticky (later calls under a cancelled token
  raise at once) and can serve many calls at a time. `token.child()` makes a token that
  follows its parent but can also be cancelled on its own.
- **Task cancellation**, under `computer_use.aio` (below).

```python
token = computer_use.CancelToken()
stop_button.on_click(lambda: token.cancel("user pressed stop"))
try:
    computer.step(actions, wait_for=condition, cancel=token)
except computer_use.CancelledError:
    computer.release_all()
```

A timeout is not a cancellation: `wait_for` raises `TimedOutError`, and a `settle` that runs
out of `max_wait_ms` returns normally with `"outcome": "timeout"`.

## asyncio

```python
import asyncio
from computer_use.aio import AsyncComputer

async def main():
    async with AsyncComputer() as computer:              # AsyncComputer.mock() in tests
        await computer.click(640, 400)
        result = await computer.step({"type": "key", "chord": "cmd+s"}, observe=True)
        await asyncio.wait_for(computer.wait_for_text("Saved"), timeout=10)
        shot = await computer.screenshot()
        png = await computer.run(shot.png)               # any blocking callable, in order

asyncio.run(main())
```

`AsyncComputer` has every blocking `Computer` method as a coroutine with the same arguments
and results (typed in `computer_use/aio.pyi`); `observer()` returns an `AsyncObserver`.

- **Threads.** Each call runs on a worker thread with the GIL released; the event loop is
  never blocked.
- **Ordering.** One `AsyncComputer` has one worker thread and a FIFO queue. Calls run one at
  a time in the order they were started, so sequential awaits hit the computer in order and
  the members of `asyncio.gather(c.click(...), c.type(...))` run left to right, never
  interleaved. A long `wait_for` therefore delays later calls on the same `AsyncComputer`;
  make a second one over the same computer (`AsyncComputer(computer.computer)`) for
  independent work.
- **Cancellation.** Cancelling the awaiting task (`task.cancel()`, `asyncio.wait_for`,
  `asyncio.timeout`) raises `asyncio.CancelledError` as usual. A call still queued never
  runs; a running settle / wait / step is stopped through its `CancelToken`, and the worker
  is free again within milliseconds. Short calls (a click, a screenshot) finish and their
  result is dropped. A `CancelToken` you pass yourself still works and is not marked when
  the task is cancelled.
- Objects returned by the calls (`Element`, `Observation`, `Screenshot`) keep their
  synchronous methods; `await computer.run(element.press)` runs one in order with the rest.

## Daemon events

A computer connected to a cu-daemon can subscribe to what the daemon sees:

```python
computer = Computer.connect()
with computer.subscribe(["focus", "apps", "kill_switch"]) as events:
    for event in events:                          # blocks; Ctrl-C interrupts
        print(event["seq"], event["event"], event["data"])
        # 1 focus_changed {'app': {'pid': 412, 'name': 'Finder', ...}}

event = events.next(timeout=0.5)                  # or poll: None when nothing arrived

async for event in await async_computer.subscribe("frames", interval=0.1, transport="inline"):
    event.screenshot                              # the frame's pixels, when the transport carries them
```

Topics are `frames`, `focus`, `apps` and `kill_switch`. Each `Subscription` uses its own
connection; `close()` (or leaving the `with` block) ends it and unblocks a reader on another
thread within about 50 ms. A gap in `seq` means the daemon dropped events for a slow reader.
Other computers raise `UnsupportedError`.

## Exceptions

All errors derive from `computer_use.ComputerUseError` (with a stable `.code`), and each one
also derives from the closest built-in:

| Exception | Also a | When |
| --- | --- | --- |
| `PermissionDeniedError` (`.permission`) | `PermissionError` | Accessibility / Screen Recording not granted |
| `NotFoundError` | `LookupError` | no such app, window, element, display |
| `StaleElementError` | `LookupError` | element handle no longer valid |
| `TimedOutError` (`.seconds`) | `TimeoutError` | operation timed out |
| `UnsupportedError` | `NotImplementedError` | backend cannot do it |
| `InvalidArgumentError` | `ValueError` | bad key name, selector, region, ... |
| `BlockedError`, `CancelledError`, `PlatformError` (`.platform_code`) | — | policy refusal, kill switch, OS failure |
| `ComputerUseIOError` | `OSError` | daemon socket errors |
| `InternalError` (code `"panic"`) | — | a bug: Rust code panicked while serving the call |

### Panics never kill the interpreter

The extension is built with `panic = "unwind"`. All toolkit work runs with the GIL released
behind a `catch_unwind`, and a panic there is raised as `InternalError`, an ordinary
`ComputerUseError`, so `except Exception` and `except ComputerUseError` both see it. The
process keeps running and the objects involved stay usable (internal locks are
poison-tolerant; a thread's image encoder is rebuilt after a panic). The one exception is a
panic in the thin argument-conversion layer itself, with the GIL held: PyO3 raises that as
`computer_use.errors.PanicException`, which derives from `BaseException` (PyO3's design, so
that it is not swallowed by broad handlers). Either one is a bug worth reporting.

## NumPy and Pillow

`Screenshot` implements the buffer protocol: `memoryview(shot)` and `numpy.asarray(shot)`
give a read-only `(height, width, 4)` view of the captured pixels in `shot.format` order
(`"bgra"` on macOS) with no copy; the view keeps the pixels alive. `shot.to_numpy("rgb")`
returns a channel-reordered view (a copy only when a reorder needs one), and `shot.to_pil()`
an RGBA `PIL.Image`. Neither library is required unless you call those methods.

## pyautogui compatibility

```python
import computer_use.pyautogui as pyautogui   # was: import pyautogui

pyautogui.click(100, 200)
pyautogui.write("hello", interval=0.0)
pyautogui.press("enter")
pyautogui.hotkey("command", "c")
pyautogui.scroll(-5)                          # positive = up, like pyautogui
pyautogui.dragTo(300, 400, duration=0.2)
image = pyautogui.screenshot()                # PIL.Image
w, h = pyautogui.size(); x, y = pyautogui.position()
```

`PAUSE` (0.1 s) and `FAILSAFE` (top-left corner) behave as in pyautogui; set `PAUSE = 0` for
full speed. Use `pyautogui.set_computer(Computer.mock())` in tests. Image search
(`locateOnScreen`) and message boxes are not provided.

## LLM tool adapters

`computer_use.tools` runs a provider's computer-use tool calls (plain dicts, exactly as the API
returns them, or SDK objects) and returns the result objects to send back. Screenshots are
scaled to the provider's image limits and model coordinates mapped back to points by the
toolkit's `cu-agent` executor (schemas in `crates/cu-agent/PROVIDERS.md`).

```python
from computer_use.tools import AnthropicComputerTool, OpenAIComputerTool

tool = AnthropicComputerTool(computer, model="claude-opus-5-5")
response = client.messages.create(model="claude-opus-5-5", max_tokens=4096,
                                  tools=[tool.definition()], messages=messages)
messages.append({"role": "assistant", "content": response.content})
messages.append({"role": "user", "content": tool.run_turn(response.content)})

oa = OpenAIComputerTool(computer)
next_input = oa.run_turn(response.output)  # computer_call_output items (+ error messages)
```

`execute_anthropic_tool_call(computer, tool_use)` and
`execute_openai_computer_call(computer, computer_call)` are one-call helpers;
`GeminiComputerTool` handles Gemini's `computer_use` function calls. Calls that carry safety
checks are declined unless you pass `safety_acknowledged=True` after a human approved them.

## Threads

Every native call releases the GIL, so a capture or an encode never blocks other Python
threads, and `Computer`, `Screenshot`, `Tree`, `Element`, `Observation`, `ToolExecutor` and
the mock controls can be shared between threads and freed on any thread. All of them are
immutable handles onto reference-counted toolkit data (a `ToolExecutor` and an `Observer`
serialise their calls on an internal lock, taken only while the GIL is released); none holds
a reference to another Python object, so they cannot form reference cycles. `CancelToken`,
`Observer` and `Subscription` are thread-safe as well. The report dicts (`StepResult`, `Turn`,
...) are ordinary Python dicts and follow the usual rules for those.

### Ctrl-C

The calls that wait — `settle`, `act_and_settle`, `wait_for` and its helpers, `step`,
`Subscription.next` and iteration — are interrupted within about 20 ms (see
[Cancellation](#cancellation)). `perform()` checks for signals between actions and during
`{"type": "wait"}` actions, so a long script stops within about 50 ms (the remaining actions
are skipped; `with computer:` releases anything left held), and `key(chord, repeat=n)` checks
every 64 presses. The remaining calls are short and not interruptible while they run:
`KeyboardInterrupt` is raised when the call returns. The exceptions are
`drag(duration=...)`, a `ToolExecutor` call that waits or settles, and a request to a stalled
daemon (60 s timeout), which run to completion first; an interrupted wait is likewise raised
only once the backend call it was in the middle of has returned.

## Argument validation

Bad values raise before anything reaches the OS:

- Coordinates, rectangles and scroll deltas must be finite (`InvalidArgumentError` for NaN or
  infinity). Integers outside their range (`clicks=-1`, `window=2**32`) raise `OverflowError`,
  wrong types `TypeError`, strings with lone surrogates `UnicodeEncodeError`. A NUL inside a
  string is ordinary data.
- `Screenshot.resize()` and `Mock.set_screen_size()` refuse more than 2^28 pixels (1 GiB).
- Dicts and lists passed to `perform()`, the tool executors, the mock setters and every
  option / condition / request argument may nest at most 256 levels (which also rejects
  containers that contain themselves).
- Option dicts (settle, wait, step, annotate, diff) are JSON-shaped: `None`, bools, ints,
  finite floats, strings, lists / tuples and str-keyed dicts. NaN and infinity raise
  `InvalidArgumentError` (they are not read as "use the default"), unknown option names and
  out-of-range values `InvalidArgumentError`, other types `TypeError`, integers beyond 64
  bits `OverflowError`. Durations may not exceed one day.
- `click(clicks=...)` accepts 1, 2 or 3, like the other bindings of the toolkit (0 is read as
  1); `computer_use.pyautogui.click(clicks=n)` sends n separate clicks beyond that.

## Testing your agent without touching the machine

```python
from computer_use import Computer

c = Computer.mock()                 # 1280x800 pt display @2x, an app with an OK button
c.click(340, 415)
print(c.mock_controls.take_events())  # [{'type': 'mouse_move', 'to': (340.0, 415.0)}, ...]
c.mock_controls.set_trusted(False)    # simulate a missing Accessibility permission
```

`mock_controls` also has `clear_events()`, `release_all_count()` (how often `release_all()`
ran; it is counted, not recorded as an event) and `canonical_events(take=False)`, which returns
the same events in the toolkit's canonical JSON shape, the one the C and Node bindings share:
`{"event": "mouse_down", "data": {"at": {"x": 340.0, "y": 415.0}, "button": "left",
"click_count": 1, "modifiers": {}}}`. `events()` / `take_events()` keep their flatter shape.

`MockDaemon()` runs a mock-backed cu-daemon in-process for testing `Computer.connect()` and
subscriptions: `daemon.mock` controls its computer, `daemon.notify("focus")` pushes a change
to subscribers at once, and `daemon.set_kill_switch(True, "reason")` engages the kill switch.

## Building from source

Requires Rust 1.88+ (the workspace MSRV) and a Python 3.11+ virtualenv. Linux x86_64 and
aarch64 are supported from source on glibc systems; the system backend connects to the current
X11 desktop session (Wayland is not supported). Linux wheels are not published.

```sh
cd bindings/python
python3 -m venv .venv && . .venv/bin/activate
pip install maturin pytest numpy pillow
maturin build --release -o dist && pip install dist/*.whl   # or: maturin develop --release
pytest
python bench/bench_overhead.py
```

`scripts/verify-artifacts.sh` builds the wheel and the sdist, inspects them and runs the suite
against each installed artifact under every CPython 3.11+ on the machine; `RELEASING.md` has
the release steps.

`cargo test` / `cargo clippy` need `PYO3_PYTHON=.venv/bin/python` so PyO3 can find an
interpreter. The `system` Cargo feature (on by default) links the real platform backend; build
with `--no-default-features` for a mock/daemon-only extension.
