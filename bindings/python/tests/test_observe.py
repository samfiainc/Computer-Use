from __future__ import annotations

import json

import pytest

import computer_use as cu


def test_outline_and_formats(computer):
    obs = computer.observe()
    text = str(obs)
    assert "app: MockApp" in text
    assert '[1] textfield "Name"' in text and '[2] button "OK"' in text
    assert obs.text() == text
    for fmt in ("compact", "markdown", "json", "html"):
        assert "OK" in obs.text(fmt)
    assert "@" in obs.text(coords="point")
    r = obs.render("compact", budget=500)
    assert r["marks_total"] == 2 and r["tokens"] > 0 and "OK" in r["text"]
    with pytest.raises(cu.InvalidArgumentError):
        obs.text("yaml")
    with pytest.raises(cu.InvalidArgumentError):
        obs.text(coords="pixels")
    assert repr(obs) == '<Observation app="MockApp" marks=2>'


def test_marks(computer):
    obs = computer.observe()
    assert len(obs) == 2
    marks = obs.marks
    assert [m["index"] for m in marks] == [1, 2]
    ok = obs.mark(2)
    assert ok["label"] == "OK" and ok["id"] == "mock:ok"
    assert obs.mark(99) is None
    assert obs.find_mark("ok")["index"] == 2
    assert obs.find_mark("zzz") is None
    assert obs.click_action(2) == {"type": "press", "element": "mock:ok", "action": None}
    assert obs.app["name"] == "MockApp"
    assert obs.windows[0]["title"] == "Mock Window"
    assert obs.focused is None
    assert isinstance(obs.notes, list)
    assert obs.timings["total_us"] >= 0
    assert obs.stats["marks"] == 2
    assert obs.overlay()[0]["index"] == 1
    json.dumps(obs.to_dict())


def test_click_mark(computer, events):
    computer.observe()
    computer.click_mark(2)
    assert events() == [{"type": "element_action", "element": "mock:ok", "action": "AXPress"}]
    obs = computer.observe()
    obs.click(2)
    assert events()[0]["type"] == "element_action"
    with pytest.raises(cu.NotFoundError):
        computer.click_mark(42)
    with pytest.raises(cu.NotFoundError):
        obs.click_action(42)


def test_click_mark_needs_observation():
    with pytest.raises(cu.InvalidArgumentError):
        cu.Computer.mock().click_mark(1)


def test_screenshot_and_diff(computer):
    before = computer.observe(screenshot=True)
    assert before.screenshot is not None and before.screenshot.size == (2560, 1600)
    assert computer.observe().screenshot is None
    computer.find_one("textfield").set_value("typed")
    after = computer.observe(stabilize=True)
    assert "typed" in after.diff(before)
    assert after.delta(before)["changed"]


def test_options_and_permissions(computer):
    assert len(computer.observe(profile="full", ocr="off")) == 2
    assert len(computer.observe(profile="minimal", ocr="always", app="MockApp")) >= 2
    with pytest.raises(cu.InvalidArgumentError):
        computer.observe(profile="huge")
    with pytest.raises(cu.InvalidArgumentError):
        computer.observe(ocr="maybe")
    computer.mock_controls.set_trusted(False)
    obs = computer.observe(ocr="off")
    assert any("Accessibility" in n for n in obs.notes)
