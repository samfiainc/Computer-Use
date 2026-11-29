"""The GIL is released around native calls, and the classes are safe to share across threads."""

from __future__ import annotations

import threading
import time



def _max_gap_during(call) -> tuple[float, float]:
    """Run `call` while a Python thread ticks; return (call duration, longest tick gap)."""
    ticks: list[float] = []
    stop = threading.Event()
    ready = threading.Event()

    def ticker() -> None:
        ready.set()
        while not stop.is_set():
            ticks.append(time.perf_counter())

    t = threading.Thread(target=ticker)
    t.start()
    ready.wait()
    time.sleep(0.01)
    start = time.perf_counter()
    call()
    end = time.perf_counter()
    stop.set()
    t.join()
    inside = [x for x in ticks if start <= x <= end]
    points = [start] + inside + [end]
    gap = max(b - a for a, b in zip(points, points[1:]))
    return end - start, gap


def test_gil_released_during_encode(computer):
    shot = computer.screenshot()
    # zlib level 9 on 2560x1600 takes long enough to see whether Python threads keep running.
    duration, gap = _max_gap_during(lambda: [shot.png(9) for _ in range(3)])
    assert duration > 0.05, "encode too fast to measure"
    # With the GIL held the ticker would stall for the whole call; released, it keeps going
    # (gaps are bounded by the interpreter's switch interval, 5 ms by default).
    assert gap < duration * 0.5, (duration, gap)


def test_gil_released_during_tool_execution(computer):
    tool = computer.tool_executor("anthropic", settle=0.2)
    call = {"type": "tool_use", "id": "t", "name": "left_click", "toolset_name": "computer",
            "input": {"coordinate": [10, 10]}}
    # The 0.2 s settle sleep happens inside the native call before the follow-up screenshot.
    duration, gap = _max_gap_during(lambda: tool.execute_batch([call]))
    assert duration >= 0.2
    assert gap < 0.1, (duration, gap)


def test_concurrent_use(computer):
    n_threads, per_thread = 8, 200
    errors: list[BaseException] = []

    def work(i: int) -> None:
        try:
            for j in range(per_thread):
                computer.click(i, j)
                computer.screenshot()
                computer.find("button")
        except BaseException as e:  # pragma: no cover - reported below
            errors.append(e)

    threads = [threading.Thread(target=work, args=(i,)) for i in range(n_threads)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert not errors
    downs = [e for e in computer.mock_controls.events() if e["type"] == "mouse_down"]
    assert len(downs) == n_threads * per_thread
