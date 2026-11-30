"""settle, act_and_settle, wait_for and its helpers, step, the stateful observer."""

from __future__ import annotations

import json
import math
import threading
import time

import pytest

import computer_use as cu

QUICK = {"quiet_ms": 5, "max_wait_ms": 500, "reaction_window_ms": 0, "poll_ms": 1}
OK = 'button[title="OK"]'


def tree(*buttons: str) -> dict:
    kids = [{"id": "t:name", "role": "AXTextField", "description": "Name", "value": "",
             "frame": {"x": 300, "y": 340, "width": 200, "height": 24}}]
    kids += [{"id": f"t:{t.lower()}", "role": "AXButton", "title": t, "actions": ["AXPress"],
              "frame": {"x": 300 + 100 * i, "y": 400, "width": 80, "height": 30}}
             for i, t in enumerate(buttons)]
    window = {"id": "t:window", "role": "AXWindow", "title": "Mock Window",
              "frame": {"x": 200, "y": 200, "width": 600, "height": 400}, "children": kids}
    return {"pid": 4242, "app_name": "MockApp",
            "root": {"id": "t:app", "role": "AXApplication", "title": "MockApp", "children": [window]}}


# ----- settle ------------------------------------------------------------------------------------


def test_settle_reports_a_still_screen(computer):
    report = computer.settle(**QUICK)
    assert type(report) is cu.SettleReport and isinstance(report, dict)
    assert report["outcome"] == report.outcome == "stable"
    assert report["changed"] is False and report["elapsed_ms"] >= 5
    assert isinstance(report.screenshot, cu.Screenshot) and report.screenshot.size == (2560, 1600)
    assert report.observation is None
    # A plain JSON report: serialisable as is, and `.report` is a plain dict of it.
    assert json.loads(json.dumps(report)) == report.report and type(report.report) is dict
    assert "screenshot" not in report
    with pytest.raises(AttributeError):
        report.no_such_key
    assert computer.mock_controls.events() == []


def test_settle_options_as_a_dict_keywords_or_both(computer):
    assert computer.settle(QUICK).outcome == "stable"
    assert computer.settle(QUICK, region=(0, 0, 100, 100), masks=[(0, 0, 5, 5)]).outcome == "stable"
    assert computer.settle({"quiet_ms": 60_000}, **QUICK).outcome == "stable"  # keywords win
    assert computer.settle(dict(QUICK, quiet_ms=None)).outcome == "stable"     # None = default
    timed_out = computer.settle(quiet_ms=60_000, max_wait_ms=30, poll_ms=1)
    assert timed_out.outcome == "timeout" and timed_out.elapsed_ms >= 30


def test_settle_sees_the_screen_change(computer):
    mock = computer.mock_controls
    mock.set_screen_size(64, 48)

    def repaint() -> None:
        time.sleep(0.03)
        mock.set_screen_pixels(bytes([200]) * (64 * 48 * 4), 64, 48)

    painter = threading.Thread(target=repaint)
    painter.start()
    report = computer.settle(quiet_ms=150, max_wait_ms=3000, poll_ms=2)
    painter.join()
    assert report.outcome == "stable" and report.changed is True
    assert report.changed_bounds == {"x": 0.0, "y": 0.0, "width": 1280.0, "height": 800.0}
    assert report.screenshot.pixel(0, 0) == (200, 200, 200, 200)


def test_act_and_settle(computer):
    report = computer.act_and_settle(
        [{"type": "click", "at": {"x": 340, "y": 415}}, {"type": "type_text", "text": "hi"}], QUICK)
    assert (report.effect, report.performed) == ("no_change", 2)
    assert report["settle"]["outcome"] == "stable" and report.screenshot is not None
    events = computer.mock_controls.take_events()
    assert [e["type"] for e in events] == ["mouse_move", "mouse_down", "mouse_up", "type_text"]
    # One action dict works too.
    assert computer.act_and_settle({"type": "key", "chord": "tab"}, **QUICK).performed == 1
    assert computer.act_and_settle([], QUICK).performed == 0


def test_bad_options_cost_no_input(computer):
    action = [{"type": "type_text", "text": "never"}]
    for bad in ({"quiet": 5}, {"quiet_ms": -1}, {"region": {"x": 0}}, {"quiet_ms": "5"}, 7,
                {"quiet_ms": math.nan}, {"masks": [1]}, {"capture": {"max_dimension": -1}}):
        with pytest.raises(cu.InvalidArgumentError):
            computer.act_and_settle(action, bad)
    with pytest.raises(cu.InvalidArgumentError):
        computer.act_and_settle(action, typo_ms=5)
    with pytest.raises(cu.InvalidArgumentError):
        computer.act_and_settle([{"type": "teleport"}], QUICK)
    with pytest.raises(cu.InvalidArgumentError):
        computer.act_and_settle([{"type": "click", "at": {"x": math.inf, "y": 0}}], QUICK)
    assert computer.mock_controls.events() == []


