"""Values a careless or hostile caller can pass: every one must raise, none may crash,
hang, wrap around or reach the (mock) OS."""

from __future__ import annotations

import math
import signal
import subprocess
import sys
import time

import pytest

import computer_use as cu

nan, inf = math.nan, math.inf
BAD = [nan, inf, -inf]


# ----- non-finite coordinates ---------------------------------------------------------------


@pytest.mark.parametrize("v", BAD)
def test_non_finite_points_are_rejected_before_any_input(computer, v):
    calls = [
        lambda: computer.click(v, 1),
        lambda: computer.click(1, v),
        lambda: computer.click((v, 1)),
        lambda: computer.click({"x": 1, "y": v}),
        lambda: computer.double_click(v, v),
        lambda: computer.move(v, 0),
        lambda: computer.mouse_down(v, 0),
        lambda: computer.mouse_up(0, v),
        lambda: computer.drag((0, 0), (v, 1)),
        lambda: computer.drag_path([(0, 0), (1, 1), (1, v)]),
        lambda: computer.scroll(v),
        lambda: computer.scroll(1, v),
        lambda: computer.scroll(1, at=(v, 0)),
        lambda: computer.element_at(v, 0),
        lambda: computer.perform({"type": "click", "at": {"x": v, "y": 0}}),
        lambda: computer.perform({"type": "mouse_move", "to": {"x": 0, "y": v}}),
        lambda: computer.perform({"type": "drag", "path": [{"x": 0, "y": 0}, {"x": v, "y": 0}]}),
        lambda: computer.perform({"type": "scroll", "dy": v}),
        lambda: computer.perform([{"type": "click", "at": {"x": 1, "y": 1}},
                                  {"type": "mouse_down", "at": {"x": v, "y": 1}}]),
    ]
    for call in calls:
        with pytest.raises(cu.InvalidArgumentError, match="finite"):
            call()
    # Validation happens before anything is performed, including for the list whose first
    # action was fine.
    assert computer.mock_controls.events() == []
    assert computer.position() == (640.0, 400.0)


@pytest.mark.parametrize("v", BAD)
def test_non_finite_rectangles(computer, v):
    shot = computer.screenshot()
    for call in (
        lambda: computer.screenshot((v, 0, 10, 10)),
        lambda: computer.screenshot((0, 0, v, 10)),
        lambda: computer.screenshot({"x": 0, "y": 0, "width": 10, "height": v}),
        lambda: computer.ocr((0, v, 10, 10)),
        lambda: computer.find_text("OK", region=(0, 0, 10, v)),
        lambda: shot.crop(v, 0, 10, 10),
        lambda: shot.crop(0, 0, 10, v),
    ):
        with pytest.raises(cu.InvalidArgumentError, match="finite"):
            call()


def test_python_ints_too_big_for_a_float(computer):
    with pytest.raises(OverflowError):
        computer.click(10**400, 0)
    assert computer.mock_controls.events() == []


# ----- durations ----------------------------------------------------------------------------


@pytest.mark.parametrize("seconds", [nan, inf, -1.0, 1e300])
def test_durations_that_cannot_be_represented(computer, seconds):
    with pytest.raises(cu.InvalidArgumentError, match="duration"):
        computer.drag((0, 0), (5, 5), duration=seconds)
    with pytest.raises(cu.InvalidArgumentError, match="duration"):
        computer.drag_path([(0, 0), (5, 5)], duration=seconds)
    with pytest.raises(cu.InvalidArgumentError, match="settle"):
        computer.tool_executor("anthropic", settle=seconds)
    assert computer.mock_controls.events() == []


def test_tree_timeout_edge_values(computer):
    for timeout in (nan, -1, 0, 1e300, inf):
        assert len(computer.tree(timeout=timeout)) == 4


# ----- integers -----------------------------------------------------------------------------


def test_integers_out_of_range(computer):
    shot = computer.screenshot()
    for call in (
        lambda: computer.click(1, 1, clicks=-1),
        lambda: computer.click(1, 1, clicks=256),
        lambda: computer.key("a", repeat=-1),
        lambda: computer.key("a", repeat=2**32),
        lambda: computer.screenshot(window=-1),
        lambda: computer.screenshot(display=2**32),
        lambda: computer.screenshot(max_dimension=-5),
        lambda: computer.tree(max_depth=-1),
        lambda: computer.tree(max_nodes=2**40),
        lambda: computer.focus_window(-1),
        lambda: computer.find_best("ok", limit=-1),
        lambda: computer.click_mark(-1),
        lambda: shot.pixel(-1, 0),
        lambda: shot.jpeg(-1),
        lambda: shot.jpeg(256),
        lambda: shot.resize(-1, 5),
        lambda: shot.resize(2**32, 5),
        lambda: shot.fit(max_dimension=-1),
        lambda: cu.fit_size(-1, 5),
        lambda: computer.tree().root[2**70],
    ):
        with pytest.raises(OverflowError):
            call()
    with pytest.raises(cu.InvalidArgumentError):
        computer.perform({"type": "click", "count": 300})
    with pytest.raises(cu.InvalidArgumentError):
        computer.perform({"type": "wait", "ms": -1})
    with pytest.raises(cu.InvalidArgumentError):
        computer.activate(2**40)
    assert computer.mock_controls.events() == []


