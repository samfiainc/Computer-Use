"""Fast macOS, Windows and Linux computer use for AI agents.

Quick start::

    from computer_use import Computer

    computer = Computer()                 # this machine (Computer.mock() for tests)
    shot = computer.screenshot()          # Screenshot: .png(), .jpeg(), numpy / PIL views
    obs = computer.observe()              # numbered interactive elements for an LLM
    print(obs)
    computer.click_mark(3)                # "click 3"
    computer.find_one('button[title="OK"]').press()
    computer.type("hello")
    computer.hotkey("cmd", "s")

Coordinates are global logical points (not pixels), origin at the top-left of the main
display, y growing downward. Every native call releases the GIL. Errors derive from
:class:`computer_use.errors.ComputerUseError`.

Also here:

* ``computer.step(actions, observe=True)`` — act, wait for the UI to settle, and observe in one
  call; ``settle()``, ``wait_for()`` and ``observer()`` are the pieces. All of them stop on
  Ctrl-C or a :class:`CancelToken`.
* :mod:`computer_use.aio` — ``AsyncComputer``: the same API as coroutines.
* :mod:`computer_use.pyautogui` — a drop-in subset of the pyautogui API.
* :mod:`computer_use.tools` — run Anthropic / OpenAI / Gemini computer-use tool calls.
"""

from __future__ import annotations

from . import errors

try:
    from ._native import (
        BRIDGE_VERSION,
        CancelToken,
        Computer,
        Element,
        Mock,
        MockDaemon,
        Observation,
        Observer,
        Screenshot,
        Subscription,
        ToolExecutor,
        Tree,
        __version__,
        fit_size,
    )
except ImportError as _error:  # e.g. macOS older than 12.3: say so instead of a loader error
    from ._compat import explain_import_error

    _explained = explain_import_error(_error)
    if _explained is _error:
        raise
    raise _explained from _error
from ._results import Event, Report, SettleReport, StepResult, Turn, WaitReport
from .errors import (
    BlockedError,
    CancelledError,
    ComputerUseError,
    ComputerUseIOError,
    InternalError,
    InvalidArgumentError,
    NotFoundError,
    PermissionDeniedError,
    PlatformError,
    StaleElementError,
    TimedOutError,
    UnsupportedError,
)

__all__ = [
    "BRIDGE_VERSION",
    "CancelToken",
    "Computer",
    "Element",
    "Event",
    "Mock",
    "MockDaemon",
    "Observation",
    "Observer",
    "Report",
    "Screenshot",
    "SettleReport",
    "StepResult",
    "Subscription",
    "ToolExecutor",
    "Tree",
    "Turn",
    "WaitReport",
    "fit_size",
    "errors",
    "__version__",
    "BlockedError",
    "CancelledError",
    "ComputerUseError",
    "ComputerUseIOError",
    "InternalError",
    "InvalidArgumentError",
    "NotFoundError",
    "PermissionDeniedError",
    "PlatformError",
    "StaleElementError",
    "TimedOutError",
    "UnsupportedError",
]