def test_a_failing_action_stops_the_batch(computer):
    with pytest.raises(cu.StaleElementError):
        computer.act_and_settle([{"type": "type_text", "text": "a"},
                                 {"type": "press", "element": "gone"},
                                 {"type": "type_text", "text": "b"}], QUICK)
    assert [e["text"] for e in computer.mock_controls.events()] == ["a"]


# ----- wait_for ----------------------------------------------------------------------------------


def test_wait_for_conditions(computer):
    found = computer.wait_for({"type": "element", "selector": OK, "state": "enabled"}, timeout=0.5)
    assert type(found) is cu.WaitReport
    assert found.value["role"] == "AXButton" and found.polls == 1 and found.elapsed_ms >= 0
    assert computer.wait_for({"type": "window", "title": "mock"}, timeout=0.5).value["title"] == "Mock Window"
    app = computer.wait_for({"type": "app", "name": "MockApp", "state": "frontmost"}, timeout=0.5)
    assert app.value["pid"] == 4242
    assert computer.wait_for({"type": "text", "text": "ok", "region": (0, 0, 1280, 800)},
                             timeout=0.5).value["text"] == "OK"
    with pytest.raises(cu.TimedOutError):  # rectangle tuples work in conditions too
        computer.wait_for({"type": "screen_change", "region": [0, 0, 64, 64], "masks": [(0, 0, 8, 8)]},
                          timeout=0.02, poll=0.001)
    with pytest.raises(cu.TimedOutError):
        computer.step(settle=False, wait=0.02,
                      wait_for={"type": "screen_change", "region": (0, 0, 64, 64)})
    gone = computer.wait_for({"type": "element", "selector": "slider", "state": "gone"}, timeout=0.5)
    assert gone.value is None
    delay = computer.wait_for({"type": "delay", "ms": 20})
    assert delay.elapsed_ms >= 19 and delay.polls == 0
    assert computer.mock_controls.events() == []


def test_wait_for_times_out_with_the_seconds_waited(computer):
    start = time.perf_counter()
    with pytest.raises(cu.TimedOutError) as info:
        computer.wait_for({"type": "element", "selector": "slider"}, timeout=0.05, poll=0.001)
    assert 0.04 < time.perf_counter() - start < 1.0
    assert isinstance(info.value, TimeoutError) and info.value.code == "timeout"
    assert 0.04 < info.value.seconds < 1.0
    # The raw option names are accepted as well.
    with pytest.raises(cu.TimedOutError):
        computer.wait_for({"type": "focus_change"}, options={"timeout_ms": 20, "poll_ms": 1})
    with pytest.raises(cu.TimedOutError):  # `timeout=` overrides the dict
        computer.wait_for({"type": "focus_change"}, options={"timeout_ms": 60_000}, timeout=0.02)


def test_wait_for_really_waits_for_the_condition(computer):
    mock = computer.mock_controls

    def add_button() -> None:
        time.sleep(0.05)
        mock.set_tree(tree("OK", "Done"))

    worker = threading.Thread(target=add_button)
    worker.start()
    found = computer.wait_for_element('button[title="Done"]', timeout=5, poll=0.002)
    worker.join()
    assert found.value["title"] == "Done" and found.polls > 1 and found.elapsed_ms >= 40


def test_wait_helpers(computer):
    assert computer.wait_for_element(OK).value["title"] == "OK"
    assert computer.wait_for_element(OK, "enabled", timeout=0.2).polls == 1
    assert computer.wait_for_element("slider", "gone", timeout=0.2).value is None
    field = computer.find_one("textfield")
    assert computer.wait_for_element(field, timeout=0.2).value["id"] == field.id
    assert computer.wait_for_element("textfield", "value", value={"exact": ""}, timeout=0.2).value
    with pytest.raises(cu.TimedOutError):
        computer.wait_for_element("textfield", "value", value="sam", timeout=0.02, poll=0.001)
    with pytest.raises(cu.InvalidArgumentError):
        computer.wait_for_element(OK, "sleepy")
    with pytest.raises(cu.InvalidArgumentError):
        computer.wait_for_element(42)

    assert computer.wait_for_text("ok", timeout=0.2).value["text"] == "OK"
    assert computer.wait_for_text("OK", exact=True, region=(0, 0, 1280, 800), timeout=0.2).value
    assert computer.wait_for_text("Submit", gone=True, timeout=0.2).value is None
    with pytest.raises(cu.TimedOutError):
        computer.wait_for_text("o", exact=True, timeout=0.02, poll=0.001)
    with pytest.raises(cu.InvalidArgumentError):
        computer.wait_for_text("ok", region=(0, 0, math.nan, 1))

    assert computer.wait_for_window("mock", timeout=0.2).value["title"] == "Mock Window"
    assert computer.wait_for_window(app="MockApp", state="frontmost", timeout=0.2).value
    assert computer.wait_for_window("Nope", exact=True, state="gone", timeout=0.2).value is None
    with pytest.raises(cu.TimedOutError):
        computer.wait_for_window("mock", exact=True, timeout=0.02, poll=0.001)
    assert computer.mock_controls.events() == []