def test_clamped_rather_than_rejected(computer):
    shot = computer.screenshot().fit(max_dimension=64)
    assert shot.jpeg(0)[:2] == shot.jpeg(255)[:2] == b"\xff\xd8"  # quality clamps to 1..100
    computer.click(1, 1, clicks=0)  # at least one click
    assert [e["click_count"] for e in computer.mock_controls.take_events()[1:]] == [1, 1]
    computer.key("a", repeat=0)
    assert computer.mock_controls.events() == []
    assert computer.screenshot().fit(max_dimension=0).size == (1, 1)
    assert computer.screenshot().fit(max_pixels=0).size == (1, 1)
    assert cu.fit_size(0, 0, max_dimension=0, max_pixels=0) == (0, 0)


# ----- sizes that would exhaust memory or wrap around ---------------------------------------


@pytest.mark.parametrize("size", [(2**32 - 1, 2**32 - 1), (100_000, 100_000), (2**14, 2**14 + 1)])
def test_image_sizes_are_capped(computer, size):
    with pytest.raises(cu.InvalidArgumentError, match="pixels"):
        computer.screenshot().resize(*size)
    with pytest.raises(cu.InvalidArgumentError, match="pixels"):
        computer.mock_controls.set_screen_size(*size)
    assert computer.screenshot().size == (2560, 1600)


@pytest.mark.parametrize("stride", [2**63, 2**64 - 1, 2**62, 2**63 - 1, 7])
def test_stride_that_overflows_or_is_too_small(computer, stride):
    # 2**63 * (3 - 1) wraps to 0 in 64-bit arithmetic: unchecked, the 64 bytes would "fit" and
    # every later row access would be out of bounds.
    with pytest.raises(cu.InvalidArgumentError, match="cannot hold"):
        computer.mock_controls.set_screen_pixels(b"\0" * 64, 2, 3, stride=stride)
    assert computer.screenshot().size == (2560, 1600)


def test_pixel_buffer_too_short(computer):
    with pytest.raises(cu.InvalidArgumentError, match="cannot hold"):
        computer.mock_controls.set_screen_pixels(b"\0" * 23, 3, 2)
    with pytest.raises(cu.InvalidArgumentError, match="cannot hold"):
        computer.mock_controls.set_screen_pixels(b"\0" * 27, 3, 2, stride=16)
    computer.mock_controls.set_screen_pixels(b"\0" * 28, 3, 2, stride=16)
    assert computer.screenshot().size == (3, 2)


def test_token_budget_extremes(computer):
    obs = computer.observe()
    assert obs.text(budget=2**63) == obs.text(budget=2**64 - 1) == obs.text()
    assert 0 < len(obs.text(budget=0)) <= len(obs.text())
    assert obs.render(budget=2**63)["marks_shown"] == len(obs)
    with pytest.raises(OverflowError):
        obs.text(budget=-1)


# ----- nesting ------------------------------------------------------------------------------


def nested_tree(depth: int) -> dict:
    node = {"role": "AXLeaf"}
    for _ in range(depth):
        node = {"role": "AXGroup", "children": [node]}
    return {"pid": 1, "app_name": "Deep", "root": node}


def test_deep_but_reasonable_tree_works(computer):
    computer.mock_controls.set_tree(nested_tree(120))
    tree = computer.tree()
    assert len(tree) == 121 == len(tree.walk())
    assert len(tree.find("AXLeaf")) == 1
    assert tree.to_dict()["root"]["role"] == "AXGroup"
    assert tree.find_one("AXLeaf").selector()
    assert computer.observe().text()


@pytest.mark.parametrize("depth", [128, 5_000, 200_000])
def test_absurdly_deep_tree_is_rejected_not_a_stack_overflow(computer, depth):
    with pytest.raises(cu.InvalidArgumentError, match="nested"):
        computer.mock_controls.set_tree(nested_tree(depth))
    assert len(computer.tree()) == 4  # unchanged


def test_deep_tree_on_a_small_thread_stack():
    import threading

    result: list = []

    def work() -> None:
        computer = cu.Computer.mock()
        computer.mock_controls.set_tree(nested_tree(120))
        tree = computer.tree()
        result.append((len(tree), len(tree.find("AXLeaf")), len(tree.to_dict()), len(computer.observe())))

    old = threading.stack_size(512 * 1024)
    try:
        t = threading.Thread(target=work)
        t.start()
        t.join()
    finally:
        threading.stack_size(old)
    assert result == [(121, 1, 4, 1)]


def test_self_referential_containers(computer):
    loop: list = []
    loop.append(loop)
    wide: list = []
    wide.extend([wide, wide, wide])
    cyc: dict = {"type": "click"}
    cyc["at"] = cyc
    for value in (loop, wide, cyc, {"type": "drag", "path": loop}):
        with pytest.raises(cu.InvalidArgumentError, match="nested"):
            computer.perform(value)
    with pytest.raises(cu.InvalidArgumentError, match="nested"):
        computer.mock_controls.set_windows(loop)
    tool = computer.tool_executor("anthropic", settle=False)
    with pytest.raises(cu.InvalidArgumentError, match="nested"):
        tool.execute({"type": "tool_use", "id": "t", "name": "computer", "input": cyc})
    assert computer.mock_controls.events() == []


