"""The pyautogui shim drives the mock exactly like pyautogui would drive the real machine."""

from __future__ import annotations

import pytest

import computer_use as cu
import computer_use.pyautogui as pyautogui


@pytest.fixture
def mock():
    computer = cu.Computer.mock()
    pyautogui.set_computer(computer)
    old = pyautogui.PAUSE
    pyautogui.PAUSE = 0
    computer.move(500, 500)  # away from the fail-safe corner
    computer.mock_controls.clear()
    yield computer
    pyautogui.PAUSE = old
    pyautogui.FAILSAFE = True
    pyautogui.set_computer(None)


def kinds(m):
    return [e["type"] for e in m.mock_controls.take_events()]


def test_size_position_onscreen(mock):
    assert pyautogui.size() == (1280, 800)
    assert pyautogui.size().width == 1280
    assert pyautogui.position() == pyautogui.Point(500, 500)
    assert pyautogui.position(x=1).x == 1
    assert pyautogui.onScreen(10, 10) and not pyautogui.onScreen(2000, 10)
    assert pyautogui.onScreen((5, 5))


def test_clicks(mock):
    pyautogui.click(100, 200)
    e = mock.mock_controls.take_events()
    assert e[0] == {"type": "mouse_move", "to": (100.0, 200.0)}
    pyautogui.click((10, 20), clicks=2, button="right")
    e = mock.mock_controls.take_events()
    assert [x["click_count"] for x in e if x["type"] == "mouse_down"] == [1, 2]
    assert e[1]["button"] == "right"
    pyautogui.click()  # at the cursor
    assert kinds(mock) == ["mouse_move", "mouse_down", "mouse_up"]
    pyautogui.doubleClick(1, 1)
    pyautogui.tripleClick(1, 1)
    pyautogui.rightClick(1, 1)
    pyautogui.middleClick(1, 1)
    pyautogui.leftClick(1, 1)
    pyautogui.click(1, 1, clicks=2, interval=0.001)
    downs = [e for e in mock.mock_controls.take_events() if e["type"] == "mouse_down"]
    assert len(downs) == 2 + 3 + 1 + 1 + 1 + 2
    pyautogui.click(x=7)  # y defaults to the current y
    assert mock.position() == (7.0, 1.0)


def test_moves_and_drags(mock):
    pyautogui.moveTo(10, 10)
    assert mock.position() == (10.0, 10.0)
    pyautogui.moveRel(5, -5)
    assert mock.position() == (15.0, 5.0)
    pyautogui.move((1, 1))
    pyautogui.moveTo(100, 100, duration=0.02)
    assert mock.position() == (100.0, 100.0)
    mock.mock_controls.clear()
    pyautogui.dragTo(200, 150)
    e = kinds(mock)
    assert e[0] == "mouse_move" and "mouse_drag" in e and e[-1] == "mouse_up"
    assert mock.position() == (200.0, 150.0)
    pyautogui.dragRel(-50, 0, button="right")
    assert mock.position() == (150.0, 150.0)
    pyautogui.drag(10, 10, mouseDownUp=False)
    assert kinds(mock)[-1] == "mouse_move"
    pyautogui.mouseDown(5, 5)
    pyautogui.mouseUp(button="secondary")
    e = mock.mock_controls.take_events()
    assert e[1]["type"] == "mouse_down" and e[-1]["button"] == "right"


def test_scroll_direction(mock):
    pyautogui.scroll(3)
    pyautogui.scroll(-2, x=10, y=10)
    pyautogui.hscroll(1)
    e = mock.mock_controls.take_events()
    assert e[0]["dy"] == -3 * pyautogui.SCROLL_STEP  # positive = up
    assert e[1]["dy"] == 2 * pyautogui.SCROLL_STEP and e[1]["at"] == (10.0, 10.0)
    assert e[2]["dx"] == pyautogui.SCROLL_STEP
    assert pyautogui.vscroll is pyautogui.scroll


def test_keyboard(mock):
    pyautogui.write("Hello")
    assert mock.mock_controls.take_events() == [{"type": "type_text", "text": "Hello"}]
    pyautogui.write("ab", interval=0.001)
    assert [e["text"] for e in mock.mock_controls.take_events()] == ["a", "b"]
    pyautogui.typewrite(["a", "enter", "left"])
    keys = [e["key"] for e in mock.mock_controls.take_events() if e["type"] == "key_down"]
    assert keys == ["a", "return", "left"]
    pyautogui.press("enter", presses=2)
    pyautogui.press(["tab", "pgdn", "ctrlleft", "del", "delete", "esc"])
    keys = [e["key"] for e in mock.mock_controls.take_events() if e["type"] == "key_down"]
    assert keys == ["return", "return", "tab", "page_down", "ctrl", "forward_delete", "delete", "escape"]
    pyautogui.hotkey("command", "shift", "4")
    e = mock.mock_controls.take_events()
    assert e[0]["key"] == "4" and e[0]["modifiers"] == ["cmd", "shift"]
    pyautogui.hotkey("ctrl", "c", interval=0.001)
    assert kinds(mock) == ["key_down", "key_down", "key_up", "key_up"]
    pyautogui.keyDown("shift")
    pyautogui.keyUp("shift")
    with pyautogui.hold(["shift", "optionleft"]):
        pyautogui.press("a")
    e = mock.mock_controls.take_events()
    assert [x["type"] for x in e][-2:] == ["key_up", "key_up"]
    assert e[-1]["key"] == "shift"
    with pytest.raises(ValueError):
        pyautogui.press("notakey")


def test_valid_keys():
    assert pyautogui.isValidKey("enter") and pyautogui.isValidKey("a")
    assert pyautogui.isValidKey("F5") and not pyautogui.isValidKey("hyper")
    assert "pgdn" in pyautogui.KEYBOARD_KEYS


def test_screenshot(mock, tmp_path):
    pytest.importorskip("PIL")
    image = pyautogui.screenshot()
    assert image.size == (2560, 1600)
    # The mock ignores the region (real backends crop); check the plumbing and the file.
    region = pyautogui.screenshot(str(tmp_path / "s.png"), region=(0, 0, 100, 50))
    assert region.mode == "RGBA"
    assert (tmp_path / "s.png").read_bytes()[:4] == b"\x89PNG"


def test_failsafe(mock):
    mock.move(0, 0)
    with pytest.raises(pyautogui.FailSafeException):
        pyautogui.click(10, 10)
    pyautogui.FAILSAFE = False
    pyautogui.click(10, 10)


def test_pause(mock):
    import time
    pyautogui.PAUSE = 0.05
    t0 = time.perf_counter()
    pyautogui.moveTo(1, 1)
    assert time.perf_counter() - t0 >= 0.05
    pyautogui.moveTo(2, 2, _pause=False)


def test_default_computer_is_lazy():
    pyautogui.set_computer(None)
    assert pyautogui._computer is None
    m = cu.Computer.mock()
    pyautogui.set_computer(m)
    assert pyautogui.get_computer() is m
    pyautogui.set_computer(None)