def test_malformed_conditions_raise_before_waiting(computer):
    start = time.perf_counter()
    for bad in ({"type": "element"}, {"type": "element", "selector": "button", "id": "x"},
                {"type": "element", "selector": "button["}, {"type": "window", "title": 3},
                {"type": "app"}, {"type": "text"}, {"type": "delay"}, {"type": "nope"}, {},
                {"type": "delay", "ms": math.nan}, {"type": "delay", "ms": 1e30}, "element", None, 3):
        with pytest.raises(cu.InvalidArgumentError):
            computer.wait_for(bad, timeout=30)
    for timeout in (math.nan, math.inf, -1, 1e30):
        with pytest.raises(cu.InvalidArgumentError):
            computer.wait_for({"type": "delay", "ms": 1}, timeout=timeout)
        with pytest.raises(cu.InvalidArgumentError):
            computer.wait_for({"type": "delay", "ms": 1}, poll=timeout)
    with pytest.raises(cu.InvalidArgumentError):
        computer.wait_for({"type": "delay", "ms": 1}, options={"timeout": 1})
    with pytest.raises(TypeError):
        computer.wait_for({"type": "delay", "ms": 1}, timeout="soon")
    with pytest.raises(TypeError):
        computer.wait_for({"type": "delay", "ms": 1}, cancel=object())
    with pytest.raises(TypeError):
        computer.wait_for({"type": object()})
    with pytest.raises(TypeError):
        computer.wait_for({1: 2})
    with pytest.raises(OverflowError):
        computer.wait_for({"type": "delay", "ms": 2**70})
    assert time.perf_counter() - start < 2


def test_deeply_nested_and_cyclic_options_are_refused(computer):
    deep: dict = {}
    cursor = deep
    for _ in range(100_000):
        cursor["a"] = {}
        cursor = cursor["a"]
    cyclic: list = []
    cyclic.append(cyclic)
    for call in (lambda: computer.settle(deep), lambda: computer.settle(masks=cyclic),
                 lambda: computer.wait_for(deep), lambda: computer.step(request=deep),
                 lambda: computer.step(observe=deep), lambda: computer.observer(deep),
                 lambda: computer.screenshot().annotate(cyclic),
                 lambda: computer.screenshot().annotate([], palette=cyclic)):
        with pytest.raises(cu.InvalidArgumentError, match="nested"):
            call()


def test_the_gil_is_released_while_waiting(computer):
    ticks = 0
    stop = threading.Event()

    def ticker() -> None:
        nonlocal ticks
        while not stop.is_set():
            ticks += 1
            time.sleep(0.001)

    thread = threading.Thread(target=ticker)
    thread.start()
    before = ticks
    computer.wait_for({"type": "delay", "ms": 200})
    during = ticks - before
    stop.set()
    thread.join()
    # With the GIL held it would be 0 or 1. Hosted runners round `sleep(0.001)` up to several
    # milliseconds, so the ideal ~200 ticks can be as few as ~35 there; 10 still separates the cases.
    assert during > 10, during


# ----- step --------------------------------------------------------------------------------------


def test_step_acts_settles_waits_and_observes(computer):
    result = computer.step(
        [{"type": "click", "at": {"x": 340, "y": 415}}, {"type": "type_text", "text": "hi"}],
        settle=QUICK, wait_for={"type": "element", "selector": OK}, wait=0.2,
        observe={"format": "outline", "options": {"ocr": "off"}})
    assert type(result) is cu.StepResult
    assert (result.performed, result.effect) == (2, "no_change")
    assert result["settle"]["outcome"] == "stable" and result.waited["polls"] == 1
    assert 'button "OK"' in result["observation"]["text"]
    assert isinstance(result.observation, cu.Observation) and len(result.observation) == 2
    assert isinstance(result.screenshot, cu.Screenshot)
    assert json.loads(json.dumps(result)) == result.report
    assert len(computer.mock_controls.take_events()) == 4
    # The step's observation is the one click_mark() acts on.
    computer.click_mark(2)
    assert computer.mock_controls.take_events() == [
        {"element": "mock:ok", "action": "AXPress", "type": "element_action"}]


