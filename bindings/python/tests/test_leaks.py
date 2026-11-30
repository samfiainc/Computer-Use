"""Nothing accumulates across many screenshot / tree / observation round trips.

The native classes hold no references to Python objects (only `Arc`s of immutable toolkit
data), so they cannot take part in reference cycles and need no GC support; what could go
wrong is a reference leaked at the boundary (a view that never releases its exporter, an
`into_ptr` without its decref). Each iteration therefore allocates fresh, sizeable native
buffers (a cropped frame, a 300-element tree snapshot, an observation of it) so that leaking
any one object per iteration would add hundreds of megabytes, far above allocator noise.
"""

from __future__ import annotations

import gc
import os
import threading
from collections import Counter
import subprocess
import sys

import pytest

import computer_use as cu

ITERATIONS = 10_000
WARM_UP = 500
ALLOWED_GROWTH_MB = 40


def live_native_objects() -> Counter:
    """Live instances of the package's native classes (they are GC-tracked heap types)."""
    gc.collect()
    return Counter(type(o).__name__ for o in gc.get_objects()
                   if type(o).__module__ == "computer_use._native")


def rss_mb() -> float:
    """Current (not peak) resident set size of this process."""
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(os.getpid())], capture_output=True, text=True)
    return int(out.stdout.strip()) / 1024


def big_tree(n: int = 300) -> dict:
    buttons = [
        {"role": "AXButton", "id": f"mock:b{i}", "title": f"Button {i}", "actions": ["AXPress"],
         "frame": {"x": 10.0 + (i % 20) * 60, "y": 10.0 + (i // 20) * 40, "width": 50.0, "height": 30.0}}
        for i in range(n)
    ]
    window = {"role": "AXWindow", "id": "mock:w", "title": "Big",
              "frame": {"x": 0.0, "y": 0.0, "width": 1280.0, "height": 800.0}, "children": buttons}
    return {"pid": 4242, "app_name": "MockApp",
            "root": {"role": "AXApplication", "id": "mock:app", "title": "MockApp", "children": [window]}}


def one_round(computer: cu.Computer, observer: cu.Observer, i: int) -> int:
    shot = computer.screenshot().crop(i % 100, i % 50, 64, 64)  # a fresh 128x128 px buffer
    view = memoryview(shot)
    # `obj.__buffer__` is Python 3.12+ (PEP 688); the abi3 wheel is also tested on 3.11.
    flat = shot.__buffer__(0) if sys.version_info >= (3, 12) else memoryview(shot).cast("B")
    total = view[0, 0, 0] + flat[5] + view.nbytes
    del shot  # the views keep it alive

    tree = computer.tree()
    root = tree.root
    button = tree.find_one(f'button[title="Button {i % 300}"]')
    child = root[0][i % 300]
    total += len(root.children) + len(button.title) + (button == child) + hash(child) % 2

    obs = computer.observe(ocr="off", stabilize=i % 2 == 0)
    total += len(obs) + len(obs.marks[0]["label"]) + len(obs.text(budget=200))

    # An observer turn (a delta against the previous one), a one-call step through the same
    # observer, a cancellable wait, and a set-of-marks overlay with its diff and hash.
    if i % 500 == 0:
        observer.reset()
    turn = observer.observe(token_budget=200)
    token = cu.CancelToken()
    step = computer.step(settle=False, wait_for={"type": "element", "selector": "window"},
                         observe={"format": "compact", "token_budget": 100}, observer=observer,
                         cancel=token.child())
    total += turn.turn + len(turn.text) + len(turn.observation) + step["observation"]["turn"]
    total += len(step.observation.marks) + step.waited["polls"]
    crop = view.obj
    marked = crop.annotate(step.observation if i % 2 else turn.observation.overlay()[:20], thickness=2)
    diff = crop.diff(marked, tile=16)
    total += len(marked.content_hash()) + diff["changed_tiles"] + crop.same_pixels(marked)
    if i % 100 == 0:  # the settle loop compares full frames; often enough to show a leak
        settled = computer.settle(quiet_ms=1, max_wait_ms=50, poll_ms=1, cancel=token)
        total += settled.screenshot.width + settled["samples"]
    return total


@pytest.mark.skipif(sys.platform == "win32", reason="uses ps")
def test_ten_thousand_rounds_do_not_grow_memory():
    computer = cu.Computer.mock()
    computer.mock_controls.set_tree(big_tree())
    observer = computer.observer(ocr="off")
    for i in range(WARM_UP):
        one_round(computer, observer, i)
    native_before = live_native_objects()
    objects_before = len(gc.get_objects())
    rss_before = rss_mb()

    for i in range(ITERATIONS):
        one_round(computer, observer, i)

    gc.collect()
    growth = rss_mb() - rss_before
    # One leaked crop per round would be ~640 MB, one leaked tree snapshot ~1 GB.
    assert growth < ALLOWED_GROWTH_MB, f"RSS grew {growth:.1f} MiB over {ITERATIONS} rounds"
    assert live_native_objects() == native_before == Counter(Computer=1, Observer=1)
    assert threading.active_count() == 1  # the helper threads of main-thread waits are gone
    assert len(gc.get_objects()) - objects_before < 200
    assert gc.garbage == []
    assert computer.mock_controls.events() == []  # and nothing was sent as input


def test_native_objects_die_by_refcount_alone():
    """No cycles are possible through the native types, so they are freed without the
    collector, the moment the last reference goes."""
    gc.collect()
    gc.disable()
    try:
        baseline = live_native_objects_no_collect()
        computer = cu.Computer.mock()
        before = sys.getrefcount(computer)
        shot, tree, obs = computer.screenshot(), computer.tree(), computer.observe(screenshot=True)
        observer, token = computer.observer(screenshot=True), cu.CancelToken()
        turn = observer.observe()
        step = computer.step(settle={"quiet_ms": 1, "poll_ms": 1}, observe=True, observer=observer,
                             cancel=token)
        held = [shot, tree, obs, tree.root, tree.root[0], tree.walk(), computer.find("button"),
                obs.screenshot, memoryview(shot), computer.mock_controls, computer.tool_executor(),
                shot.crop(0, 0, 10, 10), computer.element_at(340, 415).refresh(),
                observer, token, token.child(), turn, turn.observation, turn.screenshot, observer.last,
                step, step.observation, step.screenshot, shot.annotate(obs),
                computer.settle(quiet_ms=1, poll_ms=1), computer.wait_for_element("button")]
        # Attribute access hands out fresh objects rather than cached back-references, and
        # children share the backend, not the Computer.
        assert tree.root is not tree.root and obs.screenshot is not obs.screenshot
        assert sys.getrefcount(computer) == before
        assert sum(live_native_objects_no_collect().values()) > sum(baseline.values()) + 10
        del shot, tree, obs, held, computer, observer, token, turn, step
        assert live_native_objects_no_collect() == baseline
    finally:
        gc.enable()


def live_native_objects_no_collect() -> Counter:
    return Counter(type(o).__name__ for o in gc.get_objects()
                   if type(o).__module__ == "computer_use._native")
