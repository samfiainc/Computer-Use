"""Computer.connect() against a mock-backed cu-daemon running in this process."""

from __future__ import annotations

import sys

import pytest

import computer_use as cu

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="the daemon uses Unix sockets")


@pytest.fixture
def daemon():
    # The default socket lives in the system temp dir under a short name (Unix socket paths are
    # limited to ~104 bytes, which pytest's tmp_path can exceed).
    with cu.MockDaemon() as d:
        yield d


def test_connect_and_drive(daemon):
    remote = cu.Computer.connect(daemon.socket)
    assert remote.kind == "daemon"
    remote.click(320, 415)
    remote.type("hi")
    kinds = [e["type"] for e in daemon.mock.take_events()]
    assert kinds == ["mouse_move", "mouse_down", "mouse_up", "type_text"]


def test_screenshot_over_daemon(daemon):
    np = pytest.importorskip("numpy")
    remote = cu.Computer("daemon", socket=daemon.socket)
    shot = remote.screenshot()
    assert shot.size == (2560, 1600)
    assert np.asarray(shot)[7, 5].tolist() == [5, 7, 12, 255]


def test_tree_and_errors_over_daemon(daemon):
    remote = cu.Computer.connect(str(daemon.socket))
    assert remote.find_one('button[title="OK"]').id == "mock:ok"
    remote.find_one("button").press()
    assert daemon.mock.take_events()[-1]["type"] == "element_action"
    with pytest.raises(cu.NotFoundError):
        remote.launch("Nope")
    daemon.mock.set_trusted(False)
    with pytest.raises(cu.PermissionDeniedError):
        remote.tree()
    assert remote.observe().notes


def test_stop_is_idempotent():
    d = cu.MockDaemon()
    socket = d.socket
    assert str(socket).endswith(".sock")
    assert cu.Computer.connect(socket).size() == (1280.0, 800.0)
    d.stop()
    d.stop()
    with pytest.raises(cu.ComputerUseError):
        cu.Computer.connect(socket)


def test_explicit_socket_path():
    import os
    import tempfile
    path = os.path.join(tempfile.gettempdir(), f"cu-t-{os.getpid()}.sock")
    with cu.MockDaemon(path) as d:
        assert str(d.socket) == path
        assert cu.Computer.connect(path).kind == "daemon"


def test_socket_path_too_long(tmp_path):
    with pytest.raises(cu.ComputerUseError):
        cu.MockDaemon(tmp_path / ("x" * 120 + ".sock"))
