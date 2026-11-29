"""The GIL is released around native calls, and the classes are safe to share across threads."""

from __future__ import annotations

import threading
import time

import pytest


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
    # zlib level 9 on 2560x1600, repeated until it takes long enough to see whether Python
    # threads keep running (one encode is ~10 ms in a release build, far more in a debug one).
    def encode() -> None:
        deadline = time.perf_counter() + 0.25
        while time.perf_counter() < deadline:
            shot.png(9)

    duration, gap = _max_gap_during(encode)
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


# ----- sharing every class between threads ------------------------------------------------


def _run_threads(n: int, work) -> None:
    """Start `n` threads at once on `work(i)`; re-raise the first failure."""
    errors: list[BaseException] = []
    barrier = threading.Barrier(n)

    def runner(i: int) -> None:
        try:
            barrier.wait()
            work(i)
        except BaseException as e:  # reported below
            errors.append(e)

    threads = [threading.Thread(target=runner, args=(i,)) for i in range(n)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    if errors:
        raise errors[0]


def test_shared_screenshot_encodes_identically_from_many_threads(computer):
    shot = computer.screenshot().fit(max_dimension=400)
    png, jpeg, raw = shot.png(), shot.jpeg(70), shot.tobytes()
    seen: list[bool] = []

    def work(i: int) -> None:
        for _ in range(20):
            # Each thread has its own encoder; the frame is shared and immutable.
            ok = shot.png() == png and shot.jpeg(70) == jpeg and shot.data_url().startswith("data:")
            ok = ok and memoryview(shot).tobytes() == raw and shot.resize(50, 30).size == (50, 30)
            ok = ok and shot.crop(0, 0, 100, 100).pixel(0, 0) == shot.pixel(0, 0)
            seen.append(ok)

    _run_threads(8, work)
    assert len(seen) == 160 and all(seen)


def test_shared_tree_elements_and_observation(computer):
    tree = computer.tree()
    ok_button = tree.find_one('button[title="OK"]')
    obs = computer.observe()
    text, marks = obs.text(), obs.marks
    seen: list[bool] = []

    def work(i: int) -> None:
        for _ in range(200):
            found = tree.find_one("button")
            ok = found == ok_button and hash(found) == hash(ok_button) and found.title == "OK"
            ok = ok and len(tree.walk()) == 4 and tree.root[0][1].role == "AXButton"
            ok = ok and ok_button.selector() is not None and tree.to_dict()["pid"] == 4242
            ok = ok and obs.text() == text and obs.marks == marks and obs.diff(obs) is not None
            seen.append(ok)

    _run_threads(8, work)
    assert len(seen) == 1600 and all(seen)


def test_shared_computer_mixed_calls_while_the_mock_changes(computer):
    """Readers and writers interleave on one Computer; every result is one of the two states."""
    controls = computer.mock_controls
    small = {"pid": 7, "app_name": "Small", "root": {"role": "AXApplication", "children": []}}
    original = computer.tree().to_dict()
    sizes: set[int] = set()

    def work(i: int) -> None:
        for j in range(150):
            if i == 0:
                controls.set_tree(small if j % 2 else original)
            elif i == 1:
                controls.set_screen_size(64 + j % 2, 32)
            else:
                sizes.add(len(computer.tree()))
                obs = computer.observe(stabilize=True, ocr="off")
                if len(obs):
                    try:
                        computer.click_mark(obs.marks[0]["index"])
                    except (LookupError, ValueError):
                        pass  # another thread's observe() replaced the remembered one
                w, h = computer.screenshot().size
                assert (w, h) in {(2560, 1600), (64, 32), (65, 32)}
                computer.key("cmd+a")

    _run_threads(8, work)
    assert sizes <= {1, 4}
    keys = [e for e in controls.events() if e["type"] == "key_down"]
    assert len(keys) == 6 * 150


def test_shared_tool_executor_serialises_calls(computer):
    tool = computer.tool_executor("anthropic", settle=False, screenshot_after_actions=False)
    call = {"type": "tool_use", "id": "t", "name": "left_click", "toolset_name": "computer",
            "input": {"coordinate": [10, 10]}}

    def work(i: int) -> None:
        for _ in range(50):
            result = tool.execute(call)
            assert not result.get("is_error"), result
            assert tool.coordinate_space()["bounds"] == (0.0, 0.0, 1280.0, 800.0)

    _run_threads(8, work)
    downs = [e for e in computer.mock_controls.events() if e["type"] == "mouse_down"]
    assert len(downs) == 400


def test_objects_created_in_one_thread_are_usable_and_freed_in_another(computer):
    box: dict = {}

    def make() -> None:
        shot = computer.screenshot()
        box.update(shot=shot, view=memoryview(shot), tree=computer.tree(), obs=computer.observe(),
                   element=computer.find_one("button"), tool=computer.tool_executor(settle=False),
                   controls=computer.mock_controls)

    t = threading.Thread(target=make)
    t.start()
    t.join()
    assert box["view"].tobytes() == box["shot"].tobytes()
    assert box["element"].title == "OK" and len(box["tree"]) == 4 and len(box["obs"]) > 0
    box["element"].press()
    assert box["controls"].take_events()[-1]["type"] == "element_action"
    assert box["tool"].provider == "anthropic"
    box.clear()  # dropped on this thread, not the creating one


def test_daemon_stop_while_clients_are_connected_and_calling():
    import computer_use as cu

    daemon = cu.MockDaemon()
    remote = cu.Computer.connect(daemon.socket)
    stop = threading.Event()
    outcomes: list[str] = []

    def caller() -> None:
        while not stop.is_set():
            try:
                remote.position()
                outcomes.append("ok")
            except cu.ComputerUseError:
                outcomes.append("error")
                return

    threads = [threading.Thread(target=caller) for _ in range(4)]
    for t in threads:
        t.start()
    time.sleep(0.1)
    start = time.perf_counter()
    daemon.stop()  # must not deadlock against callers that are mid-request
    stopped_in = time.perf_counter() - start
    time.sleep(0.05)
    stop.set()
    for t in threads:
        t.join(timeout=30)
    assert not any(t.is_alive() for t in threads)
    assert stopped_in < 10 and "ok" in outcomes
    with pytest.raises(cu.ComputerUseError):
        remote.position()
