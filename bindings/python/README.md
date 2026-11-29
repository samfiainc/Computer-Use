# computer-use for Python

Native Python bindings (PyO3) for the computer-use toolkit: screenshots, synthetic input,
accessibility trees, LLM-ready observations, app control and OCR on macOS, from one
`import computer_use`. Every call releases the GIL, errors are real Python exceptions, and
screenshots expose their pixels to NumPy without copying.

One abi3 wheel covers CPython 3.11 and later.

## Quick start

```python
from computer_use import Computer

computer = Computer()                     # this Mac; Computer.mock() for tests,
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
| Observation | `observe(*, app, profile, ocr, screenshot, stabilize)`, `click_mark(i)`; `obs.text(format, budget=, coords=)`, `.marks`, `.mark(i)`, `.find_mark(text)`, `.click(i)`, `.diff(prev)`, `.overlay()`, `.screenshot` |
| Apps | `apps()`, `frontmost_app()`, `windows(app=None)`, `launch`, `activate`, `quit`, `hide`, `unhide`, `focus_window`, `open` |
| OCR | `ocr(region=None)`, `find_text(text, *, region, exact, case_sensitive)` |
| Misc | `permissions()`, `tool_executor(provider)`, `with computer:` (releases held keys/buttons on exit) |

Points can be given as two numbers, an `(x, y)` tuple, a `{"x", "y"}` dict (e.g. a mark's
`point`), or an `Element` (its centre). Apps can be given as a pid or a name / bundle id.
Records (apps, windows, displays, marks, OCR regions) are plain dicts in the toolkit's JSON
shape. Full signatures and docs are in `computer_use/_native.pyi`.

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
immutable handles onto reference-counted toolkit data (a `ToolExecutor` serialises its calls
on an internal lock, taken only while the GIL is released); none holds a reference to another
Python object, so they cannot form reference cycles.

### Ctrl-C

A native call is not interruptible while it runs: `KeyboardInterrupt` is raised when the call
returns. Individual calls are short, with these exceptions: `perform()` checks for signals
between actions and during `{"type": "wait"}` actions, so a long script stops within about
50 ms (the remaining actions are skipped; `with computer:` releases anything left held), and
`key(chord, repeat=n)` checks every 64 presses.
`drag(duration=...)`, a `ToolExecutor` call that waits or settles, and a request to a stalled
daemon (60 s timeout) run to completion first.

## Argument validation

Bad values raise before anything reaches the OS:

- Coordinates, rectangles and scroll deltas must be finite (`InvalidArgumentError` for NaN or
  infinity). Integers outside their range (`clicks=-1`, `window=2**32`) raise `OverflowError`,
  wrong types `TypeError`, strings with lone surrogates `UnicodeEncodeError`. A NUL inside a
  string is ordinary data.
- `Screenshot.resize()` and `Mock.set_screen_size()` refuse more than 2^28 pixels (1 GiB).
- Dicts and lists passed to `perform()`, the tool executors and the mock setters may nest at
  most 256 levels (which also rejects containers that contain themselves).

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

`MockDaemon()` runs a mock-backed cu-daemon in-process for testing `Computer.connect()`.

## Building from source

Requires Rust 1.88+ (the workspace MSRV) and a Python 3.11+ virtualenv:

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
interpreter. The `system` Cargo feature (on by default) links the real macOS backend; build
with `--no-default-features` for a mock/daemon-only extension.
