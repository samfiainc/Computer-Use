"""Exception mapping from the toolkit's error codes to the Python hierarchy."""

from __future__ import annotations

import pytest

import computer_use as cu
from computer_use import errors


@pytest.mark.parametrize("cls, code, builtin", [
    (errors.PermissionDeniedError, "permission_denied", PermissionError),
    (errors.NotFoundError, "not_found", LookupError),
    (errors.StaleElementError, "stale_element", LookupError),
    (errors.TimedOutError, "timeout", TimeoutError),
    (errors.UnsupportedError, "unsupported", NotImplementedError),
    (errors.InvalidArgumentError, "invalid_argument", ValueError),
    (errors.BlockedError, "blocked", Exception),
    (errors.CancelledError, "cancelled", Exception),
    (errors.PlatformError, "platform", Exception),
    (errors.ComputerUseIOError, "io", OSError),
])
def test_hierarchy(cls, code, builtin):
    assert issubclass(cls, errors.ComputerUseError)
    assert issubclass(cls, builtin)
    assert cls.code == code
    e = cls("boom")
    assert e.message == "boom" and str(e) == "boom"


def test_base_class():
    assert errors.ComputerUseError.code == "other"
    assert set(errors.__all__) <= set(dir(cu))


def test_raised_errors_carry_details(computer):
    with pytest.raises(cu.NotFoundError) as e:
        computer.launch("Nope")
    assert e.value.code == "not_found"
    assert "Nope" in e.value.message
    computer.mock_controls.set_trusted(False)
    with pytest.raises(cu.ComputerUseError) as e:
        computer.find("button")
    assert type(e.value) is cu.PermissionDeniedError
    assert e.value.permission == "accessibility"
    assert "System Settings" in str(e.value)


def test_each_raised_kind(computer):
    with pytest.raises(cu.StaleElementError):
        computer.press("mock:gone")
    with pytest.raises(cu.UnsupportedError):
        computer.hide(4242)
    with pytest.raises(cu.InvalidArgumentError):
        computer.screenshot((0, 0, 0, 0))
    with pytest.raises(cu.NotFoundError):
        computer.screenshot(window=99)
    with pytest.raises(cu.NotFoundError):
        computer.screenshot(display=99)
    with pytest.raises(cu.InvalidArgumentError):
        computer.screenshot((0, 0, 1, 1), window=1)


def test_daemon_connection_failure(tmp_path):
    with pytest.raises(cu.ComputerUseIOError) as e:
        cu.Computer.connect(tmp_path / "missing.sock")
    assert isinstance(e.value, OSError)
