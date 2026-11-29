from __future__ import annotations

import pytest

import computer_use as cu


def kinds(evts):
    return [e["type"] for e in evts]


def test_click_variants(computer, events):
    computer.click(10, 20)
    e = events()
    assert kinds(e) == ["mouse_move", "mouse_down", "mouse_up"]
    assert e[0]["to"] == (10.0, 20.0)
    assert e[1]["button"] == "left" and e[1]["click_count"] == 1

    computer.double_click((5, 6))
    e = events()
    assert [x.get("click_count") for x in e if x["type"] == "mouse_down"] == [1, 2]

    computer.triple_click({"x": 1, "y": 2})
    assert len([x for x in events() if x["type"] == "mouse_up"]) == 3

    computer.right_click(1, 1)
    assert events()[1]["button"] == "right"
    computer.middle_click(1, 1)
    assert events()[1]["button"] == "middle"
    computer.click(1, 1, button="back")
    assert events()[1]["button"] == "button3"


def test_click_at_cursor_and_modifiers(computer, events):
    computer.move(100, 50)
    events()
    computer.click(modifiers="cmd+shift")
    e = events()
    assert e[0] == {"type": "mouse_move", "to": (100.0, 50.0)}
    assert e[1]["modifiers"] == ["cmd", "shift"]
    computer.click(3, 4, clicks=2, modifiers=["alt"])
    e = events()
    assert e[1]["modifiers"] == ["alt"] and kinds(e).count("mouse_down") == 2


def test_click_element(computer, events):
    ok = computer.find_one('button[title="OK"]')
    computer.click(ok)
    assert events()[0]["to"] == (340.0, 415.0)


def test_position_and_size(computer):
    computer.move((12.5, 30))
    assert computer.position() == (12.5, 30.0)
    assert computer.size() == (1280.0, 800.0)
    d = computer.displays()
    assert d[0]["is_main"] and d[0]["scale"] == 2.0
    assert d[0]["bounds"] == {"x": 0.0, "y": 0.0, "width": 1280.0, "height": 800.0}


def test_drag(computer, events):
    computer.drag((0, 0), (10, 10))
    e = events()
    assert kinds(e) == ["mouse_move", "mouse_down", "mouse_drag", "mouse_up"]
    assert e[-1]["at"] == (10.0, 10.0)
    computer.drag_path([(0, 0), (5, 5), (9, 9)], button="right")
    e = events()
    assert kinds(e).count("mouse_drag") == 2 and e[1]["button"] == "right"
    with pytest.raises(cu.InvalidArgumentError):
        computer.drag((0, 0), (1, 1), duration=-1)


def test_mouse_down_up(computer, events):
    computer.mouse_down(5, 5)
    computer.mouse_up(6, 6, button="right")
    e = events()
    assert kinds(e) == ["mouse_move", "mouse_down", "mouse_drag", "mouse_up"]
    assert e[-1]["button"] == "right"


def test_scroll(computer, events):
    computer.scroll(120)
    computer.scroll(dx=-30, at=(5, 5))
    e = events()
    assert e[0] == {"type": "scroll", "at": None, "dx": 0.0, "dy": 120.0}
    assert e[1]["at"] == (5.0, 5.0) and e[1]["dx"] == -30.0


def test_keyboard(computer, events):
    computer.type("héllo")
    assert events() == [{"type": "type_text", "text": "héllo"}]

    computer.key("cmd+c")
    e = events()
    assert kinds(e) == ["key_down", "key_up"]
    assert e[0]["key"] == "c" and e[0]["modifiers"] == ["cmd"]

    computer.key("Return", repeat=3)
    assert kinds(events()) == ["key_down", "key_up"] * 3

    computer.hotkey("command", "shift", "4")
    e = events()
    assert len(e) == 2 and e[0]["key"] == "4" and e[0]["modifiers"] == ["cmd", "shift"]

    computer.hotkey("a", "b")
    e = events()
    assert [(x["type"], x["key"]) for x in e] == [
        ("key_down", "a"), ("key_down", "b"), ("key_up", "b"), ("key_up", "a")]

    computer.key_down("shift")
    computer.key_up("shift")
    assert kinds(events()) == ["key_down", "key_up"]
    computer.release_all()


def test_bad_arguments(computer):
    with pytest.raises(cu.InvalidArgumentError) as e:
        computer.key("hyper+x")
    assert isinstance(e.value, ValueError) and e.value.code == "invalid_argument"
    with pytest.raises(ValueError):
        computer.click(1, 1, button="sideways")
    with pytest.raises(ValueError):
        computer.click(1, 1, modifiers="cmd+q")
    with pytest.raises(ValueError):
        computer.click("nowhere")
    with pytest.raises(ValueError):
        computer.hotkey()
    with pytest.raises(TypeError):
        computer.type(123)


def test_perform(computer, events):
    computer.perform({"type": "click", "at": {"x": 1, "y": 2}})
    assert kinds(events()) == ["mouse_move", "mouse_down", "mouse_up"]
    computer.perform([
        {"type": "type_text", "text": "x"},
        {"type": "key", "chord": "cmd+a"},
        {"type": "press", "element": "mock:ok"},
    ])
    assert kinds(events()) == ["type_text", "key_down", "key_up", "element_action"]
    with pytest.raises(cu.InvalidArgumentError):
        computer.perform({"type": "teleport"})


def test_context_manager(computer, events):
    with computer as c:
        c.click(1, 1)
    assert kinds(events())[:3] == ["mouse_move", "mouse_down", "mouse_up"]
