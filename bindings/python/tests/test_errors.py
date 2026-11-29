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


@pytest.mark.parametrize("kind, cls, attrs", [
    ("permission_denied", errors.PermissionDeniedError, {"permission": "screen_recording"}),
    ("permission_denied:accessibility", errors.PermissionDeniedError, {"permission": "accessibility"}),
    ("permission_denied:input_monitoring", errors.PermissionDeniedError,
     {"permission": "input_monitoring"}),
    ("permission_denied:automation", errors.PermissionDeniedError, {"permission": "automation"}),
    ("not_found", errors.NotFoundError, {}),
    ("timeout", errors.TimedOutError, {"seconds": 1.5}),
    ("unsupported", errors.UnsupportedError, {}),
    ("invalid_argument", errors.InvalidArgumentError, {}),
    ("stale_element", errors.StaleElementError, {}),
    ("blocked", errors.BlockedError, {}),
    ("cancelled", errors.CancelledError, {}),
    ("platform", errors.PlatformError, {"platform_code": -25204}),
    ("io", errors.ComputerUseIOError, {"errno": 2}),
    ("io:no_errno", errors.ComputerUseIOError, {"errno": None}),
    ("other", errors.ComputerUseError, {}),
])
def test_every_toolkit_error_maps_to_its_class(kind, cls, attrs):
    """Every `cu_core::Error` variant, raised through the real conversion."""
    from computer_use import _native

    with pytest.raises(errors.ComputerUseError) as e:
        _native._raise_for_tests(kind)
    assert type(e.value) is cls
    assert e.value.code == kind.split(":")[0] == cls.code
    assert e.value.message == str(e.value) != ""
    assert e.value.args == (e.value.message,)
    for name, value in attrs.items():
        assert getattr(e.value, name) == value
    with pytest.raises(errors.InvalidArgumentError):
        _native._raise_for_tests("no such kind")


def test_documented_attributes_have_class_defaults():
    assert errors.PermissionDeniedError("x").permission == ""
    assert errors.TimedOutError("x").seconds == 0.0
    assert errors.PlatformError("x").platform_code == 0
    assert errors.ComputerUseIOError("x").errno is None
    assert errors.InternalError("x").code == "panic"


def test_errors_pickle_and_copy():
    import copy
    import pickle

    from computer_use import _native

    with pytest.raises(errors.TimedOutError) as e:
        _native._raise_for_tests("timeout")
    for clone in (pickle.loads(pickle.dumps(e.value)), copy.copy(e.value)):
        assert type(clone) is errors.TimedOutError
        assert (clone.message, clone.seconds, clone.code) == (e.value.message, 1.5, "timeout")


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
