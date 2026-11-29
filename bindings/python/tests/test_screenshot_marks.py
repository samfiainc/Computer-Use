"""Screenshot.annotate / diff / content_hash / same_pixels."""

from __future__ import annotations

import math

import pytest

import computer_use as cu

MARKS = [{"rect": {"x": 300, "y": 400, "width": 80, "height": 30}, "label": "1"},
         {"rect": {"x": 300, "y": 340, "width": 200, "height": 24}, "label": "2"}]


def test_content_hash_and_same_pixels(computer):
    a, b = computer.screenshot(), computer.screenshot()
    assert a.sequence != b.sequence
    assert a.content_hash() == b.content_hash() and len(a.content_hash()) == 16
    assert a.content_hash() == a.content_hash().lower() and int(a.content_hash(), 16) >= 0
    assert a.same_pixels(b) and a.same_pixels(a)
    assert (a == b) is False and a == a  # `==` stays identity
    small = a.fit(max_dimension=64)
    assert not a.same_pixels(small) and a.content_hash() != small.content_hash()
    with pytest.raises(TypeError):
        a.same_pixels(b"pixels")


def test_annotate_draws_on_a_copy(computer):
    shot = computer.screenshot()
    before = shot.content_hash()
    marked = shot.annotate(MARKS)
    assert isinstance(marked, cu.Screenshot)
    assert (marked.size, marked.bounds, marked.format) == (shot.size, shot.bounds, shot.format)
    assert shot.content_hash() == before != marked.content_hash()
    assert marked.content_hash() == shot.annotate(MARKS).content_hash()  # deterministic
    assert shot.annotate([]).same_pixels(shot)
    styled = shot.annotate(MARKS, thickness=3, font_scale=2, fill_alpha=60,
                           palette=["#ff0000", [0, 0, 255]])
    assert styled.content_hash() not in (before, marked.content_hash())
    assert shot.annotate(MARKS, {"thickness": 3, "font_scale": 2}, fill_alpha=60,
                         palette=["#ff0000", (0, 0, 255)]).same_pixels(styled)
    # Marks may be tuples of dicts, carry extra keys, or use `index` for the label.
    assert shot.annotate(tuple(MARKS)).same_pixels(marked)
    shot.annotate([{"rect": {"x": 10, "y": 10, "width": 50, "height": 20}, "index": 7, "source": "ax"}])


def test_annotate_with_an_observation(computer):
    obs = computer.observe(ocr="off")
    shot = computer.screenshot()
    marked = shot.annotate(obs)
    assert not marked.same_pixels(shot)
    assert marked.same_pixels(shot.annotate(obs.overlay()))
    turn = computer.observer(ocr="off", screenshot=True).observe()
    assert not turn.screenshot.annotate(turn.observation).same_pixels(turn.screenshot)


def test_annotate_rejects_hostile_input(computer):
    shot = computer.screenshot().fit(max_dimension=64)
    ok = [{"rect": {"x": 0, "y": 0, "width": 1, "height": 1}}]
    for marks in ({}, [{"label": "1"}], [{"rect": {"x": 0, "y": 0, "width": 1, "height": "1"}}],
                  [{"rect": {"x": 0, "y": 0, "width": 1, "height": 1}, "label": "x" * 65}],
                  [{"rect": {"x": math.nan, "y": 0, "width": 1, "height": 1}}], [3], "marks", None, 5,
                  [{"rect": {"x": 0, "y": 0, "width": 1, "height": 1}}] * 10_001):
        with pytest.raises(cu.InvalidArgumentError):
            shot.annotate(marks)
    for style in ({"palette": []}, {"palette": ["red"]}, {"palette": [[1, 2, 300]]},
                  {"font_scale": 0}, {"fill_alpha": 256}, {"colour": 1}, {"thickness": math.inf},
                  {"thickness": -1}):
        with pytest.raises(cu.InvalidArgumentError):
            shot.annotate(ok, style)
        with pytest.raises(cu.InvalidArgumentError):
            shot.annotate(ok, **style)
    with pytest.raises(TypeError):
        shot.annotate([object()])
    with pytest.raises(OverflowError):
        shot.annotate(ok, font_scale=2**80)
    # Far outside the image, huge, or a huge label number: clipped, not a crash.
    shot.annotate([{"rect": {"x": 1e300, "y": -1e300, "width": 1e300, "height": 1e300}, "label": 2**63}])
    shot.annotate(ok, thickness=1e9)


def test_diff(computer):
    shot = computer.screenshot()
    same = shot.diff(computer.screenshot())
    assert same == {"identical": True, "changed_fraction": 0.0, "changed_tiles": 0,
                    "total_tiles": same["total_tiles"], "rects": [], "bounding": None, "bounds": None}
    assert type(same) is dict
    marked = shot.annotate(MARKS)
    diff = shot.diff(marked)
    assert diff["identical"] is False and 0 < diff["changed_fraction"] < 0.1
    # Pixels for `bounding`, points for `bounds` (the mock display is 2x).
    assert diff["bounds"]["width"] == diff["bounding"]["width"] / 2
    assert diff["bounds"]["x"] <= 300 and diff["bounds"]["y"] <= 340
    coarse = shot.diff(marked, tile=64, max_rects=1)
    assert len(coarse["rects"]) == 1 and coarse["total_tiles"] < diff["total_tiles"]
    assert shot.diff(marked, {"tile": 64}, max_rects=1) == coarse
    assert shot.diff(marked, tolerance=255)["identical"] is True


def test_diff_rejects_hostile_input(computer):
    shot = computer.screenshot().fit(max_dimension=64)
    for options in ({"tile": 0}, {"tolerance": 256}, {"max_rects": 0}, {"tiles": 1},
                    {"merge_slack": math.nan}, {"tile": 2**40}, {"tile": 1.5}):
        with pytest.raises(cu.InvalidArgumentError):
            shot.diff(shot, options)
    with pytest.raises(cu.InvalidArgumentError):  # different sizes
        shot.diff(computer.screenshot())
    with pytest.raises(TypeError):
        shot.diff(None)
    with pytest.raises(TypeError):
        shot.diff(shot, object())
    empty = computer.screenshot().crop(0, 0, 10, 10).fit(max_dimension=0)
    assert empty.size == (1, 1) and empty.diff(empty)["identical"] is True
