"""The mock's recorded-event accessors: the published flat shape and the canonical one."""

from __future__ import annotations

import json

import computer_use as cu


def drive(c: cu.Computer) -> None:
    c.click(10, 20, modifiers="cmd+shift", button="right")
    c.scroll(5, at=(1, 2))
    c.scroll(1)
    c.key("cmd+a")
    c.type("hi")
    c.drag((0, 0), (5, 5), button="back")
    c.press("mock:ok")
    c.set_value("mock:field", "v")
    c.focus("mock:field")
    c.launch("MockApp")
    c.activate(4242)
    c.focus_window(1)
    c.open("https://example.com")
    c.quit(4242)


# The shape `events()` / `take_events()` have always had, key order included. Published: do not
# change it (the canonical shape below is the one shared with the other bindings).
LEGACY = (
    "[{'to': (10.0, 20.0), 'type': 'mouse_move'}, "
    "{'at': (10.0, 20.0), 'button': 'right', 'click_count': 1, 'modifiers': ['cmd', 'shift'], 'type': 'mouse_down'}, "
    "{'at': (10.0, 20.0), 'button': 'right', 'click_count': 1, 'modifiers': ['cmd', 'shift'], 'type': 'mouse_up'}, "
    "{'at': (1.0, 2.0), 'dx': 0.0, 'dy': 5.0, 'type': 'scroll'}, "
    "{'at': None, 'dx': 0.0, 'dy': 1.0, 'type': 'scroll'}, "
    "{'key': 'a', 'modifiers': ['cmd'], 'type': 'key_down'}, "
    "{'key': 'a', 'modifiers': ['cmd'], 'type': 'key_up'}, "
    "{'text': 'hi', 'type': 'type_text'}, "
    "{'to': (0.0, 0.0), 'type': 'mouse_move'}, "
    "{'at': (0.0, 0.0), 'button': 'button3', 'click_count': 1, 'modifiers': [], 'type': 'mouse_down'}, "
    "{'to': (5.0, 5.0), 'button': 'button3', 'type': 'mouse_drag'}, "
    "{'at': (5.0, 5.0), 'button': 'button3', 'click_count': 1, 'modifiers': [], 'type': 'mouse_up'}, "
    "{'element': 'mock:ok', 'action': 'AXPress', 'type': 'element_action'}, "
    "{'element': 'mock:field', 'value': 'v', 'type': 'set_value'}, "
    "{'element': 'mock:field', 'type': 'focus'}, "
    "{'app': 'MockApp', 'type': 'launch'}, "
    "{'pid': 4242, 'type': 'activate'}, "
    "{'window': 1, 'type': 'focus_window'}, "
    "{'target': 'https://example.com', 'type': 'open'}, "
    "{'pid': 4242, 'type': 'quit'}]"
)

# `cu_core::mock::InputEvent`'s serde form: {"event": <snake_case variant>, "data": <payload>}.
CANONICAL = json.loads("""[
 {"event": "mouse_move", "data": {"x": 10.0, "y": 20.0}},
 {"event": "mouse_down", "data": {"at": {"x": 10.0, "y": 20.0}, "button": "right", "click_count": 1,
                                  "modifiers": {"cmd": true, "shift": true}}},
 {"event": "mouse_up", "data": {"at": {"x": 10.0, "y": 20.0}, "button": "right", "click_count": 1,
                                "modifiers": {"cmd": true, "shift": true}}},
 {"event": "scroll", "data": {"at": {"x": 1.0, "y": 2.0}, "dx": 0.0, "dy": 5.0}},
 {"event": "scroll", "data": {"at": null, "dx": 0.0, "dy": 1.0}},
 {"event": "key_down", "data": {"key": "a", "modifiers": {"cmd": true}}},
 {"event": "key_up", "data": {"key": "a", "modifiers": {"cmd": true}}},
 {"event": "type_text", "data": "hi"},
 {"event": "mouse_move", "data": {"x": 0.0, "y": 0.0}},
 {"event": "mouse_down", "data": {"at": {"x": 0.0, "y": 0.0}, "button": {"other": 3}, "click_count": 1,
                                  "modifiers": {}}},
 {"event": "mouse_drag", "data": {"to": {"x": 5.0, "y": 5.0}, "button": {"other": 3}}},
 {"event": "mouse_up", "data": {"at": {"x": 5.0, "y": 5.0}, "button": {"other": 3}, "click_count": 1,
                                "modifiers": {}}},
 {"event": "element_action", "data": {"id": "mock:ok", "action": "AXPress"}},
 {"event": "set_value", "data": {"id": "mock:field", "value": "v"}},
 {"event": "focus", "data": "mock:field"},
 {"event": "launch", "data": "MockApp"},
 {"event": "activate", "data": 4242},
 {"event": "focus_window", "data": 1},
 {"event": "open", "data": "https://example.com"},
 {"event": "quit", "data": 4242}
]""")


def test_published_event_shape_is_unchanged(computer):
    drive(computer)
    m = computer.mock_controls
    assert repr(m.events()) == LEGACY
    assert repr(m.take_events()) == LEGACY
    assert m.events() == []


def test_canonical_events(computer):
    drive(computer)
    m = computer.mock_controls
    events = m.canonical_events()
    assert events == CANONICAL
    assert json.loads(json.dumps(events)) == CANONICAL  # plain dicts / lists / scalars only
    assert [list(e) for e in events] == [["event", "data"]] * len(CANONICAL)
    assert m.canonical_events(take=False) == CANONICAL  # still there
    assert len(m.events()) == len(CANONICAL)
    assert m.canonical_events(take=True) == CANONICAL
    assert m.canonical_events() == [] == m.events()


def test_clear_events_and_release_all_count(computer):
    m = computer.mock_controls
    assert m.release_all_count() == 0
    computer.click(1, 2)
    computer.release_all()
    assert m.release_all_count() == 1
    assert len(m.events()) == 3  # release_all is counted, not recorded as an event
    assert m.clear_events() is None
    assert m.events() == [] == m.canonical_events()
    assert m.release_all_count() == 1  # clearing events does not reset the counter
    with computer:
        computer.key_down("shift")
    assert m.release_all_count() == 2  # leaving the `with` block releases held keys
    m.clear()
    assert m.events() == [] and m.release_all_count() == 2


def test_controls_of_the_same_mock_share_state(computer):
    a, b = computer.mock_controls, computer.mock_controls
    computer.type("x")
    assert a.canonical_events() == b.canonical_events() == [{"event": "type_text", "data": "x"}]
    a.clear_events()
    assert b.events() == []


def test_mock_daemon_controls():
    with cu.MockDaemon() as daemon:
        remote = cu.Computer.connect(daemon.socket)
        remote.type("hi")
        remote.release_all()
        assert daemon.mock.canonical_events(take=True) == [{"event": "type_text", "data": "hi"}]
        assert daemon.mock.release_all_count() == 1