# ----- strings ------------------------------------------------------------------------------


def test_interior_nul_is_data_not_a_terminator(computer, events):
    computer.type("a\0b")
    assert events() == [{"type": "type_text", "text": "a\0b"}]
    assert computer.find('button[title="O\0K"]') == []
    with pytest.raises(cu.InvalidArgumentError, match="unknown key"):
        computer.key("a\0")
    with pytest.raises(cu.NotFoundError):
        computer.activate("Mock\0App")
    with pytest.raises(cu.ComputerUseIOError):
        cu.Computer.connect("/nonexistent/a\0b.sock")
    with pytest.raises(cu.ComputerUseIOError):
        computer.screenshot().fit(max_dimension=8).save("/nonexistent-dir/a\0b.png")


def test_lone_surrogates_are_rejected_cleanly(computer, events):
    bad = "a\ud800b"
    for call in (
        lambda: computer.type(bad),
        lambda: computer.key(bad),
        lambda: computer.hotkey("cmd", bad),
        lambda: computer.find(bad),
        lambda: computer.find_best(bad),
        lambda: computer.launch(bad),
        lambda: computer.open(bad),
        lambda: computer.set_value("mock:field", bad),
        lambda: computer.perform({"type": "type_text", "text": bad}),
        lambda: computer.find_text(bad),
    ):
        with pytest.raises((UnicodeEncodeError, cu.InvalidArgumentError)):
            call()
    assert events() == []


def test_giant_inputs(computer, events):
    text = "x" * 20_000_000
    computer.type(text)
    assert len(events()[0]["text"]) == len(text)
    with pytest.raises(cu.InvalidArgumentError):
        computer.key("cmd+" * 200_000)
    with pytest.raises(cu.InvalidArgumentError):
        computer.find("button " * 100_000 + "[")
    with pytest.raises(cu.InvalidArgumentError):
        computer.find(":has(" * 50_000 + "button" + ")" * 50_000)
    assert computer.find_best("save " * 50_000, limit=2**63 - 1) == []
    computer.perform([{"type": "key", "chord": "a"}] * 50_000)
    assert len(events()) == 100_000


def test_key_errors_say_invalid_argument_once(computer):
    with pytest.raises(cu.InvalidArgumentError) as e:
        computer.key("nosuchkey")
    assert str(e.value).count("invalid argument") == 1


# ----- KeyboardInterrupt --------------------------------------------------------------------

INTERRUPT_CHILD = """
import sys, time, computer_use as cu
c = cu.Computer.mock()
print("ready", flush=True)
start = time.monotonic()
try:
    c.perform({script})
except KeyboardInterrupt:
    print("interrupted", round(time.monotonic() - start, 2), len(c.mock_controls.events()), flush=True)
"""


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX signals")
@pytest.mark.parametrize("script, max_events", [
    ('{"type": "wait", "ms": 60000}', 0),
    ('[{"type": "key", "chord": "a"}, {"type": "wait", "ms": 60000}, {"type": "key", "chord": "b"}]', 2),
    ('[{"type": "wait", "ms": 200}] * 600', 0),
])
def test_ctrl_c_interrupts_a_long_perform(script, max_events):
    child = subprocess.Popen([sys.executable, "-c", INTERRUPT_CHILD.format(script=script)],
                             stdout=subprocess.PIPE, text=True)
    try:
        assert child.stdout.readline().strip() == "ready"
        time.sleep(0.3)
        child.send_signal(signal.SIGINT)
        out, _ = child.communicate(timeout=20)
    finally:
        child.kill()
    word, elapsed, n_events = out.split()
    assert word == "interrupted"
    assert float(elapsed) < 5.0  # not the 60 s the script asked for
    assert int(n_events) == max_events  # actions after the interrupt were not performed


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX signals")
def test_ctrl_c_interrupts_a_huge_key_repeat(computer):
    def on_alarm(signum, frame):
        raise KeyboardInterrupt

    previous = signal.signal(signal.SIGALRM, on_alarm)
    signal.setitimer(signal.ITIMER_REAL, 0.05)
    try:
        with pytest.raises(KeyboardInterrupt):
            computer.key("a", repeat=2**32 - 1)  # hours of key presses if not interrupted
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)
    pressed = len(computer.mock_controls.take_events()) // 2
    assert 0 < pressed < 2**32 - 1 and pressed % 64 == 0  # stopped at a batch boundary


def test_key_repeat_counts_are_exact(computer, events):
    for repeat in (1, 63, 64, 65, 200):
        computer.key("cmd+a", repeat=repeat)
        assert len(events()) == 2 * repeat


def test_wait_still_waits(computer):
    start = time.monotonic()
    computer.perform([{"type": "wait", "ms": 120}, {"type": "wait", "ms": 0}])
    assert 0.12 <= time.monotonic() - start < 1.0
