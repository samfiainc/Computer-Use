"""Daemon subscriptions as a sync iterator (the async side is in test_aio.py)."""

from __future__ import annotations

import threading
import time

import pytest

import computer_use as cu


@pytest.fixture
def daemon():
    with cu.MockDaemon() as daemon:
        yield daemon


@pytest.fixture
def remote(daemon):
    return cu.Computer.connect(daemon.socket)


def other_app() -> list:
    return [{"pid": 4242, "name": "MockApp", "bundle_id": "com.example.MockApp", "active": False,
             "hidden": False},
            {"pid": 77, "name": "Notes", "bundle_id": "com.example.Notes", "active": True,
             "hidden": False}]


def test_only_daemon_computers_have_event_streams(computer):
    with pytest.raises(cu.UnsupportedError, match="connect"):
        computer.subscribe("focus")
    assert isinstance(cu.UnsupportedError("x"), NotImplementedError)


def test_focus_events_arrive_in_order(daemon, remote):
    with remote.subscribe("focus", interval=0.005) as events:
        assert repr(events) == "<Subscription open>" and events.closed is False
        first = events.next(timeout=5)
        assert type(first) is cu.Event and isinstance(first, dict)
        assert (first["seq"], first["event"]) == (1, "focus_changed")
        assert first.data["app"]["name"] == "MockApp" and first.screenshot is None
        assert events.next(timeout=0.05) is None and events.closed is False  # nothing new
        # The frontmost app changes; the host tells the daemon instead of waiting for a poll.
        daemon.mock.set_apps(other_app())
        daemon.notify("focus")
        second = events.next(timeout=5)
        assert (second.seq, second.event, second.data["app"]["name"]) == (2, "focus_changed", "Notes")
    assert events.closed is True and repr(events) == "<Subscription closed>"
    assert events.next(timeout=0.05) is None and list(events) == []
    events.close()  # idempotent


def test_several_topics_and_the_kill_switch(daemon, remote):
    events = remote.subscribe(["focus", "apps", "kill_switch"], interval=0.005)
    assert events.next(5).event == "focus_changed"
    daemon.set_kill_switch(True, "operator said stop")
    engaged = events.next(5)
    assert (engaged.event, engaged.data) == ("kill_switch", {"engaged": True, "reason": "operator said stop"})
    with pytest.raises(cu.CancelledError, match="operator said stop"):
        remote.click(1, 1)
    daemon.set_kill_switch(False)
    assert events.next(5).data == {"engaged": False}
    remote.click(1, 1)
    daemon.mock.set_apps(other_app())
    daemon.notify("apps")
    seen = {}
    while len(seen) < 2:
        event = events.next(5)
        assert event is not None, seen
        seen[event.event] = event
    assert seen["app_launched"].data["app"]["name"] == "Notes"
    assert seen["focus_changed"].data["app"]["pid"] == 77
    events.close()


def test_frame_events_carry_the_pixels(remote):
    with remote.subscribe("frames", interval=0.005, transport="inline",
                          capture={"show_cursor": True}) as events:
        frame = events.next(5)
        assert frame.event == "frame" and (frame.data["width"], frame.data["height"]) == (2560, 1600)
        assert isinstance(frame.screenshot, cu.Screenshot) and frame.screenshot.size == (2560, 1600)
        assert frame.screenshot.same_pixels(remote.screenshot())
        assert events.next(5).seq == 2
    with remote.subscribe("frames", interval=0.005, transport="none") as events:
        assert events.next(5).screenshot is None  # metadata only


def test_iteration_ends_when_another_thread_closes(remote):
    events = remote.subscribe("kill_switch")
    seen: list = []
    reader = threading.Thread(target=lambda: seen.extend(events))
    reader.start()
    time.sleep(0.1)
    assert reader.is_alive()  # blocked: nothing is happening
    start = time.perf_counter()
    events.close()
    reader.join(5)
    assert not reader.is_alive() and time.perf_counter() - start < 0.5
    assert seen == [] and events.closed


def test_a_token_stops_a_blocked_read(remote):
    events = remote.subscribe("kill_switch")
    token = cu.CancelToken()
    threading.Timer(0.05, token.cancel, ("enough",)).start()
    start = time.perf_counter()
    with pytest.raises(cu.CancelledError, match="enough"):
        events.next(cancel=token)
    assert time.perf_counter() - start < 0.5
    assert events.closed is False  # cancelling a read does not close the stream
    assert events.next(timeout=0.01) is None
    events.close()


def test_the_stream_ends_when_the_daemon_stops(daemon, remote):
    events = remote.subscribe("focus", interval=0.005)
    assert events.next(5).event == "focus_changed"
    daemon.stop()
    # A shutdown notice, then the end of the stream (an error once, or a clean close).
    seen = []
    try:
        for event in events:
            seen.append(event.event)
    except cu.ComputerUseError as error:
        seen.append(type(error).__name__)
    assert events.closed and events.next(0.01) is None
    assert set(seen) <= {"shutdown", "ComputerUseIOError", "CancelledError", "ComputerUseError"}, seen


def test_requests_are_validated(daemon, remote):
    for topics in ([], ["weather"], "weather", 3, None, [1], {"topics": ["focus"]}):
        with pytest.raises((cu.InvalidArgumentError, TypeError)):
            remote.subscribe(topics)
    for kwargs in ({"interval": -1}, {"interval": float("nan")}, {"interval": 1e12},
                   {"transport": "pigeon"}, {"capture": {"max_dimension": -1}}, {"capture": 3}):
        with pytest.raises(cu.InvalidArgumentError):
            remote.subscribe("focus", **kwargs)
    with pytest.raises(TypeError):
        remote.subscribe("focus", interval="fast")
    events = remote.subscribe(("focus",))
    for timeout in (-1, float("nan"), float("inf")):
        with pytest.raises(cu.InvalidArgumentError):
            events.next(timeout)
    with pytest.raises(TypeError):
        events.next(cancel="token")
    events.close()


def test_subscriptions_do_not_leak_connections(daemon, remote):
    for _ in range(200):
        with remote.subscribe("focus", interval=0.005) as events:
            assert events.next(5).seq == 1
    # Dropped without close(): the connection goes away with the object.
    for _ in range(50):
        remote.subscribe("kill_switch")
    remote.click(3, 4)
    assert remote.position() == (3.0, 4.0)
