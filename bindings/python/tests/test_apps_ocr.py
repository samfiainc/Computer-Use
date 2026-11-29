from __future__ import annotations

import pytest

import computer_use as cu


def test_apps_and_windows(computer, events):
    apps = computer.apps()
    assert apps == [{
        "pid": 4242, "name": "MockApp", "bundle_id": "com.example.MockApp",
        "path": "/Applications/MockApp.app", "active": True, "hidden": False,
    }]
    assert computer.frontmost_app()["pid"] == 4242
    windows = computer.windows()
    assert windows[0]["id"] == 1 and windows[0]["title"] == "Mock Window"
    assert windows[0]["bounds"]["width"] == 600.0
    assert computer.windows("MockApp") == windows
    assert computer.windows(1) == []


def test_app_control(computer, events):
    assert computer.launch("com.example.MockApp") == 4242
    computer.activate("mockapp")  # names match case-insensitively
    computer.activate(4242)
    computer.focus_window(1)
    computer.open("https://example.com")
    e = events()
    assert [x["type"] for x in e] == ["launch", "activate", "activate", "focus_window", "open"]
    assert e[-1]["target"] == "https://example.com"
    with pytest.raises(cu.NotFoundError):
        computer.launch("Nope")
    with pytest.raises(cu.NotFoundError):
        computer.activate("Nope")
    with pytest.raises(cu.UnsupportedError):
        computer.hide("MockApp")  # the mock does not implement hide
    with pytest.raises(cu.UnsupportedError):
        computer.unhide(4242)
    with pytest.raises(ValueError):
        computer.activate(1.5)
    computer.quit("MockApp")
    assert computer.apps() == [] and computer.windows() == []


def test_mock_setters(computer):
    computer.mock_controls.set_apps([{"pid": 1, "name": "A", "active": False, "hidden": True}])
    assert computer.apps()[0]["hidden"] is True
    computer.mock_controls.set_windows([{
        "id": 7, "pid": 1, "app_name": "A", "title": "T",
        "bounds": {"x": 0, "y": 0, "width": 10, "height": 10}, "layer": 0, "on_screen": True}])
    assert computer.windows("A")[0]["id"] == 7
    with pytest.raises(cu.InvalidArgumentError):
        computer.mock_controls.set_apps([{"nope": 1}])
    computer.mock_controls.set_screen_size(64, 40)
    assert computer.screenshot().size == (64, 40)
    computer.mock_controls.clear()
    assert computer.mock_controls.events() == []
    assert "Mock" in repr(computer.mock_controls)


def test_ocr(computer):
    regions = computer.ocr()
    assert regions == [{
        "text": "OK", "bounds": {"x": 330.0, "y": 408.0, "width": 20.0, "height": 14.0},
        "confidence": 1.0, "center": (340.0, 415.0)}]
    assert computer.ocr((0, 0, 100, 100))[0]["text"] == "OK"
    computer.mock_controls.set_text([
        {"text": "Save As…", "bounds": {"x": 0, "y": 0, "width": 10, "height": 10}, "confidence": 0.5},
        {"text": "save", "bounds": {"x": 20, "y": 0, "width": 10, "height": 10}, "confidence": 0.9},
    ])
    found = computer.find_text("save")
    assert [r["text"] for r in found] == ["save", "Save As…"]  # most confident first
    assert [r["text"] for r in computer.find_text("save", exact=True)] == ["save"]
    assert [r["text"] for r in computer.find_text("Save", case_sensitive=True)] == ["Save As…"]
    assert computer.find_text("missing") == []
    computer.click(found[0]["center"])
    assert computer.position() == (25.0, 5.0)
    with pytest.raises(cu.InvalidArgumentError):
        computer.ocr((0, 0, 0, 0))


def test_kind_and_constructors():
    assert cu.Computer.mock().kind == "mock"
    assert cu.Computer("mock").kind == "mock"
    with pytest.raises(cu.InvalidArgumentError):
        cu.Computer("quantum")
    assert repr(cu.Computer.mock()) == "<Computer kind=mock>"


def test_mock_controls_only_on_mock():
    try:
        system = cu.Computer.system()  # construction never touches the machine
    except cu.UnsupportedError:
        pytest.skip("no system backend in this build/platform")
    assert system.kind == "system"
    with pytest.raises(cu.UnsupportedError):
        system.mock_controls
