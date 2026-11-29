from __future__ import annotations

import pytest

import computer_use as cu


def test_tree_shape(computer):
    tree = computer.tree()
    assert tree.pid == 4242 and tree.app_name == "MockApp" and not tree.truncated
    assert len(tree) == 4
    assert [e.role for e in tree] == ["AXApplication", "AXWindow", "AXTextField", "AXButton"]
    root = tree.root
    assert root.role == "AXApplication" and root.title == "MockApp" and root.path == "/"
    window = root[0]
    assert window.title == "Mock Window" and len(window) == 2 and window.path == "/0"
    field, ok = window.children
    assert root[-1] == window
    with pytest.raises(IndexError):
        root[5]
    assert "MockApp" in repr(tree)


def test_element_attributes(computer):
    ok = computer.find_one('button[title="OK"]')
    assert ok.id == "mock:ok" and ok.role == "AXButton" and ok.label == "OK"
    assert ok.frame == (300.0, 400.0, 80.0, 30.0) and ok.center == (340.0, 415.0)
    assert ok.enabled and not ok.focused and not ok.selected
    assert ok.actions == ["AXPress"] and ok.children == []
    assert ok.subrole is None and ok.identifier is None
    assert ok.path == "/0/1"
    field = computer.find_one("textfield")
    assert field.description == "Name" and field.value == "" and field.label == "Name"
    assert repr(ok) == '<Element AXButton "OK" id=mock:ok>'
    assert ok.to_dict()["title"] == "OK"
    assert "children" not in computer.tree().root.to_dict(recursive=False)


def test_queries(computer):
    tree = computer.tree()
    assert [e.role for e in tree.find("*")] == ["AXApplication", "AXWindow", "AXTextField", "AXButton"]
    assert tree.find_first("button").title == "OK"
    assert tree.find_first("checkbox") is None
    assert computer.find("button") == [tree.find_one("button")]
    assert computer.find_first("textfield:above(button)").role == "AXTextField"
    window = tree.root[0]
    assert window.find("button")[0].path == "/0/1"
    assert window.find_one("button").title == "OK"
    assert window.find_first("button") is not None
    best = computer.find_best("ok button")
    assert best[0][0].title == "OK" and 0 < best[0][1] <= 1
    assert tree.find_best("name field", limit=1)[0][0].role == "AXTextField"
    assert window.find_best("ok")[0][0].id == "mock:ok"
    assert tree.find_one("button").selector() == 'button[title="OK"]'
    assert [e.role for e in window.walk()] == ["AXWindow", "AXTextField", "AXButton"]
    assert len(tree.walk()) == 4


def test_query_errors(computer):
    with pytest.raises(cu.NotFoundError):
        computer.find_one("checkbox")
    with pytest.raises(cu.InvalidArgumentError) as e:
        computer.find_one("*")
    assert "ambiguous" in str(e.value)
    with pytest.raises(cu.InvalidArgumentError) as e:
        computer.find("button:enabeld")
    assert "enabled" in str(e.value)


def test_element_actions(computer, events):
    ok = computer.find_one("button")
    ok.press()
    assert events() == [{"type": "element_action", "element": "mock:ok", "action": "AXPress"}]
    with pytest.raises(cu.UnsupportedError):
        ok.press("AXShowMenu")
    field = computer.find_one("textfield")
    field.set_value("Sam")
    field.focus()
    assert [e["type"] for e in events()] == ["set_value", "focus"]
    assert field.value == ""  # the snapshot is immutable
    fresh = field.refresh()
    assert fresh.value == "Sam" and fresh.focused
    assert computer.focused_element().id == "mock:field"
    ok.click()
    assert events()[0] == {"type": "mouse_move", "to": (340.0, 415.0)}


def test_computer_element_actions(computer, events):
    computer.press("mock:ok")
    computer.set_value(computer.find_one("textfield"), "x")
    computer.focus("mock:field")
    assert [e["type"] for e in events()] == ["element_action", "set_value", "focus"]
    with pytest.raises(cu.StaleElementError):
        computer.press("mock:gone")
    with pytest.raises(ValueError):
        computer.press(42)
    assert computer.tree().root.id == "mock:app"


def test_element_without_handle(computer):
    computer.mock_controls.set_tree({
        "pid": 1, "app_name": "X", "root": {"id": None, "role": "AXGroup", "children": []}})
    root = computer.tree().root
    with pytest.raises(cu.InvalidArgumentError):
        root.press()
    with pytest.raises(cu.InvalidArgumentError):
        root.click()  # no frame
    assert root.frame is None and root.center is None


def test_element_at_and_targets(computer):
    assert computer.element_at(340, 415).id == "mock:ok"
    assert computer.element_at((310, 350)).role == "AXTextField"
    with pytest.raises(cu.NotFoundError):
        computer.element_at(5, 5)
    with pytest.raises(cu.NotFoundError):
        computer.focused_element()
    assert computer.tree("MockApp").pid == 4242
    assert computer.tree(4242, max_depth=1, max_nodes=10, visible_only=False, timeout=0.5).pid == 4242
    assert computer.tree(window=1).pid == 4242
    with pytest.raises(cu.NotFoundError):
        computer.tree("NoSuchApp")


def test_equality_and_hash(computer):
    a = computer.find_one("button")
    b = computer.tree().find_one("button")
    assert a == b and hash(a) == hash(b)
    assert len({a, b}) == 1
    assert a != computer.find_one("textfield")


def test_permission_denied(computer):
    computer.mock_controls.set_trusted(False)
    with pytest.raises(cu.PermissionDeniedError) as e:
        computer.tree()
    assert e.value.permission == "accessibility"
    assert isinstance(e.value, PermissionError)
    assert computer.permissions() == {"accessibility": False, "screen_recording": None}
