"""A Rust panic must surface as a Python exception, never kill the interpreter.

The wheel is built with ``panic = "unwind"`` (see Cargo.toml). Toolkit work runs with the GIL
released behind a ``catch_unwind`` and raises ``InternalError``; a panic in the binding glue
itself (GIL held) is caught by PyO3 and raises ``PanicException`` (a ``BaseException``).
The deliberate panics below print "thread ... panicked" to stderr; that is expected.
"""

from __future__ import annotations

import subprocess
import sys
import threading

import pytest

import computer_use as cu
from computer_use import _native, errors


def test_hook_is_private():
    assert "_panic_for_tests" not in cu.__all__
    assert not hasattr(cu, "_panic_for_tests")


def test_panic_in_gil_released_section_is_internal_error(computer):
    with pytest.raises(cu.ComputerUseError) as e:
        _native._panic_for_tests(True)
    assert type(e.value) is cu.InternalError is errors.InternalError
    assert e.value.code == "panic"
    assert "deliberate panic for tests" in e.value.message
    assert isinstance(e.value, Exception)
    assert computer.screenshot().size == (2560, 1600)  # the process and the mock still work


def test_panic_with_gil_held_is_panic_exception(computer):
    assert errors.PanicException is _native.PanicException
    assert issubclass(errors.PanicException, BaseException)
    assert not issubclass(errors.PanicException, Exception)
    with pytest.raises(errors.PanicException, match="deliberate panic for tests"):
        _native._panic_for_tests(False)
    assert computer.screenshot().size == (2560, 1600)


@pytest.mark.parametrize("release_gil, expected", [(True, "InternalError"), (False, "PanicException")])
def test_panic_while_holding_a_lock_does_not_poison_the_object(computer, release_gil, expected):
    first = computer.observe()
    with pytest.raises(getattr(errors, expected)):
        _native._panic_for_tests(release_gil, poison=computer)
    # The Computer's internal mutex was held by the panicking call; everything that takes it
    # must still work, and state from before the panic must still be there.
    computer.click_mark(first.marks[0]["index"])
    again = computer.observe(stabilize=True)
    assert [m["index"] for m in again.marks] == [m["index"] for m in first.marks]
    computer.click_mark(again.marks[0]["index"])
    assert computer.mock_controls.take_events()


def test_panic_in_other_threads(computer):
    caught: list[BaseException] = []

    def work(release_gil: bool) -> None:
        try:
            _native._panic_for_tests(release_gil, poison=computer)
        except BaseException as e:
            caught.append(e)

    threads = [threading.Thread(target=work, args=(i % 2 == 0,)) for i in range(8)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert sorted(type(e).__name__ for e in caught) == ["InternalError"] * 4 + ["PanicException"] * 4
    assert len(computer.observe()) > 0


def test_process_survives_and_exits_cleanly():
    code = (
        "import computer_use as cu\n"
        "from computer_use import _native, errors\n"
        "for flag in (True, False):\n"
        "    try:\n"
        "        _native._panic_for_tests(flag)\n"
        "    except (cu.InternalError, errors.PanicException) as e:\n"
        "        print(type(e).__name__)\n"
        "print('alive', cu.Computer.mock().size())\n"
    )
    result = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, timeout=60)
    assert result.returncode == 0, result.stderr
    assert result.stdout.split() == ["InternalError", "PanicException", "alive", "(1280.0,", "800.0)"]
    assert "panicked" in result.stderr