def test_step_defaults_and_stage_switches(computer):
    blind = computer.step({"type": "key", "chord": "tab"}, settle=False)
    assert blind.report == {"performed": 1, "effect": "performed", "settle": None, "waited": None,
                            "observation": None}
    assert blind.observation is None and blind.screenshot is None
    nothing = computer.step(settle=False)
    assert nothing.performed == 0
    settled = computer.step(settle=QUICK)
    assert settled.effect == "no_change" and settled.screenshot is not None
    looked = computer.step(settle=False, observe=True)
    assert looked.observation is not None and looked["observation"]["full"] is True
    as_request = computer.step(request={"actions": [{"type": "type_text", "text": "x"}],
                                        "settle": False, "wait_for": {"type": "delay", "ms": 1}})
    assert as_request.performed == 1 and as_request.waited["value"] is None
    with pytest.raises(cu.TimedOutError):
        computer.step(settle=False, wait_for={"type": "element", "selector": "slider"},
                      wait={"timeout_ms": 20, "poll_ms": 1})


def test_step_validates_everything_before_the_first_action(computer):
    action = [{"type": "type_text", "text": "never"}]
    for kwargs in ({"settle": {"quiet": 1}}, {"settle": 3}, {"observe": {"format": "pdf"}},
                   {"observe": {"options": {"ocr": 1}}}, {"observe": 3},
                   {"wait": math.nan}, {"wait": -1}, {"settle": {"quiet_ms": math.nan}}):
        with pytest.raises(cu.InvalidArgumentError):
            computer.step(action, **kwargs)
    with pytest.raises(cu.InvalidArgumentError):
        computer.step(request={"actions": action, "observ": True})
    with pytest.raises(cu.InvalidArgumentError):
        computer.step(request=[])
    with pytest.raises(cu.InvalidArgumentError):  # either form, not both
        computer.step(action, request={"settle": False})
    with pytest.raises(cu.InvalidArgumentError):
        computer.step([{"type": "teleport"}])
    with pytest.raises(cu.InvalidArgumentError):
        computer.step(request={"actions": [{"type": "scroll", "dy": 1, "at": {"x": math.inf, "y": 0}}],
                               "settle": False})
    with pytest.raises(TypeError):
        computer.step(action, observer=object())
    with pytest.raises(TypeError):
        computer.step(action, bogus=True)
    observer = computer.observer()
    with pytest.raises(cu.InvalidArgumentError):  # the observer has its own observe options
        computer.step(action, observer=observer, observe={"options": {"ocr": "off"}})
    assert computer.mock_controls.events() == []


def test_step_stops_at_a_failing_action(computer):
    with pytest.raises(cu.StaleElementError):
        computer.step([{"type": "type_text", "text": "once"}, {"type": "press", "element": "gone"},
                       {"type": "type_text", "text": "never"}], settle=False)
    assert [e["text"] for e in computer.mock_controls.events()] == ["once"]


# ----- the stateful observer ---------------------------------------------------------------------


def test_observer_turns_deltas_and_reset(computer):
    mock = computer.mock_controls
    observer = computer.observer(ocr="off")
    assert observer.turns == 0 and observer.last is None

    first = observer.observe()
    assert type(first) is cu.Turn
    assert (first.turn, first.full, first.delta, first.marks) == (1, True, None, [1, 2])
    assert 'button "OK"' in first.text and str(first) == first.text and first.tokens > 0
    assert isinstance(first.observation, cu.Observation) and first.screenshot is None

    second = observer.observe()
    assert (second.turn, second.full, second.text) == (2, False, "no changes\n")
    assert second.delta["unchanged"] == 2

    mock.set_tree(tree("OK", "Cancel"))
    third = observer.observe(format="compact")
    assert third.marks == [1, 2, 3] and third.text == '+ [3] button "Cancel"\n'
    assert third.delta["appeared"][0]["label"] == "Cancel"

    # Numbers stay with their element; a retired number is not reused.
    mock.set_tree(tree("Cancel", "Apply"))
    fourth = observer.observe({"format": "compact"})
    assert fourth.marks == [1, 3, 4] and observer.turns == 4
    assert [m["label"] for m in observer.last.marks] == ["Name", "Cancel", "Apply"]

    # click_mark() and the turn's observation both act on the stable numbers.
    computer.click_mark(3)
    fourth.observation.click(4)
    assert [e["element"] for e in mock.take_events()] == ["t:cancel", "t:apply"]

    observer.reset()
    assert observer.turns == 0 and observer.last is None
    again = observer.observe()
    assert (again.turn, again.full, again.marks) == (1, True, [1, 2, 3])
    assert repr(observer) == "<Observer turns=1>"


