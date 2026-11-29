"""Per-call overhead of the Python bindings, measured against the in-memory mock.

    python bench/bench_overhead.py            # all benchmarks
    python bench/bench_overhead.py --quick    # fewer iterations

Everything here runs against ``Computer.mock()``: no input reaches the real machine and no
permission is needed. The numbers are the cost of crossing Python -> Rust -> backend trait ->
back (argument parsing, GIL release/re-acquire, result conversion) plus the mock's own work
(a mutex and a Vec push per input event), i.e. the floor this layer adds on top of the OS.

Comparing with pyautogui on a real machine
------------------------------------------
pyautogui cannot run against a mock, so a like-for-like comparison has to inject real events.
Do that only on a machine you are allowed to control (never unattended on someone's desktop):

    import timeit, pyautogui
    pyautogui.PAUSE = 0; pyautogui.FAILSAFE = False
    print(timeit.timeit(lambda: pyautogui.moveTo(500, 500), number=1000) * 1e3, "us/call")
    print(timeit.timeit(lambda: pyautogui.position(), number=1000) * 1e3, "us/call")
    print(timeit.timeit(lambda: pyautogui.screenshot(), number=20) / 20 * 1e3, "ms/call")

    from computer_use import Computer
    c = Computer.system()
    print(timeit.timeit(lambda: c.move(500, 500), number=1000) * 1e3, "us/call")
    print(timeit.timeit(lambda: c.position(), number=1000) * 1e3, "us/call")
    print(timeit.timeit(lambda: c.screenshot(), number=20) / 20 * 1e3, "ms/call")

(pyautogui's moveTo also sleeps for its MINIMUM_DURATION logic and pyautogui.screenshot shells
out to ``screencapture`` and decodes a PNG on macOS, so expect differences of orders of
magnitude on screenshots.) This script never does any of that.
"""

from __future__ import annotations

import argparse
import sys
import threading
import time
from typing import Callable, List, Tuple

import computer_use as cu
import computer_use.pyautogui as shim


def measure(fn: Callable[[], object], number: int, repeat: int = 5) -> float:
    """Best-of-``repeat`` mean seconds per call."""
    fn()  # warm up caches, thread-local encoders, lazy imports
    times: List[float] = []
    for _ in range(repeat):
        t0 = time.perf_counter()
        for _ in range(number):
            fn()
        times.append((time.perf_counter() - t0) / number)
    return min(times)


class on_thread:
    """Marks a benchmark to be timed on a non-main thread."""

    def __init__(self, fn: Callable[[], object]) -> None:
        self.fn = fn


def fmt(seconds: float) -> str:
    if seconds < 1e-3:
        return f"{seconds * 1e6:9.2f} us"
    return f"{seconds * 1e3:9.2f} ms"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--quick", action="store_true", help="fewer iterations")
    args = parser.parse_args()
    scale = 0.1 if args.quick else 1.0
    n = lambda base: max(1, int(base * scale))  # noqa: E731

    c = cu.Computer.mock()
    ctl = c.mock_controls
    shot = c.screenshot()
    shim.set_computer(c)
    shim.PAUSE = 0
    shim.FAILSAFE = False
    tool = c.tool_executor("anthropic", settle=False, screenshot_after_actions=False)
    click_call = {"type": "tool_use", "id": "t", "name": "left_click", "toolset_name": "computer",
                  "input": {"coordinate": [640, 400]}}

    try:
        import numpy as np
    except ImportError:  # pragma: no cover
        np = None

    def noop() -> None:
        pass

    observer = c.observer(ocr="off")
    obs = c.observe(ocr="off")
    annotated = shot.annotate(obs)
    no_delay = {"type": "delay", "ms": 0}

    cases: List[Tuple[str, object, int]] = [
        ("python no-op call (floor)", noop, n(200_000)),
        ("position()", c.position, n(100_000)),
        ("move(x, y)", lambda: c.move(10, 20), n(100_000)),
        ("click(x, y)", lambda: c.click(10, 20), n(50_000)),
        ("key('cmd+c')", lambda: c.key("cmd+c"), n(50_000)),
        ("hotkey('cmd', 'shift', '4')", lambda: c.hotkey("cmd", "shift", "4"), n(50_000)),
        ("type('hello')", lambda: c.type("hello"), n(50_000)),
        ("pyautogui shim click(x, y)", lambda: shim.click(10, 20), n(50_000)),
        ("screenshot() [2560x1600, shared]", c.screenshot, n(20_000)),
        ("memoryview(screenshot)", lambda: memoryview(shot), n(100_000)),
        ("tree()", c.tree, n(20_000)),
        ("find('button')", lambda: c.find("button"), n(20_000)),
        ("element.title", lambda: c.find_one("button").title, n(10_000)),
        ("observe()", lambda: c.observe(ocr="off"), n(5_000)),
        ("str(observation)", lambda: str(c.observe(ocr="off")), n(5_000)),
        ("anthropic left_click tool call", lambda: tool.execute(click_call), n(5_000)),
        ("observer.observe() [delta turn]", observer.observe, n(5_000)),
        ("step(observe=True) [no settle]",
         lambda: c.step(settle=False, observe=True, observer=observer), n(5_000)),
        # A cancellable wait made on the main thread runs on a helper thread so that Ctrl-C can
        # interrupt it; made on any other thread it runs inline. The gap is the price.
        ("wait_for(delay 0) [main thread]", lambda: c.wait_for(no_delay), n(20_000)),
        ("wait_for(delay 0) [worker thread]", on_thread(lambda: c.wait_for(no_delay)), n(20_000)),
        ("wait_for_element('button')", lambda: c.wait_for_element("button"), n(10_000)),
        ("settle(quiet_ms=1) [2560x1600]", lambda: c.settle(quiet_ms=1, poll_ms=1), n(50)),
        ("shot.content_hash() [2560x1600]", shot.content_hash, n(50)),
        ("shot.annotate(observation)", lambda: shot.annotate(obs), n(50)),
        ("shot.diff(annotated)", lambda: shot.diff(annotated), n(50)),
        ("screenshot().png() [2560x1600]", shot.png, n(20)),
        ("screenshot().jpeg(80) [2560x1600]", shot.jpeg, n(20)),
        ("fit(points=True).png() [1280x800]", lambda: shot.fit(points=True).png(), n(20)),
    ]
    if np is not None:
        cases.insert(10, ("np.asarray(screenshot) [zero-copy]", lambda: np.asarray(shot), n(50_000)))
        cases.append(("shot.tobytes() [16 MB copy]", shot.tobytes, n(50)))

    print(f"computer_use {cu.__version__} on Python {sys.version.split()[0]} (mock backend)")
    print(f"{'benchmark':40} {'per call':>12}")
    print("-" * 54)
    for name, fn, number in cases:
        if isinstance(fn, on_thread):
            box: List[float] = []
            worker = threading.Thread(target=lambda f=fn.fn, k=number: box.append(measure(f, k)))
            worker.start()
            worker.join()
            per_call = box[0]
        else:
            per_call = measure(fn, number)
        ctl.clear()  # keep the mock's event log from growing without bound
        print(f"{name:40} {fmt(per_call):>12}")
    events_per_click = 3
    print("-" * 54)
    print(f"(a click records {events_per_click} mock events; the mock's mutex + Vec push is included)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