def test_observer_options(computer):
    observer = computer.observer({"ocr": "off"}, screenshot=True)
    turn = observer.observe(token_budget=12)
    assert isinstance(turn.screenshot, cu.Screenshot) and turn.observation.screenshot is not None
    assert "more elements" in turn.text and turn.tokens < turn.observation.render()["tokens"]
    observer.set_options(screenshot=False)
    assert observer.observe().screenshot is None
    for bad in ({"ocr": "sometimes"}, {"max_windows": -1}, [], 3):
        with pytest.raises(cu.InvalidArgumentError):
            computer.observer(bad)
    with pytest.raises(cu.InvalidArgumentError):
        computer.observer(ocr=math.nan)
    with pytest.raises(cu.InvalidArgumentError):
        observer.set_options(ocr="sometimes")
    for bad in ({"format": "pdf"}, {"token_budget": -1}, {"max_label": math.inf}, 3):
        with pytest.raises(cu.InvalidArgumentError):
            observer.observe(bad)
    assert observer.observe(token_budget=2**64 - 1).turn == 3  # clamped, not an overflow


def test_observer_through_step(computer):
    observer = computer.observer(ocr="off")
    first = computer.step(settle=False, observe=True, observer=observer)
    computer.mock_controls.set_tree(tree("OK", "Later"))
    second = computer.step({"type": "press", "element": "t:ok"}, settle=QUICK, observe=True,
                           observer=observer)
    assert (first["observation"]["turn"], second["observation"]["turn"]) == (1, 2)
    assert second["observation"]["marks"] == [1, 2, 3] and observer.turns == 2
    assert second["observation"]["full"] is False and second.observation is not None


def test_observer_is_thread_safe(computer):
    observer = computer.observer(ocr="off")
    turns: list = []

    def work() -> None:
        for _ in range(25):
            turns.append(observer.observe().turn)
            observer.turns, observer.last

    threads = [threading.Thread(target=work) for _ in range(8)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert sorted(turns) == list(range(1, 201)) and observer.turns == 200


def test_one_shot_observe_and_render_options(computer):
    obs = computer.observe(options={"ocr": "off", "max_windows": 1})
    assert len(obs) == 2
    assert obs.text(options={"format": "compact"}) == obs.text("compact")
    assert obs.text(options={"coords": "point"}) == obs.text(coords="point")
    assert obs.text("compact", options={"format": "markdown"}) == obs.text("markdown")
    assert obs.render(options={"token_budget": 12}) == obs.render(budget=12) != obs.render()
    assert obs.render(budget=500, options={"token_budget": 12}) == obs.render(budget=12)
    assert computer.observe(screenshot=True, options={"screenshot": False}).screenshot is None
    for bad in ({"format": "pdf"}, {"max_label": "long"}, 3):
        with pytest.raises(cu.InvalidArgumentError):
            obs.text(options=bad)
    for bad in ({"ocr": "sometimes"}, {"tree": {"max_depth": -1}}, 3):
        with pytest.raises(cu.InvalidArgumentError):
            computer.observe(options=bad)


def test_key_events_can_carry_modifier_flags(computer):
    computer.key_down("a", modifiers="shift")
    computer.key_up("a", modifiers=["shift", "cmd"])
    computer.key_down("b")
    assert [(e["type"], e["key"], e["modifiers"]) for e in computer.mock_controls.take_events()] == [
        ("key_down", "a", ["shift"]), ("key_up", "a", ["cmd", "shift"]), ("key_down", "b", [])]
    with pytest.raises(cu.InvalidArgumentError):
        computer.key_down("a", modifiers="return")


def test_clicks_are_single_double_or_triple(computer):
    for clicks in (1, 2, 3):
        computer.click(1, 1, clicks=clicks)
    downs = [e["click_count"] for e in computer.mock_controls.take_events() if e["type"] == "mouse_down"]
    assert downs == [1, 1, 2, 1, 2, 3]
    with pytest.raises(cu.InvalidArgumentError):
        computer.click(1, 1, clicks=4)
    assert computer.mock_controls.take_events() == []
